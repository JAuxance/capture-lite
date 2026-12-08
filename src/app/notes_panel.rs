//! Côté joueur : revue des morts, et repères sous la timeline des notes liées
//! au coaching (morts passées en revue, points clés du coach, questions d'une
//! demande de review). Les notes libres ne sont plus proposées : celles
//! écrites avant restent en base mais ne s'affichent plus.
//! (Périmètre de l'agent « Revue joueur ».)
//!
//! Les notes de la vidéo ouverte sont gardées en cache (`NotesUi::list`) :
//! rechargées à l'ouverture, après chaque modification et sur
//! `notes_changed`. Pour une vidéo distante (coach), elles viennent de la
//! session et sont relues au plus deux fois par seconde.

use super::*;
use crate::notes::{self, Note, NoteKind};

/// Nombre maximal de notes gardées pour une vidéo.
const MAX_SHOWN: usize = 500;
/// Revue guidée : lecture à partir de t − BEFORE, pause à t + AFTER.
const BEFORE: f64 = 20.0;
const AFTER: f64 = 3.0;
/// Une note de revue appartient à l'événement si elle est à moins de ça.
const MATCH_WINDOW: f64 = 1.0;

/// Ce qu'on passe en revue, un événement après l'autre. Seulement les morts
/// pour l'instant ; d'autres types se rangent ici.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Target {
    Deaths,
}

impl Target {
    fn event_kind(self) -> &'static str {
        match self {
            Target::Deaths => "death",
        }
    }
    fn note_kind(self) -> NoteKind {
        match self {
            Target::Deaths => NoteKind::Death,
        }
    }
    fn one(self) -> &'static str {
        match self {
            Target::Deaths => "Mort",
        }
    }
    fn icon(self) -> &'static str {
        match self {
            Target::Deaths => icf::SKULL,
        }
    }
}

/// Revue guidée en cours.
pub(super) struct Guided {
    video: String,
    target: Target,
    /// Instants des événements, triés.
    points: Vec<f64>,
    i: usize,
    /// Pause automatique à cet instant (None : plus rien à faire).
    stop_at: Option<f64>,
    tag: String,
    custom: String,
    text: String,
}

#[derive(Default)]
pub(super) struct NotesUi {
    /// Vidéo dont les notes sont en cache.
    video: String,
    list: Vec<Note>,
    dirty: bool,
    loaded_at: Option<Instant>,
    /// Identité de l'auteur ici : vide côté joueur, code du coach sinon.
    me: String,
    guided: Option<Guided>,
}

impl App {
    // ================================================================ Cache

    fn ensure_notes(&mut self, v: &VideoRow) {
        let remote = is_remote(v);
        let same = self.notes.video == v.uuid;
        let old = self.notes.loaded_at.is_none_or(|t| t.elapsed() > Duration::from_millis(500));
        if same && !self.notes.dirty && !(remote && old) {
            return;
        }
        if !same {
            self.notes.video = v.uuid.clone();
            if self.notes.guided.as_ref().is_some_and(|g| g.video != v.uuid) {
                self.notes.guided = None;
            }
            self.notes.me = if remote { remote::my_code() } else { String::new() };
        }
        let mut list = if remote {
            self.coach.remote.as_ref().map(|s| s.notes(&v.uuid)).unwrap_or_default()
        } else {
            self.db.notes_of(&v.uuid)
        };
        list.retain(|n| n.t.is_finite() && n.kind != NoteKind::Note);
        // Les notes du joueur (et les miennes côté coach) d'abord : celles
        // des autres coachs ne peuvent pas les chasser.
        let me = self.notes.me.clone();
        let (mut list, others): (Vec<Note>, Vec<Note>) = list.into_iter().partition(|n| n.author_id.is_empty() || (!me.is_empty() && n.author_id == me));
        let room = MAX_SHOWN.saturating_sub(list.len());
        list.extend(others.into_iter().take(room));
        list.sort_by(|a, b| a.t.total_cmp(&b.t));
        self.notes.list = list;
        self.notes.dirty = false;
        self.notes.loaded_at = Some(Instant::now());
    }

    fn save_note(&mut self, v: &VideoRow, n: Note) {
        if let Err(e) = notes::validate(&n) {
            self.toast(e.into(), true);
            return;
        }
        if is_remote(v) {
            match self.coach.remote.clone() {
                Some(s) => s.upsert_note(n),
                None => self.toast("Joueur déconnecté".into(), true),
            }
        } else {
            match self.db.upsert_note(&n) {
                Ok(()) => {
                    host::library_changed();
                    host::notes_changed(&v.uuid);
                }
                Err(e) => self.toast(format!("Note non enregistrée : {e}"), true),
            }
        }
        self.notes.dirty = true;
    }

    fn delete_note(&mut self, v: &VideoRow, id: &str) {
        if is_remote(v) {
            if let Some(s) = self.coach.remote.clone() {
                s.remove_note(id);
            }
        } else if self.db.delete_note_by(id, "").is_some() {
            host::library_changed();
            host::notes_changed(&v.uuid);
        }
        self.notes.dirty = true;
    }

    // ================================================================ Points d'accroche

    /// Boutons de la barre d'outils du lecteur (vidéo locale, non recyclée).
    pub(super) fn review_toolbar(&mut self, ui: &mut Ui, pl: &mut Player, v: &VideoRow) {
        let target = Target::Deaths;
        let points = self.review_points(v, target);
        if points.is_empty() {
            return;
        }
        let active = self.notes.guided.as_ref().is_some_and(|g| g.video == v.uuid && g.target == target);
        let kind = if active { Kind::Primary } else { Kind::Secondary };
        let tip = if active {
            "Terminer la revue (Échap)".to_string()
        } else {
            format!("{} : revoir chacune et noter la cause", plural(points.len(), "mort"))
        };
        if theme::button(ui, kind, Some(ic::SKULL), "Revoir mes morts").on_hover_text(tip).clicked() {
            if active {
                self.end_review(v);
            } else {
                self.start_review(pl, v, target, points);
            }
        }
    }

    /// Contenu du panneau latéral du lecteur, sous la partie coaching : la
    /// revue des morts (en cours, liste des morts ou état vide soigné).
    pub(super) fn notes_panel(&mut self, ui: &mut Ui, pl: &mut Player, v: &VideoRow) {
        self.ensure_notes(v);
        if self.notes.guided.as_ref().is_some_and(|g| g.video == v.uuid) {
            self.guided_card(ui, pl, v);
            ui.add_space(14.0);
            return;
        }
        self.deaths_overview_card(ui, pl, v);
    }

    /// Les notes d'une vidéo ont changé (coach, autre fenêtre) : à recharger.
    pub(super) fn notes_changed(&mut self, video: &str) {
        if self.notes.video == video {
            self.notes.dirty = true;
        }
    }

    /// Appelé à chaque image du lecteur (revue des morts : enchaînement).
    pub(super) fn notes_tick(&mut self, pl: &mut Player, v: &VideoRow) {
        let Some(g) = self.notes.guided.as_mut() else { return };
        if g.video != v.uuid {
            self.notes.guided = None;
            return;
        }
        let Some(stop) = g.stop_at else { return };
        let t = g.points.get(g.i).copied().unwrap_or(0.0);
        let pos = pl.position();
        if pos > stop + 1.0 || pos < t - BEFORE - 1.0 {
            g.stop_at = None; // l'utilisateur est allé ailleurs
        } else if pos >= stop {
            pl.set_paused(true);
            g.stop_at = None;
        }
    }

    /// Raccourci du lecteur : Échap quitte la revue des morts.
    /// Renvoie true si Échap a servi.
    pub(super) fn review_keys(&mut self, ui: &Ui, v: &VideoRow) -> bool {
        let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
        if esc && self.notes.guided.as_ref().is_some_and(|g| g.video == v.uuid) {
            self.end_review(v);
            return true;
        }
        false
    }

    /// Repères des notes sous la barre de progression (clic : arrêt sur la note).
    pub(super) fn note_marks(&mut self, ui: &mut Ui, pl: &mut Player, v: &VideoRow, track: Rect, dur: f64, overlay: bool) {
        self.ensure_notes(v);
        if self.notes.list.is_empty() {
            return;
        }
        let c = p();
        let x_of = |t: f64| track.left() + track.width() * (t / dur.max(0.001)).clamp(0.0, 1.0) as f32;
        let mut jump = None;
        for n in &self.notes.list {
            let center = pos2(x_of(n.t), track.bottom() + 5.0);
            let hit = Rect::from_center_size(center, vec2(9.0, 10.0));
            let resp = ui.interact(hit, ui.id().with(("note_mark", &n.id)), Sense::click());
            let col = match n.kind {
                NoteKind::Note if overlay => Color32::WHITE,
                k => kind_color(k),
            };
            let r = if resp.hovered() { 3.5 } else { 2.5 };
            ui.painter().circle_filled(center, r, col);
            if resp.clicked() {
                jump = Some(n.t);
            }
            resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_ui_at_pointer(|ui| {
                ui.set_max_width(260.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(RichText::new(kind_icon(n.kind)).font(FontId::new(13.0, theme::fill_family())).color(kind_color(n.kind)));
                    let head = if n.tag.is_empty() { kind_label(n.kind).to_string() } else { n.tag.clone() };
                    ui.label(RichText::new(head).size(12.0).color(c.text));
                    ui.label(RichText::new(util::fmt_dur(n.t)).monospace().size(11.0).color(c.text2));
                });
                if !n.text.is_empty() {
                    ui.label(RichText::new(util::truncate(&n.text, 120)).size(12.0).color(c.text2));
                }
            });
        }
        if let Some(t) = jump {
            pl.seek(t);
            pl.set_paused(true);
            self.scrub = None;
        }
    }

    // ================================================================ Revue guidée

    /// Instants (s) des événements à passer en revue dans cette vidéo.
    fn review_points(&self, v: &VideoRow, target: Target) -> Vec<f64> {
        let evs: Vec<f64> = self.video_events(v).into_iter().filter(|(_, e)| e.kind == target.event_kind()).map(|(t, _)| t).collect();
        review_points_of(evs)
    }

    fn start_review(&mut self, pl: &mut Player, v: &VideoRow, target: Target, points: Vec<f64>) {
        self.ensure_notes(v);
        self.notes.guided = Some(Guided {
            video: v.uuid.clone(),
            target,
            points,
            i: 0,
            stop_at: None,
            tag: String::new(),
            custom: String::new(),
            text: String::new(),
        });
        self.panel_open = true;
        self.review_go(pl, 0);
    }

    fn end_review(&mut self, v: &VideoRow) {
        self.review_commit(v);
        self.notes.guided = None;
    }

    /// Note existante pour l'événement `t` (la sienne, du bon type).
    fn review_note_at(&self, target: Target, t: f64) -> Option<&Note> {
        self.notes
            .list
            .iter()
            .filter(|n| n.kind == target.note_kind() && n.author_id == self.notes.me && (n.t - t).abs() <= MATCH_WINDOW)
            .min_by(|a, b| (a.t - t).abs().total_cmp(&(b.t - t).abs()))
    }

    /// Va à l'événement `i` : lecture depuis t − 20 s, pause à t + 3 s.
    fn review_go(&mut self, pl: &mut Player, i: usize) {
        let Some(g) = self.notes.guided.as_ref() else { return };
        let Some(&t) = g.points.get(i) else { return };
        let target = g.target;
        let (tag, text) = self.review_note_at(target, t).map(|n| (n.tag.clone(), n.text.clone())).unwrap_or_default();
        if let Some(g) = self.notes.guided.as_mut() {
            g.i = i;
            g.custom = if notes::TAGS.contains(&tag.as_str()) { String::new() } else { tag.clone() };
            g.tag = tag;
            g.text = text;
            g.stop_at = Some(t + AFTER);
        }
        pl.seek((t - BEFORE).max(0.0));
        pl.set_paused(false);
    }

    /// Enregistre la cause et la note de l'événement courant si elles ont changé.
    fn review_commit(&mut self, v: &VideoRow) {
        let Some(g) = self.notes.guided.as_ref() else { return };
        let Some(&t) = g.points.get(g.i) else { return };
        let target = g.target;
        let tag = notes::clean(&g.tag, notes::MAX_TAG);
        let text = notes::clean(&g.text, notes::MAX_NOTE);
        let existing = self.review_note_at(target, t).cloned();
        match existing {
            Some(e) if e.tag == tag && e.text == text => return,
            Some(e) if tag.is_empty() && text.is_empty() => self.delete_note(v, &e.id),
            None if tag.is_empty() && text.is_empty() => return,
            Some(e) => self.save_note(v, Note { tag, text, ..e }),
            None => {
                let n = Note {
                    id: notes::new_id(),
                    video: v.uuid.clone(),
                    t,
                    author: self.author_name(),
                    author_id: self.notes.me.clone(),
                    kind: target.note_kind(),
                    tag,
                    text,
                    created_ms: crate::db::now_ms(),
                };
                self.save_note(v, n);
            }
        }
        // La liste doit refléter la note tout de suite (navigation, pastilles).
        self.ensure_notes(v);
    }

    fn deaths_overview_card(&mut self, ui: &mut Ui, pl: &mut Player, v: &VideoRow) {
        let c = p();
        let target = Target::Deaths;
        let points = self.review_points(v, target);
        let noted_count = points.iter().filter(|&&pt| self.review_note_at(target, pt).is_some()).count();
        let mut seek_to: Option<f64> = None;
        let mut start = false;

        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let icon_col = if points.is_empty() { c.text2 } else { c.red };
                ui.label(RichText::new(icf::SKULL).font(FontId::new(16.0, theme::fill_family())).color(icon_col));
                ui.label(theme::bold("Revue des morts", 15.5));
                if !points.is_empty() {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let col = if noted_count == points.len() { c.green } else { c.accent };
                        theme::pill(ui, &format!("{noted_count}/{}", points.len()), col);
                    });
                }
            });

            if points.is_empty() {
                ui.add_space(18.0);
                ui.vertical_centered(|ui| {
                    let (badge, _) = ui.allocate_exact_size(vec2(44.0, 44.0), Sense::hover());
                    ui.painter().circle_filled(badge.center(), 22.0, c.control);
                    ui.painter().text(
                        badge.center(),
                        Align2::CENTER_CENTER,
                        ic::SHIELD_CHECK,
                        FontId::proportional(21.0),
                        c.accent,
                    );
                    ui.add_space(10.0);
                    ui.label(theme::bold("Aucune mort sur cette vidéo", 13.5));
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new("Les morts détectées en partie s'affichent ici pour revoir l'action et noter leur cause.")
                                .size(12.0)
                                .color(c.text2),
                        )
                        .wrap(),
                    );
                });
                ui.add_space(10.0);
                return;
            }

            ui.add_space(4.0);
            ui.label(theme::secondary("Clique sur une mort pour revoir l'action.", 12.0));
            ui.add_space(12.0);

            for (idx, &pt) in points.iter().enumerate() {
                if idx > 0 {
                    ui.add_space(6.0);
                }
                let note = self.review_note_at(target, pt);
                let tag = note.map(|n| n.tag.clone()).unwrap_or_default();
                let text = note.map(|n| n.text.clone()).unwrap_or_default();
                let resp = egui::Frame::none()
                    .fill(c.control)
                    .rounding(Rounding::same(8.0))
                    .inner_margin(Margin::symmetric(12.0, 9.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            ui.label(RichText::new(util::fmt_dur(pt)).monospace().size(12.0).color(c.accent));
                            ui.label(theme::bold(format!("Mort {}", idx + 1), 13.0));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if !tag.is_empty() {
                                    theme::pill(ui, &util::truncate(&tag, 16), c.red);
                                } else {
                                    ui.label(RichText::new("À noter").size(11.5).color(c.text3));
                                }
                            });
                        });
                        if !text.is_empty() {
                            ui.add_space(3.0);
                            ui.add(egui::Label::new(RichText::new(text).size(12.0).color(c.text2)).wrap());
                        }
                    })
                    .response
                    .interact(Sense::click());
                if resp.hovered() {
                    ui.painter().rect_stroke(resp.rect, Rounding::same(8.0), Stroke::new(1.0_f32, c.control_hi));
                }
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    seek_to = Some((pt - 3.0).max(0.0));
                }
            }

            if !is_remote(v) && !v.recycled() {
                ui.add_space(12.0);
                if theme::button(ui, Kind::Primary, Some(ic::SKULL), "Revoir mes morts").clicked() {
                    start = true;
                }
            }
        });
        ui.add_space(14.0);

        if let Some(t) = seek_to {
            pl.seek(t);
            pl.set_paused(false);
        }
        if start {
            self.start_review(pl, v, target, points);
        }
    }

    fn guided_card(&mut self, ui: &mut Ui, pl: &mut Player, v: &VideoRow) {
        let c = p();
        let Some(mut g) = self.notes.guided.take() else { return };
        let n = g.points.len();
        let t = g.points.get(g.i).copied().unwrap_or(0.0);
        let done: Vec<bool> = g.points.iter().map(|&pt| self.review_note_at(g.target, pt).is_some()).collect();
        let mut go: Option<usize> = None;
        let mut replay = false;
        let mut finish = false;
        let mut commit = false;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(RichText::new(g.target.icon()).font(FontId::new(16.0, theme::fill_family())).color(c.red));
                ui.label(theme::bold(format!("{} {}/{}", g.target.one(), g.i + 1, n), 15.0));
                theme::pill(ui, &util::fmt_dur(t), c.red);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if small_icon(ui, ic::X, "Terminer (Échap)").clicked() {
                        finish = true;
                    }
                });
            });
            // Une pastille par événement : pleine si déjà noté ; clic = y aller.
            if n > 1 {
                ui.add_space(10.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
                    for (k, d) in done.iter().enumerate() {
                        let (r, resp) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::click());
                        let col = if *d { c.red } else { c.control_hi };
                        ui.painter().circle_filled(r.center(), 4.5, col);
                        if k == g.i {
                            ui.painter().circle_stroke(r.center(), 6.0, Stroke::new(1.5_f32, c.accent));
                        }
                        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            go = Some(k);
                        }
                    }
                });
            }
            ui.add_space(12.0);
            ui.label(theme::bold("Cause", 12.5).color(c.text2));
            ui.add_space(4.0);
            if tag_picker(ui, &mut g.tag, &mut g.custom, "guided") {
                commit = true;
            }
            ui.add_space(10.0);
            let r = ui.add(
                egui::TextEdit::singleline(&mut g.text)
                    .id(ui.make_persistent_id("guided_text"))
                    .desired_width(f32::INFINITY)
                    .margin(vec2(8.0, 6.0))
                    .char_limit(notes::MAX_NOTE)
                    .hint_text(RichText::new("Note courte (facultatif)").color(c.text3)),
            );
            if r.lost_focus() {
                commit = true;
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let prev = ui.add_enabled_ui(g.i > 0, |ui| theme::button(ui, Kind::Secondary, Some(ic::CARET_LEFT), "")).inner;
                if prev.on_hover_text("Précédente").clicked() {
                    go = Some(g.i.saturating_sub(1));
                }
                if theme::button(ui, Kind::Secondary, Some(ic::ARROW_COUNTER_CLOCKWISE), "Revoir").clicked() {
                    replay = true;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if g.i + 1 < n {
                        if theme::button(ui, Kind::Primary, None, "Suivante").clicked() {
                            go = Some(g.i + 1);
                        }
                    } else if theme::button(ui, Kind::Primary, None, "Terminer").clicked() {
                        finish = true;
                    }
                });
            });
        });
        let i = g.i;
        self.notes.guided = Some(g);
        if commit || go.is_some() || finish {
            self.review_commit(v);
        }
        if finish {
            let noted = self.notes.guided.as_ref().map(|g| g.points.iter().filter(|&&pt| self.review_note_at(g.target, pt).is_some()).count()).unwrap_or(0);
            self.notes.guided = None;
            self.toast(format!("Revue terminée · {noted}/{n} notées"), false);
            return;
        }
        if replay {
            self.review_go(pl, i);
        } else if let Some(k) = go {
            self.review_go(pl, k.min(n.saturating_sub(1)));
        }
    }
}

// ==================================================================== Helpers

/// Instants triés, sans doublons (deux événements à moins d'une demi-seconde).
fn review_points_of(mut pts: Vec<f64>) -> Vec<f64> {
    pts.retain(|t| t.is_finite());
    pts.sort_by(f64::total_cmp);
    pts.dedup_by(|a, b| (*a - *b).abs() < 0.5);
    pts
}

fn kind_icon(k: NoteKind) -> &'static str {
    match k {
        NoteKind::Note => icf::NOTE_PENCIL,
        NoteKind::Key => icf::KEY,
        NoteKind::Ask => icf::QUESTION,
        NoteKind::Death => icf::SKULL,
    }
}

fn kind_color(k: NoteKind) -> Color32 {
    let c = p();
    match k {
        NoteKind::Note => c.text2,
        NoteKind::Key => c.accent,
        NoteKind::Ask => c.yellow,
        NoteKind::Death => c.red,
    }
}

fn kind_label(k: NoteKind) -> &'static str {
    match k {
        NoteKind::Note => "Note",
        NoteKind::Key => "Point clé",
        NoteKind::Ask => "Question",
        NoteKind::Death => "Mort",
    }
}

pub(super) fn plural(n: usize, word: &str) -> String {
    if n > 1 { format!("{n} {word}s") } else { format!("{n} {word}") }
}

fn small_icon(ui: &mut Ui, icon: &str, tip: &str) -> egui::Response {
    let c = p();
    let (r, resp) = ui.allocate_exact_size(vec2(22.0, 20.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(r, Rounding::same(5.0), c.hover);
    }
    let col = if resp.hovered() { c.text } else { c.text2 };
    ui.painter().text(r.center(), Align2::CENTER_CENTER, icon, FontId::proportional(13.0), col);
    resp.on_hover_text(tip)
}

/// Pastille cliquable (choix d'un thème, suggestion).
pub(super) fn pill(ui: &mut Ui, label: &str, selected: bool) -> egui::Response {
    let c = p();
    let fg = if selected { c.on_accent } else { c.text };
    let font = if selected { FontId::new(12.0, theme::bold_family()) } else { FontId::proportional(12.0) };
    let g = ui.painter().layout_no_wrap(label.to_string(), font, fg);
    let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 16.0, 24.0), Sense::click());
    let bg = if selected {
        c.accent
    } else if resp.hovered() {
        c.control_hi
    } else {
        c.control
    };
    ui.painter().rect_filled(r, Rounding::same(8.0), bg);
    ui.painter().galley(r.center() - g.size() / 2.0, g, fg);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Thèmes proposés en pastilles + saisie libre. Renvoie true si le thème a
/// été choisi (clic sur une pastille, ou saisie libre validée).
fn tag_picker(ui: &mut Ui, tag: &mut String, custom: &mut String, salt: &str) -> bool {
    let c = p();
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
        for t in notes::TAGS {
            if pill(ui, t, tag.as_str() == t).clicked() {
                if tag.as_str() == t {
                    tag.clear();
                } else {
                    *tag = t.to_string();
                }
                custom.clear();
                changed = true;
            }
        }
        let r = ui.add(
            egui::TextEdit::singleline(custom)
                .id(ui.make_persistent_id(("tag_custom", salt)))
                .desired_width(84.0)
                .char_limit(notes::MAX_TAG)
                .hint_text(RichText::new("Autre…").color(c.text3)),
        );
        if r.changed() {
            *tag = notes::clean(custom, notes::MAX_TAG);
        }
        if r.lost_focus() {
            changed = true;
        }
    });
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_sorted_and_deduplicated() {
        assert_eq!(review_points_of(vec![30.0, 10.0, 10.2, f64::NAN, 20.0]), vec![10.0, 20.0, 30.0]);
        assert!(review_points_of(vec![]).is_empty());
    }

    #[test]
    fn plurals() {
        assert_eq!(plural(1, "mort"), "1 mort");
        assert_eq!(plural(7, "mort"), "7 morts");
    }
}
