//! Reads, and updates in a targeted way, the League of Legends configuration
//! (minimap, borderless windowed mode, game language) from the game's `Config`
//! folder.
//!
//! The overlay needs to know where the minimap and the chat are drawn (HUD
//! scales, flipped minimap), whether the game runs borderless (the only mode
//! in which the overlay can be shown on top) and whether chat timestamps are
//! on. The same settings live in two files that the game keeps in sync:
//! `game.cfg` (INI) and `PersistedSettings.json` (which takes precedence).
//!
//! Writes only ever happen when the user clicks "Fix" in the settings. They
//! are surgical text replacements that preserve the rest of each file byte
//! for byte, are preceded by a one-time backup, and are refused if either
//! file is read-only.
//!
//! All section, key and file names in this module ("HUD", "WindowMode",
//! "game.cfg"…) are the game's own identifiers: data, never to be translated.

use crate::i18n::{tr, trf};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Game interface settings the overlay depends on.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct LolHud {
    /// `[HUD] MinimapScale` (e.g. 2.34; the game's default when absent is 1.0).
    pub minimap_scale: f32,
    /// `[HUD] FlipMiniMap` = 1: minimap on the left.
    pub flip: bool,
    /// `[HUD] GlobalScale` (interface size, 0.0 when absent).
    #[allow(dead_code)]
    pub global_scale: f32,
    /// `[HUD] ChatScale`: chat size in % (default 100).
    pub chat_scale: f32,
}

/// Finds the League of Legends `Config` folder: the one of the running game,
/// otherwise the one declared by the Riot client. No disk is scanned. Returns
/// the first folder that contains `game.cfg` or `PersistedSettings.json`.
pub fn config_dir() -> Option<PathBuf> {
    if let Some(dir) = running_config_dir() {
        if has_config_file(&dir) {
            return Some(dir);
        }
    }
    riot_metadata_config_dir().filter(|dir| has_config_file(dir))
}

/// Game settings the overlay depends on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LolCfgStatus {
    /// Borderless windowed (`WindowMode=2`): the only mode in which the overlay shows.
    pub borderless: bool,
    /// Timestamp in front of each chat message (`ShowTimestamps=1`).
    pub timestamps: bool,
}

/// Current state of the game config, without writing anything. `None` if not found.
pub fn status() -> Option<LolCfgStatus> {
    status_in(&config_dir()?)
}

/// Same as [`status`] for a given `Config` folder (testable without a real install).
fn status_in(dir: &Path) -> Option<LolCfgStatus> {
    let persisted = std::fs::read_to_string(dir.join("PersistedSettings.json")).ok();
    let cfg = std::fs::read_to_string(dir.join("game.cfg")).ok();
    if persisted.is_none() && cfg.is_none() {
        return None;
    }
    // `PersistedSettings.json` is authoritative (the game reads it first);
    // `game.cfg` is the fallback for settings missing from it.
    let get = |section: &str, key: &str| {
        persisted
            .as_deref()
            .and_then(|j| persisted_value(j, section, key))
            .or_else(|| cfg.as_deref().and_then(|c| cfg_value(c, section, key)))
    };
    Some(LolCfgStatus {
        borderless: get("General", "WindowMode").is_some_and(|v| v.trim() == "2"),
        timestamps: get("HUD", "ShowTimestamps").is_some_and(|v| parse_bool(&v)),
    })
}

/// Value of a `Game.cfg` setting as stored in `PersistedSettings.json`.
fn persisted_value(json: &str, section: &str, setting: &str) -> Option<String> {
    let (a, b) = find_persisted_span(json, section, setting)?;
    serde_json::from_str(&json[a..b]).ok()
}

/// Value of `key` in the `[section]` section of `game.cfg`.
fn cfg_value(text: &str, section: &str, key: &str) -> Option<String> {
    let mut inside = false;
    // The file may start with a UTF-8 BOM.
    for raw in text.trim_start_matches('\u{feff}').lines() {
        let line = raw.trim();
        if line.starts_with('[') && line.ends_with(']') {
            inside = line[1..line.len() - 1].trim().eq_ignore_ascii_case(section);
            continue;
        }
        if inside {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim().eq_ignore_ascii_case(key) {
                    return Some(v.trim().to_string());
                }
            }
        }
    }
    None
}

/// Install folder declared by the Riot client (works wherever the user chose
/// to install the game).
fn riot_metadata_config_dir() -> Option<PathBuf> {
    let root = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    let yaml = std::fs::read_to_string(root.join(r"Riot Games\Metadata\league_of_legends.live\league_of_legends.live.product_settings.yaml")).ok()?;
    parse_install_path(&yaml).map(|p| p.join("Config"))
}

/// `product_install_full_path: "C:/Riot Games/League of Legends"` → path.
/// A one-key lookup, so no YAML parser is pulled in for it.
fn parse_install_path(yaml: &str) -> Option<PathBuf> {
    let line = yaml.lines().find_map(|l| l.trim().strip_prefix("product_install_full_path:"))?;
    let v = line.trim().trim_matches(|c| c == '"' || c == '\'').trim();
    (!v.is_empty()).then(|| PathBuf::from(v.replace('/', "\\")))
}

/// Whether `dir` exists and holds at least one of the two config files.
fn has_config_file(dir: &Path) -> bool {
    dir.is_dir() && (dir.join("game.cfg").is_file() || dir.join("PersistedSettings.json").is_file())
}

/// Reads the game config. `None` if not found or unreadable.
pub fn read() -> Option<LolHud> {
    let dir = config_dir()?;
    read_from_dir(&dir)
}

/// Switches League of Legends to borderless windowed mode (`WindowMode=2`)
/// in `game.cfg` and `PersistedSettings.json`.
///
/// Returns `Ok(true)` if at least one file was modified, `Ok(false)` if
/// everything was already borderless, or an error message meant to be shown
/// to the user.
pub fn ensure_borderless() -> Result<bool, String> {
    let dir = config_dir()
        .ok_or_else(|| tr("League of Legends config folder not found.").to_string())?;
    ensure_borderless_in(&dir)
}

/// Reads the configured language of the League of Legends client from
/// `LeagueClientSettings.yaml` (e.g. "fr_FR", "zh_MY").
pub fn game_locale() -> Option<String> {
    let dir = config_dir()?;
    let yaml = std::fs::read_to_string(dir.join("LeagueClientSettings.yaml")).ok()?;
    parse_locale(&yaml)
}

/// `Config` folder of the game currently running, derived from its
/// executable path. The process name is data.
fn running_config_dir() -> Option<PathBuf> {
    let pid = crate::games::pid_of("league of legends.exe")?;
    let exe = exe_path_of(pid)?;
    let dir = config_dir_from_exe(&exe)?;
    dir.is_dir().then_some(dir)
}

/// Full path of the executable of process `pid`.
#[cfg(windows)]
fn exe_path_of(pid: u32) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    unsafe {
        // "Limited information" access is enough for the image path and is
        // granted even for the game process, which runs behind anti-cheat.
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

/// Stub for other platforms.
#[cfg(not(windows))]
fn exe_path_of(_pid: u32) -> Option<PathBuf> {
    None
}

/// Reads the HUD settings from a `Config` folder: `PersistedSettings.json`
/// first, `game.cfg` as a fallback.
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

/// Derives `<root>\Config` from `<root>\Game\League of Legends.exe`.
fn config_dir_from_exe(exe: &Path) -> Option<PathBuf> {
    let game_dir = exe.parent()?;
    let root = game_dir.parent()?;
    if root.as_os_str().is_empty() {
        return None;
    }
    Some(root.join("Config"))
}

/// Reads a boolean as the game writes them: "true"/"false", or a number
/// where anything non-zero is true. Unparseable text is false.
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

/// Reads a finite float (the game writes e.g. "2.3400").
fn parse_f32(s: &str) -> Option<f32> {
    s.trim().parse::<f32>().ok().filter(|v| v.is_finite())
}

/// Extracts the `[HUD]` settings of `Game.cfg` from the contents of `PersistedSettings.json`.
/// `None` if `MinimapScale` is missing: without it the overlay cannot be placed.
fn parse_persisted(json: &str) -> Option<LolHud> {
    let root: Value = serde_json::from_str(json.trim_start_matches('\u{feff}')).ok()?;
    let files = root.get("files")?.as_array()?;

    let mut minimap_scale = None;
    let mut flip = false;
    // Defaults the game uses when a key is absent.
    let mut global_scale = 0.0;
    let mut chat_scale = 100.0;

    for file in files {
        let Some(name) = file.get("name").and_then(Value::as_str) else { continue };
        // The JSON also holds other files (Input.ini…) whose sections may
        // reuse the same names: only `Game.cfg` → `HUD` counts.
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
                } else if key.eq_ignore_ascii_case("ChatScale") {
                    if let Some(v) = parse_f32(val) {
                        chat_scale = v;
                    }
                } else if key.eq_ignore_ascii_case("GlobalScale") {
                    if let Some(v) = parse_f32(val) {
                        global_scale = v;
                    }
                }
            }
        }
    }

    Some(LolHud { minimap_scale: minimap_scale?, flip, global_scale, chat_scale })
}

/// Extracts the `[HUD]` settings from the INI contents of `game.cfg`.
fn parse_game_cfg(text: &str) -> Option<LolHud> {
    let mut in_hud = false;
    let mut minimap_scale = None;
    let mut flip = false;
    let mut global_scale = 0.0;
    let mut chat_scale = 100.0;

    for raw in text.trim_start_matches('\u{feff}').lines() {
        let line = raw.trim();
        // Skip blanks and comments (both `;` and `#` styles).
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
        } else if key.eq_ignore_ascii_case("ChatScale") {
            if let Some(v) = parse_f32(val) {
                chat_scale = v;
            }
        } else if key.eq_ignore_ascii_case("GlobalScale") {
            if let Some(v) = parse_f32(val) {
                global_scale = v;
            }
        }
    }

    Some(LolHud { minimap_scale: minimap_scale?, flip, global_scale, chat_scale })
}

/// Changes `WindowMode=` in the `[General]` section of `game.cfg`.
///
/// Replaces the existing value with `mode`, or appends `WindowMode=<mode>` at
/// the end of the `[General]` section if the key is absent. Keeps the rest of
/// the text and the line-ending style (`\r\n` or `\n`) exactly as they were.
/// Returns `None` if nothing changes.
fn set_window_mode_cfg(text: &str, mode: u8) -> Option<String> {
    set_cfg_value(text, "General", "WindowMode", &mode.to_string())
}

/// Changes `key=` in the `[section]` section of `game.cfg` (same rules as
/// `set_window_mode_cfg`). If the section itself is missing, it is appended
/// at the end of the file.
///
/// Works on byte offsets of the original text rather than re-serialising
/// lines, so everything outside the replaced value is preserved verbatim.
fn set_cfg_value(text: &str, section: &str, key_name: &str, target: &str) -> Option<String> {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let target = target.to_string();
    let bytes = text.as_bytes();

    let mut pos = 0usize;
    let mut is_first_line = true;
    let mut in_general = false;
    // Insertion point at the end of the target section: (offset of the end of
    // its last non-empty line, whether that line has a line ending). The
    // variable names say "general" for historical reasons; any section works.
    let mut general_insert: Option<(usize, bool)> = None;

    // Manual line walk: we need the byte offsets of each line with and
    // without its terminator, which `str::lines` does not give.
    while pos < bytes.len() {
        let line_start = pos;
        let mut line_end_no_eol = pos;
        while line_end_no_eol < bytes.len()
            && bytes[line_end_no_eol] != b'\n'
            && bytes[line_end_no_eol] != b'\r'
        {
            line_end_no_eol += 1;
        }

        let (line_end_with_eol, has_eol) = if line_end_no_eol < bytes.len() {
            if bytes[line_end_no_eol] == b'\r'
                && line_end_no_eol + 1 < bytes.len()
                && bytes[line_end_no_eol + 1] == b'\n'
            {
                (line_end_no_eol + 2, true)
            } else {
                (line_end_no_eol + 1, true)
            }
        } else {
            (line_end_no_eol, false)
        };

        // A BOM on the first line must not prevent recognising `[Section]`,
        // but `raw` keeps it so offsets stay those of the original text.
        let raw = &text[line_start..line_end_no_eol];
        let match_raw = if is_first_line {
            is_first_line = false;
            raw.strip_prefix('\u{feff}').unwrap_or(raw)
        } else {
            raw
        };
        let trimmed = match_raw.trim();

        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let sec = trimmed[1..trimmed.len() - 1].trim();
            in_general = sec.eq_ignore_ascii_case(section);
            if in_general && general_insert.is_none() {
                general_insert = Some((line_end_with_eol, has_eol));
            }
        } else if in_general {
            // Track the last non-empty line so a new key goes before the
            // blank line that usually separates sections.
            if !trimmed.is_empty() {
                general_insert = Some((line_end_with_eol, has_eol));
            }
            if !trimmed.starts_with(';') && !trimmed.starts_with('#') {
                if let Some((key, _)) = trimmed.split_once('=') {
                    if key.trim().eq_ignore_ascii_case(key_name) {
                        let eq_idx = raw.find('=')?;
                        let after_eq = &raw[eq_idx + 1..];
                        // Already the wanted value: report "no change".
                        if after_eq.trim() == target {
                            return None;
                        }
                        // Replace only the value itself, keeping any spaces
                        // around it; an empty value is replaced in full.
                        let (val_start, val_end) = if after_eq.trim().is_empty() {
                            (line_start + eq_idx + 1, line_end_no_eol)
                        } else {
                            let leading_ws = after_eq.len() - after_eq.trim_start().len();
                            let trimmed_end = after_eq.trim_end().len();
                            (
                                line_start + eq_idx + 1 + leading_ws,
                                line_start + eq_idx + 1 + trimmed_end,
                            )
                        };
                        let mut out = String::with_capacity(text.len() + target.len());
                        out.push_str(&text[..val_start]);
                        out.push_str(&target);
                        out.push_str(&text[val_end..]);
                        return Some(out);
                    }
                }
            }
        }

        pos = line_end_with_eol;
    }

    // Key absent: insert it at the end of the section.
    if let Some((insert_pos, has_eol)) = general_insert {
        let mut out = String::with_capacity(text.len() + 20);
        out.push_str(&text[..insert_pos]);
        if has_eol {
            out.push_str(key_name);
            out.push('=');
            out.push_str(&target);
            out.push_str(eol);
        } else {
            // The section's last line is also the file's last, unterminated line.
            out.push_str(eol);
            out.push_str(key_name);
            out.push('=');
            out.push_str(&target);
        }
        out.push_str(&text[insert_pos..]);
        return Some(out);
    }

    // Section absent: append it (after making sure the file ends with a newline).
    let mut out = String::with_capacity(text.len() + 32);
    out.push_str(text);
    if !text.is_empty() && !text.ends_with('\n') && !text.ends_with('\r') {
        out.push_str(eol);
    }
    out.push('[');
    out.push_str(section);
    out.push(']');
    out.push_str(eol);
    out.push_str(key_name);
    out.push('=');
    out.push_str(&target);
    out.push_str(eol);
    Some(out)
}

/// Changes the `"value"` of the `"WindowMode"` setting (in `Game.cfg`, section
/// `General`) of `PersistedSettings.json` by targeted text replacement, without
/// rewriting the rest of the file. Returns `None` if the setting is absent or
/// already has the right value.
fn set_window_mode_persisted(json: &str, mode: u8) -> Option<String> {
    set_persisted_value(json, "General", "WindowMode", &mode.to_string())
}

/// Same thing for any `Game.cfg` setting. Unlike the INI variant, a missing
/// setting is not added: the game regenerates this file and falls back to
/// `game.cfg` for anything absent.
fn set_persisted_value(json: &str, section: &str, setting: &str, target: &str) -> Option<String> {
    let (val_start, val_end) = find_persisted_span(json, section, setting)?;
    let current: String = serde_json::from_str(&json[val_start..val_end]).ok()?;
    if current == target {
        return None;
    }
    // `target` is only ever a short number here, so no JSON escaping is needed.
    let mut out = String::with_capacity(json.len() + target.len());
    out.push_str(&json[..val_start]);
    out.push('"');
    out.push_str(target);
    out.push('"');
    out.push_str(&json[val_end..]);
    Some(out)
}

/// Minimal JSON scanner that walks a document while tracking byte offsets.
///
/// `serde_json` can parse the file but cannot tell *where* a value sits in
/// the source text, and re-serialising would reorder or reformat the game's
/// file. This scanner only locates spans; it validates just enough structure
/// to stay in sync.
struct JsonScanner<'a> {
    /// The whole JSON text.
    src: &'a str,
    /// Current byte offset in `src`.
    pos: usize,
}

impl<'a> JsonScanner<'a> {
    /// Starts scanning `src` at byte offset `pos`.
    fn new(src: &'a str, pos: usize) -> Self {
        Self { src, pos }
    }

    /// The source as bytes (JSON structure is ASCII, so byte scanning is safe).
    fn bytes(&self) -> &'a [u8] {
        self.src.as_bytes()
    }

    /// Advances past JSON whitespace.
    fn skip_ws(&mut self) {
        let b = self.bytes();
        while self.pos < b.len() && matches!(b[self.pos], b' ' | b'\t' | b'\r' | b'\n') {
            self.pos += 1;
        }
    }

    /// Next significant byte, without consuming it.
    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes().get(self.pos).copied()
    }

    /// Consumes `expected` if it is the next significant byte.
    fn eat(&mut self, expected: u8) -> Option<()> {
        if self.peek() == Some(expected) {
            self.pos += 1;
            Some(())
        } else {
            None
        }
    }

    /// Consumes a string and returns its byte span, quotes included.
    fn parse_string_span(&mut self) -> Option<(usize, usize)> {
        self.skip_ws();
        let b = self.bytes();
        if *b.get(self.pos)? != b'"' {
            return None;
        }
        let start = self.pos;
        self.pos += 1;
        let mut escaped = false;
        while self.pos < b.len() {
            let ch = b[self.pos];
            self.pos += 1;
            // A backslash escapes the next byte, whatever it is (enough to
            // find the closing quote; decoding is left to serde).
            if escaped {
                escaped = false;
            } else if ch == b'\\' {
                escaped = true;
            } else if ch == b'"' {
                return Some((start, self.pos));
            }
        }
        None
    }

    /// Consumes a string and returns its decoded value.
    fn parse_string(&mut self) -> Option<String> {
        let (s, e) = self.parse_string_span()?;
        serde_json::from_str(&self.src[s..e]).ok()
    }

    /// Skips one JSON value of any type. `depth` bounds the recursion so a
    /// corrupt file cannot overflow the stack.
    fn skip_value(&mut self, depth: usize) -> Option<()> {
        if depth > 128 {
            return None;
        }
        match self.peek()? {
            b'"' => {
                self.parse_string_span()?;
                Some(())
            }
            b'{' => {
                self.pos += 1;
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Some(());
                }
                loop {
                    self.parse_string_span()?;
                    self.eat(b':')?;
                    self.skip_value(depth + 1)?;
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b'}' => {
                            self.pos += 1;
                            return Some(());
                        }
                        _ => return None,
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Some(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b']' => {
                            self.pos += 1;
                            return Some(());
                        }
                        _ => return None,
                    }
                }
            }
            // Number, true, false or null: runs until a delimiter.
            _ => {
                let start = self.pos;
                let b = self.bytes();
                while self.pos < b.len()
                    && !matches!(b[self.pos], b' ' | b'\t' | b'\r' | b'\n' | b',' | b'}' | b']')
                {
                    self.pos += 1;
                }
                (self.pos > start).then_some(())
            }
        }
    }

    /// Walks an object, calling `f(key, scanner)` with the scanner positioned
    /// on each value. `f` must consume that value.
    fn visit_object(&mut self, mut f: impl FnMut(&str, &mut Self) -> Option<()>) -> Option<()> {
        self.eat(b'{')?;
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Some(());
        }
        loop {
            let key = self.parse_string()?;
            self.eat(b':')?;
            f(&key, self)?;
            match self.peek()? {
                b',' => self.pos += 1,
                b'}' => {
                    self.pos += 1;
                    return Some(());
                }
                _ => return None,
            }
        }
    }

    /// Walks an array, calling `f(scanner)` with the scanner positioned on
    /// each element. `f` must consume that element.
    fn visit_array(&mut self, mut f: impl FnMut(&mut Self) -> Option<()>) -> Option<()> {
        self.eat(b'[')?;
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Some(());
        }
        loop {
            f(self)?;
            match self.peek()? {
                b',' => self.pos += 1,
                b']' => {
                    self.pos += 1;
                    return Some(());
                }
                _ => return None,
            }
        }
    }
}


/// Location of the value of setting `setting`, section `section`, of
/// `Game.cfg` inside `PersistedSettings.json` (byte span of the JSON string,
/// quotes included).
///
/// The document is shaped as `files[] → { name, sections[] → { name,
/// settings[] → { name, value } } }`. Because `name` may come after the
/// nested array in an object, each level first records where the array
/// starts, then descends only once the name is known to match.
fn find_persisted_span(json: &str, section: &str, setting: &str) -> Option<(usize, usize)> {
    let start_pos = if json.starts_with('\u{feff}') { '\u{feff}'.len_utf8() } else { 0 };
    let mut sc = JsonScanner::new(json, start_pos);
    let mut files_pos = None;

    // Pass 1: find where the top-level `files` array starts.
    sc.visit_object(|key, sc| {
        if key == "files" && sc.peek() == Some(b'[') {
            files_pos = Some(sc.pos);
        }
        sc.skip_value(0)
    })?;

    let mut found = None;
    let mut files_sc = JsonScanner::new(json, files_pos?);
    // Pass 2: among the files, find the one named `Game.cfg`.
    files_sc.visit_array(|sc| {
        if found.is_some() || sc.peek() != Some(b'{') {
            return sc.skip_value(0);
        }
        let mut file_name = None;
        let mut sections_pos = None;
        sc.visit_object(|key, sc| {
            if key == "name" && sc.peek() == Some(b'"') {
                file_name = Some(sc.parse_string()?);
                Some(())
            } else if key == "sections" && sc.peek() == Some(b'[') {
                sections_pos = Some(sc.pos);
                sc.skip_value(0)
            } else {
                sc.skip_value(0)
            }
        })?;

        if file_name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case("Game.cfg")) {
            if let Some(sp) = sections_pos {
                found = find_setting_in_sections(json, sp, section, setting);
            }
        }
        Some(())
    })?;

    found
}

/// Second level of [`find_persisted_span`]: finds the section named `section`
/// in the `sections` array starting at `sections_pos`.
fn find_setting_in_sections(json: &str, sections_pos: usize, section: &str, setting: &str) -> Option<(usize, usize)> {
    let mut found = None;
    let mut sec_sc = JsonScanner::new(json, sections_pos);
    sec_sc.visit_array(|sc| {
        if found.is_some() || sc.peek() != Some(b'{') {
            return sc.skip_value(0);
        }
        let mut sec_name = None;
        let mut settings_pos = None;
        sc.visit_object(|key, sc| {
            if key == "name" && sc.peek() == Some(b'"') {
                sec_name = Some(sc.parse_string()?);
                Some(())
            } else if key == "settings" && sc.peek() == Some(b'[') {
                settings_pos = Some(sc.pos);
                sc.skip_value(0)
            } else {
                sc.skip_value(0)
            }
        })?;

        if sec_name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(section)) {
            if let Some(stp) = settings_pos {
                found = find_setting(json, stp, setting);
            }
        }
        Some(())
    })?;
    found
}

/// Third level of [`find_persisted_span`]: finds the setting named `wanted`
/// in the `settings` array starting at `settings_pos`, and returns the span
/// of its `value` string.
fn find_setting(json: &str, settings_pos: usize, wanted: &str) -> Option<(usize, usize)> {
    let mut found = None;
    let mut set_sc = JsonScanner::new(json, settings_pos);
    set_sc.visit_array(|sc| {
        if found.is_some() || sc.peek() != Some(b'{') {
            return sc.skip_value(0);
        }
        let mut setting_name = None;
        let mut value_span = None;
        sc.visit_object(|key, sc| {
            if key == "name" && sc.peek() == Some(b'"') {
                setting_name = Some(sc.parse_string()?);
                Some(())
            } else if key == "value" && sc.peek() == Some(b'"') {
                value_span = Some(sc.parse_string_span()?);
                Some(())
            } else {
                sc.skip_value(0)
            }
        })?;

        if setting_name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(wanted)) {
            if let Some(span) = value_span {
                found = Some(span);
            }
        }
        Some(())
    })?;
    found
}

/// Outcome of trying to update one config file.
enum FileUpdate {
    /// The file does not exist.
    Missing,
    /// The file already had the wanted value (or lacks the setting).
    Unchanged,
    /// The file was rewritten.
    Updated,
}

/// [`ensure_borderless`] for a given `Config` folder.
fn ensure_borderless_in(dir: &Path) -> Result<bool, String> {
    ensure_in(dir, |text| set_window_mode_cfg(text, 2), |text| set_window_mode_persisted(text, 2))
}

/// Shows the time in front of each chat message (`ShowTimestamps=1`, section
/// `HUD`): the overlay then knows when an enemy spell was called out.
///
/// Same return convention as [`ensure_borderless`].
pub fn ensure_timestamps() -> Result<bool, String> {
    let dir = config_dir().ok_or_else(|| tr("League of Legends config folder not found.").to_string())?;
    ensure_timestamps_in(&dir)
}

/// [`ensure_timestamps`] for a given `Config` folder.
fn ensure_timestamps_in(dir: &Path) -> Result<bool, String> {
    ensure_in(
        dir,
        |text| set_cfg_value(text, "HUD", "ShowTimestamps", "1"),
        |text| set_persisted_value(text, "HUD", "ShowTimestamps", "1"),
    )
}

/// Applies one change to both `game.cfg` and `PersistedSettings.json`.
/// `cfg` and `persisted` each return the new file contents, or `None` when
/// the file needs no change.
fn ensure_in(
    dir: &Path,
    cfg: impl FnOnce(&str) -> Option<String>,
    persisted: impl FnOnce(&str) -> Option<String>,
) -> Result<bool, String> {
    let mut found_any = false;
    let mut changed = false;

    // Nothing is written if either file is read-only: the game must not be
    // left with half-changed settings.
    for p in [dir.join("game.cfg"), dir.join("PersistedSettings.json")] {
        if is_readonly(&p) {
            return Err(readonly_error(&p));
        }
    }

    let cfg_path = dir.join("game.cfg");
    match update_config_file(&cfg_path, cfg)? {
        FileUpdate::Missing => {}
        FileUpdate::Unchanged => found_any = true,
        FileUpdate::Updated => {
            found_any = true;
            changed = true;
        }
    }

    let persisted_path = dir.join("PersistedSettings.json");
    match update_config_file(&persisted_path, persisted)? {
        FileUpdate::Missing => {}
        FileUpdate::Unchanged => found_any = true,
        FileUpdate::Updated => {
            found_any = true;
            changed = true;
        }
    }

    if !found_any {
        return Err(trf("No config file (game.cfg or PersistedSettings.json) found in {dir}.", &[("dir", &dir.display())]));
    }

    Ok(changed)
}

/// Reads `path`, applies `transform`, and writes the result back if it
/// changed. The first modification of a file leaves a `.lookout-backup` copy
/// of the original next to it.
fn update_config_file(
    path: &Path,
    transform: impl FnOnce(&str) -> Option<String>,
) -> Result<FileUpdate, String> {
    let original = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(FileUpdate::Missing),
        Err(e) => {
            return Err(trf("Could not read {path}: {e}", &[("path", &path.display()), ("e", &e)]));
        }
    };

    let Some(updated) = transform(&original) else {
        return Ok(FileUpdate::Unchanged);
    };
    // Read-only: a choice made by the player (often to freeze their
    // settings). Lookout does not work around it.
    if is_readonly(path) {
        return Err(readonly_error(path));
    }

    // `create_new` makes the backup a one-time thing: the very first original
    // is kept, and later fixes never overwrite it.
    let backup_path = append_filename_suffix(path, ".lookout-backup");
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&backup_path) {
        Ok(mut f) => {
            use std::io::Write;
            if let Err(e) = f.write_all(original.as_bytes()) {
                let _ = std::fs::remove_file(&backup_path);
                return Err(trf("Could not write the backup {path}: {e}", &[("path", &backup_path.display()), ("e", &e)]));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => {
            return Err(trf("Could not create the backup {path}: {e}", &[("path", &backup_path.display()), ("e", &e)]));
        }
    }

    write_atomic(path, updated.as_bytes())?;

    Ok(FileUpdate::Updated)
}


/// Whether the file exists and has the read-only attribute.
fn is_readonly(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.permissions().readonly())
}

/// User-facing message explaining why a read-only file was left alone.
fn readonly_error(path: &Path) -> String {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    trf("{name} is read-only: Lookout won't modify it. Change this setting in LoL's options.", &[("name", &name)])
}
/// `path` with `suffix` appended to the file name (keeps the extension:
/// `game.cfg` → `game.cfg.lookout-backup`).
fn append_filename_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

/// Test helper: sets or clears the read-only attribute.
#[cfg(test)]
fn set_readonly(path: &Path, readonly: bool) -> Result<(), String> {
    let mut perms = std::fs::metadata(path)
        .map_err(|e| format!("Could not read the permissions of {}: {e}", path.display()))?
        .permissions();
    perms.set_readonly(readonly);
    std::fs::set_permissions(path, perms).map_err(|e| {
        let action = if readonly { "set" } else { "clear" };
        format!("Could not {action} the read-only flag on {}: {e}", path.display())
    })
}

/// Replaces `path` with `data` atomically: write a temporary file next to it,
/// flush it to disk, then rename over the target. A crash mid-way can never
/// leave the game with a truncated config.
fn write_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    // Unique temp name per process and per call.
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let suffix = format!(".lookout-tmp-{}-{seq}", std::process::id());
    let tmp_path = append_filename_suffix(path, &suffix);

    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        f.write_all(data)?;
        f.sync_all()?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(trf("Could not write the temporary file {path}: {e}", &[("path", &tmp_path.display()), ("e", &e)]));
    }

    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(trf("Could not replace {path}: {e}", &[("path", &path.display()), ("e", &e)]));
    }

    Ok(())
}

/// Extracts the value of the first key named exactly `locale` in a YAML text
/// (not `locales`, which is the list of installed languages).
fn parse_locale(yaml: &str) -> Option<String> {
    for raw in yaml.trim_start_matches('\u{feff}').lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, rest)) = trimmed.split_once(':') else {
            continue;
        };
        if key.trim() != "locale" {
            continue;
        }
        let val = rest.trim();
        // Quoted value, or bare value up to a trailing comment.
        let extracted = if let Some(inner) = val.strip_prefix('"') {
            inner.split_once('"')?.0
        } else if let Some(inner) = val.strip_prefix('\'') {
            inner.split_once('\'')?.0
        } else {
            val.split('#').next().unwrap_or("").trim()
        };
        if !extracted.is_empty() {
            return Some(extracted.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The install path is read from the Riot client metadata. The French
    /// folder name ("Jeux") and the "autre" key are fixture data.
    #[test]
    fn parses_riot_install_path() {
        let yaml = "product_install_full_path: \"D:/Jeux/League of Legends\"\nproduct_install_root: \"D:/Jeux/\"\n";
        assert_eq!(parse_install_path(yaml), Some(PathBuf::from(r"D:\Jeux\League of Legends")));
        assert_eq!(parse_install_path("autre: 1\n"), None);
    }

    /// Only `Game.cfg` → `HUD` is read; same-named keys elsewhere are ignored.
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

    /// Same from the INI file, with CRLF line endings as the game writes them.
    #[test]
    fn parses_game_cfg_ini() {
        let ini = "[General]\r\nMinimapScale=0.5000\r\n\r\n[HUD]\r\nMinimapScale=2.3400\r\nFlipMiniMap=1\r\nGlobalScale=0.5000\r\n[Performance]\r\nFlipMiniMap=0\r\n";
        let hud = parse_game_cfg(ini).unwrap();
        assert!((hud.minimap_scale - 2.34).abs() < 1e-6);
        assert!(hud.flip);
        assert!((hud.global_scale - 0.5).abs() < 1e-6);
    }

    /// Without `MinimapScale` there is nothing usable.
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

    /// Optional keys fall back to the game's defaults.
    #[test]
    fn defaults_flip_and_global_scale_when_absent() {
        let ini = "[HUD]\r\nMinimapScale=1.5000\r\n";
        let hud = parse_game_cfg(ini).unwrap();
        assert!((hud.minimap_scale - 1.5).abs() < 1e-6);
        assert!(!hud.flip);
        assert_eq!(hud.global_scale, 0.0);
    }

    /// `<root>\Game\<exe>` → `<root>\Config`.
    #[test]
    fn derives_config_dir_from_exe_path() {
        let exe = Path::new(r"D:\Riot Games\League of Legends\Game\League of Legends.exe");
        assert_eq!(
            config_dir_from_exe(exe),
            Some(PathBuf::from(r"D:\Riot Games\League of Legends\Config"))
        );
    }

    /// The value is replaced in `[General]` only, line endings untouched, and
    /// a second call reports no change.
    #[test]
    fn set_window_mode_cfg_crlf_and_lf() {
        let crlf = "[General]\r\nWidth=1920\r\nWindowMode=0\r\nHeight=1080\r\n\r\n[Performance]\r\nWindowMode=0\r\n";
        let expected_crlf = "[General]\r\nWidth=1920\r\nWindowMode=2\r\nHeight=1080\r\n\r\n[Performance]\r\nWindowMode=0\r\n";
        assert_eq!(set_window_mode_cfg(crlf, 2).as_deref(), Some(expected_crlf));
        assert_eq!(set_window_mode_cfg(expected_crlf, 2), None);

        let lf = "[General]\nWidth=1920\nWindowMode=0\nHeight=1080\n\n[Performance]\nWindowMode=0\n";
        let expected_lf = "[General]\nWidth=1920\nWindowMode=2\nHeight=1080\n\n[Performance]\nWindowMode=0\n";
        assert_eq!(set_window_mode_cfg(lf, 2).as_deref(), Some(expected_lf));
        assert_eq!(set_window_mode_cfg(expected_lf, 2), None);
    }

    /// A missing key is appended at the end of `[General]`, wherever that
    /// section is, even when the file has no final newline.
    #[test]
    fn set_window_mode_cfg_inserts_in_general_only() {
        let crlf = "[General]\r\nWidth=1920\r\nHeight=1080\r\n\r\n[Other]\r\nWindowMode=0\r\n";
        let expected_crlf =
            "[General]\r\nWidth=1920\r\nHeight=1080\r\nWindowMode=2\r\n\r\n[Other]\r\nWindowMode=0\r\n";
        assert_eq!(set_window_mode_cfg(crlf, 2).as_deref(), Some(expected_crlf));

        let lf_no_trailing_eol = "[Other]\nWindowMode=0\n\n[General]\nWidth=1920";
        let expected_lf = "[Other]\nWindowMode=0\n\n[General]\nWidth=1920\nWindowMode=2";
        assert_eq!(set_window_mode_cfg(lf_no_trailing_eol, 2).as_deref(), Some(expected_lf));
    }

    /// Only the `Game.cfg` → `General` → `WindowMode` value changes; the rest
    /// of the JSON, formatting included, is byte-identical.
    #[test]
    fn set_window_mode_persisted_targeted_replacement() {
        let json = concat!(
            "{\r\n",
            "    \"files\": [\r\n",
            "        {\r\n",
            "            \"name\": \"Input.ini\",\r\n",
            "            \"sections\": [\r\n",
            "                {\r\n",
            "                    \"name\": \"General\",\r\n",
            "                    \"settings\": [\r\n",
            "                        {\r\n",
            "                            \"name\": \"WindowMode\",\r\n",
            "                            \"value\": \"0\"\r\n",
            "                        }\r\n",
            "                    ]\r\n",
            "                }\r\n",
            "            ]\r\n",
            "        },\r\n",
            "        {\r\n",
            "            \"name\": \"Game.cfg\",\r\n",
            "            \"sections\": [\r\n",
            "                {\r\n",
            "                    \"name\": \"General\",\r\n",
            "                    \"settings\": [\r\n",
            "                        {\r\n",
            "                            \"name\": \"EnableAudio\",\r\n",
            "                            \"value\": \"1\"\r\n",
            "                        },\r\n",
            "                        {\r\n",
            "                            \"name\": \"WindowMode\",\r\n",
            "                            \"value\": \"0\"\r\n",
            "                        }\r\n",
            "                    ]\r\n",
            "                },\r\n",
            "                {\r\n",
            "                    \"name\": \"HUD\",\r\n",
            "                    \"settings\": [\r\n",
            "                        {\r\n",
            "                            \"name\": \"WindowMode\",\r\n",
            "                            \"value\": \"0\"\r\n",
            "                        },\r\n",
            "                        {\r\n",
            "                            \"name\": \"MinimapScale\",\r\n",
            "                            \"value\": \"2.3400\"\r\n",
            "                        }\r\n",
            "                    ]\r\n",
            "                }\r\n",
            "            ]\r\n",
            "        }\r\n",
            "    ]\r\n",
            "}\r\n",
        );

        let expected = json.replacen(
            "\"EnableAudio\",\r\n                            \"value\": \"1\"\r\n                        },\r\n                        {\r\n                            \"name\": \"WindowMode\",\r\n                            \"value\": \"0\"",
            "\"EnableAudio\",\r\n                            \"value\": \"1\"\r\n                        },\r\n                        {\r\n                            \"name\": \"WindowMode\",\r\n                            \"value\": \"2\"",
            1,
        );
        assert_ne!(json, expected);
        assert_eq!(set_window_mode_persisted(json, 2).as_deref(), Some(expected.as_str()));
        assert_eq!(set_window_mode_persisted(&expected, 2), None);

        let absent = r#"{
    "files": [
        {
            "name": "Game.cfg",
            "sections": [
                {
                    "name": "General",
                    "settings": [
                        {
                            "name": "EnableAudio",
                            "value": "1"
                        }
                    ]
                }
            ]
        }
    ]
}"#;
        assert_eq!(set_window_mode_persisted(absent, 2), None);
    }

    /// End-to-end on a temp folder: read-only refusal, backups, idempotence.
    #[test]
    fn ensure_borderless_refuses_readonly_files() {
        use std::time::{SystemTime, UNIX_EPOCH};

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "lookout-borderless-test-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let cfg_orig = "[General]\r\nWidth=1920\r\nWindowMode=0\r\nHeight=1080\r\n";
        let persisted_orig = concat!(
            "{\r\n",
            "    \"files\": [\r\n",
            "        {\r\n",
            "            \"name\": \"Game.cfg\",\r\n",
            "            \"sections\": [\r\n",
            "                {\r\n",
            "                    \"name\": \"General\",\r\n",
            "                    \"settings\": [\r\n",
            "                        {\r\n",
            "                            \"name\": \"WindowMode\",\r\n",
            "                            \"value\": \"0\"\r\n",
            "                        }\r\n",
            "                    ]\r\n",
            "                }\r\n",
            "            ]\r\n",
            "        }\r\n",
            "    ]\r\n",
            "}\r\n",
        );

        let cfg_path = dir.join("game.cfg");
        let persisted_path = dir.join("PersistedSettings.json");
        std::fs::write(&cfg_path, cfg_orig).unwrap();
        std::fs::write(&persisted_path, persisted_orig).unwrap();
        let cfg_backup = dir.join("game.cfg.lookout-backup");
        let persisted_backup = dir.join("PersistedSettings.json.lookout-backup");

        // Only one file is read-only: nothing is modified, nothing backed up.
        set_readonly(&persisted_path, true).unwrap();
        let err = ensure_borderless_in(&dir).unwrap_err();
        assert!(err.contains("read-only"), "{err}");
        assert!(std::fs::metadata(&persisted_path).unwrap().permissions().readonly());
        assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), cfg_orig);
        assert_eq!(std::fs::read_to_string(&persisted_path).unwrap(), persisted_orig);
        assert!(!cfg_backup.exists() && !persisted_backup.exists());
        assert_eq!(status_in(&dir), Some(LolCfgStatus { borderless: false, timestamps: false }));

        // Writable files: both switch to borderless, with backups.
        set_readonly(&persisted_path, false).unwrap();
        assert_eq!(ensure_borderless_in(&dir), Ok(true));
        assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), "[General]\r\nWidth=1920\r\nWindowMode=2\r\nHeight=1080\r\n");
        assert!(std::fs::read_to_string(&persisted_path).unwrap().contains("\"value\": \"2\""));
        assert_eq!(std::fs::read_to_string(&cfg_backup).unwrap(), cfg_orig);
        assert_eq!(std::fs::read_to_string(&persisted_backup).unwrap(), persisted_orig);
        assert_eq!(status_in(&dir).map(|s| s.borderless), Some(true));

        // Already borderless: nothing to do.
        assert_eq!(ensure_borderless_in(&dir), Ok(false));

        // Switched back to mode 1: the initial backup is not overwritten.
        std::fs::write(&cfg_path, "[General]\r\nWidth=1920\r\nWindowMode=1\r\nHeight=1080\r\n").unwrap();
        assert_eq!(ensure_borderless_in(&dir), Ok(true));
        assert_eq!(std::fs::read_to_string(&cfg_backup).unwrap(), cfg_orig);

        // Cleanup.
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// End-to-end for chat timestamps on a temp folder.
    #[test]
    fn ensure_timestamps_in_temp_dir() {
        let dir = std::env::temp_dir().join(format!("lookout-timestamps-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("game.cfg");
        let persisted_path = dir.join("PersistedSettings.json");
        std::fs::write(&cfg_path, "[General]\r\nWindowMode=2\r\n\r\n[HUD]\r\nShowTimestamps=0\r\nChatScale=100\r\n").unwrap();
        let persisted = r#"{"files":[{"name":"Game.cfg","sections":[
            {"name":"General","settings":[{"name":"ShowTimestamps","value":"0"}]},
            {"name":"HUD","settings":[{"name":"ChatScale","value":"100"},{"name":"ShowTimestamps","value":"0"}]}]}]}"#;
        std::fs::write(&persisted_path, persisted).unwrap();
        // General section: same setting name, ignored; WindowMode is absent
        // from the JSON and read from game.cfg.
        assert_eq!(status_in(&dir), Some(LolCfgStatus { borderless: true, timestamps: false }));

        assert_eq!(ensure_timestamps_in(&dir), Ok(true));
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            "[General]\r\nWindowMode=2\r\n\r\n[HUD]\r\nShowTimestamps=1\r\nChatScale=100\r\n"
        );
        // Only the setting of the HUD section changes.
        let after = std::fs::read_to_string(&persisted_path).unwrap();
        assert_eq!(after, persisted.replacen(r#""ShowTimestamps","value":"0"}]}]"#, r#""ShowTimestamps","value":"1"}]}]"#, 1));
        assert_eq!(ensure_timestamps_in(&dir), Ok(false));
        assert_eq!(status_in(&dir).map(|s| s.timestamps), Some(true));
        // Key absent from game.cfg: added to [HUD].
        assert_eq!(set_cfg_value("[HUD]\nChatScale=100\n", "HUD", "ShowTimestamps", "1").as_deref(), Some("[HUD]\nChatScale=100\nShowTimestamps=1\n"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `locale` is found whether it comes before or after `locales`.
    #[test]
    fn parses_locale_from_yaml() {
        let yaml = "\
install:
    globals:
        locale: \"zh_MY\"
        locales:
        - \"en_US\"
        - \"zh_MY\"
";
        assert_eq!(parse_locale(yaml).as_deref(), Some("zh_MY"));

        let locales_first = "\
install:
    globals:
        locales:
        - \"en_US\"
        locale: \"fr_FR\"
";
        assert_eq!(parse_locale(locales_first).as_deref(), Some("fr_FR"));
        assert_eq!(parse_locale("install:\n    locales:\n    - \"en_US\"\n"), None);
    }

    /// Manual test against the real install.
    #[test]
    #[ignore]
    fn reads_real_config() {
        let hud = read();
        println!("{hud:?}");
        assert!(hud.is_some(), "LoL config not found");
    }

    /// Manual test: really switches the installed game to borderless.
    #[test]
    #[ignore]
    fn makes_real_game_borderless() {
        let res = ensure_borderless();
        println!("{res:?}");
        assert!(res.is_ok(), "ensure_borderless failed: {res:?}");
    }
}
