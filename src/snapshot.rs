//! Mode « photos » pour vérifier l'interface sans cliquer : avec
//! `LOOKOUT_SNAPSHOT=<dossier>` (et de préférence `CAPTURE_LITE_DATA` vers une
//! copie des données), l'app ne lance ni capture, ni raccourcis, ni réseau ;
//! elle passe par chaque écran de `LOOKOUT_SNAPSHOT_SHOTS` (ou la liste par
//! défaut), en enregistre une image PNG, puis se ferme.

use eframe::egui;
use std::path::PathBuf;

pub fn dir() -> Option<PathBuf> {
    std::env::var_os("LOOKOUT_SNAPSHOT").map(PathBuf::from)
}

pub fn active() -> bool {
    dir().is_some()
}

/// Écrans à photographier, dans l'ordre.
pub fn shots() -> Vec<String> {
    match std::env::var("LOOKOUT_SNAPSHOT_SHOTS") {
        Ok(s) if !s.trim().is_empty() => s.split(',').map(|x| x.trim().to_string()).collect(),
        _ => DEFAULT.iter().map(|s| s.to_string()).collect(),
    }
}

pub const DEFAULT: &[&str] = &[
    "bibliotheque",
    "bibliotheque-vide",
    "lecteur",
    "reglages-general",
    "reglages-capture",
    "reglages-lol",
    "reglages-coach",
    "reglages-avance",
    "clair-bibliotheque",
    "clair-reglages-general",
    "dialogue-suivre",
    "dialogue-stats",
    "notification",
];

/// Avancement : écran en cours et images attendues avant la photo (le temps
/// que les miniatures et les animations se posent).
#[derive(Default)]
pub struct State {
    pub index: usize,
    pub frames: u32,
    pub requested: bool,
}

/// Enregistre l'image reçue (`Event::Screenshot`).
pub fn save(name: &str, img: &egui::ColorImage) {
    let Some(dir) = dir() else { return };
    let _ = std::fs::create_dir_all(&dir);
    let [w, h] = img.size;
    let mut buf = Vec::with_capacity(w * h * 4);
    for c in &img.pixels {
        buf.extend_from_slice(&c.to_array());
    }
    if let Some(png) = image::RgbaImage::from_raw(w as u32, h as u32, buf) {
        let _ = png.save(dir.join(format!("{name}.png")));
    }
}
