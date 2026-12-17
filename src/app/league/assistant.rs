//! Assistant page: what Lookout shows and plays around a game, one tab per
//! family. Overlays (enemy spells panel, players overlay, Mini Lookout),
//! alerts (minimap beep, respawn timer) and the game's own settings the
//! overlays depend on (borderless window mode, settings lock).
//!
//! The page edits two stores: the draft of the app settings, which the app
//! shell applies on the next frame like on the Settings page, and
//! `client.json` (respawn timer), saved immediately like on the Automation
//! page.

use super::toolkit::{self, Fetch, Slot};
use crate::app::{hotkey_row, HOTKEY_MINI};
use crate::i18n::{tr, trf, trk};
use crate::lcu::{self, api, respawn, tools};
use crate::settings::{MiniShortcut, Settings};
use crate::theme::{self, Kind};
use eframe::egui::{self, Margin, Ui};
use egui_phosphor::regular as ic;
use std::path::PathBuf;
use std::time::Duration;

/// Tabs of the page.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Tab {
    /// Windows shown over the game or the client.
    #[default]
    Overlays,
    /// Sounds and countdowns.
    Alerts,
    /// Settings of the game itself.
    Game,
}

const TABS: [(Tab, &str, &str); 3] = [
    (Tab::Overlays, ic::STACK, trk("Overlays")),
    (Tab::Alerts, ic::BELL_RINGING, trk("Alerts")),
    (Tab::Game, ic::GAME_CONTROLLER, trk("Game settings")),
];

/// UI state of the page.
#[derive(Default)]
pub struct State {
    /// Selected tab.
    pub tab: Tab,
    /// Config folder and lock state of the game settings files.
    lock: Fetch<(PathBuf, Option<bool>)>,
}

/// Draws the page. `d` is the draft of the app settings; `capturing` is the
/// hotkey row waiting for a key press, if any.
pub fn ui(ui: &mut Ui, st: &mut State, d: &mut Settings, capturing: &mut Option<usize>) {
    let mut tab = st.tab;
    let tabs = TABS.map(|(t, icon, label)| (t, icon, tr(label)));
    super::widgets::header(ui, super::Page::Assistant, |ui| {
        theme::tabs(ui, &mut tab, &tabs);
    });
    if st.tab != tab {
        // A hotkey row left waiting belongs to the tab just left.
        *capturing = None;
    }
    st.tab = tab;
    let mut cfg = lcu::config::get();
    let before = cfg.clone();
    // After a tab change the content fades in; the header stays still.
    theme::tab_content(ui, |ui| {
        egui::ScrollArea::vertical().id_salt(("assistant", st.tab as u8)).auto_shrink([false, false]).show(ui, |ui| {
            let (width, pad) = theme::column(ui.available_width(), 820.0);
            egui::Frame::none().inner_margin(Margin { left: pad, right: pad, top: 26.0, bottom: 48.0 }).show(ui, |ui| {
                ui.set_width(width);
                match st.tab {
                    Tab::Overlays => {
                        shortcut(ui, width, d, capturing);
                        players_overlay(ui, width, d);
                        spells_panel(ui, width, d, &mut st.tab);
                        mini_lookout(ui, width, d);
                    }
                    Tab::Alerts => {
                        trinket_reminder(ui, width, &mut cfg);
                        minimap_beep(ui, width, d);
                        respawn_timer(ui, width, &mut cfg);
                    }
                    Tab::Game => {
                        window_mode(ui, width);
                        settings_lock(ui, width, st);
                    }
                }
            });
        });
    });
    if cfg != before {
        lcu::config::commit(&before, cfg);
    }
}

/// True when the game's config is known not to be in borderless mode.
fn not_borderless() -> bool {
    #[cfg(windows)]
    {
        crate::overlay::setup::cfg_status().is_some_and(|s| !s.borderless)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Enemy summoner spells panel (the Win32 overlay of `crate::overlay`).
fn spells_panel(ui: &mut Ui, width: f32, d: &mut Settings, tab: &mut Tab) {
    theme::group(
        ui,
        tr("Enemy summoner spells"),
        Some(tr("Click a spell's icon when the enemy uses it: the game time at which it comes back is shown, ready to type in chat (Ionian Boots included, Cosmic Insight assumed if the enemy runs Inspiration). Click again: cancel. Right-click the row: Cosmic Insight yes / no. In game, drag the panel to move it.")),
        width,
        |g| {
            g.row(tr("Show the panel"), Some(tr("Panel over the game to time their spells")), |ui| {
                theme::toggle(ui, &mut d.overlay_enabled);
            });
            if !d.overlay_enabled {
                return;
            }
            g.row(tr("Only while holding Tab"), Some(tr("The panel appears with the scoreboard")), |ui| {
                theme::toggle(ui, &mut d.overlay_flash_tab_only);
            });
            g.row(tr("Size"), None, |ui| {
                theme::segmented(ui, &mut d.overlay_size, &[(0, tr("Small")), (1, tr("Medium")), (2, tr("Large"))]);
            });
            if not_borderless() {
                g.row(tr("LoL is not in Borderless mode"), Some(tr("The panel cannot show over the game in this window mode.")), |ui| {
                    if theme::button(ui, Kind::Secondary, None, tr("Game settings")).clicked() {
                        *tab = Tab::Game;
                    }
                });
            }
            g.row(tr("See the overlay"), Some(tr("15 s preview over the game or the screen")), |ui| {
                if theme::button(ui, Kind::Secondary, None, tr("Preview")).clicked() {
                    crate::overlay::preview();
                }
            });
        },
    );
}

/// The one shortcut of the page: it drives both windows below, so it has a
/// group of its own instead of sitting in one of them.
fn shortcut(ui: &mut Ui, width: f32, d: &mut Settings, capturing: &mut Option<usize>) {
    theme::group(ui, tr("Shortcut"), None, width, |g| {
        hotkey_row(g, tr("Show or hide"), Some(tr("During a game: the players overlay. In the client: Mini Lookout.")), HOTKEY_MINI, &d.hotkey_mini, capturing);
    });
}

/// Players overlay: both teams over the game, on a shortcut.
fn players_overlay(ui: &mut Ui, width: f32, d: &mut Settings) {
    theme::group(
        ui,
        tr("Players overlay"),
        Some(tr("During a game, the shortcut shows both teams over the game: champions, spells, runes, ranks and recent form (borderless mode only). The players are analysed with the settings of the Ongoing game page.")),
        width,
        |g| {
            g.row(tr("Show during the loading screen"), Some(tr("Each player's rank, win rate and stats on their champion appear inside their card while the game loads")), |ui| {
                theme::toggle(ui, &mut d.overlay_loading);
            });
        },
    );
}

/// Mini Lookout: the small always-on-top window for the client.
fn mini_lookout(ui: &mut Ui, width: f32, d: &mut Settings) {
    theme::group(
        ui,
        tr("Mini Lookout"),
        Some(tr("A small window that stays on top, for the client and the champion select: quick switches, planned picks and bans, players.")),
        width,
        |g| {
            g.row(tr("Enable"), Some(tr("Shown and hidden with the shortcut at the top of the page")), |ui| {
                theme::toggle(ui, &mut d.mini_enabled);
            });
            if d.mini_enabled {
                g.row(tr("Show in lobby and champion select"), Some(tr("Opens by itself in the lobby and champion select, and closes in game")), |ui| {
                    theme::toggle(ui, &mut d.mini_auto_show);
                });
                g.row(tr("See it now"), None, |ui| {
                    if theme::button(ui, Kind::Secondary, None, tr("Show")).clicked() {
                        crate::mini::show_mini();
                    }
                });
                g.row(tr("Shortcuts"), Some(tr("Switches and quick actions shown in Mini Lookout")), |ui| {
                    if d.mini_shortcuts != MiniShortcut::defaults()
                        && theme::button(ui, Kind::Secondary, None, tr("Reset")).clicked()
                    {
                        d.mini_shortcuts = MiniShortcut::defaults();
                    }
                });
                let len = d.mini_shortcuts.len();
                let mut move_up: Option<usize> = None;
                let mut move_down: Option<usize> = None;
                let mut remove: Option<usize> = None;
                for (i, item) in d.mini_shortcuts.iter().copied().enumerate() {
                    let kind_label = if item.is_action() { tr("Action") } else { tr("Switch") };
                    g.row(item.label(), Some(kind_label), |ui| {
                        if theme::icon_button(ui, ic::X, false, tr("Remove")).clicked() {
                            remove = Some(i);
                        }
                        if ui.add_enabled_ui(i + 1 < len, |ui| theme::icon_button(ui, ic::ARROW_DOWN, false, tr("Move down"))).inner.clicked() {
                            move_down = Some(i);
                        }
                        if ui.add_enabled_ui(i > 0, |ui| theme::icon_button(ui, ic::ARROW_UP, false, tr("Move up"))).inner.clicked() {
                            move_up = Some(i);
                        }
                    });
                }
                if let Some(i) = move_up {
                    d.mini_shortcuts.swap(i - 1, i);
                } else if let Some(i) = move_down {
                    d.mini_shortcuts.swap(i, i + 1);
                } else if let Some(i) = remove {
                    d.mini_shortcuts.remove(i);
                }
                let available: Vec<MiniShortcut> = MiniShortcut::ALL.iter().copied().filter(|s| !d.mini_shortcuts.contains(s)).collect();
                if !available.is_empty() {
                    g.row(tr("Add shortcut"), None, |ui| {
                        egui::ComboBox::from_id_salt("mini_add_shortcut")
                            .selected_text(tr("Choose…"))
                            .show_ui(ui, |ui| {
                                for item in available {
                                    let label = format!("{}  {}", item.icon(), item.label());
                                    if ui.selectable_label(false, label).clicked() {
                                        d.mini_shortcuts.push(item);
                                    }
                                }
                            });
                    });
                }
            }
        },
    );
}

/// In-game trinket swap reminder settings for all 5 roles (adapted per champion).
fn trinket_reminder(ui: &mut Ui, width: f32, cfg: &mut lcu::config::Config) {
    let t = &mut cfg.trinket;
    let any_on = t.support_oracle || t.adc_farsight || t.jungle_oracle || t.mid || t.top;
    theme::group(
        ui,
        tr("Trinket reminder"),
        Some(tr("Compact alert at top-left when it is time to swap your yellow ward. Hides as soon as you buy it.")),
        width,
        |g| {
            g.row(tr("Support"), Some(tr("Oracle Lens once your support item quest finishes")), |ui| {
                theme::toggle(ui, &mut t.support_oracle);
            });
            g.row(tr("ADC"), Some(tr("Farsight Alteration at level 9")), |ui| {
                theme::toggle(ui, &mut t.adc_farsight);
            });
            g.row(tr("Jungle"), Some(tr("Oracle Lens before first objectives (skips Lee Sin, Jax and Fiddlesticks)")), |ui| {
                theme::toggle(ui, &mut t.jungle_oracle);
            });
            g.row(tr("Mid"), Some(tr("Oracle Lens on assassins and roamers, Farsight Alteration on mages at level 9")), |ui| {
                theme::toggle(ui, &mut t.mid);
            });
            g.row(tr("Top"), Some(tr("Oracle Lens on flankers, Farsight on tanks and ranged (splitpushers keep yellow)")), |ui| {
                theme::toggle(ui, &mut t.top);
            });
            if any_on {
                g.row(tr("Beep sound"), Some(tr("Plays a short subtle sound when the alert appears")), |ui| {
                    theme::toggle(ui, &mut t.sound);
                });
                #[cfg(windows)]
                g.row(tr("Preview"), None, |ui| {
                    if theme::button(ui, Kind::Secondary, None, tr("Farsight Alteration")).clicked() {
                        crate::overlay::trinket::preview(crate::overlay::trinket::Trinket::Farsight);
                    }
                    if theme::button(ui, Kind::Secondary, None, tr("Oracle Lens")).clicked() {
                        crate::overlay::trinket::preview(crate::overlay::trinket::Trinket::OracleLens);
                    }
                });
            }
        },
    );
}

/// Minimap beep: a regular sound during games.
fn minimap_beep(ui: &mut Ui, width: f32, d: &mut Settings) {
    theme::group(ui, tr("Minimap beep"), None, width, |g| {
        g.row(tr("Play the beep"), Some(tr("Regular reminder to look at the map")), |ui| {
            theme::toggle(ui, &mut d.map_beep_enabled);
        });
        if d.map_beep_enabled {
            g.row(tr("Interval"), None, |ui| {
                ui.label(theme::secondary(format!("{} s", d.map_beep_interval_s), 12.5));
                theme::slider(ui, &mut d.map_beep_interval_s, 3..=60, false);
            });
            g.row(tr("Volume"), None, |ui| {
                if theme::button(ui, Kind::Secondary, None, tr("Test")).clicked() {
                    crate::beep::play_test(d.map_beep_volume);
                }
                theme::slider(ui, &mut d.map_beep_volume, 0.0..=1.0, false);
            });
        }
    });
}

/// Respawn timer card, with the live countdown during games.
fn respawn_timer(ui: &mut Ui, width: f32, cfg: &mut lcu::config::Config) {
    let connected = lcu::shared().conn == lcu::Conn::Connected;
    let r = &mut cfg.respawn;
    let live = if connected && r.enabled { respawn::status() } else { None };
    if live.is_some() {
        ui.ctx().request_repaint_after(Duration::from_millis(200));
    }
    theme::group(ui, tr("Respawn timer"), Some(tr("Read from the game's own local data API while a game is running.")), width, |g| {
        g.row(tr("Track respawn time"), Some(tr("Counts down to your respawn while you are dead")), |ui| {
            theme::toggle(ui, &mut r.enabled);
        });
        if r.enabled {
            g.row(tr("Notify on respawn"), Some(tr("Shows a notification in Lookout when you are back")), |ui| {
                theme::toggle(ui, &mut r.notify);
            });
        }
        if let Some((left, total)) = live {
            g.row(&trf("Respawn in {n} s", &[("n", &(left.ceil() as u32))]), Some(&trf("Death timer: {n} s", &[("n", &(total.round() as u32))])), |_| {});
        }
    });
}

/// Window mode of the game: only reported, and fixed on a click with the
/// game closed.
/// True while the game runs. Asked at most once a second: it walks the whole
/// process list, too much for every frame.
#[cfg(windows)]
fn game_open() -> bool {
    use std::sync::Mutex;
    use std::time::Instant;
    static LAST: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap();
    match *last {
        Some((at, open)) if at.elapsed() < Duration::from_secs(1) => open,
        _ => {
            // Process name of the game client (data, matched as is).
            let open = crate::games::pid_of("league of legends.exe").is_some();
            *last = Some((Instant::now(), open));
            open
        }
    }
}

fn window_mode(ui: &mut Ui, width: f32) {
    theme::group(
        ui,
        tr("Window mode"),
        Some(tr("The overlays only show when the game runs in \"Borderless\" window mode. Lookout changes this game setting only when you click Fix, with the game closed, and cannot change it while the game settings are locked.")),
        width,
        |g| {
            #[cfg(windows)]
            {
                use crate::overlay::setup;
                let game_open = game_open();
                match setup::cfg_status() {
                    Some(s) if s.borderless => {
                        g.row(tr("Borderless mode"), Some(tr("The game is in Borderless mode: the overlays can show over it.")), |ui| {
                            ui.label(egui::RichText::new(ic::CHECK_CIRCLE).size(20.0).color(theme::p().green));
                        });
                    }
                    Some(_) => {
                        let base = tr("The overlay only shows in this mode. In LoL: Options › Video › Window mode › Borderless.");
                        let h = if game_open { trf("{base} Close the game so Lookout can fix this setting.", &[("base", &base)]) } else { base.to_string() };
                        g.row(tr("LoL is not in Borderless mode"), Some(&h), |ui| {
                            if ui.add_enabled_ui(!game_open, |ui| theme::button(ui, Kind::Secondary, None, tr("Fix"))).inner.clicked() {
                                setup::fix(crate::lol_config::ensure_borderless);
                            }
                        });
                    }
                    None => {
                        g.row(tr("Borderless mode"), Some(tr("Not checked yet: the game's settings file was not found.")), |_| {});
                    }
                }
                if let Some(msg) = setup::fix_result() {
                    g.row(tr("LoL settings"), Some(&msg), |_| {});
                }
            }
            #[cfg(not(windows))]
            let _ = g;
        },
    );
}

/// Lock of the game settings files (read-only flag).
fn settings_lock(ui: &mut Ui, width: f32, st: &mut State) {
    let on = toolkit::connected();
    if on {
        st.lock.ensure(toolkit::conn_key(), |api| {
            let dir = tools::config_dir(&tools::install_dir(api)?, &tools::region());
            let locked = tools::settings_locked(&dir);
            Ok((dir, locked))
        });
    }
    theme::group(
        ui,
        tr("Settings lock"),
        Some(tr("Locking makes PersistedSettings.json and game.cfg read-only, so the game cannot change your settings (useful when several accounts share a computer). Unlock before changing settings in game, or they will not be kept.")),
        width,
        |g| {
            let slot = if on { st.lock.get() } else { Slot::Idle };
            let (sub, state) = match &slot {
                Slot::Ready(v) => match v.1 {
                    Some(locked) => {
                        let dir = v.0.display();
                        let text = if locked { trf("Locked · {dir}", &[("dir", &dir)]) } else { trf("Not locked · {dir}", &[("dir", &dir)]) };
                        (text, Some(locked))
                    }
                    None => (trf("No settings file yet in {dir}", &[("dir", &v.0.display())]), None),
                },
                Slot::Loading => (tr("Checking…").to_string(), None),
                Slot::Failed(e) => (trf("Unavailable: {e}", &[("e", e)]), None),
                Slot::Idle => (tr("Needs the connection to the League client").to_string(), None),
            };
            g.row(tr("Lock the game settings"), Some(&sub), |ui| {
                let mut locked = state.unwrap_or(false);
                let enabled = state.is_some() && !matches!(slot, Slot::Loading);
                if ui.add_enabled_ui(enabled, |ui| theme::toggle(ui, &mut locked)).inner.changed() {
                    st.lock.load(toolkit::conn_key(), move |api| {
                        let dir = tools::config_dir(&tools::install_dir(api)?, &tools::region());
                        tools::set_settings_locked(&dir, locked).map_err(|e| api::Error::Net(e.to_string()))?;
                        lcu::toast(false, if locked { tr("Game settings locked") } else { tr("Game settings unlocked") });
                        Ok((dir.clone(), tools::settings_locked(&dir)))
                    });
                }
            });
        },
    );
}
