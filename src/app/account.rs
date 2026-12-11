//! Top of the sidebar: the player's League account (profile icon, Riot ID,
//! rank) instead of a brand mark. The last account seen stays shown while
//! the client is closed; clicking the header opens the player's match history.

use super::*;
use crate::lcu::state::{i, s};

/// Account as shown in the header.
struct Shown {
    name: String,
    tag: String,
    /// Second line: rank, level or a hint.
    line2: String,
    /// Profile icon id (0: none, the initial is drawn instead).
    icon: i64,
    /// Whether this is the live account (client connected).
    live: bool,
}

/// `Diamond III`, `Master`, or `""` when unranked (tier names in the
/// interface language).
fn rank_label(tier: &str, division: &str) -> String {
    if matches!(tier, "" | "NONE" | "NA") {
        return String::new();
    }
    // `tier` is the client's value (`DIAMOND`); unknown tiers are capitalized as is.
    let t = match tier {
        "IRON" => tr("Iron").to_string(),
        "BRONZE" => tr("Bronze").to_string(),
        "SILVER" => tr("Silver").to_string(),
        "GOLD" => tr("Gold").to_string(),
        "PLATINUM" => tr("Platinum").to_string(),
        "EMERALD" => tr("Emerald").to_string(),
        "DIAMOND" => tr("Diamond").to_string(),
        "MASTER" => tr("Master").to_string(),
        "GRANDMASTER" => tr("Grandmaster").to_string(),
        "CHALLENGER" => tr("Challenger").to_string(),
        _ => {
            let mut t = tier.to_lowercase();
            if let Some(first) = t.get_mut(0..1) {
                first.make_ascii_uppercase();
            }
            t
        }
    };
    // Master and above have no division.
    if matches!(division, "" | "NA") || matches!(tier, "MASTER" | "GRANDMASTER" | "CHALLENGER") {
        t
    } else {
        format!("{t} {division}")
    }
}

/// Live account from the client: chat presence first (it carries the rank),
/// then the summoner resource.
fn live_account() -> Option<Shown> {
    let snap = crate::lcu::snapshot();
    let chat = snap.chat_me();
    let me = snap.me();
    let name = chat.map(|c| s(c, "gameName")).filter(|n| !n.is_empty()).or_else(|| me.map(|m| s(m, "gameName")))?;
    if name.is_empty() {
        return None;
    }
    let tag = chat.map(|c| s(c, "gameTag")).filter(|t| !t.is_empty()).or_else(|| me.map(|m| s(m, "tagLine"))).unwrap_or("");
    let lol = chat.and_then(|c| c.get("lol"));
    let field = |k: &str| lol.and_then(|l| l.get(k)).and_then(|v| v.as_str()).unwrap_or("");
    let rank = rank_label(field("rankedLeagueTier"), field("rankedLeagueDivision"));
    let level = me.map(|m| i(m, "summonerLevel")).filter(|l| *l > 0);
    let line2 = if !rank.is_empty() {
        rank
    } else if let Some(l) = level {
        trf("Level {level}", &[("level", &l)])
    } else {
        tr("Unranked").into()
    };
    let icon = me.map(|m| i(m, "profileIconId")).filter(|i| *i > 0).or_else(|| chat.map(|c| i(c, "icon"))).unwrap_or(0);
    Some(Shown { name: name.to_string(), tag: tag.to_string(), line2, icon, live: true })
}

impl App {
    /// Draws the account header and keeps the last account in the settings.
    pub(super) fn account_header(&mut self, ui: &mut Ui) {
        let c = p();
        let shown = match live_account() {
            Some(a) => {
                // Remembered for when the client is closed (saved only on change).
                let id = format!("{}#{}", a.name, a.tag);
                if self.settings.account_name != id || self.settings.account_rank != a.line2 {
                    self.settings.account_name = id.clone();
                    self.settings.account_rank = a.line2.clone();
                    self.draft.account_name = id;
                    self.draft.account_rank = a.line2.clone();
                    let _ = self.db.save_settings(&self.settings);
                }
                Some(a)
            }
            None if !self.settings.account_name.is_empty() => {
                let (name, tag) = self.settings.account_name.split_once('#').unwrap_or((&self.settings.account_name, ""));
                Some(Shown { name: name.to_string(), tag: tag.to_string(), line2: tr("Client closed").into(), icon: 0, live: false })
            }
            None => None,
        };

        let wide = side_wide(ui.available_width());
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::click());
        let hov = theme::anim::flag(ui.ctx(), resp.id.with("hov"), resp.hovered(), theme::anim::FAST);
        let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
        // The header is the entry of the match history page: shown selected on it.
        let selected = self.view == View::Client(league::Page::History);
        if selected {
            painter.rect_filled(rect, Rounding::same(6.0), c.control);
        } else if hov > 0.0 {
            painter.rect_filled(rect, Rounding::same(6.0), theme::lerp_color(Color32::TRANSPARENT, c.hover, hov));
        }
        // Avatar, centred when the sidebar is collapsed.
        let ax = egui::lerp(rect.center().x - 16.0..=rect.left() + 8.0, wide);
        let avatar = Rect::from_min_size(pos2(ax, rect.center().y - 16.0), vec2(32.0, 32.0));
        let tex = shown.as_ref().filter(|a| a.live && a.icon > 0).and_then(|a| crate::lcu::assets::texture(ui.ctx(), &crate::lcu::assets::profile_icon(a.icon)));
        match (&shown, tex) {
            (_, Some(t)) => {
                egui::Image::new((t.id(), avatar.size())).rounding(Rounding::same(6.0)).paint_at(ui, avatar);
            }
            (Some(a), None) => {
                painter.rect_filled(avatar, Rounding::same(6.0), c.control);
                let initial = a.name.chars().next().map(|ch| ch.to_uppercase().to_string()).unwrap_or_default();
                painter.text(avatar.center(), Align2::CENTER_CENTER, initial, FontId::new(15.0, theme::bold_family()), c.accent);
            }
            (None, None) => {
                // No account yet: the app icon, uploaded once and kept in memory.
                let id = egui::Id::new("lookout_app_icon");
                let tex = ui.ctx().data_mut(|d| d.get_temp::<egui::TextureHandle>(id)).unwrap_or_else(|| {
                    let img = egui::ColorImage::from_rgba_unmultiplied([64, 64], &crate::icon_px::icon_rgba(64));
                    let t = ui.ctx().load_texture("lookout_app_icon", img, egui::TextureOptions::LINEAR);
                    ui.ctx().data_mut(|d| d.insert_temp(id, t.clone()));
                    t
                });
                egui::Image::new((tex.id(), avatar.size())).paint_at(ui, avatar);
            }
        }
        if wide > 0.0 {
            let x = avatar.right() + 10.0;
            let max_w = (rect.right() - 8.0 - x).max(0.0);
            let (line1, line2) = match &shown {
                Some(a) => (a.name.clone(), a.line2.clone()),
                None => ("Lookout".to_string(), tr("Waiting for League").to_string()),
            };
            let f1 = FontId::new(13.5, theme::bold_family());
            let n = fit_text(ui, &line1, &f1, max_w);
            let ng = painter.layout_no_wrap(n.clone(), f1, c.text.gamma_multiply(wide));
            let top = rect.center().y - 17.0;
            let name_w = ng.size().x;
            painter.galley(pos2(x, top), ng, c.text);
            // Tag after the name when it fits.
            if let Some(a) = &shown {
                if n == a.name && !a.tag.is_empty() {
                    let f = FontId::proportional(13.5);
                    let t = fit_text(ui, &format!("#{}", a.tag), &f, (max_w - name_w).max(0.0));
                    if t != "…" {
                        painter.text(pos2(x + name_w, top), Align2::LEFT_TOP, t, f, c.text3.gamma_multiply(wide));
                    }
                }
            }
            let f2 = FontId::proportional(12.0);
            let l2 = fit_text(ui, &line2, &f2, max_w);
            painter.text(pos2(x, top + 19.0), Align2::LEFT_TOP, l2, f2, c.text2.gamma_multiply(wide));
        }
        let tip = match &shown {
            Some(a) if a.tag.is_empty() => format!("{}\n{}", a.name, a.line2),
            Some(a) => format!("{}#{}\n{}", a.name, a.tag, a.line2),
            None => tr("Open League to link your account").to_string(),
        };
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(trf("{tip}\nClick to open your match history", &[("tip", &tip)]));
        if resp.clicked() {
            self.close_player();
            // Always the user's own history, whichever player was looked at last.
            self.league.history.show_self();
            self.view = View::Client(league::Page::History);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::rank_label;

    #[test]
    fn ranks() {
        assert_eq!(rank_label("DIAMOND", "III"), "Diamond III");
        assert_eq!(rank_label("MASTER", "I"), "Master");
        assert_eq!(rank_label("", ""), "");
        assert_eq!(rank_label("NONE", "NA"), "");
    }
}
