use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Préréglages de qualité vidéo.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum QualityPreset {
    Low,
    Standard,
    High,
    Custom,
}

impl QualityPreset {
    pub const ALL: [QualityPreset; 4] = [Self::Low, Self::Standard, Self::High, Self::Custom];

    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Basse · 720p 30 i/s",
            Self::Standard => "Standard · 720p 60 i/s",
            Self::High => "Haute · 1080p 60 i/s",
            Self::Custom => "Personnalisée",
        }
    }

    #[allow(dead_code)]
    pub fn short(self) -> &'static str {
        match self {
            Self::Low => "Basse",
            Self::Standard => "Standard",
            Self::High => "Haute",
            Self::Custom => "Perso",
        }
    }

    /// (hauteur, fps, débit vidéo kbps)
    pub fn params(self, s: &Settings) -> (u32, u32, u32) {
        match self {
            Self::Low => (720, 30, 5333),
            Self::Standard => (720, 60, 8000),
            Self::High => (1080, 60, 15000),
            Self::Custom => (s.custom_height, s.custom_fps, s.custom_kbps),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum CaptureMethod {
    Dda,
    Gdi,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum Appearance {
    System,
    Light,
    Dark,
}

/// Jeux détectés pour l'enregistrement automatique : (nom, exécutable).
pub const KNOWN_GAMES: [(&str, &[&str]); 6] = [
    ("League of Legends", &["League of Legends.exe"]),
    ("VALORANT", &["VALORANT-Win64-Shipping.exe"]),
    ("Counter-Strike 2", &["cs2.exe"]),
    ("Fortnite", &["FortniteClient-Win64-Shipping.exe"]),
    ("Rocket League", &["RocketLeague.exe"]),
    ("Apex Legends", &["r5apex.exe", "r5apex_dx12.exe"]),
];

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct Settings {
    pub appearance: Appearance,
    pub output_dir: PathBuf,
    pub preset: QualityPreset,
    pub custom_height: u32,
    pub custom_fps: u32,
    pub custom_kbps: u32,
    /// Plus utilisé (encodage automatique), gardé pour les anciens réglages.
    pub encoder: String,
    pub capture: CaptureMethod,
    pub monitor: u32,
    // Audio
    pub system_audio: bool,
    pub system_device: String,
    pub system_volume: f32,
    /// Applis dont le son n'est pas enregistré (exécutables en minuscules).
    pub muted_apps: Vec<String>,
    pub mic: bool,
    pub mic_device: String,
    pub mic_volume: f32,
    pub mic_denoise: u8,
    // Replay
    pub replay_secs: u32,
    pub auto_start_buffer: bool,
    // Jeux
    pub auto_record: bool,
    pub auto_games: Vec<String>,
    pub auto_titles: bool,
    /// Lien vers une page de stats (U.GG, OP.GG, DPM.LOL…), vide si aucun.
    pub stats_link: String,
    // Raccourcis
    pub hotkey_save_replay: String,
    pub hotkey_toggle_record: String,
    pub hotkey_toggle_buffer: String,
    // Stockage
    pub auto_delete: bool,
    pub max_storage_gb: f32,
    pub max_age_days: u32,
    pub purge_trash_days: u32,
    pub ffmpeg_path: String,
    // YouTube
    pub yt_client_id: String,
    pub yt_client_secret: String,
    pub yt_refresh_token: String,
    pub yt_channel: String,
    pub launch_at_startup: bool,
    /// Fermer la fenêtre la cache dans la zone de notification.
    pub close_to_tray: bool,
    /// Cacher la fenêtre pendant une partie, la réafficher sur la vidéo à la fin.
    pub hide_during_games: bool,
    /// Recherche automatique des mises à jour (GitHub Releases).
    pub auto_update: bool,
    /// Dernière version lancée (message « mis à jour » au démarrage suivant).
    pub last_version: String,
    /// Mode Coach : un coach autorisé peut regarder les vidéos à distance.
    pub coach_enabled: bool,
    /// Suspendre la lecture des coachs pendant mes parties.
    pub coach_pause_in_game: bool,
    /// Nom montré à l'autre personne (coach ou joueur).
    pub display_name: String,
    // 1.6.0
    /// Plus utilisé (encodage automatique), gardé pour les anciens réglages.
    pub codec: String,
    /// Clip instantané : raccourci actif pendant un enregistrement.
    pub instant_clip: bool,
    /// Alléger (réencoder plus léger) les parties de plus de N jours, 0 = jamais.
    pub slim_after_days: u32,
    /// Coach : télécharger à l'avance les nouvelles vidéos des joueurs suivis.
    pub coach_auto_download: bool,
    /// Coach : place maximale des vidéos téléchargées (Go).
    pub coach_cache_gb: f32,
    // Assistant LoL : bip minimap
    pub map_beep_enabled: bool,
    pub map_beep_interval_s: u32,
    pub map_beep_volume: f32,
    // Assistant LoL : overlay en partie
    /// Overlay au-dessus du jeu (timers et panneau des sorts ennemis).
    pub overlay_enabled: bool,
    /// Timers de réapparition (inhibiteurs, tourelles du Nexus) sur la minimap.
    pub overlay_objectives: bool,
    /// Panneau cliquable des sorts ennemis.
    pub overlay_flash: bool,
    /// Suit les sorts ennemis signalés dans le chat (lecture de l'écran).
    pub overlay_chat: bool,
    /// Panneau des sorts visible seulement en maintenant Tab.
    pub overlay_flash_tab_only: bool,
    // Interface
    /// Barre latérale réduite aux icônes.
    pub sidebar_collapsed: bool,
    /// Taille des cartes de la bibliothèque : 0 petites, 1 moyennes, 2 grandes.
    pub tile_size: u8,
}

impl Default for Settings {
    fn default() -> Self {
        let output_dir = dirs::video_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."))
            .join(crate::util::APP_NAME);
        Self {
            appearance: Appearance::Dark,
            output_dir,
            preset: QualityPreset::Standard,
            custom_height: 1080,
            custom_fps: 60,
            custom_kbps: 12000,
            encoder: "auto".into(),
            capture: CaptureMethod::Dda,
            monitor: 0,
            system_audio: true,
            system_device: String::new(),
            system_volume: 1.0,
            muted_apps: Vec::new(),
            mic: false,
            mic_device: String::new(),
            mic_volume: 1.0,
            mic_denoise: 2,
            replay_secs: 30,
            auto_start_buffer: true,
            auto_record: true,
            auto_games: vec!["League of Legends".into()],
            auto_titles: true,
            stats_link: String::new(),
            hotkey_save_replay: "F8".into(),
            hotkey_toggle_record: "F9".into(),
            hotkey_toggle_buffer: "F10".into(),
            auto_delete: true,
            max_storage_gb: 50.0,
            max_age_days: 0,
            purge_trash_days: 30,
            ffmpeg_path: String::new(),
            yt_client_id: String::new(),
            yt_client_secret: String::new(),
            yt_refresh_token: String::new(),
            yt_channel: String::new(),
            launch_at_startup: true,
            close_to_tray: true,
            hide_during_games: true,
            auto_update: true,
            last_version: String::new(),
            coach_enabled: false,
            coach_pause_in_game: false,
            display_name: std::env::var("USERNAME").unwrap_or_default(),
            codec: "h264".into(),
            instant_clip: true,
            slim_after_days: 0,
            coach_auto_download: true,
            coach_cache_gb: 20.0,
            map_beep_enabled: false,
            map_beep_interval_s: 10,
            map_beep_volume: 0.4,
            overlay_enabled: false,
            overlay_objectives: true,
            overlay_flash: true,
            overlay_chat: true,
            overlay_flash_tab_only: true,
            sidebar_collapsed: false,
            tile_size: 1,
        }
    }
}

impl Settings {
    /// Paramètres qui imposent de relancer la capture s'ils changent.
    pub fn capture_changed(&self, o: &Settings) -> bool {
        self.preset.params(self) != o.preset.params(o)
            || self.capture != o.capture
            || self.monitor != o.monitor
            || self.system_audio != o.system_audio
            || self.system_device != o.system_device
            || (self.system_volume - o.system_volume).abs() > 0.001
            || self.muted_apps != o.muted_apps
            || self.mic != o.mic
            || self.mic_device != o.mic_device
            || (self.mic_volume - o.mic_volume).abs() > 0.001
            || self.mic_denoise != o.mic_denoise
            || self.ffmpeg_path != o.ffmpeg_path
    }

    pub fn has_audio(&self) -> bool {
        self.system_audio || self.mic
    }

    /// Estimation Go/heure (décimal) : vidéo + piste audio 192 kbps.
    /// Même estimation pour un débit vidéo donné (débit ajusté en capture GPU).
    pub fn estimate_gb_per_hour_at(&self, kbps: u32) -> f64 {
        let audio = if self.has_audio() { 192 } else { 0 };
        (kbps + audio) as f64 * 1000.0 / 8.0 * 3600.0 / 1e9
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Réglages enregistrés par une ancienne version (champs retirés depuis) :
    /// ils se chargent toujours, le reste garde sa valeur.
    #[test]
    fn old_settings_still_load() {
        let json = r#"{"lol_force_borderless": true, "goal": "farm", "overlay_enabled": true}"#;
        let s: Settings = serde_json::from_str(json).unwrap();
        assert!(s.overlay_enabled);
        assert_eq!(s.overlay_chat, Settings::default().overlay_chat);
    }
}
