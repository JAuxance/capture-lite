#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod appsound;
mod audio;
mod beep;
mod chat_ocr;
mod db;
mod ffmpeg;
mod games;
mod hotkeys;
mod icon_px;
mod lol;
mod lol_config;
mod notes;
mod overlay;
mod paths;
mod player;
mod preview;
mod recorder;
mod annotate;
mod remote;
mod settings;
mod signing;
mod single;
mod stats_link;
mod theme;
mod titles;
mod updater;
mod util;
mod window;
mod youtube;
// 1.6.0 capture : export Discord, presse-papiers de fichiers, allègement.
mod clipboard;
mod discord;
mod slim;
mod snapshot;

use eframe::egui;
use std::time::Duration;

fn main() -> eframe::Result<()> {
    if let Some(code) = signing::cli() {
        std::process::exit(code);
    }
    // Une seule instance : une 2e réaffiche la 1re puis quitte.
    let instance = single::acquire(!std::env::args().any(|a| a == "--minimized"));
    let p = paths::get();
    let db = db::Db::open(&p.db).expect("Impossible d'ouvrir la base de données");
    let settings = db.load_settings();
    let (tx, rx) = std::sync::mpsc::channel();
    let shared = recorder::Recorder::new(settings.clone(), tx);
    // Mode photos : interface seule, sans capture ni tâches de fond.
    let snap = snapshot::active();

    if !snap {
        // Surveillance de FFmpeg + purge des vieux segments.
        {
            let sh = shared.clone();
            std::thread::spawn(move || loop {
                recorder::housekeeping(&sh);
                std::thread::sleep(Duration::from_secs(1));
            });
        }
        // Détection des parties (auto-enregistrement).
        {
            let sh = shared.clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_secs(2));
                recorder::game_tick(&sh);
            });
        }
        // Suppression automatique périodique.
        {
            let sh = shared.clone();
            std::thread::spawn(move || loop {
                recorder::periodic_cleanup(&sh);
                std::thread::sleep(Duration::from_secs(600));
            });
        }
        lol::spawn();
        beep::spawn(shared.clone());
        overlay::spawn(shared.clone());
        // Détection des encodeurs en tâche de fond pour que le démarrage soit instantané.
        if let Some(ff) = shared.lock().unwrap().ffmpeg.clone() {
            std::thread::spawn(move || {
                ffmpeg::detect_encoders(&ff);
            });
        }
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(util::APP_NAME)
            .with_inner_size([1260.0, 820.0])
            .with_min_inner_size([920.0, 620.0])
            .with_icon(theme::app_icon()),
        ..Default::default()
    };
    single::listen(&instance);
    eframe::run_native(
        util::APP_NAME,
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, db, shared, rx, settings)))),
    )
    // `instance` reste en vie jusqu'ici : le verrou dure toute la session.
}
