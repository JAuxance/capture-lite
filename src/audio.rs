//! Capture audio : son du système (boucle WASAPI) et micro, via cpal.
//!
//! Chaque source écrit du PCM f32 continu dans un tube nommé Windows que
//! FFmpeg lit comme une entrée. Les silences (WASAPI n'envoie rien quand rien
//! ne joue) sont comblés à l'horloge murale pour que l'audio reste calé sur la
//! vidéo.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Ring = Arc<Mutex<VecDeque<f32>>>;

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
            r"\\.\pipe\capturelite-{}-{}-{}",
            std::process::id(),
            if loopback { "sys" } else { "mic" },
            COUNTER.fetch_add(1, Ordering::Relaxed)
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
            writer_loop(handle, &ring, rate, ch as usize, &stop2);
            drop(stream);
        });
        let (rate, channels) = rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "le périphérique audio ne répond pas".to_string())??;
        Ok(Self { pipe, rate, channels, volume, filter: String::new(), stop })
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

#[cfg(windows)]
fn create_pipe(name: &str) -> Result<PipeHandle, String> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_OUTBOUND;
    use windows_sys::Win32::System::Pipes::{CreateNamedPipeW, PIPE_TYPE_BYTE, PIPE_WAIT};
    let w = wide(name);
    let h = unsafe {
        CreateNamedPipeW(w.as_ptr(), PIPE_ACCESS_OUTBOUND, PIPE_TYPE_BYTE | PIPE_WAIT, 1, 1 << 14, 0, 0, std::ptr::null())
    };
    if h == INVALID_HANDLE_VALUE {
        return Err("impossible de créer le tube audio".into());
    }
    Ok(PipeHandle(h))
}

#[cfg(windows)]
fn writer_loop(h: PipeHandle, ring: &Ring, rate: u32, ch: usize, stop: &AtomicBool) {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_PIPE_CONNECTED};
    use windows_sys::Win32::System::Pipes::ConnectNamedPipe;
    let ok = unsafe { ConnectNamedPipe(h.0, std::ptr::null_mut()) != 0 || GetLastError() == ERROR_PIPE_CONNECTED };
    if !ok || stop.load(Ordering::SeqCst) {
        unsafe { CloseHandle(h.0) };
        return;
    }
    let mut file = unsafe { std::fs::File::from_raw_handle(h.0 as _) };
    ring.lock().unwrap().clear();
    let connected = Instant::now();
    let mut t0 = Instant::now();
    let mut written: u64 = 0;
    let mut synced = false;
    let mut buf: Vec<u8> = Vec::with_capacity(1 << 16);
    let backlog = (rate as usize * ch) * 8 / 100; // 80 ms max de retard
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(10));
        let target = (t0.elapsed().as_secs_f64() * rate as f64) as u64;
        if target <= written {
            continue;
        }
        let frames = (target - written) as usize;
        let need = frames * ch;
        buf.clear();
        {
            let mut r = ring.lock().unwrap();
            if r.len() > need + backlog {
                let extra = (r.len() - need - backlog / 2) / ch * ch;
                r.drain(..extra);
            }
            let take = need.min(r.len() / ch * ch);
            for s in r.drain(..take) {
                buf.extend_from_slice(&s.to_le_bytes());
            }
            for _ in take..need {
                buf.extend_from_slice(&0f32.to_le_bytes());
            }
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
            ring.lock().unwrap().clear();
        }
    }
}

#[cfg(not(windows))]
struct PipeHandle;
#[cfg(not(windows))]
fn create_pipe(_: &str) -> Result<PipeHandle, String> {
    Err("Windows uniquement".into())
}
#[cfg(not(windows))]
fn writer_loop(_: PipeHandle, _: &Ring, _: u32, _: usize, _: &AtomicBool) {}

/// Filtre FFmpeg qui mixe les sources audio (entrées 1..=n) en une piste stéréo 48 kHz.
pub fn mix_filter(sources: &[AudioSource]) -> String {
    let mut f = String::new();
    for (i, s) in sources.iter().enumerate() {
        f.push_str(&format!(
            "[{}:a]aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo,{}volume={:.2}[a{}];",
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

/// Réduction de bruit du micro (0 = désactivée, 1 = légère, 2 = moyenne, 3 = forte) :
/// passe-haut (souffle, vibrations), débruitage FFT adaptatif, puis noise gate
/// qui coupe le fond (clavier, ventilo) quand tu ne parles pas.
pub fn denoise_filter(level: u8) -> String {
    match level {
        0 => String::new(),
        1 => "highpass=f=80,afftdn=nr=8:nf=-45:tn=1".into(),
        2 => "highpass=f=90,afftdn=nr=14:nf=-40:tn=1,agate=threshold=0.008:ratio=3:attack=5:release=250".into(),
        _ => "highpass=f=100,afftdn=nr=24:nf=-35:tn=1,agate=threshold=0.015:ratio=6:attack=3:release=200".into(),
    }
}
