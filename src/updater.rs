//! Silent, partial updates from the repository's GitHub Releases.
//!
//! 1. `check` reads the latest published release and compares its number with
//!    the app's version.
//! 2. The release carries a manifest (`lookout-update.json`) listing each
//!    installed file with its SHA-256 hash, and a signature of that manifest
//!    made with the release key (`….sig`, see `signing.rs`). Only the files
//!    whose hash differs from the installed ones are downloaded: usually the
//!    app alone, FFmpeg only when it changes.
//! 3. The new executable replaces the installed one while the app runs:
//!    Windows lets a running executable be renamed, so `Lookout.exe` becomes
//!    `Lookout.exe.old` and the new file takes its name. Nothing is
//!    interrupted and nothing is shown.
//! 4. The new version takes effect the next time the app starts. When the
//!    window is hidden and nothing is going on, the app relaunches itself
//!    (see `app::relaunch_watch`); otherwise it simply waits.
//!
//! Only files served by this repository's releases are accepted.

use crate::i18n::{tr, trf};
use eframe::egui;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// GitHub repository (owner/name) the releases come from. Data: the repo
/// still carries the app's former name.
pub const REPO: &str = "JAuxance/capture-lite";
/// Version of the running app, from Cargo.toml.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// File name of the update manifest in a release.
const MANIFEST_ASSET: &str = "lookout-update.json";
/// File name of the installed app.
const EXE: &str = "Lookout.exe";
/// File name of the installed FFmpeg.
const FFMPEG: &str = "ffmpeg.exe";
/// The only files an update may write (a manifest naming anything else is refused).
const FILES: [&str; 2] = [EXE, FFMPEG];
/// "Installed apps" entry written by the installer; its version is kept current.
const UNINSTALL_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Lookout";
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
    /// Download URL of the update manifest.
    manifest_url: String,
    /// Download URL of the signature of (version, manifest hash).
    sig_url: String,
}

/// One installed file, as described by the manifest.
#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
struct FileEntry {
    /// File name in the install folder.
    name: String,
    /// SHA-256 of the file once unpacked, lower-case hexadecimal.
    sha256: String,
    /// Size of the file once unpacked, in bytes.
    size: u64,
    /// Download URL of the Deflate-compressed file.
    url: String,
}

/// Contents of a release: the files of that version.
#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
struct Manifest {
    /// Version the manifest describes; must match the release tag.
    version: String,
    /// Every file of the installation.
    files: Vec<FileEntry>,
}

/// Where the update process currently stands; drives the settings row.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Nothing checked yet.
    Idle,
    /// A check requested by the user is running.
    Checking,
    /// The app is the latest version.
    UpToDate,
    /// Download of that version in progress (0..1).
    Downloading(String, f32),
    /// That version is in place on disk; it runs from the next start.
    Pending(String),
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

/// Debug builds only: a local folder standing in for the release downloads
/// (`LOOKOUT_UPDATE_FEED`), to try a whole update without publishing one.
/// Signatures and hashes are checked exactly as for a real release.
fn feed() -> Option<PathBuf> {
    if cfg!(debug_assertions) {
        std::env::var_os("LOOKOUT_UPDATE_FEED").map(PathBuf::from)
    } else {
        None
    }
}

/// Opens a release asset for reading (from the local feed in a debug build:
/// the file with the same name as the asset).
fn open(a: &ureq::Agent, url: &str) -> Result<Box<dyn Read + Send + Sync>, String> {
    if let Some(dir) = feed() {
        let name = url.rsplit('/').next().unwrap_or_default();
        return std::fs::File::open(dir.join(name)).map(|f| Box::new(f) as _).map_err(|e| e.to_string());
    }
    a.get(url).call().map(|r| r.into_reader()).map_err(|e| e.to_string())
}

/// Reads a small text asset (manifest, signature), refusing anything large.
fn fetch_text(a: &ureq::Agent, url: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    open(a, url)?.take(1 << 20).read_to_end(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Latest published release, if it is newer than the app.
pub fn check() -> Result<Option<Release>, String> {
    check_against(VERSION)
}

/// Same as [`check`] against an arbitrary current version (used by tests).
fn check_against(current: &str) -> Result<Option<Release>, String> {
    if let Some(dir) = feed() {
        // The local manifest plays the role of the latest release.
        let text = std::fs::read_to_string(dir.join(MANIFEST_ASSET)).map_err(|e| e.to_string())?;
        let version = serde_json::from_str::<Manifest>(&text).map_err(|e| e.to_string())?.version;
        let base = format!("https://github.com/{REPO}/releases/download/v{version}/{MANIFEST_ASSET}");
        return Ok(is_newer(&version, current).then(|| Release { version, sig_url: format!("{base}.sig"), manifest_url: base }));
    }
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
    let manifest_url = asset(MANIFEST_ASSET).ok_or(tr("The release does not contain the update manifest"))?;
    let sig_url = asset(&format!("{MANIFEST_ASSET}.sig")).ok_or(tr("The release is not signed"))?;
    Ok(Some(Release { version: tag.trim_start_matches(['v', 'V']).to_string(), manifest_url, sig_url }))
}

/// Lower-case hexadecimal SHA-256 of a finished hasher.
fn hex(h: Sha256) -> String {
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256 of a file on disk, as lower-case hexadecimal.
fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut f, &mut hasher).map_err(|e| e.to_string())?;
    Ok(hex(hasher))
}

/// Reads a manifest and checks it describes `version` with nothing but known
/// files, well-formed hashes and downloads from this repository.
fn parse_manifest(text: &[u8], version: &str) -> Result<Manifest, String> {
    let bad = || tr("Invalid update manifest").to_string();
    let mut m: Manifest = serde_json::from_slice(text).map_err(|_| bad())?;
    let mut seen = Vec::new();
    for f in &mut m.files {
        f.sha256 = f.sha256.to_ascii_lowercase();
        let hash_ok = f.sha256.len() == 64 && f.sha256.chars().all(|c| c.is_ascii_hexdigit());
        // The exact names only: a manifest must never pick where a file lands.
        if !FILES.contains(&f.name.as_str()) || seen.contains(&f.name) || !hash_ok || !trusted(&f.url) {
            return Err(bad());
        }
        seen.push(f.name.clone());
    }
    if m.version != version || m.files.is_empty() {
        return Err(bad());
    }
    Ok(m)
}

/// Downloads the manifest of a release and checks its signature.
fn fetch_manifest(a: &ureq::Agent, rel: &Release) -> Result<Manifest, String> {
    let text = fetch_text(a, &rel.manifest_url).map_err(|e| trf("Manifest not found: {e}", &[("e", &e)]))?;
    let sig = fetch_text(a, &rel.sig_url).map_err(|e| trf("Signature not found: {e}", &[("e", &e)]))?;
    let mut hasher = Sha256::new();
    hasher.update(&text);
    // Checked before anything is trusted or downloaded: the manifest must
    // come from the release key, not just from GitHub.
    if !crate::signing::verify(&rel.version, &hex(hasher), &String::from_utf8_lossy(&sig)) {
        return Err(trf("The update is not signed by {app}: ignored", &[("app", &crate::util::APP_NAME)]));
    }
    parse_manifest(&text, &rel.version)
}

/// Folder the app is installed in, or `None` when this executable was not put
/// there by the installer (development build, test copy): those never update
/// themselves.
fn install_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let named = exe.file_name()?.to_string_lossy().eq_ignore_ascii_case(EXE);
    (named && dir.join("uninstall.exe").exists()).then(|| dir.to_path_buf())
}

/// Path of a file while it is being downloaded.
fn part(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.part"))
}

/// New FFmpeg waiting for the next start (see [`finish_pending`]).
fn staged_ffmpeg(dir: &Path) -> PathBuf {
    dir.join(format!("{FFMPEG}.new"))
}

/// The files of `m` that differ from what is installed in `dir`: the only
/// ones worth downloading.
fn plan(m: &Manifest, dir: &Path) -> Vec<FileEntry> {
    let same = |p: PathBuf, f: &FileEntry| sha256_file(&p).is_ok_and(|h| h == f.sha256);
    m.files
        .iter()
        // An FFmpeg already staged by an earlier, interrupted update counts.
        .filter(|f| !same(dir.join(&f.name), f) && !(f.name == FFMPEG && same(staged_ffmpeg(dir), f)))
        .cloned()
        .collect()
}

/// Unpacks a Deflate stream into `<dir>\<name>.part` and checks the result
/// against the manifest. `progress` receives the bytes written so far.
fn unpack(src: impl Read, f: &FileEntry, dir: &Path, mut progress: impl FnMut(u64)) -> Result<(), String> {
    // Written under a temporary name: a half-downloaded file never looks
    // like a runnable program.
    let out = part(dir, &f.name);
    let mut reader = flate2::read::DeflateDecoder::new(src);
    let mut file = std::fs::File::create(&out).map_err(|e| trf("Could not write the file: {e}", &[("e", &e)]))?;
    // Hashed while streaming, so the file is not read a second time.
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut done: u64 = 0;
    let res = (|| loop {
        let n = reader.read(&mut buf).map_err(|e| trf("Download interrupted: {e}", &[("e", &e)]))?;
        if n == 0 {
            return Ok(());
        }
        done += n as u64;
        // A stream that unpacks to more than announced is not the signed
        // file: stop before it fills the disk.
        if done > f.size {
            return Err(tr("The downloaded file is corrupted (different SHA-256 hash)").to_string());
        }
        file.write_all(&buf[..n]).map_err(|e| trf("Could not write the file: {e}", &[("e", &e)]))?;
        hasher.update(&buf[..n]);
        progress(done);
    })();
    // Close the handle before renaming or deleting: Windows refuses otherwise.
    drop(file);
    let res = res.and_then(|()| if hex(hasher) == f.sha256 { Ok(()) } else { Err(tr("The downloaded file is corrupted (different SHA-256 hash)").to_string()) });
    if res.is_err() {
        let _ = std::fs::remove_file(&out);
    }
    res
}

/// Puts the downloaded files (`<name>.part`) in place. FFmpeg is only staged:
/// the running version keeps the FFmpeg it was built for, and the new one
/// picks its own up when it starts. The app is swapped by renaming, which
/// Windows allows on a running executable.
fn apply(dir: &Path, names: &[String]) -> Result<(), String> {
    let fail = |file: &str, e: std::io::Error| trf("Could not replace {path}: {e}", &[("path", &file), ("e", &e)]);
    // FFmpeg first, so a new app never starts without its FFmpeg at hand.
    if names.iter().any(|n| n == FFMPEG) {
        std::fs::rename(part(dir, FFMPEG), staged_ffmpeg(dir)).map_err(|e| fail(FFMPEG, e))?;
    }
    if names.iter().any(|n| n == EXE) {
        let (exe, old) = (dir.join(EXE), dir.join(format!("{EXE}.old")));
        let _ = std::fs::remove_file(&old);
        std::fs::rename(&exe, &old).map_err(|e| fail(EXE, e))?;
        if let Err(e) = std::fs::rename(part(dir, EXE), &exe) {
            // Put the running version back: the app must still start.
            let _ = std::fs::rename(&old, &exe);
            return Err(fail(EXE, e));
        }
    }
    Ok(())
}

/// Downloads what changed in `rel` and puts it in place in `dir`.
/// `progress` receives 0..1.
fn install(rel: &Release, dir: &Path, mut progress: impl FnMut(f32)) -> Result<(), String> {
    // Generous timeout: FFmpeg is large and connections can be slow.
    let a = agent(Duration::from_secs(900))?;
    let files = plan(&fetch_manifest(&a, rel)?, dir);
    let total: u64 = files.iter().map(|f| f.size).sum::<u64>().max(1);
    let mut before: u64 = 0;
    for f in &files {
        let src = open(&a, &f.url).map_err(|e| trf("Download failed: {e}", &[("e", &e)]))?;
        unpack(src, f, dir, |n| progress(((before + n) as f32 / total as f32).min(1.0)))?;
        before += f.size;
    }
    let names: Vec<String> = files.into_iter().map(|f| f.name).collect();
    apply(dir, &names)?;
    // A trial from a local feed must not touch the real installation's entry.
    if feed().is_some() {
        return Ok(());
    }
    // The Windows "Installed apps" page shows this number.
    let mut reg = std::process::Command::new(crate::util::system_tool("reg.exe"));
    crate::ffmpeg::no_window(&mut reg);
    reg.args(["add", UNINSTALL_KEY, "/v", "DisplayVersion", "/t", "REG_SZ", "/d", &rel.version, "/f"]);
    let _ = reg.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
    Ok(())
}

/// Called once at startup, when no other instance runs: finishes what the
/// previous version left (staged FFmpeg, the replaced executable, downloads
/// of the former installer-based updates).
pub fn finish_pending() {
    let Some(dir) = install_dir() else { return };
    let staged = staged_ffmpeg(&dir);
    if staged.exists() {
        // `rename` replaces the file on Windows. On failure the staged file
        // stays and the next start tries again.
        let _ = std::fs::rename(&staged, dir.join(FFMPEG));
    }
    let _ = std::fs::remove_file(dir.join(format!("{EXE}.old")));
    for name in FILES {
        let _ = std::fs::remove_file(part(&dir, name));
    }
    // Derived from the paths resolved at startup, like the other data folders.
    if let Some(local) = crate::paths::get().jobs.parent() {
        let _ = std::fs::remove_dir_all(local.join("update"));
    }
}

/// Checks and, if a version is out, installs it, in the background.
/// `manual` is true when the user clicked "check": the UI then shows the
/// "checking" state and any error.
pub fn check_async(h: &Handle, ctx: &egui::Context, manual: bool) {
    let (h, ctx) = (h.clone(), ctx.clone());
    std::thread::spawn(move || update_blocking(&h, &ctx, manual));
}

/// One whole update on the current thread: check, download, put in place.
fn update_blocking(h: &Handle, ctx: &egui::Context, manual: bool) {
    // One update at a time: a click during the automatic one waits for it.
    static RUN: Mutex<()> = Mutex::new(());
    let _run = RUN.lock().unwrap_or_else(|e| e.into_inner());
    // A version already in place only needs a restart: nothing more to do.
    if matches!(*h.lock().unwrap(), State::Pending(_)) {
        return;
    }
    if manual {
        set(h, State::Checking, ctx);
    }
    let rel = match check() {
        Ok(Some(r)) => r,
        Ok(None) => return set(h, State::UpToDate, ctx),
        // Automatic check: no error shown when the network is simply absent.
        Err(_) if !manual => return,
        Err(e) => return set(h, State::Failed(e), ctx),
    };
    let Some(dir) = install_dir() else {
        if manual {
            set(h, State::Failed(trf("Updates only work on an installed copy of {app}", &[("app", &crate::util::APP_NAME)])), ctx);
        }
        return;
    };
    set(h, State::Downloading(rel.version.clone(), 0.0), ctx);
    let mut last = 0.0;
    let res = install(&rel, &dir, |p| {
        // Publish at most one update per percent: each one repaints the UI.
        if p - last >= 0.01 || p >= 1.0 {
            last = p;
            set(h, State::Downloading(rel.version.clone(), p), ctx);
        }
    });
    match res {
        Ok(()) => set(h, State::Pending(rel.version), ctx),
        Err(e) => set(h, State::Failed(e), ctx),
    }
}

/// Automatic updates: at startup then every 6 h, check, download and put the
/// new version in place. It starts running at the next launch of the app
/// (see `app::relaunch_watch`).
pub fn spawn_auto(h: &Handle, ctx: &egui::Context) {
    let (h, ctx) = (h.clone(), ctx.clone());
    std::thread::spawn(move || {
        std::thread::sleep(STARTUP_DELAY);
        loop {
            update_blocking(&h, &ctx, false);
            std::thread::sleep(RECHECK);
        }
    });
}

// ---- Relaunch

/// The UI has work only it knows about (export, upload, watch-together).
static UI_BUSY: AtomicBool = AtomicBool::new(false);
/// A relaunch has been started by some thread.
static RELAUNCHING: AtomicBool = AtomicBool::new(false);

/// Tells the updater whether the UI has work in progress. Set every frame;
/// while the window is hidden no frame runs and the last value stands, which
/// errs on the side of not relaunching.
pub fn set_ui_busy(busy: bool) {
    UI_BUSY.store(busy, Ordering::Relaxed);
}

/// True while the UI reported work in progress.
pub fn ui_busy() -> bool {
    UI_BUSY.load(Ordering::Relaxed)
}

/// Version put in place on disk and waiting for a restart, if any.
pub fn pending(h: &Handle) -> Option<String> {
    match &*h.lock().unwrap() {
        State::Pending(v) => Some(v.clone()),
        _ => None,
    }
}

/// Only one relaunch, whichever thread triggers it.
/// Returns true for the caller that wins and must do it.
pub fn claim_relaunch() -> bool {
    !RELAUNCHING.swap(true, Ordering::SeqCst)
}

/// Gives the claim back after a failed relaunch, so it can be retried.
pub fn release_relaunch() {
    RELAUNCHING.store(false, Ordering::SeqCst);
}

/// Starts the app again from its install folder (now the new version).
/// `--relaunch <pid>` makes it wait for this process to end before taking the
/// single-instance lock. The caller exits right after.
pub fn relaunch(minimized: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = std::process::Command::new(&exe);
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    if minimized {
        cmd.arg("--minimized");
    }
    cmd.arg("--relaunch").arg(std::process::id().to_string());
    cmd.spawn().map(|_| ()).map_err(|e| trf("Could not restart {app}: {e}", &[("app", &crate::util::APP_NAME), ("e", &e)]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder under the system temp folder.
    fn temp_dir() -> PathBuf {
        let d = std::env::temp_dir().join(format!("lookout-updater-test-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// SHA-256 of bytes in memory.
    fn sha(data: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(data);
        hex(h)
    }

    /// Manifest entry for `data` under `name`.
    fn entry(name: &str, data: &[u8]) -> FileEntry {
        FileEntry { name: name.into(), sha256: sha(data), size: data.len() as u64, url: format!("https://github.com/{REPO}/releases/download/v9.9.9/{name}.z") }
    }

    /// Raw Deflate, as the release script produces it.
    fn deflate(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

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
    fn only_trusts_this_repo() {
        assert!(trusted(&format!("https://github.com/{REPO}/releases/download/v1.1.0/{MANIFEST_ASSET}")));
        assert!(!trusted("https://github.com/someone/else/releases/download/v1/x.exe"));
        assert!(!trusted(&format!("http://github.com/{REPO}/releases/download/v1/x.exe")));
    }

    #[test]
    fn manifest_must_be_well_formed() {
        let url = format!("https://github.com/{REPO}/releases/download/v9.9.9/Lookout.exe.z");
        let make = |version: &str, name: &str, hash: &str, url: &str| {
            format!(r#"{{"version":"{version}","files":[{{"name":"{name}","sha256":"{hash}","size":3,"url":"{url}"}}]}}"#).into_bytes()
        };
        let h = "AB".repeat(32);
        let m = parse_manifest(&make("9.9.9", EXE, &h, &url), "9.9.9").unwrap();
        assert_eq!(m.files[0].sha256, "ab".repeat(32), "hash lower-cased");
        assert!(parse_manifest(&make("9.9.8", EXE, &h, &url), "9.9.9").is_err(), "other version");
        assert!(parse_manifest(&make("9.9.9", r"..\\evil.exe", &h, &url), "9.9.9").is_err(), "unknown file");
        assert!(parse_manifest(&make("9.9.9", EXE, "abc", &url), "9.9.9").is_err(), "bad hash");
        assert!(parse_manifest(&make("9.9.9", EXE, &h, "https://example.com/x.z"), "9.9.9").is_err(), "foreign download");
        assert!(parse_manifest(br#"{"version":"9.9.9","files":[]}"#, "9.9.9").is_err(), "no file");
        assert!(parse_manifest(b"not json", "9.9.9").is_err());
    }

    #[test]
    fn plans_only_what_changed() {
        let dir = temp_dir();
        std::fs::write(dir.join(EXE), b"old app").unwrap();
        std::fs::write(dir.join(FFMPEG), b"ffmpeg").unwrap();
        let m = Manifest { version: "9.9.9".into(), files: vec![entry(EXE, b"new app"), entry(FFMPEG, b"ffmpeg")] };
        let names: Vec<String> = plan(&m, &dir).into_iter().map(|f| f.name).collect();
        assert_eq!(names, [EXE], "FFmpeg is unchanged");
        // A new FFmpeg is needed, unless it is already staged.
        let m = Manifest { version: "9.9.9".into(), files: vec![entry(EXE, b"old app"), entry(FFMPEG, b"ffmpeg 2")] };
        assert_eq!(plan(&m, &dir).len(), 1);
        std::fs::write(staged_ffmpeg(&dir), b"ffmpeg 2").unwrap();
        assert!(plan(&m, &dir).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unpacks_and_checks_the_download() {
        let dir = temp_dir();
        let data = b"the new executable".repeat(1000);
        let f = entry(EXE, &data);
        let mut seen = 0;
        unpack(&deflate(&data)[..], &f, &dir, |n| seen = n).unwrap();
        assert_eq!(seen, data.len() as u64);
        assert_eq!(std::fs::read(part(&dir, EXE)).unwrap(), data);
        // Other contents, or more than announced: refused and removed.
        assert!(unpack(&deflate(b"something else")[..], &f, &dir, |_| {}).is_err());
        assert!(!part(&dir, EXE).exists());
        let short = FileEntry { size: 10, ..f.clone() };
        assert!(unpack(&deflate(&data)[..], &short, &dir, |_| {}).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn swaps_the_app_and_stages_ffmpeg() {
        let dir = temp_dir();
        std::fs::write(dir.join(EXE), b"old app").unwrap();
        std::fs::write(dir.join(FFMPEG), b"old ffmpeg").unwrap();
        std::fs::write(part(&dir, EXE), b"new app").unwrap();
        std::fs::write(part(&dir, FFMPEG), b"new ffmpeg").unwrap();
        apply(&dir, &[EXE.to_string(), FFMPEG.to_string()]).unwrap();
        assert_eq!(std::fs::read(dir.join(EXE)).unwrap(), b"new app");
        assert_eq!(std::fs::read(dir.join(format!("{EXE}.old"))).unwrap(), b"old app");
        // The running version keeps its FFmpeg until the next start.
        assert_eq!(std::fs::read(dir.join(FFMPEG)).unwrap(), b"old ffmpeg");
        assert_eq!(std::fs::read(staged_ffmpeg(&dir)).unwrap(), b"new ffmpeg");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn failed_swap_keeps_the_running_version() {
        let dir = temp_dir();
        std::fs::write(dir.join(EXE), b"old app").unwrap();
        // No downloaded file: the second rename fails.
        assert!(apply(&dir, &[EXE.to_string()]).is_err());
        assert_eq!(std::fs::read(dir.join(EXE)).unwrap(), b"old app");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Against the real release: `cargo test --release -- --ignored`.
    #[test]
    #[ignore]
    fn finds_and_verifies_latest_release() {
        let rel = check_against("0.0.0").expect("GitHub").expect("a published release");
        let m = fetch_manifest(&agent(Duration::from_secs(30)).unwrap(), &rel).expect("signed manifest");
        assert!(m.files.iter().any(|f| f.name == EXE));
    }
}
