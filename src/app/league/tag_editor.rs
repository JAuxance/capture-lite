//! Player tag editor shared by the Ongoing game's "Tag player" dialog and the
//! "Tag" card of a player tab: the note field, the quick phrases and the
//! save / remove / "Add as phrase" buttons. Both edit the same record of the
//! local players database, so they must behave the same way.

use crate::i18n::{tr, trf};
use crate::lcu::{self, players};
use crate::theme::{self, p, Kind};
use eframe::egui::{self, vec2, Margin, Rounding, Sense, Ui};
use egui_phosphor::regular as ic;

/// What differs between the places that edit a tag.
pub(super) struct Options<'a> {
    /// Placeholder of the note field.
    pub hint: &'a str,
    /// Height of the note field, in rows.
    pub rows: usize,
    /// Space above the quick phrases and above the buttons: the dialog is
    /// airier than the side card, which relies on its own item spacing.
    pub gap_phrases: f32,
    pub gap_buttons: f32,
    /// Label of the button that deletes the tag.
    pub remove_label: &'a str,
    /// The remove button also empties the field (the side card stays on
    /// screen after it, the dialog closes).
    pub clear_on_remove: bool,
}

/// Draws the editor. Returns `Some(Some(text))` when Save is clicked and
/// `Some(None)` when the tag should be removed. `trailing` adds the caller's
/// own controls at the end of the button row.
pub(super) fn ui(ui: &mut Ui, text: &mut String, opts: &Options, trailing: impl FnOnce(&mut Ui)) -> Option<Option<String>> {
    let c = p();
    let mut save = None;
    ui.add(egui::TextEdit::multiline(text).hint_text(opts.hint).desired_rows(opts.rows).desired_width(f32::INFINITY));
    let mut cfg = lcu::config::get();
    if !cfg.players.tag_phrases.is_empty() {
        ui.add_space(opts.gap_phrases);
        ui.label(theme::secondary(tr("Quick phrases"), 11.5));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
            for ph in &cfg.players.tag_phrases {
                let r = egui::Frame::none().fill(c.control).rounding(Rounding::same(6.0)).inner_margin(Margin::symmetric(8.0, 3.0)).show(ui, |ui| {
                    ui.label(theme::text(ph, 12.0));
                });
                if r.response.interact(Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    if !text.trim().is_empty() {
                        text.push(' ');
                    }
                    text.push_str(ph);
                }
            }
        });
    }
    ui.add_space(opts.gap_buttons);
    ui.horizontal(|ui| {
        if theme::button(ui, Kind::Primary, Some(ic::FLOPPY_DISK), tr("Save")).clicked() {
            save = Some(Some(text.clone()));
        }
        if theme::button(ui, Kind::Secondary, None, opts.remove_label).clicked() {
            if opts.clear_on_remove {
                text.clear();
            }
            save = Some(None);
        }
        let can_add = !text.trim().is_empty() && !cfg.players.tag_phrases.iter().any(|x| x == text.trim());
        if can_add && theme::button(ui, Kind::Plain, Some(ic::PLUS), tr("Add as phrase")).clicked() {
            let mut list = cfg.players.tag_phrases.clone();
            list.push(text.clone());
            cfg.players.tag_phrases = players::normalize_phrases(&list);
            let phrases = cfg.players.tag_phrases.clone();
            lcu::config::update(|c| c.players.tag_phrases = phrases);
        }
        trailing(ui);
    });
    save
}

/// Saves the tag of `puuid` (`None` removes it) and toasts the outcome;
/// `removed` is the toast shown when no tag is left. Returns whether the
/// database was updated.
pub(super) fn store(puuid: &str, tag: Option<&str>, removed: &str) -> bool {
    let Some(key) = players::key_for(puuid) else {
        lcu::toast(true, tr("Not connected to the League client"));
        return false;
    };
    match players::with(|s| s.update_tag(&key, tag, players::now_ms())) {
        Ok(()) => {
            let saved = tag.is_some_and(|t| !t.trim().is_empty());
            lcu::toast(false, if saved { tr("Tag saved") } else { removed });
            true
        }
        Err(e) => {
            lcu::toast(true, trf("Could not save the tag: {e}", &[("e", &e)]));
            false
        }
    }
}
