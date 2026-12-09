//! Audio capture: system sound (WASAPI loopback) and microphone, through cpal.
//!
//! Each source writes continuous f32 PCM into a Windows named pipe that
//! FFmpeg reads as an input. Silences (WASAPI sends nothing when nothing is
//! playing) are filled against the wall clock so the audio stays aligned with
//! the video.
//!
//! How it fits in: `recorder.rs` creates one `AudioSource` per enabled source
//! (system sound, per-app system sound from `appsound.rs`, microphone), adds
//! `ffmpeg_input_args` to the FFmpeg command line and uses `mix_filter` to
//! merge them into the single audio track of the recording.

use crate::i18n::{tr, trf};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::appsound::{Ring, Rings};

/// Names of the output devices (speakers, headsets) whose sound can be recorded.
pub fn list_outputs() -> Vec<String> {
    cpal::default_host()
        .output_devices()
        .map(|it| it.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}

/// Names of the input devices (microphones).
pub fn list_inputs() -> Vec<String> {
    cpal::default_host()
        .input_devices()
        .map(|it| it.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}

/// Finds the device called `name`, or the system default when `name` is empty
/// or no longer exists (unplugged headset…). `loopback` selects output devices:
/// WASAPI loopback records what an *output* device is playing.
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

/// Appends samples to a ring and drops the oldest ones beyond `cap`, so the
/// ring cannot grow without bound when nobody reads it.
fn push(ring: &Ring, data: impl Iterator<Item = f32>, cap: usize) {
    let mut r = ring.lock().unwrap();
    r.extend(data);
    if r.len() > cap {
        let n = r.len() - cap;
        r.drain(..n);
    }
}

/// Opens and starts the capture stream of `dev`, converting whatever sample
/// format the device uses to f32 into `ring`.
/// Returns the stream (must be kept alive), its sample rate and channel count.
fn build_stream(dev: &cpal::Device, loopback: bool, ring: Ring) -> Result<(cpal::Stream, u32, u16), String> {
    // For loopback, cpal opens an *input* stream on an output device using
    // that device's output format: the device's own mix format is the only
    // one WASAPI shared mode accepts without conversion.
    let sup = if loopback { dev.default_output_config() } else { dev.default_input_config() }.map_err(|e| e.to_string())?;
    let rate = sup.sample_rate().0;
    let ch = sup.channels();
    // Keep at most 2 s of audio in the ring.
    let cap = rate as usize * ch as usize * 2;
    let cfg: cpal::StreamConfig = sup.config();
    // Stream errors happen on cpal's thread: nothing to do but log them.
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
        f => return Err(trf("unsupported audio format: {f}", &[("f", &format!("{f:?}"))])),
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok((stream, rate, ch))
}

/// One running audio capture feeding a named pipe. Stops when dropped.
pub struct AudioSource {
    /// Full name of the named pipe (`\\.\pipe\lookout-…`), given to FFmpeg as input.
    pub pipe: String,
    /// Sample rate of the PCM written to the pipe, in Hz.
    pub rate: u32,
    /// Channel count of the PCM written to the pipe.
    pub channels: u16,
    /// Linear gain applied by FFmpeg in `mix_filter` (1.0 = unchanged).
    pub volume: f32,
    /// Extra FFmpeg filters for this source (microphone noise reduction).
    pub filter: String,
    /// Set to end the capture and writer threads.
    stop: Arc<AtomicBool>,
}

/// Makes pipe names unique within the process (several sources, several recordings).
static COUNTER: AtomicU32 = AtomicU32::new(0);

/// NUL-terminated UTF-16 string for the Win32 W APIs.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

impl AudioSource {
    /// Starts the capture and creates the pipe. Call before launching FFmpeg.
    /// `loopback`: record an output device instead of a microphone.
    /// `device`: device name, empty for the system default.
    pub fn start(loopback: bool, device: &str, volume: f32) -> Result<Self, String> {
        // Process id + counter + random part: unique, and not guessable by
        // another process trying to squat the name first.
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
        // cpal streams are not `Send`: the stream must be created, used and
        // dropped on the same thread, so the whole capture lives there and
        // only reports its format (or its error) back.
        std::thread::spawn(move || {
            let Some(dev) = find_device(loopback, &device) else {
                let _ = tx.send(Err(if loopback { tr("no audio output") } else { tr("no microphone") }.into()));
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
            // A single source is the degenerate case of a mix of one ring.
            writer_loop(handle, &Arc::new(Mutex::new(vec![ring])), rate, ch as usize, &stop2);
            drop(stream);
        });
        let (rate, channels) = match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(r) => r?,
            Err(_) => {
                // The capture thread will stop by itself (microphone released).
                stop.store(true, Ordering::SeqCst);
                return Err(tr("the audio device is not responding").to_string());
            }
        };
        Ok(Self { pipe, rate, channels, volume, filter: String::new(), stop })
    }

    /// System sound without the `muted` apps (lowercase executable names).
    /// Fails if Windows does not offer per-app capture (before 10 2004).
    pub fn start_apps(muted: &[String], volume: f32) -> Result<Self, String> {
        let pipe = format!(
            r"\\.\pipe\lookout-{}-apps-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed),
            uuid::Uuid::new_v4().simple()
        );
        let stop = Arc::new(AtomicBool::new(false));
        let rings: Rings = Arc::new(Mutex::new(Vec::new()));
        // The per-app capture reports failure synchronously, before any pipe
        // exists, so the caller can fall back to plain loopback.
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

    /// FFmpeg arguments declaring this pipe as a raw PCM input.
    pub fn ffmpeg_input_args(&self) -> Vec<String> {
        vec![
            // Large queue: the pipe delivers small bursts and FFmpeg must not
            // drop packets while the video encoder is busy.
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

    /// Stops the capture. Safe to call several times.
    pub fn stop(&self) {
        if self.stop.swap(true, Ordering::SeqCst) {
            return;
        }
        // Unblock a pending ConnectNamedPipe by connecting to the pipe ourselves
        // (happens when FFmpeg never opened it, e.g. it failed to start).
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

/// Raw handle of the server end of the named pipe.
#[cfg(windows)]
struct PipeHandle(windows_sys::Win32::Foundation::HANDLE);
// A pipe handle can be used from any thread.
#[cfg(windows)]
unsafe impl Send for PipeHandle {}

/// Security descriptor of the pipe: only the current user (and SYSTEM) can
/// connect to it. Without it the pipe would get the default security and
/// another account on the machine could read the sound (microphone included).
/// The caller must `LocalFree` the returned descriptor.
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
        // u64 buffer: TOKEN_USER must be aligned (a Vec<u8> is not).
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
        // Protected DACL: full access for the user and SYSTEM, nothing else.
        let sddl = wide(&format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)"));
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) == 0 {
            return None;
        }
        let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd, bInheritHandle: 0 };
        Some((sa, sd))
    }
}

/// Creates the outbound named pipe FFmpeg will connect to.
#[cfg(windows)]
fn create_pipe(name: &str) -> Result<PipeHandle, String> {
    use windows_sys::Win32::Foundation::{LocalFree, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_OUTBOUND};
    use windows_sys::Win32::System::Pipes::{CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT};
    let w = wide(name);
    // Without a descriptor we refuse rather than expose the sound to everyone.
    let (sa, sd) = pipe_security().ok_or(tr("could not secure the audio pipe"))?;
    let h = unsafe {
        // FIRST_PIPE_INSTANCE: fail if someone already created a pipe with
        // this name. REJECT_REMOTE_CLIENTS: never reachable over the network.
        // One instance, 16 KiB output buffer.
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
    // The pipe keeps its own copy of the descriptor.
    unsafe { LocalFree(sd.cast()) };
    if h == INVALID_HANDLE_VALUE {
        return Err(tr("could not create the audio pipe").into());
    }
    Ok(PipeHandle(h))
}

/// Waits for FFmpeg to connect, then writes the mix of `rings` to the pipe at
/// exactly `rate` frames per second of wall-clock time, padding with silence
/// when the sources have nothing. Runs until `stop` is set or the pipe breaks.
/// `ch` is the channel count of every ring. Closes the pipe on return.
#[cfg(windows)]
fn writer_loop(h: PipeHandle, rings: &Rings, rate: u32, ch: usize, stop: &AtomicBool) {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_PIPE_CONNECTED};
    use windows_sys::Win32::System::Pipes::ConnectNamedPipe;
    if stop.load(Ordering::SeqCst) {
        unsafe { CloseHandle(h.0) };
        return;
    }
    // Blocks until FFmpeg opens the pipe. ERROR_PIPE_CONNECTED means it was
    // already connected before we called, which is just as good.
    let ok = unsafe { ConnectNamedPipe(h.0, std::ptr::null_mut()) != 0 || GetLastError() == ERROR_PIPE_CONNECTED };
    if !ok || stop.load(Ordering::SeqCst) {
        unsafe { CloseHandle(h.0) };
        return;
    }
    // From here the File owns the handle and closes it when dropped.
    // Discard what was captured while waiting for the connection.
    let mut file = unsafe { std::fs::File::from_raw_handle(h.0 as _) };
    clear(rings);
    // `connected`: when FFmpeg opened the pipe. `t0`/`written`: the audio
    // clock, i.e. how many frames should have been written since `t0`.
    let connected = Instant::now();
    let mut t0 = Instant::now();
    let mut written: u64 = 0;
    let mut synced = false;
    let mut buf: Vec<u8> = Vec::with_capacity(1 << 16);
    let mut mix: Vec<f32> = Vec::with_capacity(1 << 14);
    let backlog = (rate as usize * ch) * 8 / 100; // 80 ms of lag at most
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(10));
        // Number of frames the wall clock says we owe since `t0`.
        let target = (t0.elapsed().as_secs_f64() * rate as f64) as u64;
        if target <= written {
            continue;
        }
        // At most one second per pass: after a long stall (PC asleep) the gap
        // is caught up in steps instead of one buffer of several GB.
        let frames = ((target - written) as usize).min(rate as usize);
        let need = frames * ch;
        mix.clear();
        mix.resize(need, 0.0);
        // Sum every ring into `mix`; anything missing stays at zero (silence).
        for ring in rings.lock().unwrap().iter() {
            let mut r = ring.lock().unwrap();
            // The device clock runs a bit faster than ours, or we were
            // stalled: trim the ring back to half the allowed backlog (on a
            // whole frame) instead of letting the sound drift late.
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
        // A/V sync: FFmpeg opens the pipe well before it reads continuously
        // (capture and encoder initialisation). Without a correction, the
        // sound of that wait would be inserted at the start and all the audio
        // would lag. At the first blocking write, we start again from zero:
        // the audio timeline then begins at the same time as the video.
        if !synced && connected.elapsed() < Duration::from_secs(8) && w0.elapsed() > Duration::from_millis(40) {
            synced = true;
            t0 = Instant::now();
            written = 0;
            clear(rings);
        }
    }
}

/// Empties every ring.
fn clear(rings: &Rings) {
    for r in rings.lock().unwrap().iter() {
        r.lock().unwrap().clear();
    }
}

/// Non-Windows stub.
#[cfg(not(windows))]
struct PipeHandle;
/// Non-Windows stub: named pipes are Windows-only here.
#[cfg(not(windows))]
fn create_pipe(_: &str) -> Result<PipeHandle, String> {
    Err("Windows only".into())
}
/// Non-Windows stub.
#[cfg(not(windows))]
fn writer_loop(_: PipeHandle, _: &Rings, _: u32, _: usize, _: &AtomicBool) {}

/// Embedded RNNoise model ("somnolent-hogwash", public domain, rnnoise-models).
const RNNOISE_MODEL: &[u8] = include_bytes!("../assets/rnnoise/sh.rnnn");

/// Extracts `models/sh.rnnn` if it is missing or its size differs, and returns its path.
/// On a disk error, returns `None` to fall back on the old filter without blocking the capture.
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

/// Escapes a file path for an FFmpeg filter option (`arnndn=m=...`).
/// FFmpeg parses the string in two passes (filter graph, then filter options):
/// `'...'` protects spaces, `\:` protects the `:` of the Windows drive in the 2nd pass, and
/// `'\\\''` closes the quote, escapes the apostrophe for both passes, then reopens the quote.
pub fn filter_path(p: &Path) -> String {
    let s = p
        .to_string_lossy()
        .replace('\\', "/")
        .replace('\'', r"'\\\''")
        .replace(':', r"\:");
    format!("'{s}'")
}

/// FFmpeg filter that mixes the audio sources (inputs 1..=n) into one 48 kHz stereo track.
/// A source's own filter (microphone denoising) runs before the stereo conversion
/// so it works in mono at 48 kHz (half the computation for RNNoise).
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
    // A lone source needs no amix: pass it straight through.
    if sources.len() == 1 {
        f.push_str("[a0]anull[aout]");
    } else {
        for i in 0..sources.len() {
            f.push_str(&format!("[a{i}]"));
        }
        // normalize=0: keep each source at its own volume instead of dividing
        // by the number of inputs.
        f.push_str(&format!("amix=inputs={}:duration=longest:normalize=0[aout]", sources.len()));
    }
    f
}

/// Microphone noise reduction (0 = off, 1 = light, 2 = medium, 3 = strong).
/// With the RNNoise model (`arnndn`), non-voice noises (keyboard, clicks, breath) are
/// removed; with no model available (`None`), falls back to FFT denoising + noise gate.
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

    /// Power of frequency `f` (Goertzel) in a mono signal.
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

    /// Reads 1.5 s from the pipe and returns the power of A 440 (left channel),
    /// ignoring the first half second.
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

    /// Plays an A 440 in this process, records it per app, then checks that
    /// it disappears when this process is muted.
    /// `cargo test --release per_app -- --ignored --nocapture` (Windows 10 2004+).
    #[test]
    #[ignore]
    fn per_app_capture_mutes_the_chosen_app() {
        let dev = cpal::default_host().default_output_device().expect("audio output");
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
        println!("apps: {:?}", apps.iter().map(|a| &a.name).collect::<Vec<_>>());
        assert!(apps.iter().any(|a| a.exe == me), "{me} missing from the apps");

        let t0 = Instant::now();
        let with = AudioSource::start_apps(&[], 1.0).unwrap();
        println!("start-up: {:?}", t0.elapsed());
        let p_with = record_440(&with);
        drop(with);

        let without = AudioSource::start_apps(&[me.clone()], 1.0).unwrap();
        let p_without = record_440(&without);
        drop(without);
        println!("440 Hz power: recorded {p_with:.2e}, muted {p_without:.2e}");
        assert!(p_with > 1e-4, "the app's sound is not captured");
        assert!(p_without < p_with / 100.0, "the muted app's sound is still there");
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
        // Fallback without a model: identical to the old filter.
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
            "invalid unfiltered source: {fg}"
        );
        assert!(
            fg.contains(r"[2:a]aresample=48000,highpass=f=90,arnndn=m='C\:/models/sh.rnnn',aformat=sample_fmts=fltp:channel_layouts=stereo,volume=1.00[a1];"),
            "the microphone filter must come before the stereo conversion: {fg}"
        );
        assert!(fg.ends_with("[a0][a1]amix=inputs=2:duration=longest:normalize=0[aout]"));
    }

    /// Extracts the `mean_volume` (dB) printed by FFmpeg's `volumedetect` filter.
    fn parse_mean_volume(stderr: &str) -> Option<f32> {
        for line in stderr.lines() {
            if let Some(rest) = line.split("mean_volume:").nth(1) {
                let num = rest.trim().strip_suffix("dB")?.trim();
                return num.parse::<f32>().ok();
            }
        }
        None
    }

    /// Checks that `arnndn` works with the bundled FFmpeg (path with a space and an apostrophe)
    /// and lowers white noise by at least 10 dB.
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
            println!("ffmpeg.exe not found, test skipped");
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
                .expect("launching ffmpeg");
            (out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned())
        };

        let (ok_raw, err_raw) = run_ff("volumedetect");
        let af_filtered = format!("{},volumedetect", denoise_filter(2, Some(&model_path)));
        let (ok_den, err_den) = run_ff(&af_filtered);
        let _ = std::fs::remove_dir_all(&tmp);

        assert!(ok_raw, "ffmpeg without a filter failed: {err_raw}");
        assert!(ok_den, "ffmpeg with arnndn failed: {err_den}");
        let raw_db = parse_mean_volume(&err_raw).expect("raw mean_volume not found");
        let den_db = parse_mean_volume(&err_den).expect("filtered mean_volume not found");
        let drop_db = raw_db - den_db;
        println!("arnndn: raw {raw_db:.1} dB -> filtered {den_db:.1} dB (drop of {drop_db:.1} dB)");
        assert!(drop_db >= 10.0, "insufficient drop: {drop_db:.1} dB (expected >= 10 dB)");
    }
}
