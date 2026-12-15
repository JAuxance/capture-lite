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
use crate::cursor::{self, CursorSpec};
use crate::i18n::{tr, trf, trk};
use crate::lcu::{self, api, respawn, tools};
use crate::settings::{CursorStyle, MiniShortcut, Settings};
use crate::theme::{self, p, Kind};
use eframe::egui::{self, pos2, vec2, Align2, Color32, Margin, Rect, Rounding, Sense, Stroke, TextureHandle, Ui};
use egui_phosphor::regular as ic;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Tabs of the page.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Tab {
    /// Windows shown over the game or the client.
    #[default]
    Overlays,
    /// Custom in-game cursor overlay.
    Cursor,
    /// Sounds and countdowns.
    Alerts,
    /// Settings of the game itself.
    Game,
}

const TABS: [(Tab, &str, &str); 4] = [
    (Tab::Overlays, ic::STACK, trk("Overlays")),
    (Tab::Cursor, ic::CURSOR_CLICK, trk("Cursor")),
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
    /// Cached textures for the cursor gallery and custom preview.
    cursor_tex: HashMap<String, TextureHandle>,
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
                    Tab::Cursor => {
                        cursor_tab(ui, width, st, d);
                    }
                    Tab::Alerts => {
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

/// Loads or retrieves a cached egui texture for a rendered cursor bitmap.
fn cursor_texture(ctx: &egui::Context, cache: &mut HashMap<String, TextureHandle>, key: String, render_fn: impl FnOnce() -> cursor::CursorBitmap) -> TextureHandle {
    if let Some(t) = cache.get(&key) {
        return t.clone();
    }
    if cache.len() > 32 {
        cache.clear();
    }
    let bmp = render_fn();
    let img = egui::ColorImage::from_rgba_unmultiplied([bmp.width as usize, bmp.height as usize], &bmp.rgba);
    let tex = ctx.load_texture(&key, img, egui::TextureOptions::LINEAR);
    cache.insert(key, tex.clone());
    tex
}

/// Opens a file dialog to pick a custom `.png`, `.cur`, or `.ico` cursor.
fn pick_custom_cursor(d: &mut Settings) {
    let picked = rfd::FileDialog::new()
        .add_filter(tr("Cursor images"), &["png", "cur", "ico"])
        .pick_file();
    if let Some(path) = picked {
        if let Ok(bytes) = std::fs::read(&path) {
            if let Some(hs) = cursor::parse_cur_hotspot(&bytes) {
                d.cursor_hotspot = hs;
            }
        }
        d.cursor_custom_path = path.to_string_lossy().to_string();
        d.cursor_style = CursorStyle::Custom;
    }
}

/// Custom in-game cursor tab: enable/preview, preset gallery, size, color, custom file.
fn cursor_tab(ui: &mut Ui, width: f32, st: &mut State, d: &mut Settings) {
    let c = p();
    let previewing = cursor::is_previewing();
    if previewing {
        ui.ctx().request_repaint_after(Duration::from_millis(200));
    }
    theme::group(
        ui,
        tr("In-game cursor"),
        Some(tr("Draws a custom cursor over League of Legends without modifying the game or injecting into it (Borderless mode only).")),
        width,
        |g| {
            g.row(tr("Enable custom cursor"), Some(tr("Follows your mouse while League of Legends is in focus")), |ui| {
                theme::toggle(ui, &mut d.cursor_enabled);
            });
            g.row(tr("Test on screen"), Some(tr("10 s live preview over your desktop")), |ui| {
                if previewing {
                    if theme::button(ui, Kind::Secondary, Some(ic::STOP), tr("Stop")).clicked() {
                        cursor::stop_preview();
                    }
                } else if theme::button(ui, Kind::Secondary, Some(ic::PLAY), tr("Preview")).clicked() {
                    cursor::preview();
                }
            });
            if d.cursor_enabled && not_borderless() {
                g.row(tr("LoL is not in Borderless mode"), Some(tr("The cursor overlay cannot show over the game in this window mode.")), |ui| {
                    if theme::button(ui, Kind::Secondary, None, tr("Game settings")).clicked() {
                        st.tab = Tab::Game;
                    }
                });
            }
        },
    );

    // Built-in cursor gallery + Custom card.
    ui.add_space(4.0);
    ui.label(theme::bold(tr("Style"), 14.0));
    ui.add_space(8.0);
    let cols = if width >= 560.0 { 4 } else { 3 };
    let gap = 10.0;
    let card_w = ((width - gap * (cols - 1) as f32) / cols as f32).floor();
    let card_h = 88.0;
    let mut items: Vec<CursorStyle> = CursorStyle::PRESETS.to_vec();
    items.push(CursorStyle::Custom);
    let ctx = ui.ctx().clone();
    for chunk in items.chunks(cols) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for &style in chunk {
                let selected = d.cursor_style == style;
                let (rect, resp) = ui.allocate_exact_size(vec2(card_w, card_h), Sense::click());
                let fill = if selected {
                    c.selected
                } else if resp.hovered() {
                    c.control
                } else {
                    c.group
                };
                let stroke = if selected { c.accent.gamma_multiply(0.85) } else { c.separator };
                ui.painter().rect(rect, Rounding::same(10.0), fill, Stroke::new(1.0_f32, stroke));
                let preview_center = pos2(rect.center().x, rect.top() + 34.0);
                if style == CursorStyle::Custom && d.cursor_custom_path.is_empty() {
                    ui.painter().text(preview_center, Align2::CENTER_CENTER, ic::UPLOAD_SIMPLE, egui::FontId::proportional(24.0), c.text2);
                } else {
                    let key = if style == CursorStyle::Custom {
                        format!("cur:custom:{}:44", d.cursor_custom_path)
                    } else {
                        format!("cur:{style:?}:{:?}:44", d.cursor_color)
                    };
                    let tex = cursor_texture(&ctx, &mut st.cursor_tex, key, || {
                        if style == CursorStyle::Custom {
                            let mut sp = CursorSpec::from_settings(d);
                            sp.size = 44;
                            cursor::render(&sp)
                        } else {
                            cursor::render_preset(style, 44, d.cursor_color)
                        }
                    });
                    let sz = tex.size_vec2();
                    let ir = Rect::from_center_size(preview_center, sz);
                    egui::Image::new((tex.id(), sz)).paint_at(ui, ir);
                }
                ui.painter().text(
                    pos2(rect.center().x, rect.bottom() - 16.0),
                    Align2::CENTER_CENTER,
                    style.label(),
                    egui::FontId::new(12.5, if selected { theme::bold_family() } else { egui::FontFamily::Proportional }),
                    if selected { c.text } else { c.text2 },
                );
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    d.cursor_style = style;
                    if style == CursorStyle::Custom && d.cursor_custom_path.is_empty() {
                        pick_custom_cursor(d);
                    }
                }
            }
        });
        ui.add_space(gap);
    }

    // Appearance: size, color swatches (presets) or file & hotspot (custom).
    ui.add_space(6.0);
    theme::group(ui, tr("Appearance"), None, width, |g| {
        g.row(tr("Size"), None, |ui| {
            ui.label(theme::secondary(format!("{} px", d.cursor_size), 12.5));
            theme::slider(ui, &mut d.cursor_size, 20..=96, false);
        });
        if d.cursor_style != CursorStyle::Custom {
            g.row(tr("Color"), None, |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                for &(rgb, _name) in cursor::SWATCHES.iter().rev() {
                    let active = d.cursor_color == rgb;
                    let (r, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
                    let col = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                    ui.painter().circle_filled(r.center(), 8.5, col);
                    if active {
                        ui.painter().circle_stroke(r.center(), 10.5, Stroke::new(1.8_f32, c.text));
                    } else if resp.hovered() {
                        ui.painter().circle_stroke(r.center(), 10.0, Stroke::new(1.0_f32, c.text2));
                    }
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        d.cursor_color = rgb;
                    }
                }
            });
        } else {
            let file_label = if d.cursor_custom_path.is_empty() {
                tr("No file selected").to_string()
            } else {
                Path::new(&d.cursor_custom_path)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| d.cursor_custom_path.clone())
            };
            g.row(tr("Custom image"), Some(&file_label), |ui| {
                if !d.cursor_custom_path.is_empty() && theme::button(ui, Kind::Secondary, None, tr("Clear")).clicked() {
                    d.cursor_custom_path.clear();
                }
                if theme::button(ui, Kind::Secondary, Some(ic::FOLDER_OPEN), tr("Choose…")).clicked() {
                    pick_custom_cursor(d);
                }
            });
            g.row(tr("Click point"), Some(tr("Exact pixel where clicks register on your custom image")), |ui| {
                if theme::button(ui, Kind::Secondary, None, tr("Center")).clicked() {
                    d.cursor_hotspot = [0.5, 0.5];
                }
                if theme::button(ui, Kind::Secondary, None, tr("Top-left")).clicked() {
                    d.cursor_hotspot = [0.0, 0.0];
                }
            });
            g.row(tr("Hotspot X / Y"), None, |ui| {
                let (box_r, _) = ui.allocate_exact_size(vec2(52.0, 52.0), Sense::hover());
                ui.painter().rect(box_r, Rounding::same(8.0), c.bg, Stroke::new(1.0_f32, c.separator));
                if !d.cursor_custom_path.is_empty() {
                    let key = format!("cur:custom:{}:40", d.cursor_custom_path);
                    let tex = cursor_texture(&ctx, &mut st.cursor_tex, key, || {
                        let mut sp = CursorSpec::from_settings(d);
                        sp.size = 40;
                        cursor::render(&sp)
                    });
                    let sz = tex.size_vec2();
                    let ir = Rect::from_center_size(box_r.center(), sz);
                    egui::Image::new((tex.id(), sz)).paint_at(ui, ir);
                    let hx = ir.left() + d.cursor_hotspot[0].clamp(0.0, 1.0) * ir.width();
                    let hy = ir.top() + d.cursor_hotspot[1].clamp(0.0, 1.0) * ir.height();
                    let cross = Stroke::new(1.2_f32, c.red);
                    ui.painter().hline((hx - 5.0)..=(hx + 5.0), hy, cross);
                    ui.painter().vline(hx, (hy - 5.0)..=(hy + 5.0), cross);
                }
                ui.add_space(6.0);
                let mut hy_pct = (d.cursor_hotspot[1] * 100.0).round() as u32;
                let mut hx_pct = (d.cursor_hotspot[0] * 100.0).round() as u32;
                ui.label(theme::secondary("Y", 12.0));
                if ui.add(egui::DragValue::new(&mut hy_pct).range(0..=100).suffix("%")).changed() {
                    d.cursor_hotspot[1] = hy_pct as f32 / 100.0;
                }
                ui.label(theme::secondary("X", 12.0));
                if ui.add(egui::DragValue::new(&mut hx_pct).range(0..=100).suffix("%")).changed() {
                    d.cursor_hotspot[0] = hx_pct as f32 / 100.0;
                }
            });
        }
    });
}
