//! Player-side extras of the player and capture: Discord export, the instant
//! clip setting, and slimming down old games.
//!
//! The work itself is done elsewhere (`crate::discord` plans and runs the
//! FFmpeg export on a worker thread, `crate::slim` re-encodes old videos in the
//! background); this file draws their UI and relays the results as toasts.

use super::*;
use crate::{discord, slim};
use std::sync::atomic::Ordering;

/// Discord export state kept on `App`.
#[derive(Default)]
pub(super) struct ExportUi {
    /// Target size chosen (10 or 20 MB), kept for the session. 0 (the default)
    /// means 10.
    target_mb: u32,
    /// Export in progress: the video's uuid and the job handle.
    job: Option<(String, Arc<discord::Job>)>,
    /// Last finished export: the video's uuid and the file created.
    last: Option<(String, PathBuf)>,
}

impl ExportUi {
    /// Target size in MB, normalized to one of the two supported values.
    fn target(&self) -> u32 {
        if self.target_mb == 20 { 20 } else { 10 }
    }
}

/// Duration as "m:ss" (minutes are not wrapped into hours).
fn fmt_secs(s: f64) -> String {
    let s = s.max(0.0).round() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

impl App {
    /// Buttons of the player toolbar (local video, not in the trash).
    /// The toolbar is laid out right to left: the first one added is the
    /// rightmost.
    pub(super) fn export_toolbar(&mut self, ui: &mut Ui, pl: &mut Player, v: &VideoRow) {
        let c = p();
        let popup_id = ui.make_persistent_id("discord_export");
        let open = ui.memory(|m| m.is_popup_open(popup_id));
        let resp = theme::icon_button(ui, ic::DISCORD_LOGO, open, "Export for Discord");
        if resp.clicked() {
            ui.memory_mut(|m| m.toggle_popup(popup_id));
        }

        // Progress (only one export at a time, whichever video is open).
        if let Some((_, job)) = &self.export.job {
            let job = job.clone();
            if theme::icon_button(ui, ic::X, false, "Cancel export").clicked() {
                job.cancel.store(true, Ordering::Relaxed);
            }
            // The job reports progress in tenths of a percent.
            let f = job.progress.load(Ordering::Relaxed) as f32 / 10.0;
            ui.label(theme::secondary(format!("Discord {f:.0}%"), 12.0));
            ui.add(egui::Spinner::new().size(14.0));
        } else if let Some((_, path)) = self.export.last.clone().filter(|(u, _)| *u == v.uuid) {
            if theme::button(ui, Kind::Secondary, Some(ic::FOLDER_OPEN), "Show export")
                .on_hover_text("Show the Discord export in File Explorer")
                .clicked()
            {
                util::reveal(&path.to_string_lossy());
            }
        }

        // Options popup under the button.
        // With a trim selection active, only that range is exported.
        let range = self.trim;
        let duration = match range {
            Some((a, b)) => b - a,
            None => pl.duration(),
        };
        let info = pl.info.clone();
        // Prefer the nominal frame rate: the measured one can be off on
        // variable-frame-rate recordings.
        let fps = if info.nominal_fps > 0.0 { info.nominal_fps } else { info.fps };
        let busy = self.export.job.is_some();
        let mut start: Option<discord::Plan> = None;
        // Borrowed apart from `self` so the popup closure can update it.
        let target = &mut self.export.target_mb;
        egui::popup_below_widget(ui, popup_id, &resp, egui::PopupCloseBehavior::CloseOnClickOutside, |ui| {
            ui.set_min_width(250.0);
            ui.label(theme::bold("Export for Discord", 13.0));
            let what = if range.is_some() { "Selection" } else { "Whole video" };
            ui.label(theme::secondary(format!("{what} · {}", fmt_secs(duration)), 12.0));
            ui.add_space(6.0);
            let mut mb = if *target == 20 { 20 } else { 10 };
            ui.horizontal(|ui| {
                ui.label(theme::text("Max size", 12.5));
                if theme::segmented(ui, &mut mb, &[(10, "10 MB"), (20, "20 MB")]) {
                    *target = mb;
                }
            });
            ui.label(theme::secondary("10 MB works everywhere without Nitro.", 11.0));
            ui.add_space(6.0);
            // The plan picks resolution, frame rate and bitrate to fit the size; it
            // fails with the longest duration (in seconds) that would still fit.
            let plan = discord::plan(mb, duration, info.height, fps, info.has_audio);
            match plan {
                Ok(pl) => {
                    let mbps = format!("{:.1}", pl.video_kbps as f64 / 1000.0);
                    ui.label(theme::secondary(format!("H.264 · {}p · {} fps · {mbps} Mb/s", pl.height, pl.fps), 12.0));
                }
                Err(n) => {
                    ui.label(RichText::new(format!("Too long for Discord: trim a clip shorter than {n} s.")).size(12.0).color(c.red));
                }
            }
            ui.add_space(8.0);
            ui.add_enabled_ui(plan.is_ok() && !busy, |ui| {
                if theme::button(ui, Kind::Primary, Some(ic::EXPORT), "Export").clicked() {
                    start = plan.ok();
                }
            });
            if busy {
                ui.label(theme::secondary("An export is already in progress.", 11.0));
            }
        });

        if let Some(plan) = start {
            ui.memory_mut(|m| m.close_popup());
            let Some(ff) = self.shared.lock().unwrap().ffmpeg.clone() else {
                self.toast("FFmpeg not found".into(), true);
                return;
            };
            let req = discord::Request {
                ff,
                src: PathBuf::from(&v.path),
                range,
                plan,
                target_mb: self.export.target(),
                encoder: ffmpeg::RECORD_ENCODER.into(),
                // "Discord" is a folder name on disk, not UI text.
                out_dir: self.settings.output_dir.join("Discord"),
                name: discord::file_name(&v.display_name()),
            };
            self.export.job = Some((v.uuid.clone(), discord::start(req, self.ctx.clone())));
            self.export.last = None;
        }
    }

    /// Called on every frame (follows the export in progress).
    pub(super) fn export_tick(&mut self) {
        let Some((uuid, job)) = &self.export.job else { return };
        let res = job.result.lock().unwrap().take();
        let Some(res) = res else {
            // Still running: come back soon to refresh the percentage.
            self.ctx.request_repaint_after(Duration::from_millis(250));
            return;
        };
        let uuid = uuid.clone();
        self.export.job = None;
        match res {
            Ok((path, copied)) => {
                // `copied`: the file was also put on the clipboard, ready to paste.
                let msg = if copied {
                    "Copied: paste it into Discord (Ctrl+V)".to_string()
                } else {
                    format!("Export ready: {}", path.display())
                };
                self.toast(msg, false);
                self.export.last = Some((uuid, path));
            }
            // `ffmpeg::STOPPED` is the sentinel error of a cancelled job.
            Err(e) if e == ffmpeg::STOPPED => self.toast("Export cancelled".into(), false),
            Err(e) => self.toast(format!("Discord export failed: {e}"), true),
        }
    }
}

/// Settings: instant clip and slimming (groups added under "Video").
pub(super) fn settings_group(ui: &mut Ui, d: &mut Settings, width: f32) {
    theme::group(ui, "Recording", None, width, |g| {
        let key = if d.hotkey_save_replay.trim().is_empty() { "Shortcut not set".to_string() } else { d.hotkey_save_replay.clone() };
        let sub = format!("{key} during a recording keeps the last few seconds");
        g.row("Instant clip", Some(&sub), |ui| {
            theme::toggle(ui, &mut d.instant_clip);
        });
        if d.instant_clip {
            g.row("Clip length", None, |ui| {
                theme::segmented(ui, &mut d.replay_secs, &[(15, "15 s"), (30, "30 s"), (60, "1 min"), (120, "2 min")]);
            });
        }
    });

    // The footer doubles as a status line: what slimming does, then what it
    // has saved so far.
    let st = slim::status();
    let mut foot = match st.done {
        0 => "Re-encodes non-favorite videos in HEVC, ≈ 2.5× smaller. Never during a game.".to_string(),
        1 => format!("1 video slimmed, {} saved.", util::fmt_size(st.saved)),
        n => format!("{n} videos slimmed, {} saved.", util::fmt_size(st.saved)),
    };
    if st.no_encoder && d.slim_after_days > 0 {
        foot = "No usable HEVC encoder on this PC.".into();
    }
    theme::group(ui, "Slim down old videos", Some(&foot), width, |g| {
        g.row("After", None, |ui| {
            theme::segmented(ui, &mut d.slim_after_days, &[(0, "Never"), (7, "7 d"), (14, "14 d"), (30, "30 d"), (60, "60 d")]);
        });
        if let Some((name, f)) = st.current {
            // Progress is reported in tenths of a percent.
            let sub = format!("{} · {:.0}%", util::truncate(&name, 34), f as f32 / 10.0);
            g.row("In progress", Some(&sub), |ui| {
                ui.add(egui::Spinner::new().size(14.0));
            });
        }
    });
}
