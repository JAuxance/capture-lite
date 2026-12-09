//! Ongoing game settings, drawn in the "League client" tab of the app
//! settings: the analysis settings, the tags shown on the player cards,
//! and the tagged players database (count, JSON export and import).

use crate::lcu::ongoing::{ChampionUsage, OrderBy, TagPreference, TagToggles};
use crate::lcu::{self, players};
use crate::theme::{self, Kind};
use eframe::egui::{self, Ui};
use egui_phosphor::regular as ic;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Number value next to a slider (right-to-left row: value first).
fn number_slider(ui: &mut Ui, value: &mut u32, range: std::ops::RangeInclusive<u32>, suffix: &str) {
    ui.label(theme::secondary(format!("{value}{suffix}"), 12.5));
    theme::slider(ui, value, range, false);
}

/// Draws the three cards; edits `cfg`, which the caller saves.
pub(super) fn ui(ui: &mut Ui, width: f32, cfg: &mut lcu::config::Config) {
    let o = &mut cfg.ongoing;
    theme::group(
        ui,
        "Ongoing game",
        Some("Histories come from the match history source chosen above. Queue filters need the Riot servers; the client always loads every game."),
        width,
        |g| {
            g.row("Analyse the players", Some("From champion select to the end of the game: ranks, recent games, stats and premades"), |ui| {
                theme::toggle(ui, &mut o.enabled);
            });
            g.row("Open the page automatically", Some("Switch to Ongoing game when a champion select or a game starts"), |ui| {
                theme::toggle(ui, &mut o.auto_open);
            });
            g.row("Analyse the lobby", Some("Also show the lobby members before the queue starts"), |ui| {
                theme::toggle(ui, &mut o.query_in_lobby);
            });
            g.row("Games per player", Some("Recent games loaded for each player"), |ui| {
                number_slider(ui, &mut o.history_count, 2..=200, "");
            });
            // The timelines are taken from the loaded games.
            o.details_count = o.details_count.min(o.history_count);
            let max_details = o.history_count;
            g.row("Detailed games", Some("Latest games whose timeline is loaded: early deaths and jungle pathing. 0 turns them off"), |ui| {
                number_slider(ui, &mut o.details_count, 0..=max_details, "");
            });
            g.row("Concurrent requests", Some("Requests sent at once, per queue. Lower it if the client struggles"), |ui| {
                number_slider(ui, &mut o.concurrency, 1..=10, "");
            });
            g.row("Games analysed", Some("Default queue filter of the histories (Riot servers only)"), |ui| {
                theme::segmented(ui, &mut o.tag_preference, &[(TagPreference::Current, "Current queue"), (TagPreference::All, "All queues")]);
            });
            g.row("Premade detection", Some("Games played together, in the loaded histories, before two players count as a premade"), |ui| {
                number_slider(ui, &mut o.premade_threshold, 2..=20, " games");
            });
            g.row("Player order", None, |ui| {
                egui::ComboBox::from_id_salt("ongoing-settings-order").selected_text(o.order_by.label()).width(150.0).show_ui(ui, |ui| {
                    for (v, label) in OrderBy::ALL {
                        ui.selectable_value(&mut o.order_by, v, label);
                    }
                });
            });
            g.row("Champion strip", Some("Champions shown on each card"), |ui| {
                theme::segmented(
                    ui,
                    &mut o.champion_usage,
                    &[(ChampionUsage::None, "None"), (ChampionUsage::Recent, "Recent"), (ChampionUsage::Mastery, "Mastery")],
                );
            });
            g.row("Match row border", Some("Outline the rows of the match lists"), |ui| {
                theme::toggle(ui, &mut o.history_item_border);
            });
            g.row("Jungle pathing", Some("Lane preference and early ganks of the junglers"), |ui| {
                theme::toggle(ui, &mut o.show_jungle_pathing);
            });
            g.row("Jungle pathing for everyone", Some("Also for players who are not jungling now"), |ui| {
                theme::toggle(ui, &mut o.jungle_pathing_for_all);
            });
        },
    );
    tag_toggles(ui, width, &mut o.tags);
    tagged_players(ui, width);
}

/// Tag toggles in two columns.
fn tag_toggles(ui: &mut Ui, width: f32, t: &mut TagToggles) {
    let rows: [(&str, &mut bool); 21] = [
        ("Self", &mut t.self_tag),
        ("Tagged", &mut t.tagged),
        ("Premade team", &mut t.premade),
        ("High win rate", &mut t.win_rate_team),
        ("Met before", &mut t.met),
        ("Private profile", &mut t.privacy),
        ("Winning streak", &mut t.winning_streak),
        ("Losing streak", &mut t.losing_streak),
        ("Outstanding performance", &mut t.great_performance),
        ("Flash on both keys", &mut t.suspicious_flash),
        ("Easy to gank", &mut t.easy_gank),
        ("Solo kills", &mut t.solo_kills),
        ("Kill share vs damage", &mut t.kill_damage_efficiency),
        ("Team damage share", &mut t.team_damage),
        ("Team damage taken share", &mut t.team_damage_taken),
        ("Team gold share", &mut t.team_gold),
        ("CS per minute", &mut t.cs_per_minute),
        ("Damage per gold", &mut t.damage_gold_efficiency),
        ("Enemy missing pings", &mut t.enemy_missing_pings),
        ("Vision score", &mut t.vision_score),
        ("Score", &mut t.score),
    ];
    theme::group(ui, "Player card tags", Some("Tags shown under the stats of each player card."), width, |g| {
        g.custom(|ui| {
            let col = (ui.available_width() - 24.0) / 2.0;
            egui::Grid::new("ongoing-tag-toggles").num_columns(4).spacing(egui::vec2(12.0, 10.0)).show(ui, |ui| {
                let mut i = 0;
                for (label, value) in rows {
                    ui.allocate_ui_with_layout(egui::vec2(col - 60.0, 24.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.set_width(col - 60.0);
                        ui.label(theme::text(label, 13.5));
                    });
                    theme::toggle(ui, value);
                    i += 1;
                    if i % 2 == 0 {
                        ui.end_row();
                    }
                }
            });
        });
    });
}

/// Cached count of tagged players (refreshed every few seconds).
static COUNT: Mutex<Option<(Instant, Result<usize, String>)>> = Mutex::new(None);

/// Number of tagged players, from the cache.
fn tagged_count() -> Result<usize, String> {
    let mut g = COUNT.lock().unwrap_or_else(|e| e.into_inner());
    if g.as_ref().is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(3)) {
        let n = players::with(|s| s.tagged_players(1, 1, None)).map(|p| p.total);
        *g = Some((Instant::now(), n));
    }
    g.as_ref().map(|(_, n)| n.clone()).unwrap_or(Ok(0))
}

/// Forgets the cached count (after an import).
fn invalidate_count() {
    *COUNT.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Tagged players card: count, export and import.
fn tagged_players(ui: &mut Ui, width: f32) {
    theme::group(
        ui,
        "Tagged players",
        Some("Tags stay on this computer. Files exported by League Akari can be imported too."),
        width,
        |g| {
            let sub = match tagged_count() {
                Ok(0) => "No player tagged yet".to_string(),
                Ok(1) => "1 player tagged".to_string(),
                Ok(n) => format!("{n} players tagged"),
                Err(e) => format!("Database unavailable: {e}"),
            };
            g.row("Your notes on players", Some(&sub), |ui| {
                if theme::button(ui, Kind::Secondary, Some(ic::DOWNLOAD_SIMPLE), "Import").clicked() {
                    import();
                }
                if theme::button(ui, Kind::Secondary, Some(ic::UPLOAD_SIMPLE), "Export").clicked() {
                    export();
                }
            });
        },
    );
}

/// Exports every tag to a JSON file chosen by the user.
fn export() {
    let Some(path) = rfd::FileDialog::new().set_file_name(players::EXPORT_FILE_NAME).add_filter("JSON", &["json"]).save_file() else {
        return;
    };
    match players::with(|s| s.export_json()).and_then(|text| std::fs::write(&path, text).map_err(|e| e.to_string())) {
        Ok(()) => lcu::toast(false, "Tagged players exported"),
        Err(e) => lcu::toast(true, format!("Export failed: {e}")),
    }
}

/// Imports tags from a JSON file chosen by the user.
fn import() {
    let Some(path) = rfd::FileDialog::new().add_filter("JSON", &["json"]).pick_file() else {
        return;
    };
    let r = std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|text| players::with(|s| s.import_json(&text, players::now_ms())));
    invalidate_count();
    match r {
        Ok(n) => {
            lcu::toast(false, format!("{n} tagged players imported"));
            // Cards of the current game pick up the new tags.
            let v = lcu::ongoing::view();
            for puuid in v.players.keys() {
                lcu::ongoing::reload_saved(puuid);
            }
        }
        Err(e) => lcu::toast(true, format!("Import failed: {e}")),
    }
}
