//! Coaching : synthèse et devoir à la fin d'une analyse, demandes de review,
//! notes du coach par thème, fiche du joueur.
//! (Périmètre de l'agent « Coaching ».)

use super::*;
use crate::db::Review;
use crate::notes::{self, Note, NoteKind, ReviewRequest};

/// Points clés au plus dans une synthèse.
const MAX_KEYS: usize = 3;
/// Moments au plus dans une demande de review.
const MAX_MOMENTS: usize = 5;
/// Longueur d'un point clé ou d'un moment (texte court).
const SHORT_TEXT: usize = 160;

/// Instant saisi dans une fenêtre : position « m:ss » et commentaire.
struct Moment {
    /// Note existante modifiée (sinon nouvelle note).
    id: Option<String>,
    time: String,
    text: String,
}

impl Moment {
    fn at(t: f64) -> Self {
        Self { id: None, time: fmt_t(t), text: String::new() }
    }
}

/// Fenêtre « Terminer l'analyse » (coach).
struct Finish {
    video: String,
    title: String,
    keys: Vec<Moment>,
    homework: String,
    /// Mes notes sur la vidéo, pour en faire un point clé : (instant, texte).
    mine: Vec<(f64, String)>,
    /// Point clé dont la liste « depuis une note » est ouverte.
    pick: Option<usize>,
    /// Devoir précédent non jugé : (vidéo, titre, devoir) et réponse choisie.
    prev: Option<(String, String, String)>,
    kept: Option<bool>,
    /// Points clés déjà envoyés pour cette vidéo (retirés s'ils disparaissent).
    old_keys: Vec<String>,
    now: f64,
    error: Option<String>,
}

/// Fenêtre « Demander une review » (joueur).
struct Ask {
    video: String,
    title: String,
    question: String,
    moments: Vec<Moment>,
    /// Demande déjà envoyée (modification).
    existing: bool,
    old_ids: Vec<String>,
    now: f64,
    error: Option<String>,
    /// Coachs acceptés (identité, nom) et s'ils reçoivent la demande.
    to: Vec<(String, String, bool)>,
}

/// « Envoyée à Max et Léa », « Envoyée à tous tes coachs ».
fn recipients_label(to: &[String], allowed: &[(String, String)]) -> String {
    let names: Vec<&str> = allowed.iter().filter(|(id, _)| to.contains(id)).map(|(_, n)| n.as_str()).collect();
    if to.is_empty() || names.len() == allowed.len() && allowed.len() > 1 {
        return if allowed.len() == 1 { format!("Envoyée à {}", allowed[0].1) } else { "Envoyée à tous tes coachs".into() };
    }
    match names.as_slice() {
        [] => "Envoyée à un coach que tu n'as plus".into(),
        [one] => format!("Envoyée à {one}"),
        [rest @ .., last] => format!("Envoyée à {} et {last}", rest.join(", ")),
    }
}

#[derive(Default)]
pub(super) struct CoachingUi {
    finish: Option<Finish>,
    ask: Option<Ask>,
    /// Fiche du joueur suivi ouverte.
    profile: bool,
    /// Côté joueur : demandes de review en attente.
    requests: Vec<ReviewRequest>,
    /// Côté coach : seulement les vidéos à analyser.
    only_requests: bool,
    /// Côté joueur : points clés et questions de la vidéo ouverte (rechargés
    /// régulièrement : les notes changent aussi depuis le panneau de notes).
    panel: Option<(String, Instant, Vec<Note>)>,
    /// Vidéos déjà signalées (« X a ajouté une note »), une fois par session.
    notified: HashSet<String>,
}

// ---------------------------------------------------------------- Logique pure

/// Instant « m:ss » (ou « h:mm:ss »).
pub(super) fn fmt_t(t: f64) -> String {
    util::fmt_dur(t)
}

/// « 14:20 », « 1:02:03 » ou « 95 » (secondes) → secondes.
pub(super) fn parse_t(s: &str) -> Option<f64> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    if parts.len() > 3 || parts.iter().any(|p| p.is_empty() || p.len() > 4 || !p.chars().all(|c| c.is_ascii_digit())) {
        return None;
    }
    let mut total = 0.0;
    for (i, p) in parts.iter().enumerate() {
        let v: f64 = p.parse().ok()?;
        if i > 0 && v >= 60.0 {
            return None;
        }
        total = total * 60.0 + v;
    }
    Some(total)
}

/// Thèmes les plus fréquents, du plus au moins fréquent (au plus `max`).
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

/// Dernier devoir laissé et pas encore jugé (hors vidéo `except`).
pub(super) fn pending_homework<'a>(reviews: &'a [Review], except: &str) -> Option<&'a Review> {
    reviews
        .iter()
        .filter(|r| r.video != except && !r.homework.is_empty() && r.homework_kept.is_none())
        .max_by(|a, b| a.done_ms.total_cmp(&b.done_ms))
}

type Parsed = Vec<(Option<String>, f64, String)>;

/// Moments d'une fenêtre → (note existante, instant, texte) vérifiés ; les
/// lignes sans texte sont ignorées.
fn parse_moments(moments: &[Moment], what: &str) -> Result<Parsed, String> {
    let mut out = Vec::new();
    for m in moments {
        let text = notes::clean(&m.text, SHORT_TEXT);
        if text.is_empty() {
            continue;
        }
        let t = parse_t(&m.time).ok_or_else(|| format!("{what} : instant « {} » invalide (m:ss)", m.time.trim()))?;
        out.push((m.id.clone(), t, text));
    }
    Ok(out)
}

// ---------------------------------------------------------------- Petits éléments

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

fn card_title(ui: &mut Ui, icon: &str, title: &str) {
    let c = p();
    ui.horizontal(|ui| {
        ui.label(RichText::new(icon).size(15.0).color(c.accent));
        ui.label(theme::bold(title, 13.0));
    });
    ui.add_space(6.0);
}

/// Ligne « 14:20  texte », cliquable (aller à l'instant).
fn moment_row(ui: &mut Ui, t: f64, text: &str) -> egui::Response {
    let c = p();
    let resp = ui
        .horizontal_top(|ui| {
            ui.label(RichText::new(fmt_t(t)).size(12.0).color(c.accent).family(theme::bold_family()));
            ui.add(egui::Label::new(RichText::new(text).size(12.5).color(c.text)).wrap());
        })
        .response
        .interact(Sense::click());
    if resp.hovered() {
        ui.painter().rect_stroke(resp.rect.expand(2.0), Rounding::same(5.0), Stroke::new(1.0_f32, c.separator));
    }
    ui.add_space(3.0);
    resp.on_hover_text("Aller à ce moment").on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Barres horizontales (thème, nombre).
fn bars(ui: &mut Ui, rows: &[(String, usize)], color: Color32) {
    let c = p();
    let max = rows.iter().map(|r| r.1).max().unwrap_or(1).max(1) as f32;
    for (tag, n) in rows {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
        let painter = ui.painter();
        painter.text(rect.left_center(), Align2::LEFT_CENTER, util::truncate(tag, 14), FontId::proportional(12.0), c.text);
        let track = Rect::from_min_max(pos2(rect.left() + 96.0, rect.center().y - 5.0), pos2(rect.right() - 28.0, rect.center().y + 5.0));
        painter.rect_filled(track, Rounding::same(5.0), c.control);
        let w = track.width() * (*n as f32 / max);
        painter.rect_filled(Rect::from_min_size(track.min, vec2(w.max(6.0), track.height())), Rounding::same(5.0), color);
        painter.text(rect.right_center(), Align2::RIGHT_CENTER, n.to_string(), FontId::new(12.0, theme::bold_family()), c.text2);
    }
}

/// Rangée « instant + texte + retirer » d'une fenêtre. Renvoie (retirer, choisir une note).
fn moment_editor(ui: &mut Ui, m: &mut Moment, hint: &str, pick: bool) -> (bool, bool) {
    let (mut remove, mut picked) = (false, false);
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut m.time).desired_width(52.0).char_limit(8).margin(vec2(6.0, 5.0)))
            .on_hover_text("Instant (m:ss)");
        // Champ de l'instant, boutons et espacements déduits (marges internes comprises).
        let w = ui.available_width() - if pick { 92.0 } else { 54.0 };
        ui.add(egui::TextEdit::singleline(&mut m.text).hint_text(hint).desired_width(w).char_limit(SHORT_TEXT).margin(vec2(6.0, 5.0)));
        if pick && theme::icon_button(ui, ic::NOTE_PENCIL, false, "Depuis une de mes notes").clicked() {
            picked = true;
        }
        if theme::icon_button(ui, ic::X, false, "Retirer").clicked() {
            remove = true;
        }
    });
    ui.add_space(4.0);
    (remove, picked)
}

impl App {
    /// Recharge l'état du coaching côté joueur (demandes, panneau).
    pub(super) fn coaching_reload(&mut self) {
        self.coaching.requests = self.db.review_requests();
        self.coaching.panel = None;
    }

    /// Notes modifiées par l'autre côté (`CoachEvent::NotesChanged`).
    pub(super) fn coaching_notes_event(&mut self, video: String, by: Option<String>) {
        self.coaching.panel = None;
        self.notes_changed(&video);
        // Côté joueur : un message discret, une fois par vidéo, fenêtre à l'écran.
        if let Some(name) = by {
            let watching = self.live.as_ref().is_some_and(|l| l.uuid == video);
            if window::is_visible() && !watching && self.coaching.notified.insert(video.clone()) {
                let title = self.videos.iter().find(|v| v.uuid == video).map(|v| self.title_of(v)).unwrap_or_default();
                self.toast(format!("{name} a ajouté une note sur « {title} »"), false);
            }
        }
    }

    fn local_request(&self, video: &str) -> Option<&ReviewRequest> {
        self.coaching.requests.iter().find(|r| r.video == video)
    }

    /// Boutons de la barre d'outils du lecteur liés au coaching (vidéo locale
    /// ou vidéo d'un joueur suivi). La barre est disposée de droite à gauche.
    pub(super) fn coaching_toolbar(&mut self, ui: &mut Ui, pl: &mut Player, v: &VideoRow) {
        if is_remote(v) {
            // Case cochée par le coach : le joueur voit « Analysée » sur la vidéo.
            if let Some(s) = self.coach.remote.clone() {
                let done = s.reviewed(&v.uuid);
                let (kind, icon) = if done { (Kind::Primary, icf::CHECK_SQUARE) } else { (Kind::Secondary, ic::SQUARE) };
                let hover = if done {
                    "Décoche pour annuler l'analyse (les points clés restent)"
                } else {
                    "Points clés et devoir, puis le joueur voit « Analysée » sur la vidéo"
                };
                if theme::button(ui, kind, Some(icon), "Analyse terminée").on_hover_text(hover).clicked() {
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
            if theme::button(ui, Kind::Primary, Some(ic::HAND_WAVING), "Review demandée").on_hover_text("Modifier ou retirer la demande").clicked() {
                self.open_ask(v, pl.position());
            }
        } else if self.has_allowed_coach()
            && theme::button(ui, Kind::Secondary, Some(ic::HAND_WAVING), "Demander une review")
                .on_hover_text("Choisis le ou les coachs qui verront ta question")
                .clicked()
        {
            self.open_ask(v, pl.position());
        }
    }

    // ---------------------------------------------------------------- Panneau latéral

    /// Haut du panneau latéral du lecteur (synthèse, devoir, demande).
    pub(super) fn coaching_panel(&mut self, ui: &mut Ui, pl: &mut Player, v: &VideoRow) {
        if is_remote(v) {
            self.coach_panel(ui, pl, v);
        } else {
            self.player_panel(ui, pl, v);
        }
    }

    /// Côté joueur : analyses reçues (points clés, devoir) et demande envoyée.
    fn player_panel(&mut self, ui: &mut Ui, pl: &mut Player, v: &VideoRow) {
        let reviews: Vec<Review> = self.reviews.iter().filter(|r| r.video == v.uuid).cloned().collect();
        let request = self.local_request(&v.uuid).cloned();
        if reviews.is_empty() && request.is_none() {
            return;
        }
        let stale = self.coaching.panel.as_ref().is_none_or(|(id, at, _)| *id != v.uuid || at.elapsed() > Duration::from_secs(2));
        if stale {
            let notes: Vec<Note> = self.db.notes_of(&v.uuid).into_iter().filter(|n| matches!(n.kind, NoteKind::Key | NoteKind::Ask)).collect();
            self.coaching.panel = Some((v.uuid.clone(), Instant::now(), notes));
        }
        let notes = self.coaching.panel.as_ref().map(|p| p.2.clone()).unwrap_or_default();
        let c = p();
        let mut seek = None;
        let mut read: Option<(String, bool)> = None;
        let mut edit = false;
        for r in &reviews {
            card(ui, |ui| {
                card_title(ui, ic::CHECK_CIRCLE, &format!("Analyse de {}", util::truncate(&r.coach_name, 24)));
                let keys: Vec<&Note> = notes.iter().filter(|n| n.kind == NoteKind::Key && n.author_id == r.coach_id).collect();
                if keys.is_empty() && r.homework.is_empty() {
                    ui.label(theme::secondary("Analyse terminée.", 12.0));
                }
                for n in keys {
                    if moment_row(ui, n.t, &n.text).clicked() {
                        seek = Some(n.t);
                    }
                }
                if !r.homework.is_empty() {
                    ui.add_space(6.0);
                    ui.label(theme::bold("Devoir pour la prochaine partie", 12.0).color(c.text2));
                    ui.add_space(2.0);
                    ui.add(egui::Label::new(RichText::new(&r.homework).size(12.5).color(c.text)).wrap());
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let mut on = r.homework_read;
                        if ui.checkbox(&mut on, "Lu").changed() {
                            read = Some((r.coach_id.clone(), on));
                        }
                        match r.homework_kept {
                            Some(true) => ui.label(RichText::new(format!("{} Tenu", icf::CHECK_CIRCLE)).size(12.0).color(c.green)),
                            Some(false) => ui.label(RichText::new(format!("{} Pas tenu", icf::X_CIRCLE)).size(12.0).color(c.red)),
                            None => ui.label(""),
                        };
                    });
                }
            });
        }
        if let Some(req) = &request {
            card(ui, |ui| {
                card_title(ui, ic::HAND_WAVING, "Review demandée");
                ui.label(theme::secondary(recipients_label(&req.to, &self.coach.allowed), 11.5));
                ui.add_space(2.0);
                ui.add(egui::Label::new(RichText::new(&req.question).size(12.5).color(c.text)).wrap());
                ui.add_space(4.0);
                for n in notes.iter().filter(|n| n.kind == NoteKind::Ask && n.author_id.is_empty()) {
                    if moment_row(ui, n.t, &n.text).clicked() {
                        seek = Some(n.t);
                    }
                }
                ui.add_space(4.0);
                if theme::button(ui, Kind::Secondary, None, "Modifier").clicked() {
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
                self.toast(format!("Enregistrement impossible : {e}"), true);
            }
            self.reviews = self.db.reviews();
            // Le coach connecté voit « lu » à la prochaine liste.
            host::library_changed();
        }
    }

    /// Côté coach : demande du joueur et ma synthèse sur cette vidéo.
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
                card_title(ui, ic::HAND_WAVING, &format!("{} demande une review", util::truncate(&player, 20)));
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
                card_title(ui, ic::CHECK_CIRCLE, "Ton analyse");
                for n in notes.iter().filter(|n| n.kind == NoteKind::Key && n.author_id == me) {
                    if moment_row(ui, n.t, &n.text).clicked() {
                        seek = Some(n.t);
                    }
                }
                if !r.homework.is_empty() {
                    ui.add_space(6.0);
                    ui.label(theme::bold("Devoir", 12.0).color(c.text2));
                    ui.add(egui::Label::new(RichText::new(&r.homework).size(12.5).color(c.text)).wrap());
                    ui.add_space(4.0);
                    let (txt, col) = if r.homework_read { ("Lu par le joueur", c.green) } else { ("Pas encore lu", c.text3) };
                    ui.label(RichText::new(txt).size(11.5).color(col));
                }
            });
        }
        if let Some(t) = seek {
            pl.seek(t);
        }
    }

    /// Icônes en bas à gauche de la miniature (demande de review…).
    pub(super) fn coaching_badges(&self, v: &VideoRow) -> Vec<&'static str> {
        let requested = if is_remote(v) {
            self.coach.remote.as_ref().is_some_and(|s| s.has_request(&v.uuid))
        } else {
            self.local_request(&v.uuid).is_some()
        };
        if requested { vec![ic::HAND_WAVING] } else { vec![] }
    }

    // ---------------------------------------------------------------- Bibliothèque du joueur (coach)

    /// Boutons de la barre de la bibliothèque distante (de droite à gauche).
    pub(super) fn coaching_library_bar(&mut self, ui: &mut Ui, s: &Arc<client::Session>) {
        let n = s.requests().iter().filter(|r| self.coach.videos.iter().any(|v| v.uuid == r.video)).count();
        if n > 0 || self.coaching.only_requests {
            let kind = if self.coaching.only_requests { Kind::Primary } else { Kind::Secondary };
            if theme::button(ui, kind, Some(ic::HAND_WAVING), &format!("À analyser · {n}")).on_hover_text("Vidéos où le joueur demande une review").clicked() {
                self.coaching.only_requests = !self.coaching.only_requests;
            }
        }
        if theme::icon_button(ui, ic::IDENTIFICATION_CARD, self.coaching.profile, "Fiche du joueur").clicked() {
            self.open_profile();
        }
    }

    /// Filtre « À analyser » de la bibliothèque distante.
    pub(super) fn coaching_filter(&mut self, s: &Arc<client::Session>, rows: Vec<VideoRow>) -> Vec<VideoRow> {
        if !self.coaching.only_requests {
            return rows;
        }
        if s.requests().is_empty() {
            self.coaching.only_requests = false;
            return rows;
        }
        rows.into_iter().filter(|v| s.has_request(&v.uuid)).collect()
    }

    pub(super) fn open_profile(&mut self) {
        if self.coach.remote.is_some() {
            self.coaching.profile = true;
        }
    }

    // ---------------------------------------------------------------- Ouverture des fenêtres

    fn open_finish(&mut self, s: &Arc<client::Session>, v: &VideoRow, now: f64) {
        let me = self.coach.code.clone();
        let notes = s.notes(&v.uuid);
        let old: Vec<&Note> = notes.iter().filter(|n| n.kind == NoteKind::Key && n.author_id == me).collect();
        let keys: Vec<Moment> = if old.is_empty() {
            vec![Moment::at(now)]
        } else {
            old.iter().take(MAX_KEYS).map(|n| Moment { id: Some(n.id.clone()), time: fmt_t(n.t), text: n.text.clone() }).collect()
        };
        let mine = notes.iter().filter(|n| n.kind == NoteKind::Note && n.author_id == me).map(|n| (n.t, n.text.clone())).collect();
        let reviews = s.reviews();
        let prev = pending_homework(&reviews, &v.uuid).map(|r| {
            let title = self.coach.videos.iter().find(|x| x.uuid == r.video).map(|x| self.title_of(x)).unwrap_or_else(|| "Vidéo retirée".into());
            (r.video.clone(), title, r.homework.clone())
        });
        let homework = reviews.iter().find(|r| r.video == v.uuid).map(|r| r.homework.clone()).unwrap_or_default();
        self.coaching.finish = Some(Finish {
            video: v.uuid.clone(),
            title: self.title_of(v),
            keys,
            homework,
            mine,
            pick: None,
            prev,
            kept: None,
            old_keys: old.iter().map(|n| n.id.clone()).collect(),
            now,
            error: None,
        });
    }

    fn open_ask(&mut self, v: &VideoRow, now: f64) {
        let req = self.local_request(&v.uuid).cloned();
        // Les questions d'une demande déjà close restent en historique : une
        // nouvelle demande repart de zéro.
        let old: Vec<Note> = if req.is_some() {
            self.db.notes_of(&v.uuid).into_iter().filter(|n| n.kind == NoteKind::Ask && n.author_id.is_empty()).collect()
        } else {
            Vec::new()
        };
        let moments = old.iter().map(|n| Moment { id: Some(n.id.clone()), time: fmt_t(n.t), text: n.text.clone() }).collect();
        let sent_to = req.as_ref().map(|r| r.to.clone()).unwrap_or_default();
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

    // ---------------------------------------------------------------- Fenêtres

    /// Fenêtres du coaching ; `true` si l'une d'elles est ouverte.
    pub(super) fn coaching_dialogs_ui(&mut self, ctx: &egui::Context) -> bool {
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

    fn finish_ui(&mut self, ctx: &egui::Context, mut f: Finish) {
        let c = p();
        let (mut keep, mut go) = (true, false);
        super::coach::sheet(ctx, "coaching-finish", 460.0, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(ic::CHECK_CIRCLE).size(20.0).color(c.accent));
                ui.label(theme::bold("Terminer l'analyse", 16.0));
            });
            ui.add_space(4.0);
            ui.label(theme::secondary(util::truncate(&f.title, 60), 12.0));
            ui.add_space(12.0);
            if let Some((_, title, hw)) = &f.prev {
                card(ui, |ui| {
                    ui.label(theme::bold("Devoir précédent", 12.0).color(c.text2));
                    ui.add_space(2.0);
                    ui.add(egui::Label::new(RichText::new(format!("« {hw} »")).size(12.5).color(c.text)).wrap());
                    ui.label(theme::secondary(util::truncate(title, 50), 11.0));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(theme::text("Tenu ?", 12.5));
                        for (val, label) in [(Some(true), "Oui"), (Some(false), "Non")] {
                            let kind = if f.kept == val { Kind::Primary } else { Kind::Secondary };
                            if theme::button(ui, kind, None, label).clicked() {
                                f.kept = if f.kept == val { None } else { val };
                            }
                        }
                    });
                });
            }
            ui.label(theme::bold("Points clés", 13.0));
            ui.label(theme::secondary("Jusqu'à 3. Le joueur les voit en haut de la vidéo.", 11.5));
            ui.add_space(6.0);
            let mut remove = None;
            let can_pick = !f.mine.is_empty();
            for (i, m) in f.keys.iter_mut().enumerate() {
                let (rm, pick) = moment_editor(ui, m, "Ce qu'il faut retenir", can_pick);
                if rm {
                    remove = Some(i);
                }
                if pick {
                    f.pick = if f.pick == Some(i) { None } else { Some(i) };
                }
                if f.pick == Some(i) {
                    let mut chosen = None;
                    egui::Frame::none().fill(c.control).rounding(Rounding::same(7.0)).inner_margin(Margin::same(6.0)).show(ui, |ui| {
                        egui::ScrollArea::vertical().id_salt("finish-pick").max_height(120.0).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            for (t, text) in &f.mine {
                                if moment_row(ui, *t, &util::truncate(text, 70)).clicked() {
                                    chosen = Some((*t, text.clone()));
                                }
                            }
                        });
                    });
                    ui.add_space(6.0);
                    if let Some((t, text)) = chosen {
                        m.time = fmt_t(t);
                        m.text = text.chars().take(SHORT_TEXT).collect();
                        f.pick = None;
                    }
                }
            }
            if let Some(i) = remove {
                f.keys.remove(i);
                f.pick = None;
            }
            if f.keys.len() < MAX_KEYS && theme::button(ui, Kind::Plain, Some(ic::PLUS), &format!("Ajouter un point clé (à {})", fmt_t(f.now))).clicked() {
                f.keys.push(Moment::at(f.now));
            }
            ui.add_space(12.0);
            ui.label(theme::bold("Devoir pour la prochaine partie", 13.0));
            ui.add_space(4.0);
            let hw = ui.add(
                egui::TextEdit::multiline(&mut f.homework)
                    .hint_text("Ex. : regarder la minimap à chaque retour de vague")
                    .desired_rows(2)
                    .desired_width(ui.available_width() - 16.0)
                    .char_limit(notes::MAX_QUESTION)
                    .margin(vec2(8.0, 6.0)),
            );
            // Un champ a toujours le clavier : les raccourcis du lecteur
            // (espace, D…) ne passent pas sous la fenêtre.
            if ui.memory(|m| m.focused().is_none()) {
                hw.request_focus();
            }
            if let Some(e) = &f.error {
                ui.add_space(8.0);
                ui.label(RichText::new(e).size(12.0).color(c.red));
            }
            ui.add_space(16.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::button(ui, Kind::Primary, None, "Terminer l'analyse").clicked() {
                    go = true;
                }
                if theme::button(ui, Kind::Secondary, None, "Annuler").clicked() {
                    keep = false;
                }
            });
        });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            keep = false;
        }
        if go {
            match parse_moments(&f.keys, "Point clé") {
                Ok(keys) => return self.send_finish(f, keys),
                Err(e) => f.error = Some(e),
            }
        }
        if keep {
            self.coaching.finish = Some(f);
        }
    }

    fn send_finish(&mut self, f: Finish, keys: Parsed) {
        let Some(s) = self.coach.remote.clone() else { return };
        let (me, name) = (self.coach.code.clone(), self.author_name());
        if let (Some((video, ..)), Some(kept)) = (&f.prev, f.kept) {
            s.homework_kept(video, Some(kept));
        }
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

    fn ask_ui(&mut self, ctx: &egui::Context, mut a: Ask) {
        let c = p();
        let (mut keep, mut go, mut withdraw) = (true, false, false);
        super::coach::sheet(ctx, "coaching-ask", 460.0, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(ic::HAND_WAVING).size(20.0).color(c.accent));
                ui.label(theme::bold("Demander une review", 16.0));
            });
            ui.add_space(4.0);
            ui.label(theme::secondary(util::truncate(&a.title, 60), 12.0));
            ui.add_space(12.0);
            ui.label(theme::bold("Question", 13.0));
            ui.add_space(4.0);
            let q = ui.add(
                egui::TextEdit::multiline(&mut a.question)
                    .hint_text("Ex. : comment mieux gérer ma lane ?")
                    .desired_rows(2)
                    .desired_width(ui.available_width() - 16.0)
                    .char_limit(notes::MAX_QUESTION)
                    .margin(vec2(8.0, 6.0)),
            );
            if ui.memory(|m| m.focused().is_none()) {
                q.request_focus();
            }
            if !a.to.is_empty() {
                ui.add_space(12.0);
                ui.label(theme::bold("Envoyer à", 13.0));
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for (_, name, on) in a.to.iter_mut() {
                        ui.checkbox(on, util::truncate(name, 24));
                    }
                });
            }
            ui.add_space(12.0);
            ui.label(theme::bold("Moments", 13.0));
            ui.label(theme::secondary("Facultatif. Une question précise à un instant de la vidéo.", 11.5));
            ui.add_space(6.0);
            let mut remove = None;
            for (i, m) in a.moments.iter_mut().enumerate() {
                if moment_editor(ui, m, "Qu'aurais-je dû faire ?", false).0 {
                    remove = Some(i);
                }
            }
            if let Some(i) = remove {
                a.moments.remove(i);
            }
            if a.moments.len() < MAX_MOMENTS && theme::button(ui, Kind::Plain, Some(ic::PLUS), &format!("Ajouter un moment (à {})", fmt_t(a.now))).clicked() {
                a.moments.push(Moment::at(a.now));
            }
            if let Some(e) = &a.error {
                ui.add_space(8.0);
                ui.label(RichText::new(e).size(12.0).color(c.red));
            }
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                if a.existing && theme::button(ui, Kind::Destructive, None, "Retirer la demande").clicked() {
                    withdraw = true;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_enabled_ui(!a.question.trim().is_empty(), |ui| {
                        if theme::button(ui, Kind::Primary, None, if a.existing { "Mettre à jour" } else { "Envoyer" }).clicked() {
                            go = true;
                        }
                    });
                    if theme::button(ui, Kind::Secondary, None, "Annuler").clicked() {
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
                self.db.delete_note_by(id, "");
            }
            self.after_ask(&a.video);
            self.toast("Demande de review retirée".into(), false);
            return;
        }
        if go {
            let question = notes::clean(&a.question, notes::MAX_QUESTION);
            match parse_moments(&a.moments, "Moment") {
                _ if question.is_empty() => a.error = Some("Écris ta question.".into()),
                _ if !a.to.is_empty() && a.to.iter().all(|(_, _, on)| !on) => a.error = Some("Choisis au moins un coach.".into()),
                Ok(moments) => match self.save_ask(&a, &question, moments) {
                    Ok(()) => {
                        self.toast(if a.existing { "Demande de review mise à jour".into() } else { "Demande de review envoyée".into() }, false);
                        return;
                    }
                    Err(e) => a.error = Some(format!("Enregistrement impossible : {e}")),
                },
                Err(e) => a.error = Some(e),
            }
        }
        if keep {
            self.coaching.ask = Some(a);
        }
    }

    fn save_ask(&mut self, a: &Ask, question: &str, moments: Parsed) -> rusqlite::Result<()> {
        // Tous cochés : « tous mes coachs », y compris ceux acceptés plus tard.
        let to: Vec<String> = if a.to.iter().all(|(_, _, on)| *on) { Vec::new() } else { a.to.iter().filter(|(_, _, on)| *on).map(|(id, _, _)| id.clone()).collect() };
        self.db.set_review_request(&a.video, question, &to)?;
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

    /// Après une demande envoyée ou retirée : les coachs connectés rechargent
    /// la bibliothèque (demandes et questions), le panneau se met à jour.
    fn after_ask(&mut self, video: &str) {
        host::library_changed();
        host::notes_changed(video);
        self.coaching_reload();
        self.notes_changed(video);
    }

    fn profile_ui(&mut self, ctx: &egui::Context) {
        let Some(s) = self.coach.remote.clone() else {
            self.coaching.profile = false;
            return;
        };
        let c = p();
        let me = self.coach.code.clone();
        let name = self.remote_name();
        let mut reviews = s.reviews();
        reviews.sort_by(|a, b| b.done_ms.total_cmp(&a.done_ms));
        let notes = s.all_notes();
        let mine = tag_counts(notes.iter().filter(|n| n.author_id == me && matches!(n.kind, NoteKind::Note | NoteKind::Key)), 6);
        let deaths = tag_counts(notes.iter().filter(|n| n.author_id.is_empty() && n.kind == NoteKind::Death), 6);
        let pending = pending_homework(&reviews, "").cloned();
        let titles: HashMap<String, String> = self.coach.videos.iter().map(|v| (v.uuid.clone(), self.title_of(v))).collect();
        let (mut close, mut judge) = (false, None);
        super::coach::sheet(ctx, "coaching-profile", 520.0, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(ic::IDENTIFICATION_CARD).size(20.0).color(c.accent));
                ui.label(theme::bold(format!("Fiche de {}", util::truncate(&name, 30)), 16.0));
            });
            ui.add_space(12.0);
            let max_h = (ctx.screen_rect().height() - 200.0).clamp(200.0, 560.0);
            egui::ScrollArea::vertical().id_salt("profile-scroll").max_height(max_h).show(ui, |ui| {
                if let Some(r) = &pending {
                    card(ui, |ui| {
                        ui.label(theme::bold("Dernier devoir", 12.0).color(c.text2));
                        ui.add_space(2.0);
                        ui.add(egui::Label::new(RichText::new(format!("« {} »", r.homework)).size(12.5).color(c.text)).wrap());
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label(theme::text("Tenu ?", 12.5));
                            if theme::button(ui, Kind::Secondary, None, "Oui").clicked() {
                                judge = Some((r.video.clone(), true));
                            }
                            if theme::button(ui, Kind::Secondary, None, "Non").clicked() {
                                judge = Some((r.video.clone(), false));
                            }
                        });
                    });
                }
                ui.label(theme::bold("Analyses", 13.0));
                ui.add_space(4.0);
                if reviews.is_empty() {
                    ui.label(theme::secondary("Aucune analyse terminée pour l'instant.", 12.0));
                }
                for r in reviews.iter().take(30) {
                    let title = titles.get(&r.video).cloned().unwrap_or_else(|| "Vidéo retirée".into());
                    ui.horizontal(|ui| {
                        ui.label(theme::secondary(util::day_label(r.done_ms), 11.5));
                        ui.label(theme::text(util::truncate(&title, 34), 12.5));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            match r.homework_kept {
                                Some(true) => ui.label(RichText::new("Tenu").size(11.5).color(c.green)),
                                Some(false) => ui.label(RichText::new("Pas tenu").size(11.5).color(c.red)),
                                None => ui.label(""),
                            };
                            if !r.homework.is_empty() {
                                let (t, col) = if r.homework_read { ("Lu", c.text2) } else { ("Non lu", c.text3) };
                                ui.label(RichText::new(t).size(11.5).color(col));
                            }
                        });
                    });
                    if !r.homework.is_empty() {
                        ui.horizontal(|ui| {
                            ui.add_space(12.0);
                            ui.add(egui::Label::new(RichText::new(format!("Devoir : {}", r.homework)).size(11.5).color(c.text2)).wrap());
                        });
                    }
                    ui.add_space(6.0);
                }
                ui.add_space(10.0);
                ui.label(theme::bold("Thèmes de tes notes", 13.0));
                ui.add_space(4.0);
                if mine.is_empty() {
                    ui.label(theme::secondary("Ajoute un thème à tes notes pour les voir ici.", 12.0));
                } else {
                    bars(ui, &mine, c.accent);
                }
                ui.add_space(10.0);
                ui.label(theme::bold("Causes de ses morts", 13.0));
                ui.add_space(4.0);
                if deaths.is_empty() {
                    ui.label(theme::secondary("Le joueur n'a pas encore passé ses morts en revue.", 12.0));
                } else {
                    bars(ui, &deaths, c.red);
                }
            });
            ui.add_space(16.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::button(ui, Kind::Primary, None, "Fermer").clicked() {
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
        let coaches = vec![("a".to_string(), "Léa".to_string()), ("b".to_string(), "Max".to_string()), ("c".to_string(), "Tom".to_string())];
        assert_eq!(recipients_label(&[], &coaches), "Envoyée à tous tes coachs");
        assert_eq!(recipients_label(&["b".into()], &coaches), "Envoyée à Max");
        assert_eq!(recipients_label(&["a".into(), "c".into()], &coaches), "Envoyée à Léa et Tom");
        assert_eq!(recipients_label(&[], &coaches[..1]), "Envoyée à Léa");
        assert_eq!(recipients_label(&["zz".into()], &coaches), "Envoyée à un coach que tu n'as plus");
    }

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
        let notes = [note("Vision"), note("Vision"), note("Placement"), note(""), note(" Vague ")];
        let c = tag_counts(notes.iter(), 2);
        assert_eq!(c, vec![("Vision".to_string(), 2), ("Placement".to_string(), 1)]);
    }

    #[test]
    fn pending_homework_is_the_latest_unjudged() {
        let r = [
            review("a", 1.0, "ancien", None),
            review("b", 3.0, "jugé", Some(true)),
            review("c", 2.0, "récent", None),
            review("d", 4.0, "", None),
        ];
        assert_eq!(pending_homework(&r, "x").map(|r| r.video.as_str()), Some("c"));
        assert_eq!(pending_homework(&r, "c").map(|r| r.video.as_str()), Some("a"));
        assert!(pending_homework(&[], "").is_none());
    }

    #[test]
    fn moments_are_checked() {
        let ok = [Moment { id: None, time: "1:00".into(), text: " Ward \u{202e}".into() }, Moment::at(5.0)];
        let got = parse_moments(&ok, "Point clé").unwrap();
        assert_eq!(got, vec![(None, 60.0, "Ward".to_string())]);
        let bad = [Moment { id: None, time: "x".into(), text: "a".into() }];
        assert!(parse_moments(&bad, "Point clé").is_err());
    }
}
