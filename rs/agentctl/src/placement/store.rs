//! The node's files, behind a small trait. The reaper reads and writes only through this, so a
//! test that rebuilds the store from its directory before every tick proves the state survived
//! serialization and shares nothing in memory with the coordinator.

use std::fs;
use std::path::PathBuf;

/// The incarnation lock file, under its own directory.
const LOCK: &str = "locks/incarnation.lock";

/// Files on the node, addressed by a path relative to the incarnation's contract directory.
pub(crate) trait NodeStore {
    /// The file's text, when it exists.
    fn read(&self, rel: &str) -> Option<String>;
    /// Write atomically.
    fn write(&mut self, rel: &str, content: &str) -> Result<(), String>;
    /// Create a file only if it does not exist yet; `Ok(false)` when it does.
    fn create_new(&mut self, rel: &str, content: &str) -> Result<bool, String>;
    /// Remove a file; a missing file is fine.
    fn remove(&mut self, rel: &str);
    /// File names directly under `dir`, sorted.
    fn list(&self, dir: &str) -> Vec<String>;
    /// Take the incarnation lock for `holder`; false while another holder has it. A real node
    /// uses an flock, which the kernel releases when its holder dies; the fake models that with
    /// [`NodeStore::release_dead`].
    fn try_lock(&mut self, holder: &str) -> bool;
    /// Release the lock when `holder` holds it.
    fn unlock(&mut self, holder: &str);
    /// Release the lock whoever held it, as the kernel does when a holder dies.
    fn release_dead(&mut self);
}

/// A store rooted at a real directory. The fake node uses one under a test root.
#[derive(Clone, Debug)]
pub(crate) struct FsStore {
    root: PathBuf,
}

impl FsStore {
    /// A store over `root`, which need not exist yet.
    pub(crate) fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }
}

impl NodeStore for FsStore {
    fn read(&self, rel: &str) -> Option<String> {
        fs::read_to_string(self.path(rel)).ok()
    }

    fn write(&mut self, rel: &str, content: &str) -> Result<(), String> {
        let path = self.path(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let temp = path.with_extension("tmp");
        fs::write(&temp, content).map_err(|error| error.to_string())?;
        fs::rename(&temp, &path).map_err(|error| error.to_string())
    }

    fn create_new(&mut self, rel: &str, content: &str) -> Result<bool, String> {
        let path = self.path(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => std::io::Write::write_all(&mut file, content.as_bytes())
                .map(|()| true)
                .map_err(|error| error.to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(error) => Err(error.to_string()),
        }
    }

    fn remove(&mut self, rel: &str) {
        let _ = fs::remove_file(self.path(rel));
    }

    fn try_lock(&mut self, holder: &str) -> bool {
        let path = self.path(LOCK);
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                let _ = std::io::Write::write_all(&mut file, holder.as_bytes());
                true
            }
            Err(_) => false,
        }
    }

    fn unlock(&mut self, holder: &str) {
        if fs::read_to_string(self.path(LOCK)).is_ok_and(|held| held == holder) {
            let _ = fs::remove_file(self.path(LOCK));
        }
    }

    fn release_dead(&mut self) {
        let _ = fs::remove_file(self.path(LOCK));
    }

    fn list(&self, dir: &str) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.path(dir))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.path().is_file())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| !name.ends_with(".tmp"))
            .collect();
        names.sort();
        names
    }
}

/// A store whose writes stop working after a number of them, as a node disk that fills or a
/// holder that dies mid-tick: the way a test proves a failed durable write ends the tick.
pub(crate) struct FlakyStore<S: NodeStore> {
    /// The store underneath.
    pub(crate) inner: S,
    /// How many more writes succeed; `None` is never.
    pub(crate) writes_left: Option<usize>,
}

impl<S: NodeStore> NodeStore for FlakyStore<S> {
    fn read(&self, rel: &str) -> Option<String> {
        self.inner.read(rel)
    }
    fn write(&mut self, rel: &str, content: &str) -> Result<(), String> {
        if let Some(left) = self.writes_left {
            if left == 0 {
                return Err("the node disk stopped writing".to_owned());
            }
            self.writes_left = Some(left - 1);
        }
        self.inner.write(rel, content)
    }
    fn create_new(&mut self, rel: &str, content: &str) -> Result<bool, String> {
        self.inner.create_new(rel, content)
    }
    fn remove(&mut self, rel: &str) {
        self.inner.remove(rel);
    }
    fn list(&self, dir: &str) -> Vec<String> {
        self.inner.list(dir)
    }
    fn try_lock(&mut self, holder: &str) -> bool {
        self.inner.try_lock(holder)
    }
    fn unlock(&mut self, holder: &str) {
        self.inner.unlock(holder);
    }
    fn release_dead(&mut self) {
        self.inner.release_dead();
    }
}
