//! Toolkit, "Game flow" tab: the current phase with the actions that fit
//! it (ready check, matchmaking, lobby, champion select, post-game).
//!
//! Ported from League Akari (MIT): `toolkit/in-process/GameflowInProcess.vue`
//! and the status stack of the secondary window's "Activity" view.

use super::{confirm_button, note, post, run};
use crate::i18n::{tr, trf, trk};
use crate::lcu::{self, state, tools};
use crate::theme::{self, Kind};
use eframe::egui::Ui;
use egui_phosphor::regular as ic;
use serde_json::Value;

/// Human-readable gameflow phase, in English (pass it to `tr` to draw it).
pub fn phase_label(phase: &str) -> &'static str {
    match phase {
        "Lobby" => trk("In a lobby"),
        "Matchmaking" => trk("Looking for a match"),
        "CheckedIntoTournament" => trk("Checked into a tournament"),
        "ReadyCheck" => trk("Match found"),
        "ChampSelect" => trk("Champion select"),
        "GameStart" => trk("Game starting"),
        "FailedToLaunch" => trk("Game failed to launch"),
        "InProgress" => trk("In game"),
        "Reconnect" => trk("Reconnect needed"),
        "WaitingForStats" => trk("Waiting for stats"),
        "PreEndOfGame" | "EndOfGame" => trk("Post-game"),
        "TerminatedInError" => trk("Game ended with an error"),
        _ => trk("Idle"),
    }
}

/// `m:ss` of a number of seconds.
pub fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Draws the tab.
pub fn ui(ui: &mut Ui, width: f32) {
    let snap = lcu::snapshot();
    let phase = snap.phase().to_string();
    let queue = snap
        .gameflow()
        .and_then(|g| g.pointer("/gameData/queue/id"))
        .and_then(Value::as_i64)
        .filter(|&q| q > 0)
        .map(lcu::assets::queue)
        .unwrap_or_default();

    theme::group(ui, tr("Status"), None, width, |g| {
        let sub = if queue.is_empty() { None } else { Some(queue.as_str()) };
        g.row(tr(phase_label(&phase)), sub, |ui| {
            if phase == "Reconnect" && theme::button(ui, Kind::Primary, Some(ic::PLUG), tr("Reconnect")).clicked() {
                post(tr("Reconnect"), tr("Reconnecting to the game"), "/lol-gameflow/v1/reconnect");
            }
        });
    });

    // Ready check and matchmaking.
    let ready = snap.get("/lol-matchmaking/v1/ready-check").cloned().unwrap_or(Value::Null);
    let ready_open = state::s(&ready, "state") == "InProgress";
    let answered = state::s(&ready, "playerResponse");
    let search = snap.get("/lol-matchmaking/v1/search").cloned().unwrap_or(Value::Null);
    let searching = phase == "Matchmaking" || state::s(&search, "searchState") == "Searching";
    let in_lobby = snap.lobby().is_some();
    theme::group(ui, tr("Queue"), None, width, |g| {
        let sub = if ready_open {
            match answered {
                "Accepted" => tr("You accepted, waiting for the other players").to_string(),
                "Declined" => tr("You declined").to_string(),
                _ => tr("Waiting for your answer").to_string(),
            }
        } else {
            tr("No match waiting for an answer").to_string()
        };
        g.row(tr("Ready check"), Some(&sub), |ui| {
            ui.add_enabled_ui(ready_open, |ui| {
                if theme::button(ui, Kind::Secondary, Some(ic::X), tr("Decline")).clicked() {
                    post(tr("Decline"), tr("Match declined"), "/lol-matchmaking/v1/ready-check/decline");
                }
                if theme::button(ui, Kind::Primary, Some(ic::CHECK), tr("Accept")).clicked() {
                    post(tr("Accept"), tr("Match accepted"), "/lol-matchmaking/v1/ready-check/accept");
                }
            });
        });
        let sub = if searching {
            let t = search.get("timeInQueue").and_then(Value::as_f64).unwrap_or(0.0);
            let est = search.get("estimatedQueueTime").and_then(Value::as_f64).unwrap_or(0.0);
            trf("In queue for {time} · estimated {estimate}", &[("time", &clock(t)), ("estimate", &clock(est))])
        } else if in_lobby {
            tr("Not searching").to_string()
        } else {
            tr("Join or create a lobby first").to_string()
        };
        g.row(tr("Matchmaking"), Some(&sub), |ui| {
            if searching {
                if theme::button(ui, Kind::Secondary, Some(ic::STOP), tr("Cancel search")).clicked() {
                    run(tr("Cancel search"), tr("Search cancelled"), |api| api.delete("/lol-lobby/v2/lobby/matchmaking/search").map(|_| ()));
                }
            } else {
                ui.add_enabled_ui(in_lobby, |ui| {
                    if theme::button(ui, Kind::Primary, Some(ic::MAGNIFYING_GLASS), tr("Find match")).clicked() {
                        post(tr("Find match"), tr("Searching for a match"), "/lol-lobby/v2/lobby/matchmaking/search");
                    }
                });
            }
        });
    });

    // Lobby and post-game.
    let post_game = matches!(phase.as_str(), "PreEndOfGame" | "EndOfGame" | "WaitingForStats");
    theme::group(ui, tr("Lobby & post-game"), None, width, |g| {
        g.row(tr("Leave the lobby"), Some(if in_lobby { tr("Leaves the current lobby (and the party)") } else { tr("Not in a lobby") }), |ui| {
            ui.add_enabled_ui(in_lobby, |ui| {
                if theme::button(ui, Kind::Secondary, Some(ic::SIGN_OUT), tr("Leave")).clicked() {
                    run(tr("Leave the lobby"), tr("Left the lobby"), |api| api.delete("/lol-lobby/v2/lobby").map(|_| ()));
                }
            });
        });
        g.row(
            tr("Exit the post-game screen"),
            Some(tr("Goes back to the lobby with the same party (\"Play again\"); works when the client's button is stuck")),
            |ui| {
                ui.add_enabled_ui(post_game, |ui| {
                    if theme::button(ui, Kind::Secondary, Some(ic::ARROW_U_UP_LEFT), tr("Play again")).clicked() {
                        post(tr("Play again"), tr("Back to the lobby"), "/lol-lobby/v2/play-again");
                    }
                });
            },
        );
    });

    // Champion select.
    let in_cs = phase == "ChampSelect";
    theme::group(
        ui,
        tr("Champion select"),
        Some(tr("Dodging leaves champion select for everyone: it costs LP in ranked and adds a queue delay, like closing the client.")),
        width,
        |g| {
            g.row(tr("Dodge"), Some(if in_cs { tr("Leave champion select without closing the client") } else { tr("Only in champion select") }), |ui| {
                ui.add_enabled_ui(in_cs, |ui| {
                    if confirm_button(ui, ic::DOOR_OPEN, tr("Dodge"), tr("Confirm dodge")) {
                        run(tr("Dodge"), tr("Left champion select"), tools::dodge);
                    }
                });
            });
            if in_cs {
                g.custom(|ui| note(ui, tr("The Champ select tab has the bench, skins and a summary of your team.")));
            }
        },
    );
    if ready_open || searching {
        // Timers tick between client events.
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn phase_labels_and_clock() {
        assert_eq!(super::phase_label("ChampSelect"), "Champion select");
        assert_eq!(super::phase_label("whatever"), "Idle");
        assert_eq!(super::clock(125.7), "2:05");
        assert_eq!(super::clock(-3.0), "0:00");
    }
}
