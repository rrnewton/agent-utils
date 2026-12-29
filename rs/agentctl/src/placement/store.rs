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

/// Write `content` to `path`, and force it to disk before returning when `sync` is on.
fn write_file(path: &std::path::Path, content: &str, sync: bool) -> Result<(), String> {
    let mut file = fs::File::create(path).map_err(|error| error.to_string())?;
    std::io::Write::write_all(&mut file, content.as_bytes()).map_err(|error| error.to_string())?;
    if sync {
        file.sync_all().map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Force the directory entry of `path` to disk: a rename or a link is not durable until its
/// directory is.
fn sync_parent(path: &std::path::Path) -> Result<(), String> {
    match path.parent() {
        Some(parent) => fs::File::open(parent)
            .and_then(|dir| dir.sync_all())
            .map_err(|error| error.to_string()),
        None => Ok(()),
    }
}

/// A store rooted at a real directory. The fake node uses one under a test root.
#[derive(Clone, Debug)]
pub(crate) struct FsStore {
    root: PathBuf,
    /// Force every write and every new name to disk before returning. A node's store always
    /// does; a test that runs thousands of writes turns it off with [`FsStore::without_sync`].
    sync: bool,
}

impl FsStore {
    /// A store over `root`, which need not exist yet.
    pub(crate) fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            sync: true,
        }
    }

    /// The same store with durability off: for the fake, whose files never face a power cut.
    pub(crate) fn without_sync(mut self) -> Self {
        self.sync = false;
        self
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
        write_file(&temp, content, self.sync)?;
        fs::rename(&temp, &path).map_err(|error| error.to_string())?;
        if self.sync {
            sync_parent(&path)?;
        }
        Ok(())
    }

    fn create_new(&mut self, rel: &str, content: &str) -> Result<bool, String> {
        let path = self.path(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        // Written whole under another name and then linked in, so a reader sees the file
        // complete or not at all, and `link` fails when the name is taken.
        let temp = path.with_extension("tmp");
        write_file(&temp, content, self.sync)?;
        let linked = fs::hard_link(&temp, &path);
        let _ = fs::remove_file(&temp);
        match linked {
            Ok(()) => {
                if self.sync {
                    sync_parent(&path)?;
                }
                Ok(true)
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_durable_store_writes_whole_files_and_never_shows_a_half_written_one() {
        let dir = std::env::temp_dir().join(format!("plc-store-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut store = FsStore::new(&dir);
        store.write("a/b.json", "one").unwrap();
        store.write("a/b.json", "two").unwrap();
        assert_eq!(store.read("a/b.json").as_deref(), Some("two"));
        assert_eq!(store.create_new("inbox/1-x.json", "whole"), Ok(true));
        assert_eq!(store.create_new("inbox/1-x.json", "other"), Ok(false));
        assert_eq!(store.read("inbox/1-x.json").as_deref(), Some("whole"));
        assert_eq!(
            store.list("inbox"),
            vec!["1-x.json".to_owned()],
            "no temporary name is ever listed"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
