//! The erase record and the registry of cache files: a `0600` JSON sidecar beside the store
//! (or beside the cache file for an explicit path with no store, `#2846` W1).
//!
//! `<anchor path>.message-cache.json` holds whether an erase is pending and when it was
//! recorded, and every cache path this deployment's server has ever opened. It is deliberately
//! NOT in the store: purging the store must not lose a pending erase, and none of this needs a
//! store migration.
//!
//! An erase writes the pending record FIRST and erases second, so a crash between the two
//! still erases, at the next start.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{file, schema};

/// The sidecar's contents.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sidecar {
    /// Whether the owner turned the cache off.
    #[serde(default)]
    pub off: bool,
    /// When, in local milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off_at_ms: Option<i64>,
    /// Every cache path this store's server has opened.
    #[serde(default)]
    pub paths: Vec<PathBuf>,
    /// Since when the configuration has had no `[message_cache]` table, in local milliseconds.
    /// Legacy: parsed for compatibility, never written (`#2846`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub absent_since_ms: Option<i64>,
    /// An erase was asked for and not yet fully carried out (`#2846` D2): the
    /// registered files are erased before anything is served from them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub erase_pending: bool,
    /// When the pending erase was recorded, in local milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub erase_pending_at_ms: Option<i64>,
}

impl Sidecar {
    /// Whether an erase is owed: a pending erase, or the legacy off switch
    /// read as one.
    #[must_use]
    pub fn erase_owed(&self) -> bool {
        self.erase_pending || self.off
    }
}

impl Sidecar {
    /// Record a cache path as opened. Returns whether it was new.
    pub fn register(&mut self, path: &Path) -> bool {
        if self.paths.iter().any(|known| known == path) {
            false
        } else {
            self.paths.push(path.to_owned());
            true
        }
    }
}

/// The sidecar's path for a store.
#[must_use]
pub fn sidecar_path(store_path: &Path) -> PathBuf {
    let mut name = store_path.as_os_str().to_owned();
    name.push(".message-cache.json");
    PathBuf::from(name)
}

/// What reading a sidecar found (`#2846` D2): parsed, absent, or damaged. A
/// damaged sidecar keeps the safe reading — the owner's records cannot be
/// understood, so what they may have asked to throw away is erased — but the
/// caller must know it is damaged to preserve it aside before writing over it.
#[derive(Debug)]
pub enum Load {
    /// Parsed (any legacy marker folded in).
    Loaded(Sidecar),
    /// No sidecar file stands there.
    Missing,
    /// A sidecar file stands there but does not parse.
    Damaged,
}

/// Read a sidecar classified. Pure IO unreadability is an error, never a guess.
///
/// # Errors
///
/// When the file exists but cannot be read.
pub fn load_classified(path: &Path) -> Result<Load, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(match serde_json::from_str(&text) {
            Ok(sidecar) => Load::Loaded(sidecar),
            Err(_) => Load::Damaged,
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Load::Missing),
        Err(error) => Err(format!("cannot read {}: {}", path.display(), error.kind())),
    }
}

/// Read the sidecar. A missing one is the default; one that cannot be parsed is read as OFF,
/// because the safe reading of a damaged switch is the one that erases.
///
/// # Errors
///
/// When the file exists but cannot be read.
pub fn load(path: &Path) -> Result<Sidecar, String> {
    Ok(match load_classified(path)? {
        Load::Loaded(sidecar) => sidecar,
        Load::Missing => Sidecar::default(),
        Load::Damaged => Sidecar {
            off: true,
            ..Sidecar::default()
        },
    })
}

/// Preserve a damaged sidecar aside for forensics: rename it with a
/// `.damaged-<now_ms>` suffix, and say where it went.
///
/// # Errors
///
/// When the rename fails.
pub fn preserve_damaged(path: &Path, now_ms: i64) -> Result<PathBuf, String> {
    let aside = path.with_file_name(format!(
        "{}.damaged-{now_ms}",
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    ));
    std::fs::rename(path, &aside)
        .map_err(|e| format!("cannot preserve {}: {}", path.display(), e.kind()))?;
    Ok(aside)
}

/// Record an erase as pending, crash-safely FIRST (`#2846` D2): the current
/// cache path is registered in the same write, so a pending sidecar always
/// satisfies the adoption registry criterion for its own path. A damaged
/// sidecar is preserved aside and replaced.
///
/// # Errors
///
/// When the sidecar cannot be read, preserved, or written.
pub fn write_pending(path: &Path, cache_path: &Path, now_ms: i64) -> Result<Sidecar, String> {
    let mut sidecar = match load_classified(path)? {
        Load::Loaded(sidecar) => sidecar,
        Load::Missing => Sidecar::default(),
        Load::Damaged => {
            preserve_damaged(path, now_ms)?;
            Sidecar::default()
        }
    };
    sidecar.register(cache_path);
    sidecar.off = false;
    sidecar.off_at_ms = None;
    sidecar.erase_pending = true;
    sidecar.erase_pending_at_ms = Some(now_ms);
    store(path, &sidecar)?;
    Ok(sidecar)
}

/// Clear a pending erase after it was carried out, keeping the paths registry
/// (and registering the current path in the same write).
///
/// # Errors
///
/// When the sidecar cannot be read or written.
pub fn clear_pending(path: &Path, cache_path: &Path) -> Result<Sidecar, String> {
    let mut sidecar = load(path)?;
    sidecar.register(cache_path);
    sidecar.off = false;
    sidecar.off_at_ms = None;
    sidecar.erase_pending = false;
    sidecar.erase_pending_at_ms = None;
    store(path, &sidecar)?;
    Ok(sidecar)
}

/// Write the sidecar atomically: a `0600` temporary file, fsync, rename over the old one, fsync
/// of the directory.
///
/// # Errors
///
/// When any of those steps fails.
pub fn store(path: &Path, sidecar: &Sidecar) -> Result<(), String> {
    use std::io::Write as _;
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    let _ = std::fs::remove_file(&temporary);
    let text = serde_json::to_vec_pretty(sidecar).map_err(|e| e.to_string())?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let fail = |what: &str, error: std::io::Error| {
        format!("cannot {what} {}: {}", path.display(), error.kind())
    };
    let mut handle = options.open(&temporary).map_err(|e| fail("write", e))?;
    handle.write_all(&text).map_err(|e| fail("write", e))?;
    handle.sync_all().map_err(|e| fail("sync", e))?;
    drop(handle);
    std::fs::rename(&temporary, path).map_err(|e| fail("replace", e))?;
    file::sync_parent(path);
    Ok(())
}

/// Every cache file this server made that may still be on disk: each registered path, and each file
/// beside `store_file` named like one of that store's default cache paths, for any host
/// ([`file::default_name_prefix`]), whose header says it is one. Another store's cache in the same
/// directory is another server's, and is never a candidate: that server may only be stopped, or
/// in the middle of a deploy, and its file is its own to erase.
fn candidates(sidecar: &Sidecar, store_file: Option<&Path>) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = sidecar.paths.clone();
    let beside = store_file.and_then(|store| {
        let dir = store.parent().filter(|dir| !dir.as_os_str().is_empty())?;
        Some((dir, file::default_name_prefix(store)))
    });
    if let Some((dir, prefix)) = beside {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let named_like_one = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".sqlite3"));
                if named_like_one
                    && schema::read_header(&path).is_ok_and(|h| h == schema::Header::Ours)
                    && !found.contains(&path)
                {
                    found.push(path);
                }
            }
        }
    }
    found
}

/// Erase every registered cache path, and every file beside the store at `store_file` named like
/// one of its default cache paths whose header says it is one. Returns the bytes removed.
#[must_use]
pub fn erase_registered(sidecar: &Sidecar, store_file: Option<&Path>) -> u64 {
    erase_registered_except(sidecar, store_file, None)
}

/// [`erase_registered`], leaving `except` alone: the file a cache handle in this process holds,
/// which that handle erases itself.
#[must_use]
pub fn erase_registered_except(
    sidecar: &Sidecar,
    store_file: Option<&Path>,
    except: Option<&Path>,
) -> u64 {
    candidates(sidecar, store_file)
        .iter()
        .filter(|path| except.is_none_or(|kept| kept != path.as_path()))
        .map(|path| erase_one(path))
        .sum()
}

/// The bytes the files [`erase_registered`] would erase hold now: what a cache left from an
/// earlier configuration occupies while the configuration says nothing about one.
#[must_use]
pub fn present_bytes(sidecar: &Sidecar, store_file: Option<&Path>) -> u64 {
    candidates(sidecar, store_file)
        .iter()
        .filter(|path| match schema::read_header(path) {
            Ok(header) => matches!(header, schema::Header::Ours | schema::Header::Empty),
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        })
        .map(|path| file::bytes_on_disk(path))
        .sum()
}

/// Erase one cache file and its working files, if it is still ours to erase: what is at the path
/// now is a cache file this code made (or the empty file it pre-creates, or nothing, leaving only
/// working files), and no other process has it open. A registered path is only a record of where
/// a cache WAS; something else may have been put there since, and is left alone.
/// What erasing one path found (`#2846` D2): a locked or failed path is
/// skipped and keeps its erase pending; a foreign or absent one is done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EraseOne {
    /// Erased, this many bytes.
    Erased(u64),
    /// Nothing of ours stood there.
    Absent,
    /// Something else stands there; left alone, and done.
    Foreign,
    /// Another process holds it; skipped, its erase still pending.
    Locked,
    /// It could not be erased; its erase is still pending.
    Failed,
}

/// Erase one cache file under its path lock, held through the unlink: a
/// starter at the path during the erase sees Locked, never a half-erased
/// file (`#2846` Z1).
pub fn erase_one_report(path: &Path) -> EraseOne {
    match schema::read_header(path) {
        Ok(schema::Header::Ours | schema::Header::Empty) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // Working files may remain: erase them under the lock below.
        }
        Ok(_) => {
            tracing::warn!(
                path = %path.display(),
                "a registered message cache path now holds something else; it is left alone"
            );
            return EraseOne::Foreign;
        }
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                kind = ?error.kind(),
                "a registered message cache path cannot be read; it is left alone"
            );
            return EraseOne::Failed;
        }
    }
    let lock = match file::PathLock::acquire(path) {
        Ok(lock) => lock,
        Err(file::LockError::Held(_)) => {
            tracing::warn!(
                path = %path.display(),
                "a registered message cache is open in another process; it is left alone"
            );
            return EraseOne::Locked;
        }
        Err(file::LockError::Io(error)) => {
            tracing::warn!(
                path = %path.display(),
                %error,
                "a registered message cache cannot be locked; it is left alone"
            );
            return EraseOne::Failed;
        }
    };
    let bytes = file::unlink_family(path);
    let _ = std::fs::remove_file(file::lock_path(path));
    drop(lock);
    if path.exists() {
        EraseOne::Failed
    } else if bytes == 0 {
        EraseOne::Absent
    } else {
        EraseOne::Erased(bytes)
    }
}

fn erase_one(path: &Path) -> u64 {
    match erase_one_report(path) {
        EraseOne::Erased(bytes) => bytes,
        _ => 0,
    }
}

/// [`erase_registered_except`] with its skips named: the paths another
/// instance holds or that could not be erased, whose pending erase stands.
#[must_use]
pub fn erase_registered_report(
    sidecar: &Sidecar,
    store_file: Option<&Path>,
    except: Option<&Path>,
) -> (u64, Vec<PathBuf>) {
    let mut bytes = 0;
    let mut skipped = Vec::new();
    for path in candidates(sidecar, store_file) {
        if except.is_some_and(|kept| kept == path.as_path()) {
            continue;
        }
        match erase_one_report(&path) {
            EraseOne::Erased(erased) => bytes += erased,
            EraseOne::Locked | EraseOne::Failed => skipped.push(path),
            EraseOne::Absent | EraseOne::Foreign => {}
        }
    }
    (bytes, skipped)
}

/// Record `path` as a cache this server opens, BEFORE it is opened: a file the registry does not
/// name is one a later "off" could not find. Writes the sidecar only when the path is new.
///
/// # Errors
///
/// When the sidecar cannot be read or written; the caller then opens nothing.
pub fn register(sidecar_file: &Path, path: &Path) -> Result<(), String> {
    let mut sidecar = match load_classified(sidecar_file)? {
        Load::Loaded(sidecar) => sidecar,
        Load::Missing => Sidecar::default(),
        Load::Damaged => {
            // Never write over a damaged sidecar: preserve it aside first.
            // The lifecycle honours the damage before registering, so this is
            // the belt to its braces; the clock here only names the aside.
            preserve_damaged(sidecar_file, crate::store::now_ms())?;
            Sidecar::default()
        }
    };
    if sidecar.register(path) {
        store(sidecar_file, &sidecar)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::MessageCache;

    #[test]
    fn an_erase_is_owed_by_a_pending_record_or_the_legacy_off_switch() {
        assert!(!Sidecar::default().erase_owed());
        let pending = Sidecar {
            erase_pending: true,
            erase_pending_at_ms: Some(5),
            ..Sidecar::default()
        };
        assert!(pending.erase_owed());
        // A sidecar written by an older build: `off` alone, read as an
        // erase owed (`#2846` D2).
        let legacy: Sidecar =
            serde_json::from_str(r#"{"off":true,"off_at_ms":7,"paths":["/x/c.sqlite3"]}"#)
                .expect("legacy sidecar parses");
        assert!(legacy.erase_owed());
        assert_eq!(legacy.paths, [PathBuf::from("/x/c.sqlite3")]);
    }

    #[test]
    fn a_pending_erase_is_written_first_registered_and_cleared_keeping_the_registry() {
        let scratch = crate::testing::TempDir::new("cache-marker-pending");
        let path = scratch.path().join("store.sqlite3.message-cache.json");
        let cache_path = scratch.path().join("c.sqlite3");
        // The legacy off switch standing in the file is folded into the
        // pending record, never carried beside it.
        store(
            &path,
            &Sidecar {
                off: true,
                off_at_ms: Some(1),
                ..Sidecar::default()
            },
        )
        .expect("store legacy");
        let written = write_pending(&path, &cache_path, 42).expect("write pending");
        assert!(written.erase_pending);
        assert_eq!(written.erase_pending_at_ms, Some(42));
        assert!(!written.off);
        assert_eq!(
            written.paths,
            vec![cache_path.clone()],
            "the pending write registers its path"
        );
        assert_eq!(load(&path).expect("load"), written);
        let cleared = clear_pending(&path, &cache_path).expect("clear pending");
        assert!(!cleared.erase_owed());
        assert_eq!(
            cleared.paths,
            [cache_path],
            "the registry survives the clear"
        );
    }

    #[test]
    fn the_sidecar_is_written_atomically_0600_and_a_damaged_one_reads_as_erase_owed() {
        let scratch = crate::testing::TempDir::new("cache-marker");
        let path = scratch.path().join("store.sqlite3.message-cache.json");
        assert_eq!(load(&path).expect("missing"), Sidecar::default());
        assert!(matches!(
            load_classified(&path).expect("classified"),
            Load::Missing
        ));
        let mut sidecar = Sidecar::default();
        assert!(sidecar.register(Path::new("/x/c.sqlite3")));
        assert!(!sidecar.register(Path::new("/x/c.sqlite3")));
        store(&path, &sidecar).expect("store");
        assert_eq!(load(&path).expect("load"), sidecar);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777,
                0o600
            );
        }
        std::fs::write(&path, b"{not json").expect("damage");
        assert!(matches!(
            load_classified(&path).expect("classified"),
            Load::Damaged
        ));
        assert!(
            load(&path).expect("load").erase_owed(),
            "a damaged sidecar keeps the safe reading"
        );
        let aside = preserve_damaged(&path, 99).expect("preserve");
        assert_eq!(std::fs::read(&aside).expect("aside kept"), b"{not json");
        assert!(!path.exists());
        assert_eq!(
            sidecar_path(Path::new("/d/s.sqlite3")),
            PathBuf::from("/d/s.sqlite3.message-cache.json")
        );
    }

    #[test]
    fn erasing_registered_paths_reports_a_locked_skip_and_leaves_a_foreign_file_alone() {
        let scratch = crate::testing::TempDir::new("cache-marker-erase");
        let dir = scratch.path().join("c");
        file::ensure_private_dir(&dir).expect("dir");
        let foreign = dir.join("now-someone-elses.sqlite3");
        std::fs::write(&foreign, b"their notes").expect("write");
        let open_one = dir.join("open.message-cache-h.sqlite3");
        let cache = MessageCache::open(crate::cache::CacheOptions::new(&open_one)).expect("open");
        let stale = dir.join("stale.message-cache-h.sqlite3");
        drop(MessageCache::open(crate::cache::CacheOptions::new(&stale)).expect("make one"));
        let mut sidecar = Sidecar::default();
        for path in [&foreign, &open_one, &stale] {
            sidecar.register(path);
        }
        let (erased, skipped) =
            erase_registered_report(&sidecar, Some(&dir.join("s.sqlite3")), None);
        assert!(erased > 0);
        assert_eq!(
            skipped,
            vec![open_one.clone()],
            "the held file is named as skipped"
        );
        assert_eq!(std::fs::read(&foreign).expect("kept"), b"their notes");
        assert!(
            open_one.exists(),
            "a cache another handle holds is not erased under it"
        );
        assert!(!stale.exists());
        assert!(!file::lock_path(&stale).exists());
        assert_eq!(erase_one_report(&foreign), EraseOne::Foreign);
        assert_eq!(
            erase_one_report(&dir.join("nothing.sqlite3")),
            EraseOne::Absent
        );
        drop(cache);
        assert!(matches!(
            erase_one_report(&open_one),
            EraseOne::Erased(bytes) if bytes > 0
        ));
        assert!(!open_one.exists());
    }

    #[test]
    fn what_is_present_is_counted_as_it_would_be_erased_and_the_open_one_can_be_spared() {
        let scratch = crate::testing::TempDir::new("cache-marker-present");
        let dir = scratch.path().join("c");
        file::ensure_private_dir(&dir).expect("dir");
        let store = dir.join("s.sqlite3");
        let foreign = dir.join("x.message-cache-h.sqlite3");
        std::fs::write(&foreign, b"their notes").expect("write");
        // This store's default cache files, on this host and on an earlier host name.
        let kept = dir.join("s.message-cache-h.sqlite3");
        drop(MessageCache::open(crate::cache::CacheOptions::new(&kept)).expect("make one"));
        let gone = dir.join("s.message-cache-older.sqlite3");
        drop(MessageCache::open(crate::cache::CacheOptions::new(&gone)).expect("make one"));
        // Another store's cache in the same directory: another server's file.
        let neighbour = dir.join("other.message-cache-h.sqlite3");
        drop(MessageCache::open(crate::cache::CacheOptions::new(&neighbour)).expect("make one"));
        let mut sidecar = Sidecar::default();
        sidecar.register(&foreign);
        let both = file::bytes_on_disk(&kept) + file::bytes_on_disk(&gone);
        assert!(both > 0);
        assert_eq!(
            present_bytes(&sidecar, Some(&store)),
            both,
            "a foreign file, or another store's cache, was counted"
        );
        assert_eq!(present_bytes(&Sidecar::default(), None), 0);
        let erased = erase_registered_except(&sidecar, Some(&store), Some(&kept));
        assert!(erased > 0);
        assert!(kept.exists() && !gone.exists() && foreign.exists());
        assert!(neighbour.exists(), "another store's cache was erased");
        let left = file::bytes_on_disk(&kept);
        assert_eq!(erase_registered(&Sidecar::default(), Some(&store)), left);
        assert!(!kept.exists());
        assert!(neighbour.exists(), "another store's cache was erased");
    }
}
