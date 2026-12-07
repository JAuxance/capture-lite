//! Messagerie entre un joueur et ses coachs (page « Messages »).
//! Rien ne passe par un serveur : voir `remote::msg`.

use super::*;
use crate::db::ChatMessage;
use crate::remote::msg;

#[derive(Default)]
pub(super) struct MessagesUi {
    /// Contacts (identité, nom), relus à chaque événement.
    contacts: Vec<(String, String)>,
    unread: HashMap<String, usize>,
    last: HashMap<String, ChatMessage>,
    /// Conversation ouverte et ses messages.
    open: Option<String>,
    thread: Vec<ChatMessage>,
    draft: String,
    /// Faire défiler jusqu'au dernier message à la prochaine image.
    scroll_end: bool,
}

impl MessagesUi {
    pub(super) fn unread_total(&self) -> usize {
        self.unread.values().sum()
    }
}

impl App {
    /// Au démarrage : contacts, compteurs, réception et envoi en attente.
    pub(super) fn messages_init(&mut self) {
        self.messages_reload();
        msg::start(self.notify(), !self.messages.contacts.is_empty());
    }

    /// Relit contacts, non lus et conversation ouverte (message reçu ou remis).
    pub(super) fn messages_reload(&mut self) {
        let m = &mut self.messages;
        m.contacts = self.db.contacts();
        m.unread = self.db.unread_counts();
        m.last = self.db.last_messages();
        if let Some(peer) = m.open.clone() {
            let before = m.thread.len();
            if self.view == View::Messages {
                let _ = self.db.mark_read(&peer);
                m.unread.remove(&peer);
            }
            m.thread = self.db.messages_with(&peer);
            if m.thread.len() != before {
                m.scroll_end = true;
            }
        }
        if !m.contacts.is_empty() {
            msg::ensure_running();
        }
    }

    pub(super) fn messages_event(&mut self) {
        let before = self.messages.unread_total();
        self.messages_reload();
        let after = self.messages.unread_total();
        if after > before && self.view != View::Messages {
            self.toast(format!("{} nouveau{} message{}", after - before, if after - before > 1 { "x" } else { "" }, if after - before > 1 { "s" } else { "" }), false);
        }
    }

    /// Entrée « Messages » de la barre latérale (s'il y a au moins un contact).
    pub(super) fn messages_sidebar(&mut self, ui: &mut Ui) {
        if self.messages.contacts.is_empty() {
            return;
        }
        let n = self.messages.unread_total();
        let resp = side_item(ui, ic::CHATS_CIRCLE, "Messages", None, self.view == View::Messages);
        if n > 0 {
            let c = p();
            let center = resp.rect.right_center() - vec2(16.0, 0.0);
            ui.painter().circle_filled(center, 8.0, c.accent);
            ui.painter().text(center, Align2::CENTER_CENTER, n.min(99).to_string(), FontId::proportional(10.5), Color32::WHITE);
        }
        if resp.clicked() {
            self.open_messages(None);
        }
    }

    /// Ouvre la page Messages, sur la conversation `peer` si donnée.
    pub(super) fn open_messages(&mut self, peer: Option<String>) {
        self.close_player();
        self.view = View::Messages;
        let peer = peer.or_else(|| self.messages.open.clone()).or_else(|| self.sorted_contacts().first().map(|c| c.0.clone()));
        self.select_conversation(peer);
    }

    fn select_conversation(&mut self, peer: Option<String>) {
        if self.messages.open != peer {
            self.messages.draft.clear();
        }
        self.messages.open = peer;
        self.messages.thread.clear();
        self.messages.scroll_end = true;
        self.messages_reload();
    }

    /// Contacts, conversation la plus récente d'abord.
    fn sorted_contacts(&self) -> Vec<(String, String)> {
        let mut c = self.messages.contacts.clone();
        c.sort_by(|a, b| {
            let ta = self.messages.last.get(&a.0).map_or(0.0, |m| m.created_ms);
            let tb = self.messages.last.get(&b.0).map_or(0.0, |m| m.created_ms);
            tb.total_cmp(&ta).then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
        });
        c
    }

    pub(super) fn messages_view(&mut self, ui: &mut Ui) {
        let c = p();
        Self::toolbar_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(theme::bold("Messages", 20.0));
            });
        });
        let r = ui.max_rect();
        theme::separator_h(ui, ui.cursor().top(), r.left()..=r.right());
        let contacts = self.sorted_contacts();
        if contacts.is_empty() {
            empty_state(ui, ic::CHATS_CIRCLE, "Aucun contact", "Accepte un coach ou suis un joueur pour pouvoir lui écrire.");
            return;
        }
        let mut select = None;
        let mut erase: Option<String> = None;
        let avail = ui.available_rect_before_wrap();
        let list_w = 240.0_f32.min(avail.width() * 0.4);
        let list_rect = Rect::from_min_size(avail.min, vec2(list_w, avail.height()));
        let chat_rect = Rect::from_min_max(pos2(avail.min.x + list_w, avail.min.y), avail.max);
        ui.painter().vline(chat_rect.left(), chat_rect.top()..=chat_rect.bottom(), Stroke::new(0.5_f32, c.separator));

        // ---- Contacts
        let mut list = ui.new_child(egui::UiBuilder::new().max_rect(list_rect).layout(Layout::top_down(Align::Min)));
        egui::ScrollArea::vertical().id_salt("msg-contacts").auto_shrink([false, false]).show(&mut list, |ui| {
            ui.add_space(6.0);
            for (id, name) in &contacts {
                let sel = self.messages.open.as_deref() == Some(id.as_str());
                let last = self.messages.last.get(id);
                let unread = self.messages.unread.get(id).copied().unwrap_or(0);
                let resp = contact_row(ui, name, last, unread, sel);
                if resp.clicked() {
                    select = Some(id.clone());
                }
                resp.context_menu(|ui| {
                    if ui.button("Effacer la conversation (sur ce PC)").clicked() {
                        erase = Some(id.clone());
                        ui.close_menu();
                    }
                });
            }
        });

        // ---- Conversation
        let mut chat = ui.new_child(egui::UiBuilder::new().max_rect(chat_rect.shrink2(vec2(0.0, 0.0))).layout(Layout::top_down(Align::Min)));
        if let Some(peer) = self.messages.open.clone() {
            let name = contacts.iter().find(|(i, _)| *i == peer).map(|(_, n)| n.clone()).unwrap_or_default();
            self.conversation(&mut chat, &peer, &name);
        }
        ui.allocate_rect(avail, Sense::hover());
        if let Some(id) = erase {
            let _ = self.db.delete_conversation(&id);
            self.messages_reload();
        }
        if let Some(id) = select {
            self.select_conversation(Some(id));
        }
    }

    fn conversation(&mut self, ui: &mut Ui, peer: &str, name: &str) {
        let c = p();
        let full = ui.max_rect();
        let input_h = 92.0;
        let thread_rect = Rect::from_min_max(full.min, pos2(full.max.x, full.max.y - input_h));
        let input_rect = Rect::from_min_max(pos2(full.min.x, full.max.y - input_h), full.max);

        let mut t = ui.new_child(egui::UiBuilder::new().max_rect(thread_rect).layout(Layout::top_down(Align::Min)));
        let scroll_end = std::mem::take(&mut self.messages.scroll_end);
        let thread = self.messages.thread.clone();
        let mut sa = egui::ScrollArea::vertical().id_salt(("msg-thread", peer)).auto_shrink([false, false]).stick_to_bottom(true);
        if scroll_end {
            sa = sa.vertical_scroll_offset(f32::MAX);
        }
        sa.show(&mut t, |ui| {
            egui::Frame::none().inner_margin(Margin { left: 20.0, right: 20.0, top: 14.0, bottom: 10.0 }).show(ui, |ui| {
                ui.set_width(ui.available_width());
                if thread.is_empty() {
                    ui.add_space(30.0);
                    ui.vertical_centered(|ui| {
                        ui.label(theme::secondary(format!("Écris à {name}. Le message va directement sur son PC, sans serveur."), 12.5));
                    });
                }
                let mut last_day = String::new();
                for m in &thread {
                    let day = day_label(m.created_ms);
                    if day != last_day {
                        ui.add_space(8.0);
                        ui.vertical_centered(|ui| ui.label(theme::secondary(&day, 11.0)));
                        ui.add_space(4.0);
                        last_day = day;
                    }
                    bubble(ui, m, name);
                }
            });
        });

        // ---- Saisie
        let mut inp = ui.new_child(egui::UiBuilder::new().max_rect(input_rect).layout(Layout::top_down(Align::Min)));
        inp.painter().hline(input_rect.left()..=input_rect.right(), input_rect.top(), Stroke::new(0.5_f32, c.separator));
        let mut send = false;
        egui::Frame::none().inner_margin(Margin { left: 16.0, right: 16.0, top: 10.0, bottom: 10.0 }).show(&mut inp, |ui| {
            ui.horizontal(|ui| {
                let w = ui.available_width() - 110.0;
                let edit = egui::TextEdit::multiline(&mut self.messages.draft)
                    .hint_text(format!("Message à {name}… (Entrée pour envoyer, Maj+Entrée pour aller à la ligne)"))
                    .desired_rows(2)
                    .desired_width(w)
                    .char_limit(msg::MAX_TEXT)
                    .margin(vec2(8.0, 6.0));
                let resp = ui.add(edit);
                if resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift) {
                    // Entrée a déjà inséré un retour à la ligne : on l'enlève.
                    if self.messages.draft.ends_with('\n') {
                        self.messages.draft.pop();
                    }
                    send = true;
                }
                ui.add_enabled_ui(!self.messages.draft.trim().is_empty(), |ui| {
                    if theme::button(ui, Kind::Primary, Some(ic::PAPER_PLANE_RIGHT), "Envoyer").clicked() {
                        send = true;
                    }
                });
            });
            ui.add_space(2.0);
            ui.label(theme::secondary(format!("Gardé seulement sur ton PC et celui de {name}. Si {name} n'a pas {} ouvert, le message part dès qu'il l'ouvre (avec {} ouvert ici).", util::APP_NAME, util::APP_NAME), 10.5));
        });
        if send && !self.messages.draft.trim().is_empty() {
            match msg::send(&self.db, peer, &self.messages.draft) {
                Ok(_) => {
                    self.messages.draft.clear();
                    self.messages_reload();
                    self.messages.scroll_end = true;
                }
                Err(e) => self.toast(e, true),
            }
        }
    }
}

fn contact_row(ui: &mut Ui, name: &str, last: Option<&ChatMessage>, unread: usize, selected: bool) -> egui::Response {
    let c = p();
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 54.0), Sense::click());
    let painter = ui.painter();
    let r = rect.shrink2(vec2(8.0, 2.0));
    if selected {
        painter.rect_filled(r, Rounding::same(8.0), c.selected);
    } else if resp.hovered() {
        painter.rect_filled(r, Rounding::same(8.0), c.hover);
    }
    let av = pos2(r.left() + 22.0, r.center().y);
    painter.circle_filled(av, 15.0, c.control);
    let initial = name.chars().next().map(|ch| ch.to_uppercase().to_string()).unwrap_or_default();
    painter.text(av, Align2::CENTER_CENTER, initial, FontId::proportional(14.0), c.text);
    let tx = r.left() + 46.0;
    let right = r.right() - 10.0;
    let bold = unread > 0;
    painter.text(pos2(tx, r.top() + 15.0), Align2::LEFT_CENTER, util::truncate(name, 22), FontId::new(13.0, if bold { theme::bold_family() } else { FontFamily::Proportional }), c.text);
    if let Some(m) = last {
        let prefix = if m.outgoing { "Toi : " } else { "" };
        let preview = format!("{prefix}{}", m.text.replace('\n', " "));
        painter.text(pos2(tx, r.top() + 34.0), Align2::LEFT_CENTER, util::truncate(&preview, 26), FontId::proportional(11.5), if bold { c.text } else { c.text3 });
        painter.text(pos2(right, r.top() + 15.0), Align2::RIGHT_CENTER, short_time(m.created_ms), FontId::proportional(10.5), c.text3);
    }
    if unread > 0 {
        let center = pos2(right - 8.0, r.top() + 34.0);
        painter.circle_filled(center, 8.0, c.accent);
        painter.text(center, Align2::CENTER_CENTER, unread.min(99).to_string(), FontId::proportional(10.5), Color32::WHITE);
    }
    resp
}

fn bubble(ui: &mut Ui, m: &ChatMessage, name: &str) {
    let c = p();
    let max_w = (ui.available_width() * 0.7).max(160.0);
    let layout = if m.outgoing { Layout::right_to_left(Align::Min) } else { Layout::left_to_right(Align::Min) };
    ui.with_layout(layout, |ui| {
        let fill = if m.outgoing { c.accent } else { c.control };
        let text_color = if m.outgoing { Color32::WHITE } else { c.text };
        egui::Frame::none().fill(fill).rounding(Rounding::same(12.0)).inner_margin(Margin::symmetric(11.0, 7.0)).show(ui, |ui| {
            ui.set_max_width(max_w);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.add(egui::Label::new(RichText::new(&m.text).size(13.0).color(text_color)).wrap().selectable(true));
                let status = if !m.outgoing {
                    clock(m.created_ms)
                } else if m.delivered {
                    format!("{} · reçu", clock(m.created_ms))
                } else {
                    format!("{} · en attente ({name} hors ligne)", clock(m.created_ms))
                };
                let sc = if m.outgoing { Color32::from_white_alpha(190) } else { c.text3 };
                ui.label(RichText::new(status).size(10.0).color(sc));
            });
        });
    });
    ui.add_space(5.0);
}

fn local(ms: f64) -> chrono::DateTime<chrono::Local> {
    chrono::DateTime::from_timestamp_millis(ms as i64).unwrap_or_default().with_timezone(&chrono::Local)
}

fn clock(ms: f64) -> String {
    local(ms).format("%H:%M").to_string()
}

/// Heure si aujourd'hui, sinon date courte.
fn short_time(ms: f64) -> String {
    let d = local(ms);
    if d.date_naive() == chrono::Local::now().date_naive() { d.format("%H:%M").to_string() } else { d.format("%d/%m").to_string() }
}

fn day_label(ms: f64) -> String {
    let d = local(ms).date_naive();
    let today = chrono::Local::now().date_naive();
    if d == today {
        "Aujourd'hui".into()
    } else if Some(d) == today.pred_opt() {
        "Hier".into()
    } else {
        d.format("%d/%m/%Y").to_string()
    }
}
