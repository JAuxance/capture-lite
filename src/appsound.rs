//! Son du système sans certaines applis (Windows 10 2004 et plus récent).
//!
//! Windows ne sait exclure qu'une seule arborescence de processus par capture.
//! Pour couper plusieurs applis, on fait l'inverse : on capture chaque appli
//! qui a une session audio (capture « process loopback » en mode inclusion),
//! sauf celles coupées, et on additionne les flux. Un seul thread lit toutes
//! les captures toutes les 10 ms ; la liste des applis est revue chaque seconde
//! pour suivre celles qui se lancent ou se ferment pendant l'enregistrement.
//!
//! Windows convertit lui-même le son de chaque appli en 48 kHz stéréo : rien
//! n'est rééchantillonné ici.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const RATE: u32 = 48_000;
pub const CHANNELS: u16 = 2;

/// Une appli qui a (ou a eu) du son.
#[derive(Clone, Debug, PartialEq)]
pub struct SoundApp {
    /// Nom de l'exécutable en minuscules (`spotify.exe`) : c'est la clé enregistrée.
    pub exe: String,
    /// Nom lisible (`Spotify`).
    pub name: String,
}

/// Nom lisible d'un exécutable : `spotify.exe` → `Spotify`.
pub fn display_name(exe: &str) -> String {
    let stem = exe.strip_suffix(".exe").or_else(|| exe.strip_suffix(".EXE")).unwrap_or(exe);
    if stem.eq_ignore_ascii_case(crate::util::APP_ID) {
        return crate::util::APP_NAME.into();
    }
    let mut c = stem.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// Parmi les processus à capturer, garde ceux dont aucun ancêtre n'est déjà
/// capturé (la capture inclut toute l'arborescence : sinon le son compterait
/// deux fois).
pub(crate) fn roots(pids: &HashSet<u32>, parent: &HashMap<u32, u32>) -> Vec<u32> {
    let mut out: Vec<u32> = pids
        .iter()
        .copied()
        .filter(|&pid| {
            let mut cur = pid;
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

pub type Ring = Arc<Mutex<VecDeque<f32>>>;
/// Flux additionnés par l'écrivain du tube (un par appli capturée).
pub type Rings = Arc<Mutex<Vec<Ring>>>;

#[cfg(windows)]
pub use imp::{apps_with_sound, start};

#[cfg(not(windows))]
pub fn apps_with_sound() -> Vec<SoundApp> {
    Vec::new()
}
#[cfg(not(windows))]
pub fn start(_: Vec<String>, _: Rings, _: Arc<AtomicBool>) -> Result<(), String> {
    Err("Windows uniquement".into())
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::sync::mpsc::{sync_channel, SyncSender};
    use windows::core::{implement, Interface, Ref, HRESULT};
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Com::*;
    use windows::Win32::System::Variant::VT_BLOB;

    /// COM initialisé pour le thread courant (MTA), libéré à la fin.
    struct Com(bool);
    impl Com {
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

    /// Processus de toutes les sessions audio de sortie (sauf les sons système).
    fn session_pids() -> windows::core::Result<HashSet<u32>> {
        let mut out = HashSet::new();
        unsafe {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let devs = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            for i in 0..devs.GetCount()? {
                let Ok(dev) = devs.Item(i) else { continue };
                let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { continue };
                let Ok(list) = mgr.GetSessionEnumerator() else { continue };
                for j in 0..list.GetCount().unwrap_or(0) {
                    let Ok(s) = list.GetSession(j) else { continue };
                    let Ok(s2) = s.cast::<IAudioSessionControl2>() else { continue };
                    if s2.IsSystemSoundsSession() == windows::Win32::Foundation::S_OK {
                        continue;
                    }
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

    /// pid → (parent, exécutable en minuscules).
    fn processes() -> HashMap<u32, (u32, String)> {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
        let mut out = HashMap::new();
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE {
                return out;
            }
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

    /// Description de l'exécutable d'un processus (celle du Gestionnaire des
    /// tâches : « League of Legends », « Microsoft Edge WebView2 »…).
    fn describe(pid: u32) -> Option<String> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
        use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
        let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        unsafe {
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
            let path = &path[..=len as usize]; // avec le zéro final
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

    /// Applis qui ont une session audio en ce moment, triées par nom.
    pub fn apps_with_sound() -> Vec<SoundApp> {
        // Thread dédié : COM y est initialisé proprement, quel que soit l'appelant.
        std::thread::spawn(|| {
            let _com = Com::init();
            let pids = session_pids().unwrap_or_default();
            let procs = processes();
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

    #[implement(IActivateAudioInterfaceCompletionHandler)]
    struct Done(SyncSender<()>);

    impl IActivateAudioInterfaceCompletionHandler_Impl for Done_Impl {
        fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
            let _ = self.0.try_send(());
            Ok(())
        }
    }

    struct Capture {
        client: IAudioClient,
        capture: IAudioCaptureClient,
        ring: Ring,
    }

    impl Drop for Capture {
        fn drop(&mut self) {
            unsafe {
                let _ = self.client.Stop();
            }
        }
    }

    /// Capture du son d'un processus et de ses enfants, en 48 kHz stéréo f32.
    fn activate(pid: u32) -> Result<Capture, String> {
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
            // Le blob pointe sur `params` (pile) : PROPVARIANT ne doit pas le libérer.
            let mut pv = std::mem::ManuallyDrop::new(PROPVARIANT::default());
            {
                let inner = &mut *pv.Anonymous.Anonymous;
                inner.vt = VT_BLOB;
                inner.Anonymous.blob.cbSize = std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32;
                inner.Anonymous.blob.pBlobData = &mut params as *mut _ as *mut u8;
            }
            let (tx, rx) = sync_channel(1);
            let handler: IActivateAudioInterfaceCompletionHandler = Done(tx).into();
            let op = ActivateAudioInterfaceAsync(
                VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                &IAudioClient::IID,
                Some(&*pv),
                &handler,
            )
            .map_err(err)?;
            rx.recv_timeout(Duration::from_secs(3)).map_err(|_| "Windows ne répond pas".to_string())?;
            let mut hr = HRESULT(0);
            let mut unk = None;
            op.GetActivateResult(&mut hr, &mut unk).map_err(err)?;
            hr.ok().map_err(err)?;
            let client: IAudioClient = unk.ok_or("capture indisponible")?.cast().map_err(err)?;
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
                    2_000_000, // 200 ms de tampon côté Windows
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

    /// Vide la capture dans son anneau. Faux si elle ne marche plus (appli fermée).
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
                    if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                        r.extend(std::iter::repeat_n(0.0, n));
                    } else {
                        r.extend(std::slice::from_raw_parts(data as *const f32, n));
                    }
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

    /// Lance la capture de toutes les applis sauf `muted` (exécutables en
    /// minuscules). Échoue tout de suite si Windows ne propose pas la capture
    /// par appli : l'appelant revient alors au son du système complet.
    pub fn start(muted: Vec<String>, rings: Rings, stop: Arc<AtomicBool>) -> Result<(), String> {
        let (tx, rx) = sync_channel::<Result<(), String>>(1);
        let stop_on_timeout = stop.clone();
        std::thread::Builder::new()
            .name("son-applis".into())
            .spawn(move || {
                let _com = Com::init();
                // Vérifie que Windows sait faire (2004+) sur notre propre processus.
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
                // Le fil s'arrêtera de lui-même s'il finit par répondre.
                stop_on_timeout.store(true, Ordering::SeqCst);
                Err("Windows ne répond pas".to_string())
            }
        }
    }

    fn run(muted: &[String], rings: &Rings, stop: &AtomicBool) {
        let cap = RATE as usize * CHANNELS as usize; // 1 s max par appli
        let mut caps: HashMap<u32, Capture> = HashMap::new();
        // Processus dont la capture a échoué : on ne réessaie pas en boucle.
        let mut failed: HashSet<u32> = HashSet::new();
        let mut last_scan: Option<Instant> = None;
        while !stop.load(Ordering::SeqCst) {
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
                caps.retain(|pid, _| {
                    let keep = wanted.contains(pid);
                    changed |= !keep;
                    keep
                });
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
        rings.lock().unwrap().clear();
    }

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
        // 1 → 2 → 3, 4 seul ; 5 a pour parent un processus disparu (9).
        let parent: HashMap<u32, u32> = [(1, 0), (2, 1), (3, 2), (4, 0), (5, 9)].into();
        let pids: HashSet<u32> = [1, 3, 4, 5].into();
        assert_eq!(roots(&pids, &parent), vec![1, 4, 5]);
        let pids: HashSet<u32> = [2, 3].into();
        assert_eq!(roots(&pids, &parent), vec![2]);
        // Boucle de parents (pid réutilisé) : pas de blocage.
        let parent: HashMap<u32, u32> = [(7, 8), (8, 7)].into();
        let pids: HashSet<u32> = [7].into();
        assert_eq!(roots(&pids, &parent), vec![7]);
    }
}
