//! Lecture de la configuration d'interface de League of Legends (taille et côté
//! de la minimap) depuis `PersistedSettings.json` ou `game.cfg`, en lecture seule.

use serde_json::Value;
use std::path::{Path, PathBuf};

/// Réglages d'interface du jeu utiles à l'overlay.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct LolHud {
    /// `[HUD] MinimapScale` (ex. 2.34 ; défaut du jeu si absent : 1.0).
    pub minimap_scale: f32,
    /// `[HUD] FlipMiniMap` = 1 : minimap à gauche.
    pub flip: bool,
    /// `[HUD] GlobalScale` (taille de l'interface, défaut 0.0 si absent).
    #[allow(dead_code)]
    pub global_scale: f32,
}

/// Lit la config du jeu. `None` si introuvable ou illisible.
pub fn read() -> Option<LolHud> {
    if let Some(dir) = running_config_dir() {
        if let Some(hud) = read_from_dir(&dir) {
            return Some(hud);
        }
    }
    for drive in 'C'..='H' {
        let dir = PathBuf::from(format!("{drive}:\\Riot Games\\League of Legends\\Config"));
        if dir.is_dir() {
            if let Some(hud) = read_from_dir(&dir) {
                return Some(hud);
            }
        }
    }
    None
}

fn running_config_dir() -> Option<PathBuf> {
    let pid = crate::games::pid_of("league of legends.exe")?;
    let exe = exe_path_of(pid)?;
    let dir = config_dir_from_exe(&exe)?;
    dir.is_dir().then_some(dir)
}

#[cfg(windows)]
fn exe_path_of(pid: u32) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 4096];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(handle);
        if ok == 0 || len == 0 {
            return None;
        }
        Some(PathBuf::from(OsString::from_wide(&buf[..len as usize])))
    }
}

#[cfg(not(windows))]
fn exe_path_of(_pid: u32) -> Option<PathBuf> {
    None
}

fn read_from_dir(dir: &Path) -> Option<LolHud> {
    if let Ok(json) = std::fs::read_to_string(dir.join("PersistedSettings.json")) {
        if let Some(hud) = parse_persisted(&json) {
            return Some(hud);
        }
    }
    if let Ok(ini) = std::fs::read_to_string(dir.join("game.cfg")) {
        if let Some(hud) = parse_game_cfg(&ini) {
            return Some(hud);
        }
    }
    None
}

/// Déduit `<racine>\Config` depuis `<racine>\Game\League of Legends.exe`.
fn config_dir_from_exe(exe: &Path) -> Option<PathBuf> {
    let game_dir = exe.parent()?;
    let root = game_dir.parent()?;
    if root.as_os_str().is_empty() {
        return None;
    }
    Some(root.join("Config"))
}

fn parse_bool(s: &str) -> bool {
    let t = s.trim();
    if t.eq_ignore_ascii_case("true") {
        return true;
    }
    if t.eq_ignore_ascii_case("false") {
        return false;
    }
    t.parse::<f32>().is_ok_and(|v| v != 0.0)
}

fn parse_f32(s: &str) -> Option<f32> {
    s.trim().parse::<f32>().ok().filter(|v| v.is_finite())
}

/// Extrait les réglages `[HUD]` de `Game.cfg` depuis le contenu de `PersistedSettings.json`.
fn parse_persisted(json: &str) -> Option<LolHud> {
    let root: Value = serde_json::from_str(json.trim_start_matches('\u{feff}')).ok()?;
    let files = root.get("files")?.as_array()?;

    let mut minimap_scale = None;
    let mut flip = false;
    let mut global_scale = 0.0;

    for file in files {
        let Some(name) = file.get("name").and_then(Value::as_str) else { continue };
        if !name.eq_ignore_ascii_case("Game.cfg") {
            continue;
        }
        let Some(sections) = file.get("sections").and_then(Value::as_array) else { continue };
        for section in sections {
            let Some(sec_name) = section.get("name").and_then(Value::as_str) else { continue };
            if !sec_name.eq_ignore_ascii_case("HUD") {
                continue;
            }
            let Some(settings) = section.get("settings").and_then(Value::as_array) else { continue };
            for setting in settings {
                let Some(key) = setting.get("name").and_then(Value::as_str) else { continue };
                let Some(val) = setting.get("value").and_then(Value::as_str) else { continue };
                if key.eq_ignore_ascii_case("MinimapScale") {
                    minimap_scale = parse_f32(val);
                } else if key.eq_ignore_ascii_case("FlipMiniMap") {
                    flip = parse_bool(val);
                } else if key.eq_ignore_ascii_case("GlobalScale") {
                    if let Some(v) = parse_f32(val) {
                        global_scale = v;
                    }
                }
            }
        }
    }

    Some(LolHud { minimap_scale: minimap_scale?, flip, global_scale })
}

/// Extrait les réglages `[HUD]` depuis le contenu INI de `game.cfg`.
fn parse_game_cfg(text: &str) -> Option<LolHud> {
    let mut in_hud = false;
    let mut minimap_scale = None;
    let mut flip = false;
    let mut global_scale = 0.0;

    for raw in text.trim_start_matches('\u{feff}').lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let sec = line[1..line.len() - 1].trim();
            in_hud = sec.eq_ignore_ascii_case("HUD");
            continue;
        }
        if !in_hud {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else { continue };
        let key = key.trim();
        let val = val.trim();
        if key.eq_ignore_ascii_case("MinimapScale") {
            minimap_scale = parse_f32(val);
        } else if key.eq_ignore_ascii_case("FlipMiniMap") {
            flip = parse_bool(val);
        } else if key.eq_ignore_ascii_case("GlobalScale") {
            if let Some(v) = parse_f32(val) {
                global_scale = v;
            }
        }
    }

    Some(LolHud { minimap_scale: minimap_scale?, flip, global_scale })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_persisted_settings() {
        let json = r#"{
            "files": [
                {
                    "name": "Input.ini",
                    "sections": [
                        { "name": "HUD", "settings": [ { "name": "MinimapScale", "value": "9.9900" } ] }
                    ]
                },
                {
                    "name": "Game.cfg",
                    "sections": [
                        { "name": "General", "settings": [ { "name": "MinimapScale", "value": "0.5000" } ] },
                        {
                            "name": "HUD",
                            "settings": [
                                { "name": "MinimapScale", "value": "2.3400" },
                                { "name": "FlipMiniMap", "value": "0" },
                                { "name": "GlobalScale", "value": "0.0700" }
                            ]
                        }
                    ]
                }
            ]
        }"#;
        let hud = parse_persisted(json).unwrap();
        assert!((hud.minimap_scale - 2.34).abs() < 1e-6);
        assert!(!hud.flip);
        assert!((hud.global_scale - 0.07).abs() < 1e-6);
    }

    #[test]
    fn parses_game_cfg_ini() {
        let ini = "[General]\r\nMinimapScale=0.5000\r\n\r\n[HUD]\r\nMinimapScale=2.3400\r\nFlipMiniMap=1\r\nGlobalScale=0.5000\r\n[Performance]\r\nFlipMiniMap=0\r\n";
        let hud = parse_game_cfg(ini).unwrap();
        assert!((hud.minimap_scale - 2.34).abs() < 1e-6);
        assert!(hud.flip);
        assert!((hud.global_scale - 0.5).abs() < 1e-6);
    }

    #[test]
    fn returns_none_when_minimap_scale_missing() {
        let json = r#"{
            "files": [
                {
                    "name": "Game.cfg",
                    "sections": [
                        { "name": "HUD", "settings": [ { "name": "FlipMiniMap", "value": "1" } ] }
                    ]
                }
            ]
        }"#;
        assert_eq!(parse_persisted(json), None);

        let ini = "[HUD]\r\nFlipMiniMap=1\r\nGlobalScale=0.5000\r\n";
        assert_eq!(parse_game_cfg(ini), None);
    }

    #[test]
    fn defaults_flip_and_global_scale_when_absent() {
        let ini = "[HUD]\r\nMinimapScale=1.5000\r\n";
        let hud = parse_game_cfg(ini).unwrap();
        assert!((hud.minimap_scale - 1.5).abs() < 1e-6);
        assert!(!hud.flip);
        assert_eq!(hud.global_scale, 0.0);
    }

    #[test]
    fn derives_config_dir_from_exe_path() {
        let exe = Path::new(r"D:\Riot Games\League of Legends\Game\League of Legends.exe");
        assert_eq!(
            config_dir_from_exe(exe),
            Some(PathBuf::from(r"D:\Riot Games\League of Legends\Config"))
        );
    }

    #[test]
    #[ignore]
    fn reads_real_config() {
        let hud = read();
        println!("{hud:?}");
        assert!(hud.is_some(), "config LoL introuvable");
    }
}
