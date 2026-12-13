//! The crate's one `flock` guard, unlocked explicitly on drop (#1032
//! flock-guards-unlock-on-drop).
//!
//! A `flock` belongs to the open file description, and a child process forked by any thread
//! shares every descriptor until its exec closes them. This crate forks constantly — the Slack
//! command-line client, warm spares, from several threads — so a holder that releases only by
//! closing its descriptor keeps the lock held for as long as such a child sits between fork and
//! exec, and a caller that tries the lock without waiting right after the release finds it busy
//! for a lock nobody holds. Unlocking releases it for every copy of the descriptor at once.
//!
//! The guard is local because this crate has no shared dependency to take one from, and it keeps
//! no registry of held locks: no site re-enters a lock it holds, so a second description opened
//! by the same thread still contends, as a plain file's lock does.

use std::fs::File;
use std::io;
use std::ops::{Deref, DerefMut};
use std::os::fd::AsRawFd;

/// A file this process holds an exclusive `flock` on, unlocked explicitly when dropped.
///
/// The constructors take the file and lock it, so an unlocked guard cannot be built. Each is one
/// `flock` call, with no retry: on failure the untouched operating-system error is returned —
/// its kind included, which the rejection journal branches on — and the file closes.
#[derive(Debug)]
pub(crate) struct HeldLock {
    file: File,
}

impl HeldLock {
    /// Take an exclusive lock on `file`, waiting for it.
    pub(crate) fn lock_exclusive(file: File) -> io::Result<Self> {
        Self::lock(file, libc::LOCK_EX)
    }

    /// Take an exclusive lock on `file` without waiting.
    pub(crate) fn try_lock_exclusive(file: File) -> io::Result<Self> {
        Self::lock(file, libc::LOCK_EX | libc::LOCK_NB)
    }

    fn lock(file: File, operation: i32) -> io::Result<Self> {
        flock(&file, operation)?;
        Ok(Self { file })
    }
}

impl Deref for HeldLock {
    type Target = File;

    fn deref(&self) -> &File {
        &self.file
    }
}

impl DerefMut for HeldLock {
    fn deref_mut(&mut self) -> &mut File {
        &mut self.file
    }
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        let _ = flock(&self.file, libc::LOCK_UN);
    }
}

#[allow(unsafe_code)]
fn flock(file: &File, operation: i32) -> io::Result<()> {
    // SAFETY: `flock` takes a descriptor `file` owns for the call and flags; it reads no memory.
    if unsafe { libc::flock(file.as_raw_fd(), operation) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, OpenOptions};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    fn scratch() -> PathBuf {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let directory = std::env::temp_dir().join(format!(
            "agentctl-slack-held-lock-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        directory.join("held.lock")
    }

    fn open(path: &Path) -> File {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .unwrap()
    }

    fn busy(path: &Path) {
        let Err(error) = HeldLock::try_lock_exclusive(open(path)) else {
            panic!("a held lock must refuse a fresh description");
        };
        // The rejection journal branches on this kind, so it must survive untouched.
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn a_dropped_try_lock_is_free_while_a_forked_copy_of_its_descriptor_lives() {
        let path = scratch();
        let file = open(&path);
        // A child forked by another thread holds a copy of the descriptor until its exec.
        let forked = file.try_clone().unwrap();
        let guard = HeldLock::try_lock_exclusive(file).unwrap();
        busy(&path);
        drop(guard);
        // Close alone would still read busy here, because the copy lives.
        let successor = HeldLock::try_lock_exclusive(open(&path))
            .expect("the lock is free once its holder is dropped");
        drop((successor, forked));
        fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn a_dropped_blocking_lock_is_free_while_a_forked_copy_of_its_descriptor_lives() {
        let path = scratch();
        let file = open(&path);
        let forked = file.try_clone().unwrap();
        let guard = HeldLock::lock_exclusive(file).unwrap();
        busy(&path);
        drop(guard);
        let successor = HeldLock::try_lock_exclusive(open(&path))
            .expect("the lock is free once its holder is dropped");
        drop((successor, forked));
        fs::remove_dir_all(path.parent().unwrap()).ok();
    }
}
