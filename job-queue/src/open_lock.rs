//! Tells whether anyone else has the same queue database open.
//!
//! Every open queue holds a lock on a small file beside the database. The
//! operating system drops that lock when the process ends, however it ends, so
//! "nobody else holds it" means that every job still marked `processing` was
//! left behind by a program that is gone.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

/// Held for as long as a queue is open.
pub(crate) struct OpenLock {
    file: File,
    alone: bool,
}

impl OpenLock {
    /// Open the lock file of the database at `db_path`.
    ///
    /// While [`is_alone`](Self::is_alone) is true, other openers wait in
    /// [`share`](Self::share) until this one has called it too.
    pub(crate) fn open(db_path: &Path) -> io::Result<Self> {
        let mut path = db_path.as_os_str().to_owned();
        path.push("-open");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        let alone = match file.try_lock() {
            Ok(()) => true,
            Err(TryLockError::WouldBlock) => false,
            Err(TryLockError::Error(error)) => return Err(error),
        };
        Ok(Self { file, alone })
    }

    /// Whether nobody else had the queue open when this lock was taken.
    pub(crate) fn is_alone(&self) -> bool {
        self.alone
    }

    /// Let others open the queue, and keep showing them that it is in use.
    pub(crate) fn share(&mut self) -> io::Result<()> {
        if self.alone {
            self.file.unlock()?;
            self.alone = false;
        }
        self.file.lock_shared()
    }
}
