//! The node's files, behind a small trait. The reaper reads and writes only through this, so a
//! test that rebuilds the store from its directory before every tick proves the state survived
//! serialization and shares nothing in memory with the coordinator.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The incarnation lock file, under its own directory.
const LOCK: &str = "locks/incarnation.lock";

/// What looking at a file found. A file that is not there is not the same as one that is there
/// and cannot be read, and the reaper acts differently on each.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Found {
    /// No such file.
    Missing,
    /// The file's text.
    Text(String),
    /// The file is there and was read, and its bytes are not text.
    NotText(Vec<u8>),
    /// The file is there (or may be) and the read itself failed: permissions, a device error.
    Failed(String),
}

/// Files on the node, addressed by a path relative to the incarnation's contract directory.
pub(crate) trait NodeStore {
    /// What the file is: missing, text, bytes that are not text, or unreadable.
    fn inspect(&self, rel: &str) -> Found;
    /// The file's text, when it exists and is text; a caller that must tell missing from
    /// unreadable uses [`NodeStore::inspect`].
    fn read(&self, rel: &str) -> Option<String> {
        match self.inspect(rel) {
            Found::Text(text) => Some(text),
            _ => None,
        }
    }
    /// Write atomically.
    fn write(&mut self, rel: &str, content: &str) -> Result<(), String> {
        self.write_bytes(rel, content.as_bytes())
    }
    /// Write atomically, whatever the bytes are.
    fn write_bytes(&mut self, rel: &str, content: &[u8]) -> Result<(), String>;
    /// Create a file only if it does not exist yet; `Ok(false)` when it does.
    fn create_new(&mut self, rel: &str, content: &str) -> Result<bool, String>;
    /// Remove a file and make the removal durable; a missing file is fine. An error means the
    /// file may still be there, and a request that was consumed would be consumed again.
    fn remove(&mut self, rel: &str) -> Result<(), String>;
    /// File names directly under `dir`, sorted.
    fn list(&self, dir: &str) -> Vec<String>;
    /// Take the incarnation lock for `holder`: `Ok(false)` while another holder has it, an error
    /// when the lock could not be tried at all. A real node uses an flock, which the kernel
    /// releases when its holder dies; the fake models that with [`NodeStore::release_dead`].
    fn try_lock(&mut self, holder: &str) -> Result<bool, String>;
    /// Release the lock when `holder` holds it; an error leaves it held.
    fn unlock(&mut self, holder: &str) -> Result<(), String>;
    /// Release the lock whoever held it, as the kernel does when a holder dies.
    fn release_dead(&mut self);
}

/// What a store did to make its writes durable, in order. A real node's store forces every file
/// and every directory entry to disk; a fake node cannot lose power, so it skips the fsync but
/// keeps this record, and a test reads the order from it: a file is forced before its name
/// appears, and the directory is forced after.
#[derive(Clone, Debug, Default)]
pub(crate) struct SyncLog(Arc<std::sync::Mutex<Vec<String>>>);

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

    /// The first event that breaks the order, or none. A temporary file `T` is forced (`file T`)
    /// and then named for the path `P` it is `T`'s extension-swapped twin of (`rename P` or
    /// `link P`, or `drop T` when the name was given up), and the directory of `P` is forced
    /// next, with nothing between. A removal (`unlink P`), a new directory (`mkdir D`) and a lock
    /// file (`lock P`) are each followed by a force of their parent.
    pub(crate) fn first_break(&self) -> Option<String> {
        let events = self.events();
        let word = |event: &str| -> (String, String) {
            match event.split_once(' ') {
                Some((kind, path)) => (kind.to_owned(), path.to_owned()),
                None => (event.to_owned(), String::new()),
            }
        };
        let parent_of = |path: &str| {
            Path::new(path)
                .parent()
                .map(|parent| parent.display().to_string())
                .unwrap_or_default()
        };
        let mut index = 0;
        while index < events.len() {
            let (kind, path) = word(&events[index]);
            let next = events.get(index + 1).map(|e| word(e));
            let after = events.get(index + 2).map(|e| word(e));
            let dir_of = |named: &str, event: &Option<(String, String)>| {
                event
                    .as_ref()
                    .is_some_and(|(k, p)| k == "dir" && *p == parent_of(named))
            };
            let ok = match kind.as_str() {
                "file" => match &next {
                    Some((k, _)) if k == "drop" => true,
                    Some((k, named))
                        if (k == "rename" || k == "link")
                            && Path::new(named).with_extension("tmp") == Path::new(&path) =>
                    {
                        dir_of(named, &after)
                    }
                    _ => false,
                },
                "unlink" | "mkdir" | "lock" => dir_of(&path, &next),
                _ => true,
            };
            if !ok {
                return Some(format!(
                    "{} then {:?} then {:?}",
                    events[index], next, after
                ));
            }
            index += 1;
        }
        None
    }
}

/// The two calls that make a write durable. The real one is `fsync`; a test supplies one that
/// counts the paths it is asked about, or one that fails, to show every write asks for each of
/// them in its place and honours a failure.
pub(crate) trait Fsync: Send + Sync {
    /// Force a file's contents to disk.
    fn file(&self, file: &fs::File, path: &Path) -> std::io::Result<()>;
    /// Force a directory's entries to disk.
    fn dir(&self, dir: &Path) -> std::io::Result<()>;
}

/// `fsync(2)` on the file and on the directory.
pub(crate) struct RealFsync;

impl Fsync for RealFsync {
    fn file(&self, file: &fs::File, _path: &Path) -> std::io::Result<()> {
        file.sync_all()
    }
    fn dir(&self, dir: &Path) -> std::io::Result<()> {
        fs::File::open(dir)?.sync_all()
    }
}

/// How a store makes things durable: the call it makes, if any, and the record it keeps.
#[derive(Clone)]
struct Durable {
    fsync: Option<Arc<dyn Fsync>>,
    log: SyncLog,
}

impl std::fmt::Debug for Durable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.fsync.is_some() {
            "Durable(fsync)"
        } else {
            "Durable(recorded)"
        })
    }
}

impl Durable {
    /// The file is on disk: forced, then noted. Writes the event `kind` names.
    fn file(&self, kind: &str, file: &fs::File, path: &Path) -> Result<(), String> {
        if let Some(fsync) = &self.fsync {
            fsync.file(file, path).map_err(|error| error.to_string())?;
        }
        self.log.note(format!("{kind} {}", path.display()));
        Ok(())
    }

    /// The directory that holds `path` is on disk.
    fn parent(&self, path: &Path) -> Result<(), String> {
        let Some(parent) = path.parent() else {
            return Ok(());
        };
        if let Some(fsync) = &self.fsync {
            fsync.dir(parent).map_err(|error| error.to_string())?;
        }
        self.log.note(format!("dir {}", parent.display()));
        Ok(())
    }

    fn note(&self, event: String) {
        self.log.note(event);
    }
}

/// Write `content` to `path`, forced to disk before returning.
fn write_file(path: &Path, content: &[u8], durable: &Durable) -> Result<(), String> {
    let mut file = fs::File::create(path).map_err(|error| error.to_string())?;
    std::io::Write::write_all(&mut file, content).map_err(|error| error.to_string())?;
    durable.file("file", &file, path)
}

/// Create `dir` and every missing ancestor, forcing each new directory's entry to disk in the
/// directory above it.
fn make_dirs(dir: &Path, durable: &Durable) -> Result<(), String> {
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
        durable.note(format!("mkdir {}", path.display()));
        durable.parent(path)?;
    }
    Ok(())
}

/// A store rooted at a real directory. The fake node uses one under a test root.
#[derive(Clone, Debug)]
pub(crate) struct FsStore {
    root: PathBuf,
    durable: Durable,
}

impl FsStore {
    /// A store over `root`, which need not exist yet. It forces every write to disk.
    pub(crate) fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            durable: Durable {
                fsync: Some(Arc::new(RealFsync)),
                log: SyncLog::default(),
            },
        }
    }

    /// The same store with the fsync calls off: for the fake, whose files never face a power
    /// cut. The sequence of forces it would have made is still recorded.
    pub(crate) fn without_sync(mut self) -> Self {
        self.durable.fsync = None;
        self
    }

    /// The same store making its durability calls through `fsync`.
    pub(crate) fn with_fsync(mut self, fsync: Arc<dyn Fsync>) -> Self {
        self.durable.fsync = Some(fsync);
        self
    }

    /// The same store recording into `log`, which a test shares across the stores it rebuilds.
    pub(crate) fn with_log(mut self, log: SyncLog) -> Self {
        self.durable.log = log;
        self
    }

    /// What this store did to make its writes durable.
    pub(crate) fn sync_log(&self) -> SyncLog {
        self.durable.log.clone()
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn make_parent(&self, path: &Path) -> Result<(), String> {
        match path.parent() {
            Some(parent) => make_dirs(parent, &self.durable),
            None => Ok(()),
        }
    }
}

impl NodeStore for FsStore {
    fn inspect(&self, rel: &str) -> Found {
        match fs::read(self.path(rel)) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => Found::Text(text),
                Err(error) => Found::NotText(error.into_bytes()),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Found::Missing,
            Err(error) => Found::Failed(error.to_string()),
        }
    }

    fn write_bytes(&mut self, rel: &str, content: &[u8]) -> Result<(), String> {
        let path = self.path(rel);
        self.make_parent(&path)?;
        let temp = path.with_extension("tmp");
        write_file(&temp, content, &self.durable)?;
        fs::rename(&temp, &path).map_err(|error| error.to_string())?;
        self.durable.note(format!("rename {}", path.display()));
        self.durable.parent(&path)
    }

    fn create_new(&mut self, rel: &str, content: &str) -> Result<bool, String> {
        let path = self.path(rel);
        self.make_parent(&path)?;
        // Written whole under another name and then linked in, so a reader sees the file
        // complete or not at all, and `link` fails when the name is taken.
        let temp = path.with_extension("tmp");
        write_file(&temp, content.as_bytes(), &self.durable)?;
        let linked = fs::hard_link(&temp, &path);
        let _ = fs::remove_file(&temp);
        match linked {
            Ok(()) => {
                self.durable.note(format!("link {}", path.display()));
                self.durable.parent(&path)?;
                Ok(true)
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                self.durable.note(format!("drop {}", temp.display()));
                Ok(false)
            }
            Err(error) => Err(error.to_string()),
        }
    }

    fn remove(&mut self, rel: &str) -> Result<(), String> {
        let path = self.path(rel);
        match fs::remove_file(&path) {
            Ok(()) => {
                self.durable.note(format!("unlink {}", path.display()));
                // A removal that is not durable brings the file back after a power cut, and a
                // consumed request would be consumed twice.
                self.durable.parent(&path)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }

    fn try_lock(&mut self, holder: &str) -> Result<bool, String> {
        let path = self.path(LOCK);
        self.make_parent(&path)?;
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                // A lock that could not be made durable is not held: the file is taken away
                // again, so a disk that failed once does not leave every later try seeing a
                // holder that never existed.
                let held = std::io::Write::write_all(&mut file, holder.as_bytes())
                    .map_err(|error| error.to_string())
                    .and_then(|()| self.durable.file("lock", &file, &path))
                    .and_then(|()| self.durable.parent(&path));
                if let Err(error) = held {
                    drop(file);
                    let _ = fs::remove_file(&path);
                    return Err(error);
                }
                Ok(true)
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(error) => Err(error.to_string()),
        }
    }

    fn unlock(&mut self, holder: &str) -> Result<(), String> {
        if fs::read_to_string(self.path(LOCK)).is_ok_and(|held| held == holder) {
            self.remove(LOCK)?;
        }
        Ok(())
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
    /// Every removal fails: the disk will not forget a file.
    pub(crate) remove_fails: bool,
    /// Files that are there and cannot be read: a read of one of them fails.
    pub(crate) unreadable: Vec<String>,
}

impl<S: NodeStore> NodeStore for FlakyStore<S> {
    fn inspect(&self, rel: &str) -> Found {
        if self.unreadable.iter().any(|path| path == rel) {
            return Found::Failed("the node disk could not read the file".to_owned());
        }
        self.inner.inspect(rel)
    }
    fn write_bytes(&mut self, rel: &str, content: &[u8]) -> Result<(), String> {
        if let Some(left) = self.writes_left {
            if left == 0 {
                return Err("the node disk stopped writing".to_owned());
            }
            self.writes_left = Some(left - 1);
        }
        self.inner.write_bytes(rel, content)
    }
    fn create_new(&mut self, rel: &str, content: &str) -> Result<bool, String> {
        self.inner.create_new(rel, content)
    }
    fn remove(&mut self, rel: &str) -> Result<(), String> {
        if self.remove_fails {
            return Err("the node disk would not remove the file".to_owned());
        }
        self.inner.remove(rel)
    }
    fn list(&self, dir: &str) -> Vec<String> {
        self.inner.list(dir)
    }
    fn try_lock(&mut self, holder: &str) -> Result<bool, String> {
        self.inner.try_lock(holder)
    }
    fn unlock(&mut self, holder: &str) -> Result<(), String> {
        self.inner.unlock(holder)
    }
    fn release_dead(&mut self) {
        self.inner.release_dead();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("plc-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    /// A durability layer that counts what it is asked to force and can be made to fail.
    #[derive(Default)]
    struct Counting {
        files: Mutex<Vec<PathBuf>>,
        dirs: Mutex<Vec<PathBuf>>,
        fail_dirs: std::sync::atomic::AtomicBool,
        fail_files: std::sync::atomic::AtomicBool,
    }

    impl Fsync for Counting {
        fn file(&self, _file: &fs::File, path: &Path) -> std::io::Result<()> {
            if self.fail_files.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(std::io::Error::other("the disk would not sync a file"));
            }
            self.files.lock().unwrap().push(path.to_path_buf());
            Ok(())
        }
        fn dir(&self, dir: &Path) -> std::io::Result<()> {
            if self.fail_dirs.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(std::io::Error::other("the disk would not sync"));
            }
            self.dirs.lock().unwrap().push(dir.to_path_buf());
            Ok(())
        }
    }

    #[test]
    fn the_durable_store_writes_whole_files_and_never_shows_a_half_written_one() {
        let dir = scratch("store");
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
        let dir = scratch(name);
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
        store.remove("inbox/1.json").unwrap();
        log.note("--".to_owned());
        assert_eq!(store.try_lock("holder"), Ok(true));
        log.note("--".to_owned());
        assert_eq!(store.try_lock("another"), Ok(false));
        log.note("--".to_owned());
        store.unlock("holder").unwrap();
        let _ = fs::remove_dir_all(&dir);
        log
    }

    #[test]
    fn a_write_forces_the_file_then_the_name_then_the_directory_and_a_removal_the_directory() {
        for (name, sync) in [("real", true), ("recorded", false)] {
            let log = run_the_writes(sync, name);
            let mut groups: Vec<String> = vec![String::new()];
            for kind in kinds(&log) {
                if kind == "--" {
                    groups.push(String::new());
                } else {
                    let last = groups.last_mut().unwrap();
                    if !last.is_empty() {
                        last.push(' ');
                    }
                    last.push_str(&kind);
                }
            }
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
            assert_eq!(
                groups[5], "mkdir dir lock dir",
                "{name}: the lock file and its new directory"
            );
            assert_eq!(groups[6], "", "{name}: a lock that is taken forces nothing");
            assert_eq!(groups[7], "unlink dir", "{name}: releasing the lock");
            assert_eq!(log.first_break(), None, "{name}");
        }
    }

    #[test]
    fn every_write_asks_the_fsync_for_the_right_file_and_directory_and_honours_a_failure() {
        let dir = scratch("counting");
        let counting = Arc::new(Counting::default());
        let mut store = FsStore::new(&dir).with_fsync(counting.clone());
        store.write("a/b.json", "one").unwrap();
        // The temporary file is forced, and then the directory that holds the name it became.
        assert_eq!(*counting.files.lock().unwrap(), vec![dir.join("a/b.tmp")]);
        assert_eq!(counting.dirs.lock().unwrap().last(), Some(&dir.join("a")));
        assert!(
            counting.dirs.lock().unwrap().contains(&dir),
            "a new directory is forced in its parent"
        );
        store.remove("a/b.json").unwrap();
        assert_eq!(counting.dirs.lock().unwrap().last(), Some(&dir.join("a")));
        assert_eq!(store.try_lock("h"), Ok(true));
        assert_eq!(
            counting.files.lock().unwrap().last(),
            Some(&dir.join(LOCK)),
            "the lock file itself is forced"
        );
        store.unlock("h").unwrap();
        // A disk that will not sync is an error from every operation, never a silent success.
        counting
            .fail_dirs
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(store.write("a/c.json", "x").is_err());
        assert!(store.create_new("a/d.json", "x").is_err());
        store.write("a/e.json", "x").unwrap_err();
        counting
            .fail_dirs
            .store(false, std::sync::atomic::Ordering::SeqCst);
        store.write("a/e.json", "x").unwrap();
        counting
            .fail_dirs
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(store.remove("a/e.json").is_err());
        assert!(store.try_lock("h").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_cannot_be_forced_is_never_named_and_a_lock_that_cannot_be_made_durable_is_not_held(
    ) {
        use std::sync::atomic::Ordering::SeqCst;
        let dir = scratch("filesync");
        let counting = Arc::new(Counting::default());
        let mut store = FsStore::new(&dir).with_fsync(counting.clone());
        counting.fail_files.store(true, SeqCst);
        // The file is written and not forced: the name is never given to it.
        assert!(store.write("a/b.json", "one").is_err());
        assert!(
            store.read("a/b.json").is_none(),
            "no half-durable file appears"
        );
        assert!(store.create_new("a/c.json", "one").is_err());
        assert!(store.read("a/c.json").is_none());
        assert!(store.list("a").is_empty());
        // A lock whose file could not be forced is not held, and the next try is not told it is.
        assert!(store.try_lock("h").is_err());
        counting.fail_files.store(false, SeqCst);
        assert_eq!(
            store.try_lock("h"),
            Ok(true),
            "the failed try left nothing behind"
        );
        store.unlock("h").unwrap();
        // The same for a directory entry that could not be forced.
        counting.fail_dirs.store(true, SeqCst);
        assert!(store.try_lock("h").is_err());
        counting.fail_dirs.store(false, SeqCst);
        assert_eq!(
            store.try_lock("h"),
            Ok(true),
            "not wedged by the failed try"
        );
        let _ = fs::remove_dir_all(&dir);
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
        // The paths have to match: forcing another directory does not make this one durable,
        // and a name that is not the temporary file's twin was not the file that was forced.
        let wrong_dir = SyncLog::default();
        wrong_dir.note("file /x/a.tmp".to_owned());
        wrong_dir.note("rename /x/a".to_owned());
        wrong_dir.note("dir /elsewhere".to_owned());
        assert!(wrong_dir.first_break().is_some());
        let wrong_name = SyncLog::default();
        wrong_name.note("file /x/a.tmp".to_owned());
        wrong_name.note("rename /x/other".to_owned());
        wrong_name.note("dir /x".to_owned());
        assert!(wrong_name.first_break().is_some());
        let whole = SyncLog::default();
        whole.note("file /x/a.tmp".to_owned());
        whole.note("rename /x/a".to_owned());
        whole.note("dir /x".to_owned());
        assert_eq!(whole.first_break(), None);
    }
}
