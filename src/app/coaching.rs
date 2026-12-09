//! Coaching workflow on top of the notes: the coach's wrap-up (key points and
//! homework) when a review is finished, the player's review requests, and the
//! followed player's profile sheet.
//!
//! The same code serves both sides. A *local* video belongs to the player using
//! this app; a *remote* video (`is_remote`) is one a coach is watching over the
//! network through `client::Session`. Local changes go straight to the database
//! and are announced to connected coaches through `host::*_changed`; remote
//! changes are sent to the player's machine through the session.

use super::*;
use crate::db::Review;
use crate::i18n::{tr, trf};
use crate::notes::{self, Note, NoteKind, ReviewRequest};

/// Maximum number of key points in a review wrap-up.
const MAX_KEYS: usize = 3;
/// Maximum number of moments in a review request.
const MAX_MOMENTS: usize = 5;
/// Maximum length of a key point or a moment (short text).
const SHORT_TEXT: usize = 160;

/// A timestamped line typed in a dialog: an "m:ss" position and a comment.
struct Moment {
    /// Id of the existing note being edited (`None` for a new note).
    id: Option<String>,
    /// Position in the video, as typed by the user ("m:ss"); validated on submit.
    time: String,
    /// Comment attached to that position.
    text: String,
}

impl Moment {
    /// New empty moment placed at `t` seconds (the player's current position).
    fn at(t: f64) -> Self {
        Self { id: None, time: fmt_t(t), text: String::new() }
    }
}

/// State of the "Finish review" dialog (coach side).
struct Finish {
    /// Uuid of the video being reviewed.
    video: String,
    /// Video title, shown under the dialog heading.
    title: String,
    /// Key points being edited (at most `MAX_KEYS`).
    keys: Vec<Moment>,
    /// Homework text for the player's next game.
    homework: String,
    /// Previous homework not judged yet, as (video, title, homework).
    prev: Option<(String, String, String)>,
    /// The coach's verdict on `prev`: kept, not kept, or not answered.
    kept: Option<bool>,
    /// Ids of the key points already sent for this video, so the ones the coach
    /// deleted in the dialog can be removed on the player's side.
    old_keys: Vec<String>,
    /// Player position when the dialog opened; default time of a new key point.
    now: f64,
    /// Validation error shown at the bottom of the dialog.
    error: Option<String>,
}

/// State of the "Request a review" dialog (player side).
struct Ask {
    /// Uuid of the video the request is about.
    video: String,
    /// Video title, shown under the dialog heading and sent in the notice.
    title: String,
    /// The player's question to the coach.
    question: String,
    /// Optional timestamped questions (at most `MAX_MOMENTS`).
    moments: Vec<Moment>,
    /// A request was already sent for this video: the dialog edits it.
    existing: bool,
    /// Ids of the moment notes already saved, to delete the ones removed here.
    old_ids: Vec<String>,
    /// Player position when the dialog opened; default time of a new moment.
    now: f64,
    /// Validation or save error shown at the bottom of the dialog.
    error: Option<String>,
    /// Accepted coaches as (identity, name, whether they receive the request).
    to: Vec<(String, String, bool)>,
}

/// Who a request went to: "Sent to Max and Lea", "Sent to all your coaches".
/// `to` is empty when the request targets every coach; `allowed` lists the
/// accepted coaches as (identity, name).
fn recipients_label(to: &[String], allowed: &[(String, String)]) -> String {
    let names: Vec<&str> = allowed.iter().filter(|(id, _)| to.contains(id)).map(|(_, n)| n.as_str()).collect();
    // An explicit list that happens to cover everyone reads the same as "all".
    if to.is_empty() || names.len() == allowed.len() && allowed.len() > 1 {
        return if allowed.len() == 1 { trf("Sent to {name}", &[("name", &allowed[0].1)]) } else { tr("Sent to all your coaches").into() };
    }
    match names.as_slice() {
        [] => tr("Sent to a coach you no longer have").into(),
        [one] => trf("Sent to {name}", &[("name", one)]),
        [rest @ .., last] => trf("Sent to {names} and {last}", &[("names", &rest.join(", ")), ("last", last)]),
    }
}

/// Coaching state kept on `App` between frames.
#[derive(Default)]
pub(super) struct CoachingUi {
    /// "Finish review" dialog, when open.
    finish: Option<Finish>,
    /// "Request a review" dialog, when open.
    ask: Option<Ask>,
    /// The followed player's profile sheet is open.
    profile: bool,
    /// Player side: pending review requests.
    requests: Vec<ReviewRequest>,
    /// Coach side: only show the videos waiting for a review.
    only_requests: bool,
    /// Player side: key points and questions of the open video, as (video,
    /// time loaded, notes). Reloaded on a short timer because a connected
    /// coach can change them at any moment.
    panel: Option<(String, Instant, Vec<Note>)>,
}

// ---------------------------------------------------------------- Pure logic

/// Position formatted as "m:ss" (or "h:mm:ss").
pub(super) fn fmt_t(t: f64) -> String {
    util::fmt_dur(t)
}

/// Parses "14:20", "1:02:03" or "95" (plain seconds) into seconds.
pub(super) fn parse_t(s: &str) -> Option<f64> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    // Digits only, at most three fields: rejects signs, decimals and overflow.
    if parts.len() > 3 || parts.iter().any(|p| p.is_empty() || p.len() > 4 || !p.chars().all(|c| c.is_ascii_digit())) {
        return None;
    }
    let mut total = 0.0;
    for (i, p) in parts.iter().enumerate() {
        let v: f64 = p.parse().ok()?;
        // Only the leading field may exceed 59 ("95" seconds, "75:00").
        if i > 0 && v >= 60.0 {
            return None;
        }
        total = total * 60.0 + v;
    }
    Some(total)
}

/// Most frequent note tags, most frequent first (at most `max`). Ties are
/// broken alphabetically so the order is stable from frame to frame.
pub(super) fn tag_counts<'a>(notes: impl Iterator<Item = &'a Note>, max: usize) -> Vec<(String, usize)> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for n in notes {
        let tag = n.tag.trim();
        if !tag.is_empty() {
            *counts.entry(tag.to_string()).or_default() += 1;
        }
    }
    let mut v: Vec<(String, usize)> = counts.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v.truncate(max);
    v
}

/// Latest homework given and not judged yet (ignoring video `except`).
pub(super) fn pending_homework<'a>(reviews: &'a [Review], except: &str) -> Option<&'a Review> {
    reviews
        .iter()
        .filter(|r| r.video != except && !r.homework.is_empty() && r.homework_kept.is_none())
        .max_by(|a, b| a.done_ms.total_cmp(&b.done_ms))
}

/// Validated moments: (existing note id, position in seconds, cleaned text).
type Parsed = Vec<(Option<String>, f64, String)>;

/// Validates the moments of a dialog into (existing note, position, text).
/// Lines without text are skipped; `what` names the kind of line in the error.
fn parse_moments(moments: &[Moment], what: &str) -> Result<Parsed, String> {
    let mut out = Vec::new();
    for m in moments {
        let text = notes::clean(&m.text, SHORT_TEXT);
        if text.is_empty() {
            continue;
        }
        let t = parse_t(&m.time).ok_or_else(|| trf("{what}: invalid time \"{time}\" (m:ss)", &[("what", &what), ("time", &m.time.trim())]))?;
        out.push((m.id.clone(), t, text));
    }
    Ok(out)
}

// ---------------------------------------------------------------- Small widgets

/// Rounded card that takes the full width, followed by a fixed gap.
fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let c = p();
    egui::Frame::none()
        .fill(c.group)
        .rounding(Rounding::same(10.0))
        .stroke(Stroke::new(0.5_f32, c.separator))
        .inner_margin(Margin::same(12.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
    ui.add_space(12.0);
}

/// Card heading: accent-colored icon and bold title.
fn card_title(ui: &mut Ui, icon: &str, title: &str) {
    let c = p();
    ui.horizontal(|ui| {
        ui.label(RichText::new(icon).size(15.0).color(c.accent));
        ui.label(theme::bold(title, 13.0));
    });
    ui.add_space(6.0);
}

/// Clickable "14:20  text" row (jumps to that position).
fn moment_row(ui: &mut Ui, t: f64, text: &str) -> egui::Response {
    let c = p();
    let resp = ui
        .horizontal_top(|ui| {
            ui.label(RichText::new(fmt_t(t)).size(12.0).color(c.accent).family(theme::bold_family()));
            ui.add(egui::Label::new(RichText::new(text).size(12.5).color(c.text)).wrap());
        })
        .response
        .interact(Sense::click());
    // The row is a plain layout, so the hover outline is painted by hand.
    if resp.hovered() {
        ui.painter().rect_stroke(resp.rect.expand(2.0), Rounding::same(5.0), Stroke::new(1.0_f32, c.separator));
    }
    ui.add_space(3.0);
    resp.on_hover_text(tr("Go to this moment")).on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Horizontal bar chart of (tag, count) rows, scaled to the largest count.
fn bars(ui: &mut Ui, rows: &[(String, usize)], color: Color32) {
    let c = p();
    let max = rows.iter().map(|r| r.1).max().unwrap_or(1).max(1) as f32;
    for (tag, n) in rows {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
        let painter = ui.painter();
        painter.text(rect.left_center(), Align2::LEFT_CENTER, util::truncate(tag, 14), FontId::proportional(12.0), c.text);
        let track = Rect::from_min_max(pos2(rect.left() + 96.0, rect.center().y - 5.0), pos2(rect.right() - 28.0, rect.center().y + 5.0));
        painter.rect_filled(track, Rounding::same(5.0), c.control);
        // Minimum width so a bar of one stays visible next to a large maximum.
        let w = track.width() * (*n as f32 / max);
        painter.rect_filled(Rect::from_min_size(track.min, vec2(w.max(6.0), track.height())), Rounding::same(5.0), color);
        painter.text(rect.right_center(), Align2::RIGHT_CENTER, n.to_string(), FontId::new(12.0, theme::bold_family()), c.text2);
    }
}

/// Dialog row "time + text + remove". Returns true when the row should be
/// removed.
fn moment_editor(ui: &mut Ui, m: &mut Moment, hint: &str) -> bool {
    let mut remove = false;
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut m.time).desired_width(52.0).char_limit(8).margin(vec2(6.0, 5.0)))
            .on_hover_text(tr("Time (m:ss)"));
        // Subtract the remove button and spacing (inner margins included).
        let w = ui.available_width() - 54.0;
        ui.add(egui::TextEdit::singleline(&mut m.text).hint_text(hint).desired_width(w).char_limit(SHORT_TEXT).margin(vec2(6.0, 5.0)));
        if theme::icon_button(ui, ic::X, false, tr("Remove")).clicked() {
            remove = true;
        }
    });
    ui.add_space(4.0);
    remove
}

impl App {
    /// One of the coaching dialogs is open.
    pub(super) fn coaching_modal_open(&self) -> bool {
        self.coaching.finish.is_some() || self.coaching.ask.is_some() || self.coaching.profile
    }

    /// Reloads the player-side coaching state (requests, panel).
    pub(super) fn coaching_reload(&mut self) {
        self.coaching.requests = self.db.review_requests();
        self.coaching.panel = None;
    }

    /// Notes were changed by the other side (`CoachEvent::NotesChanged`).
    pub(super) fn coaching_notes_event(&mut self, video: String, _by: Option<String>) {
        self.coaching.panel = None;
        self.notes_changed(&video);
    }

    /// The pending review request of a local video, if any.
    fn local_request(&self, video: &str) -> Option<&ReviewRequest> {
        self.coaching.requests.iter().find(|r| r.video == video)
    }

    /// Coaching buttons of the player toolbar (local video or a followed
    /// player's video). The toolbar is laid out right to left.
    pub(super) fn coaching_toolbar(&mut self, ui: &mut Ui, pl: &mut Player, v: &VideoRow) {
        if is_remote(v) {
            // Toggle ticked by the coach: the player then sees "Reviewed" on the video.
            if let Some(s) = self.coach.remote.clone() {
                let done = s.reviewed(&v.uuid);
                let (kind, icon) = if done { (Kind::Primary, icf::CHECK_SQUARE) } else { (Kind::Secondary, ic::SQUARE) };
                let hover = if done {
                    tr("Untick to undo the review (key points are kept)")
                } else {
                    tr("Key points and homework, then the player sees \"Reviewed\" on the video")
                };
                if theme::button(ui, kind, Some(icon), tr("Review done")).on_hover_text(hover).clicked() {
                    if done {
                        s.set_reviewed(&v.uuid, false);
                    } else {
                        self.open_finish(&s, v, pl.position());
                    }
                }
            }
            return;
        }
        if self.local_request(&v.uuid).is_some() {
            if theme::button(ui, Kind::Primary, Some(ic::HAND_WAVING), tr("Review requested")).on_hover_text(tr("Edit or withdraw the request")).clicked() {
                self.open_ask(v, pl.position());
            }
        } else if self.has_allowed_coach()
            && theme::button(ui, Kind::Secondary, Some(ic::HAND_WAVING), tr("Request a review"))
                .on_hover_text(tr("Choose which coaches will see your question"))
                .clicked()
        {
            self.open_ask(v, pl.position());
        }
    }

    // ---------------------------------------------------------------- Side panel

    /// Top of the player's side panel (wrap-up, homework, request).
    pub(super) fn coaching_panel(&mut self, ui: &mut Ui, pl: &mut Player, v: &VideoRow) {
        if is_remote(v) {
            self.coach_panel(ui, pl, v);
        } else {
            self.player_panel(ui, pl, v);
        }
    }

    /// Player side: reviews received (key points, homework) and the request sent.
    fn player_panel(&mut self, ui: &mut Ui, pl: &mut Player, v: &VideoRow) {
        let reviews: Vec<Review> = self.reviews.iter().filter(|r| r.video == v.uuid).cloned().collect();
        let request = self.local_request(&v.uuid).cloned();
        if reviews.is_empty() && request.is_none() {
            return;
        }
        // The notes are cached for two seconds: reading them from the database
        // on every frame would be wasteful, but a coach may edit them live.
        let stale = self.coaching.panel.as_ref().is_none_or(|(id, at, _)| *id != v.uuid || at.elapsed() > Duration::from_secs(2));
        if stale {
            let notes: Vec<Note> = self.db.notes_of(&v.uuid).into_iter().filter(|n| matches!(n.kind, NoteKind::Key | NoteKind::Ask)).collect();
            self.coaching.panel = Some((v.uuid.clone(), Instant::now(), notes));
        }
        let notes = self.coaching.panel.as_ref().map(|p| p.2.clone()).unwrap_or_default();
        let c = p();
        // Actions are collected here and applied after the cards are drawn: the
        // closures only borrow `self` immutably.
        let mut seek = None;
        let mut read: Option<(String, bool)> = None;
        let mut edit = false;
        for r in &reviews {
            card(ui, |ui| {
                card_title(ui, ic::CHECK_CIRCLE, &trf("Review by {name}", &[("name", &util::truncate(&r.coach_name, 24))]));
                let keys: Vec<&Note> = notes.iter().filter(|n| n.kind == NoteKind::Key && n.author_id == r.coach_id).collect();
                if keys.is_empty() && r.homework.is_empty() {
                    ui.label(theme::secondary(tr("Review done."), 12.0));
                }
                for n in keys {
                    if moment_row(ui, n.t, &n.text).clicked() {
                        seek = Some(n.t);
                    }
                }
                if !r.homework.is_empty() {
                    ui.add_space(6.0);
                    ui.label(theme::bold(tr("Homework for the next game"), 12.0).color(c.text2));
                    ui.add_space(2.0);
                    ui.add(egui::Label::new(RichText::new(&r.homework).size(12.5).color(c.text)).wrap());
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let mut on = r.homework_read;
                        if ui.checkbox(&mut on, tr("Read")).changed() {
                            read = Some((r.coach_id.clone(), on));
                        }
                        match r.homework_kept {
                            Some(true) => ui.label(RichText::new(format!("{} {}", icf::CHECK_CIRCLE, tr("Kept"))).size(12.0).color(c.green)),
                            Some(false) => ui.label(RichText::new(format!("{} {}", icf::X_CIRCLE, tr("Not kept"))).size(12.0).color(c.red)),
                            None => ui.label(""),
                        };
                    });
                }
            });
        }
        if let Some(req) = &request {
            card(ui, |ui| {
                card_title(ui, ic::HAND_WAVING, tr("Review requested"));
                ui.label(theme::secondary(recipients_label(&req.to, &self.coach.allowed), 11.5));
                ui.add_space(2.0);
                ui.add(egui::Label::new(RichText::new(&req.question).size(12.5).color(c.text)).wrap());
                ui.add_space(4.0);
                // An empty author id marks the player's own notes.
                for n in notes.iter().filter(|n| n.kind == NoteKind::Ask && n.author_id.is_empty()) {
                    if moment_row(ui, n.t, &n.text).clicked() {
                        seek = Some(n.t);
                    }
                }
                ui.add_space(4.0);
                if theme::button(ui, Kind::Secondary, None, tr("Edit")).clicked() {
                    edit = true;
                }
            });
        }
        if let Some(t) = seek {
            pl.seek(t);
        }
        if edit {
            self.open_ask(v, pl.position());
        }
        if let Some((coach, on)) = read {
            if let Err(e) = self.db.set_homework_read(&v.uuid, &coach, on) {
                self.toast(trf("Could not save: {e}", &[("e", &e)]), true);
            }
            self.reviews = self.db.reviews();
            // A connected coach sees "read" the next time the library is listed.
            host::library_changed();
        }
    }

    /// Coach side: the player's request and my wrap-up for this video.
    fn coach_panel(&mut self, ui: &mut Ui, pl: &mut Player, v: &VideoRow) {
        let Some(s) = self.coach.remote.clone() else { return };
        let request = s.requests().into_iter().find(|r| r.video == v.uuid);
        let review = s.reviews().into_iter().find(|r| r.video == v.uuid);
        if request.is_none() && review.is_none() {
            return;
        }
        let notes = s.notes(&v.uuid);
        let me = self.coach.code.clone();
        let player = self.remote_name();
        let c = p();
        let mut seek = None;
        if let Some(req) = &request {
            card(ui, |ui| {
                card_title(ui, ic::HAND_WAVING, &trf("{name} requests a review", &[("name", &util::truncate(&player, 20))]));
                ui.add(egui::Label::new(RichText::new(&req.question).size(12.5).color(c.text)).wrap());
                ui.add_space(4.0);
                for n in notes.iter().filter(|n| n.kind == NoteKind::Ask && n.author_id.is_empty()) {
                    if moment_row(ui, n.t, &n.text).clicked() {
                        seek = Some(n.t);
                    }
                }
            });
        }
        if let Some(r) = &review {
            card(ui, |ui| {
                card_title(ui, ic::CHECK_CIRCLE, tr("Your review"));
                for n in notes.iter().filter(|n| n.kind == NoteKind::Key && n.author_id == me) {
                    if moment_row(ui, n.t, &n.text).clicked() {
                        seek = Some(n.t);
                    }
                }
                if !r.homework.is_empty() {
                    ui.add_space(6.0);
                    ui.label(theme::bold(tr("Homework"), 12.0).color(c.text2));
                    ui.add(egui::Label::new(RichText::new(&r.homework).size(12.5).color(c.text)).wrap());
                    ui.add_space(4.0);
                    let (txt, col) = if r.homework_read { (tr("Read by the player"), c.green) } else { (tr("Not read yet"), c.text3) };
                    ui.label(RichText::new(txt).size(11.5).color(col));
                }
            });
        }
        if let Some(t) = seek {
            pl.seek(t);
        }
    }

    /// Icons at the bottom left of the thumbnail (review request…).
    pub(super) fn coaching_badges(&self, v: &VideoRow) -> Vec<&'static str> {
        let requested = if is_remote(v) {
            self.coach.remote.as_ref().is_some_and(|s| s.has_request(&v.uuid))
        } else {
            self.local_request(&v.uuid).is_some()
        };
        if requested { vec![ic::HAND_WAVING] } else { vec![] }
    }

    // ---------------------------------------------------------------- The player's library (coach)

    /// Buttons of the remote library bar (laid out right to left).
    pub(super) fn coaching_library_bar(&mut self, ui: &mut Ui, s: &Arc<client::Session>) {
        // Only count requests whose video is still in the player's library.
        let n = s.requests().iter().filter(|r| self.coach.videos.iter().any(|v| v.uuid == r.video)).count();
        // Keep the button while the filter is on, so it can always be turned off.
        if n > 0 || self.coaching.only_requests {
            let kind = if self.coaching.only_requests { Kind::Primary } else { Kind::Secondary };
            if theme::button(ui, kind, Some(ic::HAND_WAVING), &trf("To review · {n}", &[("n", &n)])).on_hover_text(tr("Videos the player wants reviewed")).clicked() {
                self.coaching.only_requests = !self.coaching.only_requests;
            }
        }
        if theme::icon_button(ui, ic::IDENTIFICATION_CARD, self.coaching.profile, tr("Player profile")).clicked() {
            self.open_profile();
        }
    }

    /// "To review" filter of the remote library.
    pub(super) fn coaching_filter(&mut self, s: &Arc<client::Session>, rows: Vec<VideoRow>) -> Vec<VideoRow> {
        if !self.coaching.only_requests {
            return rows;
        }
        // Nothing left to review: drop the filter rather than show an empty list.
        if s.requests().is_empty() {
            self.coaching.only_requests = false;
            return rows;
        }
        rows.into_iter().filter(|v| s.has_request(&v.uuid)).collect()
    }

    /// Opens the followed player's profile sheet (only while following one).
    pub(super) fn open_profile(&mut self) {
        if self.coach.remote.is_some() {
            self.coaching.profile = true;
        }
    }

    // ---------------------------------------------------------------- Opening the dialogs

    /// Opens the "Finish review" dialog, pre-filled with the key points and
    /// homework this coach already sent for the video, plus the previous
    /// homework still waiting for a verdict.
    fn open_finish(&mut self, s: &Arc<client::Session>, v: &VideoRow, now: f64) {
        let me = self.coach.code.clone();
        let notes = s.notes(&v.uuid);
        let old: Vec<&Note> = notes.iter().filter(|n| n.kind == NoteKind::Key && n.author_id == me).collect();
        let keys: Vec<Moment> = if old.is_empty() {
            vec![Moment::at(now)]
        } else {
            old.iter().take(MAX_KEYS).map(|n| Moment { id: Some(n.id.clone()), time: fmt_t(n.t), text: n.text.clone() }).collect()
        };
        let reviews = s.reviews();
        let prev = pending_homework(&reviews, &v.uuid).map(|r| {
            let title = self.coach.videos.iter().find(|x| x.uuid == r.video).map(|x| self.title_of(x)).unwrap_or_else(|| tr("Video removed").into());
            (r.video.clone(), title, r.homework.clone())
        });
        let homework = reviews.iter().find(|r| r.video == v.uuid).map(|r| r.homework.clone()).unwrap_or_default();
        self.coaching.finish = Some(Finish {
            video: v.uuid.clone(),
            title: self.title_of(v),
            keys,
            homework,
            prev,
            kept: None,
            old_keys: old.iter().map(|n| n.id.clone()).collect(),
            now,
            error: None,
        });
    }

    /// Opens the "Request a review" dialog, pre-filled from the pending request
    /// when there is one.
    fn open_ask(&mut self, v: &VideoRow, now: f64) {
        let req = self.local_request(&v.uuid).cloned();
        // The questions of a closed request stay as history: a new request
        // starts from scratch.
        let old: Vec<Note> = if req.is_some() {
            self.db.notes_of(&v.uuid).into_iter().filter(|n| n.kind == NoteKind::Ask && n.author_id.is_empty()).collect()
        } else {
            Vec::new()
        };
        let moments = old.iter().map(|n| Moment { id: Some(n.id.clone()), time: fmt_t(n.t), text: n.text.clone() }).collect();
        let sent_to = req.as_ref().map(|r| r.to.clone()).unwrap_or_default();
        // An empty `sent_to` means "all my coaches": tick everyone.
        let to = self
            .coach
            .allowed
            .iter()
            .map(|(id, name)| (id.clone(), name.clone(), sent_to.is_empty() || sent_to.contains(id)))
            .collect();
        self.coaching.ask = Some(Ask {
            to,
            video: v.uuid.clone(),
            title: self.title_of(v),
            question: req.as_ref().map(|r| r.question.clone()).unwrap_or_default(),
            moments,
            existing: req.is_some(),
            old_ids: old.into_iter().map(|n| n.id).collect(),
            now,
            error: None,
        });
    }

    // ---------------------------------------------------------------- Dialogs

    /// Draws the coaching dialogs; `true` when one of them is open.
    pub(super) fn coaching_dialogs_ui(&mut self, ctx: &egui::Context) -> bool {
        // The state is taken out while the dialog is drawn (it needs `&mut self`)
        // and put back by the dialog itself unless it was closed.
        if let Some(f) = self.coaching.finish.take() {
            self.finish_ui(ctx, f);
            return true;
        }
        if let Some(a) = self.coaching.ask.take() {
            self.ask_ui(ctx, a);
            return true;
        }
        if self.coaching.profile {
            self.profile_ui(ctx);
            return true;
        }
        false
    }

    /// "Finish review" dialog: verdict on the previous homework, key points and
    /// new homework.
    fn finish_ui(&mut self, ctx: &egui::Context, mut f: Finish) {
        let c = p();
        let (mut keep, mut go) = (true, false);
        super::coach::sheet(ctx, "coaching-finish", 460.0, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(ic::CHECK_CIRCLE).size(20.0).color(c.accent));
                ui.label(theme::bold(tr("Finish review"), 16.0));
            });
            ui.add_space(4.0);
            ui.label(theme::secondary(util::truncate(&f.title, 60), 12.0));
            ui.add_space(12.0);
            if let Some((_, title, hw)) = &f.prev {
                card(ui, |ui| {
                    ui.label(theme::bold(tr("Previous homework"), 12.0).color(c.text2));
                    ui.add_space(2.0);
                    ui.add(egui::Label::new(RichText::new(format!("\"{hw}\"")).size(12.5).color(c.text)).wrap());
                    ui.label(theme::secondary(util::truncate(title, 50), 11.0));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(theme::text(tr("Kept?"), 12.5));
                        for (val, label) in [(Some(true), tr("Yes")), (Some(false), tr("No"))] {
                            let kind = if f.kept == val { Kind::Primary } else { Kind::Secondary };
                            if theme::button(ui, kind, None, label).clicked() {
                                // Clicking the selected answer again clears it.
                                f.kept = if f.kept == val { None } else { val };
                            }
                        }
                    });
                });
            }
            ui.label(theme::bold(tr("Key points"), 13.0));
            ui.label(theme::secondary(tr("Up to 3. The player sees them at the top of the video."), 11.5));
            ui.add_space(6.0);
            let mut remove = None;
            for (i, m) in f.keys.iter_mut().enumerate() {
                if moment_editor(ui, m, tr("What to remember")) {
                    remove = Some(i);
                }
            }
            if let Some(i) = remove {
                f.keys.remove(i);
            }
            if f.keys.len() < MAX_KEYS && theme::button(ui, Kind::Plain, Some(ic::PLUS), &trf("Add a key point (at {time})", &[("time", &fmt_t(f.now))])).clicked() {
                f.keys.push(Moment::at(f.now));
            }
            ui.add_space(12.0);
            ui.label(theme::bold(tr("Homework for the next game"), 13.0));
            ui.add_space(4.0);
            let hw = ui.add(
                egui::TextEdit::multiline(&mut f.homework)
                    .hint_text(tr("E.g. look at the minimap every time the wave comes back"))
                    .desired_rows(2)
                    .desired_width(ui.available_width() - 16.0)
                    .char_limit(notes::MAX_QUESTION)
                    .margin(vec2(8.0, 6.0)),
            );
            // A field always holds the keyboard: the player's shortcuts (space, D…)
            // must not act on the video underneath the dialog.
            if ui.memory(|m| m.focused().is_none()) {
                hw.request_focus();
            }
            if let Some(e) = &f.error {
                ui.add_space(8.0);
                ui.label(RichText::new(e).size(12.0).color(c.red));
            }
            ui.add_space(16.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::button(ui, Kind::Primary, None, tr("Finish review")).clicked() {
                    go = true;
                }
                if theme::button(ui, Kind::Secondary, None, tr("Cancel")).clicked() {
                    keep = false;
                }
            });
        });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            keep = false;
        }
        if go {
            match parse_moments(&f.keys, tr("Key point")) {
                Ok(keys) => return self.send_finish(f, keys),
                Err(e) => f.error = Some(e),
            }
        }
        if keep {
            self.coaching.finish = Some(f);
        }
    }

    /// Sends the wrap-up to the player: verdict on the previous homework, key
    /// points (added, edited, removed) and the review itself.
    fn send_finish(&mut self, f: Finish, keys: Parsed) {
        let Some(s) = self.coach.remote.clone() else { return };
        let (me, name) = (self.coach.code.clone(), self.author_name());
        if let (Some((video, ..)), Some(kept)) = (&f.prev, f.kept) {
            s.homework_kept(video, Some(kept));
        }
        // Key points that were in the dialog at opening and are gone now.
        let kept_ids: Vec<String> = keys.iter().filter_map(|k| k.0.clone()).collect();
        for id in f.old_keys.iter().filter(|id| !kept_ids.contains(id)) {
            s.remove_note(id);
        }
        for (id, t, text) in keys {
            s.upsert_note(Note {
                id: id.unwrap_or_else(notes::new_id),
                video: f.video.clone(),
                t,
                author: name.clone(),
                author_id: me.clone(),
                kind: NoteKind::Key,
                tag: String::new(),
                text,
                created_ms: crate::db::now_ms(),
            });
        }
        s.finish_review(&f.video, true, notes::clean(&f.homework, notes::MAX_QUESTION));
        self.notes_changed(&f.video);
    }

    /// "Request a review" dialog: question, recipients and optional moments.
    fn ask_ui(&mut self, ctx: &egui::Context, mut a: Ask) {
        let c = p();
        let (mut keep, mut go, mut withdraw) = (true, false, false);
        super::coach::sheet(ctx, "coaching-ask", 460.0, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(ic::HAND_WAVING).size(20.0).color(c.accent));
                ui.label(theme::bold(tr("Request a review"), 16.0));
            });
            ui.add_space(4.0);
            ui.label(theme::secondary(util::truncate(&a.title, 60), 12.0));
            ui.add_space(12.0);
            ui.label(theme::bold(tr("Question"), 13.0));
            ui.add_space(4.0);
            let q = ui.add(
                egui::TextEdit::multiline(&mut a.question)
                    .hint_text(tr("E.g. how can I manage my lane better?"))
                    .desired_rows(2)
                    .desired_width(ui.available_width() - 16.0)
                    .char_limit(notes::MAX_QUESTION)
                    .margin(vec2(8.0, 6.0)),
            );
            // Same as in `finish_ui`: keep the keyboard away from the player shortcuts.
            if ui.memory(|m| m.focused().is_none()) {
                q.request_focus();
            }
            if !a.to.is_empty() {
                ui.add_space(12.0);
                ui.label(theme::bold(tr("Send to"), 13.0));
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for (_, name, on) in a.to.iter_mut() {
                        ui.checkbox(on, util::truncate(name, 24));
                    }
                });
            }
            ui.add_space(12.0);
            ui.label(theme::bold(tr("Moments"), 13.0));
            ui.label(theme::secondary(tr("Optional. A specific question about one moment of the video."), 11.5));
            ui.add_space(6.0);
            let mut remove = None;
            for (i, m) in a.moments.iter_mut().enumerate() {
                if moment_editor(ui, m, tr("What should I have done?")) {
                    remove = Some(i);
                }
            }
            if let Some(i) = remove {
                a.moments.remove(i);
            }
            if a.moments.len() < MAX_MOMENTS && theme::button(ui, Kind::Plain, Some(ic::PLUS), &trf("Add a moment (at {time})", &[("time", &fmt_t(a.now))])).clicked() {
                a.moments.push(Moment::at(a.now));
            }
            if let Some(e) = &a.error {
                ui.add_space(8.0);
                ui.label(RichText::new(e).size(12.0).color(c.red));
            }
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                if a.existing && theme::button(ui, Kind::Destructive, None, tr("Withdraw the request")).clicked() {
                    withdraw = true;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_enabled_ui(!a.question.trim().is_empty(), |ui| {
                        if theme::button(ui, Kind::Primary, None, if a.existing { tr("Update") } else { tr("Send") }).clicked() {
                            go = true;
                        }
                    });
                    if theme::button(ui, Kind::Secondary, None, tr("Cancel")).clicked() {
                        keep = false;
                    }
                });
            });
        });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            keep = false;
        }
        if withdraw {
            let _ = self.db.close_review_request(&a.video);
            for id in &a.old_ids {
                // Empty author id: only the player's own notes can be deleted this way.
                self.db.delete_note_by(id, "");
            }
            self.after_ask(&a.video);
            self.toast(tr("Review request withdrawn").into(), false);
            return;
        }
        if go {
            let question = notes::clean(&a.question, notes::MAX_QUESTION);
            match parse_moments(&a.moments, tr("Moment")) {
                // The guards run first so an empty question is reported before a
                // malformed moment.
                _ if question.is_empty() => a.error = Some(tr("Write your question.").into()),
                _ if !a.to.is_empty() && a.to.iter().all(|(_, _, on)| !on) => a.error = Some(tr("Choose at least one coach.").into()),
                Ok(moments) => match self.save_ask(&a, &question, moments) {
                    Ok(()) => {
                        self.toast(if a.existing { tr("Review request updated").into() } else { tr("Review request sent").into() }, false);
                        return;
                    }
                    Err(e) => a.error = Some(trf("Could not save: {e}", &[("e", &e)])),
                },
                Err(e) => a.error = Some(e),
            }
        }
        if keep {
            self.coaching.ask = Some(a);
        }
    }

    /// Saves the request and its moments, and notifies the coaches who have not
    /// been told yet.
    fn save_ask(&mut self, a: &Ask, question: &str, moments: Parsed) -> rusqlite::Result<()> {
        // Everyone ticked: stored as "all my coaches" (empty list), which also
        // covers coaches accepted later.
        let to: Vec<String> = if a.to.iter().all(|(_, _, on)| *on) { Vec::new() } else { a.to.iter().filter(|(_, _, on)| *on).map(|(id, _, _)| id.clone()).collect() };
        // Coaches already notified (edited request): no duplicate notice.
        let told: Option<Vec<String>> = a.existing.then(|| self.local_request(&a.video).map(|r| r.to.clone()).unwrap_or_default());
        self.db.set_review_request(&a.video, question, &to)?;
        let notice = remote::notice::Notice::Review { video: a.video.clone(), title: a.title.clone(), question: question.to_string() };
        for (id, _, on) in &a.to {
            let already = match &told {
                None => false,
                Some(prev) => prev.is_empty() || prev.contains(id),
            };
            if *on && !already {
                // If sending fails, the coach still sees it at their next poll.
                let _ = remote::notice::send(&self.db, id, &notice);
            }
        }
        let kept: Vec<String> = moments.iter().filter_map(|m| m.0.clone()).collect();
        for id in a.old_ids.iter().filter(|id| !kept.contains(id)) {
            self.db.delete_note_by(id, "");
        }
        let name = self.author_name();
        for (id, t, text) in moments {
            self.db.upsert_note(&Note {
                id: id.unwrap_or_else(notes::new_id),
                video: a.video.clone(),
                t,
                author: name.clone(),
                author_id: String::new(),
                kind: NoteKind::Ask,
                tag: String::new(),
                text,
                created_ms: crate::db::now_ms(),
            })?;
        }
        self.after_ask(&a.video);
        Ok(())
    }

    /// Coach side: a followed player just requested a review. That player is
    /// polled right away (badge in the sidebar, video downloaded ahead of time)
    /// and the coach is notified.
    pub(super) fn review_asked(&mut self, from: String, _video: String, title: String, question: String) {
        let Some(name) = self.db.coach_peers().into_iter().find(|(id, _)| *id == from).map(|(_, n)| n) else { return };
        self.inbox_poll_now(&from);
        if let Some(s) = self.coach.remote.clone().filter(|s| s.id == from) {
            s.refresh();
        }
        let (title, question) = (util::truncate(title.trim(), 60), util::truncate(question.trim(), 80));
        let msg = match (title.is_empty(), question.is_empty()) {
            (true, true) => trf("{name} requests a review", &[("name", &name)]),
            (false, true) => trf("{name} requests a review on \"{title}\"", &[("name", &name), ("title", &title)]),
            (true, false) => trf("{name} requests a review: {question}", &[("name", &name), ("question", &question)]),
            (false, false) => trf("{name} requests a review on \"{title}\": {question}", &[("name", &name), ("title", &title), ("question", &question)]),
        };
        self.toast(msg, false);
        // Window hidden in the notification area: show its taskbar button, which
        // flashes without stealing the foreground from what is open.
        if !window::is_visible() && !window::hidden_for_game() {
            window::show_in_taskbar();
        }
    }

    /// After a request was sent or withdrawn: connected coaches reload the
    /// library (requests and questions) and the panel is refreshed.
    fn after_ask(&mut self, video: &str) {
        host::library_changed();
        host::notes_changed(video);
        self.coaching_reload();
        self.notes_changed(video);
    }

    /// The followed player's profile sheet: pending homework, past reviews and
    /// what the player's deaths were tagged with.
    fn profile_ui(&mut self, ctx: &egui::Context) {
        let Some(s) = self.coach.remote.clone() else {
            self.coaching.profile = false;
            return;
        };
        let c = p();
        let name = self.remote_name();
        let mut reviews = s.reviews();
        reviews.sort_by(|a, b| b.done_ms.total_cmp(&a.done_ms));
        let notes = s.all_notes();
        // Only the player's own death notes (empty author id) feed the chart.
        let deaths = tag_counts(notes.iter().filter(|n| n.author_id.is_empty() && n.kind == NoteKind::Death), 6);
        let pending = pending_homework(&reviews, "").cloned();
        let titles: HashMap<String, String> = self.coach.videos.iter().map(|v| (v.uuid.clone(), self.title_of(v))).collect();
        let (mut close, mut judge) = (false, None);
        super::coach::sheet(ctx, "coaching-profile", 520.0, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(ic::IDENTIFICATION_CARD).size(20.0).color(c.accent));
                ui.label(theme::bold(trf("{name}'s profile", &[("name", &util::truncate(&name, 30))]), 16.0));
            });
            ui.add_space(12.0);
            // Cap the scroll area so the sheet fits small windows.
            let max_h = (ctx.screen_rect().height() - 200.0).clamp(200.0, 560.0);
            egui::ScrollArea::vertical().id_salt("profile-scroll").max_height(max_h).show(ui, |ui| {
                if let Some(r) = &pending {
                    card(ui, |ui| {
                        ui.label(theme::bold(tr("Latest homework"), 12.0).color(c.text2));
                        ui.add_space(2.0);
                        ui.add(egui::Label::new(RichText::new(format!("\"{}\"", r.homework)).size(12.5).color(c.text)).wrap());
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label(theme::text(tr("Kept?"), 12.5));
                            if theme::button(ui, Kind::Secondary, None, tr("Yes")).clicked() {
                                judge = Some((r.video.clone(), true));
                            }
                            if theme::button(ui, Kind::Secondary, None, tr("No")).clicked() {
                                judge = Some((r.video.clone(), false));
                            }
                        });
                    });
                }
                ui.label(theme::bold(tr("Reviews"), 13.0));
                ui.add_space(4.0);
                if reviews.is_empty() {
                    ui.label(theme::secondary(tr("No finished review yet."), 12.0));
                }
                for r in reviews.iter().take(30) {
                    let title = titles.get(&r.video).cloned().unwrap_or_else(|| tr("Video removed").into());
                    ui.horizontal(|ui| {
                        ui.label(theme::secondary(util::day_label(r.done_ms), 11.5));
                        ui.label(theme::text(util::truncate(&title, 34), 12.5));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            match r.homework_kept {
                                Some(true) => ui.label(RichText::new(tr("Kept")).size(11.5).color(c.green)),
                                Some(false) => ui.label(RichText::new(tr("Not kept")).size(11.5).color(c.red)),
                                None => ui.label(""),
                            };
                            if !r.homework.is_empty() {
                                let (t, col) = if r.homework_read { (tr("Read"), c.text2) } else { (tr("Unread"), c.text3) };
                                ui.label(RichText::new(t).size(11.5).color(col));
                            }
                        });
                    });
                    if !r.homework.is_empty() {
                        ui.horizontal(|ui| {
                            ui.add_space(12.0);
                            ui.add(egui::Label::new(RichText::new(trf("Homework: {text}", &[("text", &r.homework)])).size(11.5).color(c.text2)).wrap());
                        });
                    }
                    ui.add_space(6.0);
                }
                ui.add_space(10.0);
                ui.label(theme::bold(tr("Causes of their deaths"), 13.0));
                ui.add_space(4.0);
                if deaths.is_empty() {
                    ui.label(theme::secondary(tr("The player has not reviewed their deaths yet."), 12.0));
                } else {
                    bars(ui, &deaths, c.red);
                }
            });
            ui.add_space(16.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::button(ui, Kind::Primary, None, tr("Close")).clicked() {
                    close = true;
                }
            });
        });
        if let Some((video, kept)) = judge {
            s.homework_kept(&video, Some(kept));
        }
        if close || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.coaching.profile = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipients_are_named() {
        let coaches = vec![("a".to_string(), "Lea".to_string()), ("b".to_string(), "Max".to_string()), ("c".to_string(), "Tom".to_string())];
        assert_eq!(recipients_label(&[], &coaches), "Sent to all your coaches");
        assert_eq!(recipients_label(&["b".into()], &coaches), "Sent to Max");
        assert_eq!(recipients_label(&["a".into(), "c".into()], &coaches), "Sent to Lea and Tom");
        assert_eq!(recipients_label(&[], &coaches[..1]), "Sent to Lea");
        assert_eq!(recipients_label(&["zz".into()], &coaches), "Sent to a coach you no longer have");
    }

    /// A death note with the given tag.
    fn note(tag: &str) -> Note {
        Note {
            id: notes::new_id(),
            video: "v".into(),
            t: 0.0,
            author: String::new(),
            author_id: String::new(),
            kind: NoteKind::Death,
            tag: tag.into(),
            text: String::new(),
            created_ms: 0.0,
        }
    }

    /// A review with only the fields `pending_homework` looks at.
    fn review(video: &str, done_ms: f64, homework: &str, kept: Option<bool>) -> Review {
        Review {
            video: video.into(),
            coach_id: "c".into(),
            coach_name: "C".into(),
            done_ms,
            seen: false,
            homework: homework.into(),
            homework_read: false,
            homework_kept: kept,
        }
    }

    #[test]
    fn times_parse_and_format() {
        assert_eq!(parse_t("14:20"), Some(860.0));
        assert_eq!(parse_t(" 1:02:03 "), Some(3723.0));
        assert_eq!(parse_t("95"), Some(95.0));
        assert_eq!(parse_t("1:60"), None);
        assert_eq!(parse_t("-3"), None);
        assert_eq!(parse_t(""), None);
        assert_eq!(parse_t("1:2:3:4"), None);
        assert_eq!(parse_t("abc"), None);
        assert_eq!(parse_t(&fmt_t(860.4)), Some(860.0));
    }

    #[test]
    fn tags_are_counted() {
        let notes = [note("Vision"), note("Vision"), note("Placement"), note(""), note(" Wave ")];
        let c = tag_counts(notes.iter(), 2);
        assert_eq!(c, vec![("Vision".to_string(), 2), ("Placement".to_string(), 1)]);
    }

    #[test]
    fn pending_homework_is_the_latest_unjudged() {
        let r = [
            review("a", 1.0, "old", None),
            review("b", 3.0, "judged", Some(true)),
            review("c", 2.0, "recent", None),
            review("d", 4.0, "", None),
        ];
        assert_eq!(pending_homework(&r, "x").map(|r| r.video.as_str()), Some("c"));
        assert_eq!(pending_homework(&r, "c").map(|r| r.video.as_str()), Some("a"));
        assert!(pending_homework(&[], "").is_none());
    }

    #[test]
    fn moments_are_checked() {
        // The text is cleaned (trimmed, control characters dropped) and the empty
        // second line is skipped.
        let ok = [Moment { id: None, time: "1:00".into(), text: " Ward \u{202e}".into() }, Moment::at(5.0)];
        let got = parse_moments(&ok, "Key point").unwrap();
        assert_eq!(got, vec![(None, 60.0, "Ward".to_string())]);
        let bad = [Moment { id: None, time: "x".into(), text: "a".into() }];
        assert!(parse_moments(&bad, "Key point").is_err());
    }
}
