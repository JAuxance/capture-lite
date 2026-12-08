//! Coach : vidéos téléchargées à l'avance (review sans le PC du joueur) et
//! relève en arrière-plan de tous les joueurs suivis.
//! (Périmètre de l'agent « Coach hors ligne ».)
//!
//! La relève passe voir chaque joueur suivi en arrière-plan : une connexion à la
//! fois, espacées, toutes les 15 minutes (et tout de suite quand un joueur
//! signale une demande de review). Elle
//! récupère la bibliothèque (gardée sur le disque), lance les téléchargements
//! prioritaires, garde la session tant qu'ils durent, puis la ferme. Le joueur
//! n'accepte qu'une connexion par coach : la relève et la vue du joueur se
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
    /// Joueurs suivis (id, nom).
    peers: Vec<(String, String)>,
    peers_at: Option<Instant>,
    /// Reconnexions lancées par la relève : leurs échecs restent silencieux.
    quiet: HashSet<String>,
    /// Demandes de review en attente par joueur (version du cache hors ligne).
    summaries: Option<(u64, HashMap<String, usize>)>,
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n > 1 { many } else { one })
}

/// Demandes de review en attente dans une bibliothèque (vidéo encore là).
pub(super) fn pending_requests(lib: &Library) -> usize {
    let ids: HashSet<&str> = lib.videos.iter().map(|v| v.uuid.as_str()).collect();
    lib.requests.iter().map(|r| r.video.as_str()).filter(|v| ids.contains(v)).collect::<HashSet<_>>().len()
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
            offline::set_peer_count(self.inbox.peers.len());
            for (i, (id, _)) in self.inbox.peers.iter().enumerate() {
                // Première relève peu après le lancement, échelonnée.
                self.inbox.next.entry(id.clone()).or_insert(now + Duration::from_secs(15) + START_GAP * i as u32);
            }
        }
        self.inbox_supervise(now);
        self.inbox_schedule(now);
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

    // ---------------------------------------------------------------- Demandes de review

    /// Demandes de review en attente par joueur suivi, d'après sa dernière
    /// bibliothèque relevée (pastille dans la barre latérale).
    pub(super) fn review_badges(&mut self) -> HashMap<String, usize> {
        let v = offline::version();
        if self.inbox.summaries.as_ref().is_none_or(|(ver, _)| *ver != v) {
            let map = self.inbox.peers.iter().map(|(id, _)| (id.clone(), offline::library(id).map(|l| pending_requests(&l)).unwrap_or(0))).collect();
            self.inbox.summaries = Some((v, map));
        }
        self.inbox.summaries.as_ref().map(|(_, m)| m.clone()).unwrap_or_default()
    }

    /// Un joueur vient de signaler une demande : on relève sa bibliothèque
    /// tout de suite (la demande y apparaît, sa vidéo part en téléchargement).
    pub(super) fn inbox_poll_now(&mut self, id: &str) {
        self.inbox.next.insert(id.to_string(), Instant::now());
    }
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

    #[test]
    fn counts_pending_requests_of_existing_videos() {
        let ask = |v: &str| ReviewRequest { video: v.into(), question: String::new(), created_ms: 1.0, to: vec![] };
        let lib = Library {
            videos: vec![video("a", "recording", 1.0), video("c", "recording", 2.0)],
            // Deux demandes pour « c » ne comptent qu'une fois ; vidéo supprimée : ignorée.
            requests: vec![ask("c"), ask("c"), ask("supprimée")],
            ..Default::default()
        };
        assert_eq!(pending_requests(&lib), 1);
        assert_eq!(pending_requests(&Library::default()), 0);
    }
}
