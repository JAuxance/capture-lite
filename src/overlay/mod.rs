//! Overlay en partie (League of Legends) : timers de réapparition posés sur la
//! minimap et panneau cliquable des Flash ennemis.
//!
//! Deux fenêtres Win32 « layered », toujours au premier plan, gérées par leur
//! propre thread : la fenêtre principale (egui) est cachée pendant les parties
//! et ne dessine plus, l'overlay ne peut donc pas en dépendre.
//! - Minimap : transparente aux clics (`WS_EX_TRANSPARENT`).
//! - Panneau Flash : cliquable mais sans jamais prendre le focus
//!   (`WS_EX_NOACTIVATE`), le jeu garde le clavier.
//!
//! Le jeu doit être en mode « fenêtré sans bordure » : en plein écran
//! exclusif, aucune fenêtre ne peut s'afficher par-dessus.

pub mod timers;

use crate::lol::{LiveSnapshot, LivePlayer};
use crate::recorder::Shared;
use crate::settings::Settings;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use timers::Obj;

static PREVIEW_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);
/// Clics reçus par le panneau : (ligne, clic droit).
static CLICKS: Mutex<Vec<(usize, bool)>> = Mutex::new(Vec::new());
/// Ce qui est à l'écran, lu par la procédure de fenêtre.
static SCENE: Mutex<Option<Scene>> = Mutex::new(None);

/// Affiche l'overlay 15 s avec des valeurs d'exemple, pour le placer.
pub fn preview() {
    if let Ok(mut p) = PREVIEW_UNTIL.lock() {
        *p = Some(Instant::now() + Duration::from_secs(15));
    }
}

fn previewing() -> bool {
    PREVIEW_UNTIL.lock().ok().and_then(|p| *p).is_some_and(|t| Instant::now() < t)
}

/// Réglages utiles à l'overlay.
#[derive(Clone, PartialEq, Debug)]
struct Cfg {
    enabled: bool,
    objectives: bool,
    flash: bool,
    minimap_pct: f32,
    minimap_left: bool,
    minimap_dx: i32,
    minimap_dy: i32,
    panel_x_pct: f32,
    panel_y_pct: f32,
    voice: bool,
}

impl Cfg {
    fn from(s: &Settings) -> Self {
        Self {
            enabled: s.overlay_enabled,
            objectives: s.overlay_objectives,
            flash: s.overlay_flash,
            minimap_pct: s.overlay_minimap_pct,
            minimap_left: s.overlay_minimap_left,
            minimap_dx: s.overlay_minimap_dx,
            minimap_dy: s.overlay_minimap_dy,
            panel_x_pct: s.overlay_panel_x_pct,
            panel_y_pct: s.overlay_panel_y_pct,
            voice: s.overlay_voice,
        }
    }
}

/// Zone de jeu à l'écran (x, y, largeur, hauteur).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Label {
    /// Centre du texte, relatif à la minimap.
    pub x: i32,
    pub y: i32,
    pub text: String,
    /// Moins de 30 s : affiché en jaune.
    pub soon: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub struct MinimapScene {
    pub area: Area,
    pub labels: Vec<Label>,
    /// Cadre visible (aperçu) pour régler la position.
    pub outline: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub struct PanelRow {
    /// Champion ennemi (clé des timers Flash).
    pub key: String,
    pub left: String,
    pub right: String,
    pub down: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Scene {
    pub minimap: Option<MinimapScene>,
    pub panel: Option<(i32, i32, Vec<PanelRow>)>,
}

pub const ROW_H: i32 = 24;
pub const PANEL_PAD: i32 = 6;
pub const PANEL_W: i32 = 200;

/// Flash utilisé par un ennemi.
#[derive(Clone, Copy, Debug, Default)]
struct FlashState {
    /// Temps de partie du retour, `None` si disponible.
    back_at: Option<f64>,
    /// Perspicacité cosmique (rune invisible dans l'API, réglée au clic droit).
    cosmic: bool,
}

fn role_order(p: &LivePlayer) -> usize {
    ["TOP", "JUNGLE", "MIDDLE", "BOTTOM", "UTILITY"].iter().position(|r| *r == p.position).unwrap_or(5)
}

/// Ligne non cliquable (titre, message) : clé vide.
fn info_row(text: &str) -> PanelRow {
    PanelRow { key: String::new(), left: text.into(), right: String::new(), down: false }
}

/// Lignes du panneau : un titre, puis un ennemi avec Flash par ligne. Le titre
/// reste affiché sans ennemi (Entraînement) pour montrer que l'overlay tourne.
fn flash_rows(snap: &LiveSnapshot, flashes: &HashMap<String, FlashState>, now: f64) -> Vec<PanelRow> {
    let mut enemies: Vec<&LivePlayer> = snap.enemies().filter(|p| p.has_flash).collect();
    enemies.sort_by_key(|p| role_order(p));
    let mut rows = vec![info_row("FLASH ENNEMIS")];
    if enemies.is_empty() {
        rows.push(info_row("Aucun ennemi avec Flash"));
    }
    rows.extend(enemies
        .into_iter()
        .map(|p| {
            let st = flashes.get(&p.champion).copied().unwrap_or_default();
            let left_time = st.back_at.map(|t| t - now).filter(|r| *r > 0.0);
            let mut marks = String::new();
            if p.ionian {
                marks.push_str(" ·B");
            }
            if st.cosmic {
                marks.push_str(" ·C");
            }
            let role = timers::role_short(&p.position).map(|r| r.to_uppercase() + " ").unwrap_or_default();
            PanelRow {
                key: p.champion.clone(),
                left: format!("{role}{}{marks}", p.champion),
                right: left_time.map(timers::fmt_clock).unwrap_or_else(|| "flash".into()),
                down: left_time.is_some(),
            }
        }));
    rows
}

fn minimap_area(cfg: &Cfg, game: Area) -> Area {
    let size = (game.h as f32 * cfg.minimap_pct / 100.0).round().max(40.0) as i32;
    let x = if cfg.minimap_left { game.x + cfg.minimap_dx } else { game.x + game.w - size - cfg.minimap_dx };
    Area { x, y: game.y + game.h - size - cfg.minimap_dy, w: size, h: size }
}

fn label_at(area: Area, obj: Obj, text: String, soon: bool) -> Label {
    let (fx, fy) = obj.map_pos();
    Label { x: (fx * area.w as f32) as i32, y: (fy * area.h as f32) as i32, text, soon }
}

fn objective_labels(snap: &LiveSnapshot, area: Area, now: f64) -> Vec<Label> {
    timers::objective_timers(&snap.events, now)
        .into_iter()
        .map(|t| {
            let left = t.at - now;
            let text = match t.obj.short() {
                "" => timers::fmt_clock(left),
                name => format!("{name} {}", timers::fmt_clock(left)),
            };
            label_at(area, t.obj, text, left < 30.0)
        })
        .collect()
}

fn preview_scene(cfg: &Cfg, game: Area) -> Scene {
    let area = minimap_area(cfg, game);
    let labels = vec![
        label_at(area, Obj::Dragon, "Drake 4:00".into(), false),
        label_at(area, Obj::Baron, "Nashor 5:12".into(), false),
        label_at(area, Obj::Inhib { blue: false, lane: timers::Lane::Mid }, "0:21".into(), true),
    ];
    let row = |l: &str, r: &str, down| PanelRow { key: String::new(), left: l.into(), right: r.into(), down };
    let rows = vec![
        info_row("FLASH ENNEMIS"),
        row("TOP Garen", "flash", false),
        row("JGL Lee Sin", "flash", false),
        row("MID Ahri ·B", "3:12", true),
        row("ADC Jinx", "flash", false),
        row("SUPP Thresh ·C", "0:48", true),
    ];
    Scene {
        minimap: Some(MinimapScene { area, labels, outline: true }),
        panel: Some(panel_pos(cfg, game, rows)),
    }
}

fn panel_pos(cfg: &Cfg, game: Area, rows: Vec<PanelRow>) -> (i32, i32, Vec<PanelRow>) {
    let x = game.x + (game.w as f32 * cfg.panel_x_pct / 100.0) as i32;
    let y = game.y + (game.h as f32 * cfg.panel_y_pct / 100.0) as i32;
    (x, y, rows)
}

fn game_scene(cfg: &Cfg, game: Area, snap: &LiveSnapshot, flashes: &HashMap<String, FlashState>) -> Scene {
    let now = snap.now();
    let minimap = cfg.objectives.then(|| {
        let area = minimap_area(cfg, game);
        MinimapScene { area, labels: objective_labels(snap, area, now), outline: false }
    });
    let panel = cfg.flash.then(|| panel_pos(cfg, game, flash_rows(snap, flashes, now)));
    Scene { minimap, panel }
}

/// Clic sur une ligne du panneau. Gauche : Flash utilisé maintenant (ou annulé
/// s'il était déjà en cours). Droit : Perspicacité cosmique.
fn handle_click(snap: &LiveSnapshot, rows: &[PanelRow], flashes: &mut HashMap<String, FlashState>, row: usize, right: bool) {
    let Some(r) = rows.get(row) else { return };
    let Some(p) = snap.enemies().find(|p| p.champion == r.key) else { return };
    let now = snap.now();
    let st = flashes.entry(r.key.clone()).or_default();
    if right {
        st.cosmic = !st.cosmic;
        // Recalcule un timer en cours avec le nouveau délai.
        if let Some(back) = st.back_at.filter(|t| *t > now) {
            let used = back - timers::flash_cooldown(p.ionian, !st.cosmic);
            st.back_at = Some(used + timers::flash_cooldown(p.ionian, st.cosmic));
        }
        return;
    }
    if st.back_at.is_some_and(|t| t > now) {
        st.back_at = None;
        return;
    }
    st.back_at = Some(now + timers::flash_cooldown(p.ionian, st.cosmic));
}

/// Flash revenus depuis la dernière étape : remis à « disponible », et leurs
/// champions renvoyés pour l'annonce vocale.
fn take_returned(flashes: &mut HashMap<String, FlashState>, now: f64) -> Vec<String> {
    let mut back: Vec<String> = Vec::new();
    for (champion, st) in flashes.iter_mut() {
        if st.back_at.is_some_and(|t| t <= now) {
            st.back_at = None;
            back.push(champion.clone());
        }
    }
    back.sort();
    back
}

/// Thread de l'overlay. Ne fait rien tant que LoL ne tourne pas.
pub fn spawn(shared: Shared) {
    #[cfg(windows)]
    std::thread::spawn(move || win::run(shared));
    #[cfg(not(windows))]
    let _ = shared;
}

/// Une étape : lit l'état, traite les clics, calcule la scène à afficher.
struct Driver {
    cfg: Option<Cfg>,
    flashes: HashMap<String, FlashState>,
    last_time: f64,
    rows: Vec<PanelRow>,
}

impl Driver {
    fn new() -> Self {
        Self { cfg: None, flashes: HashMap::new(), last_time: 0.0, rows: Vec::new() }
    }

    /// `game` : zone du jeu à l'écran, `None` si le jeu n'est pas visible.
    fn step(&mut self, shared: &Shared, game: Option<Area>, screen: Area) -> Option<Scene> {
        // Réglages : on garde les derniers connus si le verrou est occupé.
        if let Ok(r) = shared.try_lock() {
            self.cfg = Some(Cfg::from(&r.settings));
        }
        let cfg = self.cfg.clone()?;
        let clicks: Vec<(usize, bool)> = CLICKS.lock().map(|mut c| std::mem::take(&mut *c)).unwrap_or_default();

        if previewing() {
            return Some(preview_scene(&cfg, game.unwrap_or(screen)));
        }
        let snap = crate::lol::live();
        let Some(snap) = snap else {
            self.flashes.clear();
            self.last_time = 0.0;
            return None;
        };
        if snap.game_time + 5.0 < self.last_time {
            self.flashes.clear(); // nouvelle partie
        }
        self.last_time = snap.game_time;
        for (row, right) in clicks {
            handle_click(&snap, &self.rows, &mut self.flashes, row, right);
        }
        for champion in take_returned(&mut self.flashes, snap.now()) {
            if cfg.enabled && cfg.voice {
                crate::speech::say(timers::flash_back_message(&champion));
            }
        }
        if !cfg.enabled {
            return None;
        }
        let scene = game_scene(&cfg, game?, &snap, &self.flashes);
        self.rows = scene.panel.as_ref().map(|p| p.2.clone()).unwrap_or_default();
        Some(scene)
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    static MAP: AtomicIsize = AtomicIsize::new(0);
    static PANEL: AtomicIsize = AtomicIsize::new(0);

    /// Couleur rendue transparente sur la fenêtre minimap.
    const KEY: COLORREF = rgb(255, 0, 255);

    const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
        r as u32 | (g as u32) << 8 | (b as u32) << 16
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    pub fn run(shared: Shared) {
        let (map, panel) = unsafe { create_windows() };
        if map.is_null() || panel.is_null() {
            return;
        }
        MAP.store(map as isize, Ordering::Relaxed);
        PANEL.store(panel as isize, Ordering::Relaxed);
        let mut driver = Driver::new();
        let mut shown: Option<Scene> = None;
        let mut last_status = String::new();
        loop {
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            let in_game = crate::lol::live().is_some() || previewing();
            let scene = if in_game {
                let gw = unsafe { game_window(map, panel) };
                let scene = driver.step(&shared, gw.area.filter(|_| gw.foreground || previewing()), unsafe { screen_area() });
                // Pas de valeur qui bouge chaque seconde dans la ligne d'état :
                // une ligne de journal par changement réel.
                let status = status_line(&gw, &scene);
                if status != last_status && !previewing() {
                    log(&status);
                    last_status = status;
                }
                scene
            } else {
                if !last_status.is_empty() {
                    log("fin de partie");
                    last_status.clear();
                }
                driver.step(&shared, None, unsafe { screen_area() })
            };
            unsafe { apply(map, panel, &scene, shown.as_ref()) };
            shown = scene;
            let wait = if in_game { 200 } else { 1000 };
            unsafe {
                MsgWaitForMultipleObjects(0, std::ptr::null(), 0, wait, QS_ALLINPUT);
            }
        }
    }

    unsafe fn create_windows() -> (HWND, HWND) {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = wide(&format!("{}Overlay", crate::util::APP_ID));
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_HAND),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
        };
        RegisterClassW(&wc);
        let ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let title = wide("");
        let make = |ex_style| {
            CreateWindowExW(
                ex_style,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                10,
                10,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            )
        };
        let map = make(ex | WS_EX_TRANSPARENT);
        let panel = make(ex);
        if !map.is_null() {
            SetLayeredWindowAttributes(map, KEY, 255, LWA_COLORKEY);
        }
        if !panel.is_null() {
            SetLayeredWindowAttributes(panel, 0, 225, LWA_ALPHA);
        }
        (map, panel)
    }

    unsafe fn screen_area() -> Area {
        Area { x: 0, y: 0, w: GetSystemMetrics(SM_CXSCREEN), h: GetSystemMetrics(SM_CYSCREEN) }
    }

    /// Recherche de la plus grande fenêtre visible d'un processus.
    struct Search {
        pid: u32,
        best: HWND,
        area: i64,
    }

    unsafe extern "system" fn enum_cb(h: HWND, lp: LPARAM) -> i32 {
        let s = &mut *(lp as *mut Search);
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, &mut pid);
        if pid == s.pid && IsWindowVisible(h) != 0 {
            let mut r: RECT = std::mem::zeroed();
            if GetClientRect(h, &mut r) != 0 {
                let a = (r.right - r.left) as i64 * (r.bottom - r.top) as i64;
                if a > s.area {
                    s.area = a;
                    s.best = h;
                }
            }
        }
        1
    }

    /// Ce que l'overlay sait de la fenêtre du jeu (aussi écrit dans le journal).
    #[derive(Clone, PartialEq, Debug)]
    pub struct GameWindow {
        pub pid: Option<u32>,
        pub area: Option<Area>,
        pub foreground: bool,
        pub minimized: bool,
    }

    /// Fenêtre du jeu (processus « League of Legends.exe ») : zone cliente à
    /// l'écran, et si elle est au premier plan.
    unsafe fn game_window(map: HWND, panel: HWND) -> GameWindow {
        let mut gw = GameWindow { pid: None, area: None, foreground: false, minimized: false };
        let Some(pid) = crate::games::pid_of("league of legends.exe") else { return gw };
        gw.pid = Some(pid);
        let mut s = Search { pid, best: std::ptr::null_mut(), area: 0 };
        EnumWindows(Some(enum_cb), &mut s as *mut Search as LPARAM);
        let h = s.best;
        if h.is_null() {
            return gw;
        }
        if IsIconic(h) != 0 {
            gw.minimized = true;
            return gw;
        }
        let mut r: RECT = std::mem::zeroed();
        GetClientRect(h, &mut r);
        let mut pt = POINT { x: 0, y: 0 };
        ClientToScreen(h, &mut pt);
        gw.area = Some(Area { x: pt.x, y: pt.y, w: r.right - r.left, h: r.bottom - r.top });
        let fg = GetForegroundWindow();
        let mut fg_pid = 0u32;
        GetWindowThreadProcessId(fg, &mut fg_pid);
        gw.foreground = fg_pid == pid || fg == map || fg == panel;
        gw
    }

    /// Journal de diagnostic (`overlay.log`, à côté du journal de capture) :
    /// une ligne à chaque changement d'état, pas à chaque image.
    fn log(line: &str) {
        use std::io::Write;
        let path = crate::paths::get().capture_log.with_file_name("overlay.log");
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > 256 * 1024) {
            let _ = std::fs::remove_file(&path);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "{} {line}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
        }
    }

    fn status_line(gw: &GameWindow, scene: &Option<Scene>) -> String {
        let snap = crate::lol::live();
        let api = match &snap {
            Some(s) => format!(
                "API ok, équipe {:?}, {} joueurs, {} ennemis dont {} avec Flash, {} événements d'objectif",
                s.my_team,
                s.players.len(),
                s.enemies().count(),
                s.enemies().filter(|p| p.has_flash).count(),
                s.events.len()
            ),
            None => "API muette".into(),
        };
        let shown = match scene {
            Some(sc) => format!(
                "affiché : minimap {} (timers {}), panneau {} lignes",
                sc.minimap.is_some(),
                sc.minimap.as_ref().map_or(0, |m| m.labels.len()),
                sc.panel.as_ref().map_or(0, |p| p.2.len())
            ),
            None => "rien d'affiché".into(),
        };
        format!(
            "jeu pid {:?}, fenêtre {:?}, premier plan {}, réduite {} | {api} | {shown}",
            gw.pid, gw.area, gw.foreground, gw.minimized
        )
    }

    unsafe fn apply(map: HWND, panel: HWND, scene: &Option<Scene>, shown: Option<&Scene>) {
        let changed = scene.as_ref() != shown;
        if let Ok(mut s) = SCENE.lock() {
            *s = scene.clone();
        }
        let place = |h: HWND, x: i32, y: i32, w: i32, hh: i32| {
            SetWindowPos(h, HWND_TOPMOST, x, y, w, hh, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            if changed {
                InvalidateRect(h, std::ptr::null(), 0);
            }
        };
        match scene.as_ref().and_then(|s| s.minimap.as_ref()) {
            Some(m) => place(map, m.area.x, m.area.y, m.area.w, m.area.h),
            None => {
                ShowWindow(map, SW_HIDE);
            }
        }
        match scene.as_ref().and_then(|s| s.panel.as_ref()) {
            Some((x, y, rows)) => place(panel, *x, *y, PANEL_W, PANEL_PAD * 2 + ROW_H * rows.len() as i32),
            None => {
                ShowWindow(panel, SW_HIDE);
            }
        }
    }

    unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match msg {
            WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
            WM_ERASEBKGND => 1,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
                let y = ((lp >> 16) & 0xffff) as i16 as i32;
                if y >= PANEL_PAD {
                    if let Ok(mut c) = CLICKS.lock() {
                        c.push((((y - PANEL_PAD) / ROW_H) as usize, msg == WM_RBUTTONDOWN));
                    }
                }
                0
            }
            WM_PAINT => {
                paint(h);
                0
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }

    unsafe fn font(px: i32, smooth: bool) -> HFONT {
        let face = wide("Segoe UI");
        let quality = if smooth { CLEARTYPE_QUALITY } else { NONANTIALIASED_QUALITY };
        CreateFontW(
            -px,
            0,
            0,
            0,
            FW_BOLD as _,
            0,
            0,
            0,
            DEFAULT_CHARSET as _,
            OUT_DEFAULT_PRECIS as _,
            CLIP_DEFAULT_PRECIS as _,
            quality as _,
            0,
            face.as_ptr(),
        )
    }

    unsafe fn text_size(dc: HDC, s: &[u16]) -> SIZE {
        let mut sz = SIZE { cx: 0, cy: 0 };
        GetTextExtentPoint32W(dc, s.as_ptr(), s.len() as i32, &mut sz);
        sz
    }

    unsafe fn text(dc: HDC, x: i32, y: i32, s: &[u16], color: COLORREF) {
        SetTextColor(dc, color);
        TextOutW(dc, x, y, s.as_ptr(), s.len() as i32);
    }

    unsafe fn fill(dc: HDC, r: &RECT, color: COLORREF) {
        let b = CreateSolidBrush(color);
        FillRect(dc, r, b);
        DeleteObject(b as _);
    }

    unsafe fn paint(h: HWND) {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let dc = BeginPaint(h, &mut ps);
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(h, &mut rc);
        let (w, hh) = (rc.right - rc.left, rc.bottom - rc.top);
        // Double tampon : pas de scintillement.
        let mem = CreateCompatibleDC(dc);
        let bmp = CreateCompatibleBitmap(dc, w.max(1), hh.max(1));
        let old_bmp = SelectObject(mem, bmp as _);
        SetBkMode(mem, TRANSPARENT as _);
        let scene = SCENE.lock().ok().and_then(|s| s.clone());
        if h as isize == MAP.load(Ordering::Relaxed) {
            paint_map(mem, &rc, scene.as_ref().and_then(|s| s.minimap.as_ref()));
        } else {
            paint_panel(mem, &rc, scene.as_ref().and_then(|s| s.panel.as_ref()).map(|p| &p.2[..]).unwrap_or(&[]));
        }
        BitBlt(dc, 0, 0, w, hh, mem, 0, 0, SRCCOPY);
        SelectObject(mem, old_bmp);
        DeleteObject(bmp as _);
        DeleteDC(mem);
        EndPaint(h, &ps);
    }

    unsafe fn paint_map(dc: HDC, rc: &RECT, m: Option<&MinimapScene>) {
        fill(dc, rc, KEY);
        let Some(m) = m else { return };
        if m.outline {
            let b = CreateSolidBrush(rgb(255, 200, 0));
            for i in 0..2 {
                let r = RECT { left: rc.left + i, top: rc.top + i, right: rc.right - i, bottom: rc.bottom - i };
                FrameRect(dc, &r, b);
            }
            DeleteObject(b as _);
        }
        let px = (m.area.h as f32 / 280.0 * 13.0).round().clamp(10.0, 22.0) as i32;
        let f = font(px, false);
        let old = SelectObject(dc, f as _);
        for l in &m.labels {
            let s = wide(&l.text);
            let s = &s[..s.len() - 1];
            let sz = text_size(dc, s);
            let (x, y) = (l.x - sz.cx / 2, l.y - sz.cy / 2);
            let x = x.clamp(1, (m.area.w - sz.cx - 1).max(1));
            let y = y.clamp(1, (m.area.h - sz.cy - 1).max(1));
            // Contour noir pour rester lisible sur la carte.
            for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1), (-1, -1), (1, 1), (-1, 1), (1, -1)] {
                text(dc, x + dx, y + dy, s, rgb(0, 0, 1));
            }
            text(dc, x, y, s, if l.soon { rgb(255, 214, 10) } else { rgb(255, 255, 255) });
        }
        SelectObject(dc, old);
        DeleteObject(f as _);
    }

    unsafe fn paint_panel(dc: HDC, rc: &RECT, rows: &[PanelRow]) {
        fill(dc, rc, rgb(18, 18, 22));
        let f = font(14, true);
        let old = SelectObject(dc, f as _);
        for (i, r) in rows.iter().enumerate() {
            let top = PANEL_PAD + i as i32 * ROW_H;
            if r.down {
                fill(dc, &RECT { left: 2, top, right: rc.right - 2, bottom: top + ROW_H - 2 }, rgb(70, 22, 26));
            }
            let l = wide(&r.left);
            let l = &l[..l.len() - 1];
            let sz = text_size(dc, l);
            let ty = top + (ROW_H - 2 - sz.cy) / 2;
            let main_col = if r.key.is_empty() { rgb(150, 150, 160) } else { rgb(235, 235, 240) };
            text(dc, 10, ty, l, main_col);
            let rt = wide(&r.right);
            let rt = &rt[..rt.len() - 1];
            let rs = text_size(dc, rt);
            let col = if r.down { rgb(255, 120, 110) } else { rgb(120, 200, 140) };
            text(dc, rc.right - 10 - rs.cx, ty, rt, col);
        }
        SelectObject(dc, old);
        DeleteObject(f as _);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lol::LiveEvent;

    fn snap() -> LiveSnapshot {
        let p = |c: &str, team: &str, pos: &str, flash: bool, ionian: bool| LivePlayer {
            champion: c.into(),
            team: team.into(),
            position: pos.into(),
            has_flash: flash,
            ionian,
        };
        LiveSnapshot {
            game_time: 600.0,
            at: Instant::now(),
            my_team: "ORDER".into(),
            players: vec![
                p("Ahri", "ORDER", "MIDDLE", true, false),
                p("Jinx", "CHAOS", "BOTTOM", true, false),
                p("Garen", "CHAOS", "TOP", true, true),
                p("Lee Sin", "CHAOS", "JUNGLE", false, false),
            ],
            events: vec![LiveEvent { name: "BaronKill".into(), time: 500.0, team: "ORDER".into(), detail: String::new() }],
        }
    }

    #[test]
    fn rows_are_enemies_with_flash_in_role_order() {
        let rows = flash_rows(&snap(), &HashMap::new(), 600.0);
        let keys: Vec<_> = rows.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["", "Garen", "Jinx"]); // titre d'abord
        assert_eq!(rows[1].left, "TOP Garen ·B");
        assert!(!rows[1].down);
    }

    #[test]
    fn panel_shows_even_without_enemies() {
        let mut s = snap();
        s.players.retain(|p| p.team == "ORDER");
        let rows = flash_rows(&s, &HashMap::new(), 600.0);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.key.is_empty()));
        // Un clic sur le titre ne fait rien.
        let mut flashes = HashMap::new();
        handle_click(&s, &rows, &mut flashes, 0, false);
        assert!(flashes.is_empty());
    }

    #[test]
    fn click_starts_then_cancels_flash() {
        let s = snap();
        let mut flashes = HashMap::new();
        let rows = flash_rows(&s, &flashes, s.now());
        handle_click(&s, &rows, &mut flashes, 2, false);
        let back = flashes["Jinx"].back_at.unwrap();
        assert!((back - (s.now() + 300.0)).abs() < 1.0);
        let rows = flash_rows(&s, &flashes, s.now());
        assert!(rows[2].down);
        handle_click(&s, &rows, &mut flashes, 2, false);
        assert!(flashes["Jinx"].back_at.is_none());
    }

    #[test]
    fn returned_flash_is_announced_once() {
        let s = snap();
        let mut flashes = HashMap::new();
        let rows = flash_rows(&s, &flashes, s.now());
        handle_click(&s, &rows, &mut flashes, 2, false);
        let back = flashes["Jinx"].back_at.unwrap();
        assert!(take_returned(&mut flashes, back - 1.0).is_empty());
        assert_eq!(take_returned(&mut flashes, back + 0.1), ["Jinx"]);
        assert!(take_returned(&mut flashes, back + 1.0).is_empty());
        assert!(flashes["Jinx"].back_at.is_none());
    }

    #[test]
    fn cosmic_shortens_running_timer() {
        let s = snap();
        let mut flashes = HashMap::new();
        let rows = flash_rows(&s, &flashes, s.now());
        handle_click(&s, &rows, &mut flashes, 1, false); // Garen, bottes ioniennes
        let before = flashes["Garen"].back_at.unwrap();
        handle_click(&s, &rows, &mut flashes, 1, true);
        let after = flashes["Garen"].back_at.unwrap();
        let expected = timers::flash_cooldown(true, false) - timers::flash_cooldown(true, true);
        assert!(((before - after) - expected).abs() < 0.01);
    }

    #[test]
    fn minimap_is_bottom_corner() {
        let cfg = Cfg::from(&Settings::default());
        let a = minimap_area(&cfg, Area { x: 0, y: 0, w: 1920, h: 1080 });
        assert_eq!((a.w, a.x + a.w, a.y + a.h), (281, 1920, 1080));
        let left = Cfg { minimap_left: true, ..cfg };
        assert_eq!(minimap_area(&left, Area { x: 100, y: 0, w: 1920, h: 1080 }).x, 100);
    }

    #[test]
    fn baron_label_on_minimap() {
        let cfg = Cfg::from(&Settings::default());
        let s = snap();
        let scene = game_scene(&cfg, Area { x: 0, y: 0, w: 1920, h: 1080 }, &s, &HashMap::new());
        let labels = scene.minimap.unwrap().labels;
        assert!(labels.iter().any(|l| l.text.starts_with("Nashor 4:")), "{labels:?}");
    }
}
