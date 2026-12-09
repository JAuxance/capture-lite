//! Game flow tab of the Automation page: accept, honor, play again,
//! reconnect, matchmaking, party leader, invitations and the ARAM side
//! message. Settings only; the work runs on the `lcu` thread
//! ([`crate::lcu::gameflow`]), whose live status is shown here.
//!
//! Ported from League Akari (MIT), `AutoGameflow.vue`.

use crate::i18n::{tr, trf, trk};
use crate::lcu::config::Config;
use crate::lcu::gameflow::{self, HonorStrategy, InviteAction, MmStatus, Rematch, INVITE_TYPES};
use crate::lcu::{self, Conn};
use crate::theme::{self, Kind};
use eframe::egui::{self, Ui};
use egui_phosphor::regular as ic;
use std::time::{Duration, Instant};

/// Whole seconds left until `at` (rounded up, so "0 s" is never shown early).
fn secs_left(at: Instant) -> u64 {
    at.saturating_duration_since(Instant::now()).as_secs_f32().ceil() as u64
}

/// Combo box over `(value, label)` options; labels are `trk` keys.
fn combo<T: PartialEq + Copy>(ui: &mut Ui, id: &str, value: &mut T, options: &[(T, &str)], width: f32) {
    let shown = options.iter().find(|o| o.0 == *value).map(|o| tr(o.1)).unwrap_or("");
    egui::ComboBox::from_id_salt(id).selected_text(shown).width(width).show_ui(ui, |ui| {
        for (v, label) in options {
            ui.selectable_value(value, *v, tr(label));
        }
    });
}

/// Seconds value next to a slider (right-to-left row: value first).
fn seconds_slider(ui: &mut Ui, value: &mut u32, range: std::ops::RangeInclusive<u32>) {
    ui.label(theme::secondary(format!("{value} s"), 12.5));
    theme::slider(ui, value, range, false);
}

/// Draws the tab; edits `cfg`, which the page saves.
pub fn ui(ui: &mut Ui, width: f32, cfg: &mut Config) {
    let connected = lcu::shared().conn == Conn::Connected;
    let status = if connected { gameflow::status() } else { gameflow::Status::default() };
    // Keep countdowns moving while a timer runs.
    if status.accept_at.is_some() || status.search_at.is_some() || status.reconnect_at.is_some() || status.play_again_at.is_some() {
        ui.ctx().request_repaint_after(Duration::from_millis(250));
    }
    let g_cfg = &mut cfg.gameflow;

    theme::group(ui, tr("Match found"), None, width, |g| {
        g.row(tr("Accept automatically"), Some(tr("Accepts the match as soon as players are found")), |ui| {
            theme::toggle(ui, &mut g_cfg.auto_accept);
        });
        if g_cfg.auto_accept {
            g.row(tr("Delay"), Some(tr("Time left to decline by hand")), |ui| {
                seconds_slider(ui, &mut g_cfg.accept_delay_s, 0..=10);
            });
        }
        if let Some(at) = status.accept_at {
            g.row(&trf("Accepting in {n} s", &[("n", &secs_left(at))]), None, |ui| {
                if theme::button(ui, Kind::Secondary, Some(ic::X), tr("Cancel")).clicked() {
                    gameflow::cancel_auto_accept();
                }
            });
        }
    });

    theme::group(ui, tr("End of game"), None, width, |g| {
        g.row(tr("Honor automatically"), Some(tr("Hands out the honor votes when the vote screen opens")), |ui| {
            theme::toggle(ui, &mut g_cfg.auto_honor);
        });
        if g_cfg.auto_honor {
            g.row(tr("Who to honor"), Some(tr("Players are picked at random within each group")), |ui| {
                combo(ui, "honor_strategy", &mut g_cfg.honor_strategy, &HonorStrategy::ALL, 230.0);
            });
        }
        g.row(tr("Play again"), Some(tr("Goes back to the lobby after the game. Turn on auto honor too, or the vote screen holds it up.")), |ui| {
            theme::toggle(ui, &mut g_cfg.play_again);
        });
        g.row(tr("Reconnect||setting"), Some(tr("Rejoins the game after 10 s when the client offers to reconnect")), |ui| {
            theme::toggle(ui, &mut g_cfg.auto_reconnect);
        });
        if let Some(at) = status.play_again_at {
            g.row(&trf("Back to the lobby in {n} s", &[("n", &secs_left(at))]), None, |_| {});
        }
        if let Some(at) = status.reconnect_at {
            g.row(&trf("Reconnecting in {n} s", &[("n", &secs_left(at))]), None, |_| {});
        }
    });

    theme::group(
        ui,
        tr("Matchmaking"),
        Some(tr("A countdown is posted in the lobby chat (only you see it). Stopping a long search makes it start again, like a re-queue.")),
        width,
        |g| {
            g.row(tr("Start the queue automatically"), Some(tr("When you lead the party and the lobby can queue")), |ui| {
                theme::toggle(ui, &mut g_cfg.auto_matchmaking);
            });
            if !g_cfg.auto_matchmaking {
                return;
            }
            g.row(tr("Countdown"), None, |ui| {
                seconds_slider(ui, &mut g_cfg.matchmaking_delay_s, 0..=30);
            });
            g.row(tr("Minimum party size"), None, |ui| {
                ui.label(theme::secondary(g_cfg.min_members.to_string(), 12.5));
                theme::slider(ui, &mut g_cfg.min_members, 1..=8, false);
            });
            g.row(tr("Wait for invitees"), Some(tr("Does not start while invitations are pending")), |ui| {
                theme::toggle(ui, &mut g_cfg.wait_for_invitees);
            });
            g.row(tr("Stop a long search"), None, |ui| {
                combo(ui, "rematch", &mut g_cfg.rematch, &Rematch::ALL, 200.0);
            });
            if g_cfg.rematch == Rematch::FixedDuration {
                g.row(tr("Search for at most"), None, |ui| {
                    ui.label(theme::secondary(format!("{} s", g_cfg.rematch_after_s.max(30)), 12.5));
                    theme::slider(ui, &mut g_cfg.rematch_after_s, 30..=600, true);
                });
            }
            if connected {
                let (title, sub) = match (status.search_at, status.activity) {
                    (Some(at), _) => (trf("Queue starts in {n} s", &[("n", &secs_left(at))]), None),
                    (None, Some(a)) => (tr("Status").to_string(), Some(tr(a.label()))),
                    (None, None) => (tr("Status").to_string(), Some(tr(MmStatus::Unavailable.label()))),
                };
                g.row(&title, sub, |ui| {
                    if status.search_at.is_some() && theme::button(ui, Kind::Secondary, Some(ic::X), tr("Cancel")).clicked() {
                        gameflow::cancel_matchmaking();
                    }
                });
            }
        },
    );

    theme::group(ui, tr("Lobby"), None, width, |g| {
        g.row(tr("Pass the party leadership"), Some(tr("When you become leader, promotes another member (ready ones first)")), |ui| {
            theme::toggle(ui, &mut g_cfg.skip_leader);
        });
        g.row(tr("ARAM side message"), Some(tr("Tells in champion select whether your team plays blue (bottom left) or red (top right)")), |ui| {
            theme::toggle(ui, &mut g_cfg.aram_side);
        });
        if g_cfg.aram_side {
            g.row(tr("Visible to the team"), Some(tr("Otherwise only you see it")), |ui| {
                theme::toggle(ui, &mut g_cfg.aram_side_visible);
            });
        }
    });

    theme::group(
        ui,
        tr("Invitations"),
        Some(tr("Queues without a rule follow \"Any other queue\"; with no rule at all, invitations are left to you.")),
        width,
        |g| {
            g.row(tr("Answer invitations"), Some(tr("Accepts or declines lobby invitations by queue")), |ui| {
                theme::toggle(ui, &mut g_cfg.auto_invitations);
            });
            if !g_cfg.auto_invitations {
                return;
            }
            g.row(tr("Decline when Away"), Some(tr("Declines every invitation while your chat status is Away")), |ui| {
                theme::toggle(ui, &mut g_cfg.decline_when_away);
            });
            g.custom(|ui| strategies_editor(ui, &mut g_cfg.invitation_strategies));
        },
    );
}

/// Rule list: queue type → accept / decline / ignore, plus an "Add" menu.
fn strategies_editor(ui: &mut Ui, map: &mut std::collections::BTreeMap<String, InviteAction>) {
    const ACTIONS: [(InviteAction, &str); 3] = [(InviteAction::Accept, trk("Accept")), (InviteAction::Decline, trk("Decline")), (InviteAction::Ignore, trk("Ignore"))];
    let actions = ACTIONS.map(|(a, label)| (a, tr(label)));
    let mut remove = None;
    // Default rule first, then the queues in the UI's order.
    let mut keys: Vec<String> = map.keys().cloned().collect();
    keys.sort_by_key(|k| INVITE_TYPES.iter().position(|t| t.0 == k).unwrap_or(usize::MAX));
    if keys.is_empty() {
        ui.label(theme::secondary(tr("No rule yet"), 12.5));
        ui.add_space(8.0);
    }
    for key in keys {
        // A distinct id per row: the segmented controls share their labels.
        ui.push_id(&key, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(36.0);
                ui.label(theme::text(tr(gameflow::invite_type_label(&key)), 13.5));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::icon_button(ui, ic::TRASH, false, tr("Remove")).clicked() {
                        remove = Some(key.clone());
                    }
                    if let Some(action) = map.get_mut(&key) {
                        theme::segmented(ui, action, &actions);
                    }
                });
            });
        });
    }
    if let Some(k) = remove {
        map.remove(&k);
    }
    let missing: Vec<(&str, &str)> = INVITE_TYPES.iter().copied().filter(|(k, _)| !map.contains_key(*k)).collect();
    if !missing.is_empty() {
        ui.add_space(6.0);
        let mut added: Option<&str> = None;
        egui::ComboBox::from_id_salt("invite_add").selected_text(format!("{} {}", ic::PLUS, tr("Add a queue"))).width(200.0).show_ui(ui, |ui| {
            for (k, label) in &missing {
                if ui.selectable_label(false, tr(label)).clicked() {
                    added = Some(k);
                }
            }
        });
        if let Some(k) = added {
            // A new rule starts as "ignore", like in Akari.
            map.insert(k.to_string(), InviteAction::Ignore);
        }
    }
}
