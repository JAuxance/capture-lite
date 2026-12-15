//! Lookout's two small windows, both on top of the others and shown without
//! taking the focus (the game keeps the keyboard):
//! - Mini Lookout, for the client and the champion select (quick switches,
//!   planned picks and bans, players). It can open by itself in champion
//!   select.
//! - The players overlay, shown over a game: both teams with rank and form.
//!
//! The shortcut (F7 by default) toggles the players overlay during a game
//! and Mini Lookout otherwise.
//!
//! Both are egui viewports drawn by `app::league::mini`, but their
//! visibility goes through Win32 on their HWND (found by title), like the
//! main window in `window`: during a game the main window is hidden and
//! stops painting, and a hidden egui viewport never shows itself again.
//! Showing a window repaints it, so the viewport wakes up on its own.

use crate::recorder::{self, Action, Shared as RecorderShared};
use crate::settings::{MiniShortcut, Settings};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Live snapshot of the app state read by Mini Lookout (which runs in a
/// deferred viewport and cannot borrow `App`).
#[derive(Clone, Debug)]
pub struct AppState {
    pub shortcuts: Vec<MiniShortcut>,
    pub auto_record: bool,
    pub mic: bool,
    pub map_beep_enabled: bool,
    pub overlay_enabled: bool,
    pub coach_enabled: bool,
    pub recording: bool,
    pub buffering: bool,
    pub coach_code: String,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            shortcuts: MiniShortcut::defaults(),
            auto_record: true,
            mic: false,
            map_beep_enabled: false,
            overlay_enabled: false,
            coach_enabled: false,
            recording: false,
            buffering: false,
            coach_code: String::new(),
        }
    }
}

/// Command sent from Mini Lookout to the main `App` to persist a setting change.
#[derive(Clone, Debug)]
pub enum MiniCmd {
    SetAutoRecord(bool),
    SetMic(bool),
    SetMinimapBeep(bool),
    SetEnemySpells(bool),
    SetCoachMode(bool),
    SetShortcuts(Vec<MiniShortcut>),
}

static APP_STATE: Mutex<Option<AppState>> = Mutex::new(None);
static CMDS: Mutex<Vec<MiniCmd>> = Mutex::new(Vec::new());
static RECORDER: Mutex<Option<RecorderShared>> = Mutex::new(None);
static MAIN_CTX: Mutex<Option<eframe::egui::Context>> = Mutex::new(None);

/// Binds the recorder and main egui context once at startup so Mini Lookout
/// can trigger recordings/clips directly and wake the main window when needed.
pub fn bind(shared: RecorderShared, ctx: eframe::egui::Context) {
    *RECORDER.lock().unwrap_or_else(|e| e.into_inner()) = Some(shared);
    *MAIN_CTX.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctx);
}

/// Syncs the live app state for Mini Lookout (called every frame by `App`).
pub fn sync_app(s: &Settings, recording: bool, buffering: bool, coach_code: &str) {
    // Do not overwrite optimistic local state while commands are still queued.
    if !CMDS.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
        return;
    }
    let mut g = APP_STATE.lock().unwrap_or_else(|e| e.into_inner());
    *g = Some(AppState {
        shortcuts: s.mini_shortcuts.clone(),
        auto_record: s.auto_record,
        mic: s.mic,
        map_beep_enabled: s.map_beep_enabled,
        overlay_enabled: s.overlay_enabled,
        coach_enabled: s.coach_enabled,
        recording,
        buffering,
        coach_code: coach_code.to_string(),
    });
}

/// Current snapshot of app state for Mini Lookout.
pub fn app_state() -> AppState {
    let mut st = APP_STATE.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    // Always read fresh recording / buffering status straight from the recorder
    // so it stays accurate even while the main window is hidden.
    if let Some(rec) = RECORDER.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        if let Ok(r) = rec.lock() {
            st.recording = r.recording.is_some();
            st.buffering = r.buffer_started.is_some();
        }
    }
    st
}

/// Sends a setting command from Mini Lookout to the main `App`, updating the
/// local mirror immediately so switches respond without lag.
pub fn send_cmd(cmd: MiniCmd) {
    {
        let mut g = APP_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let st = g.get_or_insert_with(AppState::default);
        match &cmd {
            MiniCmd::SetAutoRecord(v) => st.auto_record = *v,
            MiniCmd::SetMic(v) => st.mic = *v,
            MiniCmd::SetMinimapBeep(v) => st.map_beep_enabled = *v,
            MiniCmd::SetEnemySpells(v) => st.overlay_enabled = *v,
            MiniCmd::SetCoachMode(v) => st.coach_enabled = *v,
            MiniCmd::SetShortcuts(list) => st.shortcuts = list.clone(),
        }
    }
    CMDS.lock().unwrap_or_else(|e| e.into_inner()).push(cmd);
    if let Some(ctx) = MAIN_CTX.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        ctx.request_repaint();
    }
}

/// Drains pending commands from Mini Lookout (called every frame by `App`).
pub fn take_cmds() -> Vec<MiniCmd> {
    std::mem::take(&mut *CMDS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Dispatches a recorder action (`ToggleRecord` / `SaveReplay`) directly from
/// Mini Lookout, even when the main window is hidden.
pub fn dispatch_recorder(action: Action) {
    if let Some(shared) = RECORDER.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        recorder::dispatch_async(&shared, action);
    }
}

/// A window controlled through Win32.
pub struct Panel {
    /// Window title (also how its HWND is found).
    pub title: &'static str,
    /// Win32 handle, 0 until found.
    hwnd: AtomicIsize,
    /// Shown automatically (hidden again when the phase ends).
    auto_shown: AtomicBool,
}

/// Mini Lookout.
pub static MINI: Panel = Panel::new("Lookout mini");
/// Players overlay of the game.
pub static PLAYERS: Panel = Panel::new("Lookout players");
/// Stats inside the champion cards of the loading screen.
pub static CARDS: Panel = Panel::new("Lookout loading");
/// Size of the players overlay, in points, before it is fitted to the screen.
pub const PLAYERS_SIZE: [f32; 2] = [1440.0, 652.0];

impl Panel {
    const fn new(title: &'static str) -> Self {
        Panel { title, hwnd: AtomicIsize::new(0), auto_shown: AtomicBool::new(false) }
    }

    /// HWND of the window, looked up by title the first time.
    fn hwnd(&self) -> Option<isize> {
        let h = self.hwnd.load(Ordering::Relaxed);
        if h != 0 && win::exists(h) {
            return Some(h);
        }
        let h = win::find(self.title)?;
        self.hwnd.store(h, Ordering::Relaxed);
        win::no_activate(h);
        crate::window::color_title_bar(h, crate::theme::is_dark());
        Some(h)
    }

    /// True when the window is on screen.
    pub fn visible(&self) -> bool {
        self.hwnd().is_some_and(win::visible)
    }

    /// Shows the window above the others, without taking the focus.
    pub fn show(&self) {
        self.auto_shown.store(false, Ordering::Relaxed);
        if let Some(h) = self.hwnd() {
            // Its saved place may be on a screen that is no longer there.
            win::bring_on_screen(h);
            win::show(h);
        }
    }

    /// Shows the window centered on the screen of the window in front (the
    /// game), at `size` points or less to fit that screen.
    fn show_centered(&self, size: [f32; 2]) {
        self.auto_shown.store(false, Ordering::Relaxed);
        if let Some(h) = self.hwnd() {
            win::fit_on_foreground_screen(h, size);
            win::show(h);
        }
    }

    /// Shows the window over the game window, cut down to the ten card
    /// panels. False while the game has no window yet or is not in front.
    fn show_over_game(&self) -> bool {
        let (Some(h), Some(area)) = (self.hwnd(), win::game_area()) else { return false };
        let slots = CUTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        win::place_cut(h, area, &slots);
        if !win::visible(h) {
            win::show(h);
        }
        true
    }

    /// Hides the window.
    pub fn hide(&self) {
        self.auto_shown.store(false, Ordering::Relaxed);
        if let Some(h) = self.hwnd() {
            win::hide(h);
        }
    }
}

/// Mini Lookout is on (its viewport exists).
static MINI_ENABLED: AtomicBool = AtomicBool::new(false);
/// Show Mini Lookout by itself in champion select.
static AUTO_SHOW: AtomicBool = AtomicBool::new(false);
/// Show the players overlay by itself during the loading screen.
static LOADING: AtomicBool = AtomicBool::new(true);
/// Last outer position of Mini Lookout and when it was reached, waiting to
/// be saved.
static MOVED: Mutex<Option<([f32; 2], Instant)>> = Mutex::new(None);
/// How long Mini Lookout must stay in place before its position is saved: a
/// drag moves it on every frame, and each save writes the settings.
const SETTLE: Duration = Duration::from_millis(500);

/// The shortcut, as shown to the user.
static HOTKEY: Mutex<String> = Mutex::new(String::new());

/// Settings in effect (called by the main window every frame).
pub fn configure(mini_enabled: bool, auto_show: bool, loading: bool, hotkey: &str) {
    LOADING.store(loading, Ordering::Relaxed);
    MINI_ENABLED.store(mini_enabled, Ordering::Relaxed);
    AUTO_SHOW.store(auto_show, Ordering::Relaxed);
    let mut k = HOTKEY.lock().unwrap_or_else(|e| e.into_inner());
    if *k != hotkey {
        *k = hotkey.to_string();
    }
}

/// The shortcut ("F7"), empty when there is none.
pub fn hotkey() -> String {
    HOTKEY.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Mini Lookout is on.
pub fn mini_enabled() -> bool {
    MINI_ENABLED.load(Ordering::Relaxed)
}

/// Called by Mini Lookout when its position changed.
pub fn moved(pos: [f32; 2]) {
    *MOVED.lock().unwrap_or_else(|e| e.into_inner()) = Some((pos, Instant::now()));
}

/// Position to save, once it has settled (`Ok`, given once), or how long to
/// wait before asking again while it is still moving (`Err`).
pub fn take_moved() -> Option<Result<[f32; 2], Duration>> {
    let mut m = MOVED.lock().unwrap_or_else(|e| e.into_inner());
    let (pos, at) = (*m)?;
    let since = at.elapsed();
    if since < SETTLE {
        return Some(Err(SETTLE - since));
    }
    *m = None;
    Some(Ok(pos))
}

/// Colors the title bar of Mini Lookout for the theme (the others have
/// none). Its window is only looked up if it was already found.
pub fn title_bars(dark: bool) {
    let h = MINI.hwnd.load(Ordering::Relaxed);
    if h != 0 && win::exists(h) {
        crate::window::color_title_bar(h, dark);
    }
}

/// The ten champion cards of the loading screen in a game window of `w` by
/// `h`, as `[x, y, width, height]`: five on top, then five below. The game
/// lays them out on a 1024 by 768 canvas scaled to the window's height and
/// centered, whatever the window's width.
pub fn card_rects(w: f32, h: f32) -> [[f32; 4]; 10] {
    // Measured on a 2560 by 1440 recording of the loading screen, adjusted so
    // the stats band stays horizontally centered inside each champion card.
    const LEFT: f32 = -6.5;
    const PITCH: f32 = 210.5;
    const CARD: [f32; 2] = [186.0, 331.0];
    const ROWS: [f32; 2] = [45.0, 419.0];
    let s = h / 768.0;
    let x0 = (w - 1024.0 * s) / 2.0;
    let mut out = [[0.0; 4]; 10];
    for (i, r) in out.iter_mut().enumerate() {
        *r = [x0 + (LEFT + PITCH * (i % 5) as f32) * s, ROWS[i / 5] * s, CARD[0] * s, CARD[1] * s];
    }
    out
}

/// The game being loaded has the ten cards the stats are made for: two teams
/// of five (not Arena, not a smaller custom game).
fn cards_ready() -> bool {
    crate::lcu::ongoing::view().loading_cards().is_some()
}

/// The shapes drawn over the cards, in pixels of the window, as `[x, y,
/// width, height, corner radius]`: the only parts of it that are kept. Set by
/// the page on every frame it draws.
static CUTS: Mutex<Vec<[i32; 5]>> = Mutex::new(Vec::new());

/// Tells the window which rounded rectangles it draws in (see [`CUTS`]).
pub fn set_card_cuts(cuts: Vec<[i32; 5]>) {
    *CUTS.lock().unwrap_or_else(|e| e.into_inner()) = cuts;
}

/// Client phases where Mini Lookout is allowed: lobby (including queue and
/// ready check) and champion select.
fn mini_phase_allowed(phase: &str) -> bool {
    matches!(phase, "Lobby" | "Matchmaking" | "ReadyCheck" | "ChampSelect")
}

/// Mini Lookout can be on screen right now: in lobby or champion select, and
/// never while a game is running.
fn mini_allowed(phase: &str) -> bool {
    mini_phase_allowed(phase) && !game_running(phase)
}

/// Shows Mini Lookout if the client is currently in lobby or champion select.
pub fn show_mini() {
    let phase = crate::lcu::snapshot().phase().to_string();
    if mini_enabled() && mini_allowed(&phase) {
        MINI.show();
    }
}

/// A game is running (according to the client).
fn in_game(phase: &str) -> bool {
    matches!(phase, "GameStart" | "InProgress" | "Reconnect")
}

/// The game process exists. Looked up at most every two seconds: it walks
/// the whole process list.
fn game_process() -> bool {
    static LAST: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    match *last {
        Some((at, on)) if at.elapsed() < Duration::from_secs(2) => on,
        _ => {
            // Process name of the game client (data, matched as is).
            let on = crate::games::pid_of("league of legends.exe").is_some();
            *last = Some((Instant::now(), on));
            on
        }
    }
}

/// A game is running, whoever says so: the client's phase, the game's own
/// API or its process. The client alone is not enough: it can be closed
/// during the game ("close client during game") or lose its connection, and
/// the shortcut then did nothing.
fn game_running(phase: &str) -> bool {
    in_game(phase) || crate::lol::live().is_some() || game_process()
}

/// Line in `overlay.log`, next to the spell panel's: the windows are hidden
/// behind a fullscreen game, a log is the only way to see what happened.
fn log(line: &str) {
    use std::io::Write;
    let path = crate::paths::get().capture_log.with_file_name("overlay.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} {line}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
    }
}

/// The shortcut: the players overlay during a game, Mini Lookout otherwise.
pub fn toggle() {
    // The key reaches us twice in a game (registered hotkey and keyboard
    // poll, see `spawn_watcher`): one press toggles once.
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
            return;
        }
        *last = Some(Instant::now());
    }
    let phase = crate::lcu::snapshot().phase().to_string();
    let game = game_running(&phase);
    let panel = if game { &PLAYERS } else { &MINI };
    if !game && !mini_enabled() {
        log(&format!("shortcut: no game (phase {phase}) and Mini Lookout is off, nothing to show"));
        return;
    }
    let found = panel.hwnd().is_some();
    let was = panel.visible();
    if was {
        panel.hide();
    } else if game {
        PLAYERS.show_centered(PLAYERS_SIZE);
    } else if mini_allowed(&phase) {
        MINI.show();
    } else {
        log(&format!("shortcut: Mini Lookout only shows in lobby or champion select (phase {phase})"));
        return;
    }
    log(&format!(
        "shortcut: {} phase={phase} game_api={} window_found={found} {}",
        panel.title,
        crate::lol::live().is_some(),
        if was { "hidden" } else { "shown" }
    ));
}

/// The shortcut ("F7", "Ctrl+Shift+K") is held right now, with exactly its
/// modifiers: Shift+F7 is not F7, like for the registered hotkey. False for
/// a key the poll does not know.
fn shortcut_down(hotkey: &str) -> bool {
    let (mut key, mut mods) = (None, [false; 3]);
    for part in hotkey.split('+').map(|p| p.trim().to_uppercase()) {
        match part.as_str() {
            "CTRL" | "CONTROL" => mods[0] = true,
            "SHIFT" => mods[1] = true,
            "ALT" => mods[2] = true,
            p => key = key_code(p),
        }
    }
    let Some(key) = key else { return false };
    win::key_down(key) && [0x11, 0x10, 0x12].iter().zip(mods).all(|(&vk, wanted)| win::key_down(vk) == wanted)
}

/// Virtual key of a key name as the settings store it (egui's key names).
fn key_code(name: &str) -> Option<i32> {
    Some(match name {
        "INSERT" => 0x2D,
        "DELETE" => 0x2E,
        "HOME" => 0x24,
        "END" => 0x23,
        "PAGEUP" => 0x21,
        "PAGEDOWN" => 0x22,
        "SPACE" => 0x20,
        "TAB" => 0x09,
        "ENTER" => 0x0D,
        "BACKSPACE" => 0x08,
        "ESCAPE" => 0x1B,
        "UP" | "ARROWUP" => 0x26,
        "DOWN" | "ARROWDOWN" => 0x28,
        "LEFT" | "ARROWLEFT" => 0x25,
        "RIGHT" | "ARROWRIGHT" => 0x27,
        p if p.len() >= 2 && p.starts_with('F') => p[1..].parse::<i32>().ok().filter(|n| (1..=24).contains(n)).map(|n| 0x6F + n)?,
        p if p.len() == 1 && p.as_bytes()[0].is_ascii_alphanumeric() => p.as_bytes()[0] as i32,
        _ => return None,
    })
}

/// Why the loading screen is over, according to the game's API, or `None`
/// while it may still be up. `first` is the first game time the API gave
/// for this game, `live` its latest reading (`None` once it has been silent
/// for 5 s, see [`crate::lol::live`]).
///
/// The API answers as soon as this player has loaded, while the loading
/// screen stays up for the others with the clock still (at 0). The poller
/// reads it four times a second during that time, so any of these signs is
/// seen within about half a second of the start:
/// - the clock moved since the first reading (a still clock reads the very
///   same value);
/// - the game sent its "GameStart" event, with the clock past its start;
/// - the clock is already well past 0: Lookout started, or the client
///   reconnected, in a running game;
/// - the API answered, then went silent: the game is starting (a load spike)
///   or gone, the stats must not wait for it over the game.
fn loading_over(first: Option<f64>, live: Option<&crate::lol::LiveSnapshot>) -> Option<&'static str> {
    let Some(s) = live else { return first.map(|_| "game API silent") };
    if first.is_some_and(|f| s.game_time - f > 0.1) {
        Some("clock running")
    } else if s.game_start && s.game_time >= 0.5 {
        Some("GameStart event")
    } else if s.game_time > 3.0 {
        Some("game already running")
    } else {
        None
    }
}

/// Watches the gameflow phase: Mini Lookout opens when a champion select
/// starts (setting) and closes after it if it opened that way; the loading
/// screen stats show over the game's cards (setting) and close when the
/// game starts, or when it ends.
///
/// During a game it also reads the shortcut's key state itself (a plain read,
/// like the spell panel does for Tab; nothing is sent to the game): a
/// registered hotkey does not always reach us while the game is in front.
pub fn spawn_watcher() {
    std::thread::spawn(|| {
        let (mut was_allowed, mut was_game) = (false, false);
        // The loading screen of this game has not been handled yet.
        let mut loading_armed = false;
        let mut loading_since: Option<Instant> = None;
        // First game time the game's API gave for this game (see
        // `loading_over`).
        let mut first_clock: Option<f64> = None;
        // The loading screen stats were shown on the last pass.
        let mut cards_on = false;
        let mut key_down = false;
        let mut slow = Instant::now();
        loop {
            // Fast while a game runs (key poll), slow otherwise.
            std::thread::sleep(Duration::from_millis(if was_game { 30 } else { 250 }));
            if was_game {
                let down = shortcut_down(&hotkey());
                if down && !key_down {
                    toggle();
                }
                key_down = down;
                if slow.elapsed() < Duration::from_millis(250) {
                    continue;
                }
            }
            slow = Instant::now();
            let phase = crate::lcu::snapshot().phase().to_string();
            let game = game_running(&phase);
            let allowed = mini_phase_allowed(&phase) && !game;
            if (!mini_enabled() || !allowed) && MINI.visible() {
                MINI.hide();
            } else if allowed && !was_allowed && mini_enabled() && AUTO_SHOW.load(Ordering::Relaxed) && !MINI.visible() {
                MINI.show();
                MINI.auto_shown.store(true, Ordering::Relaxed);
            }
            if game && !was_game {
                loading_armed = true;
                loading_since = None;
                first_clock = None;
            }
            if was_game && !game {
                PLAYERS.hide();
                CARDS.hide();
                cards_on = false;
                loading_armed = false;
            }
            if game {
                // The game's API already answers once this player has loaded,
                // while the loading screen stays up for the others (its clock
                // stays still). See `loading_over` for when it is over.
                let live = crate::lol::live();
                if let Some(s) = &live {
                    if first_clock.is_none() && loading_armed {
                        log(&format!("loading screen: game API answers (game time {:.1}, GameStart {})", s.game_time, s.game_start));
                    }
                    first_clock.get_or_insert(s.game_time);
                }
                if loading_armed {
                    if let Some(why) = loading_over(first_clock, live.as_ref()) {
                        loading_armed = false;
                        let clock = live.as_ref().map_or("none".to_string(), |s| format!("{:.1}", s.game_time));
                        log(&format!("game started ({why}, game time {clock}): card stats hidden"));
                    }
                }
                // Loading screen: the client is in game (both teams are known
                // from there on) and the game has not started yet.
                let mut loading = loading_armed && phase == "InProgress" && LOADING.load(Ordering::Relaxed) && cards_ready();
                // The game's API is the only sign that the game started: if
                // it fails, the stats must not stay over the game. Before it
                // ever answered, only this player is still loading (the API
                // comes up as soon as they are done), which is short; after,
                // the others may take long but the clock will tell.
                let limit = if first_clock.is_some() { 240 } else { 120 };
                if loading && loading_since.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(limit) {
                    loading_armed = false;
                    loading = false;
                    log(&format!("loading screen: still no start from the game's API after {limit} s (answered: {}), card stats hidden", first_clock.is_some()));
                }
                // Placed again on every pass: the game window appears late
                // and changes size once while it starts. Not over the players
                // table, and not over another program (`show_over_game` is
                // false when the game is not in front).
                let on = loading && !PLAYERS.visible() && CARDS.show_over_game();
                if on && !cards_on {
                    log("loading screen: card stats shown");
                }
                // Hidden on every pass where they must not show, not only when
                // the window says it is visible: showing is asynchronous, a
                // show still on its way when the game starts would otherwise
                // land after the last hide.
                if !on && (cards_on || CARDS.visible()) {
                    CARDS.hide();
                }
                cards_on = on;
            }
            // The game regularly puts itself back on top of the topmost
            // windows (like the in-game overlay, see `overlay`): re-assert.
            // The repaint request covers a window shown while the main
            // window is hidden and no longer drives the frames.
            // Mini Lookout has no window while it is off: looking for it would
            // walk every window of the desktop four times a second.
            for panel in [&MINI, &PLAYERS, &CARDS] {
                if std::ptr::eq(panel, &MINI) && !mini_enabled() {
                    continue;
                }
                if let Some(h) = panel.hwnd().filter(|h| win::visible(*h)) {
                    win::keep_on_top(h);
                    win::repaint(h);
                }
            }
            was_allowed = allowed;
            was_game = game;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{loading_over, mini_phase_allowed};
    use crate::lol::LiveSnapshot;
    use std::time::Instant;

    fn at(game_time: f64, game_start: bool) -> LiveSnapshot {
        LiveSnapshot { game_time, at: Instant::now(), my_team: String::new(), players: Vec::new(), game_start }
    }

    /// The loading screen lasts while the clock stays still, and ends on the
    /// first reading that shows the game running, whatever the sign.
    #[test]
    fn loading_ends_on_the_first_sign_of_the_game() {
        // Not answering yet, or answering on the loading screen.
        assert_eq!(loading_over(None, None), None);
        assert_eq!(loading_over(Some(0.0), Some(&at(0.0, false))), None);
        assert_eq!(loading_over(Some(0.0), Some(&at(0.0, true))), None);
        // A single reading with the clock running is enough.
        assert_eq!(loading_over(Some(0.0), Some(&at(0.3, false))), Some("clock running"));
        // First reading after the start: the event, or a clock well past 0.
        assert_eq!(loading_over(Some(0.8), Some(&at(0.8, true))), Some("GameStart event"));
        assert_eq!(loading_over(Some(0.8), Some(&at(0.8, false))), None);
        assert_eq!(loading_over(Some(912.0), Some(&at(912.0, false))), Some("game already running"));
        // Answered, then silent: not left waiting over the game.
        assert_eq!(loading_over(Some(0.0), None), Some("game API silent"));
    }

    #[test]
    fn mini_only_allowed_in_lobby_and_champ_select() {
        for phase in ["Lobby", "Matchmaking", "ReadyCheck", "ChampSelect"] {
            assert!(mini_phase_allowed(phase), "{phase} should allow Mini Lookout");
        }
        for phase in ["", "None", "GameStart", "InProgress", "Reconnect", "WaitingForStats", "PreEndOfGame", "EndOfGame"] {
            assert!(!mini_phase_allowed(phase), "{phase} should hide Mini Lookout");
        }
    }
}

#[cfg(windows)]
mod win {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTOPRIMARY};
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    /// Window of this process with that exact title. Another program may own
    /// a window with the same title: it must never be the one we restyle.
    pub fn find(title: &str) -> Option<isize> {
        struct Search {
            title: Vec<u16>,
            found: HWND,
        }
        unsafe extern "system" fn each(h: HWND, lp: isize) -> i32 {
            let s = &mut *(lp as *mut Search);
            let mut pid = 0;
            GetWindowThreadProcessId(h, &mut pid);
            if pid != std::process::id() {
                return 1;
            }
            let mut buf = [0u16; 64];
            let len = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
            if buf[..len] == s.title[..] {
                s.found = h;
                return 0;
            }
            1
        }
        let mut s = Search { title: title.encode_utf16().collect(), found: std::ptr::null_mut() };
        unsafe { EnumWindows(Some(each), &mut s as *mut Search as isize) };
        (!s.found.is_null()).then_some(s.found as isize)
    }
    pub fn exists(h: isize) -> bool {
        unsafe { IsWindow(h as HWND) != 0 }
    }
    pub fn visible(h: isize) -> bool {
        unsafe { IsWindowVisible(h as HWND) != 0 }
    }
    /// Clicks on the window do not take the focus from the game.
    pub fn no_activate(h: isize) {
        unsafe {
            let ex = GetWindowLongPtrW(h as HWND, GWL_EXSTYLE);
            SetWindowLongPtrW(h as HWND, GWL_EXSTYLE, ex | WS_EX_NOACTIVATE as isize);
        }
    }
    pub fn show(h: isize) {
        let h = h as HWND;
        unsafe {
            ShowWindowAsync(h, SW_SHOWNOACTIVATE);
            SetWindowPos(h, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS);
        }
    }
    pub fn hide(h: isize) {
        unsafe {
            ShowWindowAsync(h as HWND, SW_HIDE);
        }
    }
    /// Moves the window to the middle of the main screen when none of its
    /// title bar is on a screen (one unplugged since it was placed there).
    pub fn bring_on_screen(h: isize) {
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::Graphics::Gdi::{MonitorFromRect, MONITOR_DEFAULTTONULL};
        unsafe {
            let mut r: RECT = std::mem::zeroed();
            if GetWindowRect(h as HWND, &mut r) == 0 {
                return;
            }
            // The strip that can be grabbed to move it.
            let bar = RECT { left: r.left, top: r.top, right: r.right, bottom: r.top + 30 };
            if !MonitorFromRect(&bar, MONITOR_DEFAULTTONULL).is_null() {
                return;
            }
            let mon = MonitorFromRect(&bar, MONITOR_DEFAULTTOPRIMARY);
            let mut mi: MONITORINFO = std::mem::zeroed();
            mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(mon, &mut mi) == 0 {
                return;
            }
            let w = mi.rcWork;
            let (ww, wh) = (r.right - r.left, r.bottom - r.top);
            let x = w.left + ((w.right - w.left) - ww).max(0) / 2;
            let y = w.top + ((w.bottom - w.top) - wh).max(0) / 2;
            SetWindowPos(h as HWND, std::ptr::null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
    /// Puts the window back above the others (still without the focus).
    pub fn keep_on_top(h: isize) {
        unsafe {
            SetWindowPos(h as HWND, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
        }
    }
    /// Client area of the game window on screen, as `[x, y, w, h]` pixels.
    /// `None` unless the game is the program in front.
    pub fn game_area() -> Option<[i32; 4]> {
        use windows_sys::Win32::Foundation::{POINT, RECT};
        use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
        struct Search {
            pid: u32,
            best: HWND,
            size: i32,
        }
        unsafe extern "system" fn each(h: HWND, lp: isize) -> i32 {
            let s = &mut *(lp as *mut Search);
            let mut pid = 0;
            GetWindowThreadProcessId(h, &mut pid);
            if pid != s.pid || IsWindowVisible(h) == 0 || IsIconic(h) != 0 {
                return 1;
            }
            let mut r: RECT = std::mem::zeroed();
            GetClientRect(h, &mut r);
            // The game also owns small helper windows: keep the biggest.
            if r.right * r.bottom > s.size {
                s.size = r.right * r.bottom;
                s.best = h;
            }
            1
        }
        // Process name of the game client (data, matched as is).
        let pid = crate::games::pid_of("league of legends.exe")?;
        let mut s = Search { pid, best: std::ptr::null_mut(), size: 0 };
        unsafe {
            EnumWindows(Some(each), &mut s as *mut Search as isize);
            if s.best.is_null() {
                return None;
            }
            let mut front = 0;
            GetWindowThreadProcessId(GetForegroundWindow(), &mut front);
            if front != pid {
                return None;
            }
            let mut r: RECT = std::mem::zeroed();
            GetClientRect(s.best, &mut r);
            let mut o = POINT { x: 0, y: 0 };
            ClientToScreen(s.best, &mut o);
            // A window still being created is tiny: wait for the real one.
            (r.right >= 640 && r.bottom >= 480).then_some([o.x, o.y, r.right, r.bottom])
        }
    }
    /// Puts the window on `area` and keeps only `slots` of it (a window
    /// region): everything else of the window is neither drawn nor clickable.
    /// Does nothing when the window is already placed that way.
    pub fn place_cut(h: isize, area: [i32; 4], slots: &[[i32; 5]]) {
        use windows_sys::Win32::Graphics::Gdi::{CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, SetWindowRgn, RGN_OR};
        static LAST: std::sync::Mutex<Option<(isize, [i32; 4], Vec<[i32; 5]>)>> = std::sync::Mutex::new(None);
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        // Checked against the real rectangle too: moving to a screen with
        // another scaling makes the window resize itself afterwards.
        let mut now: windows_sys::Win32::Foundation::RECT = unsafe { std::mem::zeroed() };
        unsafe { GetWindowRect(h as HWND, &mut now) };
        let in_place = [now.left, now.top, now.right - now.left, now.bottom - now.top] == area;
        if last.as_ref().is_some_and(|l| l.0 == h && l.1 == area && l.2 == slots) && visible(h) && in_place {
            return;
        }
        *last = Some((h, area, slots.to_vec()));
        unsafe {
            SetWindowPos(h as HWND, HWND_TOPMOST, area[0], area[1], area[2], area[3], SWP_NOACTIVATE);
            let all = CreateRectRgn(0, 0, 0, 0);
            for s in slots {
                // The ellipse of a rounded corner is twice its radius.
                let one = CreateRoundRectRgn(s[0], s[1], s[0] + s[2] + 1, s[1] + s[3] + 1, s[4] * 2, s[4] * 2);
                CombineRgn(all, all, one, RGN_OR);
                DeleteObject(one);
            }
            // The window owns the region from here on.
            SetWindowRgn(h as HWND, all, 1);
        }
    }
    /// Asks the window to paint itself.
    pub fn repaint(h: isize) {
        unsafe {
            windows_sys::Win32::Graphics::Gdi::InvalidateRect(h as HWND, std::ptr::null(), 0);
        }
    }
    /// Key held right now (a read of the keyboard state).
    pub fn key_down(vk: i32) -> bool {
        unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk) < 0 }
    }
    /// Sizes the window to `size` points (at most 94 % of the screen) and
    /// centers it on the monitor of the foreground window.
    pub fn fit_on_foreground_screen(h: isize, size: [f32; 2]) {
        unsafe {
            let mon = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY);
            let mut mi: MONITORINFO = std::mem::zeroed();
            mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(mon, &mut mi) == 0 {
                return;
            }
            let m = mi.rcMonitor;
            let (mw, mh) = (m.right - m.left, m.bottom - m.top);
            let scale = GetDpiForWindow(h as HWND).max(96) as f32 / 96.0;
            let w = ((size[0] * scale) as i32).min(mw * 94 / 100);
            let hh = ((size[1] * scale) as i32).min(mh * 90 / 100);
            let x = m.left + (mw - w) / 2;
            let y = m.top + (mh - hh) / 2;
            SetWindowPos(h as HWND, HWND_TOPMOST, x, y, w, hh, SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
        }
    }
}

#[cfg(not(windows))]
mod win {
    pub fn find(_: &str) -> Option<isize> {
        None
    }
    pub fn exists(_: isize) -> bool {
        false
    }
    pub fn visible(_: isize) -> bool {
        false
    }
    pub fn no_activate(_: isize) {}
    pub fn show(_: isize) {}
    pub fn hide(_: isize) {}
    pub fn keep_on_top(_: isize) {}
    pub fn bring_on_screen(_: isize) {}
    pub fn repaint(_: isize) {}
    pub fn game_area() -> Option<[i32; 4]> {
        None
    }
    pub fn place_cut(_: isize, _: [i32; 4], _: &[[i32; 5]]) {}
    pub fn key_down(_: i32) -> bool {
        false
    }
    pub fn fit_on_foreground_screen(_: isize, _: [f32; 2]) {}
}
