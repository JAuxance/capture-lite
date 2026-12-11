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

    /// An export is being encoded.
    pub(super) fn running(&self) -> bool {
        self.job.is_some()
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
        let resp = theme::icon_button(ui, ic::DISCORD_LOGO, open, tr("Export for Discord"));
        if resp.clicked() {
            ui.memory_mut(|m| m.toggle_popup(popup_id));
        }

        // Progress (only one export at a time, whichever video is open).
        if let Some((_, job)) = &self.export.job {
            let job = job.clone();
            if theme::icon_button(ui, ic::X, false, tr("Cancel export")).clicked() {
                job.cancel.store(true, Ordering::Relaxed);
            }
            // The job reports progress in tenths of a percent.
            let f = job.progress.load(Ordering::Relaxed) as f32 / 10.0;
            ui.label(theme::secondary(format!("Discord {f:.0}%"), 12.0));
            ui.add(egui::Spinner::new().size(14.0));
        } else if let Some((_, path)) = self.export.last.clone().filter(|(u, _)| *u == v.uuid) {
            if theme::button(ui, Kind::Secondary, Some(ic::FOLDER_OPEN), tr("Show export"))
                .on_hover_text(tr("Show the Discord export in File Explorer"))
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
            ui.label(theme::bold(tr("Export for Discord"), 13.0));
            let what = if range.is_some() { tr("Selection") } else { tr("Whole video") };
            ui.label(theme::secondary(format!("{what} · {}", fmt_secs(duration)), 12.0));
            ui.add_space(6.0);
            let mut mb = if *target == 20 { 20 } else { 10 };
            ui.horizontal(|ui| {
                ui.label(theme::text(tr("Max size"), 12.5));
                if theme::segmented(ui, &mut mb, &[(10, "10 MB"), (20, "20 MB")]) {
                    *target = mb;
                }
            });
            ui.label(theme::secondary(tr("10 MB works everywhere without Nitro."), 11.0));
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
                    ui.label(RichText::new(trf("Too long for Discord: trim a clip shorter than {n} s.", &[("n", &n)])).size(12.0).color(c.red));
                }
            }
            ui.add_space(8.0);
            ui.add_enabled_ui(plan.is_ok() && !busy, |ui| {
                if theme::button(ui, Kind::Primary, Some(ic::EXPORT), tr("Export")).clicked() {
                    start = plan.ok();
                }
            });
            if busy {
                ui.label(theme::secondary(tr("An export is already in progress."), 11.0));
            }
        });

        if let Some(plan) = start {
            ui.memory_mut(|m| m.close_popup());
            let Some(ff) = self.shared.lock().unwrap().ffmpeg.clone() else {
                self.toast(tr("FFmpeg not found").into(), true);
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
                    tr("Copied: paste it into Discord (Ctrl+V)").to_string()
                } else {
                    trf("Export ready: {path}", &[("path", &path.display())])
                };
                self.toast(msg, false);
                self.export.last = Some((uuid, path));
            }
            // `ffmpeg::STOPPED` is the sentinel error of a cancelled job.
            Err(e) if e == ffmpeg::STOPPED => self.toast(tr("Export cancelled").into(), false),
            Err(e) => self.toast(trf("Discord export failed: {e}", &[("e", &e)]), true),
        }
    }
}

/// Settings, "Recording" tab: manual recording and instant clip, each with
/// its shortcut. `capturing` is the hotkey row waiting for a key press.
pub(super) fn recording_groups(ui: &mut Ui, d: &mut Settings, width: f32, capturing: &mut Option<usize>) {
    theme::group(ui, tr("Manual recording"), None, width, |g| {
        hotkey_row(g, tr("Start / stop recording"), Some(tr("Same as the Record button of the library")), HOTKEY_RECORD, &d.hotkey_toggle_record, capturing);
    });
    theme::group(ui, tr("Instant clip"), None, width, |g| {
        g.row(tr("Keep the last seconds"), Some(tr("During a recording, the shortcut saves the last few seconds as a clip")), |ui| {
            theme::toggle(ui, &mut d.instant_clip);
        });
        if d.instant_clip {
            hotkey_row(g, tr("Shortcut"), None, HOTKEY_CLIP, &d.hotkey_save_replay, capturing);
            g.row(tr("Clip length"), None, |ui| {
                theme::segmented(ui, &mut d.replay_secs, &[(15, "15 s"), (30, "30 s"), (60, "1 min"), (120, "2 min")]);
            });
        }
    });
}

/// Settings, "Library & storage" tab: slimming of old videos.
pub(super) fn slim_group(ui: &mut Ui, d: &mut Settings, width: f32) {
    // The footer doubles as a status line: what slimming does, then what it
    // has saved so far.
    let st = slim::status();
    let mut foot = match st.done {
        0 => tr("Re-encodes non-favorite videos in HEVC, ≈ 2.5× smaller. Never during a game.").to_string(),
        1 => trf("1 video slimmed, {size} saved.", &[("size", &util::fmt_size(st.saved))]),
        n => trf("{n} videos slimmed, {size} saved.", &[("n", &n), ("size", &util::fmt_size(st.saved))]),
    };
    if st.no_encoder && d.slim_after_days > 0 {
        foot = tr("No usable HEVC encoder on this PC.").into();
    }
    theme::group(ui, tr("Slim down old videos"), Some(&foot), width, |g| {
        g.row(tr("After"), None, |ui| {
            // "d" (days) is "j" in French.
            theme::segmented(ui, &mut d.slim_after_days, &[(0, tr("Never")), (7, tr("7 d")), (14, tr("14 d")), (30, tr("30 d")), (60, tr("60 d"))]);
        });
        if let Some((name, f)) = st.current {
            // Progress is reported in tenths of a percent.
            let sub = format!("{} · {:.0}%", util::truncate(&name, 34), f as f32 / 10.0);
            g.row(tr("In progress"), Some(&sub), |ui| {
                ui.add(egui::Spinner::new().size(14.0));
            });
        }
    });
}
