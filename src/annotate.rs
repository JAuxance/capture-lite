//! Annotations drawn on a video (arrow, line, rectangle, triangle, circle,
//! freehand stroke, text).
//!
//! Coordinates are relative to the image (0..1): an annotation stays in place
//! whatever the size of the player. Each annotation is attached to a moment
//! of the video and is displayed around that moment.
//!
//! The types here are stored as JSON in the database and exchanged with
//! coaches over the network (`remote.rs`), so their serde names are a wire
//! format; the player uses [`paint`] to draw them over the picture.

use crate::i18n::trk;
use eframe::egui::{self, pos2, Color32, Painter, Pos2, Rect, Shape as EShape, Stroke};
use serde::{Deserialize, Serialize};

/// Colors offered: mistake, good option, info, neutral.
/// A shape stores the index into this table, so the order is data; the names
/// are UI labels.
pub const COLORS: [(&str, Color32); 4] = [
    (trk("Red"), Color32::from_rgb(0xFF, 0x45, 0x3A)),
    (trk("Green"), Color32::from_rgb(0x30, 0xD1, 0x58)),
    (trk("Yellow"), Color32::from_rgb(0xFF, 0xD6, 0x0A)),
    (trk("White"), Color32::WHITE),
];

/// Maximum number of points in a freehand stroke.
pub const MAX_POINTS: usize = 1500;
/// Minimum (relative) distance between two points of a freehand stroke.
pub const MIN_STEP: f32 = 0.003;
/// Display window around the annotated moment: seconds shown before it.
pub const SHOW_BEFORE: f64 = 0.3;
/// Display window around the annotated moment: seconds shown after it.
pub const SHOW_AFTER: f64 = 2.5;
/// Maximum length of a text (characters).
pub const MAX_TEXT: usize = 120;

/// One drawn shape. Field names are kept to one letter because every shape is
/// serialized and sent over the network: `c` is the color index into
/// [`COLORS`], `a`/`b` two corner or end points, `p` a point or point list,
/// `s` the text. The variant name travels in the `"k"` tag.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "k")]
pub enum Shape {
    /// Freehand stroke through the points `p`.
    Pen { c: u8, p: Vec<[f32; 2]> },
    /// Arrow from `a` to `b` (head at `b`).
    Arrow { c: u8, a: [f32; 2], b: [f32; 2] },
    /// Ellipse inscribed in the rectangle with corners `a` and `b`.
    Circle { c: u8, a: [f32; 2], b: [f32; 2] },
    /// Straight segment from `a` to `b`. Since 1.4.2.
    Line { c: u8, a: [f32; 2], b: [f32; 2] },
    /// Rectangle with corners `a` and `b`. Since 1.4.2.
    Rect { c: u8, a: [f32; 2], b: [f32; 2] },
    /// Triangle (apex at the top middle) inscribed in the rectangle with
    /// corners `a` and `b`. Since 1.4.2.
    Triangle { c: u8, a: [f32; 2], b: [f32; 2] },
    /// Text whose left edge is vertically centered on `p`. Since 1.4.2.
    Text { c: u8, p: [f32; 2], s: String },
}

/// A shape placed on a video at a given moment, with its author.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Annotation {
    /// Unique identifier (uuid-like: ASCII letters, digits and dashes).
    pub id: String,
    /// uuid of the video.
    pub video: String,
    /// Annotated moment, in seconds from the start of the video.
    pub t: f64,
    /// Display name of whoever drew it.
    pub author: String,
    /// Identity of the coach who drew it; empty = the owner of the video.
    pub author_id: String,
    /// Creation time, Unix milliseconds.
    pub created_ms: f64,
    /// What was drawn.
    pub shape: Shape,
}

impl Annotation {
    /// True if the annotation should be on screen at playback position `pos`
    /// (seconds): from slightly before its moment to a couple of seconds after.
    pub fn visible_at(&self, pos: f64) -> bool {
        pos >= self.t - SHOW_BEFORE && pos <= self.t + SHOW_AFTER
    }
}

impl Shape {
    /// Color index of the shape (into [`COLORS`]).
    pub fn color(&self) -> u8 {
        match self {
            Shape::Pen { c, .. }
            | Shape::Arrow { c, .. }
            | Shape::Circle { c, .. }
            | Shape::Line { c, .. }
            | Shape::Rect { c, .. }
            | Shape::Triangle { c, .. }
            | Shape::Text { c, .. } => *c,
        }
    }

    /// Shape known to versions 1.4.0 and 1.4.1 (which reject the others).
    pub fn is_v1(&self) -> bool {
        matches!(self, Shape::Pen { .. } | Shape::Arrow { .. } | Shape::Circle { .. })
    }
}

/// List of annotations received from another PC: those we do not understand
/// (shapes from a newer version) are skipped instead of rejecting everything.
/// Beyond `MAX_LIB_ANNOTATIONS`, the rest is skipped without being kept.
pub fn lenient_list<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Annotation>, D::Error> {
    d.deserialize_seq(Lenient(crate::remote::MAX_LIB_ANNOTATIONS))
}

/// Serde visitor behind [`lenient_list`]; the field is the maximum number of
/// annotations kept.
struct Lenient(usize);

impl<'de> serde::de::Visitor<'de> for Lenient {
    type Value = Vec<Annotation>;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a list of annotations")
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut out = Vec::new();
        while out.len() < self.0 {
            // Each element is first read as generic JSON, so one that does not
            // convert to an `Annotation` is dropped without failing the list.
            match seq.next_element::<serde_json::Value>()? {
                Some(v) => out.extend(serde_json::from_value::<Annotation>(v).ok()),
                None => return Ok(out),
            }
        }
        // The sequence must still be consumed to the end for the parser to
        // succeed, but `IgnoredAny` allocates nothing: a peer cannot make us
        // hold more than the cap in memory.
        while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
        Ok(out)
    }
}

/// Accepted text: non-empty, bounded, without control characters.
pub fn clean_text(s: &str) -> String {
    // No control characters and no writing-direction overrides (which could
    // make a text display differently from what was typed).
    let bidi = |c: &char| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    s.chars().filter(|c| !c.is_control() && !bidi(c)).take(MAX_TEXT).collect::<String>().trim().to_string()
}

/// True for a finite point inside the image, with a small tolerance so a
/// stroke may slightly overshoot the edge.
fn ok_point(p: &[f32; 2]) -> bool {
    p.iter().all(|v| v.is_finite() && (-0.05..=1.05).contains(v))
}

/// Checks an annotation received from a coach. Everything coming from the
/// network is untrusted: the id ends up in database queries, the points in
/// drawing code. The error is a short message that can be shown or logged.
pub fn validate(a: &Annotation) -> Result<(), &'static str> {
    if a.id.is_empty() || a.id.len() > 64 || !a.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err("Invalid annotation identifier");
    }
    if !a.t.is_finite() || a.t < 0.0 {
        return Err("Invalid timestamp");
    }
    if a.shape.color() as usize >= COLORS.len() {
        return Err("Unknown color");
    }
    let ok = match &a.shape {
        Shape::Pen { p, .. } => (2..=MAX_POINTS).contains(&p.len()) && p.iter().all(ok_point),
        Shape::Arrow { a, b, .. } | Shape::Circle { a, b, .. } | Shape::Line { a, b, .. } | Shape::Rect { a, b, .. } | Shape::Triangle { a, b, .. } => {
            ok_point(a) && ok_point(b)
        }
        // The text must already be clean: a sender is not allowed to rely on
        // the receiver to strip control characters.
        Shape::Text { p, s, .. } => ok_point(p) && !s.is_empty() && *s == clean_text(s),
    };
    if ok { Ok(()) } else { Err("Invalid shape") }
}

/// Relative coordinates → screen.
pub fn to_screen(r: Rect, p: [f32; 2]) -> Pos2 {
    pos2(r.left() + p[0] * r.width(), r.top() + p[1] * r.height())
}

/// Screen → relative coordinates (clamped to the image).
pub fn to_rel(r: Rect, p: Pos2) -> [f32; 2] {
    [((p.x - r.left()) / r.width()).clamp(0.0, 1.0), ((p.y - r.top()) / r.height()).clamp(0.0, 1.0)]
}

/// Stroke width, proportional to the size of the image.
pub fn width_for(r: Rect) -> f32 {
    (r.height() / 220.0).clamp(2.0, 7.0)
}

/// Screen points of the ellipse inscribed in the rectangle `a`–`b`
/// (64 segments: smooth enough at any player size).
fn ellipse_points(r: Rect, a: [f32; 2], b: [f32; 2]) -> Vec<Pos2> {
    let (pa, pb) = (to_screen(r, a), to_screen(r, b));
    let c = pos2((pa.x + pb.x) / 2.0, (pa.y + pb.y) / 2.0);
    let (rx, ry) = ((pa.x - pb.x).abs() / 2.0, (pa.y - pb.y).abs() / 2.0);
    (0..64)
        .map(|i| {
            let th = i as f32 / 64.0 * std::f32::consts::TAU;
            pos2(c.x + rx * th.cos(), c.y + ry * th.sin())
        })
        .collect()
}

/// Shaft and head of an arrow of width `w`. Empty when the arrow is too
/// short to have a direction.
fn arrow_shapes(from: Pos2, to: Pos2, w: f32, color: Color32) -> Vec<EShape> {
    let d = to - from;
    let len = d.length();
    if len < 1.0 {
        return vec![];
    }
    let dir = d / len;
    // The head scales with the stroke but never eats more than 60 % of a short arrow.
    let head = (w * 4.5).min(len * 0.6);
    let n = egui::vec2(-dir.y, dir.x);
    let base = to - dir * head;
    vec![
        // The shaft stops just inside the head so its square end does not
        // stick out past the tip.
        EShape::line_segment([from, base + dir * (w * 0.5)], Stroke::new(w, color)),
        EShape::convex_polygon(vec![to, base + n * head * 0.55, base - n * head * 0.55], color, Stroke::NONE),
    ]
}

/// Text size, proportional to the size of the image.
pub fn text_size(r: Rect) -> f32 {
    (r.height() / 22.0).clamp(12.0, 56.0)
}

/// Laid-out text (font, color) and the top-left corner of its box.
pub fn text_galley(painter: &Painter, r: Rect, p: [f32; 2], s: &str, color: Color32) -> (std::sync::Arc<egui::Galley>, Pos2) {
    let g = painter.layout_no_wrap(s.to_string(), egui::FontId::new(text_size(r), crate::theme::bold_family()), color);
    let at = to_screen(r, p);
    // `p` is the middle of the left edge: move up by half the text height.
    (g.clone(), pos2(at.x, at.y - g.size().y / 2.0))
}

/// Draws a shape on the image `r`, with a shadow so it stays readable on any
/// background. `alpha`: 0..1.
pub fn paint(painter: &Painter, r: Rect, shape: &Shape, alpha: f32) {
    let w = width_for(r);
    // An out-of-range color index (should have been rejected by `validate`)
    // falls back to white instead of panicking.
    let color = COLORS.get(shape.color() as usize).map(|c| c.1).unwrap_or(Color32::WHITE).gamma_multiply(alpha);
    let shadow = Color32::from_black_alpha((110.0 * alpha) as u8);
    let off = egui::vec2(0.0, w * 0.35);
    if let Shape::Text { p, s, .. } = shape {
        // Rounded dark background: readable on any image.
        let (g, top_left) = text_galley(painter, r, *p, s, color);
        let pad = egui::vec2(text_size(r) * 0.35, text_size(r) * 0.15);
        let bg = Rect::from_min_size(top_left, g.size()).expand2(pad);
        painter.rect_filled(bg, text_size(r) * 0.3, Color32::from_black_alpha((170.0 * alpha) as u8));
        painter.galley(top_left, g, color);
        return;
    }
    // Two passes: a slightly thicker, offset shadow first, then the color.
    let layers = [(shadow, off, w + 1.5), (color, egui::Vec2::ZERO, w)];
    for (col, o, sw) in layers {
        match shape {
            Shape::Pen { p, .. } => {
                let pts: Vec<Pos2> = p.iter().map(|q| to_screen(r, *q) + o).collect();
                painter.add(EShape::line(pts, Stroke::new(sw, col)));
            }
            Shape::Circle { a, b, .. } => {
                let pts: Vec<Pos2> = ellipse_points(r, *a, *b).into_iter().map(|q| q + o).collect();
                painter.add(EShape::closed_line(pts, Stroke::new(sw, col)));
            }
            Shape::Arrow { a, b, .. } => {
                for s in arrow_shapes(to_screen(r, *a) + o, to_screen(r, *b) + o, sw, col) {
                    painter.add(s);
                }
            }
            Shape::Line { a, b, .. } => {
                painter.line_segment([to_screen(r, *a) + o, to_screen(r, *b) + o], Stroke::new(sw, col));
            }
            Shape::Rect { a, b, .. } => {
                let rect = Rect::from_two_pos(to_screen(r, *a), to_screen(r, *b)).translate(o);
                painter.rect_stroke(rect, sw * 0.6, Stroke::new(sw, col));
            }
            Shape::Triangle { a, b, .. } => {
                let rect = Rect::from_two_pos(to_screen(r, *a), to_screen(r, *b)).translate(o);
                let pts = vec![rect.center_top(), rect.right_bottom(), rect.left_bottom()];
                painter.add(EShape::closed_line(pts, Stroke::new(sw, col)));
            }
            // Handled above, before the shadow pass.
            Shape::Text { .. } => {}
        }
    }
}

/// A shape that is too small (click without dragging) is not kept.
pub fn is_meaningful(shape: &Shape) -> bool {
    let dist = |a: &[f32; 2], b: &[f32; 2]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt();
    match shape {
        Shape::Pen { p, .. } => p.len() >= 2,
        Shape::Arrow { a, b, .. } | Shape::Line { a, b, .. } => dist(a, b) > 0.015,
        // Box shapes need some extent on both axes, or they collapse to a line.
        Shape::Circle { a, b, .. } | Shape::Rect { a, b, .. } | Shape::Triangle { a, b, .. } => (a[0] - b[0]).abs() > 0.008 && (a[1] - b[1]).abs() > 0.008,
        Shape::Text { s, .. } => !clean_text(s).is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Valid annotation wrapping `shape`, for the tests below.
    fn ann(shape: Shape) -> Annotation {
        Annotation { id: "abc-123".into(), video: "v".into(), t: 12.5, author: "Coach".into(), author_id: String::new(), created_ms: 0.0, shape }
    }

    #[test]
    fn validates_shapes() {
        assert!(validate(&ann(Shape::Arrow { c: 0, a: [0.1, 0.1], b: [0.5, 0.5] })).is_ok());
        assert!(validate(&ann(Shape::Arrow { c: 9, a: [0.1, 0.1], b: [0.5, 0.5] })).is_err());
        assert!(validate(&ann(Shape::Circle { c: 1, a: [f32::NAN, 0.1], b: [0.5, 0.5] })).is_err());
        assert!(validate(&ann(Shape::Pen { c: 2, p: vec![[0.1, 0.1]] })).is_err());
        assert!(validate(&ann(Shape::Pen { c: 2, p: vec![[0.5, 0.5]; MAX_POINTS + 1] })).is_err());
        let mut a = ann(Shape::Pen { c: 3, p: vec![[0.1, 0.1], [0.2, 0.2]] });
        assert!(validate(&a).is_ok());
        a.id = "../x".into();
        assert!(validate(&a).is_err());
        assert!(validate(&ann(Shape::Rect { c: 0, a: [0.1, 0.1], b: [0.5, 0.5] })).is_ok());
        assert!(validate(&ann(Shape::Line { c: 0, a: [0.1, 0.1], b: [2.0, 0.5] })).is_err());
        assert!(validate(&ann(Shape::Text { c: 0, p: [0.5, 0.5], s: "Ward here".into() })).is_ok());
        assert!(validate(&ann(Shape::Text { c: 0, p: [0.5, 0.5], s: String::new() })).is_err());
        assert!(validate(&ann(Shape::Text { c: 0, p: [0.5, 0.5], s: "a\u{202e}b\n".into() })).is_err());
        assert!(validate(&ann(Shape::Text { c: 0, p: [0.5, 0.5], s: "x".repeat(MAX_TEXT + 1) })).is_err());
    }

    #[test]
    fn unknown_shapes_are_skipped_not_fatal() {
        #[derive(Deserialize)]
        struct L {
            #[serde(deserialize_with = "lenient_list")]
            a: Vec<Annotation>,
        }
        let ok = serde_json::to_value(ann(Shape::Text { c: 0, p: [0.5, 0.5], s: "hi".into() })).unwrap();
        let mut future = ok.clone();
        future["shape"]["k"] = "Hexagon".into();
        let l: L = serde_json::from_value(serde_json::json!({ "a": [ok, future] })).unwrap();
        assert_eq!(l.a.len(), 1);
        assert!(!l.a[0].shape.is_v1());
    }

    #[test]
    fn lenient_list_stops_at_its_cap() {
        #[derive(Deserialize)]
        struct L {
            #[serde(deserialize_with = "lenient_list")]
            a: Vec<Annotation>,
        }
        let one = serde_json::to_string(&ann(Shape::Arrow { c: 0, a: [0.1, 0.1], b: [0.2, 0.2] })).unwrap();
        let max = crate::remote::MAX_LIB_ANNOTATIONS;
        // Invalid values are ignored, then more than the cap (the rest is skipped).
        let items: Vec<&str> = std::iter::repeat_n("0", 1000).chain(std::iter::repeat_n(one.as_str(), max + 10)).collect();
        let l: L = serde_json::from_str(&format!("{{\"a\":[{}]}}", items.join(","))).unwrap();
        assert_eq!(l.a.len(), max);
    }

    #[test]
    fn round_trips_and_shows_near_its_instant() {
        let a = ann(Shape::Circle { c: 1, a: [0.2, 0.3], b: [0.4, 0.6] });
        let back: Annotation = serde_json::from_str(&serde_json::to_string(&a).unwrap()).unwrap();
        assert_eq!(back, a);
        assert!(a.visible_at(12.5) && a.visible_at(14.0));
        assert!(!a.visible_at(10.0) && !a.visible_at(16.0));
    }

    #[test]
    fn coordinates_are_relative_to_the_image() {
        let r = Rect::from_min_size(pos2(100.0, 50.0), egui::vec2(800.0, 450.0));
        let p = to_rel(r, pos2(500.0, 275.0));
        assert_eq!(p, [0.5, 0.5]);
        assert_eq!(to_screen(r, p), pos2(500.0, 275.0));
        assert_eq!(to_rel(r, pos2(0.0, 1000.0)), [0.0, 1.0]);
    }
}
