//! Annotations dans le lecteur : barre d'outils, dessin à la souris, pointeur
//! laser, affichage autour de l'instant annoté.

use super::*;
use crate::annotate::{self, Annotation, Shape};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Tool {
    Arrow,
    Circle,
    Pen,
    Laser,
}

const TOOLS: [(Tool, &str, &str); 4] = [
    (Tool::Arrow, ic::ARROW_UP_RIGHT, "Flèche (1)"),
    (Tool::Circle, ic::CIRCLE, "Cercle (2)"),
    (Tool::Pen, ic::SCRIBBLE, "Trait libre (3)"),
    (Tool::Laser, ic::CURSOR_CLICK, "Pointeur laser, ne laisse pas de trace (4)"),
];

/// Durée de vie d'un point du pointeur laser.
const LASER_LIFE: Duration = Duration::from_millis(900);

pub(super) struct Drawing {
    tool: Tool,
    color: u8,
    current: Option<Shape>,
    laser: Vec<([f32; 2], Instant)>,
}

pub(super) struct AnnUi {
    /// Annotations de la vidéo ouverte.
    pub(super) list: Vec<Annotation>,
    pub(super) drawing: Option<Drawing>,
    /// Vidéos locales annotées (pastille sur les miniatures).
    pub(super) annotated: HashSet<String>,
    /// Vidéos pour lesquelles on a déjà prévenu d'une annotation du coach.
    pub(super) notified: HashSet<String>,
    last: (Tool, u8),
}

impl Default for AnnUi {
    fn default() -> Self {
        Self { list: vec![], drawing: None, annotated: HashSet::new(), notified: HashSet::new(), last: (Tool::Arrow, 0) }
    }
}

/// Position affichée par le lecteur (image figée en pause).
pub(super) fn shown_pos(pl: &Player) -> f64 {
    if pl.paused {
        pl.shown.max(pl.position())
    } else {
        pl.position()
    }
}

impl App {
    pub(super) fn load_annotations(&mut self) {
        self.ann.list = match &self.player_video {
            None => vec![],
            Some(v) if is_remote(v) => self.coach.remote.as_ref().map(|s| s.annotations(&v.uuid)).unwrap_or_default(),
            Some(v) => self.db.annotations_of(&v.uuid),
        };
    }

    /// Identité de l'auteur pour les annotations dessinées ici.
    fn author_id_for(&self, v: &VideoRow) -> String {
        if is_remote(v) { self.coach.code.clone() } else { String::new() }
    }

    pub(super) fn can_annotate(&self, v: &VideoRow) -> bool {
        if is_remote(v) {
            self.coach.remote.as_ref().is_some_and(|s| s.status() == client::Status::Connected)
        } else {
            !v.recycled()
        }
    }

    pub(super) fn toggle_drawing(&mut self, pl: &mut Player, v: &VideoRow) {
        if let Some(d) = self.ann.drawing.take() {
            self.ann.last = (d.tool, d.color);
            return;
        }
        if !self.can_annotate(v) {
            return;
        }
        self.trim = None;
        pl.set_paused(true);
        let (tool, color) = self.ann.last;
        self.ann.drawing = Some(Drawing { tool, color, current: None, laser: vec![] });
    }

    fn commit(&mut self, v: &VideoRow, t: f64, shape: Shape) {
        let a = Annotation {
            id: uuid::Uuid::new_v4().to_string(),
            video: v.uuid.clone(),
            t,
            author: self.settings.display_name.trim().to_string(),
            author_id: self.author_id_for(v),
            created_ms: crate::db::now_ms(),
            shape,
        };
        if is_remote(v) {
            if let Some(s) = &self.coach.remote {
                s.annotate(a.clone());
            }
        } else {
            if let Err(e) = self.db.add_annotation(&a) {
                self.toast(format!("Annotation non enregistrée : {e}"), true);
                return;
            }
            self.ann.annotated.insert(v.uuid.clone());
        }
        self.ann.list.push(a);
    }

    fn remove(&mut self, v: &VideoRow, ids: &[String]) {
        for id in ids {
            if is_remote(v) {
                if let Some(s) = &self.coach.remote {
                    s.unannotate(id);
                }
            } else {
                let _ = self.db.delete_annotation(id);
            }
        }
        self.ann.list.retain(|a| !ids.contains(&a.id));
        if !is_remote(v) && self.ann.list.is_empty() {
            self.ann.annotated.remove(&v.uuid);
        }
    }

    /// Annule la dernière annotation dessinée ici.
    fn undo(&mut self, v: &VideoRow) {
        let me = self.author_id_for(v);
        if let Some(a) = self.ann.list.iter().rev().find(|a| a.author_id == me) {
            let id = a.id.clone();
            self.remove(v, &[id]);
        }
    }

    /// Efface ce qui est affiché : tout sur ses propres vidéos, seulement ses
    /// annotations sur celles d'un joueur.
    fn clear_visible(&mut self, v: &VideoRow, pos: f64) {
        let me = self.author_id_for(v);
        let remote = is_remote(v);
        let ids: Vec<String> = self.ann.list.iter().filter(|a| a.visible_at(pos) && (!remote || a.author_id == me)).map(|a| a.id.clone()).collect();
        self.remove(v, &ids);
    }

    /// Raccourcis du mode dessin. Renvoie `true` si Échap a été utilisé.
    pub(super) fn drawing_keys(&mut self, ui: &Ui, pl: &mut Player, v: &VideoRow) -> bool {
        let (d, esc, undo, del, num) = ui.input(|i| {
            let num = [egui::Key::Num1, egui::Key::Num2, egui::Key::Num3, egui::Key::Num4].iter().position(|k| i.key_pressed(*k));
            (
                i.key_pressed(egui::Key::D) && !i.modifiers.any(),
                i.key_pressed(egui::Key::Escape),
                i.key_pressed(egui::Key::Z) && i.modifiers.command,
                i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace),
                num,
            )
        });
        if d {
            self.toggle_drawing(pl, v);
            return false;
        }
        if self.ann.drawing.is_none() {
            return false;
        }
        if let (Some(n), Some(dr)) = (num, self.ann.drawing.as_mut()) {
            dr.tool = TOOLS[n].0;
        }
        if undo {
            self.undo(v);
        }
        if del {
            self.clear_visible(v, shown_pos(pl));
        }
        if esc {
            self.toggle_drawing(pl, v);
            return true;
        }
        false
    }

    /// Affiche les annotations de l'instant et, en mode dessin, gère la souris.
    pub(super) fn annotation_layer(&mut self, ui: &mut Ui, vr: Rect, pl: &mut Player, v: &VideoRow, interactive: bool) {
        let pos = shown_pos(pl);
        let painter = ui.painter_at(vr);
        for a in self.ann.list.iter().filter(|a| a.visible_at(pos)) {
            // Fondu à la fin de la fenêtre d'affichage pendant la lecture.
            let left = a.t + annotate::SHOW_AFTER - pos;
            let alpha = if pl.paused { 1.0 } else { (left / 0.4).clamp(0.0, 1.0) as f32 };
            annotate::paint(&painter, vr, &a.shape, alpha);
        }
        let Some(dr) = self.ann.drawing.as_mut() else { return };
        if !interactive {
            return;
        }
        let resp = ui.interact(vr, ui.id().with("annotate"), Sense::drag());
        let hover = resp.hover_pos();
        let point = resp.interact_pointer_pos().map(|p| annotate::to_rel(vr, p));
        let origin = ui.input(|i| i.pointer.press_origin()).map(|p| annotate::to_rel(vr, p));
        let mut done: Option<Shape> = None;
        match dr.tool {
            Tool::Laser => {
                if let Some(p) = point.filter(|_| resp.dragged() || resp.drag_started()) {
                    dr.laser.push((p, Instant::now()));
                }
            }
            tool => {
                if resp.drag_started() {
                    let start = origin.or(point).unwrap_or([0.5, 0.5]);
                    let c = dr.color;
                    dr.current = Some(match tool {
                        Tool::Pen => Shape::Pen { c, p: vec![start] },
                        Tool::Circle => Shape::Circle { c, a: start, b: start },
                        _ => Shape::Arrow { c, a: start, b: start },
                    });
                }
                if let (Some(p), Some(cur)) = (point, dr.current.as_mut()) {
                    match cur {
                        Shape::Pen { p: pts, .. } => {
                            let far = pts.last().is_none_or(|l| ((l[0] - p[0]).powi(2) + (l[1] - p[1]).powi(2)).sqrt() >= annotate::MIN_STEP);
                            if far && pts.len() < annotate::MAX_POINTS {
                                pts.push(p);
                            }
                        }
                        Shape::Arrow { b, .. } | Shape::Circle { b, .. } => *b = p,
                    }
                }
                if resp.drag_stopped() {
                    done = dr.current.take().filter(annotate::is_meaningful);
                }
            }
        }
        // Aperçu du tracé en cours et traînée du laser.
        if let Some(cur) = &dr.current {
            annotate::paint(&painter, vr, cur, 1.0);
        }
        dr.laser.retain(|(_, t)| t.elapsed() < LASER_LIFE);
        if !dr.laser.is_empty() {
            let color = annotate::COLORS[dr.color as usize].1;
            let w = annotate::width_for(vr);
            for pair in dr.laser.windows(2) {
                let age = pair[1].1.elapsed().as_secs_f32() / LASER_LIFE.as_secs_f32();
                let col = color.gamma_multiply(1.0 - age);
                painter.line_segment([annotate::to_screen(vr, pair[0].0), annotate::to_screen(vr, pair[1].0)], Stroke::new(w * (1.0 - age * 0.5), col));
            }
            if let Some((p, _)) = dr.laser.last() {
                let c = annotate::to_screen(vr, *p);
                painter.circle_filled(c, w * 2.2, color.gamma_multiply(0.35));
                painter.circle_filled(c, w, color);
            }
            ui.ctx().request_repaint();
        }
        if hover.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        if let Some(shape) = done {
            self.commit(v, pos, shape);
        }
    }

    /// Barre d'outils flottante en haut de l'image.
    pub(super) fn drawing_bar(&mut self, ui: &mut Ui, vr: Rect, pl: &mut Player, v: &VideoRow) {
        let Some(dr) = self.ann.drawing.as_ref() else { return };
        let (tool, color) = (dr.tool, dr.color);
        let size = vec2(392.0, 40.0);
        let bar = Rect::from_min_size(pos2(vr.center().x - size.x / 2.0, vr.top() + 10.0), size);
        ui.painter().rect_filled(bar, Rounding::same(12.0), Color32::from_black_alpha(185));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(bar.shrink2(vec2(8.0, 4.0))).layout(Layout::left_to_right(Align::Center)));
        let ui = &mut child;
        ui.spacing_mut().item_spacing.x = 4.0;
        let (mut new_tool, mut new_color, mut undo, mut clear, mut close) = (None, None, false, false, false);
        let square = |ui: &mut Ui, on: bool| {
            let (r, resp) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::click());
            if on {
                ui.painter().rect_filled(r, Rounding::same(8.0), Color32::from_white_alpha(46));
            } else if resp.hovered() {
                ui.painter().rect_filled(r, Rounding::same(8.0), Color32::from_white_alpha(22));
            }
            (r, resp)
        };
        for (t, icon, tip) in TOOLS {
            let (r, resp) = square(ui, t == tool);
            ui.painter().text(r.center(), Align2::CENTER_CENTER, icon, FontId::proportional(17.0), Color32::WHITE);
            if resp.on_hover_text(tip).clicked() {
                new_tool = Some(t);
            }
        }
        ui.add_space(6.0);
        for (i, (name, col)) in annotate::COLORS.iter().enumerate() {
            let (r, resp) = square(ui, false);
            if i as u8 == color {
                ui.painter().circle_stroke(r.center(), 10.0, Stroke::new(2.0_f32, Color32::WHITE));
            }
            ui.painter().circle_filled(r.center(), 7.0, *col);
            if resp.on_hover_text(*name).clicked() {
                new_color = Some(i as u8);
            }
        }
        ui.add_space(6.0);
        let (r, resp) = square(ui, false);
        ui.painter().text(r.center(), Align2::CENTER_CENTER, ic::ARROW_U_UP_LEFT, FontId::proportional(17.0), Color32::WHITE);
        if resp.on_hover_text("Annuler (Ctrl+Z)").clicked() {
            undo = true;
        }
        let (r, resp) = square(ui, false);
        ui.painter().text(r.center(), Align2::CENTER_CENTER, ic::ERASER, FontId::proportional(17.0), Color32::WHITE);
        let tip = if is_remote(v) { "Effacer mes annotations de ce moment (Suppr)" } else { "Effacer les annotations de ce moment (Suppr)" };
        if resp.on_hover_text(tip).clicked() {
            clear = true;
        }
        ui.add_space(4.0);
        let (r, resp) = ui.allocate_exact_size(vec2(66.0, 28.0), Sense::click());
        ui.painter().rect_filled(r, Rounding::same(8.0), if resp.hovered() { Color32::from_white_alpha(60) } else { Color32::from_white_alpha(36) });
        ui.painter().text(r.center(), Align2::CENTER_CENTER, "Terminé", FontId::new(12.5, theme::bold_family()), Color32::WHITE);
        if resp.on_hover_text("Quitter le mode dessin (D ou Échap)").clicked() {
            close = true;
        }
        if let Some(dr) = self.ann.drawing.as_mut() {
            if let Some(t) = new_tool {
                dr.tool = t;
            }
            if let Some(c) = new_color {
                dr.color = c;
            }
        }
        if undo {
            self.undo(v);
        }
        if clear {
            self.clear_visible(v, shown_pos(pl));
        }
        if close {
            self.toggle_drawing(pl, v);
        }
    }

    /// Instants annotés (pour la timeline), avec leurs auteurs.
    pub(super) fn annotation_marks(&self) -> Vec<(f64, String)> {
        let mut marks: Vec<(f64, String)> = Vec::new();
        for a in &self.ann.list {
            let who = if a.author.is_empty() { "Toi".to_string() } else { a.author.clone() };
            match marks.iter_mut().find(|(t, _)| (t - a.t).abs() < 0.5) {
                Some((_, names)) if !names.split(", ").any(|n| n == who) => names.push_str(&format!(", {who}")),
                Some(_) => {}
                None => marks.push((a.t, who)),
            }
        }
        marks.sort_by(|a, b| a.0.total_cmp(&b.0));
        marks
    }
}
