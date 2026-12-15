//! User settings: the `Settings` struct persisted as JSON in the database,
//! its defaults, and the small enums it uses (quality preset, capture method,
//! appearance).
//!
//! The serde names of fields and variants are the storage format: renaming one
//! would silently reset that setting for existing users. Unknown fields from
//! older versions are ignored and missing ones take their default
//! (`#[serde(default)]`), so old settings files keep loading.

use crate::i18n::tr;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Video quality presets.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum QualityPreset {
    /// 720p at 30 fps: smallest files, lightest on the machine.
    Low,
    /// 720p at 60 fps: the default.
    Standard,
    /// 1080p at 60 fps.
    High,
    /// Height, frame rate and bitrate taken from the `custom_*` settings.
    Custom,
}

impl QualityPreset {
    /// Every preset, in the order shown in the settings.
    pub const ALL: [QualityPreset; 4] = [Self::Low, Self::Standard, Self::High, Self::Custom];

    /// Full label shown in the quality picker.
    pub fn label(self) -> &'static str {
        match self {
            Self::Low => tr("Low · 720p 30 fps"),
            Self::Standard => tr("Standard · 720p 60 fps"),
            Self::High => tr("High · 1080p 60 fps"),
            Self::Custom => tr("Custom"),
        }
    }

    /// Short label, for places too narrow for the full one.
    #[allow(dead_code)]
    pub fn short(self) -> &'static str {
        match self {
            Self::Low => tr("Low"),
            Self::Standard => tr("Standard"),
            Self::High => tr("High"),
            Self::Custom => tr("Custom"),
        }
    }

    /// (height, fps, video bitrate in kbps)
    pub fn params(self, s: &Settings) -> (u32, u32, u32) {
        match self {
            Self::Low => (720, 30, 5333),
            Self::Standard => (720, 60, 8000),
            Self::High => (1080, 60, 15000),
            Self::Custom => (s.custom_height, s.custom_fps, s.custom_kbps),
        }
    }
}

/// How the screen is grabbed.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum CaptureMethod {
    /// Desktop Duplication API: GPU capture, the fast default.
    Dda,
    /// GDI screen grab: slower fallback for machines where DDA fails.
    Gdi,
}

/// One shortcut shown in Mini Lookout: either a quick ON/OFF switch or a
/// one-click action. Saved in [`Settings::mini_shortcuts`] in display order.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Debug)]
#[serde(rename_all = "snake_case")]
pub enum MiniShortcut {
    /// Automatically accept match found (lobby).
    AutoAccept,
    /// Automatically start matchmaking in lobby.
    AutoQueue,
    /// Automatically pick planned champions (champion select).
    AutoPick,
    /// Automatically ban planned champions (champion select).
    AutoBan,
    /// Mute the other players in champion select.
    MutePlayers,
    /// Automatically honor a teammate after a game.
    AutoHonor,
    /// Return to lobby automatically after a game.
    PlayAgain,
    /// Track respawn timer during a game.
    RespawnTimer,
    /// Automatically record games when they start.
    AutoRecord,
    /// Record the microphone alongside system audio.
    RecordMic,
    /// Regular beep reminding to check the minimap.
    MinimapBeep,
    /// Enemy summoner spells overlay in game.
    EnemySpells,
    /// Coach mode: let authorized coaches watch your videos.
    CoachMode,
    /// Quick action: start or stop a manual recording.
    ToggleRecord,
    /// Quick action: save an instant clip.
    SaveClip,
    /// Quick action: copy your Coach code to the clipboard.
    CopyCoachCode,
    /// Quick action: start or cancel matchmaking search in lobby.
    FindMatch,
}

impl MiniShortcut {
    /// Every available shortcut, switches first, then quick actions.
    pub const ALL: [MiniShortcut; 17] = [
        Self::AutoAccept,
        Self::AutoQueue,
        Self::AutoPick,
        Self::AutoBan,
        Self::MutePlayers,
        Self::AutoHonor,
        Self::PlayAgain,
        Self::RespawnTimer,
        Self::AutoRecord,
        Self::RecordMic,
        Self::MinimapBeep,
        Self::EnemySpells,
        Self::CoachMode,
        Self::ToggleRecord,
        Self::SaveClip,
        Self::CopyCoachCode,
        Self::FindMatch,
    ];

    /// Default shortcuts for Mini Lookout (matches the original built-in set).
    pub fn defaults() -> Vec<MiniShortcut> {
        vec![Self::AutoAccept, Self::AutoQueue, Self::AutoPick, Self::AutoBan, Self::MutePlayers]
    }

    /// True for one-click actions (rendered as buttons instead of toggles).
    pub fn is_action(self) -> bool {
        matches!(self, Self::ToggleRecord | Self::SaveClip | Self::CopyCoachCode | Self::FindMatch)
    }

    /// UI label of the shortcut (translated).
    pub fn label(self) -> &'static str {
        match self {
            Self::AutoAccept => tr("Auto accept"),
            Self::AutoQueue => tr("Auto queue"),
            Self::AutoPick => tr("Auto pick"),
            Self::AutoBan => tr("Auto ban"),
            Self::MutePlayers => tr("Mute the other players"),
            Self::AutoHonor => tr("Auto honor"),
            Self::PlayAgain => tr("Play again"),
            Self::RespawnTimer => tr("Respawn timer"),
            Self::AutoRecord => tr("Auto record"),
            Self::RecordMic => tr("Record microphone"),
            Self::MinimapBeep => tr("Minimap beep"),
            Self::EnemySpells => tr("Enemy summoner spells"),
            Self::CoachMode => tr("Coach mode"),
            Self::ToggleRecord => tr("Start / stop recording"),
            Self::SaveClip => tr("Save instant clip"),
            Self::CopyCoachCode => tr("Copy coach code"),
            Self::FindMatch => tr("Find match"),
        }
    }

    /// Phosphor icon associated with the shortcut.
    pub fn icon(self) -> &'static str {
        use egui_phosphor::regular as ic;
        match self {
            Self::AutoAccept => ic::CHECK_CIRCLE,
            Self::AutoQueue => ic::QUEUE,
            Self::AutoPick => ic::SWORD,
            Self::AutoBan => ic::PROHIBIT,
            Self::MutePlayers => ic::SPEAKER_SLASH,
            Self::AutoHonor => ic::MEDAL,
            Self::PlayAgain => ic::ARROW_COUNTER_CLOCKWISE,
            Self::RespawnTimer => ic::TIMER,
            Self::AutoRecord => ic::RECORD,
            Self::RecordMic => ic::MICROPHONE,
            Self::MinimapBeep => ic::BELL_RINGING,
            Self::EnemySpells => ic::LIGHTNING,
            Self::CoachMode => ic::USERS_THREE,
            Self::ToggleRecord => ic::RECORD,
            Self::SaveClip => ic::SCISSORS,
            Self::CopyCoachCode => ic::COPY,
            Self::FindMatch => ic::PLAY,
        }
    }
}

/// Built-in in-game cursor styles, plus `Custom` for a user-imported image.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Debug, Default)]
#[serde(rename_all = "snake_case")]
pub enum CursorStyle {
    /// Crisp pointer arrow with dark outline (hotspot at tip).
    #[default]
    Arrow,
    /// Precision 4-arm crosshair with center dot.
    Crosshair,
    /// High-visibility dot with thin dark ring.
    Dot,
    /// Crisp ring with pinpoint center dot.
    Halo,
    /// Classic golden-style angled pointer.
    Legacy,
    /// Sharp hollow chevron pointer.
    Neon,
    /// User-imported `.png`, `.cur`, or `.ico` file.
    Custom,
}

impl CursorStyle {
    /// Every built-in preset (excluding `Custom`).
    pub const PRESETS: [CursorStyle; 6] = [
        Self::Arrow,
        Self::Crosshair,
        Self::Dot,
        Self::Halo,
        Self::Legacy,
        Self::Neon,
    ];

    /// UI label of the cursor style.
    pub fn label(self) -> &'static str {
        match self {
            Self::Arrow => tr("Arrow"),
            Self::Crosshair => tr("Crosshair"),
            Self::Dot => tr("Dot"),
            Self::Halo => tr("Halo"),
            Self::Legacy => tr("Legacy"),
            Self::Neon => tr("Neon"),
            Self::Custom => tr("Custom"),
        }
    }
}

/// Color theme of the interface.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum Appearance {
    /// Follow the Windows light/dark setting.
    System,
    /// Always light.
    Light,
    /// Always dark.
    Dark,
}

/// Games detected for automatic recording: (name, executables).
/// The names are also stored in `Settings::auto_games` and on videos.
pub const KNOWN_GAMES: [(&str, &[&str]); 6] = [
    ("League of Legends", &["League of Legends.exe"]),
    ("VALORANT", &["VALORANT-Win64-Shipping.exe"]),
    ("Counter-Strike 2", &["cs2.exe"]),
    ("Fortnite", &["FortniteClient-Win64-Shipping.exe"]),
    ("Rocket League", &["RocketLeague.exe"]),
    ("Apex Legends", &["r5apex.exe", "r5apex_dx12.exe"]),
];

/// All user settings. Saved as one JSON document; see the module header for
/// the compatibility rules.
#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct Settings {
    /// Light, dark, or following Windows.
    pub appearance: Appearance,
    /// Folder where videos are written.
    pub output_dir: PathBuf,
    /// Selected quality preset.
    pub preset: QualityPreset,
    /// Output height in pixels for the custom preset.
    pub custom_height: u32,
    /// Frame rate for the custom preset.
    pub custom_fps: u32,
    /// Video bitrate (kbps) for the custom preset.
    pub custom_kbps: u32,
    /// No longer used (encoding is automatic), kept for old settings files.
    pub encoder: String,
    /// Screen capture method.
    pub capture: CaptureMethod,
    /// Index of the monitor to capture (0 = primary).
    pub monitor: u32,
    // Audio
    /// Record what the PC plays.
    pub system_audio: bool,
    /// Output device to record, empty for the Windows default.
    pub system_device: String,
    /// Gain applied to the system sound (1.0 = unchanged).
    pub system_volume: f32,
    /// Apps whose sound is not recorded (lower-case executable names).
    pub muted_apps: Vec<String>,
    /// Record the microphone.
    pub mic: bool,
    /// Microphone device, empty for the Windows default.
    pub mic_device: String,
    /// Gain applied to the microphone (1.0 = unchanged).
    pub mic_volume: f32,
    /// Microphone noise reduction strength (0 = off).
    pub mic_denoise: u8,
    // Replay
    /// Length of the replay buffer / instant clip, in seconds.
    pub replay_secs: u32,
    /// Start the replay buffer when the app starts.
    pub auto_start_buffer: bool,
    // Games
    /// Record automatically when a selected game starts.
    pub auto_record: bool,
    /// Names (from `KNOWN_GAMES`) of the games that trigger auto-recording.
    pub auto_games: Vec<String>,
    /// Show automatic titles built from the game data.
    pub auto_titles: bool,
    // Shortcuts
    /// Global hotkey that saves the last seconds as a clip.
    pub hotkey_save_replay: String,
    /// Global hotkey that starts / stops a recording.
    pub hotkey_toggle_record: String,
    /// Global hotkey that toggles the replay buffer.
    pub hotkey_toggle_buffer: String,
    // Storage
    /// Delete the oldest videos automatically when a limit is reached.
    pub auto_delete: bool,
    /// Maximum disk space used by videos, in GB.
    pub max_storage_gb: f32,
    /// Maximum age of videos in days, 0 = no age limit.
    pub max_age_days: u32,
    /// Days a video stays in "Recently deleted" before being purged.
    pub purge_trash_days: u32,
    /// Custom path to ffmpeg.exe, empty to use the bundled / detected one.
    pub ffmpeg_path: String,
    // YouTube
    /// OAuth client ID of the user's Google Cloud project.
    pub yt_client_id: String,
    /// OAuth client secret of that project.
    #[serde(with = "secret")]
    pub yt_client_secret: String,
    /// Refresh token obtained when the account was connected.
    #[serde(with = "secret")]
    pub yt_refresh_token: String,
    /// Name of the connected channel, shown in the settings.
    pub yt_channel: String,
    /// Start the app (minimized) when Windows starts.
    pub launch_at_startup: bool,
    /// Closing the window hides it in the notification area.
    pub close_to_tray: bool,
    /// Hide the window during a game, show it again on the video afterwards.
    pub hide_during_games: bool,
    /// Coach mode: an authorized coach can watch the videos remotely.
    pub coach_enabled: bool,
    /// Suspend playback by coaches while I am in a game.
    pub coach_pause_in_game: bool,
    /// Name shown to the other person (coach or player).
    pub display_name: String,
    // 1.6.0
    /// No longer used (encoding is automatic), kept for old settings files.
    pub codec: String,
    /// Instant clip: the shortcut is active during a recording.
    pub instant_clip: bool,
    /// Slim down (re-encode smaller) games older than N days, 0 = never.
    pub slim_after_days: u32,
    /// Coach: download new videos from followed players ahead of time.
    pub coach_auto_download: bool,
    /// Coach: maximum space used by downloaded videos (GB).
    pub coach_cache_gb: f32,
    // LoL assistant: minimap beep
    /// Play a regular beep reminding the player to look at the minimap.
    pub map_beep_enabled: bool,
    /// Seconds between two beeps.
    pub map_beep_interval_s: u32,
    /// Beep volume (0.0–1.0).
    pub map_beep_volume: f32,
    // LoL assistant: in-game overlay
    /// Panel of enemy summoner spells on top of the game, clicked to time them.
    pub overlay_enabled: bool,
    /// Spell panel visible only while Tab is held.
    pub overlay_flash_tab_only: bool,
    /// Size of the spell panel: 0 small, 1 medium, 2 large.
    pub overlay_size: usize,
    // LoL assistant: custom in-game cursor overlay
    /// Show a custom transparent click-through cursor over League of Legends.
    pub cursor_enabled: bool,
    /// Selected built-in cursor preset, or `Custom` for a user image.
    pub cursor_style: CursorStyle,
    /// Cursor size in pixels (20..=96).
    pub cursor_size: u32,
    /// RGB color of built-in cursor styles.
    pub cursor_color: [u8; 3],
    /// Path to a user-imported `.png`, `.ico`, or `.cur` file (`CursorStyle::Custom`).
    pub cursor_custom_path: String,
    /// Normalized hotspot `(x, y)` in `0.0..=1.0` for custom cursor images.
    pub cursor_hotspot: [f32; 2],
    // Interface
    /// Sidebar collapsed to icons.
    pub sidebar_collapsed: bool,
    /// Size of the library cards: 0 small, 1 medium, 2 large.
    pub tile_size: u8,
    // Mini Lookout
    /// Mini Lookout window available (shortcut, automatic display).
    pub mini_enabled: bool,
    /// Show the mini window by itself in champion select.
    pub mini_auto_show: bool,
    /// Show the players overlay by itself during the loading screen.
    pub overlay_loading: bool,
    /// Global hotkey that shows / hides the mini window.
    pub hotkey_mini: String,
    /// Last position of the mini window (screen points), once moved.
    pub mini_pos: Option<[f32; 2]>,
    /// Ordered list of switches and quick actions shown in Mini Lookout.
    #[serde(default = "MiniShortcut::defaults")]
    pub mini_shortcuts: Vec<MiniShortcut>,
    /// Interface language.
    pub language: crate::i18n::Language,
    /// Last League account seen ("Name#TAG"), shown at the top of the
    /// sidebar while the client is closed.
    pub account_name: String,
    /// Rank of that account ("Diamond III"), or its level.
    pub account_rank: String,
}

impl Default for Settings {
    fn default() -> Self {
        // Videos go to "Videos\Lookout", falling back to the home folder and
        // then the current folder on unusual profiles.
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
            coach_enabled: false,
            coach_pause_in_game: false,
            // The Windows account name is a sensible first display name.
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
            overlay_flash_tab_only: true,
            overlay_size: 1,
            cursor_enabled: false,
            cursor_style: CursorStyle::Arrow,
            cursor_size: 42,
            cursor_color: [0x00, 0xE5, 0xFF],
            cursor_custom_path: String::new(),
            cursor_hotspot: [0.0, 0.0],
            sidebar_collapsed: false,
            mini_enabled: true,
            mini_auto_show: true,
            overlay_loading: true,
            hotkey_mini: "F7".into(),
            mini_pos: None,
            mini_shortcuts: MiniShortcut::defaults(),
            tile_size: 1,
            language: crate::i18n::Language::System,
            account_name: String::new(),
            account_rank: String::new(),
        }
    }
}

impl Settings {
    /// Settings that require restarting the capture when they change.
    pub fn capture_changed(&self, o: &Settings) -> bool {
        // Presets are compared through their resolved parameters, so switching
        // to a custom preset with identical values does not restart FFmpeg.
        // Volumes are floats coming from sliders: compare with a tolerance.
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

    /// True when at least one audio source is recorded.
    pub fn has_audio(&self) -> bool {
        self.system_audio || self.mic
    }

    /// Estimated GB per hour (decimal) for a given video bitrate: video plus
    /// a 192 kbps audio track. Takes the bitrate as a parameter because GPU
    /// capture adjusts it.
    pub fn estimate_gb_per_hour_at(&self, kbps: u32) -> f64 {
        let audio = if self.has_audio() { 192 } else { 0 };
        // kbps -> bytes per second -> bytes per hour -> GB.
        (kbps + audio) as f64 * 1000.0 / 8.0 * 3600.0 / 1e9
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Settings saved by an old version (fields removed since): they still
    /// load, and everything else keeps its default value.
    #[test]
    fn old_settings_still_load() {
        let json = r#"{"lol_force_borderless": true, "goal": "farm", "overlay_enabled": true, "overlay_chat": true, "overlay_objectives": false}"#;
        let s: Settings = serde_json::from_str(json).unwrap();
        assert!(s.overlay_enabled);
        assert_eq!(s.overlay_size, Settings::default().overlay_size);
        assert_eq!(s.mini_shortcuts, MiniShortcut::defaults());
    }

    #[test]
    fn mini_shortcuts_roundtrip() {
        let mut s = Settings::default();
        s.mini_shortcuts = vec![MiniShortcut::AutoAccept, MiniShortcut::ToggleRecord, MiniShortcut::CopyCoachCode];
        let json = serde_json::to_string(&s).unwrap();
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.mini_shortcuts, s.mini_shortcuts);
    }
}

/// Secrets (YouTube client secret and refresh token) are saved encrypted for
/// the Windows account (DPAPI): another account or a copy of the database
/// cannot read them. A value saved in clear by an older version still loads
/// and is encrypted at the next save; one that cannot be decrypted (database
/// moved to another PC) loads empty, and the account is simply connected again.
mod secret {
    use serde::{Deserialize, Deserializer, Serializer};

    /// Marks an encrypted value (database content, never shown).
    const TAG: &str = "dpapi:";

    pub fn serialize<S: Serializer>(v: &str, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&seal(v))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
        Ok(open(&String::deserialize(d)?))
    }

    pub fn seal(v: &str) -> String {
        if v.is_empty() {
            return String::new();
        }
        match protect(v.as_bytes(), true) {
            Some(b) => format!("{TAG}{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>()),
            // Encryption unavailable: better in clear than lost.
            None => v.to_string(),
        }
    }

    pub fn open(v: &str) -> String {
        let Some(hex) = v.strip_prefix(TAG) else { return v.to_string() };
        let bytes: Option<Vec<u8>> = (0..hex.len() / 2).map(|i| hex.get(2 * i..2 * i + 2).and_then(|h| u8::from_str_radix(h, 16).ok())).collect();
        bytes.and_then(|b| protect(&b, false)).and_then(|b| String::from_utf8(b).ok()).unwrap_or_default()
    }

    /// Encrypts (`seal`) or decrypts with the key of the Windows account.
    #[cfg(windows)]
    fn protect(data: &[u8], seal: bool) -> Option<Vec<u8>> {
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        let null = std::ptr::null();
        unsafe {
            let ok = if seal {
                CryptProtectData(&input, null as _, null as _, null as _, null as _, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            } else {
                CryptUnprotectData(&input, std::ptr::null_mut(), null as _, null as _, null as _, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            };
            if ok == 0 || out.pbData.is_null() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            LocalFree(out.pbData as _);
            Some(bytes)
        }
    }

    #[cfg(not(windows))]
    fn protect(_: &[u8], _: bool) -> Option<Vec<u8>> {
        None
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn round_trip_and_legacy() {
            let sealed = seal("token-123");
            #[cfg(windows)]
            assert!(sealed.starts_with(TAG) && !sealed.contains("token-123"));
            assert_eq!(open(&sealed), "token-123");
            // Saved in clear by an older version.
            assert_eq!(open("plain"), "plain");
            assert_eq!(seal(""), "");
            // Not decryptable here: empty, never garbage.
            assert_eq!(open("dpapi:00ff"), "");
        }
    }
}
