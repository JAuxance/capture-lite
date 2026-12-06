//! Allègement des vieilles parties : réencode en arrière-plan les vidéos de
//! plus de N jours (AV1 ou HEVC, ≈ 40 % du débit, 1080p au plus, son copié).
//! La durée est identique, donc la timeline, les événements, annotations et
//! notes restent valides. Jamais pendant une partie ou un enregistrement, une
//! vidéo à la fois, FFmpeg en priorité basse.
//!
//! Remplacement sûr : encodage dans `<nom>.slim.part`, vérification de la
//! durée, puis échange des fichiers suivi dans la table `slim_job` pour pouvoir
//! finir ou annuler l'échange après une coupure.

use crate::db::{Db, VideoRow};
use crate::recorder::{AppEvent, Shared};
use crate::{ffmpeg, paths, util};
use rusqlite::params;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;

/// Débit visé, en part du débit vidéo d'origine.
const RATIO: f64 = 0.40;
/// Écart de durée toléré entre l'original et la version allégée.
const MAX_DRIFT: f64 = 1.0;
/// Ne pas descendre sous ce débit (les vidéos déjà légères sont ignorées).
const MIN_KBPS: u32 = 1200;
/// AV1 si un encodeur matériel existe : le FFmpeg fourni le décode (libaom),
/// environ 3 × plus vite que le temps réel en 1080p60 sur un 12 threads, mais
/// deux fois plus lentement que HEVC. HEVC par défaut : lecture plus légère
/// (le lecteur décode par le processeur, y compris chez le coach).
const PREFER_AV1: bool = false;
const PART_EXT: &str = "slim.part";
const OLD_EXT: &str = "slim-old";

/// État affiché dans les réglages.
#[derive(Clone, Default)]
pub struct Status {
    pub done: u32,
    pub saved: i64,
    /// Vidéo en cours et avancement (millièmes).
    pub current: Option<(String, u32)>,
    /// Aucun encodeur adapté sur ce PC.
    pub no_encoder: bool,
}

static STATUS: Mutex<Option<Status>> = Mutex::new(None);
static RUNNING: AtomicBool = AtomicBool::new(false);
static RECOVERED: AtomicBool = AtomicBool::new(false);

pub fn status() -> Status {
    STATUS.lock().unwrap().clone().unwrap_or_default()
}

fn set_status(f: impl FnOnce(&mut Status)) {
    let mut s = STATUS.lock().unwrap();
    f(s.get_or_insert_with(Status::default));
}

// ---------- Base : table propre au module ----------

impl Db {
    fn slim_init(&self) -> rusqlite::Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS slim_job (
                uuid TEXT PRIMARY KEY,
                state TEXT NOT NULL,
                tmp TEXT NOT NULL DEFAULT '',
                orig TEXT NOT NULL DEFAULT '',
                before INTEGER NOT NULL DEFAULT 0,
                after INTEGER NOT NULL DEFAULT 0,
                ms REAL NOT NULL DEFAULT 0
            )",
        )
    }

    fn slim_mark(&self, uuid: &str, state: &str, tmp: &str, orig: &str, before: i64, after: i64) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO slim_job (uuid, state, tmp, orig, before, after, ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![uuid, state, tmp, orig, before, after, util::now_ms()],
        )?;
        Ok(())
    }

    fn slim_unmark(&self, uuid: &str) {
        let _ = self.conn.execute("DELETE FROM slim_job WHERE uuid = ?1", params![uuid]);
    }

    /// Vidéos déjà traitées ou à ignorer (tous états).
    fn slim_known(&self) -> std::collections::HashSet<String> {
        let Ok(mut st) = self.conn.prepare("SELECT uuid FROM slim_job") else { return Default::default() };
        st.query_map([], |r| r.get::<_, String>(0)).map(|r| r.flatten().collect()).unwrap_or_default()
    }

    /// Travaux interrompus : (uuid, état, tmp, orig, after).
    fn slim_pending(&self) -> Vec<(String, String, String, String, i64)> {
        let Ok(mut st) = self.conn.prepare("SELECT uuid, state, tmp, orig, after FROM slim_job WHERE state IN ('encoding', 'swap')") else {
            return Vec::new();
        };
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .map(|r| r.flatten().collect())
            .unwrap_or_default()
    }

    fn slim_totals(&self) -> (u32, i64) {
        self.conn
            .query_row("SELECT COUNT(*), COALESCE(SUM(before - after), 0) FROM slim_job WHERE state = 'done'", [], |r| {
                Ok((r.get::<_, u32>(0)?, r.get::<_, i64>(1)?))
            })
            .unwrap_or((0, 0))
    }
}

// ---------- Règles pures ----------

/// Débit vidéo (kb/s) d'origine estimé d'après la taille du fichier.
pub fn source_kbps(size: i64, duration: f64, has_audio: bool) -> u32 {
    if duration <= 0.0 || size <= 0 {
        return 0;
    }
    let total = size as f64 * 8.0 / duration / 1000.0;
    (total - if has_audio { 192.0 } else { 0.0 }).max(0.0) as u32
}

/// Débit visé, ou None si la vidéo est déjà assez légère.
pub fn target_kbps(source_kbps: u32) -> Option<u32> {
    let t = ((source_kbps as f64 * RATIO / 100.0).round() * 100.0) as u32;
    (t >= MIN_KBPS).then_some(t)
}

/// Encodeur d'allègement : HEVC matériel (AV1 matériel d'abord si `PREFER_AV1`), sinon x265.
pub fn pick(av1: &[String], hevc: &[String], x265: bool) -> Option<String> {
    if PREFER_AV1 {
        if let Some(e) = av1.first() {
            return Some(e.clone());
        }
    }
    hevc.first().cloned().or_else(|| x265.then(|| "libx265".to_string()))
}

/// Candidates : locales, non favorites, non recyclées, pas encore traitées,
/// plus vieilles que `days` jours. Les plus anciennes d'abord.
pub fn candidates<'a>(rows: &'a [VideoRow], known: &std::collections::HashSet<String>, slim: &std::collections::HashSet<String>, days: u32, now_ms: f64) -> Vec<&'a VideoRow> {
    if days == 0 {
        return Vec::new();
    }
    let limit = now_ms - days as f64 * 86_400_000.0;
    let mut v: Vec<&VideoRow> = rows
        .iter()
        .filter(|v| !v.favorite && !v.recycled() && v.created_ms < limit && v.duration > 0.0)
        .filter(|v| !known.contains(&v.uuid) && !slim.contains(&v.uuid))
        .collect();
    v.sort_by(|a, b| a.created_ms.total_cmp(&b.created_ms));
    v
}

fn with_ext(p: &Path, ext: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".");
    s.push(ext);
    PathBuf::from(s)
}

// ---------- Tâche de fond ----------

fn busy(sh: &Shared) -> bool {
    let r = sh.lock().unwrap();
    r.recording.is_some() || r.current_game.is_some() || crate::window::quitting()
}

/// Lance une passe d'allègement si aucune n'est en cours.
pub fn spawn(sh: &Shared) {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let sh = sh.clone();
    std::thread::spawn(move || {
        pass(&sh);
        set_status(|s| s.current = None);
        RUNNING.store(false, Ordering::SeqCst);
    });
}

fn pass(sh: &Shared) {
    let Ok(db) = Db::open(&paths::get().db) else { return };
    if db.slim_init().is_err() {
        return;
    }
    if !RECOVERED.swap(true, Ordering::SeqCst) {
        let out_dir = sh.lock().unwrap().settings.output_dir.clone();
        recover(&db, &out_dir);
    }
    let (done, saved) = db.slim_totals();
    set_status(|s| {
        s.done = done;
        s.saved = saved;
    });
    let Some(job) = sh.lock().unwrap().job_ctx() else { return };
    let days = job.settings.slim_after_days;
    if days == 0 || busy(sh) {
        return;
    }
    let rows = db.list();
    let todo: Vec<VideoRow> = candidates(&rows, &db.slim_known(), &db.slim_videos(), days, util::now_ms()).into_iter().cloned().collect();
    if todo.is_empty() {
        return;
    }
    let ff = job.ffmpeg.clone();
    let x265 = ffmpeg::detect_av1(&ff).is_empty() && ffmpeg::detect_hevc(&ff).is_empty() && ffmpeg::has_x265(&ff);
    let Some(enc) = pick(ffmpeg::detect_av1(&ff), ffmpeg::detect_hevc(&ff), x265) else {
        set_status(|s| s.no_encoder = true);
        return;
    };
    let mut changed = false;
    for v in todo {
        if busy(sh) {
            break;
        }
        match slim_one(sh, &db, &ff, &enc, &v) {
            Ok(true) => changed = true,
            Ok(false) => {}
            Err(e) if e == ffmpeg::STOPPED => break,
            Err(e) => {
                // Échec durable (fichier illisible…) : on ne réessaie pas en boucle.
                let _ = db.slim_mark(&v.uuid, "failed", "", "", v.size, v.size);
                log(&format!("allègement de « {} » impossible : {e}", v.path));
            }
        }
    }
    if changed {
        let (done, saved) = db.slim_totals();
        set_status(|s| {
            s.done = done;
            s.saved = saved;
        });
        job.send(AppEvent::LibraryChanged);
    }
}

fn log(msg: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&paths::get().capture_log) {
        let _ = writeln!(f, "{} [Allègement] {msg}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
    }
}

/// Ok(true) : vidéo allégée ; Ok(false) : ignorée (déjà légère, fichier occupé).
fn slim_one(sh: &Shared, db: &Db, ff: &Path, enc: &str, v: &VideoRow) -> Result<bool, String> {
    let src = PathBuf::from(&v.path);
    if !src.is_file() {
        return Ok(false);
    }
    let info = ffmpeg::probe(ff, &src).ok_or("vidéo illisible")?;
    let size = std::fs::metadata(&src).map(|m| m.len() as i64).unwrap_or(v.size);
    let Some(kbps) = target_kbps(source_kbps(size, info.duration, info.has_audio)) else {
        db.slim_mark(&v.uuid, "skip", "", "", size, size).map_err(|e| e.to_string())?;
        return Ok(false);
    };
    let tmp = with_ext(&src, PART_EXT);
    let tmp_s = tmp.to_string_lossy().into_owned();
    db.slim_mark(&v.uuid, "encoding", &tmp_s, &v.path, size, 0).map_err(|e| e.to_string())?;
    set_status(|s| s.current = Some((v.display_name(), 0)));

    let fps = if info.fps > 0.0 { info.fps.round() as u32 } else { 30 };
    let cmd = slim_cmd(ff, &src, &tmp, enc, kbps, fps);
    let progress = AtomicU32::new(0);
    let name = v.display_name();
    let stop = || {
        set_status(|s| s.current = Some((name.clone(), progress.load(Ordering::Relaxed))));
        busy(sh)
    };
    if let Err(e) = ffmpeg::run_progress(cmd, info.duration, &progress, &stop) {
        let _ = std::fs::remove_file(&tmp);
        db.slim_unmark(&v.uuid);
        return Err(e);
    }
    verify_and_swap(db, ff, v, &src, &tmp, info.duration, size, enc)
}

/// Commande de réencodage (priorité basse, avancement sur la sortie standard).
fn slim_cmd(ff: &Path, src: &Path, tmp: &Path, enc: &str, kbps: u32, fps: u32) -> std::process::Command {
    let mut cmd = ffmpeg::command(ff);
    ffmpeg::low_priority(&mut cmd);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-nostats", "-progress", "pipe:1", "-i"])
        .arg(src)
        .args(["-map", "0:v:0", "-map", "0:a?", "-vf"])
        .arg(format!("scale=-2:'min(1080,ih)':flags=bicubic,format={}", ffmpeg::pix_fmt(enc)))
        .args(["-c:v", enc])
        .args(slim_opts(enc))
        .arg("-b:v")
        .arg(format!("{kbps}k"))
        .arg("-maxrate")
        .arg(format!("{}k", kbps * 3 / 2))
        .arg("-bufsize")
        .arg(format!("{}k", kbps * 2))
        .arg("-g")
        .arg((fps * 2).to_string())
        .args(["-c:a", "copy", "-sn", "-dn"]);
    if ffmpeg::is_hevc(enc) {
        cmd.args(ffmpeg::HVC1);
    }
    cmd.args(["-movflags", "+faststart", "-f", "mp4"]).arg(tmp);
    cmd
}

/// Durée identique (écart < 1 s) et fichier plus petit.
fn verified(ff: &Path, tmp: &Path, duration: f64, size: i64) -> Result<i64, String> {
    let new = ffmpeg::probe(ff, tmp);
    let new_size = std::fs::metadata(tmp).map(|m| m.len() as i64).unwrap_or(0);
    let ok = new.as_ref().is_some_and(|n| (n.duration - duration).abs() < MAX_DRIFT) && new_size > 0 && new_size < size;
    if ok {
        Ok(new_size)
    } else {
        Err(format!(
            "vérification échouée (durée {:.2} s au lieu de {:.2} s, {new_size} octets)",
            new.map(|n| n.duration).unwrap_or(0.0),
            duration
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn verify_and_swap(db: &Db, ff: &Path, v: &VideoRow, src: &Path, tmp: &Path, duration: f64, size: i64, enc: &str) -> Result<bool, String> {
    let tmp_s = tmp.to_string_lossy().into_owned();
    let new_size = match verified(ff, tmp, duration, size) {
        Ok(n) => n,
        Err(e) => {
            let _ = std::fs::remove_file(tmp);
            db.slim_unmark(&v.uuid);
            return Err(e);
        }
    };

    // Échange : original → .slim-old, .slim.part → original, base, suppression.
    db.slim_mark(&v.uuid, "swap", &tmp_s, &v.path, size, new_size).map_err(|e| e.to_string())?;
    let old = with_ext(src, OLD_EXT);
    if std::fs::rename(src, &old).is_err() {
        // Vidéo ouverte (lecteur, coach) : on réessaiera plus tard.
        let _ = std::fs::remove_file(tmp);
        db.slim_unmark(&v.uuid);
        return Ok(false);
    }
    if let Err(e) = std::fs::rename(tmp, src) {
        let _ = std::fs::rename(&old, src);
        let _ = std::fs::remove_file(tmp);
        db.slim_unmark(&v.uuid);
        return Err(e.to_string());
    }
    finish_swap(db, &v.uuid, &v.path, &old, new_size)?;
    log(&format!("« {} » allégée en {enc} : {} → {}", v.path, util::fmt_size(size), util::fmt_size(new_size)));
    Ok(true)
}

fn finish_swap(db: &Db, uuid: &str, path: &str, old: &Path, new_size: i64) -> Result<(), String> {
    if db.set_slim(uuid, path, new_size).map_err(|e| e.to_string())? == 0 {
        // Vidéo supprimée pendant l'encodage (le fichier, ouvert par FFmpeg,
        // n'avait pas pu l'être) : on ne laisse aucune copie derrière.
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(old);
        db.slim_unmark(uuid);
        return Err("vidéo supprimée pendant l'allègement".into());
    }
    let _ = db.conn.execute("UPDATE slim_job SET state = 'done', tmp = '' WHERE uuid = ?1", params![uuid]);
    let _ = std::fs::remove_file(old);
    Ok(())
}

fn slim_opts(enc: &str) -> Vec<&'static str> {
    match enc {
        "av1_nvenc" | "hevc_nvenc" => vec!["-preset", "p5", "-tune", "hq", "-rc", "vbr"],
        "av1_amf" | "hevc_amf" => vec!["-quality", "quality", "-rc", "vbr_peak"],
        "av1_qsv" | "hevc_qsv" => vec!["-preset", "slower"],
        _ => ffmpeg::encoder_opts(enc),
    }
}

/// Après une coupure : supprime les `.slim.part` et termine ou annule les échanges.
fn recover(db: &Db, out_dir: &Path) {
    for (uuid, state, tmp, orig, after) in db.slim_pending() {
        let src = PathBuf::from(&orig);
        let old = with_ext(&src, OLD_EXT);
        match state.as_str() {
            "swap" if old.is_file() && src.is_file() => {
                // Échange fait, base pas encore à jour.
                let _ = finish_swap(db, &uuid, &orig, &old, after);
            }
            "swap" if old.is_file() => {
                let _ = std::fs::rename(&old, &src);
                let _ = std::fs::remove_file(&tmp);
                db.slim_unmark(&uuid);
            }
            _ => {
                if !tmp.is_empty() {
                    let _ = std::fs::remove_file(&tmp);
                }
                db.slim_unmark(&uuid);
            }
        }
    }
    // Restes éventuels hors base, dans le dossier des vidéos.
    for e in std::fs::read_dir(out_dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.to_string_lossy().ends_with(&format!(".{PART_EXT}")) {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(uuid: &str, days_old: f64, favorite: bool, recycled: bool) -> VideoRow {
        VideoRow {
            uuid: uuid.into(),
            kind: "recording".into(),
            created_ms: 100.0 * 86_400_000.0 - days_old * 86_400_000.0,
            duration: 60.0,
            path: format!("C:\\v\\{uuid}.mp4"),
            size: 100_000_000,
            name: None,
            game: None,
            favorite,
            recycled_ms: recycled.then_some(1.0),
            start_ms: None,
        }
    }

    #[test]
    fn choose_videos() {
        let rows = vec![row("a", 40.0, false, false), row("b", 10.0, false, false), row("c", 50.0, true, false), row("d", 60.0, false, true), row("e", 45.0, false, false), row("f", 70.0, false, false)];
        let now = 100.0 * 86_400_000.0;
        let known: std::collections::HashSet<String> = ["e".to_string()].into();
        let slim: std::collections::HashSet<String> = ["f".to_string()].into();
        let c: Vec<&str> = candidates(&rows, &known, &slim, 30, now).iter().map(|v| v.uuid.as_str()).collect();
        assert_eq!(c, vec!["a"]);
        assert!(candidates(&rows, &known, &slim, 0, now).is_empty());
        let c: Vec<&str> = candidates(&rows, &Default::default(), &Default::default(), 7, now).iter().map(|v| v.uuid.as_str()).collect();
        assert_eq!(c, vec!["f", "e", "a", "b"]); // plus anciennes d'abord
    }

    #[test]
    fn bitrate() {
        // 10 s, 23,5 Mo avec audio : ≈ 18 600 kb/s de vidéo.
        let k = source_kbps(23_488_017, 10.03, true);
        assert!((18_500..18_700).contains(&k), "{k}");
        assert_eq!(target_kbps(k), Some(7_400));
        assert_eq!(target_kbps(2_000), None); // déjà légère
        assert_eq!(source_kbps(0, 10.0, true), 0);
    }

    #[test]
    fn encoder_order() {
        let s = |l: &[&str]| l.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let first = if PREFER_AV1 { "av1_nvenc" } else { "hevc_nvenc" };
        assert_eq!(pick(&s(&["av1_nvenc"]), &s(&["hevc_nvenc"]), true).as_deref(), Some(first));
        assert_eq!(pick(&[], &s(&["hevc_amf"]), true).as_deref(), Some("hevc_amf"));
        assert_eq!(pick(&[], &[], true).as_deref(), Some("libx265"));
        assert_eq!(pick(&[], &[], false), None);
    }

    /// Essai réel : CL_FFMPEG=chemin de ffmpeg.exe, CL_SRC=vidéo de test.
    #[test]
    #[ignore]
    fn real_slim() {
        let (Ok(ff), Ok(src)) = (std::env::var("CL_FFMPEG"), std::env::var("CL_SRC")) else { return };
        let (ff, src) = (PathBuf::from(ff), PathBuf::from(src));
        let info = ffmpeg::probe(&ff, &src).unwrap();
        let size = std::fs::metadata(&src).unwrap().len() as i64;
        for enc in ffmpeg::detect_av1(&ff).iter().chain(ffmpeg::detect_hevc(&ff)).cloned().chain(["libx265".to_string()]) {
            let tmp = with_ext(&src, &format!("{enc}.{PART_EXT}"));
            let kbps = target_kbps(source_kbps(size, info.duration, info.has_audio)).unwrap();
            let p = AtomicU32::new(0);
            let t = std::time::Instant::now();
            ffmpeg::run_progress(slim_cmd(&ff, &src, &tmp, &enc, kbps, 60), info.duration, &p, &|| false).unwrap();
            let new = verified(&ff, &tmp, info.duration, size).unwrap();
            let n = ffmpeg::probe(&ff, &tmp).unwrap();
            println!("{enc}: {kbps} kb/s, {size} -> {new} octets ({:.0} %), {:.2} s -> {:.2} s, {}p {}, {:.1} s", new as f64 * 100.0 / size as f64, info.duration, n.duration, n.height, n.codec, t.elapsed().as_secs_f64());
            assert_eq!(p.load(Ordering::Relaxed), 1000);
            let _ = std::fs::remove_file(&tmp);
        }
    }

    #[test]
    fn temp_names() {
        assert_eq!(with_ext(Path::new("C:\\v\\a b.mp4"), PART_EXT), PathBuf::from("C:\\v\\a b.mp4.slim.part"));
    }
}
