//! Tout ce qui passe par FFmpeg : détection, encodeurs, concaténation, découpe, miniatures.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

pub fn no_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

/// Rattache un processus enfant à un Job Object « kill on close » : si l'app
/// plante ou est tuée, Windows termine aussi FFmpeg.
#[cfg(windows)]
pub fn bind_to_app_lifetime(child: &std::process::Child) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::*;
    static JOB: OnceLock<usize> = OnceLock::new();
    let job = *JOB.get_or_init(|| unsafe {
        let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if h.is_null() {
            return 0;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            h,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        h as usize
    });
    if job != 0 {
        unsafe {
            AssignProcessToJobObject(job as _, child.as_raw_handle() as _);
        }
    }
}

#[cfg(not(windows))]
pub fn bind_to_app_lifetime(_child: &std::process::Child) {}

pub fn command(ffmpeg: &Path) -> Command {
    let mut c = Command::new(ffmpeg);
    no_window(&mut c);
    c.stdin(Stdio::null());
    c
}

fn works(p: &Path) -> bool {
    let mut c = Command::new(p);
    no_window(&mut c);
    c.arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Ordre : chemin choisi, à côté de l'exécutable, puis PATH.
pub fn find_ffmpeg(custom: &str) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if !custom.trim().is_empty() {
        candidates.push(PathBuf::from(custom.trim()));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("ffmpeg.exe"));
            candidates.push(dir.join("ffmpeg").join("ffmpeg.exe"));
        }
    }
    candidates.push(PathBuf::from("ffmpeg"));
    candidates.into_iter().find(|p| works(p))
}

fn tail(bytes: &[u8], lines: usize) -> String {
    let s = String::from_utf8_lossy(bytes);
    let v: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    v[v.len().saturating_sub(lines)..].join("\n")
}

fn run(mut cmd: Command) -> Result<(), String> {
    let out = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("Impossible de lancer FFmpeg : {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(tail(&out.stderr, 4))
    }
}

// ---------- Encodeurs ----------

pub const ENCODER_ORDER: [&str; 4] = ["h264_nvenc", "h264_amf", "h264_qsv", "libx264"];

pub fn encoder_label(name: &str) -> &'static str {
    match name {
        "h264_nvenc" => "NVIDIA NVENC (H.264)",
        "h264_amf" => "AMD AMF (H.264)",
        "h264_qsv" => "Intel Quick Sync (H.264)",
        "libx264" => "Processeur x264 (H.264)",
        "auto" => "Automatique",
        _ => "Inconnu",
    }
}

pub fn pix_fmt(encoder: &str) -> &'static str {
    if encoder == "h264_qsv" { "nv12" } else { "yuv420p" }
}

pub fn encoder_opts(encoder: &str) -> Vec<&'static str> {
    // Réglages équilibrés qualité / charge pour un enregistrement en jeu.
    match encoder {
        "h264_nvenc" => vec!["-preset", "p4", "-tune", "hq", "-rc", "cbr"],
        "h264_amf" => vec!["-quality", "balanced", "-rc", "cbr"],
        "h264_qsv" => vec!["-preset", "faster"],
        _ => vec!["-preset", "superfast", "-sc_threshold", "0"],
    }
}

static ENCODERS: OnceLock<Vec<String>> = OnceLock::new();

/// Teste réellement chaque encodeur matériel (un encodeur listé n'est pas forcément utilisable).
pub fn detect_encoders(ffmpeg: &Path) -> &'static Vec<String> {
    ENCODERS.get_or_init(|| {
        ENCODER_ORDER
            .iter()
            .filter(|enc| {
                let mut c = command(ffmpeg);
                c.args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
                    .arg("color=c=black:s=1280x720:r=30")
                    .args(["-frames:v", "5", "-pix_fmt", pix_fmt(enc), "-c:v", enc, "-f", "null", "-"]);
                run(c).is_ok()
            })
            .map(|s| s.to_string())
            .collect()
    })
}

pub fn cached_encoders() -> Option<&'static Vec<String>> {
    ENCODERS.get()
}

pub fn resolve_encoder(ffmpeg: &Path, choice: &str) -> String {
    if choice != "auto" && !choice.is_empty() {
        return choice.to_string();
    }
    detect_encoders(ffmpeg).first().cloned().unwrap_or_else(|| "libx264".into())
}

/// Encodeur choisi, sans lancer de détection (pour l'affichage).
pub fn resolved_encoder_cached(choice: &str) -> Option<String> {
    if choice != "auto" && !choice.is_empty() {
        return Some(choice.to_string());
    }
    cached_encoders().and_then(|l| l.first().cloned())
}

/// Capture 100 % GPU : les textures de `ddagrab` vont directement à NVENC, sans
/// recopie vers le processeur ni mise à l'échelle (la vidéo est donc en
/// résolution native). `scale_d3d11` ne fonctionne pas sur ces textures avec le
/// FFmpeg fourni, d'où l'absence de redimensionnement. AMF accepte aussi le
/// D3D11 mais n'a pas été vérifié : il garde le chemin par le processeur.
pub fn gpu_direct(capture_dda: bool, encoder: &str) -> bool {
    capture_dda && encoder == "h264_nvenc"
}

static SCREENS: OnceLock<std::sync::Mutex<std::collections::HashMap<u32, (u32, u32)>>> = OnceLock::new();

/// Taille native de l'écran `output_idx` telle que la voit `ddagrab` (mise en cache).
pub fn screen_size(ffmpeg: &Path, monitor: u32) -> Option<(u32, u32)> {
    let cache = SCREENS.get_or_init(Default::default);
    if let Some(s) = cache.lock().unwrap().get(&monitor) {
        return Some(*s);
    }
    let mut c = command(ffmpeg);
    c.args(["-hide_banner", "-f", "lavfi", "-i"])
        .arg(format!("ddagrab=output_idx={monitor}:framerate=5"))
        .args(["-frames:v", "1", "-f", "null", "-"]);
    let out = c.stdout(Stdio::null()).stderr(Stdio::piped()).output().ok()?;
    let s = String::from_utf8_lossy(&out.stderr);
    let line = s.lines().find(|l| l.contains(" Video: "))?;
    let size = line.split([',', ' ', '(', ')']).find_map(|tok| {
        let (w, h) = tok.split_once('x')?;
        let (w, h) = (w.parse::<u32>().ok()?, h.parse::<u32>().ok()?);
        (w > 0 && h > 0).then_some((w, h)) // écarte « 0x1234… »
    })?;
    cache.lock().unwrap().insert(monitor, size);
    Some(size)
}

pub fn cached_screen_size(monitor: u32) -> Option<(u32, u32)> {
    SCREENS.get()?.lock().unwrap().get(&monitor).copied()
}

// ---------- Analyse ----------

#[derive(Clone, Debug, Default)]
pub struct Probe {
    pub duration: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    /// Fréquence nominale (`tbr`), 0 si inconnue.
    pub nominal_fps: f64,
    pub has_audio: bool,
}

/// Lit durée, résolution, fréquence d'images et présence d'audio depuis `ffmpeg -i`.
pub fn probe(ffmpeg: &Path, file: &Path) -> Option<Probe> {
    let mut c = command(ffmpeg);
    c.args(["-hide_banner", "-i"]).arg(file);
    let out = c.stdout(Stdio::null()).stderr(Stdio::piped()).output().ok()?;
    let s = String::from_utf8_lossy(&out.stderr);
    let mut p = Probe { fps: 30.0, ..Default::default() };
    let i = s.find("Duration: ")?;
    let t = s[i + 10..].split(',').next()?.trim();
    let mut parts = t.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let sec: f64 = parts.next()?.parse().ok()?;
    p.duration = h * 3600.0 + m * 60.0 + sec;
    for line in s.lines() {
        if line.contains(" Audio: ") {
            p.has_audio = true;
        }
        if line.contains(" Video: ") && p.width == 0 {
            for tok in line.split(", ") {
                let first = tok.split_whitespace().next().unwrap_or("");
                if let Some((w, hh)) = first.split_once('x') {
                    if let (Ok(w), Ok(hh)) = (w.parse::<u32>(), hh.parse::<u32>()) {
                        p.width = w;
                        p.height = hh;
                    }
                }
                if let Some(f) = tok.strip_suffix(" fps") {
                    if let Ok(f) = f.trim().parse::<f64>() {
                        p.fps = f;
                    }
                }
                if let Some(f) = tok.strip_suffix(" tbr") {
                    if let Ok(f) = f.trim().parse::<f64>() {
                        p.nominal_fps = f;
                    }
                }
            }
        }
    }
    Some(p)
}

// ---------- Post-traitement ----------

pub fn thumbnail(ffmpeg: &Path, video: &Path, out: &Path, at: f64) -> Result<(), String> {
    let mut c = command(ffmpeg);
    c.args(["-y", "-hide_banner", "-loglevel", "error", "-ss"])
        .arg(format!("{at:.2}"))
        .arg("-i")
        .arg(video)
        .args(["-frames:v", "1", "-vf", "scale=480:-2", "-q:v", "4"])
        .arg(out);
    run(c)
}

/// Assemble les segments MPEG-TS bout à bout dans FFmpeg, sans ré-encodage.
/// Leurs timestamps sont continus : le démuxeur `concat` n'est pas utilisé car
/// il estime la durée de chaque fichier et ajoute ~40 ms de vide par jonction.
pub fn concat(ffmpeg: &Path, segments: &[PathBuf], out: &Path, has_audio: bool) -> Result<(), String> {
    let mut c = command(ffmpeg);
    c.args(["-y", "-hide_banner", "-loglevel", "error", "-f", "mpegts", "-i", "pipe:0", "-c", "copy"]);
    if has_audio {
        c.args(["-bsf:a", "aac_adtstoasc"]);
    }
    c.args(["-avoid_negative_ts", "make_zero", "-movflags", "+faststart"])
        .arg(out)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| format!("Impossible de lancer FFmpeg : {e}"))?;
    let mut stdin = child.stdin.take().ok_or("Entrée FFmpeg indisponible")?;
    let stderr = child.stderr.take();
    // Lu en parallèle : un tube d'erreurs plein bloquerait FFmpeg.
    let log = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut e) = stderr {
            let _ = e.read_to_end(&mut bytes);
        }
        bytes
    });
    let mut copy_error = None;
    for seg in segments {
        if let Err(e) = std::fs::File::open(seg).and_then(|mut f| std::io::copy(&mut f, &mut stdin)) {
            copy_error = Some(format!("{} : {e}", seg.display()));
            break;
        }
    }
    drop(stdin); // fin du flux : FFmpeg finalise le MP4
    let status = child.wait().map_err(|e| e.to_string())?;
    let log = log.join().unwrap_or_default();
    if !status.success() {
        return Err(tail(&log, 4));
    }
    copy_error.map_or(Ok(()), Err)
}

/// Découpe sans ré-encodage (précision ≈ 1 s grâce aux images clés chaque seconde).
pub fn trim(ffmpeg: &Path, src: &Path, start: f64, end: f64, out: &Path) -> Result<(), String> {
    let mut c = command(ffmpeg);
    c.args(["-y", "-hide_banner", "-loglevel", "error", "-ss"])
        .arg(format!("{start:.3}"))
        .arg("-i")
        .arg(src)
        .arg("-t")
        .arg(format!("{:.3}", (end - start).max(0.1)))
        .args(["-map", "0", "-c", "copy", "-avoid_negative_ts", "make_zero", "-movflags", "+faststart"])
        .arg(out);
    run(c)
}
