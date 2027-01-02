//! Tells whether the store that started a run is still open.
//!
//! A store that starts runs holds a lock on a small file beside the database.
//! The operating system drops that lock when the process ends, however it ends,
//! so a run whose file is missing or unlocked was abandoned.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::PathBuf;

/// Held for as long as a store may have runs in progress.
pub(crate) struct RunOwner {
    id: String,
    path: PathBuf,
    /// Keeps the lock.
    _file: File,
}

impl RunOwner {
    pub(crate) fn claim(db_path: &str) -> io::Result<Self> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let path = lock_path(db_path, &id);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        if let Err(error) = file.try_lock() {
            let _ = std::fs::remove_file(&path);
            return Err(error.into());
        }
        Ok(Self {
            id,
            path,
            _file: file,
        })
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }
}

impl Drop for RunOwner {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Whether the store with this ID still has the database at `db_path` open.
/// Cleans up after one that has not.
pub(crate) fn is_alive(db_path: &str, id: &str) -> bool {
    let path = lock_path(db_path, id);
    let file = match OpenOptions::new().read(true).write(true).open(&path) {
        Ok(file) => file,
        Err(error) => return error.kind() != io::ErrorKind::NotFound,
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = std::fs::remove_file(&path);
            false
        }
        // When in doubt, leave the run alone.
        Err(TryLockError::WouldBlock | TryLockError::Error(_)) => true,
    }
}

fn lock_path(db_path: &str, id: &str) -> PathBuf {
    PathBuf::from(format!("{db_path}-runs-{id}"))
}
