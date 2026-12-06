//! Regarder ensemble : le coach et le joueur voient la même vidéo au même
//! moment, chacun peut mettre en pause, se déplacer, pointer et dessiner.
//!
//! Celui qui agit envoie la position ; l'autre se recale s'il est à plus de
//! 0,3 s. Le coach garde la main : pendant 1 s après une action du coach, les
//! actions du joueur sont ignorées chez lui (le joueur se recale ensuite sur
//! le coach). Le coach envoie aussi sa position toutes les 2 s pendant la
//! lecture pour corriger les petites dérives.

use super::*;
use crate::annotate;
use crate::remote::LiveMsg;

/// Écart toléré avant de se recaler sur l'autre.
const TOLERANCE: f64 = 0.3;
/// Le coach garde la main pendant ce délai après une de ses actions.
const COACH_PRIORITY: Duration = Duration::from_secs(1);
/// Rappel de la position par le coach pendant la lecture.
const HEARTBEAT: Duration = Duration::from_secs(2);
/// Une action récente ne se fait pas écraser par un rappel en retard.
const HEARTBEAT_GRACE: Duration = Duration::from_millis(1500);
/// Pas plus d'un état ou d'un pointeur par intervalle.
const STATE_EVERY: Duration = Duration::from_millis(120);
const POINTER_EVERY: Duration = Duration::from_millis(50);
/// Pointeur de l'autre masqué s'il ne bouge plus.
const POINTER_TIMEOUT: Duration = Duration::from_secs(4);
const LASER_LIFE: Duration = Duration::from_millis(900);

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Role {
    Coach,
    Player,
}

pub(super) struct Live {
    pub(super) role: Role,
    /// Nom et identité de l'autre.
    pub(super) with: String,
    peer: String,
    pub(super) uuid: String,
    /// Coach : en attente de la réponse du joueur.
    pub(super) waiting: bool,
    out_seq: u64,
    in_state: u64,
    in_ptr: u64,
    seen_actions: u64,
    last_action: Instant,
    dirty: bool,
    last_state: Instant,
    last_ptr: Instant,
    sent_ptr: Option<[f32; 2]>,
    /// Pointeur de l'autre et traînée de son laser.
    ptr: Option<([f32; 2], Instant)>,
    trail: Vec<([f32; 2], Instant)>,
}

impl Live {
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

    fn seq(&mut self) -> u64 {
        self.out_seq += 1;
        self.out_seq
    }
}

/// Version du protocole : identifiant de connexion encodé dans `peer`.
fn same_peer(live: &Live, from: &str) -> bool {
    live.peer == from
}

impl App {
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

    /// Coach : propose au joueur de regarder la vidéo ouverte ensemble.
    pub(super) fn live_start(&mut self, v: &VideoRow) {
        let Some(s) = self.coach.remote.clone() else { return };
        let with = s.name.lock().unwrap().clone();
        self.live = Some(Live::new(Role::Coach, with, s.id.clone(), v.uuid.clone(), true));
        s.live_start(&v.uuid);
    }

    /// Quitte le visionnage ensemble et prévient l'autre.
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

    /// Joueur : proposition reçue d'un coach.
    pub(super) fn live_request(&mut self, id: String, name: String, uuid: String) {
        self.live_requests.retain(|(i, ..)| *i != id);
        self.live_requests.push((id, name, uuid));
        if !window::is_visible() && !window::hidden_for_game() {
            window::show();
        }
    }

    /// Joueur : accepte et ouvre la vidéo proposée.
    fn live_accept(&mut self, id: String, name: String, uuid: String) {
        let Some(v) = self.videos.iter().find(|v| v.uuid == uuid && !v.recycled()).cloned() else {
            host::live_answer(&id, false);
            self.toast("Vidéo introuvable".into(), true);
            return;
        };
        if self.live.is_some() {
            self.live_stop();
        }
        host::live_answer(&id, true);
        self.open_player(v);
        if let Some(pl) = self.player.as_mut() {
            pl.set_paused(true);
        }
        let mut l = Live::new(Role::Player, name, id, uuid, false);
        // Le joueur attend la position du coach : rien à envoyer au départ.
        l.dirty = false;
        l.seen_actions = self.player.as_ref().map(|p| p.actions).unwrap_or(0);
        self.live = Some(l);
    }

    /// Message de l'autre.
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
                self.toast(format!("{name} regarde avec toi"), false);
            }
            LiveMsg::Refused { why } if l.waiting => {
                let name = l.with.clone();
                self.live = None;
                let msg = if why.is_empty() { format!("{name} n'a pas accepté") } else { why };
                self.toast(msg, true);
            }
            LiveMsg::Stop => {
                let name = l.with.clone();
                self.live = None;
                self.toast(format!("{name} a quitté le visionnage ensemble"), false);
            }
            LiveMsg::State { seq, uuid, at, paused, hb } => {
                if seq <= l.in_state || l.waiting {
                    return;
                }
                l.in_state = seq;
                let recent = l.last_action.elapsed();
                if l.role == Role::Coach && recent < COACH_PRIORITY {
                    return;
                }
                if hb && recent < HEARTBEAT_GRACE {
                    return;
                }
                if uuid != l.uuid || !at.is_finite() || at < 0.0 {
                    return; // instant illisible : ignoré (L4)
                }
                let Some(pl) = self.player.as_mut() else { return };
                if self.player_video.as_ref().is_none_or(|v| v.uuid != uuid) {
                    return;
                }
                pl.set_paused(paused);
                if (pl.position() - at).abs() > TOLERANCE || (paused && (pl.shown - at).abs() > 0.05) {
                    pl.seek(at);
                }
                l.seen_actions = pl.actions;
            }
            LiveMsg::Pointer { seq, p, laser } => {
                if seq <= l.in_ptr {
                    return;
                }
                l.in_ptr = seq;
                let valid = p.filter(|q| q.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
                l.ptr = valid.map(|q| (q, Instant::now()));
                match valid {
                    Some(q) if laser => l.trail.push((q, Instant::now())),
                    _ => l.trail.clear(),
                }
            }
            LiveMsg::Annot { a } => {
                if self.player_video.as_ref().is_some_and(|v| v.uuid == a.video) && !self.ann.list.iter().any(|x| x.id == a.id) {
                    self.ann.list.push(a);
                }
            }
            LiveMsg::Unannot { id } => self.ann.list.retain(|x| x.id != id),
            _ => {}
        }
    }

    /// Joueur : une annotation dessinée chez soi part chez le coach.
    pub(super) fn live_annotated(&self, a: &crate::annotate::Annotation) {
        if self.live.as_ref().is_some_and(|l| l.role == Role::Player && !l.waiting && l.uuid == a.video) {
            self.live_send(LiveMsg::Annot { a: a.clone() });
        }
    }

    pub(super) fn live_unannotated(&self, video: &str, id: &str) {
        if self.live.as_ref().is_some_and(|l| l.role == Role::Player && !l.waiting && l.uuid == video) {
            self.live_send(LiveMsg::Unannot { id: id.to_string() });
        }
    }

    /// À chaque image du lecteur : envoie ses actions et son pointeur, affiche
    /// celui de l'autre.
    pub(super) fn live_frame(&mut self, ui: &Ui, vr: Rect, pl: &Player, v: &VideoRow) {
        let Some(l) = self.live.as_mut() else { return };
        if l.uuid != v.uuid {
            return;
        }
        if l.waiting {
            return;
        }
        let mut out = Vec::new();
        // Actions locales (saut, pause, image par image…).
        if pl.actions != l.seen_actions {
            l.seen_actions = pl.actions;
            l.last_action = Instant::now();
            l.dirty = true;
        }
        // Pas de rappel pendant un chargement : la position y est figée.
        let beat = l.role == Role::Coach && !pl.paused && !pl.is_buffering() && l.last_state.elapsed() >= HEARTBEAT;
        if (l.dirty || beat) && l.last_state.elapsed() >= STATE_EVERY {
            let hb = !l.dirty;
            l.dirty = false;
            l.last_state = Instant::now();
            let seq = l.seq();
            out.push(LiveMsg::State { seq, uuid: v.uuid.clone(), at: pl.position(), paused: pl.paused, hb });
        }
        // Pointeur : position relative sur l'image, laser si on dessine au laser.
        let hover = ui.input(|i| i.pointer.hover_pos()).filter(|p| vr.contains(*p)).map(|p| annotate::to_rel(vr, p));
        let laser = self.ann.drawing.as_ref().is_some_and(|d| d.is_laser()) && ui.input(|i| i.pointer.primary_down());
        if hover != l.sent_ptr && l.last_ptr.elapsed() >= POINTER_EVERY {
            l.sent_ptr = hover;
            l.last_ptr = Instant::now();
            let seq = l.seq();
            out.push(LiveMsg::Pointer { seq, p: hover, laser });
        }
        // Pointeur et laser de l'autre.
        let painter = ui.painter_at(vr);
        let color = Color32::from_rgb(0x0A, 0x84, 0xFF);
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
            let g = painter.layout_no_wrap(l.with.clone(), FontId::new(11.5, theme::bold_family()), Color32::WHITE);
            let tag = Rect::from_min_size(c + vec2(10.0, 6.0), g.size()).expand2(vec2(6.0, 2.0));
            painter.rect_filled(tag, Rounding::same(6.0), color);
            painter.galley(tag.min + vec2(6.0, 2.0), g, Color32::WHITE);
        }
        if !l.trail.is_empty() || l.ptr.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(33));
        }
        // Rester réactif aux messages de l'autre même sans bouger la souris.
        ui.ctx().request_repaint_after(Duration::from_millis(100));
        for m in out {
            self.live_send(m);
        }
    }

    /// Boutons de la barre du lecteur : « Regarder ensemble » ou l'état du direct.
    pub(super) fn live_toolbar(&mut self, ui: &mut Ui, v: &VideoRow) {
        let c = p();
        match &self.live {
            Some(l) if l.uuid == v.uuid => {
                if theme::button(ui, Kind::Secondary, Some(ic::SIGN_OUT), "Quitter").clicked() {
                    self.live_stop();
                    return;
                }
                let text = if l.waiting { format!("En attente de {}…", l.with) } else { format!("En direct avec {}", l.with) };
                ui.label(RichText::new(text).size(12.0).color(c.text));
                ui.label(RichText::new(icf::CIRCLE).size(9.0).color(if l.waiting { c.text2 } else { Color32::from_rgb(0xFF, 0x45, 0x3A) }));
            }
            _ if is_remote(v) => {
                let connected = self.coach.remote.as_ref().is_some_and(|s| s.status() == client::Status::Connected);
                if connected && theme::button(ui, Kind::Secondary, Some(ic::USERS), "Regarder ensemble").on_hover_text("Le joueur voit la même chose que toi, en même temps").clicked() {
                    let v = v.clone();
                    self.live_start(&v);
                }
            }
            _ => {}
        }
    }

    /// Joueur : fenêtre de proposition. Renvoie vrai si elle est affichée.
    pub(super) fn live_dialog_ui(&mut self, ctx: &egui::Context) -> bool {
        let Some((id, name, uuid)) = self.live_requests.first().cloned() else { return false };
        let c = p();
        let title = self.videos.iter().find(|v| v.uuid == uuid).map(|v| self.title_of(v)).unwrap_or_default();
        let mut answer = None;
        coach::sheet(ctx, "live-request", 400.0, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(ic::USERS).size(20.0).color(c.accent));
                ui.label(theme::bold(format!("{name} veut regarder avec toi"), 16.0));
            });
            ui.add_space(6.0);
            ui.label(theme::secondary(format!("« {title} »"), 12.5));
            ui.add_space(4.0);
            ui.label(theme::secondary("Vous verrez la même image en même temps. Chacun peut mettre en pause, se déplacer, pointer et dessiner.", 12.0));
            ui.add_space(16.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::button(ui, Kind::Primary, None, "Regarder ensemble").clicked() {
                    answer = Some(true);
                }
                if theme::button(ui, Kind::Secondary, None, "Refuser").clicked() {
                    answer = Some(false);
                }
            });
        });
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

    /// La proposition n'attend plus de réponse (expirée, coach parti).
    pub(super) fn live_request_closed(&mut self, id: &str) {
        self.live_requests.retain(|(i, ..)| i != id);
    }

    /// Coach : la connexion au joueur est perdue.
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
