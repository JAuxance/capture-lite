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
    /// Clé privée de l'identité réseau (mode Coach).
    pub identity: PathBuf,
    /// Miniatures des joueurs suivis en tant que coach (cache, vidé à la déconnexion).
    pub remote_cache: PathBuf,
}

static PATHS: OnceLock<Paths> = OnceLock::new();

pub fn get() -> &'static Paths {
    PATHS.get_or_init(|| {
        // CAPTURE_LITE_DATA : dossier de données séparé (2e instance pour les tests).
        let (data, local) = match std::env::var_os("CAPTURE_LITE_DATA") {
            Some(d) => (PathBuf::from(&d).join("roaming"), PathBuf::from(d).join("local")),
            None => (
                dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("CaptureLite"),
                dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(".")).join("CaptureLite"),
            ),
        };
        let p = Paths {
            db: data.join("db.sqlite3"),
            thumbs: data.join("thumbnails"),
            segments: local.join("segments"),
            jobs: local.join("jobs"),
            capture_log: local.join("capture.log"),
            identity: data.join("identity.key"),
            remote_cache: local.join("remote"),
        };
        for d in [&data, &p.thumbs, &p.segments, &p.jobs] {
            let _ = std::fs::create_dir_all(d);
        }
        p
    })
}
