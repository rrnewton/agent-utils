//! JSON file handling per design section 6.1: versioned `schema`, `comment`/`notes`
//! preserved by machine rewrites, atomic writes, and permission checks.

use serde_json::{Map, Value};
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// An error reading or validating a data file, with a stable machine-readable code.
#[derive(Debug)]
pub struct DataError {
    /// Stable code such as `schema`, `permissions`, `parse`, `io`.
    pub code: &'static str,
    /// Human-readable detail.
    pub message: String,
}

impl DataError {
    /// Build an error.
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        DataError {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for DataError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for DataError {}

impl From<serde_json::Error> for DataError {
    fn from(err: serde_json::Error) -> Self {
        DataError::new("parse", err.to_string())
    }
}

impl From<io::Error> for DataError {
    fn from(err: io::Error) -> Self {
        DataError::new("io", err.to_string())
    }
}

/// Result alias for data-file operations.
pub type DataResult<T> = Result<T, DataError>;

/// Refuse a file that group or others may write (section 6.1).
pub fn check_permissions(path: &Path) -> DataResult<()> {
    let mode = fs::metadata(path)?.permissions().mode();
    if mode & 0o022 != 0 {
        return Err(DataError::new(
            "permissions",
            format!(
                "{} is writable by group or others (mode {:o}); routing data must not be",
                path.display(),
                mode & 0o777
            ),
        ));
    }
    Ok(())
}

/// Read and parse a JSON file, checking permissions first.
pub fn read_json(path: &Path) -> DataResult<Value> {
    check_permissions(path)?;
    let text = fs::read_to_string(path)?;
    serde_json::from_str(&text)
        .map_err(|e| DataError::new("parse", format!("{}: {e}", path.display())))
}

/// Check the `schema` field: `agent-teams-<kind>/v<major>`; an unknown major is refused.
pub fn check_schema(value: &Value, kind: &str, path: &Path) -> DataResult<()> {
    let expected = format!("agent-teams-{kind}/v1");
    match value.get("schema").and_then(Value::as_str) {
        Some(s) if s == expected => Ok(()),
        Some(s) => Err(DataError::new(
            "schema",
            format!("{}: schema {s:?}, expected {expected:?}", path.display()),
        )),
        None => Err(DataError::new(
            "schema",
            format!("{}: no schema field, expected {expected:?}", path.display()),
        )),
    }
}

/// Keys an object of this kind may carry; used for unknown-key warnings (section 6.1).
pub fn unknown_keys<'a>(obj: &'a Map<String, Value>, known: &[&str]) -> Vec<&'a str> {
    obj.keys()
        .map(String::as_str)
        .filter(|k| !known.contains(k) && *k != "comment" && *k != "notes")
        .collect()
}

/// Fixed state files rewritten per event (#856): their backups are bounded
/// in `backups/<stem>/`. Per-entry files in collections are not listed;
/// their backups stay beside the entry (terminal ledger/outbox pruning
/// finds theirs; stuck entries and rare notices/keys are #856's remainder).
const BOUNDED_FIXED: &[&str] = &[
    "seq.json",
    "alarms.json",
    "quarantine.json",
    "peers.json",
    "body-hash-warnings.json",
    "unparseable-delivered.json",
    "declaration.json",
];

/// Write JSON atomically: two-space indent, trailing newline, previous file kept as
/// `<name>.<timestamp>` beside it when it exists, except [`BOUNDED_FIXED`]
/// files, whose backups live bounded in `backups/<stem>/`. Key order is
/// preserved by `preserve_order`.
pub fn write_json_atomic(path: &Path, value: &Value) -> DataResult<()> {
    let bounded = path
        .file_name()
        .is_some_and(|n| BOUNDED_FIXED.iter().any(|f| n == *f));
    write_json(path, value, bounded)
}

/// [`write_json_atomic`] with bounded backups regardless of name, for a
/// frequently rewritten per-route file such as link heartbeat state.
pub fn write_json_atomic_bounded(path: &Path, value: &Value) -> DataResult<()> {
    write_json(path, value, true)
}

fn write_json(path: &Path, value: &Value, bounded: bool) -> DataResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if bounded {
        migrate_and_prune_backups(path);
    }
    if path.exists() {
        let backup = if bounded {
            backup_path(path, crate::timeutil::now_unix())
        } else {
            path.with_file_name(format!(
                "{}.{}",
                path.file_name()
                    .map(|n| n.to_string_lossy())
                    .unwrap_or_default(),
                crate::timeutil::now_unix()
            ))
        };
        if bounded {
            if fs::create_dir_all(backup.parent().unwrap()).is_ok() {
                let _ = fs::copy(path, &backup);
            }
            migrate_and_prune_backups(path);
        } else {
            fs::copy(path, &backup)?;
        }
    }
    let mut text =
        serde_json::to_string_pretty(value).map_err(|e| DataError::new("io", e.to_string()))?;
    text.push('\n');
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&tmp, text)?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644))?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// The bounded backup path for a [`BOUNDED_FIXED`] file.
fn backup_path(path: &Path, stamp: i64) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.parent()
        .unwrap_or(Path::new("."))
        .join("backups")
        .join(name.trim_end_matches(".json"))
        .join(format!("{name}.{stamp}"))
}

/// Move stray `<name>.<stamp>` backups into their subdirectory and keep
/// only the newest 20 (#856). Best-effort: a backup never blocks a write.
fn migrate_and_prune_backups(path: &Path) {
    let Some(parent) = path.parent() else { return };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dir = parent.join("backups").join(name.trim_end_matches(".json"));
    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten() {
            let file = entry.file_name().to_string_lossy().into_owned();
            if file
                .strip_prefix(&format!("{name}."))
                .is_some_and(|x| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit()))
            {
                let _ = fs::create_dir_all(&dir);
                let _ = fs::rename(entry.path(), dir.join(file));
            }
        }
    }
    if let Ok(entries) = fs::read_dir(&dir) {
        let mut files: Vec<_> = entries
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .strip_prefix(&format!("{name}."))
                    .is_some_and(|x| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit()))
            })
            .collect();
        files.sort_by_key(|e| e.file_name());
        for old in files.iter().take(files.len().saturating_sub(20)) {
            let _ = fs::remove_file(old.path());
        }
    }
}

/// Create `path` and any missing parents as directories private to the caller (mode 0700),
/// whatever the umask, and make `path` itself private if it already exists and only its owner
/// can write to it. One that group or others can write to is refused: someone else may have put
/// files in it. A hook inbox made with the usual 022 umask would be readable by everyone.
pub fn create_private_dir_all(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        return Err(io::Error::other(format!(
            "not a directory: {}",
            path.display()
        )));
    }
    let mode = metadata.permissions().mode() & 0o777;
    if mode & 0o022 != 0 {
        return Err(io::Error::other(format!(
            "{} has mode {mode:03o}, writable by group or others; check that every file in it \
             is yours, then run: chmod 700 {}",
            path.display(),
            path.display()
        )));
    }
    if mode != 0o700 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Write a file, mode 0600 whatever the umask, only if it does not exist (`O_EXCL`); returns
/// false when it already did.
pub fn write_new(path: &Path, contents: &[u8]) -> io::Result<bool> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(mut file) => {
            file.write_all(contents)?;
            file.sync_all()?;
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

/// Read a JSON file if present; `None` when absent.
pub fn read_json_opt(path: &Path) -> DataResult<Option<Value>> {
    if !path.exists() {
        return Ok(None);
    }
    Ok(Some(read_json(path)?))
}

/// Expand a leading `~/` against `$HOME`.
pub fn expand_home(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(path)
}

/// Create a file with complete contents or not at all: write a temp file,
/// then `link()` it into place. A crash can never leave a truncated file at
/// the final path (a truncated ledger claim would brick its ID).
pub fn write_new_atomic(path: &Path, contents: &[u8]) -> io::Result<bool> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or(Path::new("."));
    // Unique per call across processes and PID namespaces (#2566
    // review): create_new with a time-and-counter suffix, retrying on
    // a clash, so two writers never truncate each other's temp.
    let mut tmp = PathBuf::new();
    let mut file = None;
    for _ in 0..100 {
        tmp = dir.join(format!(
            ".tmp-{}-{}-{}-{}",
            std::process::id(),
            contents.len(),
            crate::timeutil::now_unix_ms(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(opened) => {
                file = Some(opened);
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    let mut file =
        file.ok_or_else(|| io::Error::new(io::ErrorKind::AlreadyExists, "no free temp name"))?;
    let written = (|| -> io::Result<()> {
        file.write_all(contents)?;
        file.sync_all()
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    drop(file);
    match fs::hard_link(&tmp, path) {
        Ok(()) => {
            let _ = fs::remove_file(&tmp);
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(&tmp);
            Ok(false)
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

#[cfg(test)]
mod backup_tests {
    use super::*;
    #[test]
    fn backups_migrate_and_stay_bounded() {
        let root = std::env::temp_dir().join(format!("agent-teams-backups-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        for n in 0..30 {
            fs::write(root.join(format!("seq.json.{}", 1000 + n)), "{}").unwrap();
        }
        let path = root.join("seq.json");
        write_json_atomic(&path, &serde_json::json!({"seq": 1})).unwrap();
        write_json_atomic(&path, &serde_json::json!({"seq": 2})).unwrap();
        assert_eq!(fs::read_dir(root.join("backups/seq")).unwrap().count(), 20);
        assert!(!fs::read_dir(&root)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("seq.json.")));
        // A fixed relay file is bounded the same way.
        fs::write(root.join("alarms.json.1000"), "{}").unwrap();
        write_json_atomic(&root.join("alarms.json"), &serde_json::json!({})).unwrap();
        assert!(root.join("backups/alarms/alarms.json.1000").exists());
        // A per-entry backup stays beside its entry for entry pruning.
        let entry = root.join("entry-1.json");
        write_json_atomic(&entry, &serde_json::json!({"n": 1})).unwrap();
        write_json_atomic(&entry, &serde_json::json!({"n": 2})).unwrap();
        assert!(fs::read_dir(&root)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("entry-1.json.")));
        assert!(!root.join("backups/entry-1").exists());
        // Opt-in bounded: link heartbeat strays migrate and stay bounded.
        for n in 0..30 {
            fs::write(root.join(format!("route.json.{}", 1000 + n)), "{}").unwrap();
        }
        write_json_atomic_bounded(&root.join("route.json"), &serde_json::json!({})).unwrap();
        assert_eq!(
            fs::read_dir(root.join("backups/route")).unwrap().count(),
            20
        );
        let _ = fs::remove_dir_all(root);
    }
}
