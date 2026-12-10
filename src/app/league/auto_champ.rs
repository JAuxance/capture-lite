//! "Runes & spells" tab of the Automation page: per-champion presets of
//! runes and summoner spells, applied by [`crate::lcu::champ_config`] when the
//! champion is picked in champion select.
//!
//! Ported from League Akari (MIT), `AutoChampConfig.vue`,
//! `ChampionConfig.vue`, `RuneV2Edit.vue` and `SummonerSpellEdit.vue`.
//!
//! Layout: the enable switch, a searchable grid of champion icons (a dot
//! marks champions that have presets), then the editor of the selected
//! champion: mode tabs (with a position picker in ranked), the rune page
//! editor, the spell picker and the Save / Restore / Clear actions. The
//! editor works on a draft copied from the settings; nothing is saved until
//! Save is clicked. "Import from OP.GG" fills the draft with OP.GG's most
//! played build for the champion and mode.

use crate::i18n::{tr, trf, trk};
use crate::lcu::champ_config::catalog::{self, Catalog, Load, SlotKind};
use crate::lcu::champ_config::opgg::{self, Build};
use crate::lcu::champ_config::{self, RunePage, Spells};
use crate::lcu::config::Config;
use crate::lcu::{self, assets};
use crate::theme::{self, p, Kind};
use eframe::egui::{self, Color32, RichText, Stroke, Ui};
use egui_phosphor::regular as ic;
use std::sync::{Arc, Mutex};

/// Game mode a preset is for (editor tabs).
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Mode {
    /// Ranked Summoner's Rift (with a position).
    #[default]
    Ranked,
    /// Normal Summoner's Rift.
    Normal,
    Aram,
    Urf,
    NexusBlitz,
    /// Ultimate Spellbook.
    Ultbook,
}

impl Mode {
    /// Tabs: mode and label (`trk` keys).
    const ALL: [(Mode, &'static str); 6] = [
        (Mode::Ranked, trk("Ranked")),
        (Mode::Normal, trk("Normal")),
        (Mode::Aram, "ARAM"),
        (Mode::Urf, "URF"),
        (Mode::NexusBlitz, trk("Nexus Blitz")),
        (Mode::Ultbook, trk("Ultbook")),
    ];

    /// Preset key prefix (ranked keys get the position appended).
    fn key(self, position: &str) -> String {
        match self {
            Mode::Ranked => format!("ranked-{position}"),
            Mode::Normal => "normal".into(),
            Mode::Aram => "aram".into(),
            Mode::Urf => "urf".into(),
            Mode::NexusBlitz => "nexusblitz".into(),
            Mode::Ultbook => "ultbook".into(),
        }
    }

    /// Client game mode, to list the spells usable in it.
    fn game_mode(self) -> &'static str {
        match self {
            Mode::Ranked | Mode::Normal => "CLASSIC",
            Mode::Aram => "ARAM",
            Mode::Urf => "URF",
            Mode::NexusBlitz => "NEXUSBLITZ",
            Mode::Ultbook => "ULTBOOK",
        }
    }
}

/// Ranked position picker: key suffix and label (`trk` keys).
const POSITIONS: [(&str, &str); 6] = [
    ("default", trk("Default")),
    ("top", trk("Top")),
    ("jungle", trk("Jungle")),
    ("middle", trk("Mid")),
    ("bottom", trk("Bottom")),
    ("utility", trk("Support")),
];

/// Result slot of a running OP.GG import, filled by its thread.
type ImportSlot = Arc<Mutex<Option<Result<Build, String>>>>;

/// UI state of the tab.
#[derive(Default)]
pub struct State {
    /// Text of the champion search field.
    search: String,
    /// Show only champions that have presets.
    configured_only: bool,
    /// Champion being edited.
    champion: Option<i64>,
    /// Mode tab of the editor.
    mode: Mode,
    /// Ranked position (key suffix: `default`, `top`...).
    position: &'static str,
    /// (champion, preset key) the draft was loaded for; a different pair
    /// reloads the draft from the settings.
    loaded: Option<(i64, String)>,
    /// Draft rune page (None = no rune preset for this mode).
    runes: Option<RunePage>,
    /// Draft spells (None = no spells preset for this mode).
    spells: Option<Spells>,
    /// Order in which the secondary rows were picked (see
    /// [`catalog::pick_secondary`]).
    sub_history: Vec<usize>,
    /// Running OP.GG import: the (champion, key) it is for and its result.
    import: Option<((i64, String), ImportSlot)>,
    /// Last status message (error = red).
    message: Option<(bool, String)>,
}

/// Draws the tab; edits `cfg`, which the page saves.
pub fn ui(ui: &mut Ui, width: f32, cfg: &mut Config, st: &mut State) {
    if st.position.is_empty() {
        st.position = "default";
    }
    theme::group(
        ui,
        tr("Auto runes & spells"),
        Some(tr("Presets are per champion and per mode. In ranked, a position preset wins over the Default one, separately for runes and for spells. Lookout reuses its own rune page (named \"[Lookout] …\") or creates one.")) ,
        width,
        |g| {
            g.row(
                tr("Enable"),
                Some(tr("Automatically set runes and summoner spells from your presets when you lock in a champion in champion select")),
                |ui| {
                    theme::toggle(ui, &mut cfg.champ_config.enabled);
                },
            );
            g.row(
                tr("Overwrite a rune page when none is free"),
                Some(tr("With every page slot used and no Lookout page, your first editable rune page is replaced. Off: your pages are left alone and the runes are not applied.")),
                |ui| {
                    theme::toggle(ui, &mut cfg.champ_config.overwrite_page);
                },
            );
        },
    );

    let data = assets::data();
    if data.champions.is_empty() {
        if super::require_connection_in(ui, 0.0) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(theme::text(tr("Loading game data…"), 13.5));
            });
        }
        return;
    }

    champion_grid(ui, width, cfg, st);
    let Some(champ) = st.champion else {
        ui.label(theme::secondary(tr("Pick a champion above to edit its presets."), 13.0));
        return;
    };
    editor(ui, width, cfg, st, champ);
}

/// Search field and grid of champion icons.
fn champion_grid(ui: &mut Ui, width: f32, cfg: &Config, st: &mut State) {
    let c = p();
    let data = assets::data();
    let q = st.search.trim().to_lowercase();
    let mut champs: Vec<(i64, &assets::Entry)> = data
        .champions
        .iter()
        .filter(|(id, _)| **id > 0)
        .filter(|(_, e)| q.is_empty() || e.name.to_lowercase().contains(&q) || e.extra.to_lowercase().contains(&q))
        .filter(|(id, _)| !st.configured_only || cfg.champ_config.preset_count(**id) > 0)
        .map(|(id, e)| (*id, e))
        .collect();
    champs.sort_by(|a, b| a.1.name.cmp(&b.1.name));

    ui.horizontal(|ui| {
        ui.add_space(2.0);
        ui.label(theme::bold(tr("Champions"), 16.0).color(c.text));
    });
    ui.add_space(6.0);
    theme::card().show(ui, |ui| {
        ui.set_width(width - 36.0);
        ui.horizontal(|ui| {
            theme::search_field(ui, &mut st.search, 240.0);
            ui.add_space(12.0);
            theme::toggle(ui, &mut st.configured_only);
            ui.label(theme::text(tr("Configured only"), 13.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let n = cfg.champ_config.runes.keys().chain(cfg.champ_config.spells.keys()).collect::<std::collections::BTreeSet<_>>().len();
                ui.label(theme::secondary(trf("{n} configured", &[("n", &n)]), 12.5));
            });
        });
        ui.add_space(12.0);
        if champs.is_empty() {
            ui.label(theme::secondary(tr("No champion matches."), 13.0));
            return;
        }
        egui::ScrollArea::vertical().id_salt("champ_config_grid").max_height(196.0).auto_shrink([false, true]).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                for (id, e) in champs {
                    let count = cfg.champ_config.preset_count(id);
                    let selected = st.champion == Some(id);
                    let r = super::widgets::asset_image(ui, &e.icon, 42.0, 8.0);
                    if selected {
                        ui.painter().rect_stroke(r.rect.expand(1.5), 9.0, Stroke::new(2.0_f32, c.accent));
                    }
                    if count > 0 {
                        let dot = r.rect.right_bottom() - egui::vec2(5.0, 5.0);
                        ui.painter().circle_filled(dot, 5.0, c.group);
                        ui.painter().circle_filled(dot, 3.5, c.accent);
                    }
                    let tip = if count > 0 {
                        let modes: Vec<&str> = cfg.champ_config.preset_keys(id).into_iter().map(|k| tr(champ_config::preset_label(k))).collect();
                        format!("{}\n{}", e.name, modes.join(", "))
                    } else {
                        e.name.clone()
                    };
                    if r.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        st.champion = Some(id);
                    }
                }
            });
        });
    });
    ui.add_space(24.0);
}

/// Copies the saved presets of (champion, key) into the draft when the pair
/// changed, and lands a finished OP.GG import.
fn sync_draft(cfg: &Config, st: &mut State, champ: i64, key: &str) {
    if st.loaded.as_ref().is_none_or(|(c, k)| *c != champ || k != key) {
        st.loaded = Some((champ, key.to_string()));
        st.runes = cfg.champ_config.rune(champ, key).cloned();
        st.spells = cfg.champ_config.spell(champ, key).copied();
        st.sub_history.clear();
        st.message = None;
    }
    let done = st.import.as_ref().and_then(|(_, slot)| slot.lock().unwrap().take());
    if let Some(res) = done {
        let (target, _) = st.import.take().unwrap();
        // Ignore an answer for a champion or mode the user left meanwhile.
        if target.0 != champ || target.1 != key {
            return;
        }
        match res {
            Ok(b) => {
                let (runes, spells) = (b.runes.is_some(), b.spells.is_some());
                if let Some(r) = b.runes {
                    st.runes = Some(r);
                    st.sub_history.clear();
                }
                if let Some(s) = b.spells {
                    st.spells = Some(s);
                }
                let msg = match (runes, spells) {
                    (true, true) => tr("Imported runes and spells from OP.GG. Review, then Save."),
                    (true, false) => tr("Imported runes from OP.GG. Review, then Save."),
                    _ => tr("Imported spells from OP.GG. Review, then Save."),
                };
                st.message = Some((false, msg.to_string()));
            }
            Err(e) => st.message = Some((true, e)),
        }
    }
}

/// Editor of the selected champion.
fn editor(ui: &mut Ui, width: f32, cfg: &mut Config, st: &mut State, champ: i64) {
    let c = p();
    let key = st.mode.key(st.position);
    sync_draft(cfg, st, champ, &key);
    let data = assets::data();
    let entry = data.champions.get(&champ).cloned().unwrap_or_default();

    // Header: icon, name, OP.GG import.
    ui.horizontal(|ui| {
        super::widgets::asset_image(ui, &entry.icon, 48.0, 10.0);
        ui.add_space(6.0);
        ui.vertical(|ui| {
            ui.add_space(4.0);
            ui.label(theme::bold(&entry.name, 18.0).color(c.text));
            let n = cfg.champ_config.preset_count(champ);
            ui.label(theme::secondary(if n == 0 { tr("No preset yet").to_string() } else if n == 1 { tr("1 preset").to_string() } else { trf("{n} presets", &[("n", &n)]) }, 12.5));
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let busy = st.import.is_some();
            let can = opgg::route(&key).is_some() && !busy;
            let resp = ui.add_enabled_ui(can, |ui| theme::button(ui, Kind::Secondary, Some(ic::DOWNLOAD_SIMPLE), tr("Import from OP.GG"))).inner;
            if busy {
                ui.spinner();
            }
            let resp = if opgg::route(&key).is_none() { resp.on_disabled_hover_text(tr("OP.GG has no statistics for this mode")) } else { resp };
            if resp.clicked() {
                let slot: ImportSlot = Default::default();
                let out = slot.clone();
                let k = key.clone();
                std::thread::spawn(move || {
                    *out.lock().unwrap() = Some(opgg::fetch(champ, &k));
                    lcu::repaint();
                });
                st.import = Some(((champ, key.clone()), slot));
                st.message = None;
            }
        });
    });
    ui.add_space(14.0);

    // Mode tabs; a dot marks modes that already have a preset.
    let has = |k: &str| cfg.champ_config.rune(champ, k).is_some() || cfg.champ_config.spell(champ, k).is_some();
    let mode_labels: Vec<(Mode, String)> = Mode::ALL
        .iter()
        .map(|(m, l)| {
            let set = if *m == Mode::Ranked { POSITIONS.iter().any(|(pk, _)| has(&m.key(pk))) } else { has(&m.key("")) };
            (*m, if set { format!("{} •", tr(l)) } else { tr(l).to_string() })
        })
        .collect();
    let opts: Vec<(Mode, &str)> = mode_labels.iter().map(|(m, l)| (*m, l.as_str())).collect();
    theme::segmented(ui, &mut st.mode, &opts);
    if st.mode == Mode::Ranked {
        ui.add_space(8.0);
        let pos_labels: Vec<(&'static str, String)> =
            POSITIONS.iter().map(|(pk, l)| (*pk, if has(&Mode::Ranked.key(pk)) { format!("{} •", tr(l)) } else { tr(l).to_string() })).collect();
        let opts: Vec<(&'static str, &str)> = pos_labels.iter().map(|(k, l)| (*k, l.as_str())).collect();
        theme::segmented(ui, &mut st.position, &opts);
    }
    ui.add_space(18.0);
    // The tab or position may have just changed: reload the draft now so
    // this frame does not show the previous key's draft.
    let key = st.mode.key(st.position);
    sync_draft(cfg, st, champ, &key);

    let cat = match catalog::get() {
        Load::Ready(c) => Some(c),
        Load::Failed(e) => {
            ui.horizontal(|ui| {
                ui.label(RichText::new(e).size(13.0).color(c.red));
                if theme::button(ui, Kind::Secondary, Some(ic::ARROW_CLOCKWISE), tr("Retry")).clicked() {
                    catalog::retry();
                }
            });
            ui.add_space(12.0);
            None
        }
        Load::Idle | Load::Loading => {
            ui.horizontal(|ui| {
                if lcu::api().is_some() {
                    ui.spinner();
                    ui.label(theme::text(tr("Loading runes…"), 13.5));
                } else {
                    ui.label(theme::secondary(tr("Connect to the League client to edit runes and spells."), 13.0));
                }
            });
            ui.add_space(12.0);
            None
        }
    };

    if let Some(cat) = &cat {
        runes_group(ui, width, cat, st);
        spells_group(ui, width, cat, st);
    }
    actions(ui, cfg, st, champ, &key, cat.as_deref());
}

/// Rune page editor card.
fn runes_group(ui: &mut Ui, width: f32, cat: &Catalog, st: &mut State) {
    theme::group(ui, tr("Runes"), None, width, |g| {
        let Some(page) = st.runes.as_mut() else {
            g.row(tr("No rune page for this mode"), Some(tr("Create one, or import OP.GG's most played page")), |ui| {
                if theme::button(ui, Kind::Secondary, Some(ic::PLUS), tr("Configure runes")).clicked() {
                    st.runes = Some(catalog::new_page(cat));
                    st.sub_history.clear();
                }
            });
            return;
        };
        let mut remove = false;
        g.custom(|ui| {
            let inner = ui.available_width();
            let col = (inner - 32.0) / 2.0;
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(col);
                    primary_column(ui, cat, page);
                });
                ui.add_space(32.0);
                ui.vertical(|ui| {
                    ui.set_width(col);
                    secondary_column(ui, cat, page, &mut st.sub_history);
                });
            });
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if !catalog::is_valid(page, cat) {
                    ui.label(RichText::new(format!("{} {}", ic::WARNING, tr("Incomplete page: pick one rune in every row"))).size(12.5).color(p().yellow));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::button(ui, Kind::Plain, Some(ic::TRASH), tr("Remove runes")).clicked() {
                        remove = true;
                    }
                });
            });
        });
        if remove {
            st.runes = None;
        }
    });
}

/// Small caption above a block of the rune editor.
fn caption(ui: &mut Ui, text: &str) {
    ui.label(theme::bold(text, 12.5).color(p().text2));
    ui.add_space(6.0);
}

/// Row of path icons; returns the clicked path.
fn style_row(ui: &mut Ui, cat: &Catalog, ids: &[i64], current: i64) -> Option<i64> {
    let mut clicked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        for &id in ids {
            let Some(s) = cat.style(id) else { continue };
            if icon_button(ui, &s.icon, 30.0, id == current, &s.name).clicked() {
                clicked = Some(id);
            }
        }
    });
    ui.add_space(10.0);
    clicked
}

/// Row of perk icons with `selected` highlighted; returns the clicked perk.
fn perk_row(ui: &mut Ui, perks: &[i64], selected: &[i64], size: f32) -> Option<i64> {
    let data = assets::data();
    let mut clicked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        for &id in perks {
            let (icon, name) = data.perks.get(&id).map(|e| (e.icon.clone(), e.name.clone())).unwrap_or_else(|| (String::new(), format!("#{id}")));
            if icon_button(ui, &icon, size, selected.contains(&id), &name).clicked() {
                clicked = Some(id);
            }
        }
    });
    ui.add_space(6.0);
    clicked
}

/// Primary path: path choice, keystone and the three rows.
fn primary_column(ui: &mut Ui, cat: &Catalog, page: &mut RunePage) {
    caption(ui, tr("Primary"));
    let all: Vec<i64> = cat.styles.iter().map(|s| s.id).collect();
    if let Some(id) = style_row(ui, cat, &all, page.primary_style_id) {
        catalog::set_primary(page, cat, id);
    }
    let Some(style) = cat.style(page.primary_style_id) else { return };
    let rows: Vec<_> = style.slots.iter().filter(|s| s.kind != SlotKind::Shard).cloned().collect();
    for (k, row) in rows.iter().enumerate().take(4) {
        let size = if row.kind == SlotKind::Keystone { 40.0 } else { 32.0 };
        let cur = page.selected_perk_ids.get(k).copied().unwrap_or(0);
        if let Some(perk) = perk_row(ui, &row.perks, &[cur], size) {
            catalog::set_perk(page, k, perk);
        }
        if k == 0 {
            ui.add_space(4.0);
        }
    }
}

/// Secondary path (two of three rows) and the stat shards.
fn secondary_column(ui: &mut Ui, cat: &Catalog, page: &mut RunePage, history: &mut Vec<usize>) {
    caption(ui, tr("Secondary"));
    let allowed = cat.style(page.primary_style_id).map(|s| s.allowed_sub.clone()).unwrap_or_default();
    let allowed: Vec<i64> = if allowed.is_empty() { cat.styles.iter().map(|s| s.id).filter(|&id| id != page.primary_style_id).collect() } else { allowed };
    if let Some(id) = style_row(ui, cat, &allowed, page.sub_style_id) {
        catalog::set_sub(page, id);
        history.clear();
    }
    if let Some(sub) = cat.style(page.sub_style_id) {
        let rows: Vec<Vec<i64>> = sub.rows(SlotKind::Regular).iter().map(|r| r.perks.clone()).collect();
        let picked: Vec<i64> = page.selected_perk_ids.get(4..6).map(|s| s.to_vec()).unwrap_or_default();
        for row in &rows {
            if let Some(perk) = perk_row(ui, row, &picked, 32.0) {
                catalog::pick_secondary(page, &rows, perk, history);
            }
        }
    }
    ui.add_space(8.0);
    caption(ui, tr("Shards"));
    let Some(style) = cat.style(page.primary_style_id) else { return };
    let shards: Vec<_> = style.rows(SlotKind::Shard).into_iter().cloned().collect();
    for (k, row) in shards.iter().enumerate().take(3) {
        let idx = catalog::SHARD_START + k;
        let cur = page.selected_perk_ids.get(idx).copied().unwrap_or(0);
        if let Some(perk) = perk_row(ui, &row.perks, &[cur], 24.0) {
            catalog::set_perk(page, idx, perk);
        }
    }
}

/// Summoner spells card.
fn spells_group(ui: &mut Ui, width: f32, cat: &Catalog, st: &mut State) {
    let game_mode = st.mode.game_mode();
    theme::group(ui, tr("Summoner spells"), None, width, |g| {
        let Some(sp) = st.spells.as_mut() else {
            g.row(tr("No summoner spells for this mode"), None, |ui| {
                if theme::button(ui, Kind::Secondary, Some(ic::PLUS), tr("Configure spells")).clicked() {
                    let list = cat.spells_for(game_mode);
                    // Start from Flash + the next spell, the most common pair.
                    let first = list.iter().find(|s| s.id == 4).or(list.first()).map(|s| s.id).unwrap_or(0);
                    let second = list.iter().find(|s| s.id != first).map(|s| s.id).unwrap_or(0);
                    st.spells = Some(Spells { spell1_id: first, spell2_id: second });
                }
            });
            return;
        };
        let list = cat.spells_for(game_mode);
        let mut remove = false;
        for (slot, label) in [(0, tr("First spell (D)")), (1, tr("Second spell (F)"))] {
            g.custom(|ui| {
                caption(ui, label);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
                    for s in &list {
                        let cur = if slot == 0 { sp.spell1_id } else { sp.spell2_id };
                        if icon_button(ui, &s.icon, 34.0, s.id == cur, &s.name).clicked() {
                            set_spell(sp, slot, s.id);
                        }
                    }
                });
            });
        }
        g.custom(|ui| {
            ui.horizontal(|ui| {
                if !sp.is_complete() {
                    ui.label(RichText::new(format!("{} {}", ic::WARNING, tr("Pick two different spells"))).size(12.5).color(p().yellow));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::button(ui, Kind::Plain, Some(ic::TRASH), tr("Remove spells")).clicked() {
                        remove = true;
                    }
                });
            });
        });
        if remove {
            st.spells = None;
        }
    });
}

/// Sets one spell slot; picking the other slot's spell swaps them, as in
/// the client.
fn set_spell(sp: &mut Spells, slot: usize, id: i64) {
    let (mine, other) = if slot == 0 { (&mut sp.spell1_id, &mut sp.spell2_id) } else { (&mut sp.spell2_id, &mut sp.spell1_id) };
    if *other == id {
        *other = *mine;
    }
    *mine = id;
}

/// Save / Restore / Clear and the status line.
fn actions(ui: &mut Ui, cfg: &mut Config, st: &mut State, champ: i64, key: &str, cat: Option<&Catalog>) {
    let c = p();
    let saved_runes = cfg.champ_config.rune(champ, key).cloned();
    let saved_spells = cfg.champ_config.spell(champ, key).copied();
    let dirty = st.runes != saved_runes || st.spells != saved_spells;
    let runes_ok = st.runes.as_ref().is_none_or(|r| cat.is_some_and(|c| catalog::is_valid(r, c)) || (cat.is_none() && r.is_complete()));
    let spells_ok = st.spells.as_ref().is_none_or(Spells::is_complete);
    ui.horizontal(|ui| {
        let save = ui.add_enabled_ui(dirty && runes_ok && spells_ok, |ui| theme::button(ui, Kind::Primary, Some(ic::FLOPPY_DISK), tr("Save"))).inner;
        if save.clicked() {
            cfg.champ_config.set_rune(champ, key, st.runes.clone());
            cfg.champ_config.set_spell(champ, key, st.spells);
            st.message = Some((false, tr("Saved.").into()));
        }
        let restore = ui.add_enabled_ui(dirty, |ui| theme::button(ui, Kind::Secondary, Some(ic::ARROW_COUNTER_CLOCKWISE), tr("Restore"))).inner;
        if restore.on_hover_text(tr("Discard the changes since the last save")).clicked() {
            st.runes = saved_runes.clone();
            st.spells = saved_spells;
            st.sub_history.clear();
            st.message = None;
        }
        let clear = ui
            .add_enabled_ui(st.runes.is_some() || st.spells.is_some(), |ui| theme::button(ui, Kind::Destructive, Some(ic::ERASER), tr("Clear")))
            .inner;
        if clear.on_hover_text(tr("Remove runes and spells of this mode (Save to confirm)")).clicked() {
            st.runes = None;
            st.spells = None;
            st.message = None;
        }
        ui.add_space(8.0);
        if let Some((err, msg)) = &st.message {
            ui.label(RichText::new(msg).size(12.5).color(if *err { c.red } else { c.text2 }));
        } else if dirty {
            ui.label(RichText::new(tr("Unsaved changes")).size(12.5).color(c.text3));
        }
    });
}

/// Round asset icon that can be clicked: accent ring when selected, dimmed
/// otherwise (brighter on hover).
fn icon_button(ui: &mut Ui, path: &str, size: f32, selected: bool, tip: &str) -> egui::Response {
    let c = p();
    let r = super::widgets::asset_image(ui, path, size, size / 2.0);
    if selected {
        ui.painter().circle_stroke(r.rect.center(), size / 2.0 + 1.5, Stroke::new(2.0_f32, c.accent));
    } else {
        let dim = if r.hovered() { 0.25 } else { 0.6 };
        ui.painter().circle_filled(r.rect.center(), size / 2.0 + 0.5, theme::lerp_color(Color32::TRANSPARENT, c.bg, dim));
    }
    let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
    if tip.is_empty() { r } else { r.on_hover_text(tip) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spell_swap_and_keys() {
        let mut sp = Spells { spell1_id: 4, spell2_id: 14 };
        set_spell(&mut sp, 1, 4);
        assert_eq!(sp, Spells { spell1_id: 14, spell2_id: 4 });
        set_spell(&mut sp, 0, 12);
        assert_eq!(sp, Spells { spell1_id: 12, spell2_id: 4 });
        assert_eq!(Mode::Ranked.key("utility"), "ranked-utility");
        assert_eq!(Mode::NexusBlitz.key("top"), "nexusblitz");
        // Every editor key is a key the backend knows.
        for (m, _) in Mode::ALL {
            for (pk, _) in POSITIONS {
                let k = m.key(pk);
                assert!(crate::lcu::champ_config::PRESET_KEYS.iter().any(|(x, _)| *x == k), "{k}");
            }
        }
    }
}
