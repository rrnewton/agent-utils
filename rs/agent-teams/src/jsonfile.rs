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

/// Backups kept per file (#856), fixed and beside-entry alike.
const BACKUPS_KEPT: usize = 20;

/// Fixed state files rewritten per event (#856): their backups are bounded
/// in `backups/<stem>/`. Everything else is bounded beside its file, so
/// terminal ledger/outbox pruning still finds entry backups there. Only
/// the append-only `team-log.jsonl` remains unbounded (#856).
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
/// `<name>.<timestamp>` when it exists. [`BOUNDED_FIXED`] backups live in
/// `backups/<stem>/`; all others stay beside their file. Either way a write
/// leaves at most [`BACKUPS_KEPT`] backups of that name, the just-copied
/// one, when one was made, always among them. Key order is preserved by
/// `preserve_order`.
pub fn write_json_atomic(path: &Path, value: &Value) -> DataResult<()> {
    let subdirectory = path
        .file_name()
        .is_some_and(|n| BOUNDED_FIXED.iter().any(|f| n == *f));
    write_json(path, value, subdirectory)
}

/// [`write_json_atomic`] with backups in `backups/<stem>/` regardless of
/// name, for a frequently rewritten per-route file such as link heartbeat
/// state.
pub fn write_json_atomic_bounded(path: &Path, value: &Value) -> DataResult<()> {
    write_json(path, value, true)
}

fn write_json(path: &Path, value: &Value, subdirectory: bool) -> DataResult<()> {
    fs::create_dir_all(parent_dir(path))?;
    if subdirectory {
        migrate_and_prune_backups(path, None);
    }
    if path.exists() {
        let backup = if subdirectory {
            backup_path(path, crate::timeutil::now_unix())
        } else {
            path.with_file_name(format!(
                "{}.{}",
                file_name(path),
                crate::timeutil::now_unix()
            ))
        };
        if subdirectory {
            let copied = fs::create_dir_all(backup.parent().unwrap()).is_ok()
                && fs::copy(path, &backup).is_ok();
            migrate_and_prune_backups(path, copied.then_some(backup.as_path()));
        } else {
            fs::copy(path, &backup)?;
            prune_backups(parent_dir(path), &file_name(path), Some(&backup));
        }
    } else if !subdirectory {
        // Recreated over old strays: bounded at the first write, not the second.
        prune_backups(parent_dir(path), &file_name(path), None);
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

/// The file name of `path`, lossily; empty when it has none.
fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The directory holding `path`; `.` for a bare file name.
fn parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// The subdirectory backup path for a [`BOUNDED_FIXED`] file.
fn backup_path(path: &Path, stamp: i64) -> PathBuf {
    let name = file_name(path);
    parent_dir(path)
        .join("backups")
        .join(name.trim_end_matches(".json"))
        .join(format!("{name}.{stamp}"))
}

/// The stamp of a `<name>.<stamp>` backup, as a key that sorts numerically
/// (digit count, then digits) whatever the stamp's width; `None` for any
/// other file name.
fn backup_stamp(file: &str, name: &str) -> Option<(usize, String)> {
    let stamp = file.strip_prefix(name)?.strip_prefix('.')?;
    if stamp.is_empty() || !stamp.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let digits = stamp.trim_start_matches('0');
    Some((digits.len(), digits.to_owned()))
}

/// Keep the newest [`BACKUPS_KEPT`] regular-file `<name>.<stamp>` backups
/// in `dir`, `keep` (the backup just copied, when there is one) always
/// among them, so a clock step backward never deletes the only copy of the
/// file about to be replaced. A directory or symlink of backup shape is
/// not a backup and is neither counted nor removed. Best-effort: a backup
/// never blocks a write.
fn prune_backups(dir: &Path, name: &str, keep: Option<&Path>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let keep = keep.map(file_name);
    let mut files = Vec::new();
    let mut kept = false;
    for entry in entries.flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        let Some(stamp) = backup_stamp(&file, name) else {
            continue;
        };
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        if keep.as_deref() == Some(file.as_str()) {
            kept = true;
            continue;
        }
        files.push((stamp, file, entry.path()));
    }
    files.sort();
    let room = BACKUPS_KEPT - usize::from(kept);
    for (_, _, old) in files.iter().take(files.len().saturating_sub(room)) {
        let _ = fs::remove_file(old);
    }
}

/// Move stray `<name>.<stamp>` backups into their subdirectory and prune it
/// to the bound (#856), keeping `keep`. Best-effort: a backup never blocks
/// a write.
fn migrate_and_prune_backups(path: &Path, keep: Option<&Path>) {
    let parent = parent_dir(path);
    let name = file_name(path);
    let dir = parent.join("backups").join(name.trim_end_matches(".json"));
    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten() {
            let file = entry.file_name().to_string_lossy().into_owned();
            if backup_stamp(&file, &name).is_some() && entry.file_type().is_ok_and(|t| t.is_file())
            {
                let _ = fs::create_dir_all(&dir);
                let _ = fs::rename(entry.path(), dir.join(file));
            }
        }
    }
    prune_backups(&dir, &name, keep);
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

    fn scratch(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "agent-teams-backups-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    /// Regular-file `<name>.<stamp>` stamps in `dir`, ascending.
    fn backup_stamps(dir: &Path, name: &str) -> Vec<u64> {
        let mut stamps = Vec::new();
        for entry in fs::read_dir(dir).unwrap().flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let file = entry.file_name().to_string_lossy().into_owned();
            let Some(stamp) = file
                .strip_prefix(name)
                .and_then(|rest| rest.strip_prefix('.'))
            else {
                continue;
            };
            if let Ok(stamp) = stamp.parse::<u64>() {
                stamps.push(stamp);
            }
        }
        stamps.sort_unstable();
        stamps
    }

    #[test]
    fn entry_backups_stay_bounded_beside_the_entry() {
        let root = scratch("beside");
        let entry = root.join("msg-1.json");
        fs::write(&entry, "previous-entry").unwrap();
        // The cut falls between 999 and 1000, so lexicographic order
        // would keep the wrong set.
        for stamp in 989..=1018 {
            fs::write(
                root.join(format!("msg-1.json.{stamp}")),
                format!("stamp-{stamp}"),
            )
            .unwrap();
        }
        // Neighbours that are not this entry's regular-file backups.
        fs::write(root.join("msg-10.json.1000"), "other-1000").unwrap();
        fs::write(root.join("msg-10.json.1001"), "other-1001").unwrap();
        fs::write(root.join("msg-1.tmp-0"), "temp").unwrap();
        fs::write(root.join("msg-1.json.12a"), "not-a-stamp").unwrap();
        fs::create_dir(root.join("msg-1.json.999999")).unwrap();
        std::os::unix::fs::symlink("msg-10.json.1000", root.join("msg-1.json.888888")).unwrap();

        write_json_atomic(&entry, &serde_json::json!({"n": 2})).unwrap();

        let stamps = backup_stamps(&root, "msg-1.json");
        assert_eq!(stamps.len(), 20, "{stamps:?}");
        assert_eq!(
            stamps[..19].to_vec(),
            (1000_u64..=1018).collect::<Vec<u64>>()
        );
        assert!(stamps[19] > 1018, "{stamps:?}");
        assert_eq!(
            fs::read_to_string(root.join(format!("msg-1.json.{}", stamps[19]))).unwrap(),
            "previous-entry"
        );
        assert_eq!(
            fs::read_to_string(root.join("msg-1.json.1000")).unwrap(),
            "stamp-1000"
        );
        for (file, contents) in [
            ("msg-10.json.1000", "other-1000"),
            ("msg-10.json.1001", "other-1001"),
            ("msg-1.tmp-0", "temp"),
            ("msg-1.json.12a", "not-a-stamp"),
        ] {
            assert_eq!(fs::read_to_string(root.join(file)).unwrap(), contents);
        }
        assert!(root.join("msg-1.json.999999").is_dir());
        assert!(fs::symlink_metadata(root.join("msg-1.json.888888"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!root.join("backups/msg-1").exists());
        assert_eq!(read_json(&entry).unwrap(), serde_json::json!({"n": 2}));
        let _ = fs::remove_dir_all(root);
    }

    /// Twenty future stamps were planted; the just-copied backup and the
    /// newest nineteen of them are what remains.
    fn check_just_copied_kept(dir: &Path, name: &str, previous: &str) {
        let stamps = backup_stamps(dir, name);
        assert_eq!(stamps.len(), 20, "{stamps:?}");
        assert!(stamps[0] < 9_000_000_000, "{stamps:?}");
        assert_eq!(
            stamps[1..].to_vec(),
            (9_000_000_001_u64..9_000_000_020).collect::<Vec<u64>>()
        );
        assert_eq!(
            fs::read_to_string(dir.join(format!("{name}.{}", stamps[0]))).unwrap(),
            previous
        );
    }

    #[test]
    fn a_write_bounds_strays_and_keeps_its_own_backup() {
        let root = scratch("strays");
        // No main file: an entry recreated over strays is bounded at once.
        let absent = root.join("absent");
        fs::create_dir_all(&absent).unwrap();
        for stamp in 1000..=1029 {
            fs::write(absent.join(format!("msg-1.json.{stamp}")), "{}").unwrap();
        }
        write_json_atomic(&absent.join("msg-1.json"), &serde_json::json!({"n": 1})).unwrap();
        assert_eq!(
            backup_stamps(&absent, "msg-1.json"),
            (1010_u64..=1029).collect::<Vec<u64>>()
        );
        assert_eq!(
            read_json(&absent.join("msg-1.json")).unwrap(),
            serde_json::json!({"n": 1})
        );
        // Future stamps beside an entry never prune the copy just made.
        let future = root.join("future");
        fs::create_dir_all(&future).unwrap();
        fs::write(future.join("msg-1.json"), "previous-entry").unwrap();
        for stamp in 9_000_000_000_u64..9_000_000_020 {
            fs::write(future.join(format!("msg-1.json.{stamp}")), "{}").unwrap();
        }
        write_json_atomic(&future.join("msg-1.json"), &serde_json::json!({"n": 2})).unwrap();
        check_just_copied_kept(&future, "msg-1.json", "previous-entry");
        // The fixed subdirectory arm keeps its own copy the same way.
        let fixed = root.join("fixed");
        fs::create_dir_all(&fixed).unwrap();
        fs::write(fixed.join("seq.json"), "previous-seq").unwrap();
        for stamp in 9_000_000_000_u64..9_000_000_020 {
            fs::write(fixed.join(format!("seq.json.{stamp}")), "{}").unwrap();
        }
        write_json_atomic(&fixed.join("seq.json"), &serde_json::json!({"seq": 2})).unwrap();
        assert!(backup_stamps(&fixed, "seq.json").is_empty());
        check_just_copied_kept(&fixed.join("backups/seq"), "seq.json", "previous-seq");
        let _ = fs::remove_dir_all(root);
    }
}
