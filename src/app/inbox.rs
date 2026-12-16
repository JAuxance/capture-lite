//! Coach side: videos downloaded ahead of time (reviewing without the player's
//! PC being on) and the background poll of every followed player.
//!
//! The poll visits each followed player in the background: one connection at a
//! time, spaced out, every 15 minutes (and right away when a player signals a
//! review request). It fetches the library (kept on disk), starts the priority
//! downloads, keeps the session for as long as they last, then closes it. A
//! player accepts only one connection per coach: the poll and the player's
//! library view hand the same session to each other, never two.
//!
//! The download cache itself lives in `crate::remote::offline`; this file only
//! drives it and draws its UI.

use super::*;
use crate::remote::client::{Session, Status as Link};
use crate::remote::{offline, Library};

/// Interval between two polls of the same followed player.
const POLL_EVERY: Duration = Duration::from_secs(15 * 60);
/// At most one new poll connection per this interval.
const START_GAP: Duration = Duration::from_secs(10);
/// Player open but offline: delay before a new, silent attempt.
const RETRY_CURRENT: Duration = Duration::from_secs(120);
/// How long the poll waits for the player's approval before giving up (the
/// player sees a prompt: it must not be shown again and again).
const ASK_LIMIT: Duration = Duration::from_secs(4);

/// A poll session (not the one of the player currently open).
struct Bg {
    /// The session to the player.
    s: Arc<Session>,
    /// When the session was opened or handed over to the inbox.
    since: Instant,
    /// When the session was first seen waiting for the player's approval.
    waiting: Option<Instant>,
    /// When the session was first seen connected.
    connected: Option<Instant>,
    /// Opened by the poll: keep it until the library has been received.
    need_library: bool,
}

/// Inbox state kept on `App`.
#[derive(Default)]
pub(super) struct InboxUi {
    /// Background sessions, by player id.
    bg: HashMap<String, Bg>,
    /// Session handed back to `follow` during this frame (do not close it).
    taken: Option<Arc<Session>>,
    /// When each player is due for their next poll.
    next: HashMap<String, Instant>,
    /// When the last poll connection was started (see `START_GAP`).
    last_start: Option<Instant>,
    /// Followed players, as (id, name).
    peers: Vec<(String, String)>,
    /// When `peers` was last read from the database.
    peers_at: Option<Instant>,
    /// Reconnections started by the poll: their failures stay silent.
    quiet: HashSet<String>,
    /// Pending review requests per player, with the version of the offline
    /// cache they were computed from.
    summaries: Option<(u64, HashMap<String, usize>)>,
}

/// Pending review requests in a library, counted per video and only for
/// videos that still exist.
pub(super) fn pending_requests(lib: &Library) -> usize {
    let ids: HashSet<&str> = lib.videos.iter().map(|v| v.uuid.as_str()).collect();
    lib.requests.iter().map(|r| r.video.as_str()).filter(|v| ids.contains(v)).collect::<HashSet<_>>().len()
}

impl App {
    // ---------------------------------------------------------------- Background poll

    /// Handle the network threads use to send events back to the UI.
    fn inbox_notify(&self) -> remote::Notify {
        remote::Notify(self.shared.lock().unwrap().events_tx())
    }

    /// My display name, falling back to the app name when none is set.
    fn inbox_my_name(&self) -> String {
        let n = self.settings.display_name.trim();
        if n.is_empty() { util::APP_NAME.into() } else { n.to_string() }
    }

    /// Called on every frame (downloads, poll of the followed players).
    pub(super) fn inbox_tick(&mut self) {
        let now = Instant::now();
        offline::configure(self.settings.coach_auto_download, self.settings.coach_cache_gb);
        // The video being watched is downloaded first.
        let playing = match (&self.player_video, &self.coach.remote) {
            (Some(v), Some(s)) if is_remote(v) => Some((s.id.clone(), v.uuid.clone())),
            _ => None,
        };
        offline::set_playing(playing.as_ref().map(|(p, u)| (p.as_str(), u.as_str())));
        self.inbox.taken = None;
        // The peers rarely change: re-read them every few seconds only.
        if self.inbox.peers_at.is_none_or(|t| now.duration_since(t) > Duration::from_secs(3)) {
            self.inbox.peers_at = Some(now);
            self.inbox.peers = self.db.coach_peers();
            offline::set_peer_count(self.inbox.peers.len());
            for (i, (id, _)) in self.inbox.peers.iter().enumerate() {
                // First poll shortly after launch, staggered between players.
                self.inbox.next.entry(id.clone()).or_insert(now + Duration::from_secs(15) + START_GAP * i as u32);
            }
        }
        self.inbox_supervise(now);
        self.inbox_schedule(now);
    }

    /// Watches the open sessions: remembers whether each player lets us in
    /// without asking, and closes the poll sessions that are done or failed.
    fn inbox_supervise(&mut self, now: Instant) {
        // Player open in the library: note whether approval was asked, and plan a
        // new attempt if they are offline.
        if let Some(s) = self.coach.remote.clone() {
            match s.status() {
                Link::Connected => {
                    self.inbox.quiet.remove(&s.id);
                    // Automatic polls are only allowed for players who accepted this
                    // coach for good (no prompt was shown).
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
                    // The player no longer knows this coach: do not ask again.
                    if now.duration_since(*b.waiting.get_or_insert(now)) > ASK_LIMIT {
                        offline::set_auto(id, false);
                        close.push(id.clone());
                    }
                }
                Link::Connecting => {
                    // A connection attempt that takes over a minute is abandoned.
                    if now.duration_since(b.since) > Duration::from_secs(60) {
                        close.push(id.clone());
                    }
                }
                Link::Connected => {
                    let c = *b.connected.get_or_insert(now);
                    offline::set_auto(id, !b.s.asked());
                    let loaded = !b.need_library || offline::loaded_since(id, b.since);
                    // Done once the library has arrived and nothing is downloading or
                    // waiting to be sent; the 3 s grace lets the downloads start.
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

    /// Starts the next due poll, one at a time.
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
        // This player is the one open in the library: reuse that session.
        if let Some(s) = self.coach.remote.clone().filter(|s| s.id == id) {
            match s.status() {
                Link::Connected => s.refresh(),
                Link::Lost | Link::Failed(_) => {
                    self.inbox.quiet.insert(id);
                    s.reconnect();
                }
                // In progress, or refused by the player: the coach decides.
                _ => {}
            }
            return;
        }
        if let Ok(s) = client::connect(&id, self.inbox_my_name(), self.inbox_notify()) {
            self.inbox.bg.insert(id, Bg { s, since: now, waiting: None, connected: None, need_library: true });
        }
    }

    /// For `follow`: a session already connected to this player, to be reused
    /// (the player accepts only one connection per coach).
    pub(super) fn inbox_take_session(&mut self, id: &str) -> Option<Arc<client::Session>> {
        let s = match self.inbox.bg.remove(id) {
            Some(b) => b.s,
            None => self.coach.remote.clone().filter(|s| s.id == id)?,
        };
        if s.is_closing() {
            return None;
        }
        // Explicit request from the coach: try again, and let errors show.
        self.inbox.quiet.remove(id);
        let st = s.status();
        if st != Link::Connected && !st.busy() {
            s.reconnect();
        }
        self.inbox.taken = Some(s.clone());
        Some(s)
    }

    /// The coach leaves this player: the inbox keeps the session for as long as
    /// downloads or pending writes need it.
    pub(super) fn inbox_release_session(&mut self, s: Arc<client::Session>) {
        // Just handed to `follow` this frame: it is still in use.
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

    /// "Forget this player": session closed, cache deleted.
    pub(super) fn inbox_forget(&mut self, id: &str) {
        if let Some(b) = self.inbox.bg.remove(id) {
            b.s.disconnect();
        }
        self.inbox.next.remove(id);
        self.inbox.quiet.remove(id);
        self.inbox.peers.retain(|(i, _)| i != id);
        offline::forget(id);
    }

    /// Whether a status change of this player's session comes from a
    /// reconnection started by the poll, and must not show a message.
    pub(super) fn inbox_quiet(&self, id: &str) -> bool {
        self.inbox.quiet.contains(id)
    }

    // ---------------------------------------------------------------- Offline playback

    /// The remote video can be played without the player (full local copy).
    pub(super) fn offline_playable(&self, v: &VideoRow) -> bool {
        is_remote(v) && self.coach.remote.as_ref().is_some_and(|s| offline::is_local(&s.id, &v.uuid))
    }

    /// Opening a remote video that is not downloaded while the player is
    /// offline: refused with a message. Returns true when it was blocked.
    pub(super) fn offline_blocked(&mut self, v: &VideoRow) -> bool {
        let Some(s) = self.coach.remote.clone().filter(|_| is_remote(v)) else { return false };
        if s.status() == Link::Connected || offline::is_local(&s.id, &v.uuid) {
            return false;
        }
        self.toast(tr("Video not downloaded: the player is offline").into(), true);
        true
    }

    /// Icons at the bottom left of the thumbnail (downloaded…).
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

    /// Thumbnail of a remote video: download progress, "Not downloaded" when
    /// offline, and the Download / Delete local copy menu.
    pub(super) fn offline_tile(&mut self, ui: &Ui, resp: &egui::Response, trect: Rect, v: &VideoRow) {
        let Some(s) = self.coach.remote.clone().filter(|_| is_remote(v)) else { return };
        let painter = ui.painter();
        let local = offline::is_local(&s.id, &v.uuid);
        if let Some(f) = offline::progress(&s.id, &v.uuid) {
            // Thin progress bar along the bottom edge of the thumbnail.
            let bar = Rect::from_min_size(pos2(trect.left() + 8.0, trect.bottom() - 4.0), vec2(trect.width() - 16.0, 3.0));
            painter.rect_filled(bar, Rounding::same(1.5), Color32::from_white_alpha(70));
            painter.rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * f.clamp(0.0, 1.0), 3.0)), Rounding::same(1.5), Color32::WHITE);
        }
        let connected = s.status() == Link::Connected;
        if !connected && !local {
            painter.rect_filled(trect, Rounding::same(8.0), Color32::from_black_alpha(150));
            painter.text(trect.center(), Align2::CENTER_BOTTOM, ic::CLOUD_SLASH, FontId::proportional(22.0), Color32::from_white_alpha(220));
            painter.text(trect.center() + vec2(0.0, 4.0), Align2::CENTER_TOP, tr("Not downloaded"), FontId::new(12.0, theme::bold_family()), Color32::from_white_alpha(220));
        }
        let mut open_stats = false;
        let has_stats = self.match_game_id_of(v).is_some();
        resp.context_menu(|ui| {
            crate::theme::menu_style(ui);
            if has_stats {
                if ui.button(format!("{}  {}", ic::CHART_BAR, tr("Match stats"))).clicked() {
                    open_stats = true;
                    ui.close_menu();
                }
                ui.separator();
            }
            let busy = offline::progress(&s.id, &v.uuid).is_some() || offline::is_pinned(&s.id, &v.uuid);
            if local {
                // The copy being played cannot be deleted from under the player.
                let playing = self.player_video.as_ref().is_some_and(|p| p.uuid == v.uuid);
                if ui.add_enabled(!playing, egui::Button::new(tr("Delete local copy"))).clicked() {
                    offline::remove_local(&s.id, &v.uuid);
                    ui.close_menu();
                }
            } else if busy {
                if ui.button(tr("Cancel download")).clicked() {
                    offline::remove_local(&s.id, &v.uuid);
                    ui.close_menu();
                }
            } else if ui.add_enabled(connected, egui::Button::new(tr("Download"))).on_disabled_hover_text(tr("The player is offline")).clicked() {
                offline::pin(&s, &v.uuid);
                ui.close_menu();
            }
        });
        if open_stats {
            self.open_match_stats(v);
        }
    }

    /// Player toolbar of a remote video: state of the local copy, "Download".
    pub(super) fn offline_toolbar(&mut self, ui: &mut Ui, v: &VideoRow) {
        let Some(s) = self.coach.remote.clone().filter(|_| is_remote(v)) else { return };
        if offline::is_local(&s.id, &v.uuid) {
            theme::icon_button(ui, ic::CLOUD_CHECK, true, tr("Downloaded: playable even without the player"));
        } else if let Some(f) = offline::progress(&s.id, &v.uuid) {
            theme::button(ui, Kind::Plain, Some(ic::CLOUD_ARROW_DOWN), &format!("{}%", (f * 100.0) as u32)).on_hover_text(tr("Downloading"));
        } else if offline::is_pinned(&s.id, &v.uuid) {
            theme::icon_button(ui, ic::CLOUD_ARROW_DOWN, false, tr("Download queued"));
        } else if s.status() == Link::Connected
            && theme::icon_button(ui, ic::DOWNLOAD_SIMPLE, false, tr("Download: to watch it even without the player")).clicked()
        {
            offline::pin(&s, &v.uuid);
        }
    }

    /// The player's library without a connection: last list received, with the
    /// downloaded videos playable.
    pub(super) fn offline_library(&mut self, ui: &mut Ui, s: &Arc<Session>, rows: Vec<VideoRow>) {
        let c = p();
        let (ready, _) = offline::peer_usage(&s.id);
        let pending = offline::pending(&s.id);
        // Singular up to 1, as in French.
        let mut text = if s.status().busy() {
            tr("Connecting to the player… Downloaded videos can already be played.").to_string()
        } else if ready > 1 {
            trf("Player offline. {n} downloaded videos playable without them.", &[("n", &ready)])
        } else {
            trf("Player offline. {n} downloaded video playable without them.", &[("n", &ready)])
        };
        if pending > 0 {
            text.push(' ');
            text.push_str(&if pending > 1 {
                trf("{n} changes will be sent on reconnection.", &[("n", &pending)])
            } else {
                trf("{n} change will be sent on reconnection.", &[("n", &pending)])
            });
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
            empty_state(ui, ic::CLOUD_SLASH, tr("No videos"), tr("Nothing has been received from this player yet."));
        } else {
            self.grid(ui, &rows);
        }
    }

    // ---------------------------------------------------------------- Review requests

    /// Pending review requests per followed player, from their last polled
    /// library (badge in the sidebar). Recomputed only when the offline cache
    /// changes version.
    pub(super) fn review_badges(&mut self) -> HashMap<String, usize> {
        let v = offline::version();
        if self.inbox.summaries.as_ref().is_none_or(|(ver, _)| *ver != v) {
            let map = self.inbox.peers.iter().map(|(id, _)| (id.clone(), offline::library(id).map(|l| pending_requests(&l)).unwrap_or(0))).collect();
            self.inbox.summaries = Some((v, map));
        }
        self.inbox.summaries.as_ref().map(|(_, m)| m.clone()).unwrap_or_default()
    }

    /// A player just signaled a request: poll their library right away (the
    /// request shows up in it and its video starts downloading).
    pub(super) fn inbox_poll_now(&mut self, id: &str) {
        self.inbox.next.insert(id.to_string(), Instant::now());
    }
}

/// Coach settings: download ahead of time, maximum space. Hidden until a
/// player is followed or something is cached.
pub(super) fn settings_group(ui: &mut Ui, d: &mut Settings, width: f32) {
    let n = offline::cached_count();
    if offline::peer_count() == 0 && n == 0 {
        return;
    }
    let footer = tr("Downloaded videos can be watched even when the player's PC is off. Review requests and the videos you pick are always downloaded. Beyond the maximum space, the oldest reviewed ones are removed first.");
    theme::group(ui, tr("Coach: offline videos"), Some(footer), width, |g| {
        g.row(tr("Download new games ahead of time"), Some(tr("This month's games not reviewed yet")), |ui| {
            theme::toggle(ui, &mut d.coach_auto_download);
        });
        g.row(tr("Maximum space"), None, |ui| {
            ui.label(theme::secondary(format!("{:.0} GB", d.coach_cache_gb), 12.0));
            theme::slider(ui, &mut d.coach_cache_gb, 2.0..=500.0, true);
        });
        let size = util::fmt_size(offline::used_bytes() as i64);
        let used = if n > 1 { trf("{size} · {n} videos", &[("size", &size), ("n", &n)]) } else { trf("{size} · {n} video", &[("size", &size), ("n", &n)]) };
        g.row(tr("Space used"), Some(&used), |ui| {
            // The two-step confirmation lives in egui's temporary memory: this is a
            // free function without access to `App`.
            let id = egui::Id::new("offline-clear-confirm");
            let confirm = ui.data(|m| m.get_temp::<bool>(id)).unwrap_or(false);
            if confirm {
                if theme::button(ui, Kind::Destructive, None, tr("Confirm")).clicked() {
                    // Deleting many files can be slow: keep it off the UI thread.
                    std::thread::spawn(offline::clear_all);
                    ui.data_mut(|m| m.insert_temp(id, false));
                }
                if theme::button(ui, Kind::Secondary, None, tr("Cancel")).clicked() {
                    ui.data_mut(|m| m.insert_temp(id, false));
                }
            } else {
                ui.add_enabled_ui(n > 0, |ui| {
                    if theme::button(ui, Kind::Secondary, None, tr("Clear cache")).clicked() {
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

    /// A minimal library row; only `uuid` matters to these tests.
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
            // Two requests for "c" count once; request for a deleted video: ignored.
            requests: vec![ask("c"), ask("c"), ask("deleted")],
            ..Default::default()
        };
        assert_eq!(pending_requests(&lib), 1);
        assert_eq!(pending_requests(&Library::default()), 0);
    }
}
