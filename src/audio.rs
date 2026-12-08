//! Capture audio : son du système (boucle WASAPI) et micro, via cpal.
//!
//! Chaque source écrit du PCM f32 continu dans un tube nommé Windows que
//! FFmpeg lit comme une entrée. Les silences (WASAPI n'envoie rien quand rien
//! ne joue) sont comblés à l'horloge murale pour que l'audio reste calé sur la
//! vidéo.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::appsound::{Ring, Rings};

pub fn list_outputs() -> Vec<String> {
    cpal::default_host()
        .output_devices()
        .map(|it| it.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}

pub fn list_inputs() -> Vec<String> {
    cpal::default_host()
        .input_devices()
        .map(|it| it.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}

fn find_device(loopback: bool, name: &str) -> Option<cpal::Device> {
    let host = cpal::default_host();
    let by_name = |mut it: Box<dyn Iterator<Item = cpal::Device>>| it.find(|d| d.name().map(|n| n == name).unwrap_or(false));
    if loopback {
        if name.is_empty() {
            return host.default_output_device();
        }
        by_name(Box::new(host.output_devices().ok()?)).or_else(|| host.default_output_device())
    } else {
        if name.is_empty() {
            return host.default_input_device();
        }
        by_name(Box::new(host.input_devices().ok()?)).or_else(|| host.default_input_device())
    }
}

fn push(ring: &Ring, data: impl Iterator<Item = f32>, cap: usize) {
    let mut r = ring.lock().unwrap();
    r.extend(data);
    if r.len() > cap {
        let n = r.len() - cap;
        r.drain(..n);
    }
}

fn build_stream(dev: &cpal::Device, loopback: bool, ring: Ring) -> Result<(cpal::Stream, u32, u16), String> {
    let sup = if loopback { dev.default_output_config() } else { dev.default_input_config() }.map_err(|e| e.to_string())?;
    let rate = sup.sample_rate().0;
    let ch = sup.channels();
    let cap = rate as usize * ch as usize * 2;
    let cfg: cpal::StreamConfig = sup.config();
    let err = |e| eprintln!("audio: {e}");
    let stream = match sup.sample_format() {
        cpal::SampleFormat::F32 => dev.build_input_stream(
            &cfg,
            move |d: &[f32], _: &cpal::InputCallbackInfo| push(&ring, d.iter().copied(), cap),
            err,
            None,
        ),
        cpal::SampleFormat::I16 => dev.build_input_stream(
            &cfg,
            move |d: &[i16], _: &cpal::InputCallbackInfo| push(&ring, d.iter().map(|s| *s as f32 / 32768.0), cap),
            err,
            None,
        ),
        cpal::SampleFormat::U16 => dev.build_input_stream(
            &cfg,
            move |d: &[u16], _: &cpal::InputCallbackInfo| {
                push(&ring, d.iter().map(|s| (*s as f32 - 32768.0) / 32768.0), cap)
            },
            err,
            None,
        ),
        cpal::SampleFormat::I32 => dev.build_input_stream(
            &cfg,
            move |d: &[i32], _: &cpal::InputCallbackInfo| push(&ring, d.iter().map(|s| *s as f32 / 2_147_483_648.0), cap),
            err,
            None,
        ),
        f => return Err(format!("format audio non pris en charge : {f:?}")),
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok((stream, rate, ch))
}

pub struct AudioSource {
    pub pipe: String,
    pub rate: u32,
    pub channels: u16,
    pub volume: f32,
    /// Filtres FFmpeg en plus (réduction de bruit du micro).
    pub filter: String,
    stop: Arc<AtomicBool>,
}

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

impl AudioSource {
    /// Démarre la capture et crée le tube. À appeler avant de lancer FFmpeg.
    pub fn start(loopback: bool, device: &str, volume: f32) -> Result<Self, String> {
        let pipe = format!(
            r"\\.\pipe\lookout-{}-{}-{}-{}",
            std::process::id(),
            if loopback { "sys" } else { "mic" },
            COUNTER.fetch_add(1, Ordering::Relaxed),
            uuid::Uuid::new_v4().simple()
        );
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = sync_channel::<Result<(u32, u16), String>>(1);
        let device = device.to_string();
        let (pipe2, stop2) = (pipe.clone(), stop.clone());
        std::thread::spawn(move || {
            let Some(dev) = find_device(loopback, &device) else {
                let _ = tx.send(Err(if loopback { "aucune sortie audio" } else { "aucun micro" }.into()));
                return;
            };
            let ring: Ring = Arc::new(Mutex::new(VecDeque::new()));
            let (stream, rate, ch) = match build_stream(&dev, loopback, ring.clone()) {
                Ok(v) => v,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            let handle = match create_pipe(&pipe2) {
                Ok(h) => h,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            let _ = tx.send(Ok((rate, ch)));
            writer_loop(handle, &Arc::new(Mutex::new(vec![ring])), rate, ch as usize, &stop2);
            drop(stream);
        });
        let (rate, channels) = match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(r) => r?,
            Err(_) => {
                // Le fil de capture s'arrêtera de lui-même (micro relâché).
                stop.store(true, Ordering::SeqCst);
                return Err("le périphérique audio ne répond pas".to_string());
            }
        };
        Ok(Self { pipe, rate, channels, volume, filter: String::new(), stop })
    }

    /// Son du système sans les applis `muted` (exécutables en minuscules).
    /// Échoue si Windows ne propose pas la capture par appli (avant 10 2004).
    pub fn start_apps(muted: &[String], volume: f32) -> Result<Self, String> {
        let pipe = format!(
            r"\\.\pipe\lookout-{}-apps-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed),
            uuid::Uuid::new_v4().simple()
        );
        let stop = Arc::new(AtomicBool::new(false));
        let rings: Rings = Arc::new(Mutex::new(Vec::new()));
        crate::appsound::start(muted.to_vec(), rings.clone(), stop.clone())?;
        let handle = match create_pipe(&pipe) {
            Ok(h) => h,
            Err(e) => {
                stop.store(true, Ordering::SeqCst);
                return Err(e);
            }
        };
        let stop2 = stop.clone();
        let (rate, ch) = (crate::appsound::RATE, crate::appsound::CHANNELS);
        std::thread::spawn(move || writer_loop(handle, &rings, rate, ch as usize, &stop2));
        Ok(Self { pipe, rate, channels: ch, volume, filter: String::new(), stop })
    }

    pub fn ffmpeg_input_args(&self) -> Vec<String> {
        vec![
            "-thread_queue_size".into(),
            "4096".into(),
            "-f".into(),
            "f32le".into(),
            "-ar".into(),
            self.rate.to_string(),
            "-ac".into(),
            self.channels.to_string(),
            "-i".into(),
            self.pipe.clone(),
        ]
    }

    pub fn stop(&self) {
        if self.stop.swap(true, Ordering::SeqCst) {
            return;
        }
        // Débloque un ConnectNamedPipe en attente en se connectant nous-mêmes.
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, INVALID_HANDLE_VALUE};
            use windows_sys::Win32::Storage::FileSystem::{CreateFileW, OPEN_EXISTING};
            let name = wide(&self.pipe);
            let h = CreateFileW(name.as_ptr(), GENERIC_READ, 0, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut());
            if h != INVALID_HANDLE_VALUE {
                CloseHandle(h);
            }
        }
    }
}

impl Drop for AudioSource {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
struct PipeHandle(windows_sys::Win32::Foundation::HANDLE);
// Un handle de tube s'utilise depuis n'importe quel thread.
#[cfg(windows)]
unsafe impl Send for PipeHandle {}

/// Descripteur de sécurité du tube : seul l'utilisateur courant (et SYSTEM)
/// peut s'y connecter. Sans lui, le tube aurait la sécurité par défaut et un
/// autre compte de la machine pourrait lire le son (micro compris).
#[cfg(windows)]
fn pipe_security() -> Option<(windows_sys::Win32::Security::SECURITY_ATTRIBUTES, windows_sys::Win32::Security::PSECURITY_DESCRIPTOR)> {
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE};
    use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        // Tampon en u64 : TOKEN_USER doit être aligné (un Vec<u8> ne l'est pas).
        let mut buf = vec![0u64; 32];
        let mut len = 0u32;
        let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut len);
        CloseHandle(token);
        if ok == 0 {
            return None;
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut sid_str: windows_sys::core::PWSTR = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut sid_str) == 0 {
            return None;
        }
        let n = (0..).take_while(|&i| *sid_str.add(i) != 0).count();
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(sid_str, n));
        LocalFree(sid_str.cast());
        // DACL protégée : accès complet pour l'utilisateur et SYSTEM, rien d'autre.
        let sddl = wide(&format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)"));
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) == 0 {
            return None;
        }
        let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd, bInheritHandle: 0 };
        Some((sa, sd))
    }
}

#[cfg(windows)]
fn create_pipe(name: &str) -> Result<PipeHandle, String> {
    use windows_sys::Win32::Foundation::{LocalFree, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_OUTBOUND};
    use windows_sys::Win32::System::Pipes::{CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT};
    let w = wide(name);
    // Sans descripteur, on refuse plutôt que d'ouvrir le son à tout le monde.
    let (sa, sd) = pipe_security().ok_or("impossible de sécuriser le tube audio")?;
    let h = unsafe {
        CreateNamedPipeW(
            w.as_ptr(),
            PIPE_ACCESS_OUTBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            1 << 14,
            0,
            0,
            &sa,
        )
    };
    unsafe { LocalFree(sd.cast()) };
    if h == INVALID_HANDLE_VALUE {
        return Err("impossible de créer le tube audio".into());
    }
    Ok(PipeHandle(h))
}

#[cfg(windows)]
fn writer_loop(h: PipeHandle, rings: &Rings, rate: u32, ch: usize, stop: &AtomicBool) {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_PIPE_CONNECTED};
    use windows_sys::Win32::System::Pipes::ConnectNamedPipe;
    if stop.load(Ordering::SeqCst) {
        unsafe { CloseHandle(h.0) };
        return;
    }
    let ok = unsafe { ConnectNamedPipe(h.0, std::ptr::null_mut()) != 0 || GetLastError() == ERROR_PIPE_CONNECTED };
    if !ok || stop.load(Ordering::SeqCst) {
        unsafe { CloseHandle(h.0) };
        return;
    }
    let mut file = unsafe { std::fs::File::from_raw_handle(h.0 as _) };
    clear(rings);
    let connected = Instant::now();
    let mut t0 = Instant::now();
    let mut written: u64 = 0;
    let mut synced = false;
    let mut buf: Vec<u8> = Vec::with_capacity(1 << 16);
    let mut mix: Vec<f32> = Vec::with_capacity(1 << 14);
    let backlog = (rate as usize * ch) * 8 / 100; // 80 ms max de retard
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(10));
        let target = (t0.elapsed().as_secs_f64() * rate as f64) as u64;
        if target <= written {
            continue;
        }
        let frames = (target - written) as usize;
        let need = frames * ch;
        mix.clear();
        mix.resize(need, 0.0);
        for ring in rings.lock().unwrap().iter() {
            let mut r = ring.lock().unwrap();
            if r.len() > need + backlog {
                let extra = (r.len() - need - backlog / 2) / ch * ch;
                r.drain(..extra);
            }
            let take = need.min(r.len() / ch * ch);
            for (m, s) in mix.iter_mut().zip(r.drain(..take)) {
                *m += s;
            }
        }
        buf.clear();
        for s in &mix {
            buf.extend_from_slice(&s.to_le_bytes());
        }
        let w0 = Instant::now();
        if file.write_all(&buf).is_err() {
            break;
        }
        written += frames as u64;
        // Synchro A/V : FFmpeg ouvre le tube bien avant de lire en continu (init
        // de la capture et de l'encodeur). Sans correction, le son de cette
        // attente serait inséré au début et tout le son serait en retard.
        // À la première écriture bloquante, on repart de zéro : la timeline audio
        // démarre alors en même temps que la vidéo.
        if !synced && connected.elapsed() < Duration::from_secs(8) && w0.elapsed() > Duration::from_millis(40) {
            synced = true;
            t0 = Instant::now();
            written = 0;
            clear(rings);
        }
    }
}

fn clear(rings: &Rings) {
    for r in rings.lock().unwrap().iter() {
        r.lock().unwrap().clear();
    }
}

#[cfg(not(windows))]
struct PipeHandle;
#[cfg(not(windows))]
fn create_pipe(_: &str) -> Result<PipeHandle, String> {
    Err("Windows uniquement".into())
}
#[cfg(not(windows))]
fn writer_loop(_: PipeHandle, _: &Rings, _: u32, _: usize, _: &AtomicBool) {}

/// Modèle RNNoise embarqué (« somnolent-hogwash », domaine public, rnnoise-models).
const RNNOISE_MODEL: &[u8] = include_bytes!("../assets/rnnoise/sh.rnnn");

/// Extrait `models/sh.rnnn` s'il manque ou si sa taille diffère, et renvoie son chemin.
/// En cas d'erreur disque, renvoie `None` pour retomber sur l'ancien filtre sans bloquer la capture.
pub fn rnnoise_model() -> Option<PathBuf> {
    let dir = &crate::paths::get().models;
    std::fs::create_dir_all(dir).ok()?;
    let path = dir.join("sh.rnnn");
    let ok = std::fs::metadata(&path).map(|m| m.len() == RNNOISE_MODEL.len() as u64).unwrap_or(false);
    if !ok {
        std::fs::write(&path, RNNOISE_MODEL).ok()?;
    }
    Some(path)
}

/// Échappe un chemin de fichier pour une option de filtre FFmpeg (`arnndn=m=...`).
/// FFmpeg analyse la chaîne en deux passes (graphe de filtres puis options du filtre) :
/// `'...'` protège les espaces, `\:` protège le `:` du lecteur Windows à la 2e passe, et
/// `'\\\''` ferme la citation, échappe l'apostrophe pour les deux passes, puis rouvre la citation.
pub fn filter_path(p: &Path) -> String {
    let s = p
        .to_string_lossy()
        .replace('\\', "/")
        .replace('\'', r"'\\\''")
        .replace(':', r"\:");
    format!("'{s}'")
}

/// Filtre FFmpeg qui mixe les sources audio (entrées 1..=n) en une piste stéréo 48 kHz.
/// Le filtre propre à une source (débruitage du micro) passe avant la conversion stéréo
/// pour travailler en mono à 48 kHz (moitié moins de calcul pour RNNoise).
pub fn mix_filter(sources: &[AudioSource]) -> String {
    let mut f = String::new();
    for (i, s) in sources.iter().enumerate() {
        f.push_str(&format!(
            "[{}:a]aresample=48000,{}aformat=sample_fmts=fltp:channel_layouts=stereo,volume={:.2}[a{}];",
            i + 1,
            if s.filter.is_empty() { String::new() } else { format!("{},", s.filter) },
            s.volume,
            i
        ));
    }
    if sources.len() == 1 {
        f.push_str("[a0]anull[aout]");
    } else {
        for i in 0..sources.len() {
            f.push_str(&format!("[a{i}]"));
        }
        f.push_str(&format!("amix=inputs={}:duration=longest:normalize=0[aout]", sources.len()));
    }
    f
}

/// Réduction de bruit du micro (0 = désactivée, 1 = légère, 2 = moyenne, 3 = forte).
/// Avec le modèle RNNoise (`arnndn`), les bruits non vocaux (clavier, clics, souffle) sont
/// retirés ; sans modèle disponible (`None`), repli sur le débruitage FFT + noise gate.
pub fn denoise_filter(level: u8, model: Option<&Path>) -> String {
    if level == 0 {
        return String::new();
    }
    if let Some(p) = model {
        let m = filter_path(p);
        return match level {
            1 => format!("highpass=f=80,arnndn=m={m}:mix=0.7"),
            2 => format!("highpass=f=90,arnndn=m={m}"),
            _ => format!("highpass=f=100,arnndn=m={m},agate=threshold=0.01:ratio=4:attack=3:release=200"),
        };
    }
    match level {
        1 => "highpass=f=80,afftdn=nr=8:nf=-45:tn=1".into(),
        2 => "highpass=f=90,afftdn=nr=14:nf=-40:tn=1,agate=threshold=0.008:ratio=3:attack=5:release=250".into(),
        _ => "highpass=f=100,afftdn=nr=24:nf=-35:tn=1,agate=threshold=0.015:ratio=6:attack=3:release=200".into(),
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::io::Read;

    /// Puissance de la fréquence `f` (Goertzel) dans un signal mono.
    fn tone_power(x: &[f32], rate: f32, f: f32) -> f32 {
        let w = 2.0 * std::f32::consts::PI * f / rate;
        let (mut s1, mut s2) = (0.0f32, 0.0f32);
        for &v in x {
            let s = v + 2.0 * w.cos() * s1 - s2;
            s2 = s1;
            s1 = s;
        }
        (s1 * s1 + s2 * s2 - 2.0 * w.cos() * s1 * s2) / x.len() as f32
    }

    /// Lit 1,5 s du tube et renvoie la puissance du La 440 (canal gauche),
    /// en ignorant la première demi-seconde.
    fn record_440(src: &AudioSource) -> f32 {
        let mut f = std::fs::File::open(&src.pipe).unwrap();
        let n = src.rate as usize * src.channels as usize * 3 / 2;
        let mut bytes = vec![0u8; n * 4];
        f.read_exact(&mut bytes).unwrap();
        let left: Vec<f32> = bytes
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .step_by(src.channels as usize)
            .skip(src.rate as usize / 2)
            .collect();
        tone_power(&left, src.rate as f32, 440.0)
    }

    /// Joue un La 440 dans ce processus, l'enregistre par appli, puis vérifie
    /// qu'il disparaît quand on coupe ce processus.
    /// `cargo test --release per_app -- --ignored --nocapture` (Windows 10 2004+).
    #[test]
    #[ignore]
    fn per_app_capture_mutes_the_chosen_app() {
        let dev = cpal::default_host().default_output_device().expect("sortie audio");
        let cfg = dev.default_output_config().unwrap();
        let (rate, ch) = (cfg.sample_rate().0 as f32, cfg.channels() as usize);
        let mut t = 0f32;
        let stream = dev
            .build_output_stream(
                &cfg.config(),
                move |d: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    for fr in d.chunks_mut(ch) {
                        let v = (t * 440.0 * 2.0 * std::f32::consts::PI / rate).sin() * 0.05;
                        fr.fill(v);
                        t += 1.0;
                    }
                },
                |e| eprintln!("{e}"),
                None,
            )
            .unwrap();
        stream.play().unwrap();
        std::thread::sleep(Duration::from_millis(500));

        let me = std::env::current_exe().unwrap().file_name().unwrap().to_string_lossy().to_lowercase();
        let apps = crate::appsound::apps_with_sound();
        println!("applis : {:?}", apps.iter().map(|a| &a.name).collect::<Vec<_>>());
        assert!(apps.iter().any(|a| a.exe == me), "{me} absent des applis");

        let t0 = Instant::now();
        let with = AudioSource::start_apps(&[], 1.0).unwrap();
        println!("démarrage : {:?}", t0.elapsed());
        let p_with = record_440(&with);
        drop(with);

        let without = AudioSource::start_apps(&[me.clone()], 1.0).unwrap();
        let p_without = record_440(&without);
        drop(without);
        println!("puissance 440 Hz : enregistré {p_with:.2e}, coupé {p_without:.2e}");
        assert!(p_with > 1e-4, "le son de l'appli n'est pas capturé");
        assert!(p_without < p_with / 100.0, "le son de l'appli coupée est encore là");
    }

    #[test]
    fn filter_path_escapes_drive_spaces_and_apostrophes() {
        assert_eq!(filter_path(Path::new(r"C:\Lookout\models\sh.rnnn")), r"'C\:/Lookout/models/sh.rnnn'");
        assert_eq!(
            filter_path(Path::new(r"C:\Users\Jean Dupont\AppData\Local\Lookout\models\sh.rnnn")),
            r"'C\:/Users/Jean Dupont/AppData/Local/Lookout/models/sh.rnnn'"
        );
        assert_eq!(
            filter_path(Path::new(r"C:\Users\O'Neil Test\Lookout\models\sh.rnnn")),
            r"'C\:/Users/O'\\\''Neil Test/Lookout/models/sh.rnnn'"
        );
    }

    #[test]
    fn denoise_filter_levels_and_fallback() {
        let model = Path::new(r"C:\Users\O'Neil Test\sh.rnnn");
        let escaped = filter_path(model);
        assert_eq!(denoise_filter(0, Some(model)), "");
        assert_eq!(denoise_filter(0, None), "");
        assert_eq!(denoise_filter(1, Some(model)), format!("highpass=f=80,arnndn=m={escaped}:mix=0.7"));
        assert_eq!(denoise_filter(2, Some(model)), format!("highpass=f=90,arnndn=m={escaped}"));
        assert_eq!(
            denoise_filter(3, Some(model)),
            format!("highpass=f=100,arnndn=m={escaped},agate=threshold=0.01:ratio=4:attack=3:release=200")
        );
        // Repli sans modèle : identique à l'ancien filtre.
        assert_eq!(denoise_filter(1, None), "highpass=f=80,afftdn=nr=8:nf=-45:tn=1");
        assert_eq!(
            denoise_filter(2, None),
            "highpass=f=90,afftdn=nr=14:nf=-40:tn=1,agate=threshold=0.008:ratio=3:attack=5:release=250"
        );
        assert_eq!(
            denoise_filter(3, None),
            "highpass=f=100,afftdn=nr=24:nf=-35:tn=1,agate=threshold=0.015:ratio=6:attack=3:release=200"
        );
    }

    #[test]
    fn mix_filter_places_denoise_before_stereo() {
        let dummy = |filter: &str| AudioSource {
            pipe: String::new(),
            rate: 48_000,
            channels: 1,
            volume: 1.0,
            filter: filter.into(),
            stop: Arc::new(AtomicBool::new(true)),
        };
        let sys = dummy("");
        let mic = dummy(&denoise_filter(2, Some(Path::new(r"C:\models\sh.rnnn"))));
        let fg = mix_filter(&[sys, mic]);
        assert!(
            fg.contains("[1:a]aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo,volume=1.00[a0];"),
            "source sans filtre invalide : {fg}"
        );
        assert!(
            fg.contains(r"[2:a]aresample=48000,highpass=f=90,arnndn=m='C\:/models/sh.rnnn',aformat=sample_fmts=fltp:channel_layouts=stereo,volume=1.00[a1];"),
            "le filtre micro doit précéder la conversion stéréo : {fg}"
        );
        assert!(fg.ends_with("[a0][a1]amix=inputs=2:duration=longest:normalize=0[aout]"));
    }

    fn parse_mean_volume(stderr: &str) -> Option<f32> {
        for line in stderr.lines() {
            if let Some(rest) = line.split("mean_volume:").nth(1) {
                let num = rest.trim().strip_suffix("dB")?.trim();
                return num.parse::<f32>().ok();
            }
        }
        None
    }

    /// Vérifie que `arnndn` fonctionne avec le FFmpeg livré (chemin avec espace et apostrophe)
    /// et abaisse un bruit blanc d'au moins 10 dB.
    /// `cargo test --release arnndn_reduces_noise -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn arnndn_reduces_noise() {
        let ff = [
            Some(PathBuf::from("installer/payload/ffmpeg.exe")),
            std::env::var_os("LOOKOUT_TEST_FFMPEG").map(PathBuf::from),
            crate::ffmpeg::find_ffmpeg(""),
        ]
        .into_iter()
        .flatten()
        .find(|p| p.exists());
        let Some(ff) = ff else {
            println!("ffmpeg.exe introuvable, test ignoré");
            return;
        };

        let tmp = std::env::temp_dir().join(format!("lookout O'Neil Test {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let model_path = tmp.join("sh.rnnn");
        std::fs::write(&model_path, RNNOISE_MODEL).unwrap();

        let run_ff = |af: &str| -> (bool, String) {
            let out = crate::ffmpeg::command(&ff)
                .args(["-hide_banner", "-f", "lavfi", "-i", "anoisesrc=d=2:a=0.3:r=48000:seed=1", "-af", af, "-f", "null", "-"])
                .output()
                .expect("lancement de ffmpeg");
            (out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned())
        };

        let (ok_raw, err_raw) = run_ff("volumedetect");
        let af_filtered = format!("{},volumedetect", denoise_filter(2, Some(&model_path)));
        let (ok_den, err_den) = run_ff(&af_filtered);
        let _ = std::fs::remove_dir_all(&tmp);

        assert!(ok_raw, "ffmpeg sans filtre a échoué : {err_raw}");
        assert!(ok_den, "ffmpeg avec arnndn a échoué : {err_den}");
        let raw_db = parse_mean_volume(&err_raw).expect("mean_volume brut introuvable");
        let den_db = parse_mean_volume(&err_den).expect("mean_volume filtré introuvable");
        let drop_db = raw_db - den_db;
        println!("arnndn : brut {raw_db:.1} dB -> filtré {den_db:.1} dB (baisse de {drop_db:.1} dB)");
        assert!(drop_db >= 10.0, "baisse insuffisante : {drop_db:.1} dB (attendu >= 10 dB)");
    }
}
