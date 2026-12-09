//! Automation page: one tab per family of automations. Every setting is
//! saved immediately in `client.json` and read by the `lcu` thread.

use crate::i18n::{tr, trk};
use crate::lcu;
use crate::theme;
use eframe::egui::{self, Margin, Ui};

/// Tabs of the page.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Tab {
    #[default]
    Gameflow,
    Select,
    Champ,
    Misc,
}

const TABS: [(Tab, &str, &str); 4] = [
    (Tab::Gameflow, egui_phosphor::regular::PLAY_CIRCLE, trk("Game flow")),
    (Tab::Select, egui_phosphor::regular::USERS_THREE, trk("Champion select")),
    (Tab::Champ, egui_phosphor::regular::BOOK_OPEN, trk("Runes & spells")),
    (Tab::Misc, egui_phosphor::regular::CHAT_CIRCLE_DOTS, trk("Chat & status")),
];

/// UI state of the page.
#[derive(Default)]
pub struct State {
    pub tab: Tab,
    pub select: super::auto_select::State,
    pub champ: super::auto_champ::State,
    pub misc: super::auto_misc::State,
}

/// Draws the page. Settings can be edited while disconnected.
pub fn ui(ui: &mut Ui, st: &mut State) {
    let mut tab = st.tab;
    let tabs = TABS.map(|(t, icon, label)| (t, icon, tr(label)));
    super::widgets::header(ui, super::Page::Automation, |ui| {
        theme::tabs(ui, &mut tab, &tabs);
    });
    st.tab = tab;
    let mut cfg = lcu::config::get();
    let before = cfg.clone();
    // After a tab change the content slides in; the header stays still.
    theme::tab_content(ui, |ui| {
        egui::ScrollArea::vertical().id_salt(("automation", st.tab as u8)).auto_shrink([false, false]).show(ui, |ui| {
            let (width, pad) = theme::column(ui.available_width(), 820.0);
            egui::Frame::none().inner_margin(Margin { left: pad, right: pad, top: 26.0, bottom: 48.0 }).show(ui, |ui| {
                ui.set_width(width);
                match st.tab {
                    Tab::Gameflow => super::auto_gameflow::ui(ui, width, &mut cfg),
                    Tab::Select => super::auto_select::ui(ui, width, &mut cfg, &mut st.select),
                    Tab::Champ => super::auto_champ::ui(ui, width, &mut cfg, &mut st.champ),
                    Tab::Misc => super::auto_misc::ui(ui, width, &mut cfg, &mut st.misc),
                }
            });
        });
    });
    if cfg != before {
        lcu::config::update(|c| *c = cfg);
    }
}
