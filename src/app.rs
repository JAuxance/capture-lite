use crate::db::{Db, GameEvent, VideoRow};
use crate::youtube::{self, Upload};
use std::sync::{Arc, Mutex};
use crate::hotkeys::{self, Hotkeys};
use crate::player::Player;
use crate::recorder::{self, Action, AppEvent, Shared};
use crate::settings::*;
use crate::theme::{self, ic, icf, p, Kind};
use crate::stats_link::{self, Site};
use crate::updater::{self, State as UpdateState};
use crate::remote::{self, client, host};
use crate::{audio, ffmpeg, paths, titles, util, window};
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, FontFamily, FontId, Layout, Margin, Rect, RichText, Rounding, Sense,
    Stroke, TextureHandle, TextureId, Ui,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

#[derive(Clone, PartialEq)]
enum Coll {
    All,
    Replays,
    Recordings,
    Clips,
    Favorites,
    Trash,
    Game(String),
    /// Bibliothèque du joueur suivi (mode Coach).
    Remote,
}

impl Coll {
    /// Icône (pleine) du titre de page.
    fn icon(&self) -> &'static str {
        match self {
            Coll::All => icf::SQUARES_FOUR,
            Coll::Replays => icf::ARROW_COUNTER_CLOCKWISE,
            Coll::Recordings => icf::VIDEO_CAMERA,
            Coll::Clips => icf::SCISSORS,
            Coll::Favorites => icf::STAR,
            Coll::Trash => icf::TRASH,
            Coll::Game(_) => icf::GAME_CONTROLLER,
            Coll::Remote => icf::USER,
        }
    }

    fn title(&self) -> String {
        match self {
            Coll::All => "Toutes les vidéos".into(),
            Coll::Replays => "Replays".into(),
            Coll::Recordings => "Enregistrements".into(),
            Coll::Clips => "Clips".into(),
            Coll::Favorites => "Favoris".into(),
            Coll::Trash => "Supprimés récemment".into(),
            Coll::Game(g) => g.clone(),
            Coll::Remote => "Joueur".into(),
        }
    }

    fn matches(&self, v: &VideoRow) -> bool {
        match self {
            Coll::Trash => v.recycled(),
            _ if v.recycled() => false,
            Coll::All => true,
            Coll::Replays => v.kind == "replay",
            Coll::Recordings => v.kind == "recording",
            Coll::Clips => v.kind == "clip",
            Coll::Favorites => v.favorite,
            Coll::Game(g) => v.game.as_deref() == Some(g.as_str()),
            Coll::Remote => true,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    Library,
    Player,
    Settings,
}

/// Onglets des réglages.
#[derive(Clone, Copy, PartialEq, Default)]
enum SettingsTab {
    #[default]
    General,
    Capture,
    Lol,
    Coach,
    Advanced,
}

impl SettingsTab {
    const ALL: [(SettingsTab, &'static str, &'static str); 5] = [
        (SettingsTab::General, ic::SLIDERS_HORIZONTAL, "Général"),
        (SettingsTab::Capture, ic::VIDEO_CAMERA, "Capture"),
        (SettingsTab::Lol, ic::CROSSHAIR, "Assistant LoL"),
        (SettingsTab::Coach, ic::CHALKBOARD_TEACHER, "Coach"),
        (SettingsTab::Advanced, ic::WRENCH, "Comptes et avancé"),
    ];

    /// Nom court utilisé par le mode photos (`reglages-<nom>`).
    fn from_snapshot(name: &str) -> Self {
        match name {
            "capture" | "video" | "audio" => Self::Capture,
            "lol" => Self::Lol,
            "coach" => Self::Coach,
            "avance" => Self::Advanced,
            _ => Self::General,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum TrimHandle {
    Start,
    End,
}

/// Miniature qui vole de la carte vers le lecteur (ouverture) ou l'inverse (retour).
struct Hero {
    uuid: String,
    tex: Option<TextureId>,
    from: Rect,
    at: Instant,
    closing: bool,
}

const HERO_SECS: f32 = 0.30;

/// Dessine la miniature en vol, au-dessus de la page.
fn paint_hero(ctx: &egui::Context, tex: TextureId, from: Rect, to: Rect, e: f32, alpha: f32) {
    let rect = Rect::from_min_max(from.min + (to.min - from.min) * e, from.max + (to.max - from.max) * e);
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("hero")));
    let c = p();
    let shadow = egui::epaint::Shadow { offset: vec2(0.0, 10.0), blur: 30.0, spread: 0.0, color: c.shadow.gamma_multiply(alpha) };
    painter.add(shadow.as_shape(rect, Rounding::same(12.0)));
    let mut img = egui::epaint::RectShape::filled(rect, Rounding::same(12.0), Color32::WHITE.gamma_multiply(alpha));
    img.fill_texture_id = tex;
    img.uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    painter.add(img);
    ctx.request_repaint();
}

struct Toast {
    text: String,
    error: bool,
    at: Instant,
    /// Création (animation d'entrée) ; `at` est repoussé quand le message se répète.
    born: Instant,
}

struct Status {
    buffer: bool,
    recording: Option<(f64, Option<String>)>,
    ffmpeg: bool,
}

pub struct App {
    /// Mode photos (`LOOKOUT_SNAPSHOT`) : voir `snapshot.rs`.
    snap: Option<crate::snapshot::State>,
    settings_tab: SettingsTab,
    ctx: egui::Context,
    db: Db,
    shared: Shared,
    rx: Receiver<AppEvent>,
    hotkeys: Option<Hotkeys>,
    settings: Settings,
    draft: Settings,
    view: View,
    coll: Coll,
    search: String,
    videos: Vec<VideoRow>,
    thumbs: HashMap<String, Option<TextureHandle>>,
    thumb_requested: HashSet<String>,
    toasts: Vec<Toast>,
    // Lien de stats : texte en cours de saisie, logos des sites (None = absent ou en cours)
    stats_edit: Option<String>,
    site_icons: HashMap<String, Option<TextureHandle>>,
    icon_inbox: Arc<Mutex<Vec<(String, Option<egui::ColorImage>)>>>,
    // Lecteur
    player: Option<Player>,
    player_video: Option<VideoRow>,
    scrub: Option<f64>,
    last_seek: Instant,
    trim: Option<(f64, f64)>,
    trim_drag: Option<TrimHandle>,
    rename: Option<String>,
    fullscreen: bool,
    last_mouse_move: Instant,
    confirm_delete: bool,
    // Réglages
    outputs: Vec<String>,
    inputs: Vec<String>,
    /// Applis qui font du son (réglage « Applis enregistrées »).
    sound_apps: Vec<crate::appsound::SoundApp>,
    capturing_hotkey: Option<usize>,
    restart_at: Option<Instant>,
    ffmpeg_dirty: bool,
    // Événements de jeu + YouTube
    events: Vec<GameEvent>,
    yt_urls: HashMap<String, String>,
    uploads: HashMap<String, Arc<Mutex<Upload>>>,
    yt_dialog: Option<YtDialog>,
    yt_connect: Option<Arc<Mutex<Option<Result<(String, String), String>>>>>,
    // Mises à jour
    update: updater::Handle,
    /// Compte à rebours avant une mise à jour automatique (fenêtre à l'écran).
    update_countdown: Option<Instant>,
    tray: Option<window::Tray>,
    // Mode Coach
    coach: coach::CoachUi,
    // Annotations du lecteur
    ann: draw::AnnUi,
    /// Analyses terminées par les coachs (côté joueur).
    reviews: Vec<crate::db::Review>,
    /// Regarder ensemble : visionnage en cours et propositions reçues (id, nom, vidéo).
    live: Option<live::Live>,
    live_requests: Vec<(String, String, String)>,
    /// Panneau latéral du lecteur (notes, coaching) ouvert.
    panel_open: bool,
    /// Dernière page affichée et instant du changement (animation d'entrée).
    page: Option<((View, Coll, SettingsTab), f64)>,
    /// Miniature de la carte cliquée à cette image (départ de l'animation d'ouverture).
    hero_from: Option<(Rect, Option<TextureId>)>,
    /// Miniature en vol entre la carte et le lecteur.
    hero: Option<Hero>,
    /// Dernier rectangle de la vidéo dans le lecteur.
    player_rect: Rect,
    /// Aperçu vidéo de la carte survolée.
    preview: Option<crate::preview::Preview>,
    /// Carte survolée et depuis quand (l'aperçu part après un court délai).
    hover_since: Option<(String, Instant)>,
    /// La carte de l'aperçu a été survolée pendant cette image.
    hover_seen: bool,
    // 1.6.0 : un état par module, chacun propriétaire de son fichier.
    export: export::ExportUi,
    notes: notes_panel::NotesUi,
    coaching: coaching::CoachingUi,
    inbox: inbox::InboxUi,
}

struct YtDialog {
    uuid: String,
    title: String,
    description: String,
    privacy: &'static str,
}

const SIDEBAR_W: f32 = 236.0;
/// Barre latérale réduite : icônes seules.
const SIDEBAR_FOLDED_W: f32 = 64.0;

mod coach;
mod coaching;
mod draw;
mod export;
mod inbox;
mod live;
mod notes_panel;
mod snap;

impl App {
    pub fn new(cc: &eframe::CreationContext, db: Db, shared: Shared, rx: Receiver<AppEvent>, settings: Settings) -> Self {
        theme::setup_fonts(&cc.egui_ctx);
        theme::apply(&cc.egui_ctx, Self::wants_dark(&settings));
        shared.lock().unwrap().ctx = Some(cc.egui_ctx.clone());
        let mut app = Self {
            ctx: cc.egui_ctx.clone(),
            videos: db.list(),
            reviews: db.reviews(),
            db,
            hotkeys: None,
            draft: settings.clone(),
            settings,
            rx,
            view: View::Library,
            coll: Coll::All,
            search: String::new(),
            thumbs: HashMap::new(),
            thumb_requested: HashSet::new(),
            toasts: Vec::new(),
            stats_edit: None,
            site_icons: HashMap::new(),
            icon_inbox: Arc::new(Mutex::new(Vec::new())),
            player: None,
            player_video: None,
            scrub: None,
            last_seek: Instant::now(),
            trim: None,
            trim_drag: None,
            rename: None,
            fullscreen: false,
            last_mouse_move: Instant::now(),
            confirm_delete: false,
            outputs: Vec::new(),
            inputs: Vec::new(),
            sound_apps: Vec::new(),
            capturing_hotkey: None,
            restart_at: None,
            ffmpeg_dirty: false,
            events: Vec::new(),
            yt_urls: HashMap::new(),
            uploads: HashMap::new(),
            yt_dialog: None,
            yt_connect: None,
            update: updater::new_handle(),
            update_countdown: None,
            tray: None,
            coach: coach::CoachUi::default(),
            ann: draw::AnnUi::default(),
            live: None,
            live_requests: Vec::new(),
            panel_open: false,
            page: None,
            hero_from: None,
            hero: None,
            player_rect: Rect::NOTHING,
            preview: None,
            hover_since: None,
            hover_seen: false,
            export: Default::default(),
            notes: Default::default(),
            coaching: Default::default(),
            inbox: Default::default(),
            shared,
            snap: crate::snapshot::active().then(Default::default),
            settings_tab: SettingsTab::General,
        };
        window::init(cc);
        if app.snap.is_some() {
            app.reload();
            return app;
        }
        match window::create_tray(app.shared.clone()) {
            Ok(t) => app.tray = Some(t),
            Err(e) => app.toast(format!("Icône de la zone de notification indisponible : {e}"), true),
        }
        {
            let sh = app.shared.clone();
            updater::spawn_auto(&app.update, &app.ctx, move || sh.lock().unwrap().settings.auto_update);
            install_watch(app.shared.clone(), app.update.clone());
        }
        if app.settings.last_version != updater::VERSION {
            if !app.settings.last_version.is_empty() {
                app.toast(format!("{} a été mis à jour en version {}.", util::APP_NAME, updater::VERSION), false);
            }
            app.settings.last_version = updater::VERSION.to_string();
            app.draft.last_version = app.settings.last_version.clone();
            let _ = app.db.save_settings(&app.settings);
        }
        match Hotkeys::new(app.shared.clone()) {
            Ok(mut hk) => {
                for e in hk.apply(&app.settings) {
                    app.toast(e, true);
                }
                app.hotkeys = Some(hk);
            }
            Err(e) => app.toast(format!("Raccourcis globaux indisponibles : {e}"), true),
        }
        if app.shared.lock().unwrap().ffmpeg.is_none() {
            app.toast("FFmpeg introuvable : indique son chemin dans Réglages › Avancé.".into(), true);
        }
        app.reload();
        app.coach_init();
        crate::remote::notice::start(app.notify(), !app.db.contacts().is_empty());
        if app.settings.launch_at_startup {
            util::set_autostart(true);
        }
        if std::env::args().any(|a| a == "--minimized") {
            if app.settings.close_to_tray && app.tray.is_some() {
                window::hide(); // démarrage de Windows : directement en arrière-plan
            } else {
                app.ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }
        app
    }

    /// Événements de jeu tombant dans la vidéo, en secondes depuis son début.
    fn video_events(&self, v: &VideoRow) -> Vec<(f64, GameEvent)> {
        let Some(start) = v.start_ms else { return vec![] };
        let end = start + v.duration * 1000.0;
        self.events_for(v)
            .iter()
            .filter(|e| !titles::is_meta(&e.kind) && e.ts >= start && e.ts <= end)
            .map(|e| (((e.ts - start) / 1000.0).max(0.0), e.clone()))
            .collect()
    }

    /// Nom affiché : celui choisi à la main, sinon le titre automatique.
    fn title_of(&self, v: &VideoRow) -> String {
        let has_custom_name = v.name.as_ref().is_some_and(|n| !n.trim().is_empty());
        if has_custom_name || !self.settings.auto_titles {
            return v.display_name();
        }
        let (mut champion, mut result) = (None, None);
        if let (Some(start), Some("League of Legends")) = (v.start_ms, v.game.as_deref()) {
            let end = start + v.duration * 1000.0;
            // Un clip peut commencer après l'annonce du champion : on remonte dans la partie.
            let earliest = start - 2.0 * 3_600_000.0;
            champion = self.events_for(v).iter().rev().find(|e| e.kind == titles::KIND_CHAMPION && e.ts <= end && e.ts >= earliest).map(|e| e.label.as_str());
            result = self.events_for(v).iter().find(|e| e.kind == titles::KIND_RESULT && e.ts >= start && e.ts <= end).map(|e| e.label.as_str());
        }
        let events: Vec<GameEvent> = self.video_events(v).into_iter().map(|(_, e)| e).collect();
        titles::auto_title(util::kind_label(&v.kind), v.kind == "recording", v.game.as_deref(), champion, result, &events, &util::fmt_date_long(v.created_ms))
    }

    fn kda(&self, v: &VideoRow) -> Option<(usize, usize, usize)> {
        let evs = self.video_events(v);
        if evs.is_empty() {
            return None;
        }
        let n = |k: &str| evs.iter().filter(|(_, e)| e.kind == k).count();
        Some((n("kill"), n("death"), n("assist")))
    }

    // ================================================================ YouTube

    fn open_yt_dialog(&mut self, v: &VideoRow) {
        if self.settings.yt_refresh_token.is_empty() {
            self.toast("Connecte d'abord ton compte YouTube dans Réglages".into(), true);
            return;
        }
        self.yt_dialog = Some(YtDialog { uuid: v.uuid.clone(), title: self.title_of(v), description: String::new(), privacy: "unlisted" });
    }

    fn start_upload(&mut self, d: YtDialog) {
        let Some(v) = self.videos.iter().find(|v| v.uuid == d.uuid).cloned() else { return };
        let state = Arc::new(Mutex::new(Upload::Running(0.0)));
        self.uploads.insert(v.uuid.clone(), state.clone());
        let req = youtube::Request {
            client_id: self.settings.yt_client_id.clone(),
            client_secret: self.settings.yt_client_secret.clone(),
            refresh_token: self.settings.yt_refresh_token.clone(),
            title: d.title,
            description: d.description,
            privacy: d.privacy,
        };
        let ctx = self.ctx.clone();
        let uuid = v.uuid.clone();
        std::thread::spawn(move || {
            let res = youtube::upload(&req, std::path::Path::new(&v.path), &state);
            *state.lock().unwrap() = match res {
                Ok(url) => {
                    if let Ok(db) = Db::open(&paths::get().db) {
                        let _ = db.set_youtube(&uuid, &url);
                    }
                    Upload::Done(url)
                }
                Err(e) => Upload::Failed(e),
            };
            ctx.request_repaint();
        });
    }

    /// Suit les envois en cours (notifications à la fin).
    fn poll_uploads(&mut self) {
        let mut finished = Vec::new();
        for (uuid, st) in &self.uploads {
            match &*st.lock().unwrap() {
                Upload::Done(url) => finished.push((uuid.clone(), Ok(url.clone()))),
                Upload::Failed(e) => finished.push((uuid.clone(), Err(e.clone()))),
                _ => {}
            }
        }
        for (uuid, r) in finished {
            self.uploads.remove(&uuid);
            match r {
                Ok(url) => {
                    self.ctx.copy_text(url.clone());
                    self.yt_urls.insert(uuid, url.clone());
                    self.toast(format!("En ligne sur YouTube · lien copié\n{url}"), false);
                }
                Err(e) => self.toast(format!("Échec de l'envoi YouTube : {e}"), true),
            }
        }
        if let Some(c) = self.yt_connect.clone() {
            let done = c.lock().unwrap().take();
            if let Some(r) = done {
                self.yt_connect = None;
                match r {
                    Ok((token, channel)) => {
                        self.draft.yt_refresh_token = token;
                        self.draft.yt_channel = channel.clone();
                        self.apply_settings();
                        self.toast(format!("Connecté à {channel}"), false);
                    }
                    Err(e) => self.toast(format!("Connexion YouTube : {e}"), true),
                }
            }
        }
        if !self.uploads.is_empty() || self.yt_connect.is_some() {
            self.ctx.request_repaint_after(Duration::from_millis(300));
        }
    }

    fn yt_dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.yt_dialog.take() else { return };
        let mut keep = true;
        let mut send = false;
        // voile
        egui::Area::new(egui::Id::new("yt-veil")).order(egui::Order::Foreground).fixed_pos(pos2(0.0, 0.0)).show(ctx, |ui| {
            let r = ctx.screen_rect();
            ui.painter().rect_filled(r, Rounding::ZERO, Color32::from_black_alpha((110.0 * theme::anim::appear(ctx, egui::Id::new("yt-dlg"))) as u8));
            if ui.allocate_rect(r, Sense::click()).clicked() {
                keep = false;
            }
        });
        egui::Area::new(egui::Id::new("yt-sheet")).order(egui::Order::Tooltip).anchor(Align2::CENTER_CENTER, vec2(0.0, 14.0 * (1.0 - theme::anim::appear(ctx, egui::Id::new("yt-dlg"))))).show(ctx, |ui| {
            theme::popup_frame()
                .multiply_with_opacity(theme::anim::appear(ctx, egui::Id::new("yt-dlg")))
                .show(ui, |ui| {
                    ui.multiply_opacity(theme::anim::appear(ctx, egui::Id::new("yt-dlg")));
                    ui.set_width(420.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(ic::YOUTUBE_LOGO).size(22.0).color(Color32::from_rgb(0xFF, 0x30, 0x30)));
                        ui.label(theme::bold("Publier sur YouTube", 16.0));
                    });
                    ui.add_space(14.0);
                    ui.label(theme::secondary("Titre", 12.0));
                    ui.add(egui::TextEdit::singleline(&mut d.title).desired_width(f32::INFINITY).char_limit(100).margin(vec2(8.0, 6.0)));
                    ui.add_space(8.0);
                    ui.label(theme::secondary("Description", 12.0));
                    ui.add(egui::TextEdit::multiline(&mut d.description).desired_width(f32::INFINITY).desired_rows(3).margin(vec2(8.0, 6.0)));
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.label(theme::secondary("Visibilité", 12.0));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            theme::segmented(ui, &mut d.privacy, &[("private", "Privée"), ("unlisted", "Non répertoriée"), ("public", "Publique")]);
                        });
                    });
                    ui.add_space(16.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::button(ui, Kind::Primary, Some(ic::UPLOAD_SIMPLE), "Publier").clicked() {
                            send = true;
                        }
                        if theme::button(ui, Kind::Secondary, None, "Annuler").clicked() {
                            keep = false;
                        }
                    });
                });
        });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            keep = false;
        }
        if send {
            self.start_upload(d);
        } else if keep {
            self.yt_dialog = Some(d);
        }
    }

    // ================================================================ Lien de stats

    /// Logo du site : cache disque, sinon téléchargement en arrière-plan (une seule fois).
    fn site_icon(&mut self, host: &str) -> Option<TextureId> {
        let arrived = std::mem::take(&mut *self.icon_inbox.lock().unwrap());
        for (h, img) in arrived {
            let tex = img.map(|i| self.ctx.load_texture(format!("site-{h}"), i, egui::TextureOptions::LINEAR));
            self.site_icons.insert(h, tex);
        }
        if let Some(t) = self.site_icons.get(host) {
            return t.as_ref().map(|t| t.id());
        }
        if let Some(img) = stats_link::cached_icon(host) {
            let tex = self.ctx.load_texture(format!("site-{host}"), color_image(&img), egui::TextureOptions::LINEAR);
            let id = tex.id();
            self.site_icons.insert(host.to_string(), Some(tex));
            return Some(id);
        }
        self.site_icons.insert(host.to_string(), None); // téléchargement en cours
        let (inbox, ctx, h) = (self.icon_inbox.clone(), self.ctx.clone(), host.to_string());
        std::thread::spawn(move || {
            let img = stats_link::fetch_icon(&h).map(|i| color_image(&i));
            inbox.lock().unwrap().push((h, img));
            ctx.request_repaint();
        });
        None
    }

    fn set_stats_link(&mut self, url: String) {
        self.settings.stats_link = url.clone();
        self.draft.stats_link = url.clone();
        self.shared.lock().unwrap().settings.stats_link = url;
        if let Err(e) = self.db.save_settings(&self.settings) {
            self.toast(format!("Impossible d'enregistrer le lien : {e}"), true);
        }
    }

    /// Bouton de l'en-tête : logo + nom du site, ouvre le lien. Sans lien : « Lien de stats ».
    fn stats_button(&mut self, ui: &mut Ui) {
        let url = self.settings.stats_link.clone();
        let Some(host) = stats_link::host(&url) else {
            if theme::button(ui, Kind::Plain, Some(ic::LINK_SIMPLE), "Lien de stats")
                .on_hover_text("Ajouter ton profil U.GG, OP.GG, DPM.LOL…")
                .clicked()
            {
                self.stats_edit = Some(String::new());
            }
            return;
        };
        let site = stats_link::site(&host);
        let icon = self.site_icon(&host);
        let c = p();
        let name = ui.painter().layout_no_wrap(site.name.clone(), FontId::proportional(13.0), c.text);
        let w = 10.0 + 18.0 + 7.0 + name.size().x + 8.0 + 13.0 + 10.0;
        let (rect, resp) = ui.allocate_exact_size(vec2(w, 28.0), Sense::click());
        let bg = if resp.hovered() { c.control_hi } else { c.control };
        ui.painter().rect_filled(rect, Rounding::same(7.0), bg);
        let logo = Rect::from_min_size(pos2(rect.left() + 10.0, rect.center().y - 9.0), vec2(18.0, 18.0));
        site_logo(ui, logo, &site, icon);
        let ns = name.size();
        ui.painter().galley(pos2(logo.right() + 7.0, rect.center().y - ns.y / 2.0), name, c.text);
        ui.painter().text(pos2(rect.right() - 10.0, rect.center().y), Align2::RIGHT_CENTER, ic::ARROW_SQUARE_OUT, FontId::proportional(13.0), c.text2);
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(format!("Ouvrir {url}"));
        if resp.clicked() {
            util::open_url(&url);
        }
        resp.context_menu(|ui| {
            if ui.button("Modifier le lien").clicked() {
                self.stats_edit = Some(url.clone());
                ui.close_menu();
            }
            if ui.button("Retirer le lien").clicked() {
                self.set_stats_link(String::new());
                ui.close_menu();
            }
        });
        if theme::icon_button(ui, ic::PENCIL_SIMPLE, false, "Modifier le lien").clicked() {
            self.stats_edit = Some(url);
        }
    }

    fn stats_dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(mut text) = self.stats_edit.take() else { return };
        let c = p();
        let had_link = !self.settings.stats_link.is_empty();
        let (mut keep, mut save, mut remove) = (true, false, false);
        egui::Area::new(egui::Id::new("stats-veil")).order(egui::Order::Foreground).fixed_pos(pos2(0.0, 0.0)).show(ctx, |ui| {
            let r = ctx.screen_rect();
            ui.painter().rect_filled(r, Rounding::ZERO, Color32::from_black_alpha((110.0 * theme::anim::appear(ctx, egui::Id::new("stats-dlg"))) as u8));
            if ui.allocate_rect(r, Sense::click()).clicked() {
                keep = false;
            }
        });
        let icons = &self.site_icons;
        egui::Area::new(egui::Id::new("stats-sheet")).order(egui::Order::Tooltip).anchor(Align2::CENTER_CENTER, vec2(0.0, 14.0 * (1.0 - theme::anim::appear(ctx, egui::Id::new("stats-dlg"))))).show(ctx, |ui| {
            theme::popup_frame()
                .multiply_with_opacity(theme::anim::appear(ctx, egui::Id::new("stats-dlg")))
                .show(ui, |ui| {
                    ui.multiply_opacity(theme::anim::appear(ctx, egui::Id::new("stats-dlg")));
                    ui.set_width(420.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(ic::LINK_SIMPLE).size(20.0).color(c.accent));
                        ui.label(theme::bold("Lien de stats", 16.0));
                    });
                    ui.add_space(6.0);
                    ui.label(theme::secondary("Colle le lien de ton profil : U.GG, OP.GG, DPM.LOL, League of Graphs, Mobalytics…", 12.0));
                    ui.add_space(12.0);
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut text)
                            .hint_text("https://www.op.gg/summoners/euw/…")
                            .desired_width(f32::INFINITY)
                            .margin(vec2(8.0, 6.0)),
                    );
                    if !edit.has_focus() && text.is_empty() {
                        edit.request_focus();
                    }
                    let link = stats_link::normalize(&text);
                    let host = link.as_deref().and_then(stats_link::host);
                    ui.add_space(10.0);
                    ui.horizontal(|ui| match &host {
                        Some(h) => {
                            let site = stats_link::site(h);
                            let icon = icons.get(h).and_then(|t| t.as_ref().map(|t| t.id()));
                            let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                            site_logo(ui, r, &site, icon);
                            ui.label(theme::bold(site.name, 13.0));
                            ui.label(theme::secondary("détecté", 12.0));
                        }
                        None if text.trim().is_empty() => {
                            ui.label(theme::secondary("Le site est reconnu automatiquement.", 12.0));
                        }
                        None => {
                            ui.label(RichText::new("Ce lien n'est pas valide").size(12.0).color(c.red));
                        }
                    });
                    if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && link.is_some() {
                        save = true;
                    }
                    ui.add_space(16.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_enabled_ui(link.is_some(), |ui| {
                            if theme::button(ui, Kind::Primary, None, "Enregistrer").clicked() {
                                save = true;
                            }
                        });
                        if theme::button(ui, Kind::Secondary, None, "Annuler").clicked() {
                            keep = false;
                        }
                        if had_link && theme::button(ui, Kind::Destructive, None, "Retirer").clicked() {
                            remove = true;
                        }
                    });
                });
        });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            keep = false;
        }
        if save {
            if let Some(url) = stats_link::normalize(&text) {
                self.set_stats_link(url);
            }
        } else if remove {
            self.set_stats_link(String::new());
        } else if keep {
            self.stats_edit = Some(text);
        }
    }

    fn wants_dark(s: &Settings) -> bool {
        match s.appearance {
            Appearance::Dark => true,
            Appearance::Light => false,
            Appearance::System => theme::system_dark(),
        }
    }

    fn toast(&mut self, text: String, error: bool) {
        // Même message déjà affiché : on le prolonge au lieu d'en empiler un autre.
        if let Some(t) = self.toasts.iter_mut().find(|t| t.text == text) {
            t.at = Instant::now();
            return;
        }
        self.toasts.push(Toast { text, error, at: Instant::now(), born: Instant::now() });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    fn reload(&mut self) {
        // Les coachs connectés voient tout de suite le changement (corbeille…).
        host::library_changed();
        self.videos = self.db.list();
        self.events = self.db.all_events();
        self.reviews = self.db.reviews();
        self.yt_urls = self.db.youtube_urls();
        self.ann.annotated = self.db.annotated_videos();
        if let Some(pv) = &self.player_video {
            if let Some(v) = self.videos.iter().find(|v| v.uuid == pv.uuid) {
                self.player_video = Some(v.clone());
            }
        }
    }

    fn status(&self) -> Status {
        let r = self.shared.lock().unwrap();
        Status {
            buffer: r.is_running(),
            recording: r.recording.as_ref().map(|s| (s.started.elapsed().as_secs_f64(), s.game.clone())),
            ffmpeg: r.ffmpeg.is_some(),
        }
    }

    fn process_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                AppEvent::VideoSaved { uuid, kind, open } => {
                    self.thumbs.remove(&uuid);
                    self.reload();
                    // Fin de partie : la vidéo s'ouvre, le message serait redondant.
                    let opened = open
                        && self.player.is_none()
                        && match self.videos.iter().find(|v| v.uuid == uuid).cloned() {
                            Some(v) => {
                                self.open_player(v);
                                self.player.is_some()
                            }
                            None => false,
                        };
                    if !opened {
                        self.toast(format!("{} enregistré dans la bibliothèque", util::kind_label(&kind)), false);
                    }
                }
                AppEvent::ThumbReady(uuid) => {
                    self.thumbs.remove(&uuid);
                    self.thumbs.remove(&format!("r:{uuid}"));
                }
                AppEvent::LibraryChanged => self.reload(),
                AppEvent::Error(e) => self.toast(e, true),
                AppEvent::Info(i) => self.toast(i, false),
                AppEvent::GameStarted => self.close_player(),
                AppEvent::Coach(ev) => self.coach_event(ev),
            }
        }
    }

    // ================================================================ Miniatures

    fn thumb(&mut self, v: &VideoRow) -> Option<TextureId> {
        let remote = is_remote(v);
        let key = if remote { format!("r:{}", v.uuid) } else { v.uuid.clone() };
        if let Some(t) = self.thumbs.get(&key) {
            return t.as_ref().map(|t| t.id());
        }
        // Vidéo d'un joueur : miniature reçue avec sa bibliothèque, jamais générée ici.
        let path = match (&self.coach.remote, remote) {
            (Some(s), true) => s.thumb_dir().join(format!("{}.jpg", v.uuid)),
            _ => paths::get().thumbs.join(format!("{}.jpg", v.uuid)),
        };
        let tex = image::open(&path).ok().map(|img| {
            let img = img.to_rgba8();
            let size = [img.width() as usize, img.height() as usize];
            self.ctx.load_texture(&key, egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()), egui::TextureOptions::LINEAR)
        });
        if tex.is_none() && !remote && self.thumb_requested.insert(v.uuid.clone()) {
            if let Some(job) = self.shared.lock().unwrap().job_ctx() {
                let (uuid, src, dur) = (v.uuid.clone(), PathBuf::from(&v.path), v.duration);
                std::thread::spawn(move || {
                    if ffmpeg::thumbnail(&job.ffmpeg, &src, &path, (dur / 2.0).min(3.0)).is_ok() {
                        job.send(AppEvent::ThumbReady(uuid));
                    }
                });
            }
        }
        let id = tex.as_ref().map(|t| t.id());
        self.thumbs.insert(key, tex);
        id
    }

    fn paint_image(ui: &Ui, rect: Rect, tex: Option<TextureId>, rounding: Rounding) {
        match tex {
            Some(id) => {
                egui::Image::new((id, rect.size())).rounding(rounding).paint_at(ui, rect);
            }
            None => {
                ui.painter().rect_filled(rect, rounding, p().thumb);
                ui.painter().text(rect.center(), Align2::CENTER_CENTER, ic::FILM_STRIP, FontId::proportional(26.0), p().text3);
            }
        }
    }

    // ================================================================ Barre latérale

    fn sidebar(&mut self, ctx: &egui::Context) {
        let c = p();
        let st = self.status();
        let live: Vec<&VideoRow> = self.videos.iter().filter(|v| !v.recycled()).collect();
        let count = |f: &dyn Fn(&VideoRow) -> bool| live.iter().filter(|v| f(v)).count();
        let counts = [
            count(&|_| true),
            count(&|v| v.kind == "replay"),
            count(&|v| v.kind == "recording"),
            count(&|v| v.kind == "clip"),
            count(&|v| v.favorite),
            self.videos.iter().filter(|v| v.recycled()).count(),
        ];
        let mut game_names: Vec<String> = live.iter().filter_map(|v| v.game.clone()).collect();
        game_names.sort();
        game_names.dedup();
        let games: Vec<(String, usize)> = game_names
            .into_iter()
            .map(|g| {
                let n = live.iter().filter(|v| v.game.as_deref() == Some(g.as_str())).count();
                (g, n)
            })
            .collect();
        drop(live);

        let fold = theme::anim::flag(ctx, egui::Id::new("side_fold"), self.settings.sidebar_collapsed, theme::anim::SLOW);
        egui::SidePanel::left("sidebar")
            .exact_width(egui::lerp(SIDEBAR_W..=SIDEBAR_FOLDED_W, fold))
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::none().fill(c.sidebar).inner_margin(Margin { left: 10.0, right: 10.0, top: 16.0, bottom: 12.0 }))
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                brand(ui);
                ui.add_space(18.0);

                let items: [(Coll, &str, &str, usize); 4] = [
                    (Coll::All, ic::SQUARES_FOUR, "Toutes les vidéos", counts[0]),
                    (Coll::Replays, ic::ARROW_COUNTER_CLOCKWISE, "Replays", counts[1]),
                    (Coll::Recordings, ic::VIDEO_CAMERA, "Enregistrements", counts[2]),
                    (Coll::Clips, ic::SCISSORS, "Clips", counts[3]),
                ];
                side_header(ui, "Bibliothèque");
                for (coll, icon, label, n) in items {
                        if coll == Coll::Replays && n == 0 {
                            continue; // anciens replays seulement
                        }
                    let sel = matches!(self.view, View::Library | View::Player) && self.coll == coll;
                    let item = side_item(ui, icon, label, Some(n), sel);
                    if item.clicked() {
                        theme::title_fly(ui.ctx(), item.rect);
                        self.go_collection(coll);
                    }
                }
                ui.add_space(12.0);
                side_header(ui, "Collections");
                for (coll, icon, label, n) in [
                    (Coll::Favorites, ic::STAR, "Favoris", counts[4]),
                    (Coll::Trash, ic::TRASH, "Supprimés récemment", counts[5]),
                ] {
                    let sel = matches!(self.view, View::Library | View::Player) && self.coll == coll;
                    let item = side_item(ui, icon, label, Some(n), sel);
                    if item.clicked() {
                        theme::title_fly(ui.ctx(), item.rect);
                        self.go_collection(coll);
                    }
                }
                if !games.is_empty() {
                    ui.add_space(12.0);
                    side_header(ui, "Jeux");
                    for (g, n) in games {
                        let coll = Coll::Game(g.clone());
                        let sel = matches!(self.view, View::Library | View::Player) && self.coll == coll;
                        let item = side_item(ui, ic::GAME_CONTROLLER, &g, Some(n), sel);
                        if item.clicked() {
                            theme::title_fly(ui.ctx(), item.rect);
                            self.go_collection(coll);
                        }
                    }
                }

                self.coach_sidebar(ui);

                // ---- Bas : état de la capture + Réglages
                let update = self.update.lock().unwrap().clone();
                let update_label = match &update {
                    UpdateState::Available(r) => Some(format!("Mise à jour {}", r.version)),
                    UpdateState::Downloading(_, p) => Some(format!("Téléchargement… {:.0} %", p * 100.0)),
                    UpdateState::Ready(..) => Some("Mise à jour prête".to_string()),
                    _ => None,
                };
                let folded = ui.available_width() < 120.0;
                let coach_line = if self.coach_watched() { 24.0 } else { 0.0 };
                let card_h = if folded { 36.0 } else { 72.0 + coach_line };
                let bottom_h = card_h + 8.0 + if update_label.is_some() { 40.0 } else { 0.0 } + 80.0;
                ui.add_space((ui.available_height() - bottom_h).max(8.0));
                let (dot, title) = match &st.recording {
                    Some(_) => (c.red, "Enregistrement"),
                    None if st.buffer => (c.green, "Capture en cours"),
                    None => (c.text3, "Prêt à enregistrer"),
                };
                let line2 = match &st.recording {
                    Some((t, g)) => format!("{} · {}", util::fmt_dur(*t), g.clone().unwrap_or_else(|| "manuel".into())),
                    None if !st.ffmpeg => "FFmpeg introuvable".into(),
                    None if self.settings.auto_record => "Enregistrement auto des parties".into(),
                    None => format!("{} pour enregistrer", self.settings.hotkey_toggle_record),
                };
                // Point d'état : halo qui respire pendant l'enregistrement.
                let rec = theme::anim::flag(ui.ctx(), egui::Id::new("rec_card"), st.recording.is_some(), theme::anim::SLOW);
                let pulse = if st.recording.is_some() {
                    ui.ctx().request_repaint_after(Duration::from_millis(50));
                    (ui.input(|i| i.time) * 2.4).sin() as f32 * 0.5 + 0.5
                } else {
                    0.0
                };
                let status_dot = |ui: &mut Ui, at: egui::Pos2| {
                    if st.recording.is_some() || st.buffer {
                        ui.painter().circle_filled(at, 6.0 + 2.5 * pulse, dot.gamma_multiply(0.28 - 0.14 * pulse));
                    }
                    ui.painter().circle_filled(at, 3.5, dot);
                };
                let card_fill = theme::lerp_color(c.group, theme::lerp_color(c.group, c.red, 0.16), rec);
                if folded {
                    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
                    ui.painter().rect_filled(r, Rounding::same(10.0), card_fill);
                    status_dot(ui, r.center());
                    resp.on_hover_text(format!("{title}\n{line2}"));
                } else {
                egui::Frame::none()
                    .fill(card_fill)
                    .rounding(Rounding::same(10.0))
                    .inner_margin(Margin { left: 12.0, right: 10.0, top: 10.0, bottom: 10.0 })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(10.0, 16.0), Sense::hover());
                            status_dot(ui, r.center());
                            ui.add_space(2.0);
                            ui.label(theme::bold(title, 13.0));
                        });
                        ui.horizontal(|ui| {
                            ui.add_space(20.0);
                            ui.label(RichText::new(line2).size(11.5).color(if st.recording.is_some() { c.red } else { c.text2 }));
                        });
                        self.coach_status(ui);
                    });
                }
                ui.add_space(8.0);
                if let Some(label) = update_label {
                    let item = side_item(ui, ic::ARROW_CIRCLE_UP, &label, None, false);
                    if item.clicked() {
                        theme::title_fly(ui.ctx(), item.rect);
                        self.open_settings();
                    }
                }
                let (fold_icon, fold_label) = if self.settings.sidebar_collapsed {
                    (ic::CARET_DOUBLE_RIGHT, "Agrandir la barre")
                } else {
                    (ic::CARET_DOUBLE_LEFT, "Réduire la barre")
                };
                if side_item(ui, fold_icon, fold_label, None, false).clicked() {
                    self.settings.sidebar_collapsed = !self.settings.sidebar_collapsed;
                    self.draft.sidebar_collapsed = self.settings.sidebar_collapsed;
                    let _ = self.db.save_settings(&self.settings);
                }
                let item = side_item(ui, ic::GEAR_SIX, "Réglages", None, self.view == View::Settings);
                if item.clicked() {
                    theme::title_fly(ui.ctx(), item.rect);
                    self.open_settings();
                }
            });
    }

    fn go_collection(&mut self, coll: Coll) {
        self.close_player();
        self.coll = coll;
        self.view = View::Library;
    }

    fn open_settings(&mut self) {
        self.close_player();
        self.draft = self.settings.clone();
        self.outputs = audio::list_outputs();
        self.inputs = audio::list_inputs();
        self.sound_apps = crate::appsound::apps_with_sound();
        self.view = View::Settings;
    }

    // ================================================================ Bibliothèque

    fn filtered(&self) -> Vec<VideoRow> {
        let q = self.search.trim().to_lowercase();
        let source = if self.coll == Coll::Remote { &self.coach.videos } else { &self.videos };
        source
            .iter()
            .filter(|v| self.coll.matches(v))
            .filter(|v| {
                q.is_empty()
                    || self.title_of(v).to_lowercase().contains(&q)
                    || v.game.as_deref().unwrap_or("").to_lowercase().contains(&q)
            })
            .cloned()
            .collect()
    }

    fn toolbar_frame() -> egui::Frame {
        egui::Frame::none().inner_margin(Margin { left: 30.0, right: 24.0, top: 14.0, bottom: 10.0 })
    }

    fn library(&mut self, ui: &mut Ui) {
        let c = p();
        let rows = self.filtered();
        if self.coll == Coll::Remote {
            return self.remote_library(ui, rows);
        }
        let st = self.status();
        Self::toolbar_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(44.0);
                theme::page_title(ui, self.coll.icon(), &self.coll_title());
                ui.add_space(6.0);
                self.stats_button(ui);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some((t, _)) = st.recording {
                        if theme::button(ui, Kind::Destructive, Some(icf::STOP), &util::fmt_dur(t))
                            .on_hover_text(format!("Arrêter l'enregistrement ({})", self.settings.hotkey_toggle_record))
                            .clicked()
                        {
                            recorder::dispatch_async(&self.shared, Action::ToggleRecord);
                        }
                    } else if theme::button(ui, Kind::Record, Some(icf::RECORD), "Enregistrer")
                        .on_hover_text(format!("Démarrer un enregistrement ({})", self.settings.hotkey_toggle_record))
                        .clicked()
                    {
                        recorder::dispatch_async(&self.shared, Action::ToggleRecord);
                    }
                    if self.coll == Coll::Trash && !rows.is_empty() {
                        if theme::button(ui, Kind::Destructive, None, "Tout supprimer").clicked() {
                            for v in &rows {
                                let _ = self.db.delete_forever(v, false);
                                self.thumbs.remove(&v.uuid);
                            }
                            self.reload();
                        }
                    }
                    ui.add_space(4.0);
                    // Taille des cartes : petites, moyennes, grandes.
                    let mut size = self.settings.tile_size.min(2);
                    if theme::segmented(ui, &mut size, &[(0u8, ic::DOTS_NINE), (1u8, ic::GRID_FOUR), (2u8, ic::SQUARE)]) {
                        self.settings.tile_size = size;
                        self.draft.tile_size = size;
                        let _ = self.db.save_settings(&self.settings);
                        if let Some(p) = self.page.as_mut() {
                            p.1 = ui.input(|i| i.time); // rejoue l'apparition des cartes
                        }
                    }
                    ui.add_space(4.0);
                    theme::search_field(ui, &mut self.search, 200.0);
                });
            });
        });
        let r = ui.max_rect();
        theme::separator_h(ui, ui.cursor().top(), r.left()..=r.right());

        if rows.is_empty() {
            let (icon, t, s) = match self.coll {
                Coll::Trash => (ic::TRASH, "Aucun élément supprimé", "Les vidéos supprimées restent ici 30 jours."),
                Coll::Favorites => (ic::STAR, "Aucun favori", "Ajoute une vidéo aux favoris depuis le lecteur."),
                _ if !self.search.is_empty() => (ic::MAGNIFYING_GLASS, "Aucun résultat", "Essaie un autre nom."),
                _ => (ic::FILM_STRIP, "Aucune vidéo", "Lance une partie ou appuie sur F9 pour enregistrer."),
            };
            empty_state(ui, icon, t, s);
            return;
        }

        self.grid(ui, &rows);
        let _ = c;
    }

    fn grid(&mut self, ui: &mut Ui, rows: &[VideoRow]) {
        let c = p();
        let now = ui.input(|i| i.time);
        let entered = self.page.as_ref().map_or(now - 10.0, |p| p.1);
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            egui::Frame::none().inner_margin(Margin { left: 28.0, right: 28.0, top: 18.0, bottom: 28.0 }).show(ui, |ui| {
                let gap = 18.0;
                let avail = ui.available_width();
                let base = [176.0, 232.0, 320.0][self.settings.tile_size.min(2) as usize];
                let cols = ((avail + gap) / (base + gap)).floor().max(1.0) as usize;
                let w = (avail - gap * (cols as f32 - 1.0)) / cols as f32;
                let clip = ui.clip_rect();
                self.hover_seen = false;
                let mut open: Option<VideoRow> = None;
                let mut sticky: Option<(String, usize)> = None;
                let mut drawn = 0usize;
                let mut i = 0;
                while i < rows.len() {
                    let key = util::day_key(rows[i].created_ms);
                    let mut j = i;
                    while j < rows.len() && util::day_key(rows[j].created_ms) == key {
                        j += 1;
                    }
                    let head = ui
                        .horizontal(|ui| {
                            ui.label(theme::bold(util::day_label(rows[i].created_ms), 16.0));
                            theme::pill(ui, &(j - i).to_string(), c.text2);
                        })
                        .response
                        .rect;
                    ui.add_space(10.0);
                    for chunk in rows[i..j].chunks(cols) {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for v in chunk {
                                // Apparition en cascade à l'arrivée sur la page.
                                let delay = drawn.min(14) as f64 * 0.022;
                                let e = theme::anim::ease_out(((now - entered - delay) / 0.26) as f32);
                                drawn += 1;
                                let resp = if e < 1.0 {
                                    ui.ctx().request_repaint();
                                    ui.scope(|ui| {
                                        ui.multiply_opacity(e);
                                        self.tile(ui, v, w, (1.0 - e) * 14.0)
                                    })
                                    .inner
                                } else {
                                    self.tile(ui, v, w, 0.0)
                                };
                                if resp.clicked() {
                                    open = Some(v.clone());
                                }
                            }
                        });
                        ui.add_space(gap);
                    }
                    ui.add_space(8.0);
                    // Le jour en cours de lecture reste affiché en haut de la liste.
                    if head.top() < clip.top() && ui.cursor().top() > clip.top() + 44.0 {
                        sticky = Some((util::day_label(rows[i].created_ms), j - i));
                    }
                    i = j;
                }
                if let Some((label, n)) = sticky {
                    let band = Rect::from_min_max(clip.left_top(), pos2(clip.right(), clip.top() + 38.0));
                    let painter = ui.painter().with_clip_rect(clip);
                    painter.rect_filled(band, Rounding::ZERO, c.bg.gamma_multiply(0.94));
                    painter.hline(band.x_range(), band.bottom(), Stroke::new(1.0_f32, c.separator.gamma_multiply(0.6)));
                    let g = painter.layout_no_wrap(label, FontId::new(14.0, theme::bold_family()), c.text);
                    let x = band.left() + 28.0;
                    let gw = g.size().x;
                    painter.galley(pos2(x, band.center().y - g.size().y / 2.0), g, c.text);
                    painter.text(pos2(x + gw + 10.0, band.center().y), Align2::LEFT_CENTER, n.to_string(), FontId::new(11.5, theme::bold_family()), c.text2);
                }
                if !self.hover_seen {
                    self.hover_since = None;
                    self.preview = None;
                }
                if let Some(v) = open {
                    self.preview = None;
                    self.open_player(v);
                }
            });
        });
    }

    /// Aperçu vidéo de la carte survolée : démarre après un court arrêt de la
    /// souris, tourne en boucle, jamais pendant un enregistrement (le jeu d'abord).
    fn hover_preview(&mut self, ctx: &egui::Context, v: &VideoRow) -> Option<(TextureId, f32)> {
        self.hover_seen = true;
        if self.hover_since.as_ref().map_or(true, |(u, _)| *u != v.uuid) {
            self.hover_since = Some((v.uuid.clone(), Instant::now()));
            self.preview = None;
        }
        let waited = self.hover_since.as_ref().map_or(0.0, |(_, t)| t.elapsed().as_secs_f32());
        if waited < 0.45 {
            ctx.request_repaint_after(Duration::from_millis(60));
            return None;
        }
        let restart = self.preview.as_ref().map_or(true, |pv| pv.done);
        if restart {
            if is_remote(v) || v.duration < 2.0 || self.status().recording.is_some() {
                return None;
            }
            let ff = self.shared.lock().unwrap().ffmpeg.clone()?;
            let keep = self.preview.as_mut().and_then(|pv| pv.take_texture());
            let at = (v.duration * 0.3).min(v.duration - crate::preview::LOOP_SECS as f64).max(0.0);
            self.preview = crate::preview::Preview::start(&ff, std::path::Path::new(&v.path), at, keep);
        }
        let pv = self.preview.as_mut()?;
        let tex = pv.tick(ctx)?;
        Some((tex, pv.progress()))
    }

    /// Carte d'une vidéo. `dy` : décalage vertical de l'animation d'entrée.
    fn tile(&mut self, ui: &mut Ui, v: &VideoRow, w: f32, dy: f32) -> egui::Response {
        let c = p();
        let th = w * 9.0 / 16.0;
        let (slot, resp) = ui.allocate_exact_size(vec2(w, th + 60.0), Sense::click());
        if !ui.is_rect_visible(slot) {
            return resp;
        }
        let tex = self.thumb(v);
        let hovered = resp.hovered();
        // Animations liées à la vidéo (pas à sa place dans la grille).
        let id = egui::Id::new(("tile", &v.uuid));
        let lift = theme::anim::flag(ui.ctx(), id.with("lift"), hovered, theme::anim::BASE);
        let down = theme::anim::flag(ui.ctx(), id.with("down"), resp.is_pointer_button_down_on(), 0.08);
        // Carte : se soulève au survol, s'enfonce au clic.
        let rect = slot.translate(vec2(0.0, dy - 3.0 * lift + 1.5 * down)).shrink(1.5 * down);
        let card_r = Rounding::same(12.0);
        if lift > 0.0 {
            let shadow = egui::epaint::Shadow { offset: vec2(0.0, 8.0 * lift), blur: 22.0, spread: 0.0, color: c.shadow.gamma_multiply(lift) };
            ui.painter().add(shadow.as_shape(rect, card_r));
        }
        ui.painter().rect_filled(rect, card_r, theme::lerp_color(c.group, c.selected, lift));
        let trect = Rect::from_min_size(rect.min, vec2(rect.width(), rect.width() * 9.0 / 16.0));
        let rr = Rounding { nw: 12.0, ne: 12.0, sw: 0.0, se: 0.0 };
        match tex {
            Some(tid) => {
                // Zoom léger de la miniature dans son cadre.
                let z = 0.5 / (1.0 + 0.06 * lift);
                let uv = Rect::from_min_max(pos2(0.5 - z, 0.5 - z), pos2(0.5 + z, 0.5 + z));
                let mut img = egui::epaint::RectShape::filled(trect, rr, Color32::WHITE);
                img.fill_texture_id = tid;
                img.uv = uv;
                ui.painter().add(img);
            }
            None => Self::paint_image(ui, trect, None, rr),
        }
        // Aperçu vidéo : fondu par-dessus la miniature, fine barre d'avancement.
        let live = if hovered { self.hover_preview(ui.ctx(), v) } else { None };
        let pv = theme::anim::flag(ui.ctx(), id.with("pv"), live.is_some(), theme::anim::SLOW);
        if let Some((tid, progress)) = live {
            let mut img = egui::epaint::RectShape::filled(trect, rr, Color32::WHITE.gamma_multiply(pv));
            img.fill_texture_id = tid;
            img.uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            ui.painter().add(img);
            let bar = Rect::from_min_max(pos2(trect.left(), trect.bottom() - 2.5), pos2(trect.left() + trect.width() * progress, trect.bottom()));
            ui.painter().rect_filled(bar, Rounding::ZERO, c.accent.gamma_multiply(pv));
        }
        if lift > 0.0 {
            ui.painter().rect_stroke(rect, card_r, Stroke::new(1.0_f32, c.accent.gamma_multiply(0.7 * lift)));
        }
        let lift_play = lift * (1.0 - pv);
        let painter = ui.painter();
        // dégradé bas pour la lisibilité
        let band = Rect::from_min_max(pos2(trect.left(), trect.bottom() - 34.0), trect.max);
        let mut mesh = egui::Mesh::default();
        let clear = Color32::from_black_alpha(0);
        let dark = Color32::from_black_alpha(150);
        mesh.colored_vertex(band.left_top(), clear);
        mesh.colored_vertex(band.right_top(), clear);
        mesh.colored_vertex(band.right_bottom(), dark);
        mesh.colored_vertex(band.left_bottom(), dark);
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        painter.add(egui::Shape::mesh(mesh));
        if lift_play > 0.0 {
            let lift = lift_play;
            painter.rect_filled(trect, rr, Color32::from_black_alpha((50.0 * lift) as u8));
            let pop = 0.8 + 0.2 * lift;
            painter.circle_filled(trect.center(), 23.0 * pop, c.accent.gamma_multiply(lift));
            painter.text(
                trect.center() + vec2(2.0, 0.0),
                Align2::CENTER_CENTER,
                icf::PLAY,
                FontId::new(18.0 * pop, theme::fill_family()),
                c.on_accent.gamma_multiply(lift),
            );
        }
        let kind_icon = match v.kind.as_str() {
            "replay" => ic::ARROW_COUNTER_CLOCKWISE,
            "recording" => ic::VIDEO_CAMERA,
            _ => ic::SCISSORS,
        };
        painter.text(trect.left_bottom() + vec2(9.0, -8.0), Align2::LEFT_BOTTOM, kind_icon, FontId::proportional(14.0), Color32::WHITE);
        let annotated = if is_remote(v) {
            self.coach.remote.as_ref().is_some_and(|s| !s.annotations(&v.uuid).is_empty())
        } else {
            self.ann.annotated.contains(&v.uuid)
        };
        let mut badge_x = 30.0;
        if annotated {
            painter.text(trect.left_bottom() + vec2(badge_x, -8.0), Align2::LEFT_BOTTOM, ic::PENCIL_SIMPLE_LINE, FontId::proportional(14.0), Color32::WHITE);
            badge_x += 21.0;
        }
        // Icônes des modules (demande de review, vidéo téléchargée…).
        for icon in self.coaching_badges(v).into_iter().chain(self.offline_badges(v)) {
            painter.text(trect.left_bottom() + vec2(badge_x, -8.0), Align2::LEFT_BOTTOM, icon, FontId::proportional(14.0), Color32::WHITE);
            badge_x += 21.0;
        }
        painter.text(
            trect.right_bottom() + vec2(-9.0, -8.0),
            Align2::RIGHT_BOTTOM,
            util::fmt_dur(v.duration),
            FontId::new(12.0, theme::bold_family()),
            Color32::WHITE,
        );
        if v.favorite {
            painter.text(trect.right_top() + vec2(-8.0, 7.0), Align2::RIGHT_TOP, icf::STAR, FontId::new(15.0, theme::fill_family()), Color32::WHITE);
        }
        // Analyse terminée par un coach : pastille verte, avec un point tant
        // que le joueur n'a pas ouvert la vidéo.
        let review = if is_remote(v) {
            self.coach.remote.as_ref().filter(|s| s.reviewed(&v.uuid)).map(|_| ("Analysée".to_string(), true))
        } else {
            self.reviews.iter().find(|r| r.video == v.uuid).map(|r| (format!("Analysée · {}", util::truncate(&r.coach_name, 14)), r.seen))
        };
        if let Some((label, seen)) = review {
            let font = FontId::new(11.5, theme::bold_family());
            let galley = painter.layout_no_wrap(format!("{} {label}", icf::CHECK_CIRCLE), font, Color32::WHITE);
            let extra = if seen { 0.0 } else { 12.0 };
            let x = if v.favorite { 30.0 } else { 8.0 };
            let chip = Rect::from_min_size(
                pos2(trect.right() - x - galley.size().x - 16.0 - extra, trect.top() + 8.0),
                galley.size() + vec2(16.0 + extra, 6.0),
            );
            painter.rect_filled(chip, Rounding::same(chip.height() / 2.0), c.green.gamma_multiply(0.92));
            painter.galley(chip.min + vec2(8.0, 3.0), galley, Color32::WHITE);
            if !seen {
                painter.circle_filled(pos2(chip.right() - 10.0, chip.center().y), 3.5, Color32::WHITE);
            }
        }
        // K/D/A de la partie
        if let Some((k, d, a)) = self.kda(v) {
            let txt = format!("{k} / {d} / {a}");
            let galley = painter.layout_no_wrap(txt, FontId::new(11.5, theme::bold_family()), Color32::WHITE);
            let chip = Rect::from_min_size(trect.left_top() + vec2(8.0, 8.0), galley.size() + vec2(14.0, 6.0));
            painter.rect_filled(chip, Rounding::same(chip.height() / 2.0), Color32::from_black_alpha(150));
            painter.galley(chip.min + vec2(7.0, 3.0), galley, Color32::WHITE);
        }
        if self.yt_urls.contains_key(&v.uuid) {
            let x = if v.favorite { -28.0 } else { -8.0 };
            painter.text(trect.right_top() + vec2(x, 6.0), Align2::RIGHT_TOP, icf::YOUTUBE_LOGO, FontId::new(16.0, theme::fill_family()), Color32::WHITE);
        }
        let max_chars = ((w - 24.0) / 6.9) as usize;
        painter.text(
            rect.min + vec2(12.0, th + 11.0),
            Align2::LEFT_TOP,
            util::truncate(&self.title_of(v), max_chars),
            FontId::new(13.5, theme::bold_family()),
            c.text,
        );
        let meta = format!(
            "{} · {} · {}",
            v.game.clone().unwrap_or_else(|| util::kind_label(&v.kind).to_string()),
            util::fmt_time(v.created_ms),
            util::fmt_size(v.size)
        );
        painter.text(rect.min + vec2(12.0, th + 32.0), Align2::LEFT_TOP, util::truncate(&meta, max_chars + 4), FontId::proportional(12.0), c.text2);
        // 1.6.0 offline : progression, « Non téléchargée », menu Télécharger.
        self.offline_tile(ui, &resp, trect, v);
        if resp.clicked() {
            self.hero_from = Some((trect, tex));
        }
        // Retour du lecteur : la vidéo revient se poser sur sa carte.
        if let Some(h) = self.hero.as_ref().filter(|h| h.closing && h.uuid == v.uuid) {
            let t = h.at.elapsed().as_secs_f32() / HERO_SECS;
            if let (Some(tid), true) = (tex, t < 1.0) {
                paint_hero(ui.ctx(), tid, h.from, trect, theme::anim::ease_out(t), 1.0 - t * t * t);
            }
        }
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    }

    // ================================================================ Lecteur

    fn open_player(&mut self, v: VideoRow) {
        // 1.6.0 offline : joueur hors ligne et vidéo non téléchargée.
        if self.offline_blocked(&v) {
            return;
        }
        if !is_remote(&v) && !std::path::Path::new(&v.path).exists() {
            self.toast("Fichier introuvable sur le disque".into(), true);
            return;
        }
        let Some(ff) = self.shared.lock().unwrap().ffmpeg.clone() else {
            self.toast("FFmpeg introuvable".into(), true);
            return;
        };
        if self.live.as_ref().is_some_and(|l| l.uuid != v.uuid) {
            self.live_stop();
        }
        match Player::open(&ff, std::path::Path::new(&v.path), &v.uuid) {
            Ok(pl) => {
                if !is_remote(&v) && self.reviews.iter().any(|r| r.video == v.uuid && !r.seen) {
                    let _ = self.db.mark_reviews_seen(&v.uuid);
                    self.reviews = self.db.reviews();
                }
                self.hero = self.hero_from.take().map(|(from, tex)| Hero { uuid: v.uuid.clone(), tex, from, at: Instant::now(), closing: false });
                self.player = Some(pl);
                self.player_video = Some(v);
                self.ann.drawing = None;
                self.load_annotations();
                self.panel_open = false;
                self.view = View::Player;
                self.trim = None;
                self.rename = None;
                self.scrub = None;
                self.confirm_delete = false;
            }
            Err(e) => self.toast(e, true),
        }
    }

    fn close_player(&mut self) {
        if self.fullscreen {
            self.fullscreen = false;
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
        self.live_stop();
        self.hero = None;
        if let (View::Player, Some(v)) = (self.view, &self.player_video) {
            if self.player_rect.is_positive() {
                self.hero = Some(Hero { uuid: v.uuid.clone(), tex: None, from: self.player_rect, at: Instant::now(), closing: true });
            }
        }
        self.player_rect = Rect::NOTHING;
        self.player = None;
        self.player_video = None;
        self.trim = None;
        self.ann.drawing = None;
        self.ann.list.clear();
        if self.view == View::Player {
            self.view = View::Library;
        }
    }

    fn set_fullscreen(&mut self, on: bool) {
        self.fullscreen = on;
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
    }

    fn player_view(&mut self, ui: &mut Ui) {
        let Some(v) = self.player_video.clone() else {
            self.view = View::Library;
            return;
        };
        let Some(mut pl) = self.player.take() else {
            self.view = View::Library;
            return;
        };
        pl.update(ui.ctx());
        let mut close = false;
        let evs = self.video_events(&v);

        // Clavier
        let typing = ui.ctx().wants_keyboard_input() || self.yt_dialog.is_some();
        let mut esc_used = false;
        if !typing && !self.fullscreen {
            esc_used = self.drawing_keys(ui, &mut pl, &v);
        }
        // 1.6.0 review : N (écrire une note), Échap (quitter la revue des morts).
        if !typing && !self.fullscreen && !esc_used {
            esc_used = self.review_keys(ui, &v);
        }
        if !typing {
            let (space, left, right, f, esc, shift, prev_frame, next_frame) = ui.input(|i| {
                (
                    i.key_pressed(egui::Key::Space),
                    i.key_pressed(egui::Key::ArrowLeft),
                    i.key_pressed(egui::Key::ArrowRight),
                    i.key_pressed(egui::Key::F),
                    i.key_pressed(egui::Key::Escape),
                    i.modifiers.shift,
                    i.key_pressed(egui::Key::Comma),
                    i.key_pressed(egui::Key::Period),
                )
            });
            if space {
                pl.toggle_pause();
            }
            // ← → : 5 s ; Maj + ← → : 1 s ; , . : image par image.
            let jump = if shift { 1.0 } else { 5.0 };
            if left {
                pl.seek(pl.position() - jump);
            }
            if right {
                pl.seek(pl.position() + jump);
            }
            if prev_frame {
                pl.step(-1);
            }
            if next_frame {
                pl.step(1);
            }
            if f {
                self.set_fullscreen(!self.fullscreen);
            }
            if esc && !esc_used {
                if self.fullscreen {
                    self.set_fullscreen(false);
                } else if self.trim.is_some() {
                    self.trim = None;
                } else {
                    close = true;
                }
            }
        }
        if ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
            self.last_mouse_move = Instant::now();
        }

        if self.fullscreen {
            let full = ui.max_rect();
            ui.painter().rect_filled(full, Rounding::ZERO, Color32::BLACK);
            let vr = fit(full, pl.aspect());
            let resp = ui.interact(full, ui.id().with("fs-video"), Sense::click());
            if let Some(t) = pl.texture() {
                egui::Image::new((t, vr.size())).paint_at(ui, vr);
            }
            self.annotation_layer(ui, vr, &mut pl, &v, false);
            self.live_frame(ui, vr, &pl, &v);
            if resp.double_clicked() {
                self.set_fullscreen(false);
            } else if resp.clicked() {
                pl.toggle_pause();
            }
            let show = self.last_mouse_move.elapsed() < Duration::from_millis(2500) || pl.paused;
            if show {
                let w = (full.width() - 80.0).min(900.0);
                let bar = Rect::from_center_size(pos2(full.center().x, full.bottom() - 48.0), vec2(w, 52.0));
                ui.painter().rect_filled(bar, Rounding::same(12.0), Color32::from_black_alpha(185));
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(bar.shrink2(vec2(14.0, 0.0))).layout(Layout::left_to_right(Align::Center)));
                self.controls(&mut child, &mut pl, &v, true);
            } else {
                ui.ctx().set_cursor_icon(egui::CursorIcon::None);
            }
            ui.ctx().request_repaint_after(Duration::from_millis(250));
            self.player = Some(pl);
            return;
        }

        // En-tête de la page Lecteur (retour à gauche, actions groupées à droite)
        let c = p();
        let _ = event_chip as fn(&mut Ui, &GameEvent, f64) -> egui::Response;
        let mut toggle_draw = false;
        Self::toolbar_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(40.0);
                if theme::button(ui, Kind::Secondary, Some(ic::ARROW_LEFT), &self.coll_title()).clicked() {
                    close = true;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if theme::icon_button(ui, ic::SIDEBAR_SIMPLE, self.panel_open, "Notes et coaching").clicked() {
                        self.panel_open = !self.panel_open;
                    }
                    if is_remote(&v) {
                        theme::separator_v(ui, 32.0);
                        self.offline_toolbar(ui, &v);
                        self.coaching_toolbar(ui, &mut pl, &v);
                        if theme::icon_button(ui, ic::PENCIL_SIMPLE_LINE, self.ann.drawing.is_some(), "Annoter : le joueur verra tes dessins (D)").clicked() {
                            toggle_draw = true;
                        }
                        self.live_toolbar(ui, &v);
                    } else if v.recycled() {
                        theme::separator_v(ui, 32.0);
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let label = if self.confirm_delete { "Confirmer la suppression" } else { "Supprimer" };
                        if theme::button(ui, Kind::Destructive, None, label).clicked() {
                            if self.confirm_delete {
                                let _ = self.db.delete_forever(&v, false);
                                self.thumbs.remove(&v.uuid);
                                close = true;
                                self.reload();
                            } else {
                                self.confirm_delete = true;
                            }
                        }
                        if theme::button(ui, Kind::Secondary, Some(ic::ARROW_COUNTER_CLOCKWISE), "Restaurer").clicked() {
                            let _ = self.db.set_recycled(&v.uuid, false);
                            self.reload();
                        }
                    } else {
                        if theme::icon_button(ui, ic::PENCIL_SIMPLE_LINE, self.ann.drawing.is_some(), "Annoter (D)").clicked() {
                            toggle_draw = true;
                        }

                        theme::separator_v(ui, 32.0);

                        // Groupe Édition : Découper, Renommer, Favori, Supprimer
                        if theme::icon_button(ui, ic::TRASH, false, "Mettre à la corbeille").clicked() {
                            let _ = self.db.set_recycled(&v.uuid, true);
                            self.reload();
                            self.toast("Déplacé dans « Supprimés récemment »".into(), false);
                            close = true;
                        }
                        if theme::icon_button(ui, if v.favorite { icf::STAR } else { ic::STAR }, v.favorite, "Favori").clicked() {
                            let _ = self.db.set_favorite(&v.uuid, !v.favorite);
                            self.reload();
                        }
                        if theme::icon_button(ui, ic::PENCIL_SIMPLE, self.rename.is_some(), "Renommer").clicked() {
                            self.rename = if self.rename.is_some() { None } else { Some(self.title_of(&v)) };
                        }
                        if theme::icon_button(ui, ic::SCISSORS, self.trim.is_some(), "Couper un clip").clicked() {
                            self.trim = if self.trim.is_some() {
                                None
                            } else {
                                let pos = pl.position();
                                let d = pl.duration();
                                let start = (pos - 5.0).max(0.0);
                                Some((start, (start + 15.0).min(d)))
                            };
                        }

                        theme::separator_v(ui, 32.0);

                        // Groupe Partage : YouTube, Discord, Dossier
                        if theme::icon_button(ui, ic::FOLDER_OPEN, false, "Afficher dans l'Explorateur").clicked() {
                            util::reveal(&v.path);
                        }
                        self.export_toolbar(ui, &mut pl, &v);
                        let uploading = self.uploads.get(&v.uuid).map(|s| match &*s.lock().unwrap() { Upload::Running(f) => *f, _ => 1.0 });
                        if let Some(f) = uploading {
                            ui.add(egui::Spinner::new().size(14.0));
                            ui.label(theme::secondary(format!("YouTube {:.0} %", f * 100.0), 12.0));
                        } else if let Some(url) = self.yt_urls.get(&v.uuid).cloned() {
                            if theme::icon_button(ui, icf::YOUTUBE_LOGO, true, "Ouvrir sur YouTube (déjà publié)").clicked() {
                                util::open_external(&url);
                            }
                        } else if theme::icon_button(ui, ic::YOUTUBE_LOGO, false, "Publier sur YouTube").clicked() {
                            self.open_yt_dialog(&v);
                        }

                        ui.add_space(6.0);
                        ui.spacing_mut().item_spacing.x = 6.0;
                        self.review_toolbar(ui, &mut pl, &v);
                        self.coaching_toolbar(ui, &mut pl, &v);
                        self.live_toolbar(ui, &v);
                    }
                });
            });
        });
        if toggle_draw {
            self.toggle_drawing(&mut pl, &v);
        }
        let r = ui.max_rect();
        theme::separator_h(ui, ui.cursor().top(), r.left()..=r.right());
        self.notes_tick(&mut pl, &v);

        // Panneau latéral en cartes sur fond bg (coaching puis revue des morts).
        // Le panneau glisse depuis la droite ; la vidéo se resserre en même temps.
        let slide = theme::anim::flag(ui.ctx(), egui::Id::new("player_panel_slide"), self.panel_open, theme::anim::SLOW);
        if slide > 0.0 {
            egui::SidePanel::right("player_panel")
                .resizable(false)
                .show_separator_line(false)
                .exact_width(320.0 * slide)
                .frame(egui::Frame::none().fill(c.bg))
                .show_inside(ui, |ui| {
                    ui.multiply_opacity(slide);
                    let full = Rect::from_min_size(ui.max_rect().min + vec2(8.0, 20.0), vec2(288.0, (ui.max_rect().height() - 40.0).max(0.0)));
                    let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(full));
                    egui::ScrollArea::vertical().id_salt("player_panel_scroll").auto_shrink([false, false]).show(&mut inner, |ui| {
                        self.coaching_panel(ui, &mut pl, &v);
                        self.notes_panel(ui, &mut pl, &v);
                    });
                });
        }

        let right_margin = egui::lerp(30.0..=16.0, slide);
        egui::Frame::none().inner_margin(Margin { left: 30.0, right: right_margin, top: 20.0, bottom: 20.0 }).show(ui, |ui| {
            let avail = ui.available_rect_before_wrap();
            let controls_h = 48.0;
            let info_h = 56.0;
            let events_h = if evs.is_empty() { 0.0 } else { 38.0 };
            let chrome_h = 12.0 + controls_h + 14.0 + info_h + events_h;
            let max_video_h = (avail.height() - chrome_h).max(160.0);
            let fitted = fit(Rect::from_min_size(avail.min, vec2(avail.width(), max_video_h)), pl.aspect());
            let v_size = fitted.size();
            let top_pad = ((avail.height() - (v_size.y + chrome_h)) * 0.35).max(0.0);
            if top_pad > 0.0 {
                ui.add_space(top_pad);
            }
            let (outer, resp) = ui.allocate_exact_size(vec2(avail.width(), v_size.y), Sense::click());
            let vr = Rect::from_center_size(outer.center(), v_size);
            let v_shadow = egui::Shadow { offset: vec2(0.0, 8.0), blur: 24.0, spread: 0.0, color: c.shadow };
            ui.painter().add(v_shadow.as_shape(vr, Rounding::same(12.0)));
            ui.painter().rect_filled(vr, Rounding::same(12.0), Color32::BLACK);
            if let Some(t) = pl.texture() {
                egui::Image::new((t, vr.size())).rounding(Rounding::same(12.0)).paint_at(ui, vr);
            }
            self.player_rect = vr;
            // Ouverture : la miniature de la carte s'agrandit jusqu'ici, puis laisse place à la vidéo.
            if let Some(h) = self.hero.as_ref().filter(|h| !h.closing) {
                let t = h.at.elapsed().as_secs_f32() / HERO_SECS;
                let waiting = pl.texture().is_none() && t < 4.0;
                match h.tex {
                    Some(tid) if t < 1.0 || waiting => {
                        let fade = if t < 1.0 || waiting { 1.0 } else { 0.0 };
                        paint_hero(ui.ctx(), tid, h.from, vr, theme::anim::ease_out(t), fade);
                    }
                    _ => self.hero = None,
                }
            }
            let drawing = self.ann.drawing.is_some();
            if pl.paused && !pl.ended && !drawing {
                ui.painter().circle_filled(vr.center(), 30.0, Color32::from_black_alpha(150));
                ui.painter().text(vr.center() + vec2(2.0, 0.0), Align2::CENTER_CENTER, icf::PLAY, FontId::new(23.0, theme::fill_family()), Color32::WHITE);
            }
            self.annotation_layer(ui, vr, &mut pl, &v, true);
            self.live_frame(ui, vr, &pl, &v);
            self.drawing_bar(ui, vr, &mut pl, &v);
            if drawing {
                // Le clic sert à dessiner.
            } else if resp.double_clicked() {
                self.set_fullscreen(true);
            } else if resp.clicked() {
                pl.toggle_pause();
            }

            let col_w = vr.width().max(360.0).min(avail.width());
            let col_x = (vr.center().x - col_w / 2.0).max(avail.left());

            // Barre de contrôle dans une carte aux coins 12 sans bordure
            ui.add_space(12.0);
            let card_rect = Rect::from_min_size(pos2(col_x, ui.cursor().top()), vec2(col_w, controls_h));
            ui.painter().rect_filled(card_rect, Rounding::same(12.0), c.group);
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(card_rect.shrink2(vec2(12.0, 0.0))).layout(Layout::left_to_right(Align::Center)));
            self.controls(&mut child, &mut pl, &v, false);
            ui.advance_cursor_after_rect(card_rect);
            ui.add_space(14.0);

            // Infos : titre en gras 20, pastilles type/jeu et métadonnées en text2
            let info = Rect::from_min_size(pos2(col_x, ui.cursor().top()), vec2(col_w, info_h));
            let mut iu = ui.new_child(egui::UiBuilder::new().max_rect(info).layout(Layout::top_down(Align::Min)));
            iu.horizontal(|ui| {
                if let Some(buf) = self.rename.as_mut() {
                    let r = ui.add(
                        egui::TextEdit::singleline(buf)
                            .font(FontId::new(20.0, theme::bold_family()))
                            .desired_width((col_w * 0.65).max(200.0))
                            .margin(vec2(8.0, 4.0)),
                    );
                    r.request_focus();
                    if r.lost_focus() {
                        let name = buf.clone();
                        self.rename = None;
                        // Titre laissé tel quel : il reste automatique. Vide : il le redevient.
                        if name.trim() != self.title_of(&v) {
                            let _ = self.db.rename(&v.uuid, &name);
                        }
                        self.reload();
                    }
                } else {
                    ui.label(theme::bold(self.title_of(&v), 20.0));
                }
            });
            iu.add_space(5.0);
            iu.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                theme::pill(ui, util::kind_label(&v.kind), c.accent);
                if let Some(g) = &v.game {
                    theme::pill(ui, g, c.teal);
                }
                let details = format!(
                    "{}  ·  {}×{}  ·  {}",
                    util::fmt_date_long(v.created_ms),
                    pl.info.width,
                    pl.info.height,
                    util::fmt_size(v.size)
                );
                ui.label(theme::secondary(details, 12.5));
            });
            ui.advance_cursor_after_rect(info);

            // Moments forts (kills, morts, objectifs) : clic = aller 3 s avant
            if !evs.is_empty() {
                ui.add_space(8.0);
                let row = Rect::from_min_size(pos2(col_x, ui.cursor().top()), vec2(col_w, 30.0));
                let mut eu = ui.new_child(egui::UiBuilder::new().max_rect(row).layout(Layout::left_to_right(Align::Center)));
                egui::ScrollArea::horizontal().id_salt("events").show(&mut eu, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        for (t, e) in &evs {
                            if theme::event_pill(ui, event_icon(&e.kind), &e.label, &util::fmt_dur(*t), event_color(&e.kind)).clicked() {
                                pl.seek((t - 3.0).max(0.0));
                                pl.set_paused(false);
                            }
                        }
                    });
                });
                ui.advance_cursor_after_rect(row);
            }
        });

        if close {
            self.close_player();
        } else {
            self.player = Some(pl);
        }
    }

    /// Barre de contrôle (lecture, temps, barre de progression ou de découpe).
    fn controls(&mut self, ui: &mut Ui, pl: &mut Player, v: &VideoRow, overlay: bool) {
        let c = p();
        let fg = if overlay { Color32::WHITE } else { c.text };
        let sub_fg = if overlay { Color32::from_white_alpha(185) } else { c.text2 };
        let hover_bg = if overlay { Color32::from_white_alpha(28) } else { c.control };
        let dur = pl.duration();
        let pos = self.scrub.unwrap_or_else(|| if pl.paused { pl.shown.max(pl.position()) } else { pl.position() });
        ui.spacing_mut().item_spacing.x = 10.0;

        let play_icon = if pl.paused { icf::PLAY } else { icf::PAUSE };
        let (r, resp) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(r, Rounding::same(8.0), hover_bg);
        }
        ui.painter().text(r.center(), Align2::CENTER_CENTER, play_icon, FontId::new(16.0, theme::fill_family()), fg);
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            pl.toggle_pause();
        }
        ui.label(RichText::new(util::fmt_dur(pos)).monospace().size(12.0).color(fg));

        let right_w = if self.trim.is_some() && !overlay { 268.0 } else { 206.0 };
        let bar_w = (ui.available_width() - right_w).max(80.0);

        if let (Some((mut a, mut b)), false) = (self.trim, overlay) {
            // ---- Barre de découpe (jaune, façon QuickTime)
            let (rect, _) = ui.allocate_exact_size(vec2(bar_w, 30.0), Sense::hover());
            let x_of = |t: f64| rect.left() + (t / dur.max(0.001)) as f32 * rect.width();
            let t_of = |x: f32| ((x - rect.left()) / rect.width()).clamp(0.0, 1.0) as f64 * dur;
            let painter = ui.painter();
            painter.rect_filled(rect, Rounding::same(8.0), c.control);
            let sel = Rect::from_min_max(pos2(x_of(a), rect.top()), pos2(x_of(b), rect.bottom()));
            painter.rect_filled(sel, Rounding::same(8.0), c.yellow.gamma_multiply(0.18));
            painter.rect_stroke(sel, Rounding::same(8.0), Stroke::new(2.5_f32, c.yellow));
            for (hx, handle) in [(sel.left(), TrimHandle::Start), (sel.right(), TrimHandle::End)] {
                let hr = Rect::from_center_size(pos2(hx, rect.center().y), vec2(12.0, 30.0));
                painter.rect_filled(hr, Rounding::same(4.0), c.yellow);
                painter.vline(hx, rect.center().y - 6.0..=rect.center().y + 6.0, Stroke::new(1.5_f32, Color32::from_black_alpha(130)));
                let resp = ui.interact(hr.expand(4.0), ui.id().with(("trim", handle as u8)), Sense::drag());
                if resp.drag_started() {
                    self.trim_drag = Some(handle);
                }
                if resp.dragged() {
                    if let Some(px) = resp.interact_pointer_pos() {
                        let t = t_of(px.x);
                        match handle {
                            TrimHandle::Start => a = t.min(b - 1.0).max(0.0),
                            TrimHandle::End => b = t.max(a + 1.0).min(dur),
                        }
                        if self.last_seek.elapsed() > Duration::from_millis(40) {
                            pl.preview(if handle == TrimHandle::Start { a } else { b });
                            self.last_seek = Instant::now();
                        }
                    }
                }
                if resp.drag_stopped() {
                    self.trim_drag = None;
                    pl.seek(if handle == TrimHandle::Start { a } else { b });
                }
                resp.on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
            }
            ui.painter().vline(x_of(pos), rect.top() - 2.0..=rect.bottom() + 2.0, Stroke::new(2.0_f32, c.text));
            self.trim = Some((a, b));
            ui.label(RichText::new(util::fmt_dur(b - a)).monospace().size(12.0).color(c.text2));
            if theme::button(ui, Kind::Secondary, None, "Annuler").clicked() {
                self.trim = None;
            }
            if theme::button(ui, Kind::Primary, None, "Créer le clip").clicked() {
                self.start_trim(v, a, b);
                self.trim = None;
            }
            return;
        }

        // ---- Barre de progression (rail control_hi, partie lue turquoise)
        let (rect, resp) = ui.allocate_exact_size(vec2(bar_w, 24.0), Sense::click_and_drag());
        let track = Rect::from_center_size(rect.center(), vec2(rect.width(), 5.0));
        let frac = (pos / dur.max(0.001)).clamp(0.0, 1.0) as f32;
        let painter = ui.painter();
        let base = if overlay { Color32::from_white_alpha(70) } else { c.control_hi };
        painter.rect_filled(track, Rounding::same(2.5), base);
        if frac > 0.0 {
            painter.rect_filled(Rect::from_min_size(track.min, vec2((track.width() * frac).max(4.0), 5.0)), Rounding::same(2.5), c.accent);
        }
        // Marqueurs d'événements de jeu sur la timeline
        let mut evs = self.video_events(v);
        evs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let event_x = |t: f64| track.left() + track.width() * (t / dur.max(0.001)).clamp(0.0, 1.0) as f32;
        let is_near = |t: f64| resp.hover_pos().is_some_and(|h| (event_x(t) - h.x).abs() <= 7.0);
        let ring_col = if overlay { Color32::from_black_alpha(170) } else { c.group };
        for near in [false, true] {
            for (t, e) in evs.iter().filter(|(t, _)| is_near(*t) == near) {
                let center = pos2(event_x(*t), track.center().y);
                let radius = if near { 6.5 } else { 4.5 };
                painter.circle_filled(center, radius, event_color(&e.kind));
                painter.circle_stroke(center, radius, Stroke::new(1.5_f32, ring_col));
            }
        }
        // Moments annotés : petits repères au-dessus de la barre.
        let marks = self.annotation_marks();
        let mark_near = |t: f64| resp.hover_pos().is_some_and(|h| (event_x(t) - h.x).abs() <= 6.0);
        for (t, _) in &marks {
            let x = event_x(*t);
            let big = mark_near(*t);
            let h = if big { 7.0 } else { 5.0 };
            let tip = pos2(x, track.top() - 2.0);
            let col = if overlay { Color32::WHITE } else { c.accent };
            painter.add(egui::Shape::convex_polygon(vec![tip, pos2(x + h * 0.7, tip.y - h), pos2(x - h * 0.7, tip.y - h)], col, Stroke::NONE));
        }
        // Pastille de position (toujours visible, agrandie au survol)
        let knob = pos2(track.left() + track.width() * frac, track.center().y);
        let active = resp.hovered() || resp.dragged();
        let kr = if active { 7.5 } else { 6.0 };
        painter.circle_filled(knob + vec2(0.0, 0.8), kr, Color32::from_black_alpha(60));
        painter.circle_filled(knob, kr, Color32::WHITE);
        if !theme::is_dark() && !overlay {
            painter.circle_stroke(knob, kr, Stroke::new(1.0_f32, c.control_hi));
        }
        painter.circle_filled(knob, 2.4, c.accent);

        // 1.6.0 review : repères des notes sous la barre (clic = arrêt sur la note).
        self.note_marks(ui, pl, v, track, dur, overlay);
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        if let Some(px) = resp.interact_pointer_pos() {
            let t = ((px.x - track.left()) / track.width()).clamp(0.0, 1.0) as f64 * dur;
            if resp.dragged() || resp.drag_started() {
                self.scrub = Some(t);
                if self.last_seek.elapsed() > Duration::from_millis(40) {
                    pl.preview(t);
                    self.last_seek = Instant::now();
                }
            }
            if resp.clicked() {
                match marks.iter().find(|(mt, _)| (event_x(*mt) - px.x).abs() <= 6.0) {
                    Some((mt, _)) => {
                        pl.seek(*mt);
                        pl.set_paused(true);
                    }
                    None => pl.seek(t),
                }
                self.scrub = None;
            }
        }
        if resp.drag_stopped() {
            if let Some(t) = self.scrub.take() {
                pl.seek(t);
            }
        }
        if let Some(hp) = resp.hover_pos() {
            let t = ((hp.x - track.left()) / track.width()).clamp(0.0, 1.0) as f64 * dur;
            let near: Vec<&(f64, GameEvent)> = evs.iter().filter(|(et, _)| (event_x(*et) - hp.x).abs() <= 7.0).collect();
            let near_marks: Vec<&(f64, String)> = marks.iter().filter(|(mt, _)| (event_x(*mt) - hp.x).abs() <= 6.0).collect();
            resp.on_hover_ui_at_pointer(|ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                for (mt, who) in &near_marks {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.label(RichText::new(ic::PENCIL_SIMPLE_LINE).size(13.0).color(c.accent));
                        ui.label(RichText::new(format!("Annotation · {who}")).size(12.0).color(c.text));
                        ui.label(RichText::new(util::fmt_dur(*mt)).monospace().size(11.0).color(c.text2));
                    });
                }
                if near.is_empty() && !near_marks.is_empty() {
                    return;
                }
                if near.is_empty() {
                    ui.label(util::fmt_dur(t));
                    return;
                }
                ui.spacing_mut().item_spacing.y = 4.0;
                for (et, e) in near.iter().take(6).map(|ev| (ev.0, &ev.1)) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.label(RichText::new(event_icon(&e.kind)).font(FontId::new(13.0, theme::fill_family())).color(event_color(&e.kind)));
                        ui.label(RichText::new(&e.label).size(12.0).color(c.text));
                        ui.label(RichText::new(util::fmt_dur(et)).monospace().size(11.0).color(c.text2));
                    });
                }
                if near.len() > 6 {
                    ui.label(RichText::new(format!("+ {} autres", near.len() - 6)).size(11.0).color(c.text2));
                }
            });
        }
        ui.label(RichText::new(util::fmt_dur(dur)).monospace().size(12.0).color(sub_fg));

        // Volume
        let vol_icon = if pl.muted || pl.volume() == 0.0 {
            ic::SPEAKER_X
        } else if pl.volume() < 0.5 {
            ic::SPEAKER_LOW
        } else {
            ic::SPEAKER_HIGH
        };
        let (r, vresp) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::click());
        if vresp.hovered() {
            ui.painter().rect_filled(r, Rounding::same(8.0), hover_bg);
        }
        ui.painter().text(r.center(), Align2::CENTER_CENTER, vol_icon, FontId::proportional(16.0), fg);
        if vresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            pl.toggle_mute();
        }
        let mut vol = pl.volume();
        ui.spacing_mut().slider_width = 78.0;
        ui.spacing_mut().interact_size.y = 12.0;
        if theme::slider(ui, &mut vol, 0.0..=1.0, false).changed() {
            pl.set_volume(vol);
        }
        let fs_icon = if self.fullscreen { ic::CORNERS_IN } else { ic::CORNERS_OUT };
        let (r, fresp) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::click());
        if fresp.hovered() {
            ui.painter().rect_filled(r, Rounding::same(8.0), hover_bg);
        }
        ui.painter().text(r.center(), Align2::CENTER_CENTER, fs_icon, FontId::proportional(16.0), fg);
        if fresp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Plein écran (F)").clicked() {
            let on = !self.fullscreen;
            self.set_fullscreen(on);
        }
    }

    fn start_trim(&mut self, v: &VideoRow, start: f64, end: f64) {
        let Some(job) = self.shared.lock().unwrap().job_ctx() else {
            self.toast("FFmpeg introuvable".into(), true);
            return;
        };
        let src = PathBuf::from(&v.path);
        let dir = src.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| self.settings.output_dir.clone());
        let (uuid, game) = (v.uuid.clone(), v.game.clone());
        self.toast("Création du clip…".into(), false);
        std::thread::spawn(move || {
            let out = util::unique_path(&dir, "Clip", "mp4");
            match ffmpeg::trim(&job.ffmpeg, &src, start, end, &out) {
                Ok(()) => recorder::finish_video(&job, &out, "clip", util::now_ms(), game.as_deref(), Some((&uuid, start, end)), None, false),
                Err(e) => job.send(AppEvent::Error(format!("Échec du clip : {e}"))),
            }
        });
    }

    // ================================================================ Réglages

    fn settings_view(&mut self, ui: &mut Ui) {
        let mut tab = self.settings_tab;
        page_header(ui, ic::GEAR_SIX, "Réglages", |ui| {
            theme::tabs(ui, &mut tab, &SettingsTab::ALL);
        });
        if tab != self.settings_tab {
            self.settings_tab = tab;
        }

        let ffmpeg_found = self.shared.lock().unwrap().ffmpeg.clone();
        let used: i64 = self.videos.iter().map(|v| v.size).sum();
        let mut pick_folder = false;
        let mut yt_start = false;
        let yt_busy = self.yt_connect.is_some();
        let update_state = self.update.lock().unwrap().clone();
        let update_ok = update_allowed(&self.shared);
        let mut update_action: Option<bool> = None; // Some(true) : installer, Some(false) : rechercher
        let coach_info = self.coach_settings_info();
        let mut coach_actions = Vec::new();

        egui::ScrollArea::vertical().id_salt(("settings", tab as u8)).auto_shrink([false, false]).show(ui, |ui| {
            let width = ui.available_width().min(760.0);
            let pad = ((ui.available_width() - width) / 2.0).max(28.0);
            egui::Frame::none().inner_margin(Margin { left: pad, right: pad, top: 26.0, bottom: 48.0 }).show(ui, |ui| {
                ui.set_width(width);
                let Self { draft: d, outputs, inputs, sound_apps, capturing_hotkey, .. } = self;

                if tab == SettingsTab::General {
                    theme::group(ui, "Application", None, width, |g| {
                        g.row("Apparence", None, |ui| {
                            theme::segmented(
                                ui,
                                &mut d.appearance,
                                &[(Appearance::System, "Auto"), (Appearance::Light, "Clair"), (Appearance::Dark, "Sombre")],
                            );
                        });
                        g.row("Lancer au démarrage de Windows", None, |ui| {
                            theme::toggle(ui, &mut d.launch_at_startup);
                        });
                        g.row("Fermer réduit dans la zone de notification", Some("Quitter depuis le menu de l'icône"), |ui| {
                            theme::toggle(ui, &mut d.close_to_tray);
                        });
                        g.row("Cacher pendant les parties", Some("Réaffichée sur la vidéo à la fin"), |ui| {
                            theme::toggle(ui, &mut d.hide_during_games);
                        });
                        let folder = util::truncate(&d.output_dir.to_string_lossy(), 34);
                        g.row("Dossier des vidéos", Some(&folder), |ui| {
                            if theme::button(ui, Kind::Secondary, None, "Choisir…").clicked() {
                                pick_folder = true;
                            }
                        });
                    });
                }

                if tab == SettingsTab::Capture {
                    let enc = ffmpeg::resolved_encoder_cached(ffmpeg::RECORD_ENCODER).unwrap_or_default();
                    let v = recorder::video_params(d, &enc, ffmpeg::cached_screen_size(d.monitor));
                    let mut foot = format!(
                        "{}p · {} i/s · {:.1} Mb/s — environ {:.1} Go par heure",
                        v.height,
                        v.fps,
                        v.kbps as f64 / 1000.0,
                        d.estimate_gb_per_hour_at(v.kbps)
                    )
                    .replace('.', ",") + ".";
                    if v.gpu {
                        foot.push_str(" Capture 100 % GPU : résolution native de l'écran.");
                    }
                    if !enc.is_empty() {
                        let label = ffmpeg::encoder_label(&ffmpeg::with_codec(&enc, ffmpeg::RECORD_CODEC));
                        foot.push_str(&format!(" Encodé avec {label}."));
                    }
                    theme::group(ui, "Vidéo", Some(&foot), width, |g| {
                        g.row("Qualité", None, |ui| {
                            egui::ComboBox::from_id_salt("preset").selected_text(d.preset.label()).show_ui(ui, |ui| {
                                for q in QualityPreset::ALL {
                                    ui.selectable_value(&mut d.preset, q, q.label());
                                }
                            });
                        });
                        if d.preset == QualityPreset::Custom {
                            g.row("Hauteur", None, |ui| {
                                ui.add(egui::DragValue::new(&mut d.custom_height).range(360..=2160).suffix(" p"));
                            });
                            g.row("Images par seconde", None, |ui| {
                                ui.add(egui::DragValue::new(&mut d.custom_fps).range(15..=240));
                            });
                            g.row("Débit", None, |ui| {
                                ui.add(egui::DragValue::new(&mut d.custom_kbps).range(1000..=100000).speed(100).suffix(" kb/s"));
                            });
                        }
                        g.row("Méthode de capture", None, |ui| {
                            theme::segmented(ui, &mut d.capture, &[(CaptureMethod::Dda, "Duplication"), (CaptureMethod::Gdi, "GDI")]);
                        });
                        if d.capture == CaptureMethod::Dda {
                            g.row("Écran", None, |ui| {
                                ui.add(egui::DragValue::new(&mut d.monitor).range(0..=7));
                            });
                        }
                    });
                }

                if tab == SettingsTab::Capture {
                    theme::group(
                        ui,
                        "Audio",
                        None,
                        width,
                        |g| {
                            g.row("Son du système", None, |ui| {
                                theme::toggle(ui, &mut d.system_audio);
                            });
                            if d.system_audio {
                                g.row("Sortie", None, |ui| {
                                    device_combo(ui, "out", &mut d.system_device, outputs);
                                });
                                g.row("Volume du système", None, |ui| {
                                    ui.label(theme::secondary(format!("{:.0} %", d.system_volume * 100.0), 12.0));
                                    theme::slider(ui, &mut d.system_volume, 0.0..=2.0, false);
                                });
                            }
                            g.row("Micro", None, |ui| {
                                theme::toggle(ui, &mut d.mic);
                            });
                            if d.mic {
                                g.row("Entrée", None, |ui| {
                                    device_combo(ui, "in", &mut d.mic_device, inputs);
                                });
                                g.row("Volume du micro", None, |ui| {
                                    ui.label(theme::secondary(format!("{:.0} %", d.mic_volume * 100.0), 12.0));
                                    theme::slider(ui, &mut d.mic_volume, 0.0..=2.0, false);
                                });
                                g.row("Réduction de bruit", Some("Moyenne et Forte enlèvent aussi les clics du clavier (IA intégrée, rien n'est envoyé en ligne)"), |ui| {
                                    theme::segmented(ui, &mut d.mic_denoise, &[(0, "Non"), (1, "Légère"), (2, "Moyenne"), (3, "Forte")]);
                                });
                            }
                        },
                    );
                }

                if tab == SettingsTab::Capture {
                    if d.system_audio {
                        let mut refresh = false;
                        // Applis qui font du son, plus celles déjà coupées mais fermées.
                        let mut apps = sound_apps.clone();
                        for exe in &d.muted_apps {
                            if !apps.iter().any(|a| &a.exe == exe) {
                                apps.push(crate::appsound::SoundApp { exe: exe.clone(), name: crate::appsound::display_name(exe) });
                            }
                        }
                        theme::group(
                            ui,
                            "Applis enregistrées",
                            Some("Le son des applis désactivées n'est pas enregistré, tu les entends toujours. Une appli apparaît ici après avoir joué du son."),
                            width,
                            |g| {
                                for app in &apps {
                                    g.row(&app.name, None, |ui| {
                                        let mut on = !d.muted_apps.contains(&app.exe);
                                        if theme::toggle(ui, &mut on).changed() {
                                            if on {
                                                d.muted_apps.retain(|x| x != &app.exe);
                                            } else {
                                                d.muted_apps.push(app.exe.clone());
                                            }
                                        }
                                    });
                                }
                                g.row(if apps.is_empty() { "Aucune appli ne fait de son" } else { "" }, None, |ui| {
                                    if theme::button(ui, Kind::Secondary, Some(ic::ARROW_CLOCKWISE), "Actualiser").clicked() {
                                        refresh = true;
                                    }
                                });
                            },
                        );
                        if refresh {
                            *sound_apps = crate::appsound::apps_with_sound();
                        }
                    }
                }

                if tab == SettingsTab::Capture {
                    theme::group(
                        ui,
                        "Enregistrement automatique",
                        None,
                        width,
                        |g| {
                            g.row("Enregistrer mes parties", None, |ui| {
                                theme::toggle(ui, &mut d.auto_record);
                            });
                            if d.auto_record {
                                for (name, _) in KNOWN_GAMES {
                                    g.row(name, None, |ui| {
                                        let mut on = d.auto_games.iter().any(|x| x == name);
                                        if theme::toggle(ui, &mut on).changed() {
                                            if on {
                                                d.auto_games.push(name.to_string());
                                            } else {
                                                d.auto_games.retain(|x| x != name);
                                            }
                                        }
                                    });
                                }
                            }
                        },
                    );
                }

                if tab == SettingsTab::Capture {
                    export::settings_group(ui, d, width);
                }

                if tab == SettingsTab::General {
                    theme::group(ui, "Bibliothèque", None, width, |g| {
                        g.row("Nommer les vidéos automatiquement", None, |ui| {
                            theme::toggle(ui, &mut d.auto_titles);
                        });
                    });
                }

                if tab == SettingsTab::Lol {
                    theme::group(
                        ui,
                        "Assistant LoL",
                        Some("L'overlay ne s'affiche qu'avec le jeu en mode « fenêtré sans bordure ». Maintiens Tab pour voir les sorts d'invocateur ennemis. Clic sur l'icône d'un sort quand l'ennemi l'utilise (ou quand un allié le signale dans le chat) : l'heure de son retour en temps de jeu s'affiche, prête à noter dans le chat (bottes ioniennes comprises, Perspicacité cosmique supposée si l'ennemi joue Inspiration). Re-clic : annuler. Clic droit sur la ligne : Perspicacité cosmique oui / non. En jeu, glisse le titre du panneau pour le déplacer ; S/M/L change la taille."),
                        width,
                        |g| {
                            g.row("Bip minimap", Some("Rappel régulier de regarder la carte"), |ui| {
                                theme::toggle(ui, &mut d.map_beep_enabled);
                            });
                            if d.map_beep_enabled {
                                g.row("Intervalle", None, |ui| {
                                    ui.label(theme::secondary(format!("{} s", d.map_beep_interval_s), 12.5));
                                    theme::slider(ui, &mut d.map_beep_interval_s, 3..=60, false);
                                });
                                g.row("Volume", None, |ui| {
                                    if theme::button(ui, Kind::Secondary, None, "Tester").clicked() {
                                        crate::beep::play_test(d.map_beep_volume);
                                    }
                                    theme::slider(ui, &mut d.map_beep_volume, 0.0..=1.0, false);
                                });
                            }
                            g.row("Overlay en partie", None, |ui| {
                                theme::toggle(ui, &mut d.overlay_enabled);
                            });
                            if d.overlay_enabled {
                                g.row("Timers inhibiteurs et tourelles du Nexus", Some("Affichés sur la minimap, calée tout seule d'après les options du jeu"), |ui| {
                                    theme::toggle(ui, &mut d.overlay_objectives);
                                });
                                g.row("Panneau des sorts ennemis", None, |ui| {
                                    theme::toggle(ui, &mut d.overlay_flash);
                                });
                                if d.overlay_flash {
                                    g.row("Seulement en maintenant Tab", Some("Le panneau apparaît avec le tableau des scores"), |ui| {
                                        theme::toggle(ui, &mut d.overlay_flash_tab_only);
                                    });
                                }
                                if d.overlay_flash {
                                    // Langue de lecture du chat : celle du client LoL.
                                    #[cfg(windows)]
                                    let missing = crate::overlay::chat::lang().filter(|l| l.usable.is_none());
                                    #[cfg(not(windows))]
                                    let missing: Option<()> = None;
                                    let hint = match &missing {
                                        #[cfg(windows)]
                                        Some(l) => format!("Pour lire le chat, Windows doit installer le pack de lecture « {} ». Clique Installer : Windows demandera une confirmation.", l.wanted),
                                        #[allow(unreachable_patterns)]
                                        _ => "Quand un allié signale un sort ennemi dans le chat (clic sur le sort au tableau des scores), le délai démarre tout seul (le 1er message compte)".to_string(),
                                    };
                                    g.row("Sorts signalés dans le chat", Some(&hint), |ui| {
                                        #[cfg(windows)]
                                        if let Some(l) = &missing {
                                            if theme::button(ui, Kind::Secondary, None, "Installer").clicked() {
                                                crate::chat_ocr::install_language(&l.capability);
                                            }
                                        }
                                        theme::toggle(ui, &mut d.overlay_chat);
                                    });
                                }
                                // Réglages du jeu : seulement signalés. Lookout ne les
                                // change que sur un clic, jeu fermé.
                                #[cfg(windows)]
                                {
                                    use crate::overlay::chat;
                                    let game_open = crate::games::pid_of("league of legends.exe").is_some();
                                    let hint = |base: &str| if game_open { format!("{base} Ferme la partie pour que Lookout corrige ce réglage.") } else { base.to_string() };
                                    let fix_button = |ui: &mut Ui| ui.add_enabled_ui(!game_open, |ui| theme::button(ui, Kind::Secondary, None, "Corriger")).inner.clicked();
                                    if let Some(s) = chat::cfg_status() {
                                        if !s.borderless {
                                            let h = hint("L'overlay ne s'affiche que dans ce mode. Dans LoL : Options › Vidéo › Mode d'affichage › Fenêtré sans bordure.");
                                            g.row("LoL n'est pas en fenêtré sans bordure", Some(&h), |ui| {
                                                if fix_button(ui) {
                                                    chat::fix(crate::lol_config::ensure_borderless);
                                                }
                                            });
                                        }
                                        if d.overlay_flash && d.overlay_chat && !s.timestamps {
                                            let h = hint("Sans elle, l'heure des sorts signalés est moins précise.");
                                            g.row("L'heure n'est pas affichée dans le chat de LoL", Some(&h), |ui| {
                                                if fix_button(ui) {
                                                    chat::fix(crate::lol_config::ensure_timestamps);
                                                }
                                            });
                                        }
                                    }
                                    if let Some(msg) = chat::fix_result() {
                                        g.row("Réglages de LoL", Some(&msg), |_| {});
                                    }
                                }
                                g.row("Voir l'overlay", Some("Aperçu de 15 s par-dessus le jeu ou l'écran"), |ui| {
                                    if theme::button(ui, Kind::Secondary, None, "Aperçu").clicked() {
                                        crate::overlay::preview();
                                    }
                                });
                            }
                        },
                    );
                }

                if tab == SettingsTab::General {
                    theme::group(ui, "Raccourcis", None, width, |g| {
                        // 1.6.0 capture : raccourci du clip instantané (F8), même saisie que F9.
                        let rows: [(&str, usize); 2] = [("Démarrer / arrêter l'enregistrement", 1), ("Clip instantané", 0)];
                        for (label, i) in rows {
                            let value = match i {
                                0 => d.hotkey_save_replay.clone(),
                                1 => d.hotkey_toggle_record.clone(),
                                _ => d.hotkey_toggle_buffer.clone(),
                            };
                            g.row(label, None, |ui| {
                                let active = *capturing_hotkey == Some(i);
                                let shown = if active { "Appuie sur une touche…".to_string() } else if value.is_empty() { "Aucun".into() } else { value.clone() };
                                if theme::keycap(ui, &shown, active).clicked() {
                                    *capturing_hotkey = if active { None } else { Some(i) };
                                }
                                if !value.is_empty() && hotkeys::parse(&value).is_err() {
                                    ui.label(RichText::new("invalide").size(11.0).color(p().red));
                                }
                            });
                        }
                    });
                }

                if tab == SettingsTab::General {
                    let limit = d.max_storage_gb as f64 * 1e9;
                    theme::group(ui, "Stockage", None, width, |g| {
                        g.custom(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(theme::text("Espace utilisé", 13.0));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(theme::secondary(format!("{} sur {:.0} Go", util::fmt_size(used), d.max_storage_gb), 12.0));
                                });
                            });
                            ui.add_space(6.0);
                            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 8.0), Sense::hover());
                            let frac = (used as f64 / limit.max(1.0)).clamp(0.0, 1.0) as f32;
                            ui.painter().rect_filled(rect, Rounding::same(4.0), p().control);
                            let col = if frac > 0.9 { p().red } else if frac > 0.75 { p().yellow } else { p().accent };
                            ui.painter().rect_filled(Rect::from_min_size(rect.min, vec2((rect.width() * frac).max(4.0), 8.0)), Rounding::same(4.0), col);
                        });
                        g.row("Suppression automatique", None, |ui| {
                            theme::toggle(ui, &mut d.auto_delete);
                        });
                        if d.auto_delete {
                            g.row("Espace maximum", None, |ui| {
                                ui.label(theme::secondary(format!("{:.0} Go", d.max_storage_gb), 12.0));
                                theme::slider(ui, &mut d.max_storage_gb, 5.0..=1000.0, true);
                            });
                            g.row("Supprimer les vidéos de plus de", None, |ui| {
                                days_combo(ui, "age", &mut d.max_age_days, &[0, 7, 14, 30, 90, 180]);
                            });
                        }
                        g.row("Vider « Supprimés récemment » après", None, |ui| {
                            days_combo(ui, "trash", &mut d.purge_trash_days, &[0, 1, 7, 30]);
                        });
                    });
                }

                if tab == SettingsTab::Advanced {
                    theme::group(ui, "YouTube", None, width, |g| {
                        if d.yt_refresh_token.is_empty() {
                            g.row("ID client OAuth", None, |ui| {
                                ui.add(egui::TextEdit::singleline(&mut d.yt_client_id).hint_text("xxxx.apps.googleusercontent.com").desired_width(260.0));
                            });
                            g.row("Code secret du client", None, |ui| {
                                ui.add(egui::TextEdit::singleline(&mut d.yt_client_secret).password(true).desired_width(260.0));
                            });
                            g.row("Compte", None, |ui| {
                                if yt_busy {
                                    ui.add(egui::Spinner::new().size(14.0));
                                    ui.label(theme::secondary("Termine la connexion dans le navigateur…", 12.0));
                                } else if theme::button(ui, Kind::Primary, Some(ic::YOUTUBE_LOGO), "Se connecter").clicked() {
                                    yt_start = true;
                                }
                            });
                        } else {
                            let ch = d.yt_channel.clone();
                            g.row(&ch, Some("Connecté"), |ui| {
                                if theme::button(ui, Kind::Secondary, None, "Déconnecter").clicked() {
                                    d.yt_refresh_token.clear();
                                    d.yt_channel.clear();
                                }
                            });
                        }
                    });
                }

                if tab == SettingsTab::General {
                    let up_foot = format!("Version installée : {}. Les mises à jour viennent de github.com/{}.", updater::VERSION, updater::REPO);
                    theme::group(ui, "Mises à jour", Some(&up_foot), width, |g| {
                        g.row("Mises à jour automatiques", Some("Installées hors partie"), |ui| {
                            theme::toggle(ui, &mut d.auto_update);
                        });
                        let (label, sub): (String, Option<String>) = match &update_state {
                            UpdateState::Idle => ("Aucune recherche effectuée".into(), None),
                            UpdateState::Checking => ("Recherche en cours…".into(), None),
                            UpdateState::UpToDate => (format!("{} est à jour", util::APP_NAME), None),
                            UpdateState::Available(r) => (format!("Version {} disponible", r.version), notes_line(&r.notes)),
                            UpdateState::Downloading(r, p) => (format!("Téléchargement de la version {}", r.version), Some(format!("{:.0} %", p * 100.0))),
                            UpdateState::Ready(r, _) if !update_ok => (
                                format!("Version {} prête", r.version),
                                Some("S'installera à la fin de la partie".into()),
                            ),
                            UpdateState::Ready(r, _) => (
                                format!("Version {} prête", r.version),
                                Some(format!("{} se ferme quelques secondes puis se rouvre", util::APP_NAME)),
                            ),
                            UpdateState::Failed(e) => ("Échec de la mise à jour".into(), Some(util::truncate(e, 70))),
                        };
                        g.row(&label, sub.as_deref(), |ui| match &update_state {
                            UpdateState::Checking | UpdateState::Downloading(..) => {
                                ui.add(egui::Spinner::new().size(14.0));
                            }
                            UpdateState::Ready(..) => {
                                if update_ok && theme::button(ui, Kind::Primary, Some(ic::DOWNLOAD_SIMPLE), "Installer maintenant").clicked() {
                                    updater::set_manual();
                                }
                            }
                            UpdateState::Available(r) => {
                                if theme::button(ui, Kind::Primary, Some(ic::DOWNLOAD_SIMPLE), "Installer").clicked() {
                                    update_action = Some(true);
                                }
                                if !r.page.is_empty() && theme::button(ui, Kind::Plain, None, "Notes").clicked() {
                                    util::open_url(&r.page);
                                }
                            }
                            _ => {
                                if theme::button(ui, Kind::Secondary, None, "Rechercher").clicked() {
                                    update_action = Some(false);
                                }
                            }
                        });
                    });
                }

                let found = match &ffmpeg_found {
                    Some(p) => format!("Utilisé : {}", p.to_string_lossy()),
                    None => "FFmpeg introuvable".to_string(),
                };
                if tab == SettingsTab::Coach {
                    coach_actions = coach::settings_group(ui, d, &coach_info, width);
                }
                if tab == SettingsTab::Coach {
                    inbox::settings_group(ui, d, width);
                }

                if tab == SettingsTab::Advanced {
                    theme::group(ui, "Avancé", Some(&found), width, |g| {
                        g.row("Chemin de FFmpeg", None, |ui| {
                            ui.add(egui::TextEdit::singleline(&mut d.ffmpeg_path).hint_text("automatique").desired_width(260.0));
                        });
                    });
                }
            });
        });

        self.coach_apply(coach_actions);
        match update_action {
            Some(true) => {
                updater::set_manual();
                updater::download_async(&self.update, &self.ctx);
            }
            Some(false) => updater::check_async(&self.update, &self.ctx, true),
            None => {}
        }
        if yt_start {
            let slot = Arc::new(Mutex::new(None));
            self.yt_connect = Some(slot.clone());
            let (id, secret) = (self.draft.yt_client_id.clone(), self.draft.yt_client_secret.clone());
            let ctx = self.ctx.clone();
            std::thread::spawn(move || {
                let r = youtube::connect(&id, &secret);
                *slot.lock().unwrap() = Some(r);
                ctx.request_repaint();
            });
        }
        if pick_folder {
            if let Some(dir) = rfd::FileDialog::new().set_directory(&self.draft.output_dir).pick_folder() {
                self.draft.output_dir = dir;
            }
        }
    }

    fn handle_hotkey_capture(&mut self, ctx: &egui::Context) {
        let Some(i) = self.capturing_hotkey else { return };
        let mut result: Option<Option<String>> = None;
        ctx.input(|inp| {
            for ev in &inp.events {
                if let egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. } = ev {
                    if *key == egui::Key::Escape {
                        result = Some(None);
                        break;
                    }
                    let mut s = String::new();
                    if modifiers.ctrl {
                        s.push_str("Ctrl+");
                    }
                    if modifiers.alt {
                        s.push_str("Alt+");
                    }
                    if modifiers.shift {
                        s.push_str("Shift+");
                    }
                    s.push_str(key.name());
                    result = Some(Some(s));
                    break;
                }
            }
        });
        if let Some(r) = result {
            if let Some(s) = r {
                if hotkeys::parse(&s).is_ok() {
                    match i {
                        0 => self.draft.hotkey_save_replay = s,
                        1 => self.draft.hotkey_toggle_record = s,
                        _ => self.draft.hotkey_toggle_buffer = s,
                    }
                } else {
                    self.toast(format!("« {s} » ne peut pas être utilisé comme raccourci"), true);
                }
            }
            self.capturing_hotkey = None;
        }
    }

    fn apply_settings(&mut self) {
        let new = self.draft.clone();
        let old = std::mem::replace(&mut self.settings, new.clone());
        if let Err(e) = self.db.save_settings(&new) {
            self.toast(format!("Impossible d'enregistrer les réglages : {e}"), true);
        }
        self.shared.lock().unwrap().settings = new.clone();
        if old.hotkey_save_replay != new.hotkey_save_replay
            || old.hotkey_toggle_record != new.hotkey_toggle_record
            || old.hotkey_toggle_buffer != new.hotkey_toggle_buffer
            || old.instant_clip != new.instant_clip // 1.6.0 capture : F8 libéré si désactivé
        {
            if let Some(hk) = self.hotkeys.as_mut() {
                for e in hk.apply(&new) {
                    self.toasts.push(Toast { text: e, error: true, at: Instant::now(), born: Instant::now() });
                }
            }
        }
        if old.launch_at_startup != new.launch_at_startup {
            util::set_autostart(new.launch_at_startup);
        }
        if old.appearance != new.appearance {
            theme::apply(&self.ctx, Self::wants_dark(&new));
        }
        if old.coach_enabled != new.coach_enabled || old.display_name != new.display_name || old.coach_pause_in_game != new.coach_pause_in_game {
            self.coach_configure();
        }
        if new.capture_changed(&old) {
            if old.ffmpeg_path != new.ffmpeg_path {
                self.ffmpeg_dirty = true;
            }
            self.restart_at = Some(Instant::now() + Duration::from_millis(1200));
        }
    }

    fn maybe_restart(&mut self) {
        let Some(at) = self.restart_at else { return };
        if Instant::now() < at || self.ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        let (running, recording) = {
            let r = self.shared.lock().unwrap();
            (r.is_running(), r.recording.is_some())
        };
        if recording {
            return; // appliqué après l'enregistrement
        }
        self.restart_at = None;
        if self.ffmpeg_dirty {
            self.ffmpeg_dirty = false;
            let ff = ffmpeg::find_ffmpeg(&self.settings.ffmpeg_path);
            self.shared.lock().unwrap().ffmpeg = ff;
        }
        if running {
            recorder::restart_async(&self.shared);
        }
    }

    /// Installeur prêt et fenêtre à l'écran : demandé → tout de suite ;
    /// automatique → compte à rebours avec « Plus tard ». Jamais pendant une
    /// partie ou un enregistrement. Fenêtre cachée ou réduite : `install_watch`.
    fn maybe_install_update(&mut self, ctx: &egui::Context) {
        let Some((rel, path)) = updater::ready(&self.update) else {
            self.update_countdown = None;
            return;
        };
        let manual = updater::is_manual();
        if !update_allowed(&self.shared) || (!manual && (!self.settings.auto_update || updater::postponed())) {
            self.update_countdown = None;
            return;
        }
        if !manual {
            let start = *self.update_countdown.get_or_insert_with(Instant::now);
            let left = UPDATE_COUNTDOWN.saturating_sub(start.elapsed());
            if !left.is_zero() {
                match self.update_banner(ctx, &rel.version, left) {
                    Some(true) => {}
                    Some(false) => {
                        updater::postpone(Duration::from_secs(2 * 3600));
                        self.update_countdown = None;
                        return;
                    }
                    None => {
                        ctx.request_repaint_after(Duration::from_millis(250));
                        return;
                    }
                }
            }
        }
        self.player = None;
        if let Err(e) = install_update(&self.shared, &self.update, &rel, &path) {
            self.toast(e, true);
        }
    }

    /// Bandeau du compte à rebours. Some(true) : installer, Some(false) : plus tard.
    fn update_banner(&mut self, ctx: &egui::Context, version: &str, left: Duration) -> Option<bool> {
        let c = p();
        let mut act = None;
        egui::Area::new(egui::Id::new("update_banner"))
            .anchor(Align2::CENTER_TOP, vec2(0.0, 16.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::none()
                    .fill(theme::popup_fill())
                    .stroke(Stroke::new(1.0_f32, c.separator))
                    .rounding(Rounding::same(12.0))
                    .inner_margin(egui::Margin::symmetric(18.0, 14.0))
                    .show(ui, |ui| {
                        ui.set_max_width(420.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(ic::ARROW_CIRCLE_UP).size(22.0).color(c.accent));
                            ui.vertical(|ui| {
                                ui.label(theme::bold(format!("Mise à jour de {} ({version})", util::APP_NAME), 14.0));
                                ui.label(theme::secondary(
                                    format!("{} va se fermer quelques secondes pour s'installer, puis se rouvrir tout seul. Dans {} s.", util::APP_NAME, left.as_secs() + 1),
                                    12.5,
                                ));
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    if theme::button(ui, Kind::Primary, None, "Installer maintenant").clicked() {
                                        act = Some(true);
                                    }
                                    if theme::button(ui, Kind::Secondary, None, "Plus tard").clicked() {
                                        act = Some(false);
                                    }
                                });
                            });
                        });
                    });
            });
        act
    }

    // ================================================================ Notifications

    fn toasts_ui(&mut self, ctx: &egui::Context) {
        let life = |t: &Toast| if t.error { 7.0_f32 } else { 4.0 };
        self.toasts.retain(|t| t.at.elapsed().as_secs_f32() < life(t));
        if self.toasts.is_empty() {
            return;
        }
        let c = p();
        let mut moving = false;
        egui::Area::new(egui::Id::new("toasts"))
            .anchor(Align2::RIGHT_BOTTOM, vec2(-16.0, -8.0))
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                for t in &self.toasts {
                    // Entrée : glisse depuis la droite. Sortie : fondu.
                    let enter = theme::anim::ease_out(t.born.elapsed().as_secs_f32() / 0.24);
                    let left = life(t) - t.at.elapsed().as_secs_f32();
                    let exit = (left / 0.3).clamp(0.0, 1.0);
                    moving |= enter < 1.0 || exit < 1.0;
                    let alpha = enter * exit;
                    let shift = egui::emath::TSTransform::from_translation(vec2((1.0 - enter) * 46.0 + (1.0 - exit) * 16.0, 0.0));
                    ui.with_visual_transform(shift, |ui| {
                        ui.multiply_opacity(alpha);
                        egui::Frame::none()
                            .fill(theme::popup_fill())
                            .stroke(Stroke::new(1.0_f32, c.separator))
                            .rounding(Rounding::same(12.0))
                            .shadow(egui::epaint::Shadow { offset: vec2(0.0, 6.0), blur: 20.0, spread: 0.0, color: c.shadow })
                            .inner_margin(Margin::symmetric(12.0, 10.0))
                            .multiply_with_opacity(alpha)
                            .show(ui, |ui| {
                                ui.set_width(300.0);
                                ui.horizontal(|ui| {
                                    let (icon, col) = if t.error { (icf::WARNING_CIRCLE, c.red) } else { (icf::CHECK_CIRCLE, c.accent) };
                                    ui.label(RichText::new(icon).family(theme::fill_family()).size(18.0).color(col));
                                    ui.add(egui::Label::new(RichText::new(&t.text).size(12.5).color(c.text)).wrap());
                                });
                            });
                    });
                    ui.add_space(8.0);
                }
            });
        if moving {
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}

// ==================================================================== Helpers

/// Première ligne utile des notes de version (sans titres Markdown).
/// Vidéo d'un joueur suivi en mode Coach (servie par le proxy local).
fn is_remote(v: &VideoRow) -> bool {
    v.path.starts_with("http://")
}

fn notes_line(notes: &str) -> Option<String> {
    notes
        .lines()
        .map(|l| l.trim().trim_start_matches(['#', '-', '*', ' ']).trim())
        .find(|l| !l.is_empty())
        .map(|l| util::truncate(l, 70))
}

fn fit(area: Rect, aspect: f32) -> Rect {
    let (mut w, mut h) = (area.width(), area.width() / aspect);
    if h > area.height() {
        h = area.height();
        w = h * aspect;
    }
    Rect::from_center_size(area.center(), vec2(w, h))
}

/// Logo et nom de l'app en haut de la barre latérale.
fn brand(ui: &mut Ui) {
    let id = egui::Id::new("brand_icon");
    let tex = ui.ctx().data(|d| d.get_temp::<egui::TextureHandle>(id)).unwrap_or_else(|| {
        let n = 64;
        let img = egui::ColorImage::from_rgba_unmultiplied([n, n], &crate::icon_px::icon_rgba(n));
        let t = ui.ctx().load_texture("brand", img, egui::TextureOptions::LINEAR);
        ui.ctx().data_mut(|d| d.insert_temp(id, t.clone()));
        t
    });
    let wide = side_wide(ui.available_width());
    ui.horizontal(|ui| {
        ui.add_space(egui::lerp(7.0..=8.0, wide));
        ui.add(egui::Image::new((tex.id(), vec2(30.0, 30.0))).rounding(Rounding::same(8.0)));
        if wide > 0.0 {
            ui.add_space(4.0);
            ui.label(RichText::new(util::APP_NAME).family(theme::bold_family()).size(19.0).color(p().text.gamma_multiply(wide)));
        }
    });
}

/// 1 quand la barre latérale est large, 0 quand elle est réduite aux icônes.
fn side_wide(width: f32) -> f32 {
    ((width - 70.0) / 110.0).clamp(0.0, 1.0)
}

fn side_header(ui: &mut Ui, label: &str) {
    let wide = side_wide(ui.available_width());
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 16.0), Sense::hover());
    if wide > 0.0 {
        ui.painter().with_clip_rect(rect).text(
            rect.left_center() + vec2(14.0, 0.0),
            Align2::LEFT_CENTER,
            label.to_uppercase(),
            FontId::new(10.5, theme::bold_family()),
            p().text3.gamma_multiply(wide),
        );
    }
    if wide < 1.0 {
        let y = rect.center().y;
        ui.painter().hline(rect.left() + 10.0..=rect.right() - 10.0, y, Stroke::new(1.0_f32, p().separator.gamma_multiply(1.0 - wide)));
    }
    ui.add_space(4.0);
}

/// Élément de la barre latérale : pastille claire + trait d'accent à gauche
/// quand il est sélectionné. Barre réduite : icône seule, nom en info-bulle.
fn side_item(ui: &mut Ui, icon: &str, label: &str, count: Option<usize>, selected: bool) -> egui::Response {
    let c = p();
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
    let wide = side_wide(rect.width());
    let ctx = ui.ctx().clone();
    let hov = theme::anim::flag(&ctx, resp.id.with("hov"), resp.hovered(), theme::anim::FAST);
    let on = theme::anim::flag(&ctx, resp.id.with("on"), selected, theme::anim::BASE);
    let down = theme::anim::flag(&ctx, resp.id.with("down"), resp.is_pointer_button_down_on(), 0.07);
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let bg = theme::lerp_color(theme::lerp_color(Color32::TRANSPARENT, c.hover, hov), c.selected, on);
    if bg.a() > 0 {
        painter.rect_filled(rect.shrink(down), Rounding::same(9.0), bg);
    }
    if on > 0.0 {
        let bar = Rect::from_center_size(pos2(rect.left() + 1.5, rect.center().y), vec2(3.0, 18.0 * on));
        painter.rect_filled(bar, Rounding::same(1.5), c.accent);
    }
    let fg = theme::lerp_color(c.text2, c.text, hov.max(on));
    let icon_col = theme::lerp_color(fg, c.accent, on);
    let ix = egui::lerp(13.0..=16.0, wide);
    painter.text(rect.left_center() + vec2(ix, 0.0), Align2::LEFT_CENTER, icon, FontId::proportional(18.0), icon_col);
    if wide > 0.0 {
        let font = if selected { FontId::new(13.5, theme::bold_family()) } else { FontId::proportional(13.5) };
        let max_w = rect.width() - 46.0 - if count.is_some() { 34.0 } else { 8.0 };
        let shown = fit_text(ui, label, &font, max_w.max(0.0));
        painter.text(rect.left_center() + vec2(44.0, 0.0), Align2::LEFT_CENTER, shown, font, fg.gamma_multiply(wide));
        if let Some(n) = count {
            painter.text(rect.right_center() - vec2(12.0, 0.0), Align2::RIGHT_CENTER, n.to_string(), FontId::proportional(12.0), c.text3.gamma_multiply(wide));
        }
    }
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if wide < 0.5 {
        resp.on_hover_text(label)
    } else {
        resp
    }
}

/// Coupe `s` avec « … » pour tenir dans `max_w`.
fn fit_text(ui: &Ui, s: &str, font: &FontId, max_w: f32) -> String {
    let width = |t: &str| ui.painter().layout_no_wrap(t.to_string(), font.clone(), Color32::WHITE).size().x;
    if width(s) <= max_w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let mut n = chars.len();
    while n > 1 {
        n -= 1;
        let t: String = chars[..n].iter().collect::<String>() + "…";
        if width(&t) <= max_w {
            return t;
        }
    }
    "…".into()
}

/// En-tête de page : titre à gauche, onglets ou actions à droite du titre,
/// trait de séparation dessous.
fn page_header(ui: &mut Ui, icon: &str, title: &str, add: impl FnOnce(&mut Ui)) {
    egui::Frame::none().inner_margin(Margin { left: 30.0, right: 24.0, top: 14.0, bottom: 6.0 }).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.set_min_height(44.0);
            theme::page_title(ui, icon, title);
            ui.add_space(22.0);
            add(ui);
        });
    });
    let r = ui.max_rect();
    theme::separator_h(ui, ui.cursor().top(), r.left()..=r.right());
}

fn device_combo(ui: &mut Ui, id: &str, value: &mut String, devices: &[String]) {
    let shown = if value.is_empty() { "Par défaut".to_string() } else { util::truncate(value, 30) };
    egui::ComboBox::from_id_salt(id).selected_text(shown).width(240.0).show_ui(ui, |ui| {
        ui.selectable_value(value, String::new(), "Par défaut");
        for d in devices {
            ui.selectable_value(value, d.clone(), d);
        }
    });
}

fn days_combo(ui: &mut Ui, id: &str, value: &mut u32, options: &[u32]) {
    let label = |d: u32| match d {
        0 => "Jamais".to_string(),
        1 => "1 jour".to_string(),
        d => format!("{d} jours"),
    };
    egui::ComboBox::from_id_salt(id).selected_text(label(*value)).width(120.0).show_ui(ui, |ui| {
        for &d in options {
            ui.selectable_value(value, d, label(d));
        }
    });
}

/// Délai affiché avant une mise à jour automatique quand la fenêtre est ouverte.
const UPDATE_COUNTDOWN: Duration = Duration::from_secs(20);

/// Pas de mise à jour pendant une partie ou un enregistrement.
fn update_allowed(sh: &recorder::Shared) -> bool {
    let r = sh.lock().unwrap();
    r.recording.is_none() && r.current_game.is_none()
}

/// Finalise la capture, lance l'installeur (`--update`) et quitte. L'installeur
/// affiche sa fenêtre de mise à jour puis relance Lookout.
fn install_update(sh: &recorder::Shared, update: &updater::Handle, rel: &updater::Release, path: &std::path::Path) -> Result<(), String> {
    if !updater::claim_launch() {
        return Ok(());
    }
    recorder::shutdown(sh);
    match updater::launch_installer(rel, path) {
        Ok(()) => std::process::exit(0),
        Err(e) => {
            *update.lock().unwrap() = UpdateState::Failed(e.clone());
            updater::release_launch();
            Err(e)
        }
    }
}

/// Fenêtre cachée (zone de notification) ou réduite : egui ne tourne plus, ce
/// thread installe la mise à jour prête dès que le joueur n'est pas en partie.
fn install_watch(sh: recorder::Shared, update: updater::Handle) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(5));
        let Some((rel, path)) = updater::ready(&update) else { continue };
        let auto = sh.lock().unwrap().settings.auto_update;
        let wanted = updater::is_manual() || (auto && !updater::postponed());
        if wanted && !window::on_screen() && update_allowed(&sh) {
            let _ = install_update(&sh, &update, &rel, &path);
        }
    });
}

fn empty_state(ui: &mut Ui, icon: &str, title: &str, sub: &str) {
    let c = p();
    ui.add_space((ui.available_height() / 2.0 - 90.0).max(30.0));
    ui.vertical_centered(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(84.0, 84.0), Sense::hover());
        ui.painter().circle_filled(r.center(), 42.0, c.accent.gamma_multiply(0.12));
        ui.painter().text(r.center(), Align2::CENTER_CENTER, icon, FontId::new(38.0, theme::fill_family()), c.accent);
        ui.add_space(14.0);
        ui.label(theme::bold(title, 18.0));
        ui.add_space(2.0);
        ui.label(theme::secondary(sub, 13.5));
    });
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Fermer = passer en arrière-plan ; « Quitter » (menu de l'icône) ferme vraiment.
        if ctx.input(|i| i.viewport().close_requested())
            && self.settings.close_to_tray
            && self.tray.is_some()
            && !window::quitting()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.close_player();
            window::hide();
        }
        self.process_events();
        // Réduite : rien à dessiner. Le lecteur se met en pause et l'interface
        // ne se réveille que pour les événements (ressources laissées au jeu).
        if ctx.input(|i| i.viewport().minimized == Some(true)) {
            if let Some(pl) = self.player.as_mut() {
                pl.set_paused(true);
            }
            self.poll_uploads();
            self.maybe_restart();
            self.inbox_tick(); // 1.6.0 offline : relève des joueurs suivis, même réduite
            ctx.request_repaint_after(Duration::from_secs(2));
            return;
        }
        self.poll_uploads();
        self.handle_hotkey_capture(ctx);
        if self.draft != self.settings && self.view == View::Settings {
            self.apply_settings();
        }
        self.maybe_restart();
        self.maybe_install_update(ctx);
        self.export_tick();
        self.inbox_tick();

        let fullscreen_player = self.view == View::Player && self.fullscreen;
        if !fullscreen_player {
            self.sidebar(ctx);
        }
        let c = p();
        egui::CentralPanel::default().frame(egui::Frame::none().fill(c.bg)).show(ctx, |ui| {
            if !fullscreen_player {
                let r = ui.max_rect();
                ui.painter().vline(r.left(), r.top()..=r.bottom(), Stroke::new(0.5_f32, c.separator));
            }
            // Entrée de page : fondu et léger glissement vers le haut (220 ms).
            let key = (self.view, self.coll.clone(), self.settings_tab);
            let now = ui.input(|i| i.time);
            if self.page.as_ref().map_or(true, |(k, _)| *k != key) {
                let first = self.page.is_none();
                // Titre en vol depuis la barre latérale : la page se déploie juste après son départ.
                let wait = if theme::title_flying(ctx) { 0.12 } else { 0.0 };
                self.page = Some((key, if first { now - 1.0 } else { now + wait }));
            }
            let t = ((now - self.page.as_ref().map_or(now, |p| p.1)) / 0.22).clamp(0.0, 1.0) as f32;
            let e = 1.0 - (1.0 - t).powi(3);
            if t < 1.0 {
                ctx.request_repaint();
            }
            if self.view != View::Library {
                self.preview = None;
                self.hover_since = None;
            }
            // Bibliothèque : ce sont les cartes qui entrent une à une, la page ne glisse pas.
            let slide = if self.view == View::Library { 0.0 } else { (1.0 - e) * 14.0 };
            let shift = egui::emath::TSTransform::from_translation(vec2(0.0, slide));
            ui.with_visual_transform(shift, |ui| {
                ui.multiply_opacity(0.15 + 0.85 * e);
                match self.view {
                    View::Library => self.library(ui),
                    View::Player => self.player_view(ui),
                    View::Settings => self.settings_view(ui),
                }
            });
        });
        self.yt_dialog_ui(ctx);
        self.stats_dialog_ui(ctx);
        self.coach_dialogs_ui(ctx);
        self.toasts_ui(ctx);
        self.snapshot_tick(ctx);
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.player = None;
        recorder::shutdown(&self.shared);
    }
}

#[allow(dead_code)]
fn _unused(_: FontFamily) {}

fn color_image(img: &image::RgbaImage) -> egui::ColorImage {
    egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw())
}

/// Logo du site, ou badge à ses couleurs s'il n'a pas pu être récupéré.
fn site_logo(ui: &Ui, rect: Rect, site: &Site, icon: Option<TextureId>) {
    let radius = rect.width() * 0.24;
    match icon {
        Some(id) => {
            egui::Image::new((id, rect.size())).rounding(Rounding::same(radius)).paint_at(ui, rect);
        }
        None => {
            let [r, g, b] = site.color;
            ui.painter().rect_filled(rect, Rounding::same(radius), Color32::from_rgb(r, g, b));
            let size = if site.short.chars().count() > 1 { rect.height() * 0.42 } else { rect.height() * 0.58 };
            ui.painter().text(rect.center(), Align2::CENTER_CENTER, &site.short, FontId::new(size, theme::bold_family()), Color32::WHITE);
        }
    }
}

fn event_color(kind: &str) -> Color32 {
    let c = p();
    match kind {
        "kill" => c.green,
        "death" => c.red,
        "assist" => c.teal,
        "multikill" => c.yellow,
        _ => c.purple,
    }
}

fn event_icon(kind: &str) -> &'static str {
    match kind {
        "kill" => icf::SWORD,
        "death" => icf::SKULL,
        "assist" => icf::HANDSHAKE,
        "multikill" => icf::FIRE,
        _ => icf::CROWN,
    }
}

/// Pastille cliquable « ⚔ Kill · Ahri  12:04 ».
fn event_chip(ui: &mut Ui, e: &GameEvent, t: f64) -> egui::Response {
    let c = p();
    let col = event_color(&e.kind);
    let icon = ui.painter().layout_no_wrap(event_icon(&e.kind).to_string(), FontId::new(13.0, theme::fill_family()), col);
    let label = ui.painter().layout_no_wrap(e.label.clone(), FontId::proportional(12.0), c.text);
    let time = ui.painter().layout_no_wrap(util::fmt_dur(t), FontId::monospace(11.0), c.text2);
    let w = 10.0 + icon.size().x + 6.0 + label.size().x + 8.0 + time.size().x + 10.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 26.0), Sense::click());
    let fill = if resp.hovered() { c.control_hi } else { c.control };
    ui.painter().rect_filled(rect, Rounding::same(13.0), fill);
    let mut x = rect.left() + 10.0;
    let cy = rect.center().y;
    let iw = icon.size();
    ui.painter().galley(pos2(x, cy - iw.y / 2.0), icon, col);
    x += iw.x + 6.0;
    let lw = label.size();
    ui.painter().galley(pos2(x, cy - lw.y / 2.0), label, c.text);
    x += lw.x + 8.0;
    let tw = time.size();
    ui.painter().galley(pos2(x, cy - tw.y / 2.0), time, c.text2);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}
