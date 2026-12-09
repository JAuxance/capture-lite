//! Champion select tab: auto pick (with pick intent), auto ban, bench swaps
//! and trade answers, configured per group of game modes.
//!
//! Ported from League Akari (MIT), `AutoSelectEditor.vue` and
//! `OrderedChampionList.vue`. The automation itself runs on the `lcu` thread
//! ([`crate::lcu::select`]); this tab edits its settings and shows what it is
//! about to do during a champion select.

use super::widgets::asset_image;
use crate::i18n::{tr, trf};
use crate::lcu::config::Config;
use crate::lcu::select::computed::{ChampStatus, Expected, BRAVERY, NONE_CHAMPION};
use crate::lcu::select::groups::{self, Group};
use crate::lcu::select::{self, BanConfig, PickConfig, Status, Strategy};
use crate::lcu::{self, assets};
use crate::theme::{self, p, Kind};
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Id, Rect, Rounding, Sense, Stroke, Ui};
use egui_phosphor::regular as ic;
use std::time::{Duration, Instant};

/// Size of a champion icon in the lists.
const ICON: f32 = 42.0;
/// Size of a champion icon in the picker.
const PICK_ICON: f32 = 38.0;

/// UI state of the tab.
#[derive(Default)]
pub struct State {
    /// Group being edited (empty: not chosen yet, the active or first group).
    pub group: String,
    /// Group the automation used at the last frame: the editor follows it
    /// when it changes (entering a champion select shows its settings).
    pub last_active: Option<&'static str>,
    /// Search text of the champion picker.
    pub search: String,
}

/// Draws the tab; edits `cfg`, which the page saves.
pub fn ui(ui: &mut Ui, width: f32, cfg: &mut Config, st: &mut State) {
    let status = select::status();
    if status.group != st.last_active {
        if let Some(g) = status.group {
            st.group = g.to_string();
        }
        st.last_active = status.group;
    }
    let group = groups::by_id(&st.group).unwrap_or(&groups::GROUPS[0]);
    st.group = group.id.to_string();

    if status.in_champ_select && lcu::shared().conn == lcu::Conn::Connected {
        live_card(ui, width, &status);
    }
    group_selector(ui, width, st, status.group);

    // Edit copies and store them only when changed, so that looking at a
    // group does not write its defaults to `client.json`.
    let mut pick = cfg.select.pick_of(group.id);
    let mut ban = cfg.select.ban_of(group.id);
    // Statuses are shown only for the lists the automation uses right now.
    let live = status.in_champ_select && status.group == Some(group.id);
    pick_card(ui, width, group, &mut pick, live.then_some(&status), &mut st.search);
    bench_card(ui, width, &mut pick);
    ban_card(ui, width, group, &mut ban, live.then_some(&status), &mut st.search);
    if pick != cfg.select.pick_of(group.id) {
        cfg.select.pick.insert(group.id.to_string(), pick);
    }
    if ban != cfg.select.ban_of(group.id) {
        cfg.select.ban.insert(group.id.to_string(), ban);
    }
}

/// UI name of a list entry: champion name, or "None" / "Bravery" translated.
fn entry_name(id: i64) -> String {
    match id {
        NONE_CHAMPION => tr("None").to_string(),
        BRAVERY => tr("Bravery").to_string(),
        _ => select::champion_name(id),
    }
}

/// "Current champion select" card: active group, planned actions, pause.
fn live_card(ui: &mut Ui, width: f32, status: &Status) {
    let c = p();
    theme::group(ui, tr("Current champion select"), None, width, |g| {
        let name = status.group.and_then(groups::by_id).map(|g| tr(g.name));
        g.row(
            tr("Active mode"),
            Some(if name.is_some() { tr("Settings used in this champion select.") } else { tr("Auto-select does not apply to this game mode.") }),
            |ui| {
                theme::pill(ui, name.unwrap_or(tr("None")), if name.is_some() { c.accent } else { c.text3 });
            },
        );
        if status.temporarily_disabled {
            g.row(tr("Temporarily disabled"), Some(tr("The automation is paused in this champion select only.")), |ui| {
                if theme::button(ui, Kind::Primary, Some(ic::PLAY), tr("Re-enable")).clicked() {
                    select::set_temporarily_disabled(false);
                }
            });
        } else {
            g.row(tr("Pause automation"), Some(tr("Only for this champion select; it resumes in the next one.")), |ui| {
                if theme::button(ui, Kind::Secondary, Some(ic::PAUSE), tr("Pause")).clicked() {
                    select::set_temporarily_disabled(true);
                }
            });
        }
        if name.is_some() && !status.temporarily_disabled {
            g.custom(|ui| {
                if status.pending.is_empty() {
                    ui.label(theme::secondary(tr("Nothing planned right now."), 12.5));
                    return;
                }
                let now = Instant::now();
                for pd in &status.pending {
                    let left = pd.fire_at.saturating_duration_since(now).as_secs_f32();
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        entry_icon(ui, pd.champion, 26.0, 6.0);
                        let text = trf(pd.kind.sentence(), &[("champion", &entry_name(pd.champion)), ("s", &format!("{left:.1}"))]);
                        ui.label(theme::text(text, 13.5).color(c.text));
                    });
                    ui.add_space(4.0);
                }
                // Count down smoothly.
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            });
        }
    });
}

/// Row of group chips; the live group has a green dot.
fn group_selector(ui: &mut Ui, width: f32, st: &mut State, active: Option<&str>) {
    let c = p();
    theme::group(ui, tr("Game mode"), Some(tr("Each game mode has its own pick and ban settings. A green dot marks the mode of the current champion select.")), width, |g| {
        g.custom(|ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for grp in groups::GROUPS {
                    let selected = st.group == grp.id;
                    let font = FontId::new(13.0, if selected { theme::bold_family() } else { egui::FontFamily::Proportional });
                    let galley = ui.painter().layout_no_wrap(tr(grp.name).to_string(), font, c.text);
                    let live = active == Some(grp.id);
                    let w = galley.size().x + 24.0 + if live { 12.0 } else { 0.0 };
                    let (rect, resp) = ui.allocate_exact_size(vec2(w, 30.0), Sense::click());
                    let hov = theme::anim::flag(ui.ctx(), resp.id.with("hov"), resp.hovered() && !selected, theme::anim::FAST);
                    let on = theme::anim::flag(ui.ctx(), resp.id.with("on"), selected, theme::anim::BASE);
                    let fill = theme::lerp_color(theme::lerp_color(c.control, c.control_hi, hov), c.segment_on, on);
                    ui.painter().rect_filled(rect, Rounding::same(8.0), fill);
                    if on > 0.0 {
                        ui.painter().rect_stroke(rect, Rounding::same(8.0), Stroke::new(1.0_f32, c.accent.gamma_multiply(0.55 * on)));
                    }
                    let mut x = rect.left() + 12.0;
                    if live {
                        ui.painter().circle_filled(pos2(x + 3.0, rect.center().y), 3.5, c.green);
                        x += 12.0;
                    }
                    let col = theme::lerp_color(c.text2, c.accent, on);
                    ui.painter().galley(pos2(x, rect.center().y - galley.size().y / 2.0), galley, col);
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        st.group = grp.id.to_string();
                    }
                }
            });
        });
    });
}

/// Title of a position's list.
fn list_title(group: &Group, position: &str) -> String {
    if group.positions.len() == 1 {
        tr("Expected champions").into()
    } else {
        trf("When assigned to {position}", &[("position", &tr(groups::position_label(position)))])
    }
}

/// Statuses of a list when it is the one in use (same position).
fn live_statuses<'a>(status: Option<&'a Status>, position: &str, picks: bool) -> Option<&'a [Expected]> {
    let s = status?;
    (s.position == position).then(|| if picks { s.expected_picks.as_slice() } else { s.expected_bans.as_slice() })
}

/// Delay row: slider with its value.
fn delay_row(g: &mut theme::Group, value: &mut f32) {
    g.row(tr("Delay"), Some(tr("Seconds to wait before showing or locking the champion.")), |ui| {
        ui.label(theme::secondary(format!("{value:.1} s"), 12.5));
        theme::slider(ui, value, 0.0..=30.0, false);
    });
}

/// "Auto pick" card.
fn pick_card(ui: &mut Ui, width: f32, group: &Group, pick: &mut PickConfig, status: Option<&Status>, search: &mut String) {
    let footer = tr("Champions are tried in order: the first available one is picked. Drag icons to reorder, right-click for more.");
    theme::group(ui, tr("Auto pick"), Some(footer), width, |g| {
        g.row(tr("Enable"), Some(tr("Pick a champion of your list on your turn.")), |ui| {
            theme::toggle(ui, &mut pick.enabled);
        });
        for &pos in group.positions {
            let list = pick.champions.entry(pos.to_string()).or_default();
            let statuses = live_statuses(status, pos, true);
            g.custom(|ui| {
                ui.label(theme::bold(list_title(group, pos), 14.0));
                ui.add_space(8.0);
                let specials: Vec<i64> = group.additional_picks.iter().copied().filter(|c| !group.excluded_picks.contains(c)).collect();
                champ_list(ui, Id::new(("auto-pick", group.id, pos)), list, &specials, statuses, search);
            });
        }
        // Do not keep empty position lists in the settings file.
        pick.champions.retain(|_, l| !l.is_empty());
        g.row(tr("Show intent"), Some(tr("Show the target champion before the pick.")), |ui| {
            theme::toggle(ui, &mut pick.show_intent);
        });
        g.row(tr("Ignore intent"), Some(tr("Also pick champions that teammates are hovering.")), |ui| {
            theme::toggle(ui, &mut pick.ignore_intent);
        });
        g.row(tr("Lock strategy"), None, |ui| {
            theme::segmented(ui, &mut pick.strategy, &strategies());
        });
        delay_row(g, &mut pick.delay_seconds);
    });
}

/// "Bench modes" card (ARAM-like modes, URF...).
fn bench_card(ui: &mut Ui, width: f32, pick: &mut PickConfig) {
    theme::group(ui, tr("Bench modes"), Some(tr("For modes that have a bench, such as ARAM or URF. Uses the auto pick list above.")), width, |g| {
        g.row(
            tr("Minimum time on the bench"),
            Some(tr("Only take a champion once it has been on the bench for at least this long.")),
            |ui| {
                ui.label(theme::secondary(format!("{:.1} s", pick.bench_swap_delay_seconds), 12.5));
                theme::slider(ui, &mut pick.bench_swap_delay_seconds, 0.0..=15.0, false);
            },
        );
        g.row(
            tr("Select first available champion"),
            Some(tr("When a champion higher in the list than yours is on the bench, take it.")),
            |ui| {
                theme::toggle(ui, &mut pick.bench_select_first_available);
            },
        );
        g.row(
            tr("Handle swap requests"),
            Some(tr("Accept a swap request when it brings a better champion of your list, decline it otherwise.")),
            |ui| {
                theme::toggle(ui, &mut pick.bench_handle_trade);
            },
        );
    });
}

/// "Auto ban" card.
fn ban_card(ui: &mut Ui, width: f32, group: &Group, ban: &mut BanConfig, status: Option<&Status>, search: &mut String) {
    let footer = if group.positions.len() > 1 {
        tr("The list of your position is tried first, then the champions of the other lists. \"None\" bans nothing, when the queue allows it.")
    } else {
        tr("\"None\" bans nothing, when the queue allows it.")
    };
    theme::group(ui, tr("Auto ban"), Some(footer), width, |g| {
        g.row(tr("Enable"), Some(tr("Ban a champion of your list on your turn.")), |ui| {
            theme::toggle(ui, &mut ban.enabled);
        });
        for &pos in group.positions {
            let list = ban.champions.entry(pos.to_string()).or_default();
            let statuses = live_statuses(status, pos, false);
            g.custom(|ui| {
                ui.label(theme::bold(list_title(group, pos), 14.0));
                ui.add_space(8.0);
                champ_list(ui, Id::new(("auto-ban", group.id, pos)), list, &[NONE_CHAMPION], statuses, search);
            });
        }
        ban.champions.retain(|_, l| !l.is_empty());
        g.row(tr("Lock strategy"), None, |ui| {
            theme::segmented(ui, &mut ban.strategy, &strategies());
        });
        delay_row(g, &mut ban.delay_seconds);
    });
}

/// Lock strategies with translated labels.
fn strategies() -> [(Strategy, &'static str); 3] {
    Strategy::ALL.map(|(s, label)| (s, tr(label)))
}

/// Drag payload of a list entry.
struct Drag {
    /// List it comes from (no drops across lists).
    list: Id,
    /// Index in that list.
    index: usize,
}

/// Change to apply to a list after drawing it.
enum Op {
    Remove(usize),
    Move(usize, usize),
}

/// Image of a list entry: champion icon, or a glyph for "None" / "Bravery".
fn entry_icon(ui: &mut Ui, id: i64, size: f32, rounding: f32) -> egui::Response {
    let c = p();
    let glyph = match id {
        NONE_CHAMPION => Some(ic::PROHIBIT),
        BRAVERY => Some(ic::DICE_FIVE),
        _ => None,
    };
    match glyph {
        Some(gl) => {
            let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
            ui.painter().rect_filled(rect, rounding, c.control_hi);
            ui.painter().text(rect.center(), Align2::CENTER_CENTER, gl, FontId::proportional(size * 0.5), c.text2);
            resp
        }
        None => asset_image(ui, &assets::champion_icon(id), size, rounding),
    }
}

/// Ordered champion list: icons in priority order, drag to reorder, × to
/// remove, right-click menu, "+" opens the champion picker. `specials` are
/// extra entries offered first in the picker (`-1` None, `-3` Bravery).
/// `statuses` (live champion select) dims the entries that cannot be used.
fn champ_list(ui: &mut Ui, id: Id, list: &mut Vec<i64>, specials: &[i64], statuses: Option<&[Expected]>, search: &mut String) {
    let c = p();
    let mut op: Option<Op> = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        for (k, &champ) in list.iter().enumerate() {
            let item = id.with(("item", k));
            let resp = ui.dnd_drag_source(item, Drag { list: id, index: k }, |ui| entry_icon(ui, champ, ICON, 8.0)).response;
            let rect = resp.rect;
            let painter = ui.painter();
            // The dragged icon follows the pointer on its own layer: no
            // overlays at its old place.
            let dragged = ui.ctx().is_being_dragged(item);
            // Priority number.
            if !dragged {
                let num = Rect::from_min_size(pos2(rect.left() + 2.0, rect.bottom() - 16.0), vec2(14.0, 14.0));
                painter.rect_filled(num, 4.0, Color32::from_black_alpha(170));
                painter.text(num.center(), Align2::CENTER_CENTER, (k + 1).to_string(), FontId::new(10.0, theme::bold_family()), Color32::WHITE);
            }
            // Live status: unusable entries are dimmed with a red corner.
            let st = statuses.and_then(|s| s.iter().find(|e| e.0 == champ)).map(|e| e.1);
            if let Some(s) = st.filter(|s| !s.usable() && !dragged) {
                painter.rect_filled(rect, 8.0, Color32::from_black_alpha(140));
                let col = if s == ChampStatus::Unknown { c.text3 } else { c.red };
                painter.circle_filled(pos2(rect.right() - 6.0, rect.bottom() - 6.0), 4.0, col);
            }
            // Drop target: accent bar where the dragged entry would go.
            if let Some(d) = resp.dnd_hover_payload::<Drag>() {
                if d.list == id && d.index != k {
                    let x = if d.index < k { rect.right() + 3.0 } else { rect.left() - 3.0 };
                    painter.vline(x, rect.y_range(), Stroke::new(2.0_f32, c.accent));
                }
            }
            if let Some(d) = resp.dnd_release_payload::<Drag>() {
                if d.list == id && d.index != k {
                    op = Some(Op::Move(d.index, k));
                }
            }
            // Remove button over the corner while hovering the icon.
            if ui.rect_contains_pointer(rect.expand(4.0)) && ui.ctx().dragged_id().is_none() {
                let x = Rect::from_center_size(pos2(rect.right() - 2.0, rect.top() + 2.0), vec2(16.0, 16.0));
                let xr = ui.interact(x, item.with("x"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                ui.painter().circle_filled(x.center(), 8.0, if xr.hovered() { c.red } else { c.control_hi });
                ui.painter().text(x.center(), Align2::CENTER_CENTER, ic::X, FontId::proportional(10.0), Color32::WHITE);
                if xr.clicked() {
                    op = Some(Op::Remove(k));
                }
            }
            let mut tip = entry_name(champ);
            if let Some(s) = st {
                tip = format!("{tip} · {}", tr(s.label()));
            }
            let resp = resp.on_hover_text(tip);
            resp.context_menu(|ui| {
                if k > 0 && ui.button(format!("{}  {}", ic::ARROW_LEFT, tr("Move earlier"))).clicked() {
                    op = Some(Op::Move(k, k - 1));
                    ui.close_menu();
                }
                if k + 1 < list.len() && ui.button(format!("{}  {}", ic::ARROW_RIGHT, tr("Move later"))).clicked() {
                    op = Some(Op::Move(k, k + 1));
                    ui.close_menu();
                }
                if ui.button(format!("{}  {}", ic::TRASH, tr("Remove"))).clicked() {
                    op = Some(Op::Remove(k));
                    ui.close_menu();
                }
            });
        }
        add_button(ui, id, list, specials, search);
    });
    match op {
        Some(Op::Remove(k)) if k < list.len() => {
            list.remove(k);
        }
        Some(Op::Move(from, to)) if from < list.len() && to < list.len() => {
            let v = list.remove(from);
            list.insert(to, v);
        }
        _ => {}
    }
}

/// "+" tile and its champion picker popup.
fn add_button(ui: &mut Ui, id: Id, list: &mut Vec<i64>, specials: &[i64], search: &mut String) {
    let c = p();
    let (rect, resp) = ui.allocate_exact_size(vec2(ICON, ICON), Sense::click());
    let hov = theme::anim::flag(ui.ctx(), resp.id.with("hov"), resp.hovered(), theme::anim::FAST);
    ui.painter().rect_filled(rect, 8.0, theme::lerp_color(c.control, c.control_hi, hov));
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, ic::PLUS, FontId::proportional(18.0), theme::lerp_color(c.text2, c.accent, hov));
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tr("Add a champion"));
    let popup = id.with("picker");
    if resp.clicked() {
        search.clear();
        ui.memory_mut(|m| m.toggle_popup(popup));
    }
    egui::popup_below_widget(ui, popup, &resp, egui::PopupCloseBehavior::CloseOnClickOutside, |ui| {
        ui.set_width(372.0);
        let field = theme::search_field(ui, search, 372.0);
        if ui.memory(|m| m.focused().is_none()) {
            field.request_focus();
        }
        ui.add_space(8.0);
        let data = assets::data();
        if data.champions.is_empty() {
            ui.label(theme::secondary(tr("Connect to the League client to load the champions."), 12.5));
            return;
        }
        let q = search.trim().to_lowercase();
        let mut champs: Vec<(i64, &str)> = specials.iter().map(|&s| (s, if s == NONE_CHAMPION { tr("None") } else { tr("Bravery") })).collect();
        let mut real: Vec<(i64, &str)> = data
            .champions
            .iter()
            .filter(|(&cid, _)| cid > 0)
            .map(|(&cid, e)| (cid, e.name.as_str()))
            .collect();
        real.sort_by(|a, b| a.1.cmp(b.1));
        champs.extend(real);
        let champs: Vec<(i64, &str)> = champs
            .into_iter()
            .filter(|(cid, name)| {
                q.is_empty()
                    || name.to_lowercase().contains(&q)
                    || data.champions.get(cid).is_some_and(|e| e.extra.to_lowercase().contains(&q))
            })
            .collect();
        egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
            ui.set_width(372.0);
            if champs.is_empty() {
                ui.label(theme::secondary(tr("No champion found."), 12.5));
                return;
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for (cid, name) in champs {
                    let added = list.contains(&cid);
                    let r = entry_icon(ui, cid, PICK_ICON, 7.0);
                    if added {
                        ui.painter().rect_filled(r.rect, 7.0, Color32::from_black_alpha(160));
                        ui.painter().text(r.rect.center(), Align2::CENTER_CENTER, ic::CHECK, FontId::proportional(16.0), c.accent);
                    } else if r.hovered() {
                        ui.painter().rect_stroke(r.rect, 7.0, Stroke::new(1.5_f32, c.accent));
                    }
                    let r = r.on_hover_text(if added { trf("{name} (already in the list)", &[("name", &name)]) } else { name.to_string() });
                    if r.clicked() {
                        if added {
                            list.retain(|&x| x != cid);
                        } else {
                            list.push(cid);
                        }
                    }
                }
            });
        });
        ui.add_space(6.0);
        ui.label(theme::secondary(tr("Click to add or remove; the list keeps the order of addition."), 11.5));
    });
}
