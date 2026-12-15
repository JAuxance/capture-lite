//! Entry point of Lookout: a game recorder with a video library and player,
//! remote coaching, and a League of Legends in-game assistant.
//!
//! `main` wires everything together: command-line tools, the single-instance
//! lock, the database and settings, the recorder and its background threads,
//! then the egui window (`app::App`).

// Release builds are GUI apps: no console window pops up behind the app.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod appsound;
mod audio;
mod beep;
mod db;
mod ffmpeg;
mod games;
mod highlight;
mod hotkeys;
mod i18n;
mod icon_px;
mod lcu;
mod lol;
mod lol_config;
mod mini;
mod notes;
mod cursor;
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
mod theme;
mod titles;
mod updater;
mod util;
mod window;
mod youtube;
// 1.6.0 capture: Discord export, file clipboard, slimming.
mod clipboard;
mod discord;
mod slim;
mod snapshot;

use eframe::egui;
use std::time::Duration;

/// Shows an error box for a failure that prevents the app from starting.
fn fatal(msg: &str) {
    eprintln!("{msg}");
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        MessageBoxW(std::ptr::null_mut(), wide(msg).as_ptr(), wide("Lookout").as_ptr(), MB_OK | MB_ICONERROR);
    }
}

/// Starts the app. Returns only when the window is closed for good.
fn main() -> eframe::Result<()> {
    // Release-signing commands (--keygen, --sign) run and exit without any UI.
    if let Some(code) = signing::cli() {
        std::process::exit(code);
    }
    // Started by the previous version after an update (`--relaunch <pid>`):
    // let it finish closing first, it still holds the single-instance lock.
    let args: Vec<String> = std::env::args().collect();
    if let Some(pid) = args.iter().position(|a| a == "--relaunch").and_then(|i| args.get(i + 1)?.parse().ok()) {
        single::wait_for_exit(pid);
    }
    // Single instance: a 2nd one brings the 1st back to the front, then quits.
    let instance = single::acquire(!std::env::args().any(|a| a == "--minimized"));
    let p = paths::get();
    // Only now that no other instance runs: its files are no longer in use.
    updater::finish_pending();
    let db = match db::Db::open(&p.db) {
        Ok(db) => db,
        Err(e) => {
            // No console in release builds: say why nothing opens.
            fatal(&format!("Lookout could not open its database:\n{}\n\n{e}", p.db.display()));
            std::process::exit(1);
        }
    };
    let settings = db.load_settings();
    i18n::set(snapshot::language().unwrap_or(settings.language));
    let (tx, rx) = std::sync::mpsc::channel();
    let shared = recorder::Recorder::new(settings.clone(), tx);
    // Screenshot mode: interface only, no capture and no background tasks.
    let snap = snapshot::active();

    if !snap {
        // Leftovers of a previous run (crash, kill during a save): nothing reads
        // them again and a long game leaves several GB behind. Deleting them
        // can take a while, so it happens in the background. The segments
        // folder is first moved into the jobs folder (instant, same volume):
        // a capture started meanwhile writes into a fresh, empty folder and
        // none of its files can be deleted by mistake.
        let stale_segments = p.jobs.join(format!("stale-segments-{}", uuid::Uuid::new_v4().simple()));
        if std::fs::rename(&p.segments, &stale_segments).is_ok() {
            let _ = std::fs::create_dir_all(&p.segments);
        } else {
            // Could not move it (folder open elsewhere): delete in place now,
            // before the recorder can start writing new segments there.
            for e in std::fs::read_dir(&p.segments).into_iter().flatten().flatten() {
                let _ = std::fs::remove_file(e.path());
            }
        }
        // Listed now: jobs created after this point are never in the list.
        let leftovers: Vec<_> = std::fs::read_dir(&p.jobs).into_iter().flatten().flatten().map(|e| e.path()).collect();
        std::thread::spawn(move || {
            for path in leftovers {
                let _ = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
            }
        });
        // Watches FFmpeg and purges old replay segments.
        {
            let sh = shared.clone();
            std::thread::spawn(move || loop {
                recorder::housekeeping(&sh);
                std::thread::sleep(Duration::from_secs(1));
            });
        }
        // Game detection (automatic recording).
        {
            let sh = shared.clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_secs(2));
                recorder::game_tick(&sh);
            });
        }
        // Periodic automatic deletion.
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
        cursor::spawn(shared.clone());
        // FFmpeg check and encoder detection run in the background so
        // startup is instant. Checked first: the encoder list is cached for
        // the session and must come from the FFmpeg that is actually used.
        {
            let sh = shared.clone();
            std::thread::spawn(move || {
                if let Some(ff) = recorder::verify_ffmpeg(&sh) {
                    ffmpeg::detect_encoders(&ff);
                }
            });
        }
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(util::APP_NAME)
            .with_inner_size(snapshot::size().unwrap_or([1260.0, 820.0]))
            .with_min_inner_size([760.0, 540.0])
            .with_icon(theme::app_icon()),
        ..Default::default()
    };
    single::listen(&instance);
    eframe::run_native(
        util::APP_NAME,
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, db, shared, rx, settings)))),
    )
    // `instance` stays alive until here: the lock lasts the whole session.
}
