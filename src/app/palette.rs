//! Smart global search / command palette (`Ctrl+K` or sidebar search bar).
//!
//! Searches across every individual setting, feature, automation rule, overlay,
//! toolkit action, connected Lookout peer, Riot ID lookup (`Name#TAG`) and
//! recording using accent-insensitive multi-token + fuzzy matching in both
//! French and English. Selecting a setting jumps to its exact page & tab,
//! auto-scrolls to the row, and highlights it with a spotlight pulse.

use super::{league, App, Coll, SettingsTab, View};
use crate::i18n::{tr, trf, trk};
use crate::lcu;
use crate::recorder::{self, Action};
use crate::theme::{self, p};
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Key, Margin, Order, Rect, RichText, Rounding, Sense, Stroke, Ui};
use egui_phosphor::regular as ic;

/// Persistent state of the command palette.
#[derive(Default)]
pub struct PaletteState {
    pub open: bool,
    pub query: String,
    pub selected: usize,
    pub just_opened: bool,
}

/// Action executed when a palette result is chosen.
#[derive(Clone)]
enum HitAction {
    Collection(Coll),
    Settings(SettingsTab, Option<&'static str>),
    AssistantTab(league::assistant::Tab, Option<&'static str>),
    AutomationTab(league::automation::Tab, Option<&'static str>),
    OngoingTab(league::ongoing::Tab, Option<&'static str>),
    ToolkitTab(league::toolkit::Tab, Option<&'static str>),
    MyHistory,
    ToggleRecord,
    ToggleAutoAccept,
    ToggleAutoQueue,
    ToggleMuteChat,
    ToggleMinimapBeep,
    OpenPeer { puuid: String, game_name: String, tag_line: String, icon: i64 },
    LookupRiotId(String),
    OpenVideo(String),
}

struct Hit {
    icon: &'static str,
    title: String,
    section: String,
    badge: Option<(&'static str, bool)>,
    score: i32,
    action: HitAction,
}

/// Static catalog entry for a feature, individual setting or quick action.
struct Entry {
    icon: &'static str,
    title_key: &'static str,
    section_key: &'static str,
    /// Extra bilingual keywords and gaming synonyms (ASCII lowercase).
    keywords: &'static str,
    /// Shown in the default list when the search box is empty.
    featured: bool,
    action: HitAction,
}

fn catalog() -> Vec<Entry> {
    use league::{assistant::Tab as AT, automation::Tab as AuT, ongoing::Tab as OT, toolkit::Tab as TT};
    vec![
        // ---- Core navigation & League pages ----
        Entry {
            icon: ic::BROADCAST,
            title_key: "Ongoing game",
            section_key: "League",
            keywords: "live game lobby champ select partie en cours joueurs elo rank smurf premade",
            featured: true,
            action: HitAction::OngoingTab(OT::Players, None),
        },
        Entry {
            icon: ic::CLOCK_COUNTER_CLOCKWISE,
            title_key: "Match history",
            section_key: "League",
            keywords: "historique stats lp gain perte courbe graph profil profile kda winrate friends amis",
            featured: true,
            action: HitAction::MyHistory,
        },
        Entry {
            icon: ic::FILM_STRIP,
            title_key: "All videos",
            section_key: "Library",
            keywords: "library bibliotheque rec recordings clips videos replay replays",
            featured: true,
            action: HitAction::Collection(Coll::All),
        },
        Entry {
            icon: ic::STAR,
            title_key: "Favorites",
            section_key: "Library",
            keywords: "favoris etoile star best",
            featured: false,
            action: HitAction::Collection(Coll::Favorites),
        },
        Entry {
            icon: ic::TRASH,
            title_key: "Recently deleted",
            section_key: "Library",
            keywords: "corbeille trash bin supprimer delete restore restaurer",
            featured: false,
            action: HitAction::Collection(Coll::Trash),
        },
        // ---- Quick actions / inline toggles ----
        Entry {
            icon: ic::RECORD,
            title_key: "Start / stop recording",
            section_key: trk("Quick action"),
            keywords: "record enregistrer rec capture stop start",
            featured: false,
            action: HitAction::ToggleRecord,
        },
        Entry {
            icon: ic::CHECK_CIRCLE,
            title_key: "Auto accept",
            section_key: trk("Quick action"),
            keywords: "accepter automatiquement ready check match found queue file",
            featured: true,
            action: HitAction::ToggleAutoAccept,
        },
        Entry {
            icon: ic::PLAY_CIRCLE,
            title_key: "Auto queue",
            section_key: trk("Quick action"),
            keywords: "file auto mise en file relancer play again matchmaking",
            featured: false,
            action: HitAction::ToggleAutoQueue,
        },
        Entry {
            icon: ic::SPEAKER_SLASH,
            title_key: "Mute chat",
            section_key: trk("Quick action"),
            keywords: "mute all deafen silence chat toxic players joueurs",
            featured: false,
            action: HitAction::ToggleMuteChat,
        },
        Entry {
            icon: ic::BELL,
            title_key: "Minimap beep",
            section_key: trk("Quick action"),
            keywords: "bip sonore carte minimap map rappel audio alert",
            featured: false,
            action: HitAction::ToggleMinimapBeep,
        },
        // ---- Assistant (exact setting targets) ----
        Entry {
            icon: ic::EYE,
            title_key: "Trinket reminder",
            section_key: "Assistant",
            keywords: "trinket ward deward dewarder oracle lens brouilleur optique farsight blue bleue sweeper support adc jungle mid top alerte",
            featured: true,
            action: HitAction::AssistantTab(AT::Alerts, Some("Trinket reminder")),
        },
        Entry {
            icon: ic::SQUARES_FOUR,
            title_key: "Mini Lookout",
            section_key: "Assistant",
            keywords: "mini lookout fenetre flottante lobby champ select shortcuts raccourcis",
            featured: true,
            action: HitAction::AssistantTab(AT::Overlays, Some("Mini Lookout")),
        },
        Entry {
            icon: ic::CROSSHAIR,
            title_key: trk("In-game overlay"),
            section_key: "Assistant",
            keywords: "f7 overlay scoreboard tab spells timer flash panneau sorts",
            featured: false,
            action: HitAction::AssistantTab(AT::Overlays, Some("Show the panel")),
        },
        Entry {
            icon: ic::CARDS,
            title_key: "Show during the loading screen",
            section_key: "Assistant",
            keywords: "loading screen chargement cartes elo rangs stats",
            featured: false,
            action: HitAction::AssistantTab(AT::Overlays, Some("Show during the loading screen")),
        },
        Entry {
            icon: ic::BELL,
            title_key: "Play the beep",
            section_key: "Assistant",
            keywords: "minimap beep bip carte intervalle volume son",
            featured: false,
            action: HitAction::AssistantTab(AT::Alerts, Some("Minimap beep")),
        },
        Entry {
            icon: ic::TIMER,
            title_key: "Respawn timer",
            section_key: "Assistant",
            keywords: "respawn mort death timer reapparition compte a rebours",
            featured: false,
            action: HitAction::AssistantTab(AT::Alerts, Some("Respawn timer")),
        },
        Entry {
            icon: ic::MONITOR,
            title_key: "LoL settings",
            section_key: "Assistant",
            keywords: "borderless sans bordure fenetre window mode",
            featured: false,
            action: HitAction::AssistantTab(AT::Game, Some("LoL settings")),
        },
        Entry {
            icon: ic::LOCK_SIMPLE,
            title_key: "Lock the game settings",
            section_key: "Assistant",
            keywords: "lock verrouiller game.cfg persistedsettings lecture seule read only",
            featured: false,
            action: HitAction::AssistantTab(AT::Game, Some("Lock the game settings")),
        },
        // ---- Automation (exact group targets) ----
        Entry {
            icon: ic::CHECK_CIRCLE,
            title_key: "Match found",
            section_key: "Automation",
            keywords: "auto accept accepter delai ready check",
            featured: false,
            action: HitAction::AutomationTab(AuT::Gameflow, Some("Match found")),
        },
        Entry {
            icon: ic::TROPHY,
            title_key: "End of game",
            section_key: "Automation",
            keywords: "auto honor honneur play again rejouer fin de partie",
            featured: false,
            action: HitAction::AutomationTab(AuT::Gameflow, Some("End of game")),
        },
        Entry {
            icon: ic::USERS_THREE,
            title_key: "Lobby",
            section_key: "Automation",
            keywords: "auto queue mise en file salon invitations auto",
            featured: false,
            action: HitAction::AutomationTab(AuT::Gameflow, Some("Lobby")),
        },
        Entry {
            icon: ic::USER_CHECK,
            title_key: "Auto pick",
            section_key: "Automation",
            keywords: "pick lock hover champion select choisir automatiquement",
            featured: false,
            action: HitAction::AutomationTab(AuT::Select, Some("Auto pick")),
        },
        Entry {
            icon: ic::PROHIBIT,
            title_key: "Auto ban",
            section_key: "Automation",
            keywords: "ban bannir champion select automatiquement",
            featured: false,
            action: HitAction::AutomationTab(AuT::Select, Some("Auto ban")),
        },
        Entry {
            icon: ic::ARROWS_LEFT_RIGHT,
            title_key: "Bench modes",
            section_key: "Automation",
            keywords: "bench banc aram urf swap echanger champion",
            featured: false,
            action: HitAction::AutomationTab(AuT::Select, Some("Bench modes")),
        },
        Entry {
            icon: ic::SPARKLE,
            title_key: "Runes",
            section_key: "Automation",
            keywords: "runes opgg preset page build automatique",
            featured: false,
            action: HitAction::AutomationTab(AuT::Champ, Some("Runes")),
        },
        Entry {
            icon: ic::FIRE,
            title_key: "Summoner spells",
            section_key: "Automation",
            keywords: "spells sorts invocateur flash ignite smite teleport",
            featured: false,
            action: HitAction::AutomationTab(AuT::Champ, Some("Summoner spells")),
        },
        Entry {
            icon: ic::CHAT_CIRCLE_TEXT,
            title_key: "Chat status",
            section_key: "Automation",
            keywords: "chat mute statut offline away absent auto reply reponse",
            featured: false,
            action: HitAction::AutomationTab(AuT::Misc, Some("Chat status")),
        },
        // ---- Ongoing settings ----
        Entry {
            icon: ic::TAG,
            title_key: "Player card tags",
            section_key: "Ongoing game",
            keywords: "tags etiquettes analyse premade smurf notes joueurs",
            featured: false,
            action: HitAction::OngoingTab(OT::Settings, Some("Player card tags")),
        },
        // ---- Toolkit ----
        Entry {
            icon: ic::DESKTOP,
            title_key: "Connection",
            section_key: "Toolkit",
            keywords: "lcu sgp client lol connecter reconnecter redemarrer restart",
            featured: false,
            action: HitAction::ToolkitTab(TT::Client, Some("Connection")),
        },
        Entry {
            icon: ic::PLAY_CIRCLE,
            title_key: "Queue & lobby",
            section_key: "Toolkit",
            keywords: "creer salon create lobby practice tool custom training swarm",
            featured: false,
            action: HitAction::ToolkitTab(TT::Queue, None),
        },
        Entry {
            icon: ic::SWORD,
            title_key: "Dodge",
            section_key: "Toolkit",
            keywords: "dodge quitter champ select skin bench aram",
            featured: false,
            action: HitAction::ToolkitTab(TT::Champ, None),
        },
        Entry {
            icon: ic::USER_CIRCLE,
            title_key: "Profile cosmetics",
            section_key: "Toolkit",
            keywords: "profil fond background skin badge rank prestige challenge token",
            featured: false,
            action: HitAction::ToolkitTab(TT::Profile, None),
        },
        Entry {
            icon: ic::ADDRESS_BOOK,
            title_key: "Friends",
            section_key: "Toolkit",
            keywords: "amis friends invite spectate supprimer nettoyer",
            featured: false,
            action: HitAction::ToolkitTab(TT::Friends, None),
        },
        Entry {
            icon: ic::GIFT,
            title_key: "Rewards",
            section_key: "Toolkit",
            keywords: "recompenses missions coffres loot event hub claim",
            featured: false,
            action: HitAction::ToolkitTab(TT::Rewards, None),
        },
        // ---- App Settings: General (exact rows) ----
        Entry {
            icon: ic::MOON,
            title_key: "Appearance",
            section_key: "Settings",
            keywords: "theme dark light sombre clair apparence couleur",
            featured: false,
            action: HitAction::Settings(SettingsTab::General, Some("Appearance")),
        },
        Entry {
            icon: ic::TRANSLATE,
            title_key: "Language",
            section_key: "Settings",
            keywords: "langue francais french english anglais",
            featured: false,
            action: HitAction::Settings(SettingsTab::General, Some("Language")),
        },
        Entry {
            icon: ic::POWER,
            title_key: "Launch when Windows starts",
            section_key: "Settings",
            keywords: "demarrage startup boot windows lancer automatiquement",
            featured: false,
            action: HitAction::Settings(SettingsTab::General, Some("Launch when Windows starts")),
        },
        Entry {
            icon: ic::TRAY,
            title_key: "Close to the notification area",
            section_key: "Settings",
            keywords: "tray fermer reduire arriere plan zone notification",
            featured: false,
            action: HitAction::Settings(SettingsTab::General, Some("Close to the notification area")),
        },
        Entry {
            icon: ic::EYE_SLASH,
            title_key: "Hide during games",
            section_key: "Settings",
            keywords: "masquer cacher pendant les parties jeu",
            featured: false,
            action: HitAction::Settings(SettingsTab::General, Some("Hide during games")),
        },
        Entry {
            icon: ic::ARROWS_CLOCKWISE,
            title_key: "Updates",
            section_key: "Settings",
            keywords: "mise a jour maj update version verifier",
            featured: false,
            action: HitAction::Settings(SettingsTab::General, Some("Updates")),
        },
        Entry {
            icon: ic::TERMINAL,
            title_key: "FFmpeg path",
            section_key: "Settings",
            keywords: "ffmpeg chemin avance advanced encodeur",
            featured: false,
            action: HitAction::Settings(SettingsTab::General, Some("FFmpeg path")),
        },
        // ---- App Settings: Recording (exact rows) ----
        Entry {
            icon: ic::VIDEO_CAMERA,
            title_key: "Quality",
            section_key: "Recording",
            keywords: "video qualite resolution 1080p 720p fps bitrate encodeur nvenc hevc h264",
            featured: false,
            action: HitAction::Settings(SettingsTab::Recording, Some("Quality")),
        },
        Entry {
            icon: ic::MONITOR,
            title_key: "Capture method",
            section_key: "Recording",
            keywords: "capture methode ecran screen dxgi wgc gpu",
            featured: false,
            action: HitAction::Settings(SettingsTab::Recording, Some("Capture method")),
        },
        Entry {
            icon: ic::SPEAKER_HIGH,
            title_key: "System sound",
            section_key: "Recording",
            keywords: "son audio systeme sortie output volume casque",
            featured: false,
            action: HitAction::Settings(SettingsTab::Recording, Some("System sound")),
        },
        Entry {
            icon: ic::MICROPHONE,
            title_key: "Microphone",
            section_key: "Recording",
            keywords: "micro microphone entree input volume voix",
            featured: false,
            action: HitAction::Settings(SettingsTab::Recording, Some("Microphone")),
        },
        Entry {
            icon: ic::WAVEFORM,
            title_key: "Noise reduction",
            section_key: "Recording",
            keywords: "bruit reduction rnnoise clavier keyboard ia ai micro",
            featured: false,
            action: HitAction::Settings(SettingsTab::Recording, Some("Noise reduction")),
        },
        Entry {
            icon: ic::GAME_CONTROLLER,
            title_key: "Record my games",
            section_key: "Recording",
            keywords: "enregistrer mes parties auto capture jeux games",
            featured: false,
            action: HitAction::Settings(SettingsTab::Recording, Some("Record my games")),
        },
        // ---- App Settings: Library (exact rows) ----
        Entry {
            icon: ic::FOLDER_OPEN,
            title_key: "Videos folder",
            section_key: "Library",
            keywords: "dossier videos folder emplacement disque path",
            featured: false,
            action: HitAction::Settings(SettingsTab::Library, Some("Videos folder")),
        },
        Entry {
            icon: ic::HARD_DRIVES,
            title_key: "Storage",
            section_key: "Library",
            keywords: "stockage disque espace maximum suppression automatique hevc alleger slim",
            featured: false,
            action: HitAction::Settings(SettingsTab::Library, Some("Storage")),
        },
        Entry {
            icon: ic::IMAGE,
            title_key: "Thumbnails",
            section_key: "Library",
            keywords: "miniatures thumbnails regenerer",
            featured: false,
            action: HitAction::Settings(SettingsTab::Library, Some("Thumbnails")),
        },
        Entry {
            icon: ic::YOUTUBE_LOGO,
            title_key: "YouTube",
            section_key: "Library",
            keywords: "youtube compte account publier upload oauth",
            featured: false,
            action: HitAction::Settings(SettingsTab::Library, Some("YouTube")),
        },
        // ---- App Settings: Coaching ----
        Entry {
            icon: ic::USERS,
            title_key: "Coaching",
            section_key: "Settings",
            keywords: "coach partage code amis suivre double sens mutual watch together",
            featured: true,
            action: HitAction::Settings(SettingsTab::Coach, None),
        },
    ]
}

/// Normalizes text to lowercase ASCII (folding common Latin accents) for
/// fast, forgiving bilingual matching.
pub fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        let c = match ch {
            'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
            'Ç' | 'ç' => 'c',
            'È' | 'É' | 'Ê' | 'Ë' | 'è' | 'é' | 'ê' | 'ë' => 'e',
            'Ì' | 'Í' | 'Î' | 'Ï' | 'ì' | 'í' | 'î' | 'ï' => 'i',
            'Ñ' | 'ñ' => 'n',
            'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'ò' | 'ó' | 'ô' | 'õ' | 'ö' => 'o',
            'Ù' | 'Ú' | 'Û' | 'Ü' | 'ù' | 'ú' | 'û' | 'ü' => 'u',
            'Ý' | 'Ÿ' | 'ý' | 'ÿ' => 'y',
            other => other.to_ascii_lowercase(),
        };
        out.push(c);
    }
    out
}

/// Scores how well `query` matches `(title, section, keywords)`.
/// Returns `None` if a token does not match at all.
pub fn score_match(query: &str, title: &str, section: &str, keywords: &str) -> Option<i32> {
    let q = normalize(query);
    let tokens: Vec<&str> = q.split_whitespace().filter(|t| !t.is_empty()).collect();
    if tokens.is_empty() {
        return Some(0);
    }
    let t_norm = normalize(title);
    let s_norm = normalize(section);
    let k_norm = normalize(keywords);
    let mut total = 0_i32;

    for tok in tokens {
        if t_norm.starts_with(tok) {
            total += 120;
        } else if t_norm.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w.starts_with(tok)) {
            total += 95;
        } else if t_norm.contains(tok) {
            total += 75;
        } else if k_norm.split_whitespace().any(|w| w.starts_with(tok)) {
            total += 65;
        } else if k_norm.contains(tok) {
            total += 45;
        } else if s_norm.contains(tok) {
            total += 35;
        } else if let Some(fz) = fuzzy_subseq(tok, &t_norm)
            .or_else(|| fuzzy_subseq(tok, &k_norm))
            .or_else(|| fuzzy_typo(tok, &t_norm))
            .or_else(|| fuzzy_typo(tok, &k_norm))
        {
            total += fz;
        } else {
            return None;
        }
    }
    Some(total)
}

/// Subsequence match for minor abbreviations (requires >= 3 chars).
fn fuzzy_subseq(needle: &str, haystack: &str) -> Option<i32> {
    if needle.len() < 3 {
        return None;
    }
    let mut hi = haystack.chars();
    let mut gaps = 0_i32;
    for nc in needle.chars() {
        let mut found = false;
        for hc in hi.by_ref() {
            if hc == nc {
                found = true;
                break;
            }
            gaps += 1;
        }
        if !found {
            return None;
        }
    }
    if gaps > (needle.len() as i32 * 3).max(6) {
        return None;
    }
    Some((24 - gaps).max(5))
}

/// Typo-tolerant word matcher (Damerau-Levenshtein distance <= 1 for 4..=6 chars,
/// <= 2 for 7+ chars), catching adjacent swaps like `"trinkte"` -> `"trinket"`.
fn fuzzy_typo(needle: &str, haystack: &str) -> Option<i32> {
    let a: Vec<char> = needle.chars().collect();
    if a.len() < 4 {
        return None;
    }
    let max_d = if a.len() >= 7 { 2 } else { 1 };
    let mut best: Option<usize> = None;
    for word in haystack.split(|c: char| !c.is_ascii_alphanumeric()) {
        if word.len().abs_diff(a.len()) > max_d {
            continue;
        }
        let b: Vec<char> = word.chars().collect();
        if b.len().abs_diff(a.len()) > max_d {
            continue;
        }
        let d = damerau_levenshtein(&a, &b);
        if d <= max_d && best.is_none_or(|cur| d < cur) {
            best = Some(d);
        }
    }
    best.map(|d| 30 - (d as i32) * 10)
}

fn damerau_levenshtein(a: &[char], b: &[char]) -> usize {
    let (m, n) = (a.len(), b.len());
    let mut dp = vec![vec![0usize; n + 1]; m + 1];
    for i in 0..=m {
        dp[i][0] = i;
    }
    for j in 0..=n {
        dp[0][j] = j;
    }
    for i in 1..=m {
        for j in 1..=n {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut val = (dp[i - 1][j] + 1).min(dp[i][j - 1] + 1).min(dp[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                val = val.min(dp[i - 2][j - 2] + 1);
            }
            dp[i][j] = val;
        }
    }
    dp[m][n]
}

impl App {
    /// Opens the global smart search palette.
    pub(super) fn open_palette(&mut self) {
        self.palette.open = true;
        self.palette.query.clear();
        self.palette.selected = 0;
        self.palette.just_opened = true;
    }

    /// Sidebar search button (`Search...   Ctrl K` when expanded, icon when folded).
    pub(super) fn sidebar_search_button(&mut self, ui: &mut Ui, folded: bool) {
        let c = p();
        let h = 32.0;
        let w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
        let bg = if resp.hovered() { c.control_hi } else { c.control };
        ui.painter().rect_filled(rect, Rounding::same(7.0), bg);
        ui.painter().rect_stroke(rect, Rounding::same(7.0), Stroke::new(1.0_f32, c.separator.gamma_multiply(0.7)));
        if folded {
            ui.painter().text(rect.center(), Align2::CENTER_CENTER, ic::MAGNIFYING_GLASS, FontId::proportional(14.5), c.text2);
        } else {
            ui.painter().text(pos2(rect.left() + 10.0, rect.center().y), Align2::LEFT_CENTER, ic::MAGNIFYING_GLASS, FontId::proportional(14.0), c.text3);
            ui.painter().text(pos2(rect.left() + 30.0, rect.center().y), Align2::LEFT_CENTER, tr("Search…"), FontId::proportional(12.5), c.text3);
            let hint = "Ctrl K";
            let hg = ui.painter().layout_no_wrap(hint.into(), FontId::proportional(10.5), c.text3);
            let kr = Rect::from_min_size(pos2(rect.right() - hg.size().x - 16.0, rect.center().y - 9.0), vec2(hg.size().x + 10.0, 18.0));
            ui.painter().rect_filled(kr, Rounding::same(4.0), c.bg.gamma_multiply(0.7));
            ui.painter().galley(pos2(kr.left() + 5.0, kr.center().y - hg.size().y / 2.0), hg, c.text3);
        }
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tr("Search everything (Ctrl+K)")).clicked() {
            self.open_palette();
        }
    }

    /// Global `Ctrl+K` shortcut + floating command palette overlay.
    pub(super) fn palette_ui(&mut self, ctx: &egui::Context) {
        let ctrl_k = !self.fullscreen
            && !ctx.wants_keyboard_input()
            && ctx.input(|i| i.modifiers.command && i.key_pressed(Key::K));
        if ctrl_k {
            if self.palette.open {
                self.palette.open = false;
            } else {
                self.open_palette();
            }
        }
        if !self.palette.open {
            return;
        }

        let c = p();
        let appear = theme::anim::appear(ctx, egui::Id::new("palette-dlg"));
        let mut close = false;
        let mut chosen: Option<HitAction> = None;

        // Dimming veil on Foreground; palette sheet sits strictly above on Tooltip
        // so clicks inside the palette can never be intercepted by the veil.
        egui::Area::new(egui::Id::new("palette-veil"))
            .order(Order::Foreground)
            .fixed_pos(pos2(0.0, 0.0))
            .show(ctx, |ui| {
                let r = ctx.screen_rect();
                ui.painter().rect_filled(r, Rounding::ZERO, Color32::from_black_alpha((115.0 * appear) as u8));
                if ui.allocate_rect(r, Sense::click()).clicked() {
                    close = true;
                }
            });

        let hits = self.palette_hits();
        if hits.is_empty() {
            self.palette.selected = 0;
        } else if self.palette.selected >= hits.len() {
            self.palette.selected = hits.len() - 1;
        }

        let (up, down, enter, esc) = ctx.input(|i| {
            (
                i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::ArrowDown),
                i.key_pressed(Key::Enter),
                i.key_pressed(Key::Escape),
            )
        });
        if esc {
            close = true;
        }
        if !hits.is_empty() {
            if down {
                self.palette.selected = (self.palette.selected + 1) % hits.len();
            }
            if up {
                self.palette.selected = (self.palette.selected + hits.len() - 1) % hits.len();
            }
            if enter {
                chosen = Some(hits[self.palette.selected].action.clone());
            }
        }

        let screen = ctx.screen_rect();
        let w = (screen.width() - 48.0).clamp(380.0, 560.0);
        let top_y = (screen.top() + screen.height() * 0.14).max(48.0);
        let x = screen.center().x - w / 2.0;

        egui::Area::new(egui::Id::new("palette-sheet"))
            .order(Order::Tooltip)
            .fixed_pos(pos2(x, top_y + 10.0 * (1.0 - appear)))
            .show(ctx, |ui| {
                theme::popup_frame().inner_margin(Margin::same(12.0)).multiply_with_opacity(appear).show(ui, |ui| {
                    ui.multiply_opacity(appear);
                    ui.set_width(w - 24.0);

                    // Search input row.
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(ic::MAGNIFYING_GLASS).size(16.0).color(c.text3));
                        let prev_q = self.palette.query.clone();
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.palette.query)
                                .hint_text(tr("Search a feature, setting, player or video…"))
                                .frame(false)
                                .font(FontId::proportional(14.0))
                                .desired_width(ui.available_width() - 28.0),
                        );
                        if self.palette.just_opened {
                            resp.request_focus();
                            self.palette.just_opened = false;
                        }
                        if self.palette.query != prev_q {
                            self.palette.selected = 0;
                        }
                        if !self.palette.query.is_empty() && theme::icon_button(ui, ic::X, false, tr("Clear")).clicked() {
                            self.palette.query.clear();
                            self.palette.selected = 0;
                            self.palette.just_opened = true;
                        }
                    });
                    ui.add_space(6.0);
                    let sep = ui.available_rect_before_wrap();
                    ui.painter().hline(sep.x_range(), sep.top(), Stroke::new(1.0_f32, c.separator));
                    ui.add_space(6.0);

                    if hits.is_empty() {
                        ui.vertical_centered(|ui| {
                            ui.add_space(16.0);
                            ui.label(theme::secondary(tr("No results"), 13.0));
                            ui.add_space(16.0);
                        });
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("palette-list")
                            .max_height((screen.height() * 0.52).clamp(200.0, 380.0))
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                for (idx, h) in hits.iter().enumerate() {
                                    let sel = idx == self.palette.selected;
                                    let row_h = 36.0;
                                    let (row, rresp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                                    if rresp.hovered() {
                                        self.palette.selected = idx;
                                    }
                                    if sel || rresp.hovered() {
                                        ui.painter().rect_filled(row, Rounding::same(7.0), c.control);
                                    }
                                    // Icon.
                                    ui.painter().text(
                                        pos2(row.left() + 12.0, row.center().y),
                                        Align2::LEFT_CENTER,
                                        h.icon,
                                        FontId::proportional(15.0),
                                        if sel { c.text } else { c.text2 },
                                    );
                                    // Right-aligned section breadcrumb + optional ON/OFF badge.
                                    let mut right_edge = row.right() - 10.0;
                                    if let Some((btxt, active)) = h.badge {
                                        let bcol = if active { c.green } else { c.text3 };
                                        let bg = ui.painter().layout_no_wrap(btxt.into(), FontId::new(10.5, theme::bold_family()), bcol);
                                        let bw = bg.size().x + 10.0;
                                        let br = Rect::from_min_size(pos2(right_edge - bw, row.center().y - 9.0), vec2(bw, 18.0));
                                        ui.painter().rect_filled(br, Rounding::same(4.0), bcol.gamma_multiply(0.14));
                                        ui.painter().galley(pos2(br.left() + 5.0, br.center().y - bg.size().y / 2.0), bg, bcol);
                                        right_edge = br.left() - 8.0;
                                    }
                                    let sec_g = ui.painter().layout_no_wrap(h.section.clone(), FontId::proportional(11.5), c.text3);
                                    let sec_x = right_edge - sec_g.size().x;
                                    ui.painter().galley(pos2(sec_x, row.center().y - sec_g.size().y / 2.0), sec_g, c.text3);

                                    // Title painted directly (no child widget stealing clicks), clipped to available width.
                                    let title_left = row.left() + 36.0;
                                    let title_w = (sec_x - title_left - 10.0).max(40.0);
                                    let title_col = if sel { c.text } else { c.text2 };
                                    let tg = ui.painter().layout_no_wrap(h.title.clone(), FontId::proportional(13.0), title_col);
                                    let clip = Rect::from_min_size(pos2(title_left, row.top()), vec2(title_w, row_h));
                                    ui.painter().with_clip_rect(clip).galley(
                                        pos2(title_left, row.center().y - tg.size().y / 2.0),
                                        tg,
                                        title_col,
                                    );

                                    if rresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                        chosen = Some(h.action.clone());
                                    }
                                }
                            });
                    }
                });
            });

        if let Some(act) = chosen {
            self.palette.open = false;
            self.execute_palette_action(act);
        } else if close {
            self.palette.open = false;
        }
    }

    fn palette_hits(&self) -> Vec<Hit> {
        let q = self.palette.query.trim();
        let cfg = lcu::config::shared();
        let rec_on = self.status().recording.is_some();
        let mut hits: Vec<Hit> = Vec::new();

        // Direct Riot ID search if query contains `#`.
        if let Some((name, tag)) = q.split_once('#') {
            if !name.trim().is_empty() && !tag.trim().is_empty() {
                hits.push(Hit {
                    icon: ic::MAGNIFYING_GLASS,
                    title: trf("Open player: {id}", &[("id", &q)]),
                    section: tr("Match history").into(),
                    badge: None,
                    score: 500,
                    action: HitAction::LookupRiotId(q.to_string()),
                });
            }
        }

        // Static features, individual settings & quick toggles.
        for e in catalog() {
            let title = tr(e.title_key).to_string();
            let section = tr(e.section_key).to_string();
            let score = if q.is_empty() {
                if !e.featured {
                    continue;
                }
                100
            } else {
                let extra = format!("{} {} {}", e.title_key, e.section_key, e.keywords);
                let Some(sc) = score_match(q, &title, &section, &extra) else { continue };
                sc
            };
            let badge = match &e.action {
                HitAction::ToggleRecord => Some((if rec_on { "REC" } else { "OFF" }, rec_on)),
                HitAction::ToggleAutoAccept => Some((if cfg.gameflow.auto_accept { "ON" } else { "OFF" }, cfg.gameflow.auto_accept)),
                HitAction::ToggleAutoQueue => Some((if cfg.gameflow.auto_matchmaking { "ON" } else { "OFF" }, cfg.gameflow.auto_matchmaking)),
                HitAction::ToggleMuteChat => Some((if cfg.mute.in_game { "ON" } else { "OFF" }, cfg.mute.in_game)),
                HitAction::ToggleMinimapBeep => Some((if self.settings.map_beep_enabled { "ON" } else { "OFF" }, self.settings.map_beep_enabled)),
                _ => None,
            };
            hits.push(Hit { icon: e.icon, title, section, badge, score, action: e.action });
        }

        // Dynamic results when searching: connected Lookout peers + matching videos.
        if !q.is_empty() {
            for peer in self.db.peer_accounts() {
                let rid = if peer.tag_line.is_empty() {
                    peer.game_name.clone()
                } else {
                    format!("{}#{}", peer.game_name, peer.tag_line)
                };
                if let Some(sc) = score_match(q, &rid, "Lookout", &peer.peer_name) {
                    hits.push(Hit {
                        icon: ic::USER,
                        title: if rid.is_empty() { peer.peer_name.clone() } else { rid },
                        section: tr("Connected in Lookout").into(),
                        badge: None,
                        score: sc + 10,
                        action: HitAction::OpenPeer {
                            puuid: peer.puuid,
                            game_name: peer.game_name,
                            tag_line: peer.tag_line,
                            icon: peer.profile_icon,
                        },
                    });
                }
            }
            let mut vid_hits: Vec<Hit> = self
                .videos
                .iter()
                .filter(|v| !v.recycled())
                .filter_map(|v| {
                    let title = self.title_of(v);
                    let game = v.game.as_deref().unwrap_or("");
                    let sc = score_match(q, &title, game, &v.kind)?;
                    Some(Hit {
                        icon: ic::FILM_STRIP,
                        title,
                        section: tr("Library").into(),
                        badge: None,
                        score: sc - 15,
                        action: HitAction::OpenVideo(v.uuid.clone()),
                    })
                })
                .collect();
            vid_hits.sort_by(|a, b| b.score.cmp(&a.score));
            vid_hits.truncate(5);
            hits.extend(vid_hits);
            hits.sort_by(|a, b| b.score.cmp(&a.score));
        }

        hits.truncate(14);
        hits
    }

    fn execute_palette_action(&mut self, action: HitAction) {
        match action {
            HitAction::Collection(c) => self.go_collection(c),
            HitAction::Settings(tab, spot) => {
                self.open_settings();
                self.settings_tab = tab;
                if let Some(k) = spot {
                    theme::spotlight(tr(k));
                }
            }
            HitAction::AssistantTab(t, spot) => {
                self.close_player();
                self.league.assistant.tab = t;
                self.draft = self.settings.clone();
                self.view = View::Client(league::Page::Assistant);
                if let Some(k) = spot {
                    theme::spotlight(tr(k));
                }
            }
            HitAction::AutomationTab(t, spot) => {
                self.close_player();
                self.league.automation.tab = t;
                self.view = View::Client(league::Page::Automation);
                if let Some(k) = spot {
                    theme::spotlight(tr(k));
                }
            }
            HitAction::OngoingTab(t, spot) => {
                self.close_player();
                self.league.ongoing.tab = t;
                self.view = View::Client(league::Page::Ongoing);
                if let Some(k) = spot {
                    theme::spotlight(tr(k));
                }
            }
            HitAction::ToolkitTab(t, spot) => {
                self.close_player();
                self.league.toolkit.tab = t;
                self.view = View::Client(league::Page::Toolkit);
                if let Some(k) = spot {
                    theme::spotlight(tr(k));
                }
            }
            HitAction::MyHistory => {
                self.close_player();
                let me = lcu::snapshot().my_puuid().to_string();
                if !me.is_empty() {
                    self.league.history.open(&me, None);
                }
                self.view = View::Client(league::Page::History);
            }
            HitAction::ToggleRecord => {
                recorder::dispatch_async(&self.shared, Action::ToggleRecord);
            }
            HitAction::ToggleAutoAccept => {
                lcu::config::update(|c| c.gameflow.auto_accept = !c.gameflow.auto_accept);
            }
            HitAction::ToggleAutoQueue => {
                lcu::config::update(|c| c.gameflow.auto_matchmaking = !c.gameflow.auto_matchmaking);
            }
            HitAction::ToggleMuteChat => {
                lcu::config::update(|c| c.mute.in_game = !c.mute.in_game);
            }
            HitAction::ToggleMinimapBeep => {
                self.draft.map_beep_enabled = !self.settings.map_beep_enabled;
                self.apply_settings();
            }
            HitAction::OpenPeer { puuid, game_name, tag_line, icon } => {
                self.close_player();
                let sm = lcu::history::Summoner { puuid: puuid.clone(), game_name, tag_line, profile_icon: icon, ..Default::default() };
                self.league.history.open(&puuid, Some(sm));
                self.view = View::Client(league::Page::History);
            }
            HitAction::LookupRiotId(rid) => {
                self.close_player();
                self.league.history.search_riot_id(rid);
                self.view = View::Client(league::Page::History);
            }
            HitAction::OpenVideo(uuid) => {
                if let Some(v) = self.videos.iter().find(|v| v.uuid == uuid).cloned() {
                    self.open_player(v);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_folds_accents_and_case() {
        assert_eq!(normalize("Rappel de Trinket — Évolution"), "rappel de trinket — evolution");
        assert_eq!(normalize("Brouilleur Optique"), "brouilleur optique");
    }

    #[test]
    fn score_matches_bilingual_synonyms_and_typos() {
        assert!(score_match("dewarder", "Rappel de trinket", "Assistant", "trinket dewarder oracle").is_some());
        assert!(score_match("trinket adc", "Rappel de trinket", "Assistant", "support adc jungle").is_some());
        assert!(score_match("trinkte", "Rappel de trinket", "Assistant", "trinket").is_some());
        assert!(score_match("zzzzz", "Rappel de trinket", "Assistant", "trinket").is_none());
    }
}
