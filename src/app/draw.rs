//! Annotations in the player: the floating toolbar, drawing with the mouse,
//! the laser pointer, and showing each annotation around the moment it was
//! drawn at.
//!
//! Shapes, their serialization and their painting live in `crate::annotate`;
//! positions are stored relative to the video rectangle so they survive any
//! window size. This file is the interactive layer on top. On a followed
//! player's video the annotations go through the coach session instead of the
//! local database.

use super::*;
use crate::annotate::{self, Annotation, Shape};

/// Drawing tool selected in the toolbar.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Tool {
    /// Arrow from the press point to the release point.
    Arrow,
    /// Straight line.
    Line,
    /// Rectangle between two corners.
    Rect,
    /// Triangle inscribed in the dragged box.
    Triangle,
    /// Circle or ellipse inscribed in the dragged box.
    Circle,
    /// Freehand stroke.
    Pen,
    /// Text typed at the clicked position.
    Text,
    /// Laser pointer: a fading trail that is never saved.
    Laser,
}

/// Toolbar entries in display order: (tool, icon, tooltip, translated where
/// drawn). The index + 1 is also the number key that selects the tool.
const TOOLS: [(Tool, &str, &str); 8] = [
    (Tool::Arrow, ic::ARROW_UP_RIGHT, trk("Arrow (1)")),
    (Tool::Line, ic::LINE_SEGMENT, trk("Line (2)")),
    (Tool::Rect, ic::RECTANGLE, trk("Rectangle (3)")),
    (Tool::Triangle, ic::TRIANGLE, trk("Triangle (4)")),
    (Tool::Circle, ic::CIRCLE, trk("Circle (5)")),
    (Tool::Pen, ic::SCRIBBLE, trk("Freehand (6)")),
    (Tool::Text, ic::TEXT_T, trk("Text: click where to write, Enter to confirm (7)")),
    (Tool::Laser, ic::CURSOR_CLICK, trk("Laser pointer, leaves no trace (8)")),
];

/// Lifetime of one point of the laser pointer trail.
const LASER_LIFE: Duration = Duration::from_millis(900);

impl Drawing {
    /// The laser tool is selected (nothing drawn is kept).
    pub(super) fn is_laser(&self) -> bool {
        self.tool == Tool::Laser
    }
}

/// State of drawing mode while it is on.
pub(super) struct Drawing {
    /// Selected tool.
    tool: Tool,
    /// Selected color, as an index into `annotate::COLORS`.
    color: u8,
    /// Shape being dragged, not committed yet.
    current: Option<Shape>,
    /// Text being typed: position, content, and whether the field still has
    /// to be given the keyboard focus.
    text: Option<([f32; 2], String, bool)>,
    /// Recent laser points with the time they were added.
    laser: Vec<([f32; 2], Instant)>,
}

/// Annotation state kept on `App`.
pub(super) struct AnnUi {
    /// Annotations of the open video.
    pub(super) list: Vec<Annotation>,
    /// Drawing mode, when on.
    pub(super) drawing: Option<Drawing>,
    /// Local videos that have annotations (badge on the thumbnails).
    pub(super) annotated: HashSet<String>,
    /// Videos for which a coach's annotation was already announced.
    pub(super) notified: HashSet<String>,
    /// Tool and color last used, restored the next time drawing mode opens.
    last: (Tool, u8),
}

impl Default for AnnUi {
    fn default() -> Self {
        Self { list: vec![], drawing: None, annotated: HashSet::new(), notified: HashSet::new(), last: (Tool::Arrow, 0) }
    }
}

/// Takes the text being typed out of the drawing state and returns it as a
/// shape, unless it is empty.
fn take_text(d: &mut Drawing) -> Option<Shape> {
    let (p, s, _) = d.text.take()?;
    Some(Shape::Text { c: d.color, p, s: annotate::clean_text(&s) }).filter(annotate::is_meaningful)
}

/// Position shown by the player. While paused, the frozen frame may be ahead
/// of the reported position: annotations must be attached to what is on
/// screen.
pub(super) fn shown_pos(pl: &Player) -> f64 {
    if pl.paused {
        pl.shown.max(pl.position())
    } else {
        pl.position()
    }
}

impl App {
    /// Loads the annotations of the open video (from the session for a remote
    /// one).
    pub(super) fn load_annotations(&mut self) {
        self.ann.list = match &self.player_video {
            None => vec![],
            Some(v) if is_remote(v) => self.coach.remote.as_ref().map(|s| s.annotations(&v.uuid)).unwrap_or_default(),
            Some(v) => self.db.annotations_of(&v.uuid),
        };
    }

    /// Author identity for the annotations drawn here: empty for the owner of
    /// the video, the coach's code on a followed player's video.
    fn author_id_for(&self, v: &VideoRow) -> String {
        if is_remote(v) { self.coach.code.clone() } else { String::new() }
    }

    /// Whether drawing is allowed on this video.
    pub(super) fn can_annotate(&self, v: &VideoRow) -> bool {
        if is_remote(v) {
            // 1.6.0 offline: when offline, annotations wait for the reconnection.
            self.coach.remote.as_ref().is_some_and(|s| s.status() == client::Status::Connected || s.offline())
        } else {
            !v.recycled()
        }
    }

    /// Enters or leaves drawing mode. Leaving commits a text still being typed;
    /// entering pauses the video and closes the trim bar.
    pub(super) fn toggle_drawing(&mut self, pl: &mut Player, v: &VideoRow) {
        if let Some(mut d) = self.ann.drawing.take() {
            self.ann.last = (d.tool, d.color);
            if let Some(shape) = take_text(&mut d) {
                self.commit(v, shown_pos(pl), shape);
            }
            return;
        }
        if !self.can_annotate(v) {
            return;
        }
        self.trim = None;
        pl.set_paused(true);
        let (tool, color) = self.ann.last;
        self.ann.drawing = Some(Drawing { tool, color, current: None, text: None, laser: vec![] });
    }

    /// Saves a finished shape at position `t`: sent to the player for a remote
    /// video, written to the database (and to a live session) otherwise.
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
                self.toast(trf("Annotation not saved: {e}", &[("e", &e)]), true);
                return;
            }
            self.ann.annotated.insert(v.uuid.clone());
            self.live_annotated(&a);
        }
        self.ann.list.push(a);
    }

    /// Deletes annotations by id, on the right side, and updates the badge.
    fn remove(&mut self, v: &VideoRow, ids: &[String]) {
        for id in ids {
            if is_remote(v) {
                if let Some(s) = &self.coach.remote {
                    s.unannotate(id);
                }
            } else {
                let _ = self.db.delete_annotation(id);
                self.live_unannotated(&v.uuid, id);
            }
        }
        self.ann.list.retain(|a| !ids.contains(&a.id));
        if !is_remote(v) && self.ann.list.is_empty() {
            self.ann.annotated.remove(&v.uuid);
        }
    }

    /// Undoes the last annotation drawn here (never someone else's).
    fn undo(&mut self, v: &VideoRow) {
        let me = self.author_id_for(v);
        if let Some(a) = self.ann.list.iter().rev().find(|a| a.author_id == me) {
            let id = a.id.clone();
            self.remove(v, &[id]);
        }
    }

    /// Erases what is on screen: everything on your own videos, only your own
    /// annotations on a player's.
    fn clear_visible(&mut self, v: &VideoRow, pos: f64) {
        let me = self.author_id_for(v);
        let remote = is_remote(v);
        let ids: Vec<String> = self.ann.list.iter().filter(|a| a.visible_at(pos) && (!remote || a.author_id == me)).map(|a| a.id.clone()).collect();
        self.remove(v, &ids);
    }

    /// Shortcuts of drawing mode. Returns `true` when Esc was consumed.
    pub(super) fn drawing_keys(&mut self, ui: &Ui, pl: &mut Player, v: &VideoRow) -> bool {
        let (d, esc, undo, del, num) = ui.input(|i| {
            let keys = [egui::Key::Num1, egui::Key::Num2, egui::Key::Num3, egui::Key::Num4, egui::Key::Num5, egui::Key::Num6, egui::Key::Num7, egui::Key::Num8];
            let num = keys.iter().position(|k| i.key_pressed(*k));
            (
                // Plain D only: Ctrl+D and the like belong to other shortcuts.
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
            // Switching tools abandons a text being typed.
            dr.text = None;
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

    /// Paints the annotations of the current moment and, in drawing mode,
    /// handles the mouse. `vr` is the video rectangle on screen.
    pub(super) fn annotation_layer(&mut self, ui: &mut Ui, vr: Rect, pl: &mut Player, v: &VideoRow, interactive: bool) {
        let pos = shown_pos(pl);
        let painter = ui.painter_at(vr);
        for a in self.ann.list.iter().filter(|a| a.visible_at(pos)) {
            // Fade out at the end of the display window during playback.
            let left = a.t + annotate::SHOW_AFTER - pos;
            let alpha = if pl.paused { 1.0 } else { (left / 0.4).clamp(0.0, 1.0) as f32 };
            annotate::paint(&painter, vr, &a.shape, alpha);
        }
        let Some(dr) = self.ann.drawing.as_mut() else { return };
        if !interactive {
            return;
        }
        let resp = ui.interact(vr, ui.id().with("annotate"), Sense::click_and_drag());
        let hover = resp.hover_pos();
        // Shapes are stored in coordinates relative to the video rectangle.
        let point = resp.interact_pointer_pos().map(|p| annotate::to_rel(vr, p));
        // A drag is only recognized after a few pixels: start the shape at the
        // press position, not where the drag was detected.
        let origin = ui.input(|i| i.pointer.press_origin()).map(|p| annotate::to_rel(vr, p));
        let mut done: Option<Shape> = None;
        match dr.tool {
            Tool::Text => {
                if resp.clicked() {
                    // A click elsewhere commits the current text and starts a new one.
                    done = take_text(dr);
                    if let Some(p) = point {
                        dr.text = Some((p, String::new(), true));
                    }
                }
            }
            Tool::Laser => {
                // The laser only draws while the button is held.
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
                        Tool::Rect => Shape::Rect { c, a: start, b: start },
                        Tool::Triangle => Shape::Triangle { c, a: start, b: start },
                        Tool::Line => Shape::Line { c, a: start, b: start },
                        _ => Shape::Arrow { c, a: start, b: start },
                    });
                }
                if let (Some(p), Some(cur)) = (point, dr.current.as_mut()) {
                    match cur {
                        Shape::Pen { p: pts, .. } => {
                            // Skip points too close to the last one and cap their number, to
                            // keep freehand strokes small on disk and over the network.
                            let far = pts.last().is_none_or(|l| ((l[0] - p[0]).powi(2) + (l[1] - p[1]).powi(2)).sqrt() >= annotate::MIN_STEP);
                            if far && pts.len() < annotate::MAX_POINTS {
                                pts.push(p);
                            }
                        }
                        Shape::Arrow { b, .. } | Shape::Circle { b, .. } | Shape::Rect { b, .. } | Shape::Triangle { b, .. } | Shape::Line { b, .. } => *b = p,
                        Shape::Text { .. } => {}
                    }
                }
                if resp.drag_stopped() {
                    // A bare click (no real drag) leaves nothing behind.
                    done = dr.current.take().filter(annotate::is_meaningful);
                }
            }
        }
        // Preview of the shape in progress, and the laser trail.
        if let Some(cur) = &dr.current {
            annotate::paint(&painter, vr, cur, 1.0);
        }
        if dr.tool == Tool::Text {
            if let Some((p, s, focus)) = dr.text.as_mut() {
                let color = annotate::COLORS[dr.color as usize].1;
                // The text is painted like the final annotation; the input field,
                // transparent, sits exactly on top of it (for the caret).
                // An empty string has no galley height: lay out a space instead.
                let shown = if s.is_empty() { " ".to_string() } else { s.clone() };
                annotate::paint(&painter, vr, &Shape::Text { c: dr.color, p: *p, s: shown.clone() }, 1.0);
                let (g, top_left) = annotate::text_galley(&painter, vr, *p, &shown, color);
                let size = annotate::text_size(vr);
                let field = Rect::from_min_size(top_left, vec2(g.size().x + size, g.size().y));
                let id = ui.id().with("annotation-text");
                let edit = egui::TextEdit::singleline(s)
                    .id(id)
                    .font(FontId::new(size, theme::bold_family()))
                    .text_color(Color32::TRANSPARENT)
                    .frame(false)
                    .margin(egui::Margin::ZERO)
                    .char_limit(annotate::MAX_TEXT)
                    .desired_width(field.width());
                let r = ui.put(field, edit);
                if *focus {
                    r.request_focus();
                    *focus = false;
                }
                if r.lost_focus() {
                    // Esc cancels the text; any other loss of focus (Enter, click) commits it.
                    let cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
                    let text = take_text(dr);
                    if !cancel {
                        done = done.or(text);
                    }
                }
            }
        }
        // Drop the laser points that have expired, then paint the rest as a
        // trail that thins and fades with age.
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
            // Keep repainting so the trail fades even when the mouse stops.
            ui.ctx().request_repaint();
        }
        if hover.is_some() {
            let icon = if dr.tool == Tool::Text { egui::CursorIcon::Text } else { egui::CursorIcon::Crosshair };
            ui.ctx().set_cursor_icon(icon);
        }
        if let Some(shape) = done {
            self.commit(v, pos, shape);
        }
    }

    /// Floating toolbar at the top of the picture (card with 12 px corners, the
    /// active tool highlighted in the accent color).
    pub(super) fn drawing_bar(&mut self, ui: &mut Ui, vr: Rect, pl: &mut Player, v: &VideoRow) {
        let Some(dr) = self.ann.drawing.as_ref() else { return };
        let (tool, color) = (dr.tool, dr.color);
        let c = p();
        // The bar is laid out by hand: its width is computed first so it can be
        // centered over the video.
        const BTN: f32 = 32.0;
        const SWATCH: f32 = 28.0;
        const GAP: f32 = 4.0;
        let done_g = ui.painter().layout_no_wrap(tr("Done").to_string(), FontId::new(13.5, theme::bold_family()), c.on_accent);
        let done_w = (28.0 + done_g.size().x).max(32.0);
        let tools_w = TOOLS.len() as f32 * BTN + (TOOLS.len() - 1) as f32 * GAP;
        let colors_w = annotate::COLORS.len() as f32 * SWATCH + (annotate::COLORS.len() - 1) as f32 * GAP;
        let actions_w = 2.0 * BTN + GAP;
        let seps_w = 3.0 * (10.0 + 2.0 * GAP);
        let inner_w = tools_w + colors_w + actions_w + seps_w + GAP + done_w;
        let size = vec2(inner_w + 20.0, 44.0);
        let bar = Rect::from_min_size(pos2(vr.center().x - size.x / 2.0, vr.top() + 12.0), size);
        let shadow = egui::Shadow { offset: vec2(0.0, 6.0), blur: 20.0, spread: 0.0, color: c.shadow };
        ui.painter().add(shadow.as_shape(bar, Rounding::same(12.0)));
        ui.painter().rect_filled(bar, Rounding::same(12.0), c.group);

        // A child UI confined to the bar; from here on `ui` is that child.
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(bar.shrink2(vec2(10.0, 6.0))).layout(Layout::left_to_right(Align::Center)));
        let ui = &mut child;
        ui.spacing_mut().item_spacing.x = GAP;
        // Clicks are recorded and applied after the widgets, once the immutable
        // borrow of the drawing state is over.
        let (mut new_tool, mut new_color, mut undo, mut clear, mut close) = (None, None, false, false, false);

        for (t, icon, tip) in TOOLS {
            if theme::icon_button(ui, icon, t == tool, tr(tip)).clicked() {
                new_tool = Some(t);
            }
        }
        theme::separator_v(ui, BTN);
        for (i, (name, col)) in annotate::COLORS.iter().enumerate() {
            let (r, resp) = ui.allocate_exact_size(vec2(SWATCH, BTN), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(r, Rounding::same(8.0), c.control);
            }
            if i as u8 == color {
                ui.painter().circle_stroke(r.center(), 10.0, Stroke::new(2.0_f32, c.accent));
            }
            ui.painter().circle_filled(r.center(), 6.5, *col);
            // Color names are marked for translation in `annotate.rs`.
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tr(name)).clicked() {
                new_color = Some(i as u8);
            }
        }
        theme::separator_v(ui, BTN);
        if theme::icon_button(ui, ic::ARROW_U_UP_LEFT, false, tr("Undo (Ctrl+Z)")).clicked() {
            undo = true;
        }
        let tip = if is_remote(v) { tr("Erase my annotations at this moment (Del)") } else { tr("Erase the annotations at this moment (Del)") };
        if theme::icon_button(ui, ic::ERASER, false, tip).clicked() {
            clear = true;
        }
        theme::separator_v(ui, BTN);
        if theme::button(ui, Kind::Primary, None, tr("Done")).on_hover_text(tr("Leave drawing mode (D or Esc)")).clicked() {
            close = true;
        }

        let mut pending = None;
        if let Some(dr) = self.ann.drawing.as_mut() {
            if let Some(t) = new_tool {
                dr.tool = t;
                // Changing tools commits a text being typed rather than losing it.
                pending = take_text(dr);
            }
            if let Some(c) = new_color {
                dr.color = c;
            }
        }
        if let Some(shape) = pending {
            self.commit(v, shown_pos(pl), shape);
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

    /// Annotated positions (for the timeline), with their authors. Annotations
    /// less than half a second apart share one mark.
    pub(super) fn annotation_marks(&self) -> Vec<(f64, String)> {
        let mut marks: Vec<(f64, String)> = Vec::new();
        for a in &self.ann.list {
            let who = if a.author.is_empty() { tr("You").to_string() } else { a.author.clone() };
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
