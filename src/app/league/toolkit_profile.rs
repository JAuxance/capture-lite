//! Toolkit, "Profile" tab: profile background skin, a few profile cosmetics
//! (challenge tokens, prestige crest, banner, emotes) and the ranked badge
//! shown on the chat card.
//!
//! Ported from League Akari (MIT): `toolkit/misc/SummonerProfile.vue` (which
//! credits Seraphine for the regalia and token tricks) and the fake ranked
//! panel of `AutoMisc.vue`.

use super::{confirm_button, conn_key, connected, note, run, Fetch};
use crate::i18n::{tr, trf};
use crate::lcu::config::Config;
use crate::lcu::misc::{self, DIVISIONS, RANKED_QUEUES, TIERS};
use crate::lcu::{self, assets, tools};
use crate::theme::{self, p, Kind};
use eframe::egui::{self, RichText, Ui};
use egui_phosphor::regular as ic;
use serde_json::{json, Value};

/// UI state of the tab.
#[derive(Default)]
pub struct State {
    /// Champion search text for the background picker.
    search: String,
    /// Champion whose skins are listed (0 = none).
    champion: i64,
    /// Background skins of `champion`.
    skins: Fetch<Vec<tools::ProfileSkin>>,
}

/// Draws the tab.
pub fn ui(ui: &mut Ui, width: f32, st: &mut State) {
    background_group(ui, width, st);
    cosmetics_group(ui, width);
    // The badge is saved in `client.json` (it can be reapplied at sign-in).
    let mut cfg = lcu::config::get();
    let before = cfg.clone();
    ranked_badge(ui, width, &mut cfg, connected());
    if cfg != before {
        lcu::config::commit(&before, cfg);
    }
}

/// Profile background: pick a champion, then one of its skins.
fn background_group(ui: &mut Ui, width: f32, st: &mut State) {
    theme::group(ui, tr("Profile background"), Some(tr("Any skin can be used as background, owned or not.")), width, |g| {
        g.custom(|ui| {
            ui.horizontal(|ui| {
                theme::search_field(ui, &mut st.search, 260.0);
                if st.champion > 0 {
                    ui.add_space(8.0);
                    super::super::widgets::asset_image(ui, &assets::champion_icon(st.champion), 28.0, 6.0);
                    ui.label(theme::bold(assets::champion(st.champion), 13.5));
                }
            });
            let q = st.search.trim().to_lowercase();
            if !q.is_empty() {
                let data = assets::data();
                let mut hits: Vec<(i64, String)> = data
                    .champions
                    .iter()
                    .filter(|(id, e)| **id > 0 && (e.name.to_lowercase().contains(&q) || e.extra.to_lowercase().contains(&q)))
                    .map(|(id, e)| (*id, e.name.clone()))
                    .collect();
                hits.sort_by(|a, b| a.1.cmp(&b.1));
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                    for (id, name) in hits.into_iter().take(24) {
                        let r = super::super::widgets::asset_image(ui, &assets::champion_icon(id), 40.0, 8.0)
                            .on_hover_text(&name)
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if r.clicked() {
                            st.champion = id;
                            st.search.clear();
                        }
                    }
                });
            }
        });
        if st.champion <= 0 {
            g.custom(|ui| note(ui, tr("Search a champion to list its skins.")));
            return;
        }
        let champ = st.champion;
        st.skins.ensure(format!("{}:{champ}", conn_key()), move |api| {
            Ok(tools::profile_skins(&api.get(&format!("/lol-game-data/assets/v1/champions/{champ}.json"))?))
        });
        g.custom(|ui| {
            let Some(skins) = super::slot_ui(ui, &st.skins) else { return };
            for sk in skins.iter() {
                ui.horizontal(|ui| {
                    ui.set_min_height(34.0);
                    let r = ui.label(theme::text(&sk.name, 13.5));
                    if !sk.splash.is_empty() {
                        r.on_hover_ui(|ui| match assets::texture(ui.ctx(), &sk.splash) {
                            Some(t) => {
                                ui.add(egui::Image::new(&t).max_width(360.0).rounding(8.0));
                            }
                            None => {
                                ui.spinner();
                            }
                        });
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::button(ui, Kind::Secondary, None, tr("Use")).clicked() {
                            let (id, name) = (sk.id, sk.name.clone());
                            run(tr("Profile background"), trf("Background set: {name}", &[("name", &name)]), move |api| {
                                api.post("/lol-summoner/v1/current-summoner/summoner-profile", Some(&tools::profile_body("backgroundSkinId", json!(id))))
                                    .map(|_| ())
                            });
                        }
                        for (k, aug) in sk.augments.iter().enumerate().rev() {
                            if theme::button(ui, Kind::Plain, None, &trf("Augment {n}", &[("n", &(k + 1))])).clicked() {
                                let (id, aug) = (sk.id, aug.clone());
                                run(tr("Profile background"), tr("Background augment set"), move |api| {
                                    let path = "/lol-summoner/v1/current-summoner/summoner-profile";
                                    api.post(path, Some(&tools::profile_body("backgroundSkinId", json!(id))))?;
                                    api.post(path, Some(&tools::profile_body("backgroundSkinAugments", json!(aug)))).map(|_| ())
                                });
                            }
                        }
                    });
                });
            }
            ui.label(RichText::new(tr("Hover a skin to preview it.")).size(12.0).color(p().text3));
        });
    });
}

/// Profile cosmetics.
fn cosmetics_group(ui: &mut Ui, width: f32) {
    theme::group(ui, tr("Profile cosmetics"), Some(tr("Changes apply to your profile and lobby card; pick tokens, banners and emotes again in the client to restore them.")), width, |g| {
        g.row(tr("Remove challenge tokens"), Some(tr("Shows no challenge token on your profile")), |ui| {
            if theme::button(ui, Kind::Secondary, Some(ic::ERASER), tr("Remove")).clicked() {
                run(tr("Remove challenge tokens"), tr("Challenge tokens removed"), |api| {
                    let me = api.get("/lol-chat/v1/me")?;
                    api.post("/lol-challenges/v1/update-player-preferences/", Some(&tools::remove_tokens_body(&me))).map(|_| ())
                });
            }
        });
        g.row(tr("Hide the prestige crest"), Some(tr("Removes the level crest shown from level 525")), |ui| {
            if theme::button(ui, Kind::Secondary, Some(ic::SHIELD_SLASH), tr("Hide")).clicked() {
                run(tr("Hide the prestige crest"), tr("Prestige crest hidden"), |api| {
                    let current = api.get("/lol-regalia/v2/current-summoner/regalia")?;
                    api.put("/lol-regalia/v2/current-summoner/regalia", &tools::prestige_crest_body(&current)).map(|_| ())
                });
            }
        });
        g.row(tr("Show last season's banner"), Some(tr("Uses last season's ranked banner trim")), |ui| {
            if theme::button(ui, Kind::Secondary, Some(ic::FLAG_BANNER), tr("Apply")).clicked() {
                run(tr("Banner"), tr("Last season's banner applied"), |api| {
                    api.post("/lol-challenges/v1/update-player-preferences/", Some(&json!({ "bannerAccent": tools::LAST_SEASON_BANNER }))).map(|_| ())
                });
            }
        });
        g.row(tr("Clear every emote"), Some(tr("Empties the emote wheel and the start, first blood, ace and victory emotes")), |ui| {
            if confirm_button(ui, ic::SMILEY_X_EYES, tr("Clear"), tr("Confirm clear")) {
                run(tr("Clear emotes"), tr("Emotes cleared"), |api| {
                    let loadouts = api.get("/lol-loadouts/v4/loadouts/scope/account")?;
                    let id = loadouts.get(0).and_then(|l| l.get("id")).and_then(Value::as_str).unwrap_or("").to_string();
                    if id.is_empty() {
                        return Err(lcu::api::Error::Net(tr("no account loadout").into()));
                    }
                    api.patch(&format!("/lol-loadouts/v4/loadouts/{}", lcu::api::enc(&id)), &tools::clear_emotes_body()).map(|_| ())
                });
            }
        });
    });
}

/// Ranked badge card.
fn ranked_badge(ui: &mut Ui, width: f32, cfg: &mut Config, connected: bool) {
    let r = &mut cfg.misc.ranked;
    let on_login = &mut cfg.misc.ranked_on_login;
    theme::group(
        ui,
        tr("Ranked badge"),
        Some(tr("Changes the rank shown on your chat card in the client, which other players can see. Your real rank does not change.")),
        width,
        |g| {
            g.row(tr("Queue"), None, |ui| {
                let shown = RANKED_QUEUES.iter().find(|q| q.0 == r.queue).map(|q| tr(q.1)).unwrap_or(&r.queue).to_string();
                egui::ComboBox::from_id_salt("ranked_queue").selected_text(shown).width(200.0).show_ui(ui, |ui| {
                    for (k, label) in RANKED_QUEUES {
                        ui.selectable_value(&mut r.queue, k.to_string(), tr(label));
                    }
                });
            });
            g.row(tr("Rank"), None, |ui| {
                if !misc::is_apex(&r.tier) {
                    egui::ComboBox::from_id_salt("ranked_division").selected_text(r.division.clone()).width(70.0).show_ui(ui, |ui| {
                        for d in DIVISIONS {
                            ui.selectable_value(&mut r.division, d.to_string(), d);
                        }
                    });
                }
                egui::ComboBox::from_id_salt("ranked_tier").selected_text(tier_label(&r.tier)).width(140.0).show_ui(ui, |ui| {
                    for t in TIERS {
                        ui.selectable_value(&mut r.tier, t.to_string(), tier_label(t));
                    }
                });
            });
            g.row(tr("Show this rank"), None, |ui| {
                if ui.add_enabled_ui(connected, |ui| theme::button(ui, Kind::Primary, None, tr("Apply"))).inner.clicked() {
                    misc::apply_ranked_status(r.clone());
                }
            });
            g.row(tr("Reapply at sign-in"), Some(tr("Sets this badge every time the client signs in")), |ui| {
                theme::toggle(ui, on_login);
            });
        },
    );
}

/// Display name of a tier ("GRANDMASTER" → "Grandmaster"); unknown tiers
/// are title-cased.
fn tier_label(tier: &str) -> String {
    let label = match tier {
        "IRON" => tr("Iron"),
        "BRONZE" => tr("Bronze"),
        "SILVER" => tr("Silver"),
        "GOLD" => tr("Gold"),
        "PLATINUM" => tr("Platinum"),
        "EMERALD" => tr("Emerald"),
        "DIAMOND" => tr("Diamond"),
        "MASTER" => tr("Master"),
        "GRANDMASTER" => tr("Grandmaster"),
        "CHALLENGER" => tr("Challenger"),
        _ => return title_case(tier),
    };
    label.to_string()
}

/// "GRANDMASTER" → "Grandmaster".
fn title_case(s: &str) -> String {
    let lower = s.to_lowercase();
    let mut c = lower.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #[test]
    fn tier_labels() {
        assert_eq!(super::title_case("GRANDMASTER"), "Grandmaster");
        assert_eq!(super::tier_label("GOLD"), "Gold");
    }
}
