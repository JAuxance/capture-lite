//! Updates from the repository's GitHub Releases.
//!
//! 1. `check` reads the latest published release and compares its number with
//!    the app's version.
//! 2. `download` downloads the installer (`CaptureLite-Setup.exe`) and checks
//!    its SHA-256 hash published in the same release (`…exe.sha256`), itself
//!    signed with the release key (`…exe.sig`, see `signing.rs`).
//! 3. Outside a game and outside a recording, the app finalizes the capture,
//!    launches the installer in `--update` mode and then closes. The installer
//!    shows a small "Updating Lookout" window and relaunches the app at the
//!    end. If the app window is on screen, a countdown warns first
//!    ("Later" postpones by 2 h).
//!
//! Only files served by this repository's releases are accepted.

use crate::i18n::{tr, trf};
use eframe::egui;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// GitHub repository (owner/name) the releases come from. Data: the repo
/// still carries the app's former name.
pub const REPO: &str = "JAuxance/capture-lite";
/// Version of the running app, from Cargo.toml.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// File name of the installer in a release. Compatibility identifier: older
/// versions look for exactly this asset, so it keeps the former app name.
const SETUP_ASSET: &str = "CaptureLite-Setup.exe";
/// Automatic check: at startup, then every 6 h.
const RECHECK: Duration = Duration::from_secs(6 * 3600);
/// Wait after startup before the first automatic check, so it does not
/// compete with the app's own launch (database, FFmpeg detection, network).
const STARTUP_DELAY: Duration = Duration::from_secs(8);

/// A published release newer than the running app.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    /// Version number without the leading "v".
    pub version: String,
    /// Release notes (Markdown body of the GitHub release).
    pub notes: String,
    /// URL of the release page, for "see what's new".
    pub page: String,
    /// Download URL of the installer.
    setup_url: String,
    /// Download URL of the installer's SHA-256 file.
    sha_url: String,
    /// Download URL of the signature of (version, hash).
    sig_url: String,
    /// Hash verified at download time, checked again at launch.
    sha: String,
}

/// Where the update process currently stands; drives the update UI.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Nothing checked yet.
    Idle,
    /// A check requested by the user is running.
    Checking,
    /// The app is the latest version.
    UpToDate,
    /// A newer release exists and has not been downloaded.
    Available(Release),
    /// Download in progress (0..1).
    Downloading(Release, f32),
    /// Installer downloaded and verified, ready to be launched.
    Ready(Release, PathBuf),
    /// The check or the download failed; the message is shown to the user.
    Failed(String),
}

/// Update state shared between the UI and the background threads.
pub type Handle = Arc<Mutex<State>>;

/// Creates the shared update state, starting at `Idle`.
pub fn new_handle() -> Handle {
    Arc::new(Mutex::new(State::Idle))
}

/// Replaces the state and wakes the UI, which otherwise only repaints on input.
fn set(h: &Handle, s: State, ctx: &egui::Context) {
    *h.lock().unwrap() = s;
    ctx.request_repaint();
}

/// HTTP client with the given overall timeout. Uses the Windows TLS stack
/// (native-tls), so system certificates and proxies behave like a browser's.
fn agent(timeout: Duration) -> Result<ureq::Agent, String> {
    let tls = native_tls::TlsConnector::new().map_err(|e| e.to_string())?;
    Ok(ureq::AgentBuilder::new()
        .tls_connector(Arc::new(tls))
        .timeout_connect(Duration::from_secs(10))
        .timeout(timeout)
        // GitHub's API rejects requests without a User-Agent.
        .user_agent(&format!("capture-lite/{VERSION}"))
        .build())
}

/// "v1.2.3" or "1.2.3" → (1, 2, 3). A suffix ("-beta") is ignored.
fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let v = v.trim().trim_start_matches(['v', 'V']);
    let core = v.split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u64>());
    let major = it.next()?.ok()?;
    // Missing minor/patch count as 0 ("2.0" == "2.0.0"); a non-numeric one
    // makes the whole version unparseable.
    let minor = it.next().unwrap_or(Ok(0)).ok()?;
    let patch = it.next().unwrap_or(Ok(0)).ok()?;
    Some((major, minor, patch))
}

/// True if `candidate` is a strictly higher version than `current`.
/// Anything unparseable is never considered newer.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// True if the URL is a release asset of this repository, over HTTPS.
fn trusted(url: &str) -> bool {
    url.starts_with(&format!("https://github.com/{REPO}/releases/download/"))
}

/// Latest published release, if it is newer than the app.
pub fn check() -> Result<Option<Release>, String> {
    check_against(VERSION)
}

/// Same as [`check`] against an arbitrary current version (used by tests).
fn check_against(current: &str) -> Result<Option<Release>, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let resp = agent(Duration::from_secs(15))?
        .get(&url)
        .set("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(404, _) => tr("no published version").to_string(),
            // 403 is how the unauthenticated API reports its rate limit.
            ureq::Error::Status(403, _) => tr("GitHub is limiting requests, try again later").to_string(),
            e => trf("GitHub unreachable: {e}", &[("e", &e)]),
        })?;
    let json: serde_json::Value = resp.into_json().map_err(|e| trf("Unreadable response from GitHub: {e}", &[("e", &e)]))?;
    let tag = json["tag_name"].as_str().ok_or(tr("Release without a version number"))?;
    if json["draft"].as_bool() == Some(true) || json["prerelease"].as_bool() == Some(true) || !is_newer(tag, current) {
        return Ok(None);
    }
    // Looks up an asset by exact name and keeps its URL only if it points to
    // this repository's release downloads.
    let asset = |name: &str| -> Option<String> {
        json["assets"]
            .as_array()?
            .iter()
            .find(|a| a["name"].as_str() == Some(name))?["browser_download_url"]
            .as_str()
            .filter(|u| trusted(u))
            .map(String::from)
    };
    let setup_url = asset(SETUP_ASSET).ok_or(tr("The release does not contain the installer"))?;
    let sha_url = asset(&format!("{SETUP_ASSET}.sha256")).ok_or(tr("The release does not contain the SHA-256 hash"))?;
    let sig_url = asset(&format!("{SETUP_ASSET}.sig")).ok_or(tr("The release is not signed"))?;
    Ok(Some(Release {
        version: tag.trim_start_matches(['v', 'V']).to_string(),
        notes: json["body"].as_str().unwrap_or_default().trim().to_string(),
        page: json["html_url"].as_str().unwrap_or_default().to_string(),
        setup_url,
        sha_url,
        sig_url,
        // Filled in by `download` once the installer has been verified.
        sha: String::new(),
    }))
}

/// First 64-character hexadecimal word (`sha256sum` format or bare value).
fn parse_sha(text: &str) -> Option<String> {
    text.split_whitespace()
        .next()
        .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()))
        .map(|s| s.to_ascii_lowercase())
}

/// Folder where the installer is downloaded (inside the app's local data).
fn download_dir() -> PathBuf {
    // Derived from the paths resolved at startup: calling `migrate_dir` again
    // here could rename the data folder while the app is using it.
    let jobs = &crate::paths::get().jobs;
    jobs.parent().map(Path::to_path_buf).unwrap_or_else(std::env::temp_dir).join("update")
}

/// Downloads and verifies the installer. `progress` receives 0..1. Returns
/// the path and the expected SHA-256 hash.
pub fn download(rel: &Release, mut progress: impl FnMut(f32)) -> Result<(PathBuf, String), String> {
    // Generous timeout: the installer is large and connections can be slow.
    let a = agent(Duration::from_secs(600))?;
    let expected = a
        .get(&rel.sha_url)
        .call()
        .map_err(|e| trf("Hash not found: {e}", &[("e", &e)]))?
        .into_string()
        .map_err(|e| e.to_string())
        .and_then(|t| parse_sha(&t).ok_or_else(|| tr("Invalid SHA-256 hash").to_string()))?;
    let sig = a
        .get(&rel.sig_url)
        .call()
        .map_err(|e| trf("Signature not found: {e}", &[("e", &e)]))?
        .into_string()
        .map_err(|e| e.to_string())?;
    // Checked before downloading anything: the hash must come from the
    // release key, not just from GitHub.
    if !crate::signing::verify(&rel.version, &expected, &sig) {
        return Err(trf("The update is not signed by {app}: ignored", &[("app", &crate::util::APP_NAME)]));
    }

    let dir = download_dir();
    let _ = std::fs::remove_dir_all(&dir); // old installers
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let out = dir.join(format!("{}-Setup-{}.exe", crate::util::APP_ID, rel.version));
    // Written under a temporary name: a half-downloaded file never looks
    // like a runnable installer.
    let part = out.with_extension("part");

    let resp = a.get(&rel.setup_url).call().map_err(|e| trf("Download failed: {e}", &[("e", &e)]))?;
    let total: Option<u64> = resp.header("Content-Length").and_then(|v| v.parse().ok());
    let mut reader = resp.into_reader();
    let mut file = std::fs::File::create(&part).map_err(|e| e.to_string())?;
    // Hashed while streaming, so the file is not read a second time.
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut done: u64 = 0;
    loop {
        let n = reader.read(&mut buf).map_err(|e| trf("Download interrupted: {e}", &[("e", &e)]))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n]).map_err(|e| trf("Could not write the file: {e}", &[("e", &e)]))?;
        hasher.update(&buf[..n]);
        done += n as u64;
        // Without a Content-Length there is no meaningful percentage to report.
        if let Some(t) = total.filter(|t| *t > 0) {
            progress((done as f32 / t as f32).min(1.0));
        }
    }
    // Close the handle before renaming: Windows refuses to rename an open file.
    drop(file);
    let got: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got != expected {
        let _ = std::fs::remove_file(&part);
        return Err(tr("The downloaded installer is corrupted (different SHA-256 hash)").into());
    }
    std::fs::rename(&part, &out).map_err(|e| e.to_string())?;
    Ok((out, expected))
}

/// SHA-256 of a file on disk, as lower-case hexadecimal.
fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut f, &mut hasher).map_err(|e| e.to_string())?;
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Launches the installer in update mode (it closes the remaining app,
/// installs without a setup window, then relaunches Lookout).
/// The installer is checked again just before: it may have been replaced on
/// disk since it was downloaded (hours earlier).
pub fn launch_installer(rel: &Release, setup: &Path) -> Result<(), String> {
    // An empty hash means the release never went through `download`.
    if rel.sha.is_empty() || sha256_file(setup).ok().as_deref() != Some(rel.sha.as_str()) {
        return Err(tr("The installer was modified after it was downloaded: installation refused").into());
    }
    let mut cmd = std::process::Command::new(setup);
    cmd.arg("--update");
    crate::ffmpeg::no_window(&mut cmd);
    cmd.spawn().map(|_| ()).map_err(|e| trf("Could not launch the installer: {e}", &[("e", &e)]))
}

/// Checks in the background (without touching a download in progress).
/// `manual` is true when the user clicked "check": the UI then shows the
/// "checking" state and any error.
pub fn check_async(h: &Handle, ctx: &egui::Context, manual: bool) {
    let (h, ctx) = (h.clone(), ctx.clone());
    std::thread::spawn(move || check_blocking(&h, &ctx, manual));
}

/// Runs a check on the current thread and stores the result in `h`.
fn check_blocking(h: &Handle, ctx: &egui::Context, manual: bool) {
    {
        let mut s = h.lock().unwrap();
        // Never disturb a check, a download or a ready installer.
        if matches!(*s, State::Checking | State::Downloading(..) | State::Ready(..)) {
            return;
        }
        if manual {
            *s = State::Checking;
        }
    }
    // The lock is released during the network call.
    let next = match check() {
        Ok(Some(r)) => State::Available(r),
        Ok(None) => State::UpToDate,
        // Automatic check: no error shown when the network is simply absent.
        Err(_) if !manual => return,
        Err(e) => State::Failed(e),
    };
    let mut s = h.lock().unwrap();
    // A download may have started meanwhile from another thread: keep it.
    if !matches!(*s, State::Downloading(..) | State::Ready(..)) {
        *s = next;
    }
    ctx.request_repaint();
}

/// Downloads the available version in the background.
pub fn download_async(h: &Handle, ctx: &egui::Context) {
    let (h, ctx) = (h.clone(), ctx.clone());
    std::thread::spawn(move || download_blocking(&h, &ctx));
}

/// Downloads the available version (no effect in any other state).
fn download_blocking(h: &Handle, ctx: &egui::Context) {
    // Check and switch to Downloading under one lock, so two threads cannot
    // both start the same download.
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
        // Publish at most one update per percent: each one repaints the UI.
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

/// Automatic updates (if enabled in the settings): check at startup then
/// every 6 h, and download as soon as a version is out.
/// Installation waits for games to end (see `app::install_watch`).
pub fn spawn_auto(h: &Handle, ctx: &egui::Context, enabled: impl Fn() -> bool + Send + 'static) {
    let (h, ctx) = (h.clone(), ctx.clone());
    std::thread::spawn(move || {
        std::thread::sleep(STARTUP_DELAY);
        loop {
            // `enabled` is re-read each time: the setting can change while
            // the app runs, including during the check itself.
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

/// The user explicitly asked to install (skip the countdown).
static MANUAL: AtomicBool = AtomicBool::new(false);
/// The installer has been launched (or is being launched) by some thread.
static LAUNCHED: AtomicBool = AtomicBool::new(false);
/// Until when automatic installation is postponed ("Later").
static POSTPONED: Mutex<Option<Instant>> = Mutex::new(None);

/// The user asked for the installation: no countdown.
pub fn set_manual() {
    MANUAL.store(true, Ordering::Relaxed);
    // An explicit request overrides an earlier "Later".
    *POSTPONED.lock().unwrap() = None;
}

/// True once the user has asked for the installation.
pub fn is_manual() -> bool {
    MANUAL.load(Ordering::Relaxed)
}

/// "Later": no automatic installation for `d`.
pub fn postpone(d: Duration) {
    *POSTPONED.lock().unwrap() = Some(Instant::now() + d);
}

/// True while a "Later" delay is still running.
pub fn postponed() -> bool {
    POSTPONED.lock().unwrap().is_some_and(|t| Instant::now() < t)
}

/// Installer ready to be launched.
pub fn ready(h: &Handle) -> Option<(Release, PathBuf)> {
    match &*h.lock().unwrap() {
        State::Ready(r, p) => Some((r.clone(), p.clone())),
        _ => None,
    }
}

/// Only one launch of the installer, whichever thread triggers it.
/// Returns true for the caller that wins and must do the launch.
pub fn claim_launch() -> bool {
    !LAUNCHED.swap(true, Ordering::SeqCst)
}

/// Gives the launch claim back after a failed launch, so it can be retried.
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
        assert_eq!(parse_sha("not a hash"), None);
        assert_eq!(parse_sha(""), None);
    }

    /// Against the real release: `cargo test --release -- --ignored`.
    #[test]
    #[ignore]
    fn finds_and_downloads_latest_release() {
        let rel = check_against("0.0.0").expect("GitHub").expect("a published release");
        let (path, sha) = download(&rel, |_| {}).expect("verified download");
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
