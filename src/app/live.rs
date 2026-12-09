//! Watch together: the coach and the player see the same video at the same
//! moment; either one can pause, seek, point and draw.
//!
//! Whoever acts sends their position; the other side resyncs when it is more
//! than 0.3 s away. The coach has priority: for 1 s after an action of the
//! coach, the player's actions are ignored on the coach's side (the player
//! then resyncs on the coach). The coach also sends their position every 2 s
//! during playback to correct small drifts.
//!
//! Messages are `remote::LiveMsg`s carried by the existing coach link: the
//! coach sends through `client::Session`, the player through `host`.

use super::*;
use crate::annotate;
use crate::remote::LiveMsg;

/// Position gap tolerated before resyncing on the other side.
const TOLERANCE: f64 = 0.3;
/// The coach keeps priority for this long after one of their actions.
const COACH_PRIORITY: Duration = Duration::from_secs(1);
/// Interval of the position reminder sent by the coach during playback.
const HEARTBEAT: Duration = Duration::from_secs(2);
/// A recent local action is not overwritten by a late reminder.
const HEARTBEAT_GRACE: Duration = Duration::from_millis(1500);
/// At most one playback state per this interval.
const STATE_EVERY: Duration = Duration::from_millis(120);
/// At most one pointer position per this interval.
const POINTER_EVERY: Duration = Duration::from_millis(50);
/// The other side's pointer is hidden once it has stopped moving this long.
const POINTER_TIMEOUT: Duration = Duration::from_secs(4);
/// Lifetime of one point of the other side's laser trail (same value as in
/// `draw`).
const LASER_LIFE: Duration = Duration::from_millis(900);

/// Which side of a watch-together session this app is on.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Role {
    /// The coach, watching a followed player's video.
    Coach,
    /// The player, owner of the video.
    Player,
}

/// A watch-together session.
pub(super) struct Live {
    /// Our side of the session.
    pub(super) role: Role,
    /// Display name of the other side.
    pub(super) with: String,
    /// Identity of the other side; messages from anyone else are ignored.
    peer: String,
    /// Uuid of the video watched together.
    pub(super) uuid: String,
    /// Coach: still waiting for the player's answer.
    pub(super) waiting: bool,
    /// Sequence number of the last message sent.
    out_seq: u64,
    /// Sequence number of the last playback state applied (older ones are
    /// dropped: the transport may reorder).
    in_state: u64,
    /// Sequence number of the last pointer message applied.
    in_ptr: u64,
    /// Value of `Player::actions` last seen, to detect local actions.
    seen_actions: u64,
    /// When the last local action happened.
    last_action: Instant,
    /// A playback state must be sent.
    dirty: bool,
    /// When the last playback state was sent.
    last_state: Instant,
    /// When the last pointer position was sent.
    last_ptr: Instant,
    /// Last pointer position sent (`None`: outside the video).
    sent_ptr: Option<[f32; 2]>,
    /// The other side's pointer, with the time it was received.
    ptr: Option<([f32; 2], Instant)>,
    /// Trail of the other side's laser.
    trail: Vec<([f32; 2], Instant)>,
}

impl Live {
    /// New session. The timers start in the past so the first state and pointer
    /// go out immediately.
    fn new(role: Role, with: String, peer: String, uuid: String, waiting: bool) -> Self {
        let long_ago = Instant::now() - Duration::from_secs(10);
        Self {
            role,
            with,
            peer,
            uuid,
            waiting,
            out_seq: 0,
            in_state: 0,
            in_ptr: 0,
            seen_actions: 0,
            last_action: long_ago,
            dirty: true,
            last_state: long_ago,
            last_ptr: long_ago,
            sent_ptr: None,
            ptr: None,
            trail: vec![],
        }
    }

    /// Next outgoing sequence number.
    fn seq(&mut self) -> u64 {
        self.out_seq += 1;
        self.out_seq
    }
}

/// Whether a message comes from the other side of this session. Kept as a
/// function because the connection identifier is encoded in `peer` and its
/// form depends on the protocol version.
fn same_peer(live: &Live, from: &str) -> bool {
    live.peer == from
}

impl App {
    /// Sends a message to the other side, over the link matching our role.
    fn live_send(&self, m: LiveMsg) {
        let Some(l) = &self.live else { return };
        match l.role {
            Role::Coach => {
                if let Some(s) = &self.coach.remote {
                    s.live(m);
                }
            }
            Role::Player => host::live_send(m),
        }
    }

    /// Coach: offers the player to watch the open video together.
    pub(super) fn live_start(&mut self, v: &VideoRow) {
        let Some(s) = self.coach.remote.clone() else { return };
        let with = s.name.lock().unwrap().clone();
        self.live = Some(Live::new(Role::Coach, with, s.id.clone(), v.uuid.clone(), true));
        s.live_start(&v.uuid);
    }

    /// Leaves the watch-together session and tells the other side.
    pub(super) fn live_stop(&mut self) {
        let Some(l) = self.live.take() else { return };
        match l.role {
            Role::Coach => {
                if let Some(s) = &self.coach.remote {
                    s.live(LiveMsg::Stop);
                }
            }
            Role::Player => host::live_stop(),
        }
    }

    /// Player: an offer was received from a coach. A newer offer from the same
    /// coach replaces the previous one.
    pub(super) fn live_request(&mut self, id: String, name: String, uuid: String) {
        self.live_requests.retain(|(i, ..)| *i != id);
        self.live_requests.push((id, name, uuid));
        // Bring the window up to show the dialog, but never over a game.
        if !window::is_visible() && !window::hidden_for_game() {
            window::show();
        }
    }

    /// Player: accepts and opens the offered video.
    fn live_accept(&mut self, id: String, name: String, uuid: String) {
        let Some(v) = self.videos.iter().find(|v| v.uuid == uuid && !v.recycled()).cloned() else {
            host::live_answer(&id, false);
            self.toast(tr("Video not found").into(), true);
            return;
        };
        if self.live.is_some() {
            self.live_stop();
        }
        host::live_answer(&id, true);
        self.open_player(v);
        // Start paused: the coach's first state decides where playback begins.
        if let Some(pl) = self.player.as_mut() {
            pl.set_paused(true);
        }
        let mut l = Live::new(Role::Player, name, id, uuid, false);
        // The player waits for the coach's position: nothing to send at first.
        l.dirty = false;
        // Opening the player counts as actions; do not report them as ours.
        l.seen_actions = self.player.as_ref().map(|p| p.actions).unwrap_or(0);
        self.live = Some(l);
    }

    /// Handles a message from the other side.
    pub(super) fn live_event(&mut self, from: String, m: LiveMsg) {
        let Some(l) = self.live.as_mut() else { return };
        if !same_peer(l, &from) {
            return;
        }
        match m {
            LiveMsg::Accepted if l.waiting => {
                l.waiting = false;
                l.dirty = true;
                let name = l.with.clone();
                self.toast(trf("{name} is watching with you", &[("name", &name)]), false);
            }
            LiveMsg::Refused { why } if l.waiting => {
                let name = l.with.clone();
                self.live = None;
                let msg = if why.is_empty() { trf("{name} did not accept", &[("name", &name)]) } else { why };
                self.toast(msg, true);
            }
            LiveMsg::Stop => {
                let name = l.with.clone();
                self.live = None;
                self.toast(trf("{name} left the watch-together session", &[("name", &name)]), false);
            }
            LiveMsg::State { seq, uuid, at, paused, hb } => {
                // Stale or duplicate state, or we have not been accepted yet.
                if seq <= l.in_state || l.waiting {
                    return;
                }
                l.in_state = seq;
                let recent = l.last_action.elapsed();
                // Coach priority: the coach just acted, the player's state loses.
                if l.role == Role::Coach && recent < COACH_PRIORITY {
                    return;
                }
                // A reminder must not undo an action we just made.
                if hb && recent < HEARTBEAT_GRACE {
                    return;
                }
                if uuid != l.uuid || !at.is_finite() || at < 0.0 {
                    return; // unusable position: ignored (L4)
                }
                let Some(pl) = self.player.as_mut() else { return };
                if self.player_video.as_ref().is_none_or(|v| v.uuid != uuid) {
                    return;
                }
                pl.set_paused(paused);
                // While paused the frame on screen matters, so the tolerance is
                // much tighter than during playback.
                if (pl.position() - at).abs() > TOLERANCE || (paused && (pl.shown - at).abs() > 0.05) {
                    pl.seek(at);
                }
                // The seek and pause above are not local actions to send back.
                l.seen_actions = pl.actions;
            }
            LiveMsg::Pointer { seq, p, laser } => {
                if seq <= l.in_ptr {
                    return;
                }
                l.in_ptr = seq;
                // Positions are relative to the video: reject anything outside 0..=1.
                let valid = p.filter(|q| q.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
                l.ptr = valid.map(|q| (q, Instant::now()));
                match valid {
                    Some(q) if laser => l.trail.push((q, Instant::now())),
                    _ => l.trail.clear(),
                }
            }
            LiveMsg::Annot { a } => {
                // Only for the video on screen, and never twice.
                if self.player_video.as_ref().is_some_and(|v| v.uuid == a.video) && !self.ann.list.iter().any(|x| x.id == a.id) {
                    self.ann.list.push(a);
                }
            }
            LiveMsg::Unannot { id } => self.ann.list.retain(|x| x.id != id),
            _ => {}
        }
    }

    /// Player: an annotation drawn here is forwarded to the coach. (The coach's
    /// own annotations already travel through the session.)
    pub(super) fn live_annotated(&self, a: &crate::annotate::Annotation) {
        if self.live.as_ref().is_some_and(|l| l.role == Role::Player && !l.waiting && l.uuid == a.video) {
            self.live_send(LiveMsg::Annot { a: a.clone() });
        }
    }

    /// Player: an annotation deleted here is deleted on the coach's side too.
    pub(super) fn live_unannotated(&self, video: &str, id: &str) {
        if self.live.as_ref().is_some_and(|l| l.role == Role::Player && !l.waiting && l.uuid == video) {
            self.live_send(LiveMsg::Unannot { id: id.to_string() });
        }
    }

    /// On every frame of the player: sends our actions and pointer, and paints
    /// the other side's.
    pub(super) fn live_frame(&mut self, ui: &Ui, vr: Rect, pl: &Player, v: &VideoRow) {
        let Some(l) = self.live.as_mut() else { return };
        if l.uuid != v.uuid {
            return;
        }
        if l.waiting {
            return;
        }
        let mut out = Vec::new();
        // Local actions (seek, pause, frame step…).
        if pl.actions != l.seen_actions {
            l.seen_actions = pl.actions;
            l.last_action = Instant::now();
            l.dirty = true;
        }
        // No reminder while buffering: the position is frozen then.
        let beat = l.role == Role::Coach && !pl.paused && !pl.is_buffering() && l.last_state.elapsed() >= HEARTBEAT;
        if (l.dirty || beat) && l.last_state.elapsed() >= STATE_EVERY {
            // `hb` marks a plain reminder, which the receiver may ignore.
            let hb = !l.dirty;
            l.dirty = false;
            l.last_state = Instant::now();
            let seq = l.seq();
            out.push(LiveMsg::State { seq, uuid: v.uuid.clone(), at: pl.position(), paused: pl.paused, hb });
        }
        // Pointer: position relative to the picture; laser while drawing with it.
        let hover = ui.input(|i| i.pointer.hover_pos()).filter(|p| vr.contains(*p)).map(|p| annotate::to_rel(vr, p));
        let laser = self.ann.drawing.as_ref().is_some_and(|d| d.is_laser()) && ui.input(|i| i.pointer.primary_down());
        if hover != l.sent_ptr && l.last_ptr.elapsed() >= POINTER_EVERY {
            l.sent_ptr = hover;
            l.last_ptr = Instant::now();
            let seq = l.seq();
            out.push(LiveMsg::Pointer { seq, p: hover, laser });
        }
        // The other side's pointer and laser.
        let painter = ui.painter_at(vr);
        let color = p().accent;
        l.trail.retain(|(_, t)| t.elapsed() < LASER_LIFE);
        let w = annotate::width_for(vr);
        for pair in l.trail.windows(2) {
            let age = pair[1].1.elapsed().as_secs_f32() / LASER_LIFE.as_secs_f32();
            let col = color.gamma_multiply(1.0 - age);
            painter.line_segment([annotate::to_screen(vr, pair[0].0), annotate::to_screen(vr, pair[1].0)], Stroke::new(w * (1.0 - age * 0.5), col));
        }
        if let Some((p, _)) = l.ptr.filter(|(_, at)| at.elapsed() < POINTER_TIMEOUT) {
            let c = annotate::to_screen(vr, p);
            painter.circle_filled(c, 7.0, color.gamma_multiply(0.35));
            painter.circle_filled(c, 4.0, color);
            painter.circle_stroke(c, 4.0, Stroke::new(1.0_f32, Color32::WHITE));
            // Name tag next to the pointer.
            let g = painter.layout_no_wrap(l.with.clone(), FontId::new(11.5, theme::bold_family()), Color32::WHITE);
            let tag = Rect::from_min_size(c + vec2(10.0, 6.0), g.size()).expand2(vec2(6.0, 2.0));
            painter.rect_filled(tag, Rounding::same(6.0), color);
            painter.galley(tag.min + vec2(6.0, 2.0), g, Color32::WHITE);
        }
        // Animate the fading trail at about 30 fps.
        if !l.trail.is_empty() || l.ptr.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(33));
        }
        // Stay responsive to the other side's messages even when the mouse is still.
        ui.ctx().request_repaint_after(Duration::from_millis(100));
        for m in out {
            self.live_send(m);
        }
    }

    /// Player toolbar buttons: "Watch together", or the state of the session.
    pub(super) fn live_toolbar(&mut self, ui: &mut Ui, v: &VideoRow) {
        let c = p();
        match &self.live {
            Some(l) if l.uuid == v.uuid => {
                if theme::button(ui, Kind::Secondary, Some(ic::SIGN_OUT), tr("Leave")).clicked() {
                    self.live_stop();
                    return;
                }
                let text = if l.waiting { trf("Waiting for {name}…", &[("name", &l.with)]) } else { trf("Live with {name}", &[("name", &l.with)]) };
                ui.label(RichText::new(text).size(12.0).color(c.text));
                ui.label(RichText::new(icf::CIRCLE).size(9.0).color(if l.waiting { c.text2 } else { p().red }));
            }
            _ if is_remote(v) => {
                let connected = self.coach.remote.as_ref().is_some_and(|s| s.status() == client::Status::Connected);
                if connected && theme::button(ui, Kind::Secondary, Some(ic::USERS), tr("Watch together")).on_hover_text(tr("The player sees the same thing as you, at the same time")).clicked() {
                    let v = v.clone();
                    self.live_start(&v);
                }
            }
            _ => {}
        }
    }

    /// Player: the offer dialog. Returns true when it is displayed.
    pub(super) fn live_dialog_ui(&mut self, ctx: &egui::Context) -> bool {
        let Some((id, name, uuid)) = self.live_requests.first().cloned() else { return false };
        let c = p();
        let title = self.videos.iter().find(|v| v.uuid == uuid).map(|v| self.title_of(v)).unwrap_or_default();
        let mut answer = None;
        coach::sheet(ctx, "live-request", 400.0, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(ic::USERS).size(20.0).color(c.accent));
                ui.label(theme::bold(trf("{name} wants to watch with you", &[("name", &name)]), 16.0));
            });
            ui.add_space(6.0);
            ui.label(theme::secondary(format!("\"{title}\""), 12.5));
            ui.add_space(4.0);
            ui.label(theme::secondary(tr("You will both see the same picture at the same time. Either of you can pause, seek, point and draw."), 12.0));
            ui.add_space(16.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::button(ui, Kind::Primary, None, tr("Watch together")).clicked() {
                    answer = Some(true);
                }
                if theme::button(ui, Kind::Secondary, None, tr("Refuse")).clicked() {
                    answer = Some(false);
                }
            });
        });
        // Esc declines.
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            answer = Some(false);
        }
        if let Some(yes) = answer {
            self.live_requests.retain(|(i, ..)| *i != id);
            if yes {
                self.live_accept(id, name, uuid);
            } else {
                host::live_answer(&id, false);
            }
        }
        true
    }

    /// The offer no longer expects an answer (expired, coach gone).
    pub(super) fn live_request_closed(&mut self, id: &str) {
        self.live_requests.retain(|(i, ..)| i != id);
    }

    /// Coach: ends the session when the connection to the player is lost.
    pub(super) fn live_check_link(&mut self) {
        if self.live.as_ref().is_some_and(|l| l.role == Role::Coach) {
            let ok = self.coach.remote.as_ref().is_some_and(|s| s.status() == client::Status::Connected);
            if !ok {
                self.live = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_numbers_grow() {
        let mut l = Live::new(Role::Coach, "J".into(), "p".into(), "u".into(), false);
        assert_eq!(l.seq(), 1);
        assert_eq!(l.seq(), 2);
        assert!(same_peer(&l, "p") && !same_peer(&l, "q"));
    }
}
