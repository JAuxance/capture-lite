//! Interface translations.
//!
//! English is the source language: every interface string is written in
//! English in the code and goes through `tr` (or `trf` when it has
//! placeholders). The French text comes from `locales/fr.json`, keyed by the
//! English string; a missing key falls back to English, so an untranslated
//! string never shows up empty.
//!
//! When one English word needs two French translations, the key carries a
//! context after `||`: `tr("Bot||game mode")` shows "Bot" in English and
//! has its own French entry.
//!
//! What is not translated: names (League of Legends, Riot ID, OP.GG,
//! FFmpeg...), values stored or compared, text sent to the League client or
//! to other players, logs.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt::Display;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

/// Interface language setting.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug, Default)]
pub enum Language {
    /// Follow the Windows display language (French if it is French,
    /// English otherwise).
    #[default]
    System,
    English,
    French,
}

/// Whether French is the active language. Global because `tr` is called from
/// everywhere; only written by `set`.
static FRENCH: AtomicBool = AtomicBool::new(false);

/// Sets the active language. Call at start-up and when the setting changes;
/// the next frame is drawn in the new language.
pub fn set(lang: Language) {
    let fr = match lang {
        Language::French => true,
        Language::English => false,
        Language::System => system_is_french(),
    };
    FRENCH.store(fr, Ordering::Relaxed);
}

/// True when the interface is in French.
pub fn is_french() -> bool {
    FRENCH.load(Ordering::Relaxed)
}

/// Is the Windows locale French? Read from `HKCU\Control Panel\International\LocaleName`
/// (`fr-FR`, `fr-BE`, `fr-CA`...). False when it cannot be read.
fn system_is_french() -> bool {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
        let key: Vec<u16> = "Control Panel\\International\0".encode_utf16().collect();
        let val: Vec<u16> = "LocaleName\0".encode_utf16().collect();
        let mut buf = [0u16; 32];
        let mut size = (buf.len() * 2) as u32;
        let r = RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            val.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr() as *mut core::ffi::c_void,
            &mut size,
        );
        if r == 0 {
            let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            return String::from_utf16_lossy(&buf[..n]).to_lowercase().starts_with("fr");
        }
    }
    false
}

/// French table, parsed once from the embedded `locales/fr.json`.
fn french() -> &'static HashMap<String, String> {
    static FR: OnceLock<HashMap<String, String>> = OnceLock::new();
    FR.get_or_init(|| serde_json::from_str(include_str!("../locales/fr.json")).expect("locales/fr.json is not valid JSON"))
}

/// Marks a string of a constant table (labels of tabs, pages, options...) for
/// translation: returns it unchanged. The code that draws it passes it to
/// `tr`; the mark lets the coverage test find it.
pub const fn trk(s: &'static str) -> &'static str {
    s
}

/// Translation of an interface string (written in English in the code).
pub fn tr(s: &str) -> &str {
    if is_french() {
        if let Some(fr) = french().get(s) {
            return fr;
        }
    }
    // English, or no translation: drop the `||context` part of the key.
    s.split_once("||").map_or(s, |(text, _)| text)
}

/// Translation of a string with named placeholders: `trf("Update {version}",
/// &[("version", &v)])`. The translation keeps the same `{name}` placeholders,
/// in whatever order the language needs.
pub fn trf(s: &str, args: &[(&str, &dyn Display)]) -> String {
    let mut out = tr(s).to_string();
    for (k, v) in args {
        out = out.replace(&format!("{{{k}}}"), &v.to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every literal passed to `tr`/`trf`/`trk` in the sources has a French entry,
    /// every entry keeps the placeholders of its key, and no entry is unused.
    #[test]
    fn french_covers_every_string() {
        let mut keys = std::collections::BTreeSet::new();
        let mut stack = vec![std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/src"))];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") && !p.ends_with("i18n.rs") {
                    let src = std::fs::read_to_string(&p).unwrap();
                    keys.extend(literals(&src));
                }
            }
        }
        let fr = french();
        let missing: Vec<_> = keys.iter().filter(|k| !fr.contains_key(*k)).collect();
        assert!(missing.is_empty(), "missing French for: {missing:#?}");
        for (k, v) in fr {
            for ph in placeholders(k) {
                assert!(v.contains(&ph), "French for {k:?} lost {ph}");
            }
        }
        let unused: Vec<_> = fr.keys().filter(|k| !keys.contains(*k)).collect();
        assert!(unused.is_empty(), "unused French entries: {unused:#?}");
    }

    /// String literals that directly follow `tr(`, `trf(` or `trk(`.
    fn literals(src: &str) -> Vec<String> {
        let mut out = Vec::new();
        for pat in ["tr(", "trf(", "trk("] {
            let mut rest = src;
            while let Some(i) = rest.find(pat) {
                // Skip identifiers that merely end in `tr` (e.g. `attr(`).
                let before = rest[..i].chars().last();
                rest = &rest[i + pat.len()..];
                if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                    continue;
                }
                // The literal may start on the next line (rustfmt).
                let trimmed = rest.trim_start();
                if !trimmed.starts_with('"') {
                    continue;
                }
                rest = &trimmed[1..];
                let mut s = String::new();
                let mut chars = rest.chars();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.next() {
                            Some('n') => s.push('\n'),
                            Some('t') => s.push('\t'),
                            Some(o) => s.push(o),
                            None => {}
                        },
                        c => s.push(c),
                    }
                }
                out.push(s);
            }
        }
        out
    }

    /// `{name}` placeholders of a key.
    fn placeholders(s: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut rest = s;
        while let Some(i) = rest.find('{') {
            match rest[i..].find('}') {
                Some(j) => {
                    out.push(rest[i..i + j + 1].to_string());
                    rest = &rest[i + j + 1..];
                }
                None => break,
            }
        }
        out
    }

    #[test]
    fn placeholders_are_filled() {
        // English is the default in tests: the key itself is the text.
        assert_eq!(trf("{n} games, {w} wins", &[("n", &3), ("w", &"two")]), "3 games, two wins");
        assert_eq!(tr("Bot||game mode"), "Bot");
    }
}
