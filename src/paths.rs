use std::path::PathBuf;
use std::sync::OnceLock;

pub struct Paths {
    pub db: PathBuf,
    pub thumbs: PathBuf,
    /// Segments du replay buffer (même volume que `jobs` pour les liens physiques).
    pub segments: PathBuf,
    pub jobs: PathBuf,
    /// Journal de FFmpeg pendant la capture (diagnostic).
    pub capture_log: PathBuf,
}

static PATHS: OnceLock<Paths> = OnceLock::new();

pub fn get() -> &'static Paths {
    PATHS.get_or_init(|| {
        let data = dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("CaptureLite");
        let local = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(".")).join("CaptureLite");
        let p = Paths {
            db: data.join("db.sqlite3"),
            thumbs: data.join("thumbnails"),
            segments: local.join("segments"),
            jobs: local.join("jobs"),
            capture_log: local.join("capture.log"),
        };
        for d in [&data, &p.thumbs, &p.segments, &p.jobs] {
            let _ = std::fs::create_dir_all(d);
        }
        p
    })
}
