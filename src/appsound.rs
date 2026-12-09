//! System sound minus selected apps (Windows 10 2004 and later).
//!
//! Windows can only exclude a single process tree per capture. To mute
//! several apps we do the opposite: we capture every app that has an audio
//! session ("process loopback" capture in include mode), except the muted
//! ones, and sum the streams. A single thread reads all the captures every
//! 10 ms; the app list is re-scanned every second to follow apps that start
//! or quit during the recording.
//!
//! Windows itself converts each app's sound to 48 kHz stereo: nothing is
//! resampled here.
//!
//! How it fits in: `audio.rs` calls `start` when the user has muted at least
//! one app, then mixes the `Rings` it publishes into the PCM pipe fed to
//! FFmpeg. The settings UI calls `apps_with_sound` to list what can be muted.

use crate::i18n::tr;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Sample rate of every captured stream, in Hz (Windows converts for us).
pub const RATE: u32 = 48_000;
/// Channel count of every captured stream (interleaved stereo).
pub const CHANNELS: u16 = 2;

/// An app that has (or had) sound.
#[derive(Clone, Debug, PartialEq)]
pub struct SoundApp {
    /// Lowercase executable name (`spotify.exe`): this is the key saved in settings.
    pub exe: String,
    /// Human-readable name (`Spotify`).
    pub name: String,
}

/// Human-readable name of an executable: `spotify.exe` → `Spotify`.
/// Fallback used when the executable carries no file description.
pub fn display_name(exe: &str) -> String {
    let stem = exe.strip_suffix(".exe").or_else(|| exe.strip_suffix(".EXE")).unwrap_or(exe);
    // Our own executable is shown under the product name, not the binary name.
    if stem.eq_ignore_ascii_case(crate::util::APP_ID) {
        return crate::util::APP_NAME.into();
    }
    let mut c = stem.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// Among the processes to capture, keeps those with no ancestor already
/// captured (a capture includes the whole process tree: otherwise the sound
/// would be counted twice). `parent` maps pid → parent pid. Sorted output.
pub(crate) fn roots(pids: &HashSet<u32>, parent: &HashMap<u32, u32>) -> Vec<u32> {
    let mut out: Vec<u32> = pids
        .iter()
        .copied()
        .filter(|&pid| {
            let mut cur = pid;
            // `seen` guards against parent cycles: Windows reuses pids, so a
            // stale parent id can point back into the chain.
            let mut seen = HashSet::new();
            while let Some(&p) = parent.get(&cur) {
                if p == 0 || p == pid || !seen.insert(p) {
                    break;
                }
                if pids.contains(&p) {
                    return false;
                }
                cur = p;
            }
            true
        })
        .collect();
    out.sort_unstable();
    out
}

/// Interleaved f32 samples of one captured app, filled by the capture thread
/// and drained by the pipe writer in `audio.rs`.
pub type Ring = Arc<Mutex<VecDeque<f32>>>;
/// Streams summed by the pipe writer (one per captured app).
pub type Rings = Arc<Mutex<Vec<Ring>>>;

#[cfg(windows)]
pub use imp::{apps_with_sound, start};

/// Non-Windows stub: per-app sound is a Windows-only feature.
#[cfg(not(windows))]
pub fn apps_with_sound() -> Vec<SoundApp> {
    Vec::new()
}
/// Non-Windows stub: always fails, so the caller falls back to full system sound.
#[cfg(not(windows))]
pub fn start(_: Vec<String>, _: Rings, _: Arc<AtomicBool>) -> Result<(), String> {
    Err("Windows only".into())
}

/// Windows implementation (WASAPI process loopback + ToolHelp process list).
#[cfg(windows)]
mod imp {
    use super::*;
    use std::sync::mpsc::{sync_channel, SyncSender};
    use windows::core::{implement, Interface, Ref, HRESULT};
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Com::*;
    use windows::Win32::System::Variant::VT_BLOB;

    /// COM initialised for the current thread (MTA), released on drop.
    /// The flag records whether *we* initialised it, so we only undo our own call.
    struct Com(bool);
    impl Com {
        /// Initialises COM on the calling thread.
        fn init() -> Self {
            Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
        }
    }
    impl Drop for Com {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    /// Processes of every output audio session (except system sounds).
    fn session_pids() -> windows::core::Result<HashSet<u32>> {
        let mut out = HashSet::new();
        unsafe {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let devs = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            // Sessions live per output device: walk every active endpoint so
            // an app playing on a headset *and* speakers is still found.
            for i in 0..devs.GetCount()? {
                let Ok(dev) = devs.Item(i) else { continue };
                let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { continue };
                let Ok(list) = mgr.GetSessionEnumerator() else { continue };
                for j in 0..list.GetCount().unwrap_or(0) {
                    let Ok(s) = list.GetSession(j) else { continue };
                    let Ok(s2) = s.cast::<IAudioSessionControl2>() else { continue };
                    // The Windows "system sounds" session has no real owner process.
                    if s2.IsSystemSoundsSession() == windows::Win32::Foundation::S_OK {
                        continue;
                    }
                    // Expired = the app closed its stream; unreadable state is
                    // treated the same way.
                    if s.GetState().map(|st| st == AudioSessionStateExpired).unwrap_or(true) {
                        continue;
                    }
                    if let Ok(pid) = s2.GetProcessId() {
                        if pid != 0 {
                            out.insert(pid);
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    /// pid → (parent pid, lowercase executable name), for every running process.
    fn processes() -> HashMap<u32, (u32, String)> {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
        let mut out = HashMap::new();
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE {
                return out;
            }
            // ToolHelp requires dwSize to be set before the first call.
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snap, &mut e) != 0;
            while ok {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                let exe = String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase();
                out.insert(e.th32ProcessID, (e.th32ParentProcessID, exe));
                ok = Process32NextW(snap, &mut e) != 0;
            }
            CloseHandle(snap);
        }
        out
    }

    /// File description of a process's executable (the one Task Manager
    /// shows: "League of Legends", "Microsoft Edge WebView2"…).
    fn describe(pid: u32) -> Option<String> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
        use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
        // NUL-terminated UTF-16, as the W APIs expect.
        let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        unsafe {
            // LIMITED_INFORMATION is enough for the image path and also works
            // on processes we could not open with broader rights.
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return None;
            }
            let mut path = [0u16; 1024];
            let mut len = path.len() as u32;
            let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut len) != 0;
            CloseHandle(h);
            if !ok {
                return None;
            }
            let path = &path[..=len as usize]; // including the trailing NUL
            let size = GetFileVersionInfoSizeW(path.as_ptr(), std::ptr::null_mut());
            if size == 0 {
                return None;
            }
            let mut data = vec![0u8; size as usize];
            if GetFileVersionInfoW(path.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
                return None;
            }
            let mut p = std::ptr::null_mut();
            let mut n = 0u32;
            // The version resource lists its own language/codepage pairs; try
            // those first, then US English (Unicode, then Windows-1252) which
            // most executables ship with.
            let key = wide("\\VarFileInfo\\Translation");
            let mut langs = Vec::new();
            if VerQueryValueW(data.as_ptr().cast(), key.as_ptr(), &mut p, &mut n) != 0 && n >= 4 {
                let t = std::slice::from_raw_parts(p as *const u16, n as usize / 2);
                langs.extend(t.chunks_exact(2).map(|c| format!("{:04x}{:04x}", c[0], c[1])));
            }
            langs.extend(["040904b0".to_string(), "040904e4".to_string()]);
            for lang in langs {
                let key = wide(&format!("\\StringFileInfo\\{lang}\\FileDescription"));
                if VerQueryValueW(data.as_ptr().cast(), key.as_ptr(), &mut p, &mut n) != 0 && n > 1 {
                    let s = std::slice::from_raw_parts(p as *const u16, n as usize);
                    let len = s.iter().position(|&c| c == 0).unwrap_or(s.len());
                    let d = String::from_utf16_lossy(&s[..len]).trim().to_string();
                    if !d.is_empty() {
                        return Some(d);
                    }
                }
            }
            None
        }
    }

    /// Apps that currently have an audio session, sorted by name.
    pub fn apps_with_sound() -> Vec<SoundApp> {
        // Dedicated thread: COM is initialised cleanly there, whatever the
        // caller's apartment is (the UI thread may already be STA).
        std::thread::spawn(|| {
            let _com = Com::init();
            let pids = session_pids().unwrap_or_default();
            let procs = processes();
            // Several processes of the same executable (browser tabs…) show up once.
            let mut seen = HashSet::new();
            let mut out: Vec<SoundApp> = pids
                .iter()
                .filter_map(|pid| procs.get(pid).map(|(_, exe)| (*pid, exe)))
                .filter(|(_, exe)| seen.insert((*exe).clone()))
                .map(|(pid, exe)| SoundApp { name: describe(pid).unwrap_or_else(|| display_name(exe)), exe: exe.clone() })
                .collect();
            out.sort_by_key(|a| a.name.to_lowercase());
            out
        })
        .join()
        .unwrap_or_default()
    }

    /// Completion handler for `ActivateAudioInterfaceAsync`: just wakes the
    /// thread waiting in `activate`.
    #[implement(IActivateAudioInterfaceCompletionHandler)]
    struct Done(SyncSender<()>);

    impl IActivateAudioInterfaceCompletionHandler_Impl for Done_Impl {
        /// Called by Windows on one of its own threads when activation finishes.
        fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
            let _ = self.0.try_send(());
            Ok(())
        }
    }

    /// One running process-loopback capture.
    struct Capture {
        /// Audio client; kept to stop the stream on drop.
        client: IAudioClient,
        /// Service used to read captured packets.
        capture: IAudioCaptureClient,
        /// Where the captured samples are queued for the pipe writer.
        ring: Ring,
    }

    impl Drop for Capture {
        fn drop(&mut self) {
            unsafe {
                let _ = self.client.Stop();
            }
        }
    }

    /// Captures the sound of a process and its children, as 48 kHz stereo f32.
    fn activate(pid: u32) -> Result<Capture, String> {
        // Errors are only shown as text (and mostly ignored by the caller).
        let err = |e: windows::core::Error| format!("{e}");
        unsafe {
            let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
                ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
                Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                    ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                        TargetProcessId: pid,
                        ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                    },
                },
            };
            // The blob points at `params` (on the stack): PROPVARIANT must not free it.
            let mut pv = std::mem::ManuallyDrop::new(PROPVARIANT::default());
            {
                let inner = &mut *pv.Anonymous.Anonymous;
                inner.vt = VT_BLOB;
                inner.Anonymous.blob.cbSize = std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32;
                inner.Anonymous.blob.pBlobData = &mut params as *mut _ as *mut u8;
            }
            // Activation is asynchronous; the handler signals this channel.
            let (tx, rx) = sync_channel(1);
            let handler: IActivateAudioInterfaceCompletionHandler = Done(tx).into();
            let op = ActivateAudioInterfaceAsync(
                VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                &IAudioClient::IID,
                Some(&*pv),
                &handler,
            )
            .map_err(err)?;
            rx.recv_timeout(Duration::from_secs(3)).map_err(|_| tr("Windows is not responding").to_string())?;
            let mut hr = HRESULT(0);
            let mut unk = None;
            op.GetActivateResult(&mut hr, &mut unk).map_err(err)?;
            hr.ok().map_err(err)?;
            let client: IAudioClient = unk.ok_or(tr("capture unavailable"))?.cast().map_err(err)?;
            // Process loopback has no mix format to query: we impose ours and
            // let Windows convert (AUTOCONVERTPCM below).
            let block = CHANNELS * 4;
            let fmt = WAVEFORMATEX {
                wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
                nChannels: CHANNELS,
                nSamplesPerSec: RATE,
                nAvgBytesPerSec: RATE * block as u32,
                nBlockAlign: block,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                    2_000_000, // 200 ms buffer on the Windows side (unit: 100 ns)
                    0,
                    &fmt,
                    None,
                )
                .map_err(err)?;
            let capture: IAudioCaptureClient = client.GetService().map_err(err)?;
            client.Start().map_err(err)?;
            Ok(Capture { client, capture, ring: Arc::new(Mutex::new(VecDeque::new())) })
        }
    }

    /// Empties the capture into its ring. False once it stops working (app closed).
    /// `cap` is the maximum number of samples kept in the ring.
    fn drain(c: &Capture, cap: usize) -> bool {
        unsafe {
            loop {
                match c.capture.GetNextPacketSize() {
                    Ok(0) => return true,
                    Ok(_) => {}
                    Err(_) => return false,
                }
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                if c.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None).is_err() {
                    return false;
                }
                let n = frames as usize * CHANNELS as usize;
                {
                    let mut r = c.ring.lock().unwrap();
                    // A silent packet may come with a null or garbage buffer:
                    // write zeros so the stream keeps its timing.
                    if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                        r.extend(std::iter::repeat_n(0.0, n));
                    } else {
                        r.extend(std::slice::from_raw_parts(data as *const f32, n));
                    }
                    // Nobody is reading fast enough: drop the oldest samples
                    // rather than grow without bound.
                    if r.len() > cap {
                        let extra = r.len() - cap;
                        r.drain(..extra);
                    }
                }
                if c.capture.ReleaseBuffer(frames).is_err() {
                    return false;
                }
            }
        }
    }

    /// Starts capturing every app except `muted` (lowercase executable
    /// names). Fails right away if Windows does not offer per-app capture:
    /// the caller then falls back to the full system sound.
    /// `rings` receives the live list of streams; setting `stop` ends the thread.
    pub fn start(muted: Vec<String>, rings: Rings, stop: Arc<AtomicBool>) -> Result<(), String> {
        let (tx, rx) = sync_channel::<Result<(), String>>(1);
        let stop_on_timeout = stop.clone();
        std::thread::Builder::new()
            .name("app-sound".into())
            .spawn(move || {
                let _com = Com::init();
                // Check that Windows supports it (2004+) by trying on our own process.
                match activate(std::process::id()) {
                    Ok(_) => {
                        let _ = tx.send(Ok(()));
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                }
                run(&muted, &rings, &stop);
            })
            .map_err(|e| e.to_string())?;
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(r) => r,
            Err(_) => {
                // The thread will stop by itself if it ever answers.
                stop_on_timeout.store(true, Ordering::SeqCst);
                Err(tr("Windows is not responding").to_string())
            }
        }
    }

    /// Capture loop: keeps the set of captures in sync with the running apps
    /// and drains them every 10 ms until `stop` is set.
    fn run(muted: &[String], rings: &Rings, stop: &AtomicBool) {
        let cap = RATE as usize * CHANNELS as usize; // 1 s max per app
        let mut caps: HashMap<u32, Capture> = HashMap::new();
        // Processes whose capture failed: do not retry them in a loop.
        let mut failed: HashSet<u32> = HashSet::new();
        let mut last_scan: Option<Instant> = None;
        while !stop.load(Ordering::SeqCst) {
            // Once a second: rebuild the list of process trees to capture.
            if last_scan.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
                last_scan = Some(Instant::now());
                let procs = processes();
                let pids: HashSet<u32> = session_pids()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|pid| procs.get(pid).is_some_and(|(_, exe)| !muted.iter().any(|m| m == exe)))
                    .collect();
                let parents: HashMap<u32, u32> = procs.iter().map(|(&pid, &(parent, _))| (pid, parent)).collect();
                let wanted: HashSet<u32> = roots(&pids, &parents).into_iter().collect();
                let mut changed = false;
                // Drop captures of apps that quit, were muted, or are now
                // covered by a captured ancestor.
                caps.retain(|pid, _| {
                    let keep = wanted.contains(pid);
                    changed |= !keep;
                    keep
                });
                // Forget failures of dead processes so a reused pid gets a new try.
                failed.retain(|pid| procs.contains_key(pid));
                for pid in &wanted {
                    if caps.contains_key(pid) || failed.contains(pid) {
                        continue;
                    }
                    match activate(*pid) {
                        Ok(c) => {
                            caps.insert(*pid, c);
                            changed = true;
                        }
                        Err(_) => {
                            failed.insert(*pid);
                        }
                    }
                }
                if changed {
                    publish(&caps, rings);
                }
            }
            // Every 10 ms: move the captured packets into the rings.
            let mut dead = Vec::new();
            for (pid, c) in &caps {
                if !drain(c, cap) {
                    dead.push(*pid);
                }
            }
            if !dead.is_empty() {
                for pid in dead {
                    caps.remove(&pid);
                    failed.insert(pid);
                }
                publish(&caps, rings);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // Recording over: the pipe writer must stop mixing stale streams.
        rings.lock().unwrap().clear();
    }

    /// Publishes the current set of rings to the pipe writer.
    fn publish(caps: &HashMap<u32, Capture>, rings: &Rings) {
        *rings.lock().unwrap() = caps.values().map(|c| c.ring.clone()).collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(display_name("spotify.exe"), "Spotify");
        assert_eq!(display_name("league of legends.exe"), "League of legends");
        assert_eq!(display_name(""), "");
        assert_eq!(display_name("lookout.exe"), crate::util::APP_NAME);
    }

    #[test]
    fn children_of_a_captured_process_are_not_captured_twice() {
        // 1 → 2 → 3, 4 alone; 5's parent is a process that no longer exists (9).
        let parent: HashMap<u32, u32> = [(1, 0), (2, 1), (3, 2), (4, 0), (5, 9)].into();
        let pids: HashSet<u32> = [1, 3, 4, 5].into();
        assert_eq!(roots(&pids, &parent), vec![1, 4, 5]);
        let pids: HashSet<u32> = [2, 3].into();
        assert_eq!(roots(&pids, &parent), vec![2]);
        // Parent cycle (reused pid): must not hang.
        let parent: HashMap<u32, u32> = [(7, 8), (8, 7)].into();
        let pids: HashSet<u32> = [7].into();
        assert_eq!(roots(&pids, &parent), vec![7]);
    }
}
