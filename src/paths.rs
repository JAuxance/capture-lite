//! Where the app keeps its files: the database and thumbnails in the roaming
//! profile, caches and temporary work in the local one.
//!
//! Also handles the one-time migration of the data folders from the app's
//! former name ("CaptureLite") to the current one.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Folder name used before the app was renamed (data: must not change).
const LEGACY_DIR: &str = "CaptureLite";

/// Migrates `parent/CaptureLite` to `parent/<APP_ID>` on the first launch.
/// If the rename fails, keeps using the old folder.
pub(crate) fn migrate_dir(parent: &Path) -> PathBuf {
    let old = parent.join(LEGACY_DIR);
    let new = parent.join(crate::util::APP_ID);
    // Never merge: when the new folder already exists it wins and the old
    // one is left untouched. A failed rename (file locked by another
    // process) must not lose the user's library, hence the fallback.
    if !new.exists() && old.exists() && std::fs::rename(&old, &new).is_err() {
        return old;
    }
    new
}

/// Every file and folder location used by the app.
pub struct Paths {
    /// SQLite database (videos, settings, notes…).
    pub db: PathBuf,
    /// Thumbnails of the library videos.
    pub thumbs: PathBuf,
    /// Replay buffer segments (same volume as `jobs` so hard links work).
    pub segments: PathBuf,
    /// Working folder for FFmpeg jobs (see `segments` for the volume constraint).
    pub jobs: PathBuf,
    /// FFmpeg log during capture (diagnostics).
    pub capture_log: PathBuf,
    /// Private key of the network identity (Coach mode).
    pub identity: PathBuf,
    /// Thumbnails of the players followed as a coach (cache, emptied on disconnect).
    pub remote_cache: PathBuf,
    /// Local audio models extracted on demand (RNNoise).
    pub models: PathBuf,
}

/// Computed once: the paths cannot change during a session.
static PATHS: OnceLock<Paths> = OnceLock::new();

/// Returns the app paths, creating the essential folders on the first call.
pub fn get() -> &'static Paths {
    PATHS.get_or_init(|| {
        // CAPTURE_LITE_DATA: separate data folder (2nd instance for testing).
        // No migration there: it is never a real user profile.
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
        // The other folders are created by the code that first needs them.
        for d in [&data, &p.thumbs, &p.segments, &p.jobs] {
            let _ = std::fs::create_dir_all(d);
        }
        p
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fresh, uniquely named folder under the system temp directory.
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
        // An open file inside the folder makes Windows refuse the rename.
        let lock_file = std::fs::File::create(old.join("lock")).unwrap();

        let chosen = migrate_dir(&root);
        assert_eq!(chosen, old);
        assert!(old.exists());
        assert!(!root.join(crate::util::APP_ID).exists());

        drop(lock_file);
        let _ = std::fs::remove_dir_all(&root);
    }
}
