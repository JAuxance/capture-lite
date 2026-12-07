//! Mises à jour depuis les GitHub Releases du dépôt.
//!
//! 1. `check` lit la dernière release publiée et compare son numéro à la version
//!    de l'app.
//! 2. `download` télécharge l'installeur (`CaptureLite-Setup.exe`) et vérifie son
//!    empreinte SHA-256 publiée dans la même release (`…exe.sha256`), elle-même
//!    signée avec la clé de publication (`…exe.sig`, voir `signing.rs`).
//! 3. Hors partie et hors enregistrement, l'app finalise la capture, lance
//!    l'installeur en mode `--update` puis se ferme. L'installeur affiche une
//!    petite fenêtre « Mise à jour de Lookout » et relance l'app à la fin.
//!    Si la fenêtre de l'app est à l'écran, un compte à rebours prévient avant
//!    (« Plus tard » repousse de 2 h).
//!
//! Seuls les fichiers servis par les releases de ce dépôt sont acceptés.

use eframe::egui;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const REPO: &str = "JAuxance/capture-lite";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const SETUP_ASSET: &str = "CaptureLite-Setup.exe";
/// Vérification automatique : au démarrage puis toutes les 6 h.
const RECHECK: Duration = Duration::from_secs(6 * 3600);
const STARTUP_DELAY: Duration = Duration::from_secs(8);

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub notes: String,
    pub page: String,
    setup_url: String,
    sha_url: String,
    sig_url: String,
    /// Empreinte vérifiée au téléchargement, recontrôlée au lancement.
    sha: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    /// Téléchargement en cours (0..1).
    Downloading(Release, f32),
    /// Installeur téléchargé et vérifié, prêt à être lancé.
    Ready(Release, PathBuf),
    Failed(String),
}

pub type Handle = Arc<Mutex<State>>;

pub fn new_handle() -> Handle {
    Arc::new(Mutex::new(State::Idle))
}

fn set(h: &Handle, s: State, ctx: &egui::Context) {
    *h.lock().unwrap() = s;
    ctx.request_repaint();
}

fn agent(timeout: Duration) -> Result<ureq::Agent, String> {
    let tls = native_tls::TlsConnector::new().map_err(|e| e.to_string())?;
    Ok(ureq::AgentBuilder::new()
        .tls_connector(Arc::new(tls))
        .timeout_connect(Duration::from_secs(10))
        .timeout(timeout)
        .user_agent(&format!("capture-lite/{VERSION}"))
        .build())
}

/// « v1.2.3 » ou « 1.2.3 » → (1, 2, 3). Un suffixe (« -beta ») est ignoré.
fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let v = v.trim().trim_start_matches(['v', 'V']);
    let core = v.split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u64>());
    let major = it.next()?.ok()?;
    let minor = it.next().unwrap_or(Ok(0)).ok()?;
    let patch = it.next().unwrap_or(Ok(0)).ok()?;
    Some((major, minor, patch))
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

fn trusted(url: &str) -> bool {
    url.starts_with(&format!("https://github.com/{REPO}/releases/download/"))
}

/// Dernière release publiée, si elle est plus récente que l'app.
pub fn check() -> Result<Option<Release>, String> {
    check_against(VERSION)
}

fn check_against(current: &str) -> Result<Option<Release>, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let resp = agent(Duration::from_secs(15))?
        .get(&url)
        .set("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(404, _) => "aucune version publiée".to_string(),
            ureq::Error::Status(403, _) => "GitHub limite les requêtes, réessaie plus tard".to_string(),
            e => format!("GitHub injoignable : {e}"),
        })?;
    let json: serde_json::Value = resp.into_json().map_err(|e| format!("Réponse de GitHub illisible : {e}"))?;
    let tag = json["tag_name"].as_str().ok_or("Release sans numéro de version")?;
    if json["draft"].as_bool() == Some(true) || json["prerelease"].as_bool() == Some(true) || !is_newer(tag, current) {
        return Ok(None);
    }
    let asset = |name: &str| -> Option<String> {
        json["assets"]
            .as_array()?
            .iter()
            .find(|a| a["name"].as_str() == Some(name))?["browser_download_url"]
            .as_str()
            .filter(|u| trusted(u))
            .map(String::from)
    };
    let setup_url = asset(SETUP_ASSET).ok_or("La release ne contient pas l'installeur")?;
    let sha_url = asset(&format!("{SETUP_ASSET}.sha256")).ok_or("La release ne contient pas l'empreinte SHA-256")?;
    let sig_url = asset(&format!("{SETUP_ASSET}.sig")).ok_or("La release n'est pas signée")?;
    Ok(Some(Release {
        version: tag.trim_start_matches(['v', 'V']).to_string(),
        notes: json["body"].as_str().unwrap_or_default().trim().to_string(),
        page: json["html_url"].as_str().unwrap_or_default().to_string(),
        setup_url,
        sha_url,
        sig_url,
        sha: String::new(),
    }))
}

/// Premier mot hexadécimal de 64 caractères (format `sha256sum` ou valeur seule).
fn parse_sha(text: &str) -> Option<String> {
    text.split_whitespace()
        .next()
        .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()))
        .map(|s| s.to_ascii_lowercase())
}

fn download_dir() -> PathBuf {
    crate::paths::migrate_dir(&dirs::data_local_dir().unwrap_or_else(std::env::temp_dir)).join("update")
}

/// Télécharge et vérifie l'installeur. `progress` reçoit 0..1. Renvoie le
/// chemin et l'empreinte SHA-256 attendue.
pub fn download(rel: &Release, mut progress: impl FnMut(f32)) -> Result<(PathBuf, String), String> {
    let a = agent(Duration::from_secs(600))?;
    let expected = a
        .get(&rel.sha_url)
        .call()
        .map_err(|e| format!("Empreinte introuvable : {e}"))?
        .into_string()
        .map_err(|e| e.to_string())
        .and_then(|t| parse_sha(&t).ok_or_else(|| "Empreinte SHA-256 invalide".to_string()))?;
    let sig = a
        .get(&rel.sig_url)
        .call()
        .map_err(|e| format!("Signature introuvable : {e}"))?
        .into_string()
        .map_err(|e| e.to_string())?;
    // Vérifiée avant de télécharger quoi que ce soit : l'empreinte doit venir
    // de la clé de publication, pas seulement de GitHub.
    if !crate::signing::verify(&rel.version, &expected, &sig) {
        return Err(format!("La mise à jour n'est pas signée par {} : ignorée", crate::util::APP_NAME));
    }

    let dir = download_dir();
    let _ = std::fs::remove_dir_all(&dir); // anciens installeurs
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let out = dir.join(format!("{}-Setup-{}.exe", crate::util::APP_ID, rel.version));
    let part = out.with_extension("part");

    let resp = a.get(&rel.setup_url).call().map_err(|e| format!("Téléchargement impossible : {e}"))?;
    let total: Option<u64> = resp.header("Content-Length").and_then(|v| v.parse().ok());
    let mut reader = resp.into_reader();
    let mut file = std::fs::File::create(&part).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut done: u64 = 0;
    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("Téléchargement interrompu : {e}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n]).map_err(|e| format!("Écriture impossible : {e}"))?;
        hasher.update(&buf[..n]);
        done += n as u64;
        if let Some(t) = total.filter(|t| *t > 0) {
            progress((done as f32 / t as f32).min(1.0));
        }
    }
    drop(file);
    let got: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got != expected {
        let _ = std::fs::remove_file(&part);
        return Err("L'installeur téléchargé est corrompu (empreinte SHA-256 différente)".into());
    }
    std::fs::rename(&part, &out).map_err(|e| e.to_string())?;
    Ok((out, expected))
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut f, &mut hasher).map_err(|e| e.to_string())?;
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Lance l'installeur en mode mise à jour (il ferme l'app restante, installe
/// sans fenêtre puis relance Lookout).
/// L'installeur est recontrôlé juste avant : il a pu être remplacé sur le
/// disque depuis son téléchargement (des heures plus tôt).
pub fn launch_installer(rel: &Release, setup: &Path) -> Result<(), String> {
    if rel.sha.is_empty() || sha256_file(setup).ok().as_deref() != Some(rel.sha.as_str()) {
        return Err("L'installeur a été modifié depuis son téléchargement : installation refusée".into());
    }
    let mut cmd = std::process::Command::new(setup);
    cmd.arg("--update");
    crate::ffmpeg::no_window(&mut cmd);
    cmd.spawn().map(|_| ()).map_err(|e| format!("Impossible de lancer l'installeur : {e}"))
}

/// Vérifie en arrière-plan (sans toucher à un téléchargement en cours).
pub fn check_async(h: &Handle, ctx: &egui::Context, manual: bool) {
    let (h, ctx) = (h.clone(), ctx.clone());
    std::thread::spawn(move || check_blocking(&h, &ctx, manual));
}

fn check_blocking(h: &Handle, ctx: &egui::Context, manual: bool) {
    {
        let mut s = h.lock().unwrap();
        if matches!(*s, State::Checking | State::Downloading(..) | State::Ready(..)) {
            return;
        }
        if manual {
            *s = State::Checking;
        }
    }
    let next = match check() {
        Ok(Some(r)) => State::Available(r),
        Ok(None) => State::UpToDate,
        // Vérification automatique : pas d'erreur affichée pour un réseau absent.
        Err(_) if !manual => return,
        Err(e) => State::Failed(e),
    };
    let mut s = h.lock().unwrap();
    if !matches!(*s, State::Downloading(..) | State::Ready(..)) {
        *s = next;
    }
    ctx.request_repaint();
}

pub fn download_async(h: &Handle, ctx: &egui::Context) {
    let (h, ctx) = (h.clone(), ctx.clone());
    std::thread::spawn(move || download_blocking(&h, &ctx));
}

/// Télécharge la version disponible (sans effet dans un autre état).
fn download_blocking(h: &Handle, ctx: &egui::Context) {
    let rel = {
        let mut s = h.lock().unwrap();
        let rel = match &*s {
            State::Available(r) => r.clone(),
            _ => return,
        };
        *s = State::Downloading(rel.clone(), 0.0);
        rel
    };
    ctx.request_repaint();
    let mut last = 0.0;
    let res = download(&rel, |p| {
        if p - last >= 0.01 || p >= 1.0 {
            last = p;
            set(h, State::Downloading(rel.clone(), p), ctx);
        }
    });
    match res {
        Ok((path, sha)) => set(h, State::Ready(Release { sha, ..rel }, path), ctx),
        Err(e) => set(h, State::Failed(e), ctx),
    }
}

/// Mises à jour automatiques (si activées dans les réglages) : recherche au
/// démarrage puis toutes les 6 h, et téléchargement dès qu'une version sort.
/// L'installation attend la fin des parties (voir `app::install_watch`).
pub fn spawn_auto(h: &Handle, ctx: &egui::Context, enabled: impl Fn() -> bool + Send + 'static) {
    let (h, ctx) = (h.clone(), ctx.clone());
    std::thread::spawn(move || {
        std::thread::sleep(STARTUP_DELAY);
        loop {
            if enabled() {
                check_blocking(&h, &ctx, false);
                if enabled() {
                    download_blocking(&h, &ctx);
                }
            }
            std::thread::sleep(RECHECK);
        }
    });
}

// ---- Installation

static MANUAL: AtomicBool = AtomicBool::new(false);
static LAUNCHED: AtomicBool = AtomicBool::new(false);
static POSTPONED: Mutex<Option<Instant>> = Mutex::new(None);

/// L'utilisateur a demandé l'installation : pas de compte à rebours.
pub fn set_manual() {
    MANUAL.store(true, Ordering::Relaxed);
    *POSTPONED.lock().unwrap() = None;
}

pub fn is_manual() -> bool {
    MANUAL.load(Ordering::Relaxed)
}

/// « Plus tard » : pas d'installation automatique pendant `d`.
pub fn postpone(d: Duration) {
    *POSTPONED.lock().unwrap() = Some(Instant::now() + d);
}

pub fn postponed() -> bool {
    POSTPONED.lock().unwrap().is_some_and(|t| Instant::now() < t)
}

/// Installeur prêt à être lancé.
pub fn ready(h: &Handle) -> Option<(Release, PathBuf)> {
    match &*h.lock().unwrap() {
        State::Ready(r, p) => Some((r.clone(), p.clone())),
        _ => None,
    }
}

/// Un seul lancement de l'installeur, quel que soit le thread qui le déclenche.
pub fn claim_launch() -> bool {
    !LAUNCHED.swap(true, Ordering::SeqCst)
}

pub fn release_launch() {
    LAUNCHED.store(false, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("v1.1.0", "1.0.0"));
        assert!(is_newer("1.0.10", "1.0.9"));
        assert!(is_newer("2.0", "1.9.9"));
        assert!(!is_newer("v1.0.0", "1.0.0"));
        assert!(!is_newer("1.0.0", "1.1.0"));
        assert!(!is_newer("nightly", "1.0.0"));
        assert!(!is_newer("v1.1.0-beta", "1.1.0"));
    }

    #[test]
    fn parses_checksums() {
        let h = "a".repeat(64);
        assert_eq!(parse_sha(&format!("{h}  {SETUP_ASSET}\n")), Some(h.clone()));
        assert_eq!(parse_sha(&h.to_uppercase()), Some(h));
        assert_eq!(parse_sha("pas une empreinte"), None);
        assert_eq!(parse_sha(""), None);
    }

    /// Contre la vraie release : `cargo test --release -- --ignored`.
    #[test]
    #[ignore]
    fn finds_and_downloads_latest_release() {
        let rel = check_against("0.0.0").expect("GitHub").expect("une release publiée");
        let (path, sha) = download(&rel, |_| {}).expect("téléchargement vérifié");
        assert_eq!(sha256_file(&path).unwrap(), sha);
        assert!(std::fs::metadata(&path).unwrap().len() > 1_000_000);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn only_trusts_this_repo() {
        assert!(trusted(&format!("https://github.com/{REPO}/releases/download/v1.1.0/{SETUP_ASSET}")));
        assert!(!trusted("https://github.com/someone/else/releases/download/v1/x.exe"));
        assert!(!trusted(&format!("http://github.com/{REPO}/releases/download/v1/x.exe")));
    }
}
