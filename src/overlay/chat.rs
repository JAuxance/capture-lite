//! Lecture du chat de LoL à l'écran (OCR intégré à Windows) pour suivre les
//! sorts ennemis signalés par les alliés, et état des réglages du jeu utiles à
//! l'overlay (fenêtré sans bordure, heure dans le chat).
//! Rien n'est lu dans la mémoire du jeu, rien n'est tapé à sa place, et rien
//! n'est modifié (config du jeu, langues de Windows) sans un clic de
//! l'utilisateur dans les réglages.

use super::CHAT_LINES;
use crate::chat_ocr;
use crate::recorder::Shared;
use std::hash::{Hash, Hasher};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Langue de lecture du chat, pour l'app.
#[derive(Clone, Debug, PartialEq)]
pub struct OcrLang {
    /// Langue voulue (« zh-Hans-CN »…), d'après la langue du client LoL.
    pub wanted: String,
    /// Langue OCR installée qui convient, `None` s'il faut l'installer.
    pub usable: Option<String>,
    /// Capacité Windows à installer sinon.
    pub capability: String,
}

static LANG: Mutex<Option<OcrLang>> = Mutex::new(None);

/// Dernière langue détectée (`None` tant que rien n'a été vérifié).
pub fn lang() -> Option<OcrLang> {
    LANG.lock().ok().and_then(|l| l.clone())
}

/// Revérifie la langue (après une installation).
pub fn refresh_lang() -> OcrLang {
    let l = detect_lang();
    if let Ok(mut g) = LANG.lock() {
        *g = Some(l.clone());
    }
    l
}

static CFG: Mutex<Option<crate::lol_config::LolCfgStatus>> = Mutex::new(None);
static FIX: Mutex<Option<(String, Instant)>> = Mutex::new(None);

/// Dernier état connu de la config du jeu (`None` : pas encore lu ou introuvable).
/// Relu par le thread du chat toutes les ~5 s hors partie : jamais à chaque image.
pub fn cfg_status() -> Option<crate::lol_config::LolCfgStatus> {
    CFG.lock().ok().and_then(|c| *c)
}

/// Relit tout de suite la config du jeu (après un clic « Corriger »).
pub fn refresh_cfg_status() {
    let s = crate::lol_config::status();
    if let Ok(mut c) = CFG.lock() {
        *c = s;
    }
}

/// Résultat du dernier « Corriger » des réglages, pendant 10 s.
pub fn fix_result() -> Option<String> {
    FIX.lock().ok().and_then(|f| f.clone()).filter(|(_, at)| at.elapsed() < Duration::from_secs(10)).map(|(m, _)| m)
}

/// Corrige un réglage du jeu à la demande de l'utilisateur (jamais tout seul),
/// puis relit l'état.
pub fn fix(apply: fn() -> Result<bool, String>) {
    let msg = match apply() {
        Ok(_) => "Réglage corrigé".to_string(),
        Err(e) => e,
    };
    if let Ok(mut f) = FIX.lock() {
        *f = Some((msg, Instant::now()));
    }
    refresh_cfg_status();
}

fn detect_lang() -> OcrLang {
    let locale = crate::lol_config::game_locale().unwrap_or_default();
    let (tag, cap) = chat_ocr::ocr_language_for(&locale);
    let usable = pick_language(&chat_ocr::available_languages(), tag);
    OcrLang { wanted: tag.to_string(), usable, capability: cap.to_string() }
}

/// Langue installée correspondant à `wanted` : même langue et même écriture
/// (« zh-Hans-CN » accepte « zh-Hans » ou « zh-CN », pas « zh-Hant-TW »).
pub fn pick_language(available: &[String], wanted: &str) -> Option<String> {
    if let Some(a) = available.iter().find(|a| a.eq_ignore_ascii_case(wanted)) {
        return Some(a.clone());
    }
    let parts = |t: &str| {
        let t = t.to_ascii_lowercase();
        let mut it = t.split('-');
        let lang = it.next().unwrap_or("").to_string();
        let rest: Vec<String> = it.map(str::to_string).collect();
        let script = rest.iter().find(|p| p.len() == 4).cloned();
        let region = rest.iter().find(|p| p.len() == 2).cloned();
        (lang, script, region)
    };
    // Écriture déduite de la région pour le chinois.
    let script_of = |(l, s, r): (String, Option<String>, Option<String>)| {
        let s = s.or_else(|| match (l.as_str(), r.as_deref()) {
            ("zh", Some("tw" | "hk" | "mo")) => Some("hant".into()),
            ("zh", Some(_)) => Some("hans".into()),
            _ => None,
        });
        (l, s)
    };
    let (wl, ws) = script_of(parts(wanted));
    available
        .iter()
        .find(|a| {
            let (al, as_) = script_of(parts(a));
            al == wl && (ws.is_none() || as_.is_none() || as_ == ws)
        })
        .cloned()
}

/// Thread : lit le chat pendant les parties ; entre deux, relit seulement
/// l'état de la config du jeu et la langue de lecture.
pub fn spawn(shared: Shared) {
    let _ = std::thread::Builder::new().name("lookout-chat".into()).spawn(move || run(shared));
}

/// Journal de diagnostic du chat (`chat.log`, à côté de `overlay.log`) :
/// chaque message lu et ce que l'overlay en a compris.
pub fn log(line: &str) {
    use std::io::Write;
    let path = crate::paths::get().capture_log.with_file_name("chat.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 512 * 1024) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} {line}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
    }
}

/// Image de la zone lue (`chat-zone.png`), pour vérifier qu'elle couvre le chat.
fn save_zone(img: &chat_ocr::Bgra) {
    let mut rgba = img.px.clone();
    for p in rgba.chunks_exact_mut(4) {
        p.swap(0, 2);
        p[3] = 255;
    }
    let path = crate::paths::get().capture_log.with_file_name("chat-zone.png");
    if let Some(im) = image::RgbaImage::from_raw(img.w, img.h, rgba) {
        let _ = im.save(path);
    }
}

fn run(shared: Shared) {
    let mut read_chat = false;
    let mut overlay = false;
    let mut game_lang: Option<OcrLang> = None;
    let mut lang_checked_at = Instant::now();
    let mut cfg_checked_at: Option<Instant> = None;
    let mut last_hash = 0u64;
    let mut last_error = String::new();
    let mut zone_saved = false;
    let started = Instant::now();
    loop {
        if let Ok(r) = shared.try_lock() {
            let s = &r.settings;
            overlay = s.overlay_enabled;
            read_chat = s.overlay_enabled && s.overlay_flash && s.overlay_chat;
        }
        let live = crate::lol::live().is_some();
        if !live {
            game_lang = None;
            last_hash = 0;
            zone_saved = false;
            // Réglages du jeu (sans bordure, heure du chat) : seulement lus,
            // pour les avertissements des réglages. Rien n'est écrit ici.
            if overlay && cfg_checked_at.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
                cfg_checked_at = Some(Instant::now());
                refresh_cfg_status();
            }
            // Langue de lecture : vérifiée toutes les 30 s hors partie. Si elle
            // manque, les réglages proposent de l'installer (jamais tout seul).
            if read_chat && started.elapsed() > Duration::from_secs(20) && lang_checked_at.elapsed() > Duration::from_secs(30) {
                lang_checked_at = Instant::now();
                refresh_lang();
            }
            std::thread::sleep(Duration::from_secs(2));
            continue;
        }

        let area = super::win::CHAT_AREA.lock().ok().and_then(|a| *a);
        let Some(area) = area.filter(|_| read_chat) else {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        };
        // Langue : une fois par partie, puis toutes les 30 s si elle manque
        // (installée pendant la partie).
        let stale = game_lang.as_ref().is_some_and(|l| l.usable.is_none()) && lang_checked_at.elapsed() > Duration::from_secs(30);
        if game_lang.is_none() || stale {
            let l = refresh_lang();
            lang_checked_at = Instant::now();
            if game_lang.as_ref() != Some(&l) {
                match &l.usable {
                    Some(t) => super::win::log(&format!("chat : lecture en {t}")),
                    None => super::win::log(&format!("chat : langue {} absente de Windows, lecture coupée", l.wanted)),
                }
            }
            game_lang = Some(l);
        }
        let Some(tag) = game_lang.as_ref().and_then(|l| l.usable.clone()) else {
            std::thread::sleep(Duration::from_secs(1));
            continue;
        };

        let started = Instant::now();
        if let Some(img) = chat_ocr::capture(area.x, area.y, area.w, area.h) {
            if !zone_saved {
                zone_saved = true;
                save_zone(&img);
                log(&format!("zone lue {area:?} (chat-zone.png), langue {tag}"));
            }
            let mut h = std::collections::hash_map::DefaultHasher::new();
            img.px.hash(&mut h);
            let hash = h.finish();
            if hash != last_hash {
                last_hash = hash;
                match chat_ocr::recognize(&chat_ocr::upscale(&img, 2), &tag) {
                    Ok(lines) => {
                        last_error.clear();
                        // État complet du chat : l'overlay compare avec le
                        // précédent pour ne traiter que les nouveaux messages.
                        if let Ok(mut c) = CHAT_LINES.lock() {
                            *c = Some(super::timers::join_wrapped(&lines));
                        }
                    }
                    Err(e) if e != last_error => {
                        super::win::log(&format!("chat : OCR en erreur ({e})"));
                        last_error = e;
                    }
                    Err(_) => {}
                }
            }
        }
        // ~0,6 s entre deux lectures, quel que soit le temps d'OCR.
        std::thread::sleep(Duration::from_millis(600).saturating_sub(started.elapsed()).max(Duration::from_millis(150)));
    }
}

#[cfg(test)]
mod tests {
    use super::pick_language;

    fn v(t: &[&str]) -> Vec<String> {
        t.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn picks_matching_ocr_language() {
        assert_eq!(pick_language(&v(&["en-US", "zh-Hans-CN"]), "zh-Hans-CN").as_deref(), Some("zh-Hans-CN"));
        assert_eq!(pick_language(&v(&["en-US", "zh-CN"]), "zh-Hans-CN").as_deref(), Some("zh-CN"));
        assert_eq!(pick_language(&v(&["en-US", "zh-Hans"]), "zh-Hans-CN").as_deref(), Some("zh-Hans"));
        assert_eq!(pick_language(&v(&["en-US", "zh-Hant-TW"]), "zh-Hans-CN"), None);
        assert_eq!(pick_language(&v(&["en-GB"]), "en-US").as_deref(), Some("en-GB"));
        assert_eq!(pick_language(&v(&["fr-FR"]), "en-US"), None);
    }
}
