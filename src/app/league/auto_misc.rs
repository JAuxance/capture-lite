//! Chat & status tab of the Automation page: auto reply, chat muting,
//! chat status and offline lock, status message. The automations run on the
//! `lcu` thread ([`crate::lcu::misc`], [`crate::lcu::mute`]); buttons here
//! call the client from short-lived threads.
//!
//! Ported from League Akari (MIT): `AutoMisc.vue` and the toolkit's chat
//! status and signature panels.

use crate::i18n::tr;
use crate::lcu::config::Config;
use crate::lcu::misc::{self, AVAILABILITIES};
use crate::lcu::state::s;
use crate::lcu::{self, Conn};
use crate::theme::{self, Kind};
use eframe::egui::{self, Ui};

/// UI state of the tab.
#[derive(Default)]
pub struct State {
    /// Auto-reply text being edited (`None` = shows the saved one).
    reply_draft: Option<String>,
    /// Status message being edited (`None` = shows the saved one).
    status_draft: Option<String>,
}

/// Single-line text field with a fixed width.
fn text_field(ui: &mut Ui, value: &mut String, hint: &str, width: f32) -> egui::Response {
    ui.add(egui::TextEdit::singleline(value).hint_text(hint).desired_width(width).margin(egui::vec2(8.0, 6.0)))
}

/// Draws the tab; edits `cfg`, which the page saves.
pub fn ui(ui: &mut Ui, width: f32, cfg: &mut Config, st: &mut State) {
    let connected = lcu::shared().conn == Conn::Connected;
    auto_reply(ui, width, cfg, st);
    mute_chat(ui, width, cfg);
    chat_status(ui, width, cfg, st, connected);
}

/// Chat muting card.
fn mute_chat(ui: &mut Ui, width: f32, cfg: &mut Config) {
    let m = &mut cfg.mute;
    theme::group(ui, tr("Mute chat"), Some(tr("Applies to every game. The chat stays on screen; pings and voice are not affected.")), width, |g| {
        g.row(tr("Mute the other players"), Some(tr("Mutes them as soon as they appear in champion select. The players of your group are never muted. Their messages no longer show, so their spell calls cannot be read.")), |ui| {
            theme::toggle(ui, &mut m.champ_select);
        });
    });
}

/// Auto reply card.
fn auto_reply(ui: &mut Ui, width: f32, cfg: &mut Config, st: &mut State) {
    let m = &mut cfg.misc;
    theme::group(
        ui,
        tr("Auto reply"),
        Some(tr("Only answers private messages, at most once a minute per person. Lobby and champion select chats are never answered.")),
        width,
        |g| {
            g.row(tr("Reply automatically"), Some(tr("Answers new private messages with your text")), |ui| {
                theme::toggle(ui, &mut m.auto_reply);
            });
            g.row(tr("Only when Away"), Some(tr("Replies only while your chat status is Away")), |ui| {
                theme::toggle(ui, &mut m.reply_only_away);
            });
            g.row(tr("Reply text"), None, |ui| {
                let draft = st.reply_draft.get_or_insert_with(|| m.reply_text.clone());
                let dirty = *draft != m.reply_text;
                if ui.add_enabled_ui(dirty, |ui| theme::button(ui, Kind::Primary, None, tr("Save"))).inner.clicked() {
                    m.reply_text = draft.trim().to_string();
                    st.reply_draft = None;
                    return;
                }
                text_field(ui, draft, tr("I'm away, back soon"), 240.0);
            });
        },
    );
}

/// Availability, offline lock and status message card.
fn chat_status(ui: &mut Ui, width: f32, cfg: &mut Config, st: &mut State, connected: bool) {
    let m = &mut cfg.misc;
    let snap = lcu::snapshot();
    let current = snap.chat_me().map(|v| s(v, "availability").to_string()).unwrap_or_default();
    theme::group(ui, tr("Chat status"), None, width, |g| {
        if connected {
            g.row(tr("Availability"), None, |ui| {
                // "" when the status is not one the control offers (dnd...).
                let mut v: &'static str = AVAILABILITIES.iter().find(|a| a.0 == current).map(|a| a.0).unwrap_or("");
                let options = AVAILABILITIES.map(|(a, label)| (a, tr(label)));
                if theme::segmented(ui, &mut v, &options) {
                    misc::set_availability(v);
                    // Picking Online or Away by hand means the user no longer
                    // wants to stay offline.
                    if v != "offline" {
                        m.lock_offline = false;
                    }
                }
            });
        }
        g.row(tr("Stay offline"), Some(tr("Switches back to Offline when the client sets you Online or Away by itself")), |ui| {
            theme::toggle(ui, &mut m.lock_offline);
        });
        g.row(tr("Status message"), Some(tr("Saved and applied now; empty removes it")), |ui| {
            let draft = st.status_draft.get_or_insert_with(|| m.status_message.clone());
            if ui.add_enabled_ui(connected, |ui| theme::button(ui, Kind::Primary, None, tr("Apply"))).inner.clicked() {
                m.status_message = draft.clone();
                misc::apply_status_message(draft.clone());
                st.status_draft = None;
                return;
            }
            text_field(ui, draft, tr("Status message"), 240.0);
        });
        g.row(tr("Reapply at sign-in"), Some(tr("Sets the saved status message every time the client signs in")), |ui| {
            theme::toggle(ui, &mut m.status_message_on_login);
        });
    });
}
