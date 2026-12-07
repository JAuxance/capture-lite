//! Coach : vidéos téléchargées à l'avance (review sans le PC du joueur) et
//! boîte de réception de tous les joueurs suivis.
//! (Périmètre de l'agent « Coach hors ligne ».)
//!
//! La boîte relève chaque joueur suivi en arrière-plan : une connexion à la
//! fois, espacées, toutes les 15 minutes et à l'ouverture de la page. Elle
//! récupère la bibliothèque (gardée sur le disque), lance les téléchargements
//! prioritaires, garde la session tant qu'ils durent, puis la ferme. Le joueur
//! n'accepte qu'une connexion par coach : la boîte et la vue du joueur se
//! passent la même session, jamais deux.

use super::*;
use crate::remote::client::{Session, Status as Link};
use crate::remote::{offline, Library};

/// Relève de chaque joueur suivi.
const POLL_EVERY: Duration = Duration::from_secs(15 * 60);
/// Au plus une nouvelle connexion de relève par intervalle.
const START_GAP: Duration = Duration::from_secs(10);
/// Joueur ouvert mais hors ligne : nouvel essai, silencieux.
const RETRY_CURRENT: Duration = Duration::from_secs(120);
/// Attente de l'accord du joueur au-delà de laquelle la relève renonce (le
/// joueur voit une demande : on ne la répète pas).
const ASK_LIMIT: Duration = Duration::from_secs(4);
const DAY_MS: f64 = 86_400_000.0;

/// Session de relève (pas celle du joueur ouvert).
struct Bg {
    s: Arc<Session>,
    since: Instant,
    waiting: Option<Instant>,
    connected: Option<Instant>,
    /// Ouverte par la relève : à garder jusqu'à la bibliothèque reçue.
    need_library: bool,
}

#[derive(Default)]
pub(super) struct InboxUi {
    bg: HashMap<String, Bg>,
    /// Session rendue à `follow` pendant cette image (ne pas la fermer).
    taken: Option<Arc<Session>>,
    next: HashMap<String, Instant>,
    last_start: Option<Instant>,
    /// Joueurs suivis (id, nom) et dernière connexion connue (ms).
    peers: Vec<(String, String)>,
    seen: HashMap<String, f64>,
    peers_at: Option<Instant>,
    was_open: bool,
    /// Reconnexions lancées par la relève : leurs échecs restent silencieux.
    quiet: HashSet<String>,
    summaries: Option<(u64, HashMap<String, Summary>)>,
}

/// Ce que la boîte montre d'un joueur (tiré de sa dernière bibliothèque).
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Summary {
    pub(super) videos: usize,
    /// Demandes de review en attente.
    pub(super) requests: usize,
    /// Parties non analysées depuis la dernière analyse (30 jours au plus).
    pub(super) new_games: usize,
    pub(super) last_review: Option<f64>,
    /// Dernier devoir laissé : lu par le joueur ou non.
    pub(super) homework_read: Option<bool>,
}

pub(super) fn summarize(lib: &Library, now_ms: f64) -> Summary {
    let ids: HashSet<&str> = lib.videos.iter().map(|v| v.uuid.as_str()).collect();
    let reviewed: HashSet<&str> = lib.reviews.iter().map(|r| r.video.as_str()).collect();
    let requests: HashSet<&str> = lib.requests.iter().map(|r| r.video.as_str()).filter(|v| ids.contains(v)).collect();
    let last_review = lib.reviews.iter().map(|r| r.done_ms).filter(|t| t.is_finite()).reduce(f64::max);
    let since = last_review.unwrap_or(0.0).max(now_ms - 30.0 * DAY_MS);
    let new_games = lib.videos.iter().filter(|v| v.kind == "recording" && !reviewed.contains(v.uuid.as_str()) && v.created_ms > since).count();
    let homework_read = lib
        .reviews
        .iter()
        .filter(|r| !r.homework.trim().is_empty() && r.done_ms.is_finite())
        .max_by(|a, b| a.done_ms.total_cmp(&b.done_ms))
        .map(|r| r.homework_read);
    Summary { videos: lib.videos.len(), requests: requests.len(), new_games, last_review, homework_read }
}

/// « il y a 3 h », « hier », « il y a 4 j ».
pub(super) fn ago(ms: f64, now_ms: f64) -> String {
    let s = ((now_ms - ms) / 1000.0).max(0.0);
    match s {
        s if s < 60.0 => "à l'instant".into(),
        s if s < 3600.0 => format!("il y a {} min", (s / 60.0) as u64),
        s if s < 86_400.0 => format!("il y a {} h", (s / 3600.0) as u64),
        s if s < 2.0 * 86_400.0 => "hier".into(),
        s => format!("il y a {} j", (s / 86_400.0) as u64),
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n > 1 { many } else { one })
}

impl Db {
    /// Dernière connexion acceptée par chaque joueur suivi (ms).
    fn peers_last_seen(&self) -> HashMap<String, f64> {
        let Ok(mut stmt) = self.conn.prepare("SELECT id, last_ms FROM coach_peer") else { return HashMap::new() };
        stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))
            .map(|it| it.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }
}

/// Ligne de la boîte.
struct Row {
    id: String,
    name: String,
    online: bool,
    busy: bool,
    seen_ms: f64,
    sum: Summary,
    ready: usize,
    bytes: u64,
    job: Option<offline::Job>,
    pending: usize,
    auto: bool,
}

impl App {
    // ---------------------------------------------------------------- Relève

    fn inbox_notify(&self) -> remote::Notify {
        remote::Notify(self.shared.lock().unwrap().events_tx())
    }

    fn inbox_my_name(&self) -> String {
        let n = self.settings.display_name.trim();
        if n.is_empty() { util::APP_NAME.into() } else { n.to_string() }
    }

    /// Session ouverte vers ce joueur (vue du joueur ou relève).
    fn inbox_session(&self, id: &str) -> Option<Arc<Session>> {
        self.coach.remote.clone().filter(|s| s.id == id).or_else(|| self.inbox.bg.get(id).map(|b| b.s.clone()))
    }

    /// Appelé à chaque image (téléchargements, relève des joueurs suivis).
    pub(super) fn inbox_tick(&mut self) {
        let now = Instant::now();
        offline::configure(self.settings.coach_auto_download, self.settings.coach_cache_gb);
        let playing = match (&self.player_video, &self.coach.remote) {
            (Some(v), Some(s)) if is_remote(v) => Some((s.id.clone(), v.uuid.clone())),
            _ => None,
        };
        offline::set_playing(playing.as_ref().map(|(p, u)| (p.as_str(), u.as_str())));
        self.inbox.taken = None;
        if self.inbox.peers_at.is_none_or(|t| now.duration_since(t) > Duration::from_secs(3)) {
            self.inbox.peers_at = Some(now);
            self.inbox.peers = self.db.coach_peers();
            self.inbox.seen = self.db.peers_last_seen();
            offline::set_peer_count(self.inbox.peers.len());
            for (i, (id, _)) in self.inbox.peers.iter().enumerate() {
                // Première relève peu après le lancement, échelonnée.
                self.inbox.next.entry(id.clone()).or_insert(now + Duration::from_secs(15) + START_GAP * i as u32);
            }
        }
        let open = self.view == View::Inbox;
        if open && !self.inbox.was_open {
            self.inbox_poll_all();
        }
        self.inbox.was_open = open;
        self.inbox_supervise(now);
        self.inbox_schedule(now);
    }

    /// Relever tout le monde dès que possible.
    fn inbox_poll_all(&mut self) {
        let now = Instant::now();
        for (id, _) in &self.inbox.peers {
            self.inbox.next.insert(id.clone(), now);
        }
    }

    fn inbox_supervise(&mut self, now: Instant) {
        // Joueur ouvert : accord demandé ou non, nouvel essai s'il est hors ligne.
        if let Some(s) = self.coach.remote.clone() {
            match s.status() {
                Link::Connected => {
                    self.inbox.quiet.remove(&s.id);
                    offline::set_auto(&s.id, !s.asked());
                }
                Link::Lost | Link::Failed(_) if offline::auto_ok(&s.id) => {
                    let soon = now + RETRY_CURRENT;
                    let next = self.inbox.next.entry(s.id.clone()).or_insert(soon);
                    if *next > soon {
                        *next = soon;
                    }
                }
                _ => {}
            }
        }
        let mut close = vec![];
        for (id, b) in self.inbox.bg.iter_mut() {
            match b.s.status() {
                Link::Waiting => {
                    // Le joueur ne connaît plus ce coach : pas de demande répétée.
                    if now.duration_since(*b.waiting.get_or_insert(now)) > ASK_LIMIT {
                        offline::set_auto(id, false);
                        close.push(id.clone());
                    }
                }
                Link::Connecting => {
                    if now.duration_since(b.since) > Duration::from_secs(60) {
                        close.push(id.clone());
                    }
                }
                Link::Connected => {
                    let c = *b.connected.get_or_insert(now);
                    offline::set_auto(id, !b.s.asked());
                    let loaded = !b.need_library || offline::loaded_since(id, b.since);
                    if now.duration_since(c) > Duration::from_secs(3) && loaded && !offline::busy(id) && offline::pending(id) == 0 {
                        close.push(id.clone());
                    }
                }
                Link::Refused | Link::NoAnswer => {
                    offline::set_auto(id, false);
                    close.push(id.clone());
                }
                Link::Failed(_) | Link::Lost => close.push(id.clone()),
            }
        }
        for id in close {
            if let Some(b) = self.inbox.bg.remove(&id) {
                b.s.disconnect();
            }
        }
    }

    fn inbox_schedule(&mut self, now: Instant) {
        if self.inbox.bg.values().any(|b| b.s.status().busy()) || self.inbox.last_start.is_some_and(|t| now.duration_since(t) < START_GAP) {
            return;
        }
        let due = self
            .inbox
            .peers
            .iter()
            .map(|(id, _)| id.clone())
            .find(|id| self.inbox.next.get(id).is_some_and(|t| *t <= now) && !self.inbox.bg.contains_key(id) && offline::auto_ok(id));
        let Some(id) = due else { return };
        self.inbox.next.insert(id.clone(), now + POLL_EVERY);
        self.inbox.last_start = Some(now);
        if let Some(s) = self.coach.remote.clone().filter(|s| s.id == id) {
            match s.status() {
                Link::Connected => s.refresh(),
                Link::Lost | Link::Failed(_) => {
                    self.inbox.quiet.insert(id);
                    s.reconnect();
                }
                // En cours, ou refus du joueur : c'est au coach de décider.
                _ => {}
            }
            return;
        }
        if let Ok(s) = client::connect(&id, self.inbox_my_name(), self.inbox_notify()) {
            self.inbox.bg.insert(id, Bg { s, since: now, waiting: None, connected: None, need_library: true });
        }
    }

    /// `follow` : session déjà connectée à ce joueur, à réutiliser (le joueur
    /// n'accepte qu'une connexion par coach).
    pub(super) fn inbox_take_session(&mut self, id: &str) -> Option<Arc<client::Session>> {
        let s = match self.inbox.bg.remove(id) {
            Some(b) => b.s,
            None => self.coach.remote.clone().filter(|s| s.id == id)?,
        };
        if s.is_closing() {
            return None;
        }
        // Demande explicite du coach : on réessaie, et les erreurs se voient.
        self.inbox.quiet.remove(id);
        let st = s.status();
        if st != Link::Connected && !st.busy() {
            s.reconnect();
        }
        self.inbox.taken = Some(s.clone());
        Some(s)
    }

    /// Le coach quitte ce joueur : la boîte garde la session tant que des
    /// téléchargements ou des écritures en attente en ont besoin.
    pub(super) fn inbox_release_session(&mut self, s: Arc<client::Session>) {
        if self.inbox.taken.as_ref().is_some_and(|t| Arc::ptr_eq(t, &s)) {
            return;
        }
        let followed = self.inbox.peers.iter().any(|(i, _)| *i == s.id);
        if followed && s.status() == Link::Connected && (offline::busy(&s.id) || offline::pending(&s.id) > 0) {
            let now = Instant::now();
            let b = Bg { s: s.clone(), since: now, waiting: None, connected: Some(now), need_library: false };
            if let Some(old) = self.inbox.bg.insert(s.id.clone(), b) {
                if !Arc::ptr_eq(&old.s, &s) {
                    old.s.disconnect();
                }
            }
        } else {
            s.disconnect();
        }
    }

    /// « Oublier ce joueur » : session fermée, cache supprimé.
    pub(super) fn inbox_forget(&mut self, id: &str) {
        if let Some(b) = self.inbox.bg.remove(id) {
            b.s.disconnect();
        }
        self.inbox.next.remove(id);
        self.inbox.quiet.remove(id);
        self.inbox.peers.retain(|(i, _)| i != id);
        offline::forget(id);
    }

    /// Changement d'état d'une reconnexion lancée par la relève : pas de message.
    pub(super) fn inbox_quiet(&self, id: &str) -> bool {
        self.inbox.quiet.contains(id)
    }

    // ---------------------------------------------------------------- Lecture hors ligne

    /// La vidéo distante se lit sans le joueur (copie locale complète).
    pub(super) fn offline_playable(&self, v: &VideoRow) -> bool {
        is_remote(v) && self.coach.remote.as_ref().is_some_and(|s| offline::is_local(&s.id, &v.uuid))
    }

    /// Ouverture d'une vidéo distante non téléchargée alors que le joueur est
    /// hors ligne : refusée avec un message.
    pub(super) fn offline_blocked(&mut self, v: &VideoRow) -> bool {
        let Some(s) = self.coach.remote.clone().filter(|_| is_remote(v)) else { return false };
        if s.status() == Link::Connected || offline::is_local(&s.id, &v.uuid) {
            return false;
        }
        self.toast("Vidéo non téléchargée : le joueur est hors ligne".into(), true);
        true
    }

    /// Icônes en bas à gauche de la miniature (téléchargée…).
    pub(super) fn offline_badges(&self, v: &VideoRow) -> Vec<&'static str> {
        let Some(s) = self.coach.remote.as_ref().filter(|_| is_remote(v)) else { return vec![] };
        if offline::is_local(&s.id, &v.uuid) {
            vec![ic::CLOUD_CHECK]
        } else if offline::progress(&s.id, &v.uuid).is_some() {
            vec![ic::CLOUD_ARROW_DOWN]
        } else {
            vec![]
        }
    }

    /// Miniature d'une vidéo distante : progression, « Non téléchargée » hors
    /// ligne, menu Télécharger / Supprimer la copie locale.
    pub(super) fn offline_tile(&mut self, ui: &Ui, resp: &egui::Response, trect: Rect, v: &VideoRow) {
        let Some(s) = self.coach.remote.clone().filter(|_| is_remote(v)) else { return };
        let painter = ui.painter();
        let local = offline::is_local(&s.id, &v.uuid);
        if let Some(f) = offline::progress(&s.id, &v.uuid) {
            let bar = Rect::from_min_size(pos2(trect.left() + 8.0, trect.bottom() - 4.0), vec2(trect.width() - 16.0, 3.0));
            painter.rect_filled(bar, Rounding::same(1.5), Color32::from_white_alpha(70));
            painter.rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * f.clamp(0.0, 1.0), 3.0)), Rounding::same(1.5), Color32::WHITE);
        }
        let connected = s.status() == Link::Connected;
        if !connected && !local {
            painter.rect_filled(trect, Rounding::same(8.0), Color32::from_black_alpha(150));
            painter.text(trect.center(), Align2::CENTER_BOTTOM, ic::CLOUD_SLASH, FontId::proportional(22.0), Color32::from_white_alpha(220));
            painter.text(trect.center() + vec2(0.0, 4.0), Align2::CENTER_TOP, "Non téléchargée", FontId::new(12.0, theme::bold_family()), Color32::from_white_alpha(220));
        }
        resp.context_menu(|ui| {
            let busy = offline::progress(&s.id, &v.uuid).is_some() || offline::is_pinned(&s.id, &v.uuid);
            if local {
                let playing = self.player_video.as_ref().is_some_and(|p| p.uuid == v.uuid);
                if ui.add_enabled(!playing, egui::Button::new("Supprimer la copie locale")).clicked() {
                    offline::remove_local(&s.id, &v.uuid);
                    ui.close_menu();
                }
            } else if busy {
                if ui.button("Annuler le téléchargement").clicked() {
                    offline::remove_local(&s.id, &v.uuid);
                    ui.close_menu();
                }
            } else if ui.add_enabled(connected, egui::Button::new("Télécharger")).on_disabled_hover_text("Le joueur est hors ligne").clicked() {
                offline::pin(&s, &v.uuid);
                ui.close_menu();
            }
        });
    }

    /// Lecteur d'une vidéo distante : état de la copie locale, « Télécharger ».
    pub(super) fn offline_toolbar(&mut self, ui: &mut Ui, v: &VideoRow) {
        let Some(s) = self.coach.remote.clone().filter(|_| is_remote(v)) else { return };
        if offline::is_local(&s.id, &v.uuid) {
            theme::icon_button(ui, ic::CLOUD_CHECK, true, "Téléchargée : lisible même sans le joueur");
        } else if let Some(f) = offline::progress(&s.id, &v.uuid) {
            theme::button(ui, Kind::Plain, Some(ic::CLOUD_ARROW_DOWN), &format!("{} %", (f * 100.0) as u32)).on_hover_text("Téléchargement en cours");
        } else if offline::is_pinned(&s.id, &v.uuid) {
            theme::icon_button(ui, ic::CLOUD_ARROW_DOWN, false, "Téléchargement en attente");
        } else if s.status() == Link::Connected
            && theme::icon_button(ui, ic::DOWNLOAD_SIMPLE, false, "Télécharger : pour la revoir même sans le joueur").clicked()
        {
            offline::pin(&s, &v.uuid);
        }
    }

    /// Bibliothèque du joueur sans connexion : dernière liste reçue, vidéos
    /// téléchargées lisibles.
    pub(super) fn offline_library(&mut self, ui: &mut Ui, s: &Arc<Session>, rows: Vec<VideoRow>) {
        let c = p();
        let (ready, _) = offline::peer_usage(&s.id);
        let pending = offline::pending(&s.id);
        let mut text = if s.status().busy() {
            "Connexion au joueur… Les vidéos téléchargées sont déjà lisibles.".to_string()
        } else {
            format!(
                "Joueur hors ligne. {} lisible{} sans lui.",
                plural(ready, "vidéo téléchargée", "vidéos téléchargées"),
                if ready > 1 { "s" } else { "" }
            )
        };
        if pending > 0 {
            text.push_str(&format!(" {} à la reconnexion.", plural(pending, "modification partira", "modifications partiront")));
        }
        egui::Frame::none().inner_margin(Margin { left: 28.0, right: 28.0, top: 12.0, bottom: 0.0 }).show(ui, |ui| {
            egui::Frame::none().fill(c.group).rounding(Rounding::same(8.0)).inner_margin(Margin::symmetric(12.0, 8.0)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(ic::CLOUD_SLASH).size(15.0).color(c.text2));
                    ui.label(theme::secondary(text, 12.0));
                });
            });
        });
        if rows.is_empty() {
            empty_state(ui, ic::CLOUD_SLASH, "Aucune vidéo", "Rien n'a encore été reçu de ce joueur.");
        } else {
            self.grid(ui, &rows);
        }
    }

    // ---------------------------------------------------------------- Page

    fn inbox_rows(&mut self) -> Vec<Row> {
        let v = offline::version();
        if self.inbox.summaries.as_ref().is_none_or(|(ver, _)| *ver != v) {
            let now = crate::db::now_ms();
            let map = self
                .inbox
                .peers
                .iter()
                .map(|(id, _)| (id.clone(), offline::library(id).map(|l| summarize(&l, now)).unwrap_or_default()))
                .collect();
            self.inbox.summaries = Some((v, map));
        }
        let sums = self.inbox.summaries.as_ref().map(|(_, m)| m.clone()).unwrap_or_default();
        let mut rows: Vec<Row> = self
            .inbox
            .peers
            .clone()
            .into_iter()
            .map(|(id, name)| {
                let st = self.inbox_session(&id).map(|s| s.status());
                let (ready, bytes) = offline::peer_usage(&id);
                Row {
                    online: st == Some(Link::Connected),
                    busy: st.as_ref().is_some_and(|s| s.busy()),
                    seen_ms: offline::last_seen_ms(&id).max(self.inbox.seen.get(&id).copied().unwrap_or(0.0)),
                    sum: sums.get(&id).cloned().unwrap_or_default(),
                    ready,
                    bytes,
                    job: offline::job(&id),
                    pending: offline::pending(&id),
                    auto: offline::auto_ok(&id),
                    id,
                    name,
                }
            })
            .collect();
        // Demandes de review d'abord, puis les nouvelles parties, puis l'activité.
        rows.sort_by(|a, b| {
            b.sum.requests.cmp(&a.sum.requests).then(b.sum.new_games.cmp(&a.sum.new_games)).then(b.seen_ms.total_cmp(&a.seen_ms))
        });
        rows
    }

    /// Page « Boîte des élèves ».
    pub(super) fn inbox_view(&mut self, ui: &mut Ui) {
        let c = p();
        let mut poll = false;
        Self::toolbar_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(theme::bold("Boîte des élèves", 20.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::icon_button(ui, ic::ARROW_CLOCKWISE, false, "Relever maintenant").clicked() {
                        poll = true;
                    }
                    let n = offline::cached_count();
                    if n > 0 {
                        ui.add_space(4.0);
                        let text = format!("{} · {}", plural(n, "vidéo téléchargée", "vidéos téléchargées"), util::fmt_size(offline::used_bytes() as i64));
                        ui.label(theme::secondary(text, 12.0));
                    }
                });
            });
        });
        let r = ui.max_rect();
        theme::separator_h(ui, ui.cursor().top(), r.left()..=r.right());
        if poll {
            self.inbox_poll_all();
        }
        let rows = self.inbox_rows();
        if rows.is_empty() {
            empty_state(ui, ic::TRAY, "Aucun joueur suivi", "Suis un joueur pour voir ici ses nouvelles parties.");
            return;
        }
        let now = crate::db::now_ms();
        let mut open = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let width = ui.available_width().min(760.0);
            let pad = ((ui.available_width() - width) / 2.0).max(24.0);
            egui::Frame::none().inner_margin(Margin { left: pad, right: pad, top: 18.0, bottom: 28.0 }).show(ui, |ui| {
                ui.set_width(width);
                egui::Frame::none().fill(c.group).rounding(Rounding::same(10.0)).stroke(Stroke::new(0.5_f32, c.separator)).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for (i, row) in rows.iter().enumerate() {
                        if i > 0 {
                            let y = ui.cursor().top();
                            let x0 = ui.min_rect().left() + 58.0;
                            ui.painter().hline(x0..=ui.min_rect().left() + width, y, Stroke::new(0.5_f32, c.separator));
                        }
                        if inbox_row(ui, row, width, now).clicked() {
                            open = Some(row.id.clone());
                        }
                    }
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    let foot = format!("Relevé toutes les 15 minutes tant que {} est ouvert. Les demandes de review sont téléchargées d'abord.", util::APP_NAME);
                    ui.add(egui::Label::new(RichText::new(foot).size(11.0).color(c.text2)).wrap());
                });
            });
        });
        if let Some(id) = open {
            if let Err(e) = self.follow(&id) {
                self.toast(e, true);
            }
        }
    }
}

/// Une ligne de la boîte (cliquable).
fn inbox_row(ui: &mut Ui, row: &Row, width: f32, now: f64) -> egui::Response {
    let c = p();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 62.0), Sense::click());
    let painter = ui.painter();
    if resp.hovered() {
        painter.rect_filled(rect.shrink(2.0), Rounding::same(8.0), c.hover);
    }
    // Pastille : initiale et point d'état.
    let center = pos2(rect.left() + 30.0, rect.center().y);
    painter.circle_filled(center, 16.0, c.control);
    let initial: String = row.name.chars().next().map(|ch| ch.to_uppercase().collect()).unwrap_or_default();
    painter.text(center, Align2::CENTER_CENTER, initial, FontId::new(14.0, theme::bold_family()), c.text);
    let dot = if row.online { c.green } else { c.text3 };
    painter.circle_filled(center + vec2(11.0, 11.0), 5.0, c.group);
    painter.circle_filled(center + vec2(11.0, 11.0), 3.5, dot);

    // Ligne 1 : nom, état.
    let left = rect.left() + 58.0;
    let name = painter.layout_no_wrap(util::truncate(&row.name, 32), FontId::new(14.0, theme::bold_family()), c.text);
    let name_w = name.size().x;
    painter.galley(pos2(left, rect.top() + 12.0), name, c.text);
    let state = if row.online {
        "En ligne".to_string()
    } else if row.busy {
        "Connexion…".to_string()
    } else if row.seen_ms > 0.0 {
        format!("Hors ligne · vu {}", ago(row.seen_ms, now))
    } else {
        "Hors ligne".to_string()
    };
    painter.text(pos2(left + name_w + 8.0, rect.top() + 14.0), Align2::LEFT_TOP, state, FontId::proportional(11.5), c.text2);

    // Ligne 2 : parties, analyse, devoir, téléchargements.
    let s = &row.sum;
    let mut parts = vec![];
    if s.new_games > 0 {
        parts.push(plural(s.new_games, "nouvelle partie", "nouvelles parties"));
    }
    match s.last_review {
        Some(t) => parts.push(format!("Dernière analyse {}", ago(t, now))),
        None if s.videos > 0 => parts.push("Aucune analyse".into()),
        None => {}
    }
    match s.homework_read {
        Some(true) => parts.push("Devoir lu".into()),
        Some(false) => parts.push("Devoir non lu".into()),
        None => {}
    }
    let mut dl = vec![];
    if row.ready > 0 {
        dl.push(format!("{} prête{}", row.ready, if row.ready > 1 { "s" } else { "" }));
    }
    if let Some(j) = &row.job {
        match (&j.uuid, &j.paused) {
            (_, Some(why)) => dl.push(why.clone()),
            (Some(_), None) if j.total > 0 => dl.push(format!("1 en cours ({} %)", (j.done * 100 / j.total).min(100))),
            _ => {}
        }
    }
    if row.bytes > 0 {
        dl.push(util::fmt_size(row.bytes as i64));
    }
    if !dl.is_empty() {
        parts.push(format!("{} {}", ic::CLOUD_CHECK, dl.join(" · ")));
    }
    if row.pending > 0 {
        parts.push(plural(row.pending, "modification en attente", "modifications en attente"));
    }
    if !row.auto {
        parts.push("Relève manuelle".into());
    }
    let line2 = if parts.is_empty() { "Pas encore relevé".to_string() } else { parts.join(" · ") };
    let max_chars = ((width - 58.0 - 150.0) / 6.2).max(20.0) as usize;
    painter.text(pos2(left, rect.top() + 35.0), Align2::LEFT_TOP, util::truncate(&line2, max_chars), FontId::proportional(12.0), c.text2);

    // À droite : demandes de review en attente, chevron.
    let mut x = rect.right() - 16.0;
    painter.text(pos2(x, rect.center().y), Align2::RIGHT_CENTER, ic::CARET_RIGHT, FontId::proportional(14.0), c.text3);
    x -= 22.0;
    if s.requests > 0 {
        let label = plural(s.requests, "demande", "demandes");
        let g = painter.layout_no_wrap(label, FontId::new(11.5, theme::bold_family()), Color32::WHITE);
        let chip = Rect::from_min_size(pos2(x - g.size().x - 16.0, rect.center().y - g.size().y / 2.0 - 3.0), g.size() + vec2(16.0, 6.0));
        painter.rect_filled(chip, Rounding::same(chip.height() / 2.0), c.accent);
        painter.galley(chip.min + vec2(8.0, 3.0), g, Color32::WHITE);
    }
    let tip = if row.auto {
        "Ouvrir ses vidéos"
    } else {
        "Ouvrir ses vidéos. Relève manuelle : le joueur doit accepter ce coach (« Toujours accepter ») pour la relève automatique."
    };
    resp.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Réglages coach : téléchargement à l'avance, place maximale.
pub(super) fn settings_group(ui: &mut Ui, d: &mut Settings, width: f32) {
    let n = offline::cached_count();
    if offline::peer_count() == 0 && n == 0 {
        return;
    }
    let footer = "Les vidéos téléchargées se regardent même quand le PC du joueur est éteint. Les demandes de review et les vidéos choisies sont toujours téléchargées. Au-delà de la place maximale, les plus anciennes déjà analysées partent d'abord.";
    theme::group(ui, "Coach : vidéos hors ligne", Some(footer), width, |g| {
        g.row("Télécharger à l'avance les nouvelles parties", Some("Parties du mois pas encore analysées"), |ui| {
            theme::toggle(ui, &mut d.coach_auto_download);
        });
        g.row("Place maximale", None, |ui| {
            ui.label(theme::secondary(format!("{:.0} Go", d.coach_cache_gb), 12.0));
            ui.add(egui::Slider::new(&mut d.coach_cache_gb, 2.0..=500.0).logarithmic(true).show_value(false));
        });
        let used = format!("{} · {}", util::fmt_size(offline::used_bytes() as i64), plural(n, "vidéo", "vidéos"));
        g.row("Place utilisée", Some(&used), |ui| {
            let id = egui::Id::new("offline-clear-confirm");
            let confirm = ui.data(|m| m.get_temp::<bool>(id)).unwrap_or(false);
            if confirm {
                if theme::button(ui, Kind::Destructive, None, "Confirmer").clicked() {
                    std::thread::spawn(offline::clear_all);
                    ui.data_mut(|m| m.insert_temp(id, false));
                }
                if theme::button(ui, Kind::Secondary, None, "Annuler").clicked() {
                    ui.data_mut(|m| m.insert_temp(id, false));
                }
            } else {
                ui.add_enabled_ui(n > 0, |ui| {
                    if theme::button(ui, Kind::Secondary, None, "Vider le cache").clicked() {
                        ui.data_mut(|m| m.insert_temp(id, true));
                    }
                });
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::ReviewRequest;

    fn video(uuid: &str, kind: &str, created_ms: f64) -> VideoRow {
        VideoRow {
            uuid: uuid.into(),
            kind: kind.into(),
            created_ms,
            duration: 1.0,
            path: String::new(),
            size: 1,
            name: None,
            game: None,
            favorite: false,
            recycled_ms: None,
            start_ms: None,
        }
    }

    fn review(video: &str, done_ms: f64, homework: &str, read: bool) -> crate::db::Review {
        crate::db::Review {
            video: video.into(),
            coach_id: "c".into(),
            coach_name: String::new(),
            done_ms,
            seen: false,
            homework: homework.into(),
            homework_read: read,
            homework_kept: None,
        }
    }

    #[test]
    fn summarizes_a_player() {
        let now = 100.0 * DAY_MS;
        let lib = Library {
            videos: vec![
                video("a", "recording", now - 5.0 * DAY_MS),
                video("b", "recording", now - 3.0 * DAY_MS),
                video("c", "recording", now - DAY_MS),
                video("d", "clip", now - DAY_MS),
                video("e", "recording", now - 2.5 * DAY_MS),
            ],
            reviews: vec![review("a", now - 4.0 * DAY_MS, "ward", true), review("b", now - 2.0 * DAY_MS, "farm", false)],
            requests: vec![
                ReviewRequest { video: "c".into(), question: String::new(), created_ms: now, to: vec![] },
                ReviewRequest { video: "supprimée".into(), question: String::new(), created_ms: now, to: vec![] },
            ],
            ..Default::default()
        };
        let s = summarize(&lib, now);
        // Depuis la dernière analyse (il y a 2 j) : seule « c » est nouvelle (« e » est plus ancienne).
        assert_eq!(s, Summary { videos: 5, requests: 1, new_games: 1, last_review: Some(now - 2.0 * DAY_MS), homework_read: Some(false) });
        // Sans analyse : les parties du mois.
        let s = summarize(&Library { videos: lib.videos.clone(), ..Default::default() }, now);
        assert_eq!((s.new_games, s.last_review, s.homework_read), (4, None, None));
    }

    #[test]
    fn ago_labels() {
        let now = 10.0 * DAY_MS;
        assert_eq!(ago(now - 10_000.0, now), "à l'instant");
        assert_eq!(ago(now - 5.0 * 60_000.0, now), "il y a 5 min");
        assert_eq!(ago(now - 3.0 * 3_600_000.0, now), "il y a 3 h");
        assert_eq!(ago(now - 1.5 * DAY_MS, now), "hier");
        assert_eq!(ago(now - 4.0 * DAY_MS, now), "il y a 4 j");
    }
}
