use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const LEGACY_DIR: &str = "CaptureLite";

/// Migre `parent/CaptureLite` vers `parent/<APP_ID>` au premier lancement.
/// Si le renommage échoue, continue d'utiliser l'ancien dossier.
pub(crate) fn migrate_dir(parent: &Path) -> PathBuf {
    let old = parent.join(LEGACY_DIR);
    let new = parent.join(crate::util::APP_ID);
    if !new.exists() && old.exists() && std::fs::rename(&old, &new).is_err() {
        return old;
    }
    new
}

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
    /// Modèles audio locaux extraits à la demande (RNNoise).
    pub models: PathBuf,
}

static PATHS: OnceLock<Paths> = OnceLock::new();

pub fn get() -> &'static Paths {
    PATHS.get_or_init(|| {
        // CAPTURE_LITE_DATA : dossier de données séparé (2e instance pour les tests).
        let (data, local) = match std::env::var_os("CAPTURE_LITE_DATA") {
            Some(d) => (PathBuf::from(&d).join("roaming"), PathBuf::from(d).join("local")),
            None => (
                migrate_dir(&dirs::data_dir().unwrap_or_else(|| PathBuf::from("."))),
                migrate_dir(&dirs::data_local_dir().unwrap_or_else(|| PathBuf::from("."))),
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
            models: local.join("models"),
        };
        for d in [&data, &p.thumbs, &p.segments, &p.jobs] {
            let _ = std::fs::create_dir_all(d);
        }
        p
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lookout-migrate-{tag}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn migrates_legacy_folder_when_new_is_absent() {
        let root = temp_root("move");
        let old = root.join(LEGACY_DIR);
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("db.sqlite3"), b"data").unwrap();

        let chosen = migrate_dir(&root);
        assert_eq!(chosen, root.join(crate::util::APP_ID));
        assert!(!old.exists());
        assert_eq!(std::fs::read(chosen.join("db.sqlite3")).unwrap(), b"data");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn keeps_new_folder_when_both_or_neither_exist() {
        let root = temp_root("fresh");
        assert_eq!(migrate_dir(&root), root.join(crate::util::APP_ID));

        let old = root.join(LEGACY_DIR);
        let new = root.join(crate::util::APP_ID);
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(old.join("old.txt"), b"old").unwrap();
        std::fs::write(new.join("new.txt"), b"new").unwrap();

        let chosen = migrate_dir(&root);
        assert_eq!(chosen, new);
        assert!(old.join("old.txt").exists());
        assert!(new.join("new.txt").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn falls_back_to_legacy_folder_when_rename_fails() {
        let root = temp_root("locked");
        let old = root.join(LEGACY_DIR);
        std::fs::create_dir_all(&old).unwrap();
        let lock_file = std::fs::File::create(old.join("lock")).unwrap();

        let chosen = migrate_dir(&root);
        assert_eq!(chosen, old);
        assert!(old.exists());
        assert!(!root.join(crate::util::APP_ID).exists());

        drop(lock_file);
        let _ = std::fs::remove_dir_all(&root);
    }
}
