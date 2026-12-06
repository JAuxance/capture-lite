//! Côté joueur : journal de progression (thèmes récurrents, objectif de partie).
//! (Périmètre de l'agent « Revue joueur ».)
//!
//! Les chiffres sont recalculés au plus une fois par seconde (`Snapshot`) ;
//! l'agrégation elle-même est faite de fonctions pures, testées en bas.

use super::notes_panel::{pill, plural};
use super::*;
use crate::notes::{self, Note, NoteKind};

/// Nombre de parties prises en compte par défaut.
const DEFAULT_N: usize = 20;
/// Taille des fenêtres comparées pour la tendance des morts.
const TREND_WINDOW: usize = 10;
/// Lignes affichées dans les listes (thèmes, objectifs, devoirs).
const MAX_TAGS: usize = 8;
const MAX_ROWS: usize = 8;

#[derive(Default)]
pub(super) struct JournalUi {
    /// Nombre de parties (0 = valeur par défaut).
    n: usize,
    /// Objectif en cours de saisie (None : celui des réglages).
    goal: Option<String>,
    snap: Option<Snapshot>,
}

struct GoalRow {
    video: String,
    goal: String,
    kept: Option<bool>,
    title: String,
}

struct HomeworkRow {
    video: String,
    coach_id: String,
    coach: String,
    text: String,
    read: bool,
    kept: Option<bool>,
    title: String,
}

struct Snapshot {
    at: Instant,
    n: usize,
    /// Parties retenues (au plus n).
    games: usize,
    /// Thèmes de toutes les notes (morts, notes, points clés).
    tags: Vec<(String, usize)>,
    /// Causes des morts passées en revue.
    causes: Vec<(String, usize)>,
    /// Morts par partie, la plus récente d'abord (parties avec événements).
    deaths: Vec<usize>,
    /// Morts passées en revue (notes `Death`) dans ces parties.
    reviewed: usize,
    goals: Vec<GoalRow>,
    goal_rate: Option<(usize, usize)>,
    homework: Vec<HomeworkRow>,
}

impl App {
    /// Une vidéo vient d'être enregistrée (objectif de partie à rattacher).
    pub(super) fn on_video_saved(&mut self, uuid: &str, kind: &str) {
        self.journal.snap = None;
        let goal = self.settings.goal.trim().to_string();
        if kind != "recording" || goal.is_empty() {
            return;
        }
        let in_game = self.videos.iter().find(|v| v.uuid == uuid).is_some_and(|v| v.game.is_some());
        if in_game {
            if let Err(e) = self.db.set_goal(uuid, &goal) {
                self.toast(format!("Objectif non rattaché : {e}"), true);
            }
        }
    }

    fn save_goal(&mut self, goal: &str) {
        let g = notes::clean(goal, notes::MAX_QUESTION).replace('\n', " ");
        if g == self.settings.goal {
            return;
        }
        self.settings.goal = g.clone();
        self.draft.goal = g.clone();
        self.shared.lock().unwrap().settings.goal = g;
        if let Err(e) = self.db.save_settings(&self.settings) {
            self.toast(format!("Impossible d'enregistrer l'objectif : {e}"), true);
        }
    }

    fn journal_snapshot(&self, n: usize) -> Snapshot {
        let mut games: Vec<&VideoRow> = self.videos.iter().filter(|v| v.kind == "recording" && !v.recycled()).collect();
        games.sort_by(|a, b| b.created_ms.total_cmp(&a.created_ms));
        games.truncate(n);
        let ids: HashSet<&str> = games.iter().map(|v| v.uuid.as_str()).collect();
        let all = self.db.all_notes();
        let in_games: Vec<&Note> = all.iter().filter(|x| ids.contains(x.video.as_str())).collect();
        let tags = tag_counts(in_games.iter().copied(), None);
        let causes = tag_counts(in_games.iter().copied(), Some(NoteKind::Death));
        let reviewed = in_games.iter().filter(|x| x.kind == NoteKind::Death && x.author_id.is_empty()).count();
        let deaths: Vec<usize> = games
            .iter()
            .filter_map(|v| {
                let evs = self.video_events(v);
                (!evs.is_empty()).then(|| evs.iter().filter(|(_, e)| e.kind == "death").count())
            })
            .collect();
        let title = |uuid: &str| self.videos.iter().find(|v| v.uuid == uuid).map(|v| self.title_of(v));
        let game_goals: Vec<(String, String, Option<bool>)> = self.db.goals().into_iter().filter(|(v, _, _)| ids.contains(v.as_str())).collect();
        let goal_rate = goal_rate(game_goals.iter().map(|g| g.2));
        let goals = game_goals
            .into_iter()
            .take(MAX_ROWS)
            .map(|(video, goal, kept)| GoalRow { title: title(&video).unwrap_or_default(), video, goal, kept })
            .collect();
        let homework = self
            .reviews
            .iter()
            .filter(|r| !r.homework.trim().is_empty())
            .take(MAX_ROWS)
            .map(|r| HomeworkRow {
                video: r.video.clone(),
                coach_id: r.coach_id.clone(),
                coach: if r.coach_name.trim().is_empty() { "Coach".into() } else { r.coach_name.clone() },
                text: r.homework.clone(),
                read: r.homework_read,
                kept: r.homework_kept,
                title: title(&r.video).unwrap_or_default(),
            })
            .collect();
        Snapshot { at: Instant::now(), n, games: games.len(), tags, causes, deaths, reviewed, goals, goal_rate, homework }
    }

    fn open_uuid(&mut self, uuid: &str) {
        match self.videos.iter().find(|v| v.uuid == uuid).cloned() {
            Some(v) if !v.recycled() => self.open_player(v),
            _ => self.toast("Vidéo introuvable".into(), true),
        }
    }

    /// Page « Progression ».
    pub(super) fn journal_view(&mut self, ui: &mut Ui) {
        let c = p();
        let mut n = if self.journal.n == 0 { DEFAULT_N } else { self.journal.n };
        Self::toolbar_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(theme::bold("Progression", 20.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    theme::segmented(ui, &mut n, &[(10, "10"), (20, "20"), (50, "50")]);
                    ui.label(theme::secondary("Dernières parties", 12.0));
                });
            });
        });
        self.journal.n = n;
        let r = ui.max_rect();
        theme::separator_h(ui, ui.cursor().top(), r.left()..=r.right());

        let fresh = self.journal.snap.as_ref().is_some_and(|s| s.n == n && s.at.elapsed() < Duration::from_secs(1));
        if !fresh {
            self.journal.snap = Some(self.journal_snapshot(n));
        }
        let Some(snap) = self.journal.snap.take() else { return };

        let mut open: Option<String> = None;
        let mut read: Option<(String, String)> = None;
        let mut new_goal: Option<String> = None;
        let mut buf = self.journal.goal.take().unwrap_or_else(|| self.settings.goal.clone());
        let saved_goal = self.settings.goal.clone();

        egui::ScrollArea::vertical().id_salt("journal_scroll").auto_shrink([false, false]).show(ui, |ui| {
            let width = ui.available_width().min(680.0);
            let pad = ((ui.available_width() - width) / 2.0).max(24.0);
            egui::Frame::none().inner_margin(Margin { left: pad, right: pad, top: 22.0, bottom: 40.0 }).show(ui, |ui| {
                ui.set_width(width);

                // ---- Objectif
                let mut sugg: Vec<String> = Vec::new();
                for (t, _) in snap.causes.iter().chain(snap.tags.iter()) {
                    let s = suggestion(t);
                    if !sugg.contains(&s) && s != saved_goal {
                        sugg.push(s);
                    }
                    if sugg.len() == 3 {
                        break;
                    }
                }
                theme::group(ui, "Objectif de la prochaine partie", Some("Rattaché à chaque partie enregistrée. Tu diras ensuite s'il a été tenu."), width, |g| {
                    g.custom(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(ic::TARGET).size(16.0).color(c.accent));
                            let id = ui.make_persistent_id("journal_goal");
                            let enter = ui.memory(|m| m.has_focus(id)) && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut buf)
                                    .id(id)
                                    .desired_width(width - 150.0)
                                    .char_limit(notes::MAX_QUESTION)
                                    .hint_text(RichText::new("Ex. : poser une balise avant chaque objectif").color(c.text3)),
                            );
                            if r.lost_focus() || enter {
                                new_goal = Some(buf.clone());
                            }
                            if !saved_goal.is_empty() && theme::button(ui, Kind::Plain, None, "Effacer").clicked() {
                                buf.clear();
                                new_goal = Some(String::new());
                            }
                        });
                        if !sugg.is_empty() {
                            ui.add_space(8.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                ui.label(theme::secondary("Suggestions", 12.0));
                                for s in &sugg {
                                    if pill(ui, s, false).on_hover_text("Choisir cet objectif").clicked() {
                                        buf = s.clone();
                                        new_goal = Some(s.clone());
                                    }
                                }
                            });
                        }
                    });
                });

                if snap.games == 0 {
                    empty_block(ui, ic::FILM_SLATE, "Aucune partie enregistrée", "Tes parties apparaîtront ici avec leurs statistiques.");
                    return;
                }

                // ---- Thèmes
                let footer = if snap.games > 1 {
                    format!("Tes {} dernières parties : notes, morts passées en revue, points clés des coachs.", snap.games)
                } else {
                    "Ta dernière partie : notes, morts passées en revue, points clés des coachs.".to_string()
                };
                theme::group(ui, "Ce qui revient", Some(&footer), width, |g| {
                    g.custom(|ui| {
                        if snap.tags.is_empty() {
                            ui.add_space(6.0);
                            ui.vertical_centered(|ui| {
                                ui.label(RichText::new(ic::SKULL).size(26.0).color(c.text3));
                                ui.add_space(4.0);
                                ui.label(theme::secondary("Passe tes morts en revue pour voir ici ce qui revient le plus.", 13.0));
                            });
                            ui.add_space(6.0);
                            return;
                        }
                        bars(ui, &snap.tags[..snap.tags.len().min(MAX_TAGS)]);
                        if !snap.causes.is_empty() {
                            ui.add_space(8.0);
                            for (tag, k) in snap.causes.iter().take(3) {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    ui.label(RichText::new(icf::SKULL).font(FontId::new(12.0, theme::fill_family())).color(c.red));
                                    ui.label(theme::bold(tag.as_str(), 13.0));
                                    ui.label(theme::secondary(format!("{} sur {}", plural(*k, "mort"), plural(snap.games, "partie")), 13.0));
                                });
                            }
                        }
                    });
                });

                // ---- Morts par partie
                if let Some(tr) = trend(&snap.deaths, TREND_WINDOW) {
                    let total: usize = snap.deaths.iter().sum();
                    theme::group(ui, "Morts par partie", Some("Parties de League of Legends, d'après les événements du jeu."), width, |g| {
                        g.row("Moyenne", Some(&plural(snap.deaths.len(), "partie")), |ui| {
                            ui.label(theme::bold(fmt_avg(avg(&snap.deaths)), 15.0));
                        });
                        if let Some(prev) = tr.previous {
                            let sub = format!("{} dernières : {} · {} précédentes : {}", TREND_WINDOW, fmt_avg(tr.recent), TREND_WINDOW, fmt_avg(prev));
                            g.row("Tendance", Some(&sub), |ui| {
                                let (icon, col, txt) = if tr.recent < prev - 0.05 {
                                    (ic::TREND_DOWN, c.green, "En baisse")
                                } else if tr.recent > prev + 0.05 {
                                    (ic::TREND_UP, c.red, "En hausse")
                                } else {
                                    (ic::MINUS, c.text2, "Stable")
                                };
                                ui.label(theme::text(txt, 13.0).color(col));
                                ui.label(RichText::new(icon).size(16.0).color(col));
                            });
                        }
                        if total > 0 {
                            g.row("Passées en revue", None, |ui| {
                                ui.label(theme::secondary(format!("{} sur {}", snap.reviewed.min(total), total), 13.0));
                            });
                        }
                        g.custom(|ui| sparkline(ui, &snap.deaths, TREND_WINDOW));
                    });
                }

                // ---- Objectifs
                if !snap.goals.is_empty() {
                    let footer = match snap.goal_rate {
                        Some((k, j)) => format!("Tenus : {k} sur {j} ({} %)", percent(k, j)),
                        None => "Ouvre une partie pour dire si son objectif a été tenu.".into(),
                    };
                    theme::group(ui, "Objectifs", Some(&footer), width, |g| {
                        for row in &snap.goals {
                            g.custom(|ui| {
                                let (icon, col, fam) = match row.kept {
                                    Some(true) => (icf::CHECK_CIRCLE, c.green, theme::fill_family()),
                                    Some(false) => (icf::X_CIRCLE, c.red, theme::fill_family()),
                                    None => (ic::CIRCLE_DASHED, c.text3, FontFamily::Proportional),
                                };
                                if click_row(ui, |ui| {
                                    let r = ui.label(RichText::new(icon).font(FontId::new(15.0, fam)).color(col));
                                    if row.kept.is_none() {
                                        r.on_hover_text("Pas encore jugé : ouvre la partie");
                                    }
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 1.0;
                                        ui.label(theme::text(util::truncate(&row.goal, 80), 13.0));
                                        ui.label(theme::secondary(util::truncate(&row.title, 70), 11.0));
                                    });
                                }) {
                                    open = Some(row.video.clone());
                                }
                            });
                        }
                    });
                }

                // ---- Devoirs du coach
                if !snap.homework.is_empty() {
                    theme::group(ui, "Devoirs du coach", None, width, |g| {
                        for row in &snap.homework {
                            g.custom(|ui| {
                                ui.horizontal(|ui| {
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if row.read {
                                            ui.label(theme::secondary("Lu", 12.0));
                                        } else if theme::button(ui, Kind::Secondary, Some(ic::CHECK), "Lu").clicked() {
                                            read = Some((row.video.clone(), row.coach_id.clone()));
                                        }
                                        if let Some(k) = row.kept {
                                            let (icon, col, tip) = if k { (icf::CHECK_CIRCLE, c.green, "Tenu, d'après ton coach") } else { (icf::X_CIRCLE, c.red, "Pas tenu, d'après ton coach") };
                                            ui.label(RichText::new(icon).font(FontId::new(15.0, theme::fill_family())).color(col)).on_hover_text(tip);
                                        }
                                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                            if click_row(ui, |ui| {
                                                ui.label(RichText::new(ic::CLIPBOARD_TEXT).size(15.0).color(if row.read { c.text3 } else { c.accent }));
                                                ui.vertical(|ui| {
                                                    ui.spacing_mut().item_spacing.y = 1.0;
                                                    ui.add(egui::Label::new(theme::text(&row.text, 13.0)).wrap());
                                                    ui.label(theme::secondary(format!("{} · {}", row.coach, util::truncate(&row.title, 60)), 11.0));
                                                });
                                            }) {
                                                open = Some(row.video.clone());
                                            }
                                        });
                                    });
                                });
                            });
                        }
                    });
                }
            });
        });

        self.journal.snap = Some(snap);
        if let Some(g) = new_goal {
            self.save_goal(&g);
            self.journal.goal = None;
        } else {
            self.journal.goal = Some(buf).filter(|b| *b != self.settings.goal);
        }
        if let Some((video, coach)) = read {
            match self.db.set_homework_read(&video, &coach, true) {
                Ok(()) => {
                    self.reviews = self.db.reviews();
                    self.journal.snap = None;
                }
                Err(e) => self.toast(format!("Impossible d'enregistrer : {e}"), true),
            }
        }
        if let Some(uuid) = open {
            self.open_uuid(&uuid);
        }
    }
}

// ==================================================================== Dessin

/// Ligne cliquable avec survol ; renvoie true au clic.
fn click_row(ui: &mut Ui, add: impl FnOnce(&mut Ui)) -> bool {
    let c = p();
    let where_ = ui.painter().add(egui::Shape::Noop);
    let inner = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        add(ui)
    });
    let rect = inner.response.rect.expand(4.0);
    let resp = ui.interact(rect, inner.response.id.with("row"), Sense::click());
    if resp.hovered() {
        ui.painter().set(where_, egui::Shape::rect_filled(rect, Rounding::same(6.0), c.hover));
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Barres horizontales : thème, barre proportionnelle, nombre.
fn bars(ui: &mut Ui, rows: &[(String, usize)]) {
    let c = p();
    let max = rows.iter().map(|r| r.1).max().unwrap_or(1).max(1);
    let w = ui.available_width();
    let label_w = 110.0;
    let count_w = 34.0;
    for (i, (tag, k)) in rows.iter().enumerate() {
        let (r, resp) = ui.allocate_exact_size(vec2(w, 24.0), Sense::hover());
        let painter = ui.painter();
        painter.text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, util::truncate(tag, 16), FontId::proportional(13.0), c.text);
        let track = Rect::from_min_max(pos2(r.left() + label_w, r.center().y - 5.0), pos2(r.right() - count_w, r.center().y + 5.0));
        painter.rect_filled(track, Rounding::same(5.0), c.control);
        let frac = *k as f32 / max as f32;
        let bar = Rect::from_min_size(track.min, vec2((track.width() * frac).max(6.0), track.height()));
        let col = if i == 0 { c.accent } else { c.accent.gamma_multiply(0.55) };
        painter.rect_filled(bar, Rounding::same(5.0), col);
        painter.text(pos2(r.right(), r.center().y), Align2::RIGHT_CENTER, k.to_string(), FontId::proportional(13.0), c.text2);
        resp.on_hover_text(plural(*k, "note"));
    }
}

/// Morts par partie, de la plus ancienne à la plus récente ; les `recent`
/// dernières en couleur.
fn sparkline(ui: &mut Ui, per_game_newest_first: &[usize], recent: usize) {
    let c = p();
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(vec2(w, 54.0), Sense::hover());
    let n = per_game_newest_first.len();
    if n == 0 {
        return;
    }
    let max = per_game_newest_first.iter().copied().max().unwrap_or(1).max(1) as f32;
    let slot = (w / n as f32).min(22.0);
    let bw = (slot - 3.0).max(2.0);
    let base = r.bottom() - 14.0;
    let painter = ui.painter();
    painter.hline(r.left()..=r.left() + slot * n as f32, base + 0.5, Stroke::new(0.5_f32, c.separator));
    for (i, k) in per_game_newest_first.iter().rev().enumerate() {
        let newest_rank = n - 1 - i;
        let h = (*k as f32 / max) * (base - r.top() - 2.0);
        let x = r.left() + i as f32 * slot;
        let bar = Rect::from_min_max(pos2(x, base - h.max(2.0)), pos2(x + bw, base));
        let col = if newest_rank < recent { c.red.gamma_multiply(0.85) } else { c.control_hi };
        painter.rect_filled(bar, Rounding::same(2.0), col);
    }
    painter.text(pos2(r.left(), r.bottom()), Align2::LEFT_BOTTOM, "Plus ancienne", FontId::proportional(10.5), c.text3);
    painter.text(pos2(r.left() + slot * n as f32, r.bottom()), Align2::RIGHT_BOTTOM, "Plus récente", FontId::proportional(10.5), c.text3);
}

fn empty_block(ui: &mut Ui, icon: &str, title: &str, sub: &str) {
    let c = p();
    ui.add_space(30.0);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(icon).size(40.0).color(c.text3));
        ui.add_space(6.0);
        ui.label(theme::bold(title, 15.0));
        ui.label(theme::secondary(sub, 13.0));
    });
}

// ==================================================================== Agrégation (pur)

/// Thème ramené à sa forme proposée (« vision » → « Vision »), espaces retirés.
fn canonical_tag(s: &str) -> String {
    let t = s.trim();
    notes::TAGS.iter().find(|x| x.to_lowercase() == t.to_lowercase()).map(|x| x.to_string()).unwrap_or_else(|| t.to_string())
}

/// Nombre de notes par thème, du plus fréquent au moins fréquent (à égalité :
/// ordre alphabétique). Les questions (`Ask`) et notes sans thème sont
/// ignorées ; `only` restreint à un type de note.
fn tag_counts<'a>(notes: impl Iterator<Item = &'a Note>, only: Option<NoteKind>) -> Vec<(String, usize)> {
    let mut counts: HashMap<String, (String, usize)> = HashMap::new();
    for n in notes {
        if n.kind == NoteKind::Ask || only.is_some_and(|k| k != n.kind) {
            continue;
        }
        let tag = canonical_tag(&n.tag);
        if tag.is_empty() {
            continue;
        }
        counts.entry(tag.to_lowercase()).or_insert_with(|| (tag, 0)).1 += 1;
    }
    let mut v: Vec<(String, usize)> = counts.into_values().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
    v
}

#[derive(Debug, PartialEq)]
struct Trend {
    /// Moyenne des `window` parties les plus récentes.
    recent: f64,
    /// Moyenne des `window` précédentes (None : pas assez de parties).
    previous: Option<f64>,
}

fn avg(v: &[usize]) -> f64 {
    if v.is_empty() { 0.0 } else { v.iter().sum::<usize>() as f64 / v.len() as f64 }
}

/// Tendance : `window` dernières parties contre les `window` précédentes.
/// `per_game` va de la plus récente à la plus ancienne.
fn trend(per_game: &[usize], window: usize) -> Option<Trend> {
    if per_game.is_empty() || window == 0 {
        return None;
    }
    let recent = &per_game[..per_game.len().min(window)];
    let rest = &per_game[recent.len()..];
    let previous = (!rest.is_empty()).then(|| avg(&rest[..rest.len().min(window)]));
    Some(Trend { recent: avg(recent), previous })
}

/// (tenus, jugés) parmi les objectifs ; None si aucun n'est jugé.
fn goal_rate(kept: impl Iterator<Item = Option<bool>>) -> Option<(usize, usize)> {
    let (mut k, mut j) = (0, 0);
    for x in kept.flatten() {
        j += 1;
        k += x as usize;
    }
    (j > 0).then_some((k, j))
}

fn percent(part: usize, whole: usize) -> u32 {
    if whole == 0 { 0 } else { ((part as f64 / whole as f64) * 100.0).round() as u32 }
}

/// Moyenne à une décimale, virgule française.
fn fmt_avg(x: f64) -> String {
    format!("{x:.1}").replace('.', ",")
}

/// Objectif proposé à partir d'un thème qui revient.
fn suggestion(tag: &str) -> String {
    match canonical_tag(tag).as_str() {
        "Vision" => "Moins de morts par manque de vision".into(),
        "Placement" => "Mieux me placer avant les combats".into(),
        "Vague" => "Mieux gérer mes vagues de sbires".into(),
        "Tempo" => "Ne pas perdre de temps entre deux actions".into(),
        "Combat" => "Choisir mieux mes combats".into(),
        "Objectifs" => "Être là pour chaque objectif".into(),
        "Mécanique" => "Soigner mes mécaniques".into(),
        "Mental" => "Rester calme jusqu'à la fin de la partie".into(),
        t => format!("Progresser sur : {t}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(kind: NoteKind, tag: &str) -> Note {
        Note {
            id: notes::new_id(),
            video: "v".into(),
            t: 0.0,
            author: String::new(),
            author_id: String::new(),
            kind,
            tag: tag.into(),
            text: String::new(),
            created_ms: 0.0,
        }
    }

    #[test]
    fn counts_tags_case_insensitively() {
        let list = [
            n(NoteKind::Death, "Vision"),
            n(NoteKind::Death, "vision "),
            n(NoteKind::Note, "Placement"),
            n(NoteKind::Key, "VISION"),
            n(NoteKind::Ask, "Vision"), // question : ignorée
            n(NoteKind::Note, ""),      // sans thème : ignorée
            n(NoteKind::Death, "Trade"),
        ];
        let all = tag_counts(list.iter(), None);
        assert_eq!(all, vec![("Vision".into(), 3), ("Placement".into(), 1), ("Trade".into(), 1)]);
        let deaths = tag_counts(list.iter(), Some(NoteKind::Death));
        assert_eq!(deaths, vec![("Vision".into(), 2), ("Trade".into(), 1)]);
        assert!(tag_counts([].iter(), None).is_empty());
    }

    #[test]
    fn trend_compares_windows() {
        assert_eq!(trend(&[], 10), None);
        assert_eq!(trend(&[4, 2], 10), Some(Trend { recent: 3.0, previous: None }));
        // 3 récentes à 2, 3 précédentes à 6 ; la dernière (ancienne) hors fenêtre.
        assert_eq!(trend(&[2, 2, 2, 6, 6, 6, 100], 3), Some(Trend { recent: 2.0, previous: Some(6.0) }));
        assert_eq!(trend(&[1, 3, 5], 2), Some(Trend { recent: 2.0, previous: Some(5.0) }));
    }

    #[test]
    fn goal_rates() {
        assert_eq!(goal_rate([None, None].into_iter()), None);
        assert_eq!(goal_rate([Some(true), Some(false), None, Some(true)].into_iter()), Some((2, 3)));
        assert_eq!(percent(2, 3), 67);
        assert_eq!(percent(0, 0), 0);
    }

    #[test]
    fn formats_and_suggestions() {
        assert_eq!(fmt_avg(4.26), "4,3");
        assert_eq!(fmt_avg(3.0), "3,0");
        assert_eq!(suggestion("vision"), "Moins de morts par manque de vision");
        assert_eq!(suggestion("Trade"), "Progresser sur : Trade");
        assert_eq!(canonical_tag("  mécanique "), "Mécanique");
    }
}
