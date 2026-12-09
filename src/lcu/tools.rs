//! Back end of the Toolkit page: one-shot client tools.
//!
//! Ported from League Akari (MIT): the toolkit views, the client-installation
//! shard (detection and launch), the game-client settings-file controller,
//! `writeItemSetsToDisk` and the `fixWindowMethodA` native helper.
//!
//! Everything here is either a pure helper (paths, JSON payloads, parsers,
//! all unit-tested) or a thin wrapper around one client API call, a file
//! operation on the client's own configuration files, or a documented Win32
//! call on the client's top-level window (`SetWindowPos`, the same thing a
//! user does when resizing it). Nothing reads game memory, injects code or
//! simulates input.

use super::api::{self, Lcu};
use crate::i18n::{tr, trf};
use super::state::{b, i, s};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Executable name of the game process (the match itself, not the client).
pub const GAME_EXE: &str = "League of Legends.exe";

/// File-name prefix of the item sets Lookout writes to the client's
/// `Recommended` folder, so they can be told apart from the user's own and
/// cleared safely. Akari used `akari1`.
pub const ITEM_SET_PREFIX: &str = "lookout1";

/// File-name prefix of the item sets League Akari wrote. Cleared along with
/// Lookout's so users who switch from Akari do not keep stale sets.
pub const AKARI_ITEM_SET_PREFIX: &str = "akari1";

/// Game settings files that "lock game settings" makes read-only, relative
/// to the client's `Config` folder. `PersistedSettings.json` is the one the
/// game rewrites on exit (Akari only locked this one); `game.cfg` is its
/// legacy counterpart, still read by the game.
pub const SETTINGS_FILES: [&str; 2] = ["PersistedSettings.json", "game.cfg"];

/// Arguments that make the Riot Client start League of Legends directly.
pub const LAUNCH_ARGS: [&str; 2] = ["--launch-product=league_of_legends", "--launch-patchline=live"];

/// Default base width of the client window, before the zoom scale.
pub const BASE_WIDTH: i32 = 1280;

/// Default base height of the client window, before the zoom scale.
pub const BASE_HEIGHT: i32 = 720;

/// LCDS arguments of the champion-select "quit" call (dodge).
const QUIT_V2_ARGS: &str = r#"["","teambuilder-draft","quitV2",""]"#;

// ---------------------------------------------------------------- Client API calls

/// Path of the LCDS proxy call that leaves champion select (dodge). The
/// `args` query parameter is percent-encoded JSON.
pub fn dodge_path() -> String {
    format!("/lol-login/v1/session/invoke?destination=lcdsServiceProxy&method=call&args={}", api::enc(QUIT_V2_ARGS))
}

/// Body of the dodge call: the same arguments as the query, as JSON.
pub fn dodge_body() -> Value {
    json!({ "data": ["", "teambuilder-draft", "quitV2", ""] })
}

/// Leaves champion select (counts as a dodge, with its penalties).
pub fn dodge(api: &Lcu) -> api::Result<()> {
    api.post(&dodge_path(), Some(&dodge_body())).map(|_| ())
}

/// Client install folder (`.../League of Legends`), from the client itself.
pub fn install_dir(api: &Lcu) -> api::Result<String> {
    match api.get("/data-store/v1/install-dir")? {
        Value::String(dir) if !dir.is_empty() => Ok(dir),
        other => Err(api::Error::Net(trf("unexpected install folder: {value}", &[("value", &other)]))),
    }
}

/// Region of the connected client (`EUW`, `TENCENT`...), "" when unknown.
pub fn region() -> String {
    super::shared().creds.as_ref().map(|c| c.region.clone()).unwrap_or_default()
}

/// The client's `Config` folder. Tencent installs keep the game in a sibling
/// `Game` folder.
pub fn config_dir(install_dir: &str, region: &str) -> PathBuf {
    let root = Path::new(install_dir);
    if region.eq_ignore_ascii_case("TENCENT") {
        root.parent().unwrap_or(root).join("Game").join("Config")
    } else {
        root.join("Config")
    }
}

/// Folder where the client reads extra recommended item sets.
#[allow(dead_code)] // Kept with `write_item_sets`: no page uses item sets for now.
pub fn recommended_dir(install_dir: &str, region: &str) -> PathBuf {
    config_dir(install_dir, region).join("Global").join("Recommended")
}

/// Zoom scale of the client UI (1.0, 0.8...). Errors when the client
/// reports -1 (not ready).
pub fn zoom_scale(api: &Lcu) -> api::Result<f64> {
    let v = api.get("/riotclient/zoom-scale")?;
    let z = v.as_f64().or_else(|| v.as_str().and_then(|t| t.trim().parse().ok())).unwrap_or(-1.0);
    if z <= 0.0 {
        return Err(api::Error::Net(tr("the client did not report its zoom scale").into()));
    }
    Ok(z)
}

// ---------------------------------------------------------------- Game settings lock

/// Read-only state of the game settings files in `dir`: `None` when none of
/// them exists, `Some(true)` when every existing one is read-only.
pub fn settings_locked(dir: &Path) -> Option<bool> {
    let mut seen = false;
    for f in SETTINGS_FILES {
        if let Ok(m) = std::fs::metadata(dir.join(f)) {
            seen = true;
            if !m.permissions().readonly() {
                return Some(false);
            }
        }
    }
    seen.then_some(true)
}

/// Makes every existing game settings file in `dir` read-only (`locked`) or
/// writable again. Returns how many files were changed; errors when none
/// exists (the game was never started on this install).
pub fn set_settings_locked(dir: &Path, locked: bool) -> std::io::Result<usize> {
    let mut n = 0;
    for f in SETTINGS_FILES {
        let path = dir.join(f);
        let Ok(m) = std::fs::metadata(&path) else { continue };
        let mut p = m.permissions();
        // On Windows this only toggles FILE_ATTRIBUTE_READONLY, which is what
        // the game honours; it does not touch ACLs.
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(locked);
        std::fs::set_permissions(&path, p)?;
        n += 1;
    }
    if n == 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, trf("no game settings file in {dir}", &[("dir", &dir.display())])));
    }
    Ok(n)
}

// ---------------------------------------------------------------- Item sets

/// True for an item-set file written by Lookout or by League Akari.
pub fn is_tool_item_set(file_name: &str) -> bool {
    file_name.starts_with(ITEM_SET_PREFIX) || file_name.starts_with(AKARI_ITEM_SET_PREFIX)
}

/// Deletes the item sets Lookout (or Akari) wrote in `dir`; the user's own
/// sets are left alone. Returns how many files were deleted (0 when the
/// folder does not exist).
pub fn clear_item_sets(dir: &Path) -> std::io::Result<usize> {
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut n = 0;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if is_tool_item_set(&name) && e.path().is_file() {
            std::fs::remove_file(e.path())?;
            n += 1;
        }
    }
    Ok(n)
}

/// Number of item-set files from Lookout or Akari in `dir`.
#[allow(dead_code)] // Kept with `write_item_sets`: no page uses item sets for now.
pub fn count_item_sets(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().filter(|e| is_tool_item_set(&e.file_name().to_string_lossy())).count())
        .unwrap_or(0)
}

/// Writes item sets to the `Recommended` folder (`writeItemSetsToDisk`):
/// creates the folder, optionally clears the previous tool sets, then writes
/// each set as `<uid>.json`. Every `uid` should start with
/// [`ITEM_SET_PREFIX`] so it can be cleared later.
#[allow(dead_code)] // Used by the champion-config feature.
pub fn write_item_sets(dir: &Path, sets: &[(String, Value)], clear_previous: bool) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    if clear_previous {
        clear_item_sets(dir)?;
    }
    for (uid, set) in sets {
        // The uid becomes a file name: keep it to safe characters.
        let safe: String = uid.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
        let text = serde_json::to_string_pretty(set).map_err(std::io::Error::other)?;
        std::fs::write(dir.join(format!("{safe}.json")), text)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- Installation

/// Which launcher starts an install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallKind {
    /// Official Riot install, started through `RiotClientServices.exe`.
    Riot,
    /// Tencent (China) install, started through its TCLS launcher.
    Tencent,
}

/// A League of Legends install found on this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Install {
    /// Launcher family.
    pub kind: InstallKind,
    /// Install folder (contains `LeagueClient.exe` for Riot installs).
    pub dir: PathBuf,
    /// Executable to start (Riot Client Services or the TCLS launcher).
    pub launcher: PathBuf,
}

/// Parses `RiotClientInstalls.json`: the League install folders (keys of
/// `associated_client`) and the Riot Client Services executable (the first
/// `associated_client` value under "Riot Games", else `rc_live`/`rc_default`).
pub fn parse_riot_installs(text: &str) -> (Vec<String>, Option<String>) {
    let Ok(v) = serde_json::from_str::<Value>(text) else { return (Vec::new(), None) };
    let assoc = v.get("associated_client").and_then(Value::as_object);
    let dirs = assoc.map(|o| o.keys().cloned().collect()).unwrap_or_default();
    let rcs = assoc
        .and_then(|o| o.values().filter_map(Value::as_str).find(|p| p.contains("Riot Games") && !p.contains("英雄联盟")).map(str::to_string))
        .or_else(|| ["rc_live", "rc_default"].iter().find_map(|k| v.get(*k).and_then(Value::as_str).filter(|p| !p.is_empty()).map(str::to_string)));
    (dirs, rcs)
}

/// Every League install found: Riot installs from
/// `%ProgramData%\Riot Games\RiotClientInstalls.json` (kept only when
/// `LeagueClient.exe` exists) and the Tencent install from the registry.
pub fn find_installs() -> Vec<Install> {
    let mut out = Vec::new();
    let program_data = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into());
    let file = Path::new(&program_data).join("Riot Games").join("RiotClientInstalls.json");
    if let Ok(text) = std::fs::read_to_string(file) {
        let (dirs, rcs) = parse_riot_installs(&text);
        if let Some(rcs) = rcs.map(PathBuf::from).filter(|p| p.is_file()) {
            for d in dirs {
                let dir = PathBuf::from(&d);
                if dir.join("LeagueClient.exe").is_file() {
                    out.push(Install { kind: InstallKind::Riot, dir, launcher: rcs.clone() });
                }
            }
        }
    }
    if let Some(root) = tencent_root() {
        let tcls = root.join("Launcher").join("Client.exe");
        if tcls.is_file() {
            out.push(Install { kind: InstallKind::Tencent, dir: root, launcher: tcls });
        }
    }
    out
}

/// Tencent install root (`HKCU\Software\Tencent\LOL`, value `InstallPath`).
#[cfg(windows)]
fn tencent_root() -> Option<PathBuf> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
    let wide = |t: &str| t.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (key, name) = (wide(r"Software\Tencent\LOL"), wide("InstallPath"));
    let mut buf = vec![0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    let rc = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut len)
    };
    if rc != 0 {
        return None;
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let p = String::from_utf16_lossy(&buf[..n]);
    (!p.is_empty()).then(|| PathBuf::from(p))
}

#[cfg(not(windows))]
fn tencent_root() -> Option<PathBuf> {
    None
}

/// Starts an install's launcher, detached from Lookout.
pub fn launch(install: &Install) -> std::io::Result<()> {
    let mut cmd = std::process::Command::new(&install.launcher);
    if install.kind == InstallKind::Riot {
        cmd.args(LAUNCH_ARGS);
    }
    if let Some(dir) = install.launcher.parent() {
        cmd.current_dir(dir);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    cmd.spawn().map(|_| ())
}

// ---------------------------------------------------------------- Processes

/// Terminates every process named `exe` (case-insensitive). Returns how
/// many were terminated; errors when some exist but none could be opened
/// (usually an elevated process while Lookout is not).
#[cfg(windows)]
pub fn kill_processes(exe: &str) -> Result<usize, String> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    let want = exe.to_lowercase();
    let mut pids = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return Err(tr("cannot list processes").into());
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut e) != 0 {
            loop {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                if String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase() == want {
                    pids.push(e.th32ProcessID);
                }
                if Process32NextW(snap, &mut e) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    if pids.is_empty() {
        return Err(trf("{exe} is not running", &[("exe", &exe)]));
    }
    let mut killed = 0;
    for pid in &pids {
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, 0, *pid);
            if h.is_null() {
                continue;
            }
            if TerminateProcess(h, 1) != 0 {
                killed += 1;
            }
            CloseHandle(h);
        }
    }
    if killed == 0 {
        return Err(trf("{exe} could not be stopped (start Lookout as administrator)", &[("exe", &exe)]));
    }
    Ok(killed)
}

#[cfg(not(windows))]
pub fn kill_processes(exe: &str) -> Result<usize, String> {
    Err(trf("cannot stop {exe} on this system", &[("exe", &exe)]))
}

// ---------------------------------------------------------------- Client window

/// Window size for a base size and the client zoom scale (truncated like
/// the original `(int)(base * zoom)`).
pub fn window_size(base_w: i32, base_h: i32, zoom: f64) -> (i32, i32) {
    ((base_w as f64 * zoom) as i32, (base_h as f64 * zoom) as i32)
}

/// Top-left corner that centres a `size` window on a `screen` of that size.
pub fn centered(screen: (i32, i32), size: (i32, i32)) -> (i32, i32) {
    ((screen.0 - size.0) / 2, (screen.1 - size.1) / 2)
}

/// Main window of the League client and its embedded browser child.
#[cfg(windows)]
fn client_windows() -> Option<(windows_sys::Win32::Foundation::HWND, windows_sys::Win32::Foundation::HWND)> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowExW, FindWindowW};
    let wide = |t: &str| t.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (class, title, cef) = (wide("RCLIENT"), wide("League of Legends"), wide("CefBrowserWindow"));
    unsafe {
        let main = FindWindowW(class.as_ptr(), title.as_ptr());
        if main.is_null() {
            return None;
        }
        let child = FindWindowExW(main, std::ptr::null_mut(), cef.as_ptr(), std::ptr::null());
        (!child.is_null()).then_some((main, child))
    }
}

/// Current size of the client window in pixels, `None` when it is not open.
#[cfg(windows)]
pub fn client_window_size() -> Option<(i32, i32)> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let (main, _) = client_windows()?;
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    (unsafe { GetWindowRect(main, &mut r) } != 0).then(|| (r.right - r.left, r.bottom - r.top))
}

#[cfg(not(windows))]
pub fn client_window_size() -> Option<(i32, i32)> {
    None
}

/// Resizes the client window to `base × zoom`, centred on the primary
/// screen, and its browser child to fill it (`fixWindowMethodA`). Fixes the
/// client stuck at a wrong size after a resolution or DPI change. Returns
/// the new size.
#[cfg(windows)]
pub fn fix_window(zoom: f64, base_w: i32, base_h: i32) -> Result<(i32, i32), String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SetWindowPos, HWND_TOP, SM_CXSCREEN, SM_CYSCREEN, SWP_NOZORDER};
    let (main, cef) = client_windows().ok_or(tr("the League client window is not open"))?;
    let size = window_size(base_w, base_h, zoom);
    unsafe {
        let pos = centered((GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)), size);
        let ok = SetWindowPos(main, HWND_TOP, pos.0, pos.1, size.0, size.1, SWP_NOZORDER) != 0
            && SetWindowPos(cef, HWND_TOP, 0, 0, size.0, size.1, SWP_NOZORDER) != 0;
        if !ok {
            return Err(tr("Windows refused to resize the client (start Lookout as administrator)").into());
        }
    }
    Ok(size)
}

#[cfg(not(windows))]
pub fn fix_window(_zoom: f64, _base_w: i32, _base_h: i32) -> Result<(i32, i32), String> {
    Err(tr("only available on Windows").into())
}

// ---------------------------------------------------------------- Payloads

/// Body of `PUT /lol-lobby/v1/lobby/members/localMember/player-slots` that
/// picks a Swarm champion (the map and difficulty ride in the spell slots).
pub fn strawberry_slots(champion: i64, map_item: i64, difficulty: i64) -> Value {
    json!([{ "championId": champion, "positionPreference": "UNSELECTED", "spell1": map_item.max(1), "spell2": difficulty.max(1) }])
}

/// Body of `PATCH /lol-loadouts/v4/loadouts/{id}` that sets the Swarm difficulty.
pub fn strawberry_difficulty(difficulty: i64) -> Value {
    json!({ "loadout": { "STRAWBERRY_DIFFICULTY": { "inventoryType": "STRAWBERRY_LOADOUT_ITEM", "itemId": difficulty } } })
}

/// Swarm maps of `strawberry-hub.json`: (name, contentId, itemId).
pub fn strawberry_maps(hub: &Value) -> Vec<(String, String, i64)> {
    hub.get(0)
        .and_then(|h| h.get("MapDisplayInfoList"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let v = m.get("value")?;
            let map = v.get("Map")?;
            Some((s(v, "Name").to_string(), s(map, "ContentId").to_string(), i(map, "ItemId")))
        })
        .collect()
}

/// True for the Swarm-only champion ids (3000-3999).
pub fn is_swarm_champion(id: i64) -> bool {
    (3000..4000).contains(&id)
}

/// Every emote slot of the account loadout.
const EMOTE_SLOTS: [&str; 13] = [
    "EMOTES_ACE",
    "EMOTES_FIRST_BLOOD",
    "EMOTES_VICTORY",
    "EMOTES_WHEEL_CENTER",
    "EMOTES_WHEEL_UPPER",
    "EMOTES_WHEEL_RIGHT",
    "EMOTES_WHEEL_UPPER_RIGHT",
    "EMOTES_WHEEL_UPPER_LEFT",
    "EMOTES_WHEEL_LOWER",
    "EMOTES_START",
    "EMOTES_WHEEL_LEFT",
    "EMOTES_WHEEL_LOWER_RIGHT",
    "EMOTES_WHEEL_LOWER_LEFT",
];

/// Body of `PATCH /lol-loadouts/v4/loadouts/{id}` that empties every emote slot.
pub fn clear_emotes_body() -> Value {
    let slots: serde_json::Map<String, Value> =
        EMOTE_SLOTS.iter().map(|k| (k.to_string(), json!({ "inventoryType": "EMOTE", "itemId": -1 }))).collect();
    json!({ "loadout": slots })
}

/// Prestige crest Riot shows to players below level 525 (none, in effect).
const FIXED_PRESTIGE_CREST: i64 = 22;

/// Body of `PUT /lol-regalia/v2/current-summoner/regalia` that hides the
/// prestige level crest, keeping the current banner type.
pub fn prestige_crest_body(regalia: &Value) -> Value {
    json!({ "preferredCrestType": "prestige", "preferredBannerType": regalia.get("bannerType").cloned().unwrap_or(Value::Null), "selectedPrestigeCrest": FIXED_PRESTIGE_CREST })
}

/// Body of `POST /lol-challenges/v1/update-player-preferences/` that removes
/// every displayed challenge token, keeping the banner accent from
/// `/lol-chat/v1/me` (`lol.bannerIdSelected`).
pub fn remove_tokens_body(chat_me: &Value) -> Value {
    json!({ "challengeIds": [], "bannerAccent": chat_me.pointer("/lol/bannerIdSelected").cloned().unwrap_or(Value::Null) })
}

/// Banner accent of last season's ranked banner.
pub const LAST_SEASON_BANNER: &str = "2";

/// Body of `POST /lol-summoner/v1/current-summoner/summoner-profile`.
pub fn profile_body(key: &str, value: Value) -> Value {
    json!({ "key": key, "value": value })
}

// ---------------------------------------------------------------- Readers

/// A skin usable as profile background.
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileSkin {
    /// Skin id (`backgroundSkinId`).
    pub id: i64,
    /// Display name.
    pub name: String,
    /// Wide splash art path, for the preview.
    pub splash: String,
    /// Content ids of the skin's augments (`backgroundSkinAugments`), may be empty.
    pub augments: Vec<String>,
}

/// Background skins of a champion (`champions/{id}.json`): every skin plus
/// the tiers of quest skins, without duplicates.
pub fn profile_skins(champion: &Value) -> Vec<ProfileSkin> {
    let augments = |v: &Value| -> Vec<String> {
        v.pointer("/skinAugments/augments")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|a| a.get("overlays").is_some_and(|o| !o.is_null()))
            .map(|a| s(a, "contentId").to_string())
            .filter(|c| !c.is_empty())
            .collect()
    };
    let mut out: Vec<ProfileSkin> = Vec::new();
    let push = |v: &Value, out: &mut Vec<ProfileSkin>| {
        let id = i(v, "id");
        if id > 0 && !out.iter().any(|k| k.id == id) {
            out.push(ProfileSkin { id, name: s(v, "name").into(), splash: s(v, "uncenteredSplashPath").into(), augments: augments(v) });
        }
    };
    for sk in champion.get("skins").and_then(Value::as_array).into_iter().flatten() {
        push(sk, &mut out);
        for t in sk.pointer("/questSkinInfo/tiers").and_then(Value::as_array).into_iter().flatten() {
            push(t, &mut out);
        }
    }
    out
}

/// A skin offered in champion select.
#[derive(Clone, Debug, PartialEq)]
pub struct CarouselSkin {
    /// Skin (or chroma) id, for `selectedSkinId`.
    pub id: i64,
    /// Display name.
    pub name: String,
    /// Tile image path.
    pub tile: String,
    /// True for a chroma of the previous skin.
    pub chroma: bool,
}

/// Owned skins and chromas of `skin-carousel-skins`, in carousel order.
pub fn carousel_skins(list: &Value) -> Vec<CarouselSkin> {
    let mut out = Vec::new();
    for sk in list.as_array().into_iter().flatten() {
        if !b(sk, "unlocked") || b(sk, "disabled") {
            continue;
        }
        out.push(CarouselSkin { id: i(sk, "id"), name: s(sk, "name").into(), tile: s(sk, "tilePath").into(), chroma: false });
        for ch in sk.get("childSkins").and_then(Value::as_array).into_iter().flatten() {
            if b(ch, "unlocked") && !b(ch, "disabled") {
                let tile = [s(ch, "tilePath"), s(ch, "chromaPreviewPath"), s(sk, "tilePath")].into_iter().find(|t| !t.is_empty()).unwrap_or("");
                out.push(CarouselSkin { id: i(ch, "id"), name: s(ch, "name").into(), tile: tile.into(), chroma: true });
            }
        }
    }
    out
}

/// The local player's entry in the champion-select team, if any.
pub fn my_cell(session: &Value) -> Option<&Value> {
    let me = i(session, "localPlayerCellId");
    session.get("myTeam").and_then(Value::as_array)?.iter().find(|m| i(m, "cellId") == me)
}

/// Champion the local player currently has in champion select (0 = none).
pub fn my_champion(session: &Value) -> i64 {
    my_cell(session).map(|m| i(m, "championId")).unwrap_or(0)
}

/// Champion ids on the ARAM bench (empty when the mode has no bench).
pub fn bench_champions(session: &Value) -> Vec<i64> {
    if !b(session, "benchEnabled") {
        return Vec::new();
    }
    session.get("benchChampions").and_then(Value::as_array).into_iter().flatten().map(|c| i(c, "championId")).filter(|&id| id > 0).collect()
}

/// Number of rewards to select in a grant or mission (at least 1).
fn pick_count(max: i64, available: usize) -> usize {
    (max.max(1) as usize).min(available)
}

/// Body of `POST /lol-rewards/v1/grants/{id}/select` with the chosen reward ids.
pub fn grant_selection(grant: &Value, chosen: &[String]) -> Value {
    json!({
        "grantId": grant.pointer("/info/id").cloned().unwrap_or(Value::Null),
        "rewardGroupId": grant.pointer("/rewardGroup/id").cloned().unwrap_or(Value::Null),
        "selections": chosen,
    })
}

/// Reward ids of a grant, and how many may be chosen.
pub fn grant_rewards(grant: &Value) -> (Vec<String>, usize) {
    let ids: Vec<String> = grant
        .pointer("/rewardGroup/rewards")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|r| s(r, "id").to_string())
        .collect();
    let max = grant.pointer("/rewardGroup/selectionStrategyConfig/maxSelectionsAllowed").and_then(Value::as_i64).unwrap_or(1);
    let n = pick_count(max, ids.len());
    (ids, n)
}

/// Default choice for a grant: the first rewards up to the allowed count
/// (Akari picked at random; the user can change the choice in the page).
pub fn default_grant_choice(grant: &Value) -> Vec<String> {
    let (ids, n) = grant_rewards(grant);
    ids.into_iter().take(n).collect()
}

/// Body of `PUT /lol-missions/v1/player/{id}` that claims a mission's
/// rewards: the first reward groups up to `rewardStrategy.selectMaxGroupCount`.
pub fn mission_claim(mission: &Value) -> Value {
    let groups: Vec<String> =
        mission.get("rewards").and_then(Value::as_array).into_iter().flatten().map(|r| s(r, "rewardGroup").to_string()).collect();
    let max = mission.pointer("/rewardStrategy/selectMaxGroupCount").and_then(Value::as_i64).unwrap_or(1);
    let n = pick_count(max, groups.len());
    json!({ "rewardGroups": groups.into_iter().take(n).collect::<Vec<_>>() })
}

/// Missions waiting for the player to choose their rewards.
pub fn claimable_missions(list: &Value) -> Vec<Value> {
    list.as_array().into_iter().flatten().filter(|m| s(m, "status") == "SELECT_REWARDS").cloned().collect()
}

/// Event-hub events with unclaimed rewards.
pub fn claimable_events(list: &Value) -> Vec<Value> {
    list.as_array().into_iter().flatten().filter(|e| e.pointer("/eventInfo/unclaimedRewardCount").and_then(Value::as_i64).unwrap_or(0) > 0).cloned().collect()
}

/// True when a friend is in a game that can be spectated (same rule as the
/// client: busy, in game, with a puuid and a spectator key).
pub fn friend_spectatable(f: &Value) -> bool {
    s(f, "availability") == "dnd"
        && f.pointer("/lol/gameStatus").and_then(Value::as_str).is_some_and(|g| g.eq_ignore_ascii_case("ingame"))
        && !friend_puuid(f).is_empty()
        && f.pointer("/lol/spectatorKey").and_then(Value::as_str).is_some_and(|k| !k.is_empty())
}

/// Puuid of a friend (top level, or inside `lol` on older clients).
pub fn friend_puuid(f: &Value) -> &str {
    let p = s(f, "puuid");
    if p.is_empty() {
        f.pointer("/lol/puuid").and_then(Value::as_str).unwrap_or("")
    } else {
        p
    }
}

/// Body of `POST /lol-spectator/v1/spectate/launch` for a friend.
pub fn spectate_body(f: &Value) -> Value {
    json!({ "puuid": friend_puuid(f), "spectatorKey": f.pointer("/lol/spectatorKey").and_then(Value::as_str).unwrap_or("") })
}

/// Riot ID of a friend (`Name#TAG`), falling back to the legacy name.
pub fn friend_name(f: &Value) -> String {
    let (n, t) = (s(f, "gameName"), s(f, "gameTag"));
    if n.is_empty() {
        s(f, "name").to_string()
    } else if t.is_empty() {
        n.to_string()
    } else {
        format!("{n}#{t}")
    }
}

/// Queue ids the player (or party) can queue for, from the eligibility list.
pub fn eligible_queues(list: &Value) -> Vec<i64> {
    let mut ids: Vec<i64> = list.as_array().into_iter().flatten().filter(|q| b(q, "eligible")).map(|q| i(q, "queueId")).filter(|&id| id > 0).collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dodge_call_is_encoded() {
        assert_eq!(
            dodge_path(),
            "/lol-login/v1/session/invoke?destination=lcdsServiceProxy&method=call&args=%5B%22%22%2C%22teambuilder-draft%22%2C%22quitV2%22%2C%22%22%5D"
        );
        assert_eq!(dodge_body()["data"][2], "quitV2");
    }

    #[test]
    fn config_paths_follow_region() {
        let d = config_dir(r"C:\Riot Games\League of Legends", "EUW");
        assert!(d.ends_with(Path::new("League of Legends").join("Config")));
        let t = config_dir(r"D:\WeGameApps\LOL\LeagueClient", "TENCENT");
        assert!(t.ends_with(Path::new("LOL").join("Game").join("Config")));
        assert!(recommended_dir("C:/x", "NA").ends_with(Path::new("Config").join("Global").join("Recommended")));
    }

    #[test]
    fn window_size_and_centre() {
        assert_eq!(window_size(1280, 720, 0.8), (1024, 576));
        assert_eq!(window_size(1600, 900, 1.0), (1600, 900));
        assert_eq!(centered((1920, 1080), (1280, 720)), (320, 180));
    }

    #[test]
    fn parses_riot_client_installs() {
        let text = r#"{"associated_client":{"C:/Riot Games/League of Legends/":"C:/Riot Games/Riot Client/RiotClientServices.exe"},"rc_default":"C:/x/RiotClientServices.exe"}"#;
        let (dirs, rcs) = parse_riot_installs(text);
        assert_eq!(dirs, vec!["C:/Riot Games/League of Legends/".to_string()]);
        assert_eq!(rcs.as_deref(), Some("C:/Riot Games/Riot Client/RiotClientServices.exe"));
        let (dirs, rcs) = parse_riot_installs(r#"{"rc_live":"E:/RC/RiotClientServices.exe"}"#);
        assert!(dirs.is_empty());
        assert_eq!(rcs.as_deref(), Some("E:/RC/RiotClientServices.exe"));
        assert_eq!(parse_riot_installs("not json"), (Vec::new(), None));
    }

    #[test]
    fn settings_lock_round_trip() {
        let dir = std::env::temp_dir().join(format!("lookout-tools-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(settings_locked(&dir), None);
        assert!(set_settings_locked(&dir, true).is_err());
        std::fs::write(dir.join("PersistedSettings.json"), "{}").unwrap();
        std::fs::write(dir.join("game.cfg"), "").unwrap();
        assert_eq!(settings_locked(&dir), Some(false));
        assert_eq!(set_settings_locked(&dir, true).unwrap(), 2);
        assert_eq!(settings_locked(&dir), Some(true));
        assert_eq!(set_settings_locked(&dir, false).unwrap(), 2);
        assert_eq!(settings_locked(&dir), Some(false));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn item_sets_write_and_clear() {
        let dir = std::env::temp_dir().join(format!("lookout-itemsets-test-{}", std::process::id())).join("Recommended");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(clear_item_sets(&dir).unwrap(), 0);
        write_item_sets(&dir, &[(format!("{ITEM_SET_PREFIX}-aatrox"), json!({"title": "x"}))], true).unwrap();
        std::fs::write(dir.join("akari1abc.json"), "{}").unwrap();
        std::fs::write(dir.join("mine.json"), "{}").unwrap();
        assert_eq!(count_item_sets(&dir), 2);
        assert_eq!(clear_item_sets(&dir).unwrap(), 2);
        assert!(dir.join("mine.json").exists());
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn swarm_payloads() {
        assert_eq!(strawberry_slots(3147, 0, 2)[0]["spell1"], 1);
        assert_eq!(strawberry_slots(3147, 5, 2)[0]["spell2"], 2);
        assert_eq!(strawberry_difficulty(3)["loadout"]["STRAWBERRY_DIFFICULTY"]["itemId"], 3);
        let hub = json!([{"MapDisplayInfoList": [{"value": {"Name": "Lab", "Map": {"ContentId": "abc", "ItemId": 4}}}]}]);
        assert_eq!(strawberry_maps(&hub), vec![("Lab".to_string(), "abc".to_string(), 4)]);
        assert!(is_swarm_champion(3147) && !is_swarm_champion(147));
    }

    #[test]
    fn profile_payloads() {
        assert_eq!(clear_emotes_body()["loadout"].as_object().unwrap().len(), 13);
        let r = prestige_crest_body(&json!({"bannerType": "lastSeasonHighestRank"}));
        assert_eq!(r["selectedPrestigeCrest"], 22);
        assert_eq!(r["preferredBannerType"], "lastSeasonHighestRank");
        assert_eq!(remove_tokens_body(&json!({"lol": {"bannerIdSelected": "7"}}))["bannerAccent"], "7");
        assert_eq!(profile_body("backgroundSkinId", json!(1001))["value"], 1001);
    }

    #[test]
    fn reads_profile_and_carousel_skins() {
        let champ = json!({"skins": [
            {"id": 1000, "name": "Base", "uncenteredSplashPath": "/a"},
            {"id": 1001, "name": "Quest", "questSkinInfo": {"tiers": [{"id": 1001}, {"id": 1002, "name": "Tier 2"}]},
             "skinAugments": {"augments": [{"contentId": "aug1", "overlays": []}, {"contentId": "aug2"}]}}
        ]});
        let skins = profile_skins(&champ);
        assert_eq!(skins.iter().map(|k| k.id).collect::<Vec<_>>(), vec![1000, 1001, 1002]);
        assert_eq!(skins[1].augments, vec!["aug1".to_string()]);
        let carousel = json!([
            {"id": 1, "name": "A", "unlocked": true, "childSkins": [{"id": 11, "unlocked": true}, {"id": 12, "unlocked": false}]},
            {"id": 2, "name": "B", "unlocked": false}
        ]);
        let c = carousel_skins(&carousel);
        assert_eq!(c.iter().map(|k| (k.id, k.chroma)).collect::<Vec<_>>(), vec![(1, false), (11, true)]);
    }

    #[test]
    fn reads_champ_select_session() {
        let cs = json!({"localPlayerCellId": 2, "benchEnabled": true,
            "benchChampions": [{"championId": 1}, {"championId": 0}, {"championId": 99}],
            "myTeam": [{"cellId": 1, "championId": 5}, {"cellId": 2, "championId": 7}]});
        assert_eq!(my_champion(&cs), 7);
        assert_eq!(bench_champions(&cs), vec![1, 99]);
        assert!(bench_champions(&json!({"benchEnabled": false, "benchChampions": [{"championId": 1}]})).is_empty());
    }

    #[test]
    fn reward_payloads() {
        let g = json!({"info": {"id": "g1"}, "rewardGroup": {"id": "rg", "selectionStrategyConfig": {"maxSelectionsAllowed": 2},
            "rewards": [{"id": "a"}, {"id": "b"}, {"id": "c"}]}});
        assert_eq!(default_grant_choice(&g), vec!["a".to_string(), "b".to_string()]);
        let body = grant_selection(&g, &["c".into()]);
        assert_eq!(body, json!({"grantId": "g1", "rewardGroupId": "rg", "selections": ["c"]}));
        let m = json!({"status": "SELECT_REWARDS", "rewards": [{"rewardGroup": "x"}, {"rewardGroup": "y"}]});
        assert_eq!(mission_claim(&m), json!({"rewardGroups": ["x"]}));
        assert_eq!(claimable_missions(&json!([m, {"status": "COMPLETED"}])).len(), 1);
        assert_eq!(claimable_events(&json!([{"eventInfo": {"unclaimedRewardCount": 2}}, {"eventInfo": {}}])).len(), 1);
    }

    #[test]
    fn friends_and_queues() {
        let f = json!({"availability": "dnd", "gameName": "Kai", "gameTag": "EUW", "lol": {"gameStatus": "inGame", "puuid": "p1", "spectatorKey": "k"}});
        assert!(friend_spectatable(&f));
        assert_eq!(spectate_body(&f), json!({"puuid": "p1", "spectatorKey": "k"}));
        assert_eq!(friend_name(&f), "Kai#EUW");
        assert!(!friend_spectatable(&json!({"availability": "chat"})));
        let q = json!([{"queueId": 450, "eligible": true}, {"queueId": 420, "eligible": false}, {"queueId": 400, "eligible": true}]);
        assert_eq!(eligible_queues(&q), vec![400, 450]);
    }
}
