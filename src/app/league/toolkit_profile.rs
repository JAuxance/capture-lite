//! Toolkit, "Profile" tab: chat availability, profile background skin and
//! a few profile cosmetics (challenge tokens, prestige crest, banner,
//! emotes).
//!
//! Ported from League Akari (MIT): `toolkit/misc/ChatAvailability.vue` and
//! `toolkit/misc/SummonerProfile.vue` (which credits Seraphine for the
//! regalia and token tricks).

use super::{confirm_button, conn_key, note, run, Fetch};
use crate::i18n::{tr, trf, trk};
use crate::lcu::{self, assets, state, tools};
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

/// Chat availabilities offered: (client value, label).
const AVAILABILITIES: [(&str, &str); 4] = [("chat", trk("Online")), ("away", trk("Away")), ("mobile", trk("Mobile")), ("offline", trk("Offline"))];

/// Draws the tab.
pub fn ui(ui: &mut Ui, width: f32, st: &mut State) {
    chat_group(ui, width);
    background_group(ui, width, st);
    cosmetics_group(ui, width);
}

/// Chat availability.
fn chat_group(ui: &mut Ui, width: f32) {
    let snap = lcu::snapshot();
    let current = snap.chat_me().map(|m| state::s(m, "availability").to_string()).unwrap_or_default();
    theme::group(
        ui,
        tr("Chat"),
        Some(tr("Mobile and offline are not offered by the client's own menu. The client may switch back to online when a game starts.")),
        width,
        |g| {
            g.row(tr("Status shown to friends"), None, |ui| {
                let mut idx = AVAILABILITIES.iter().position(|a| a.0 == current).unwrap_or(usize::MAX);
                let opts: Vec<(usize, &str)> = AVAILABILITIES.iter().enumerate().map(|(k, a)| (k, tr(a.1))).collect();
                if theme::segmented(ui, &mut idx, &opts) {
                    let (value, label) = AVAILABILITIES[idx];
                    run(tr("Chat status"), trf("Status set to {status}", &[("status", &tr(label).to_lowercase())]), move |api| {
                        api.put("/lol-chat/v1/me", &json!({ "availability": value })).map(|_| ())
                    });
                }
            });
        },
    );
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
