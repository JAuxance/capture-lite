<div align="center">

<img src="docs/brand/lookout-icon.svg" width="96" height="96" alt="Lookout logo">

# Lookout

**Lightweight game recorder for Windows, written in Rust.**

Automatic game recording, 100% GPU capture, video library, clips, League of Legends highlights and a League client companion.

[![Latest version](https://img.shields.io/github/v/release/JAuxance/capture-lite?label=version)](https://github.com/JAuxance/capture-lite/releases/latest)
[![MIT license](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
![Windows 10/11](https://img.shields.io/badge/Windows-10%20%7C%2011-0078D6)
![Rust](https://img.shields.io/badge/Rust-2021-DEA584)

[Download](https://github.com/JAuxance/capture-lite/releases/latest) · [☕ Support](https://buymeacoffee.com/auxance) · [Features](#features) · [League client](#league-client) · [Build](#building-from-source) · [Architecture](#architecture)

</div>

---

## Features

| | |
| --- | --- |
| **Automatic recording** | Starts when a game launches and stops when it ends: League of Legends, VALORANT, Counter-Strike 2, Fortnite, Rocket League, Apex Legends (pick which ones in the settings). |
| **In the background** | Closing the window tucks it into the notification area: the app keeps recording games. During a game, the window hides, then comes back at the end on the recorded video. Only one instance runs at a time: launching the app again from a shortcut brings back the existing window. |
| **Manual recording** | **F9** (global shortcut, works in game) to start or stop. |
| **Instant clip** | **F8** during a recording: the last 30 seconds are saved as a Replay, and the recording continues. |
| **100% GPU capture** | With an NVIDIA card, screen frames go straight from Desktop Duplication to NVENC, without going through the CPU. |
| **Alt-tab resistant** | When Windows takes away access to the screen (exclusive fullscreen game, loading screen, UAC), capture resumes within a second in the same video. |
| **Sound** | System sound (WASAPI loopback) and microphone, with a choice of devices, volumes and built-in AI noise reduction (also removes keyboard clicks), mixed into the video. The sound of some apps (Spotify, Discord…) can be excluded from the recording without muting them for you (Windows 10 2004+). |
| **LoL highlights** | Kills, deaths, assists, multikills, dragons, barons… read live through the game's local API, shown on the timeline and as K/D/A on the thumbnails. |
| **LoL assistant** (off by default) | Minimap reminder beep, and a panel of the enemy summoner spells over the game: click a spell when it is used to time it. Nothing is read from the game's memory or the screen, and nothing is typed on your behalf. If LoL is not in borderless windowed mode, the settings point it out; Lookout only changes the game's config on a click. |
| **League client** | Ongoing game (every player's rank, stats and premades), match history of any Riot ID, champion select and game flow automation, per-champion runes and summoner spells, and a toolkit of one-shot client tools. See [League client](#league-client). |
| **Automatic titles** | Champion, K/D/A, best multikill and result of the game. |
| **Library** | Filters by type and by game, search, favorites, renaming, trash. |
| **Built-in player** | Playback with sound, fullscreen, jump to each highlight. Seeks in ~0.2 s, instant preview while dragging on the timeline, frame by frame (`,` `.`), ← → 5 s, Shift + ← → 1 s. |
| **Clips** | Trim start/end without re-encoding. |
| **Discord export** | Re-encodes the video (or the selection) to fit in 10 or 20 MB and copies it to the clipboard: Ctrl+V in Discord. |
| **Death review** | "Review my deaths" plays each death in turn (20 s before, 3 s pause after); the cause is picked in one click. |
| **Annotations** | Arrows, lines, rectangles, triangles, circles, freehand strokes, text and laser pointer drawn on the video, attached to the moment and marked on the timeline. |
| **Publish to YouTube** | Upload in the background from the player, with title, description and visibility. |
| **HEVC and slimming** | Recording in HEVC (≈ 35% smaller, if the card allows it). Non-favorite videos can be re-encoded to HEVC after N days, outside games, checking the resulting video before replacing the original. |
| **Automatic cleanup** | Space limit, maximum age, emptying of the trash. Favorites are never deleted. |
| **Coach mode** | A coach watches a player's videos from their own Lookout, remotely, with no storage server. The player gives a code and accepts each new coach. **Watch together** syncs playback, cursors and drawings live. Summary and homework at the end of a review, review requests (the coach is notified right away), player sheet, and videos downloaded ahead of time to review offline. |
| **English and French** | The interface follows the Windows display language, or the one chosen in Settings › General. League player jargon stays in English. |
| **Updates** | Silent and signed: only what changed is downloaded, the app is replaced while it runs, and the new version starts with the next launch. |

## Installation

1. Download `Lookout-Setup.exe` from the [latest release](https://github.com/JAuxance/capture-lite/releases/latest).
2. Run it: the installation is for the current user, without administrator rights, in `%LOCALAPPDATA%\Programs\Lookout`.

FFmpeg is included with the installer.

**Windows warnings.** Lookout is not code-signed yet: a signing certificate costs about €70 a year. Until then:

- **SmartScreen** may ask for confirmation on the first launch: "More info", then "Run anyway".
- **Smart App Control**, if it is on (it is only enabled on some fresh Windows 11 installs), blocks the installer with no way to allow it for one file. Installing requires turning it off in Windows Security › App & browser control › Smart App Control settings. This lowers Windows' protection against every unsigned program, not only Lookout, and on some Windows versions turning it back on requires reinstalling Windows.

[☕ Buying a coffee](https://buymeacoffee.com/auxance) helps pay for the certificate that will remove these warnings.

**Requirements:** 64-bit Windows 10 or 11. An NVIDIA (NVENC), AMD (AMF) or Intel (Quick Sync) GPU is recommended. Without a compatible GPU, encoding is done on the CPU (x264).

## Usage

| Action | How |
| --- | --- |
| Start / stop a recording | **F9** (can be changed in Settings › Shortcuts) |
| Record a game | Automatic as soon as the game is detected |
| Reopen the window | Click the Lookout icon in the notification area |
| Really quit | Right-click the icon › Quit |
| Play / pause | Space |
| Forward / back 5 s | → / ← |
| Fullscreen | F or double-click |
| Create a clip | Scissors button in the player, then the yellow handles on the timeline |
| Save the last 30 seconds | **F8** during a recording (Settings › Shortcuts) |

Videos are saved by default in `Videos\Lookout`. These two behaviors can be turned off in Settings › General: "Close to the notification area" and "Hide during games".

### Quality

| Preset | Capture through the CPU | 100% GPU capture (NVIDIA) |
| --- | --- | --- |
| Low | 720p · 30 fps · 5.3 Mb/s | Screen resolution, adjusted bitrate |
| Standard | 720p · 60 fps · 8 Mb/s | Screen resolution, adjusted bitrate |
| High | 1080p · 60 fps · 15 Mb/s | Screen resolution, adjusted bitrate |
| Custom | Height, fps and bitrate of your choice | Bitrate adjusted from the setting |

With GPU capture, the video keeps the native resolution of the screen (GPU scaling is not available with FFmpeg). The bitrate is raised proportionally for comparable quality (about 19 Mb/s at 1440p for the Standard preset). The exact setting is shown under the Video section.

### Publishing to YouTube (optional)

Uploading uses your own Google project; no key is shipped with the app.

1. On [console.cloud.google.com](https://console.cloud.google.com), create a project and enable **YouTube Data API v3**.
2. In "OAuth consent screen", choose the External type and add your address under **Test users**.
3. In "Credentials", create an **OAuth client ID** of type **Desktop app**.
4. Paste the client ID and the client secret in Settings › YouTube, then "Sign in".

As long as the Google project is not verified, YouTube may force uploaded videos to private, and the free quota allows about six uploads per day.

## League client

The **League client** section of the sidebar talks to the running League client through its local API, the one the client's own interface uses. Nothing reads game memory. Most features are ported from [League Akari](https://github.com/LeagueAkari/LeagueAkari) (MIT), with some of its bugs fixed. The top of the sidebar shows your League account (icon, Riot ID, rank); a click opens your match history.

- **Ongoing game**: opens by itself when a game starts. From the lobby or champion select to the end of the game: each player's rank, recent games, score, mastery, tags and inferred premades. Players Riot hides in ranked champion select stay hidden.
- **Match history**: any player by Riot ID (`name#tag`), in tabs: profile, ranked, recent performance, champions, players met recently, game details. Players can be tagged with a note, recalled in champion select.
- **Automation** (off by default): accept matches, honor, play again, reconnect, auto pick / ban / bench swap / trade answers in champion select, chat auto reply and status. Each planned action is announced by a chat notice only you see.
- **Runes and summoner spells**: per-champion presets (by mode and position), applied when the champion changes in champion select; recommended builds can be imported from OP.GG.
- **Respawn countdown**: shown in the sidebar during a game.
- **Toolkit**: game flow actions, lobby creation for any queue, champion select (bench, skins), friends (spectate, bulk removal), profile cosmetics, reward claiming, and client tools (launch, restart its interface, fix its window size, lock the game settings file).

Settings are saved in `client.json`, tagged players and players met in `players.sqlite3`, both next to the database.

## Coach mode

The coach watches the videos stored on the player's PC, read-only and with no storage server: live, or after downloading them ahead of time to review offline.

**Player side.** The coaches who follow you appear in the sidebar, under **My coaches** (green dot: they are watching your videos right now).

1. In Settings › Coaching, turn on **Let a coach see my videos**.
2. Click **Copy** and send the code to the coach.
3. When the coach connects, a window offers **Refuse**, **This time** or **Always accept**. During a game, the request waits until the window is shown again.
4. Connected coaches and those always accepted appear in Settings › Coaching: **Disconnect** or **Remove**. **Change** creates a new code: the old one and all authorizations stop being valid.

**Coach side.**

1. In the sidebar, click **Follow a player**, then paste the code.
2. Once the player agrees, their library is displayed (thumbnails, titles, K/D/A, highlights) and the videos play as if they were local, with seeking in the timeline.
3. The player stays in the sidebar to reconnect in one click. Right-click, then **Forget this player**, to remove them.

**Annotations.** In the player, **D** (or the pencil) pauses the video and opens the drawing bar:

- **tools**: arrow (1), line (2), rectangle (3), triangle (4), circle (5), freehand stroke (6), text (7: click where to write, Enter to confirm) and laser pointer (8), which leaves no trace;
- **colors**: red, green, yellow, white;
- **Ctrl+Z** undoes, **Del** erases the moment on screen, **Esc** or **D** leaves.

Drawings stay attached to their moment: they reappear for ~2.5 s when playback passes over them, and a marker on the timeline lets you go right back to it. A coach's drawings are saved on the player's PC, who sees them in their own player. The player can erase any annotation; the coach only erases their own.

**Review done.** The coach clicks **Review done**: up to 3 key points (moments of the video) and a homework assignment. The player sees a green "Reviewed · *coach*" badge on the thumbnail, a "Review by *coach*" card in the panel (clickable key points, homework, **Read** checkbox) and a notification. At the next review, the coach says whether the previous homework was done.

**Review request.** The player clicks **Request a review** on a video: one question and up to 5 moments. The coach sees a hand on the thumbnail and the **To review** filter. The chosen coaches are notified right away (or as soon as their Lookout opens): a message, and a badge on the player in their sidebar. The request closes when a coach finishes the review.

**Player sheet.** Coach side: latest homework (done or not), review history and causes of their deaths.

**Offline.** The coach downloads ahead of time, in this order: review requests, the chosen videos (**Download**), then, if the option is on, recent games not reviewed yet. Downloads pause during the player's games and respect a maximum size (Settings › Coach: offline videos). Player offline: the last library stays displayed, downloaded videos play, and annotations and reviews are sent on reconnection. In the sidebar, a badge on each followed player counts their pending review requests.

**During a game.** The coach can keep watching: the player only reads files from disk and sends them, which costs the game very little. Only the upload bandwidth is used (about 19 Mb/s at 1440p). On a small connection, **Pause during my games** (Settings › Coaching) suspends playback for the duration of the game.

**Watch together.** During a call (Discord…), the coach opens one of the player's videos and clicks **Watch together**. The player receives the proposal; if they accept, the video opens on their side and both see the same frame at the same time:

- either one can pause, seek or step frame by frame, and the other follows in less than a second;
- the other person's cursor is shown with their name, and so is their laser pointer;
- each one's drawings appear right away on the other side;
- if both act at the same moment, the coach keeps control;
- **Leave**, in the player bar, stops it for both. Both must be on 1.5.0 or later.

**Requirements.**

- The player's PC must be on, with Lookout open (the notification area is enough).
- Playback requires the player to have an upload speed at least equal to the video's bitrate, about 19 Mb/s at 1440p with the default settings. Below that, playback pauses to buffer.
- Windows Firewall may ask you to allow Lookout on first use.

**How it works.**

- **Connection**: peer to peer with [iroh](https://iroh.computer) (encrypted QUIC, ed25519 identities, NAT traversal). If the direct connection fails, it goes through n0's public relays. The player's code is their public key, and the private key stays in `%APPDATA%\Lookout\identity.key`.
- **What the coach can ask for**: the list of videos outside the trash (without local paths), their thumbnails and byte ranges of those videos, designated by their identifier. Never a file path. Possible writes: their own annotations (500 per video), their review with its key points and homework, and their verdict on their own homework assignments. Everything is validated, and the author is set by the player from the identity of the connection. Turning Coach mode off cuts all access immediately.
- **What the coach checks**: everything coming from the player (identifiers, names, texts, sizes) is checked before being displayed or written to their disk, and FFmpeg only opens these videos as MP4 over HTTP.
- **Playback on the coach side**: a small local HTTP server (`127.0.0.1`, random token) translates the `Range` requests of the FFmpeg player into reads on the player's PC, in 1 MiB blocks kept in memory with read-ahead.
- **Cache**: thumbnails, the last library and downloaded videos are in `%LOCALAPPDATA%\Lookout\remote`, one folder per player. **Forget this player** deletes their folder; **Clear cache** deletes everything.

## Architecture

```
src/
├── main.rs        startup, background tasks (monitoring, game detection, cleanup)
├── app.rs         egui interface: library, player, settings
├── app/coach.rs   Coach mode interface
├── app/draw.rs    annotation tools of the player
├── app/notes_panel.rs, coaching.rs, inbox.rs, export.rs
│                  death review, reviews and review requests, offline pickup, Discord export
├── notes.rs       reviewed deaths, key points, review questions, validation
├── slim.rs        slimming of old videos (HEVC)
├── discord.rs, clipboard.rs   Discord export, copying a file to the clipboard
├── annotate.rs    shapes, validation and drawing of annotations
├── recorder.rs    capture engine: FFmpeg processes, segments, recordings, restarts
├── ffmpeg.rs      detection of FFmpeg and encoders, concatenation, trimming, thumbnails
├── audio.rs       WASAPI capture (cpal) to named pipes read by FFmpeg
├── appsound.rs    per-app sound (WASAPI process loopback) to exclude apps
├── games.rs       game detection by process name
├── app/league/    League client section: ongoing game, match history, automation, toolkit
├── app/account.rs League account at the top of the sidebar
├── app/live.rs    Watch together
├── lcu/           League client companion: discovery, API and event stream, state mirror,
│                  game flow, champion select, champion presets, history (LCU / SGP), analysis,
│                  ongoing game, tagged players, respawn timer, toolkit back end
├── lol.rs         game events (Live Client Data API, 127.0.0.1:2999)
├── lol_config.rs  reading and targeted fix of the game's window mode
├── overlay/       LoL assistant overlay: enemy summoner spell timers
├── beep.rs        minimap reminder beep
├── stats_link.rs  stats site link and logo
├── titles.rs      automatic titles
├── player.rs      built-in video player
├── preview.rs     hover preview of library cards
├── i18n.rs        translations (English source, French from locales/fr.json)
├── theme.rs       visual identity (violet theme, Phosphor icons)
├── settings.rs, hotkeys.rs, paths.rs   settings, global shortcuts, data folders
├── snapshot.rs, app/snap.rs   snapshot mode: a PNG of each screen, for UI checks
├── db.rs          SQLite database (videos, favorites, trash, clips, settings)
├── updater.rs     updates through GitHub Releases
├── signing.rs     Ed25519 signing of updates
├── remote/        Coach mode: identity, protocol (mod), player (host), coach (client), playback proxy (proxy), offline (offline)
├── window.rs      notification area icon, hidden / reshown window
├── single.rs      single instance (named mutex, the 2nd brings back the 1st)
└── youtube.rs     OAuth and YouTube upload
locales/           French translations
installer/         standalone installer / uninstaller (app + FFmpeg compressed inside)
scripts/           release publishing script
```

**Capture.** A single FFmpeg process captures the screen (Desktop Duplication `ddagrab`, or GDI) and the sound, and writes 2 s MPEG-TS segments with one keyframe per second. A recording then joins its segments end to end with `-c copy`, without re-encoding: saving is almost instant.

**Losing the screen.** `ddagrab` stops when Windows takes away access to the screen (`DXGI_ERROR_ACCESS_LOST`). FFmpeg's log is monitored: capture is restarted at once, continuing the segment numbering, and the recording in progress spans both processes.

**Encoder.** Automatic choice in the order NVENC, AMF, Quick Sync, then x264. Each encoder is actually tested before being selected.

**Robustness.** FFmpeg is attached to a Windows Job Object: it stops with the app, even after a crash. A recording in progress is finalized on exit.

**Data.** Settings and library in `%APPDATA%\Lookout\db.sqlite3`. Temporary segments and capture log (`capture.log`) in `%LOCALAPPDATA%\Lookout`.

## Updates

Updates are silent: nothing is asked and nothing is shown. At startup and then every 6 hours, the app checks the latest release of this repository. When a newer version is out:

1. the app downloads the release's manifest (`lookout-update.json`), which lists each installed file with its SHA-256 hash, and verifies its Ed25519 signature (`lookout-update.json.sig`), made with a private key that never leaves the publishing PC; an unsigned version is ignored;
2. only the files whose hash differs from the installed ones are downloaded, compressed (`Lookout.exe.z`, and `ffmpeg.exe.z` when FFmpeg changed), and checked against the manifest;
3. the new `Lookout.exe` takes the place of the installed one while the app keeps running (Windows lets a running executable be renamed); a new FFmpeg waits next to the old one until the next start;
4. the new version runs from the next start of the app. If the window is in the notification area or minimized and nothing is in progress (game, recording, export, upload, coach session), the app restarts by itself, unseen. With the window open it is left alone; Settings › General shows the installed version and a "Restart now" button.

Versions up to 2.14.1 update through the installer (`CaptureLite-Setup.exe --update`), which is still published for them and now runs without a window.

Only files served by this repository's releases are accepted. A development build, or any copy not put in place by the installer, never updates itself. A debug build reads the release files from the folder named by `LOOKOUT_UPDATE_FEED` instead of GitHub, to try an update without publishing one.

## Building from source

Prerequisites: [Rust](https://rustup.rs) (MSVC toolchain) and the Visual Studio Build Tools.

```powershell
git clone https://github.com/JAuxance/capture-lite.git
cd capture-lite
cargo build --release
cargo test --release
```

The app looks for FFmpeg in this order: path given in the settings, next to the executable, then in the `PATH`. The [essentials build from gyan.dev](https://www.gyan.dev/ffmpeg/builds/) works.

If linking fails with `LNK1104` because the path is too long, set a shorter target folder: `$env:CARGO_TARGET_DIR = "C:\t"`.

### Installer

The installer embeds `Lookout.exe`, `ffmpeg.exe` and `LICENCES.txt` from `installer/payload/` (the `.exe` files are not versioned):

```powershell
copy C:\t\release\lookout.exe installer\payload\Lookout.exe
copy <path>\ffmpeg.exe installer\payload\ffmpeg.exe
cd installer
cargo build --release
```

Options: `--silent` (installation without a window), `--update` (update started by a version up to 2.14.1: no window, then the app is relaunched), `--uninstall`.

### Publishing a version

```powershell
.\scripts\release.ps1 -Version 1.2.0
```

The script updates the version numbers, runs the tests, builds the app and the installer, computes the SHA-256 hash, signs it, writes the signed update manifest and the compressed files, commits, creates the tag and publishes the GitHub release with [`gh`](https://cli.github.com). Existing installations then install it by themselves.

The signing key is read from `%USERPROFILE%\capture-lite-security\update-signing.key` (or `CL_UPDATE_KEY`). It is never versioned; without it, installations on 1.6.0 and later no longer accept updates.

## Privacy

Lookout collects nothing. The only network connections are:

- the local League of Legends API (`127.0.0.1`), during a game;
- the GitHub API, for updates;
- Google / YouTube, only if you connect an account;
- Data Dragon (Riot's public images), for the portraits and icons of the LoL assistant;
- the local League client API (`127.0.0.1`) and, for match history, Riot's servers with the client's own session (or only the client, per the "Match history source" setting);
- OP.GG, only when importing recommended runes and spells;
- the chosen stats site, to display its logo;
- in Coach mode only: n0's relays and directory (iroh) and the encrypted connection with the coach or the player.

## License

Source code under the [MIT](LICENSE) license.

The installer distributes [FFmpeg](https://ffmpeg.org) (essentials build from gyan.dev) under the GNU GPL v3 license, as a separate and unmodified program. See [`installer/payload/LICENCES.txt`](installer/payload/LICENCES.txt). The built-in RNNoise noise-reduction model (`sh.rnnn`, [rnnoise-models](https://github.com/GregorR/rnnoise-models)) is not subject to copyright (public domain).

The League client features are ported from [League Akari](https://github.com/LeagueAkari/LeagueAkari), under the MIT license.

League of Legends is a trademark of Riot Games, Inc. This project is not affiliated with Riot Games or with the publishers of the other games mentioned.
