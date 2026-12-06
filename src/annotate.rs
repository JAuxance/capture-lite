//! Annotations dessinées sur une vidéo (flèche, ligne, rectangle, triangle,
//! cercle, trait libre, texte).
//!
//! Les coordonnées sont relatives à l'image (0..1) : une annotation reste à sa
//! place quelle que soit la taille du lecteur. Chaque annotation est rattachée
//! à un instant de la vidéo et s'affiche autour de cet instant.

use eframe::egui::{self, pos2, Color32, Painter, Pos2, Rect, Shape as EShape, Stroke};
use serde::{Deserialize, Serialize};

/// Couleurs proposées : erreur, bonne option, info, neutre.
pub const COLORS: [(&str, Color32); 4] = [
    ("Rouge", Color32::from_rgb(0xFF, 0x45, 0x3A)),
    ("Vert", Color32::from_rgb(0x30, 0xD1, 0x58)),
    ("Jaune", Color32::from_rgb(0xFF, 0xD6, 0x0A)),
    ("Blanc", Color32::WHITE),
];

/// Nombre maximal de points d'un trait libre.
pub const MAX_POINTS: usize = 1500;
/// Distance minimale (relative) entre deux points d'un trait libre.
pub const MIN_STEP: f32 = 0.003;
/// Fenêtre d'affichage autour de l'instant annoté (secondes).
pub const SHOW_BEFORE: f64 = 0.3;
pub const SHOW_AFTER: f64 = 2.5;
/// Longueur maximale d'un texte (caractères).
pub const MAX_TEXT: usize = 120;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "k")]
pub enum Shape {
    Pen { c: u8, p: Vec<[f32; 2]> },
    Arrow { c: u8, a: [f32; 2], b: [f32; 2] },
    /// Ellipse inscrite dans le rectangle de coins `a` et `b`.
    Circle { c: u8, a: [f32; 2], b: [f32; 2] },
    /// Depuis la 1.4.2.
    Line { c: u8, a: [f32; 2], b: [f32; 2] },
    /// Rectangle de coins `a` et `b`. Depuis la 1.4.2.
    Rect { c: u8, a: [f32; 2], b: [f32; 2] },
    /// Triangle (sommet en haut au milieu) inscrit dans le rectangle de coins
    /// `a` et `b`. Depuis la 1.4.2.
    Triangle { c: u8, a: [f32; 2], b: [f32; 2] },
    /// Texte dont le bord gauche est centré sur `p`. Depuis la 1.4.2.
    Text { c: u8, p: [f32; 2], s: String },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Annotation {
    pub id: String,
    /// uuid de la vidéo.
    pub video: String,
    /// Instant annoté, en secondes depuis le début de la vidéo.
    pub t: f64,
    pub author: String,
    /// Identité du coach qui l'a dessinée ; vide = le propriétaire de la vidéo.
    pub author_id: String,
    pub created_ms: f64,
    pub shape: Shape,
}

impl Annotation {
    pub fn visible_at(&self, pos: f64) -> bool {
        pos >= self.t - SHOW_BEFORE && pos <= self.t + SHOW_AFTER
    }
}

impl Shape {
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

    /// Forme connue des versions 1.4.0 et 1.4.1 (qui refusent les autres).
    pub fn is_v1(&self) -> bool {
        matches!(self, Shape::Pen { .. } | Shape::Arrow { .. } | Shape::Circle { .. })
    }
}

/// Liste d'annotations reçue d'un autre PC : celles qu'on ne comprend pas
/// (formes d'une version plus récente) sont ignorées au lieu de tout refuser.
/// Au-delà de `MAX_LIB_ANNOTATIONS`, le reste est sauté sans être gardé.
pub fn lenient_list<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Annotation>, D::Error> {
    d.deserialize_seq(Lenient(crate::remote::MAX_LIB_ANNOTATIONS))
}

struct Lenient(usize);

impl<'de> serde::de::Visitor<'de> for Lenient {
    type Value = Vec<Annotation>;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("une liste d'annotations")
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut out = Vec::new();
        while out.len() < self.0 {
            match seq.next_element::<serde_json::Value>()? {
                Some(v) => out.extend(serde_json::from_value::<Annotation>(v).ok()),
                None => return Ok(out),
            }
        }
        while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
        Ok(out)
    }
}

/// Texte accepté : non vide, borné, sans caractères de contrôle.
pub fn clean_text(s: &str) -> String {
    // Sans contrôle ni caractères d'inversion du sens d'écriture.
    let bidi = |c: &char| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    s.chars().filter(|c| !c.is_control() && !bidi(c)).take(MAX_TEXT).collect::<String>().trim().to_string()
}

fn ok_point(p: &[f32; 2]) -> bool {
    p.iter().all(|v| v.is_finite() && (-0.05..=1.05).contains(v))
}

/// Vérifie une annotation reçue d'un coach.
pub fn validate(a: &Annotation) -> Result<(), &'static str> {
    if a.id.is_empty() || a.id.len() > 64 || !a.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err("Identifiant d'annotation invalide");
    }
    if !a.t.is_finite() || a.t < 0.0 {
        return Err("Instant invalide");
    }
    if a.shape.color() as usize >= COLORS.len() {
        return Err("Couleur inconnue");
    }
    let ok = match &a.shape {
        Shape::Pen { p, .. } => (2..=MAX_POINTS).contains(&p.len()) && p.iter().all(ok_point),
        Shape::Arrow { a, b, .. } | Shape::Circle { a, b, .. } | Shape::Line { a, b, .. } | Shape::Rect { a, b, .. } | Shape::Triangle { a, b, .. } => {
            ok_point(a) && ok_point(b)
        }
        Shape::Text { p, s, .. } => ok_point(p) && !s.is_empty() && *s == clean_text(s),
    };
    if ok { Ok(()) } else { Err("Forme invalide") }
}

/// Coordonnées relatives → écran.
pub fn to_screen(r: Rect, p: [f32; 2]) -> Pos2 {
    pos2(r.left() + p[0] * r.width(), r.top() + p[1] * r.height())
}

/// Écran → coordonnées relatives (bornées à l'image).
pub fn to_rel(r: Rect, p: Pos2) -> [f32; 2] {
    [((p.x - r.left()) / r.width()).clamp(0.0, 1.0), ((p.y - r.top()) / r.height()).clamp(0.0, 1.0)]
}

/// Épaisseur du trait, proportionnelle à la taille de l'image.
pub fn width_for(r: Rect) -> f32 {
    (r.height() / 220.0).clamp(2.0, 7.0)
}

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

fn arrow_shapes(from: Pos2, to: Pos2, w: f32, color: Color32) -> Vec<EShape> {
    let d = to - from;
    let len = d.length();
    if len < 1.0 {
        return vec![];
    }
    let dir = d / len;
    let head = (w * 4.5).min(len * 0.6);
    let n = egui::vec2(-dir.y, dir.x);
    let base = to - dir * head;
    vec![
        EShape::line_segment([from, base + dir * (w * 0.5)], Stroke::new(w, color)),
        EShape::convex_polygon(vec![to, base + n * head * 0.55, base - n * head * 0.55], color, Stroke::NONE),
    ]
}

/// Taille du texte, proportionnelle à la taille de l'image.
pub fn text_size(r: Rect) -> f32 {
    (r.height() / 22.0).clamp(12.0, 56.0)
}

/// Texte mis en page (police, couleur) et coin haut-gauche de son cadre.
pub fn text_galley(painter: &Painter, r: Rect, p: [f32; 2], s: &str, color: Color32) -> (std::sync::Arc<egui::Galley>, Pos2) {
    let g = painter.layout_no_wrap(s.to_string(), egui::FontId::new(text_size(r), crate::theme::bold_family()), color);
    let at = to_screen(r, p);
    (g.clone(), pos2(at.x, at.y - g.size().y / 2.0))
}

/// Dessine une forme sur l'image `r`, avec une ombre pour rester lisible sur
/// n'importe quel fond. `alpha` : 0..1.
pub fn paint(painter: &Painter, r: Rect, shape: &Shape, alpha: f32) {
    let w = width_for(r);
    let color = COLORS.get(shape.color() as usize).map(|c| c.1).unwrap_or(Color32::WHITE).gamma_multiply(alpha);
    let shadow = Color32::from_black_alpha((110.0 * alpha) as u8);
    let off = egui::vec2(0.0, w * 0.35);
    if let Shape::Text { p, s, .. } = shape {
        // Fond sombre arrondi : lisible sur n'importe quelle image.
        let (g, top_left) = text_galley(painter, r, *p, s, color);
        let pad = egui::vec2(text_size(r) * 0.35, text_size(r) * 0.15);
        let bg = Rect::from_min_size(top_left, g.size()).expand2(pad);
        painter.rect_filled(bg, text_size(r) * 0.3, Color32::from_black_alpha((170.0 * alpha) as u8));
        painter.galley(top_left, g, color);
        return;
    }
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
            Shape::Text { .. } => {}
        }
    }
}

/// Une forme trop petite (clic sans glisser) n'est pas gardée.
pub fn is_meaningful(shape: &Shape) -> bool {
    let dist = |a: &[f32; 2], b: &[f32; 2]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt();
    match shape {
        Shape::Pen { p, .. } => p.len() >= 2,
        Shape::Arrow { a, b, .. } | Shape::Line { a, b, .. } => dist(a, b) > 0.015,
        Shape::Circle { a, b, .. } | Shape::Rect { a, b, .. } | Shape::Triangle { a, b, .. } => (a[0] - b[0]).abs() > 0.008 && (a[1] - b[1]).abs() > 0.008,
        Shape::Text { s, .. } => !clean_text(s).is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(validate(&ann(Shape::Text { c: 0, p: [0.5, 0.5], s: "Ward ici".into() })).is_ok());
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
        // Valeurs invalides ignorées, puis plus que le plafond (le reste sauté).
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
