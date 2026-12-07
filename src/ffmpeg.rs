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

/// Encodeurs H.264, du meilleur au plus sûr (le dernier est logiciel).
pub const ENCODER_ORDER: [&str; 4] = ["h264_nvenc", "h264_amf", "h264_qsv", "libx264"];
/// Encodeurs HEVC matériels utilisables à l'enregistrement. `libx265` est trop
/// lourd pour enregistrer en jouant : il ne sert qu'à l'allègement (voir `slim`).
pub const HEVC_ORDER: [&str; 3] = ["hevc_nvenc", "hevc_amf", "hevc_qsv"];
/// Encodeurs AV1 matériels (allègement des vieilles parties seulement).
pub const AV1_ORDER: [&str; 3] = ["av1_nvenc", "av1_amf", "av1_qsv"];
/// Enregistrement : toujours le meilleur encodeur matériel, en HEVC s'il existe.
pub const RECORD_ENCODER: &str = "auto";
pub const RECORD_CODEC: &str = "hevc";

/// Le réglage « Encodeur » désigne la carte ; le codec est choisi à part.
pub fn encoder_label(name: &str) -> &'static str {
    match name {
        "h264_nvenc" => "NVIDIA NVENC",
        "h264_amf" => "AMD AMF",
        "h264_qsv" => "Intel Quick Sync",
        "libx264" => "Processeur (H.264 seulement)",
        "hevc_nvenc" => "NVIDIA NVENC (HEVC)",
        "hevc_amf" => "AMD AMF (HEVC)",
        "hevc_qsv" => "Intel Quick Sync (HEVC)",
        "libx265" => "Processeur (HEVC)",
        "av1_nvenc" => "NVIDIA NVENC (AV1)",
        "av1_amf" => "AMD AMF (AV1)",
        "av1_qsv" => "Intel Quick Sync (AV1)",
        "auto" => "Automatique",
        _ => "Inconnu",
    }
}

pub fn is_hevc(encoder: &str) -> bool {
    encoder.starts_with("hevc_") || encoder == "libx265"
}

pub fn pix_fmt(encoder: &str) -> &'static str {
    if encoder.ends_with("_qsv") { "nv12" } else { "yuv420p" }
}

pub fn encoder_opts(encoder: &str) -> Vec<&'static str> {
    // Réglages équilibrés qualité / charge pour un enregistrement en jeu.
    match encoder {
        "h264_nvenc" | "hevc_nvenc" => vec!["-preset", "p4", "-tune", "hq", "-rc", "cbr"],
        "h264_amf" | "hevc_amf" => vec!["-quality", "balanced", "-rc", "cbr"],
        "h264_qsv" | "hevc_qsv" => vec!["-preset", "faster"],
        "libx265" => vec!["-preset", "fast", "-x265-params", "log-level=error"],
        _ => vec!["-preset", "superfast", "-sc_threshold", "0"],
    }
}

static ENCODERS: OnceLock<Vec<String>> = OnceLock::new();
/// (HEVC, AV1) matériels réellement utilisables.
static EXTRA: OnceLock<(Vec<String>, Vec<String>)> = OnceLock::new();
static X265: OnceLock<bool> = OnceLock::new();

fn encoder_works(ffmpeg: &Path, enc: &str) -> bool {
    let mut c = command(ffmpeg);
    c.args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i"])
        .arg("color=c=black:s=1280x720:r=30")
        .args(["-frames:v", "5", "-pix_fmt", pix_fmt(enc), "-c:v", enc, "-f", "null", "-"]);
    run(c).is_ok()
}

fn working(ffmpeg: &Path, list: &[&str]) -> Vec<String> {
    list.iter().filter(|e| encoder_works(ffmpeg, e)).map(|s| s.to_string()).collect()
}

/// Teste réellement chaque encodeur matériel (un encodeur listé n'est pas forcément utilisable).
/// Renvoie les encodeurs H.264 ; HEVC et AV1 sont détectés dans la foulée.
pub fn detect_encoders(ffmpeg: &Path) -> &'static Vec<String> {
    let h264 = ENCODERS.get_or_init(|| working(ffmpeg, &ENCODER_ORDER));
    detect_extra(ffmpeg);
    h264
}

fn detect_extra(ffmpeg: &Path) -> &'static (Vec<String>, Vec<String>) {
    EXTRA.get_or_init(|| (working(ffmpeg, &HEVC_ORDER), working(ffmpeg, &AV1_ORDER)))
}

pub fn detect_hevc(ffmpeg: &Path) -> &'static Vec<String> {
    &detect_extra(ffmpeg).0
}

pub fn detect_av1(ffmpeg: &Path) -> &'static Vec<String> {
    &detect_extra(ffmpeg).1
}

/// `libx265` utilisable (dernier recours de l'allègement, testé à la demande).
pub fn has_x265(ffmpeg: &Path) -> bool {
    *X265.get_or_init(|| encoder_works(ffmpeg, "libx265"))
}

pub fn cached_encoders() -> Option<&'static Vec<String>> {
    ENCODERS.get()
}

/// Encodeurs HEVC matériels détectés (None : détection pas encore faite).
pub fn cached_hevc() -> Option<&'static Vec<String>> {
    EXTRA.get().map(|e| &e.0)
}

/// Choix de l'encodeur pour un codec donné, sans effet de bord.
/// `choice` : réglage « Encodeur » (« auto » ou un encodeur H.264, qui désigne
/// alors la carte). En HEVC on garde la même carte ; « auto » prend le meilleur
/// HEVC. Sans HEVC utilisable, retour au H.264.
pub fn pick_encoder(choice: &str, codec: &str, h264: &[String], hevc: &[String]) -> String {
    let auto = choice.is_empty() || choice == "auto";
    // Ancienne valeur ou saisie directe d'un encodeur HEVC : on retrouve la carte.
    let h264_choice = match choice.strip_prefix("hevc_") {
        Some(v) => format!("h264_{v}"),
        None if choice == "libx265" => "libx264".into(),
        None => choice.to_string(),
    };
    let h264_pick = if auto { h264.first().cloned().unwrap_or_else(|| "libx264".into()) } else { h264_choice };
    if codec != "hevc" {
        return h264_pick;
    }
    if let Some(v) = h264_pick.strip_prefix("h264_").map(|v| format!("hevc_{v}")) {
        if hevc.contains(&v) {
            return v;
        }
    }
    match hevc.first() {
        Some(v) if auto => v.clone(),
        _ => h264_pick,
    }
}

/// Encodeur d'enregistrement pour le codec demandé. Le booléen indique un
/// retour au H.264 faute d'encodeur HEVC utilisable.
pub fn resolve_encoder_for(ffmpeg: &Path, choice: &str, codec: &str) -> (String, bool) {
    let enc = pick_encoder(choice, codec, detect_encoders(ffmpeg), detect_hevc(ffmpeg));
    let fell_back = codec == "hevc" && !is_hevc(&enc);
    (enc, fell_back)
}

/// Variante HEVC de l'encodeur affiché si le codec HEVC est choisi (pour
/// l'estimation des réglages, à partir des détections déjà faites).
pub fn with_codec(enc: &str, codec: &str) -> String {
    if codec != "hevc" || is_hevc(enc) {
        return enc.to_string();
    }
    match cached_hevc() {
        Some(hevc) => pick_encoder(enc, codec, &[], hevc),
        None => enc.to_string(),
    }
}

/// Variante H.264 de l'encodeur choisi (export pour Discord : HEVC y est mal lu).
pub fn h264_encoder(ffmpeg: &Path, choice: &str) -> String {
    let list = detect_encoders(ffmpeg);
    let h264 = pick_encoder(choice, "h264", list, &[]);
    if h264 == "libx264" || list.contains(&h264) { h264 } else { list.first().cloned().unwrap_or_else(|| "libx264".into()) }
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
/// `hevc_nvenc` accepte les mêmes textures (vérifié avec le FFmpeg fourni).
pub fn gpu_direct(capture_dda: bool, encoder: &str) -> bool {
    capture_dda && (encoder == "h264_nvenc" || encoder == "hevc_nvenc")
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
    /// Codec vidéo tel que l'écrit FFmpeg (« h264 », « hevc », « av1 »…).
    pub codec: String,
}

/// Vidéo servie par un joueur (mode Coach) : son contenu n'est pas de
/// confiance. Seul le démultiplexeur MP4 et le protocole HTTP sont permis, pour
/// qu'une playlist ou un « concat » forgé ne fasse pas lire un fichier local ou
/// une autre adresse à FFmpeg (M5).
pub fn remote_input_args(c: &mut Command, path: &Path) {
    if path.to_string_lossy().starts_with("http://") {
        c.args(["-protocol_whitelist", "http,tcp", "-f", "mp4"]);
    }
}

/// Lit durée, résolution, fréquence d'images et présence d'audio depuis `ffmpeg -i`.
pub fn probe(ffmpeg: &Path, file: &Path) -> Option<Probe> {
    let mut c = command(ffmpeg);
    c.arg("-hide_banner");
    remote_input_args(&mut c, file);
    c.arg("-i").arg(file);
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
            if let Some(rest) = line.split(" Video: ").nth(1) {
                p.codec = rest.split([' ', ',']).next().unwrap_or("").to_string();
            }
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
    let hevc = segments.first().and_then(|s| probe(ffmpeg, s)).is_some_and(|p| p.codec == "hevc");
    let mut c = command(ffmpeg);
    c.args(["-y", "-hide_banner", "-loglevel", "error", "-f", "mpegts", "-i", "pipe:0", "-c", "copy"]);
    if has_audio {
        c.args(["-bsf:a", "aac_adtstoasc"]);
    }
    if hevc {
        c.args(HVC1);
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
    let hevc = probe(ffmpeg, src).is_some_and(|p| p.codec == "hevc");
    let mut c = command(ffmpeg);
    c.args(["-y", "-hide_banner", "-loglevel", "error", "-ss"])
        .arg(format!("{start:.3}"))
        .arg("-i")
        .arg(src)
        .arg("-t")
        .arg(format!("{:.3}", (end - start).max(0.1)))
        .args(["-map", "0", "-c", "copy", "-avoid_negative_ts", "make_zero", "-movflags", "+faststart"]);
    if hevc {
        c.args(HVC1);
    }
    c.arg(out);
    run(c)
}

/// Étiquette MP4 du HEVC lue par le lecteur de Windows et par Apple (« hev1 » par défaut).
pub const HVC1: [&str; 2] = ["-tag:v", "hvc1"];

// ---------- Réencodage suivi (export, allègement) ----------

/// Priorité basse pour un travail de fond (allègement) : le jeu passe avant.
pub fn low_priority(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000 | 0x0000_4000); // CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS
    }
    cmd
}

/// Avancement lu sur `-progress pipe:1` : « out_time_us=… » (ou `out_time_ms`,
/// qui est aussi en microsecondes), en secondes.
pub fn parse_progress_line(line: &str) -> Option<f64> {
    let v = line.strip_prefix("out_time_us=").or_else(|| line.strip_prefix("out_time_ms="))?;
    let us: i64 = v.trim().parse().ok()?;
    (us >= 0).then_some(us as f64 / 1e6)
}

/// Lance `cmd` (qui doit contenir `-progress pipe:1 -nostats`) et suit son
/// avancement : `progress` reçoit des millièmes de `duration`. `stop` est
/// consulté toutes les 100 ms : s'il répond vrai, FFmpeg est tué et l'appel
/// renvoie `Err(STOPPED)`.
pub fn run_progress(
    mut cmd: Command,
    duration: f64,
    progress: &std::sync::atomic::AtomicU32,
    stop: &dyn Fn() -> bool,
) -> Result<(), String> {
    use std::io::BufRead;
    use std::sync::atomic::Ordering;
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("Impossible de lancer FFmpeg : {e}"))?;
    bind_to_app_lifetime(&child);
    let stderr = child.stderr.take();
    let log = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut e) = stderr {
            let _ = e.read_to_end(&mut bytes);
        }
        bytes
    });
    let shared = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let reader = child.stdout.take().map(|out| {
        let shared = shared.clone();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                if let Some(t) = parse_progress_line(&line) {
                    let f = if duration > 0.0 { (t / duration).clamp(0.0, 1.0) } else { 0.0 };
                    shared.store((f * 1000.0) as u32, Ordering::Relaxed);
                }
            }
        })
    });
    let status = loop {
        progress.store(shared.load(Ordering::Relaxed), Ordering::Relaxed);
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if stop() => {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(r) = reader {
                    let _ = r.join();
                }
                let _ = log.join();
                return Err(STOPPED.into());
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
            Err(e) => return Err(e.to_string()),
        }
    };
    if let Some(r) = reader {
        let _ = r.join();
    }
    let log = log.join().unwrap_or_default();
    if status.success() {
        progress.store(1000, Ordering::Relaxed);
        Ok(())
    } else {
        Err(tail(&log, 4))
    }
}

/// Erreur renvoyée par `run_progress` après une annulation.
pub const STOPPED: &str = "Annulé";

#[cfg(test)]
mod tests {
    use super::*;

    fn v(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn pick_h264() {
        let h = v(&["h264_nvenc", "h264_amf"]);
        assert_eq!(pick_encoder("auto", "h264", &h, &[]), "h264_nvenc");
        assert_eq!(pick_encoder("", "h264", &[], &[]), "libx264");
        assert_eq!(pick_encoder("h264_amf", "h264", &h, &[]), "h264_amf");
        // Ancienne valeur HEVC : retour à la carte en H.264.
        assert_eq!(pick_encoder("hevc_amf", "h264", &h, &[]), "h264_amf");
    }

    #[test]
    fn pick_hevc() {
        let h = v(&["h264_nvenc", "h264_amf"]);
        let x = v(&["hevc_amf"]);
        // Auto : même carte si possible, sinon le meilleur HEVC.
        assert_eq!(pick_encoder("auto", "hevc", &h, &v(&["hevc_nvenc", "hevc_amf"])), "hevc_nvenc");
        assert_eq!(pick_encoder("auto", "hevc", &h, &x), "hevc_amf");
        // Carte imposée : la même en HEVC, sinon H.264.
        assert_eq!(pick_encoder("h264_amf", "hevc", &h, &x), "hevc_amf");
        assert_eq!(pick_encoder("h264_nvenc", "hevc", &h, &x), "h264_nvenc");
        assert_eq!(pick_encoder("libx264", "hevc", &h, &x), "libx264");
        // Aucun HEVC : H.264.
        assert_eq!(pick_encoder("auto", "hevc", &h, &[]), "h264_nvenc");
    }

    #[test]
    fn pick_record_auto() {
        assert_eq!(pick_encoder(RECORD_ENCODER, RECORD_CODEC, &v(&["h264_nvenc"]), &v(&["hevc_nvenc"])), "hevc_nvenc");
        assert_eq!(pick_encoder(RECORD_ENCODER, RECORD_CODEC, &v(&["h264_amf"]), &[]), "h264_amf");
    }

    #[test]
    fn progress_lines() {
        assert_eq!(parse_progress_line("out_time_us=1500000"), Some(1.5));
        assert_eq!(parse_progress_line("out_time_ms=2000000"), Some(2.0));
        assert_eq!(parse_progress_line("out_time_us=N/A"), None);
        assert_eq!(parse_progress_line("out_time_us=-5"), None);
        assert_eq!(parse_progress_line("frame=12"), None);
    }

    #[test]
    fn families() {
        assert!(is_hevc("hevc_nvenc") && is_hevc("libx265") && !is_hevc("h264_nvenc"));
        assert_eq!(pix_fmt("hevc_qsv"), "nv12");
        assert!(gpu_direct(true, "hevc_nvenc") && !gpu_direct(false, "hevc_nvenc") && !gpu_direct(true, "hevc_amf"));
    }
}
