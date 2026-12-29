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

/// What a store did to make its writes durable, in order. A real node's store forces every file
/// and every directory entry to disk; a fake node cannot lose power, so it skips the fsync but
/// keeps this record, and a test reads the order from it: a file is forced before its name
/// appears, and the directory is forced after.
#[derive(Clone, Debug, Default)]
pub(crate) struct SyncLog(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl SyncLog {
    fn note(&self, event: String) {
        self.0
            .lock()
            .expect("the sync log is not poisoned")
            .push(event);
    }

    /// Every event so far.
    pub(crate) fn events(&self) -> Vec<String> {
        self.0.lock().expect("the sync log is not poisoned").clone()
    }

    /// Forget what happened so far.
    pub(crate) fn clear(&self) {
        self.0.lock().expect("the sync log is not poisoned").clear();
    }

    /// The first event that breaks the order, or none: `file X` is followed by `rename X` or
    /// `link X`, which is followed by `dir D`, with nothing between (or by `drop X`, a temporary
    /// name given up); `unlink X` is followed by
    /// `dir D`; `mkdir D` is followed by `dir` of its parent.
    pub(crate) fn first_break(&self) -> Option<String> {
        let events = self.events();
        let mut index = 0;
        while index < events.len() {
            let event = &events[index];
            let next = events.get(index + 1).map(String::as_str).unwrap_or("");
            let after = events.get(index + 2).map(String::as_str).unwrap_or("");
            let ok = if event.starts_with("file ") {
                next.starts_with("drop ")
                    || ((next.starts_with("rename ") || next.starts_with("link "))
                        && after.starts_with("dir "))
            } else if event.starts_with("unlink ") || event.starts_with("mkdir ") {
                next.starts_with("dir ")
            } else {
                true
            };
            if !ok {
                return Some(format!("{event} then {next} then {after}"));
            }
            index += 1;
        }
        None
    }
}

/// Write `content` to `path`, and force it to disk before returning when `sync` is on.
fn write_file(
    path: &std::path::Path,
    content: &str,
    sync: bool,
    log: &SyncLog,
) -> Result<(), String> {
    let mut file = fs::File::create(path).map_err(|error| error.to_string())?;
    std::io::Write::write_all(&mut file, content.as_bytes()).map_err(|error| error.to_string())?;
    if sync {
        file.sync_all().map_err(|error| error.to_string())?;
    }
    log.note(format!("file {}", path.display()));
    Ok(())
}

/// Force the directory entry of `path` to disk: a rename, a link or a removal is not durable
/// until its directory is.
fn sync_parent(path: &std::path::Path, sync: bool, log: &SyncLog) -> Result<(), String> {
    match path.parent() {
        Some(parent) => {
            if sync {
                fs::File::open(parent)
                    .and_then(|dir| dir.sync_all())
                    .map_err(|error| error.to_string())?;
            }
            log.note(format!("dir {}", parent.display()));
            Ok(())
        }
        None => Ok(()),
    }
}

/// Create `dir` and every missing ancestor, forcing each new directory's entry to disk in the
/// directory above it.
fn make_dirs(dir: &std::path::Path, sync: bool, log: &SyncLog) -> Result<(), String> {
    let mut missing = Vec::new();
    let mut at = Some(dir);
    while let Some(path) = at {
        if path.as_os_str().is_empty() || path.exists() {
            break;
        }
        missing.push(path.to_path_buf());
        at = path.parent();
    }
    for path in missing.iter().rev() {
        fs::create_dir(path).map_err(|error| error.to_string())?;
        log.note(format!("mkdir {}", path.display()));
        sync_parent(path, sync, log)?;
    }
    Ok(())
}

/// A store rooted at a real directory. The fake node uses one under a test root.
#[derive(Clone, Debug)]
pub(crate) struct FsStore {
    root: PathBuf,
    /// Force every write and every new name to disk before returning. A node's store always
    /// does; a test that runs thousands of writes turns the fsync off with
    /// [`FsStore::without_sync`] and reads [`FsStore::sync_log`] instead.
    sync: bool,
    log: SyncLog,
}

impl FsStore {
    /// A store over `root`, which need not exist yet.
    pub(crate) fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            sync: true,
            log: SyncLog::default(),
        }
    }

    /// The same store with the fsync calls off: for the fake, whose files never face a power cut.
    /// The sequence of syncs it would have made is still recorded.
    pub(crate) fn without_sync(mut self) -> Self {
        self.sync = false;
        self
    }

    /// The same store recording into `log`, which a test shares across the stores it rebuilds.
    pub(crate) fn with_log(mut self, log: SyncLog) -> Self {
        self.log = log;
        self
    }

    /// What this store did to make its writes durable.
    pub(crate) fn sync_log(&self) -> SyncLog {
        self.log.clone()
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn make_parent(&self, path: &std::path::Path) -> Result<(), String> {
        match path.parent() {
            Some(parent) => make_dirs(parent, self.sync, &self.log),
            None => Ok(()),
        }
    }
}

impl NodeStore for FsStore {
    fn read(&self, rel: &str) -> Option<String> {
        fs::read_to_string(self.path(rel)).ok()
    }

    fn write(&mut self, rel: &str, content: &str) -> Result<(), String> {
        let path = self.path(rel);
        self.make_parent(&path)?;
        let temp = path.with_extension("tmp");
        write_file(&temp, content, self.sync, &self.log)?;
        fs::rename(&temp, &path).map_err(|error| error.to_string())?;
        self.log.note(format!("rename {}", path.display()));
        sync_parent(&path, self.sync, &self.log)
    }

    fn create_new(&mut self, rel: &str, content: &str) -> Result<bool, String> {
        let path = self.path(rel);
        self.make_parent(&path)?;
        // Written whole under another name and then linked in, so a reader sees the file
        // complete or not at all, and `link` fails when the name is taken.
        let temp = path.with_extension("tmp");
        write_file(&temp, content, self.sync, &self.log)?;
        let linked = fs::hard_link(&temp, &path);
        let _ = fs::remove_file(&temp);
        match linked {
            Ok(()) => {
                self.log.note(format!("link {}", path.display()));
                sync_parent(&path, self.sync, &self.log)?;
                Ok(true)
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                self.log.note(format!("drop {}", temp.display()));
                Ok(false)
            }
            Err(error) => Err(error.to_string()),
        }
    }

    fn remove(&mut self, rel: &str) {
        let path = self.path(rel);
        if fs::remove_file(&path).is_ok() {
            self.log.note(format!("unlink {}", path.display()));
            // A removal that is not durable brings the file back after a power cut, and a
            // consumed request would be consumed twice.
            let _ = sync_parent(&path, self.sync, &self.log);
        }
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

    fn kinds(log: &SyncLog) -> Vec<String> {
        log.events()
            .iter()
            .map(|event| event.split(' ').next().unwrap_or("").to_owned())
            .collect()
    }

    fn run_the_writes(sync: bool, name: &str) -> SyncLog {
        let dir = std::env::temp_dir().join(format!("plc-sync-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut store = FsStore::new(&dir);
        if !sync {
            store = store.without_sync();
        }
        let log = store.sync_log();
        store.write("a/b.json", "one").unwrap();
        log.note("--".to_owned());
        store.write("a/b.json", "two").unwrap();
        log.note("--".to_owned());
        assert_eq!(store.create_new("inbox/1.json", "x"), Ok(true));
        log.note("--".to_owned());
        assert_eq!(store.create_new("inbox/1.json", "y"), Ok(false));
        log.note("--".to_owned());
        store.remove("inbox/1.json");
        let _ = fs::remove_dir_all(&dir);
        log
    }

    #[test]
    fn a_write_forces_the_file_then_the_name_then_the_directory_and_a_removal_the_directory() {
        for (name, sync) in [("real", true), ("recorded", false)] {
            let log = run_the_writes(sync, name);
            let groups: Vec<String> = kinds(&log)
                .join(" ")
                .split(" -- ")
                .map(str::to_owned)
                .collect();
            // A fresh path makes its directories first, each forced in the one above.
            assert_eq!(
                groups[0], "mkdir dir mkdir dir file rename dir",
                "{name}: a first write into a new directory"
            );
            assert_eq!(groups[1], "file rename dir", "{name}: an overwrite");
            assert_eq!(
                groups[2], "mkdir dir file link dir",
                "{name}: a create-only write"
            );
            assert_eq!(
                groups[3], "file drop",
                "{name}: a refused create-only write leaves no name"
            );
            assert_eq!(groups[4], "unlink dir", "{name}: a removal");
            assert_eq!(log.first_break(), None, "{name}");
        }
    }

    #[test]
    fn the_sync_log_names_the_first_write_that_skips_a_step() {
        let log = SyncLog::default();
        log.note("file /x/a.tmp".to_owned());
        log.note("rename /x/a".to_owned());
        log.note("file /x/b.tmp".to_owned());
        log.note("rename /x/b".to_owned());
        log.note("dir /x".to_owned());
        assert!(log.first_break().unwrap().starts_with("file /x/a.tmp"));
        let removal = SyncLog::default();
        removal.note("unlink /x/a".to_owned());
        assert!(
            removal.first_break().is_some(),
            "a removal without its directory sync"
        );
    }
}
