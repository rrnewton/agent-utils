//! Pure worktrees-image core (P8, mu-rsimg, unwired until dispatch).
//!
//! Mirrors the testable half of Python `worktreesimage.py`: settings
//! validation (`settings_from_obj`), mount classification
//! (`classify_mount`), the migration `listing_signature`, and the
//! `.worktrees-image.json` bind records. Privileged btrfs/mount
//! operations stay behind a runner seam in the writer step; nothing
//! here runs sudo, mounts, or touches a live image.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::image_mounts::MountEntry;

pub(crate) const SCHEMA: &str = "wrkslots-worktrees-image/v1";
pub(crate) const MIN_SIZE_BYTES: i64 = 1_073_741_824;
pub(crate) const IMAGE_MOUNT_NAME: &str = ".slots-image";
pub(crate) const EDEN_BACKING_SUBDIR: &str = ".eden-backing";
pub(crate) const RECORD_NAME: &str = ".worktrees-image.json";

pub(crate) const MOUNTED: &str = "mounted";
pub(crate) const NOT_MOUNTED: &str = "not-mounted";
pub(crate) const WRONG_MOUNT: &str = "wrong-mount";
pub(crate) const NOT_EMPTY_UNMOUNTED: &str = "not-empty-unmounted";
pub(crate) const MISSING: &str = "missing";

/// Configuration for the project worktrees image, mirroring
/// Python `WorktreesImageSettings`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorktreesImageSettings {
    pub(crate) relative_path: String,
    pub(crate) size_bytes: i64,
    pub(crate) filesystem: String,
    pub(crate) mount: String,
    pub(crate) slot_quota_bytes: Option<i64>,
    pub(crate) machines: Option<Vec<String>>,
    pub(crate) mount_at: String,
    pub(crate) quota_mode: String,
    pub(crate) eden_backing_repos: Option<Vec<(String, String)>>,
}

impl WorktreesImageSettings {
    pub(crate) fn eden_backing_repo(&self) -> Option<&str> {
        match &self.eden_backing_repos {
            Some(entries) if entries.len() == 1 => Some(entries[0].0.as_str()),
            _ => None,
        }
    }
}

impl WorktreesImageSettings {
    pub(crate) fn image_file(&self, root: &Path) -> PathBuf {
        root.join(&self.relative_path)
    }

    pub(crate) fn direct(&self) -> bool {
        self.mount_at == "worktrees_dir"
    }

    /// The mount point under the configured layout, mirroring
    /// Python `mount_point`: beside control for binds, or the
    /// slots directory itself when direct.
    pub(crate) fn mount_point(&self, control: &Path, worktrees: &Path) -> PathBuf {
        if self.direct() {
            worktrees.to_path_buf()
        } else {
            image_mount_dir(control)
        }
    }

    /// Whether this section applies on the host named `machine`,
    /// mirroring Python `WorktreesImageSettings.applies_on`.
    pub(crate) fn applies_on(&self, machine: &str) -> bool {
        self.machines
            .as_ref()
            .is_none_or(|machines| machines.iter().any(|name| name == machine))
    }

    /// Why this section is skipped on `machine`, or None when it
    /// applies, with Python `_parse_worktrees_image`'s exact text.
    pub(crate) fn skipped_reason(&self, machine: &str) -> Option<String> {
        if self.applies_on(machine) {
            return None;
        }
        let named = self
            .machines
            .as_ref()
            .map(|machines| machines.join(", "))
            .unwrap_or_default();
        Some(format!(
            "configuration.worktrees_image applies on machines [{named}] only; this host is {machine}"
        ))
    }
}

/// The one host-scope decision, mirroring Python
/// `_parse_worktrees_image`: validate on every host, then return
/// the settings for this host or `(None, skip reason)`. A section
/// whose image path lives inside the slots directory it mounts is
/// refused before the scope decision, as in the oracle.
pub(crate) fn parse_worktrees_image(
    value: Option<&Value>,
    root: &Path,
    worktrees: &Path,
    machine: &str,
) -> Result<(Option<WorktreesImageSettings>, Option<String>), String> {
    let Some(value) = value else {
        return Ok((None, None));
    };
    let settings = settings_from_obj(value)?;
    let image = crate::image_mounts::normalize_absolute(&settings.image_file(root));
    let slots = crate::image_mounts::normalize_absolute(worktrees);
    if image.starts_with(&slots) {
        return Err(
            "configuration.worktrees_image.path must live outside the slots directory it mounts"
                .to_string(),
        );
    }
    if let Some(reason) = settings.skipped_reason(machine) {
        return Ok((None, Some(reason)));
    }
    Ok((Some(settings), None))
}

/// A JSON value the way Python's `!r` spells it.
pub(crate) fn py_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(text) => crate::storage_state::py_repr(text),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(py_repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(items) => format!(
            "{{{}}}",
            items
                .iter()
                .map(|(key, item)| format!(
                    "{}: {}",
                    crate::storage_state::py_repr(key),
                    py_repr(item)
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => other.to_string(),
    }
}

/// Validate one `worktrees_image` section, mirroring Python
/// `settings_from_obj` with its error strings.
pub(crate) fn settings_from_obj(value: &Value) -> Result<WorktreesImageSettings, String> {
    let Some(map) = value.as_object() else {
        return Err("configuration.worktrees_image must be a mapping".to_string());
    };
    let known = [
        "path",
        "size_bytes",
        "fs",
        "mount",
        "slot_quota_bytes",
        "machines",
        "mount_at",
        "quota_mode",
        "eden_backing_repo",
    ];
    let mut unknown: Vec<&String> = map
        .keys()
        .filter(|key| !known.contains(&key.as_str()))
        .collect();
    unknown.sort();
    if !unknown.is_empty() {
        let names: Vec<&str> = unknown.iter().map(|key| key.as_str()).collect();
        return Err(format!(
            "configuration.worktrees_image has unknown keys: {}",
            names.join(", ")
        ));
    }
    let raw_path = map.get("path").and_then(Value::as_str).unwrap_or_default();
    if raw_path.trim().is_empty() {
        return Err("configuration.worktrees_image.path must be a non-empty string".to_string());
    }
    let candidate = Path::new(raw_path);
    if candidate.is_absolute() || candidate.components().any(|part| part.as_os_str() == "..") {
        return Err(
            "configuration.worktrees_image.path must be a project-relative path without '..'"
                .to_string(),
        );
    }
    let size = map.get("size_bytes").and_then(Value::as_i64);
    if size.map(|value| value < MIN_SIZE_BYTES).unwrap_or(true) {
        return Err(format!(
            "configuration.worktrees_image.size_bytes must be an integer of at least {MIN_SIZE_BYTES}"
        ));
    }
    let filesystem = map.get("fs").and_then(Value::as_str).unwrap_or("btrfs");
    if filesystem != "btrfs" {
        return Err(format!(
            "configuration.worktrees_image.fs must be one of btrfs, not {}",
            py_repr(&json!(filesystem))
        ));
    }
    let mount = map.get("mount").and_then(Value::as_str).unwrap_or("kernel");
    if mount == "fuse" {
        return Err(
            "configuration.worktrees_image.mount 'fuse' is unavailable: btrfs has no unprivileged FUSE driver (no fuse2fs equivalent); use 'kernel' with passwordless sudo, or do not enable worktrees_image on this host"
                .to_string(),
        );
    }
    if !matches!(mount, "kernel" | "auto") {
        return Err(format!(
            "configuration.worktrees_image.mount must be one of kernel, auto, not {}",
            py_repr(&json!(mount))
        ));
    }
    let quota = map.get("slot_quota_bytes");
    if let Some(quota) = quota.filter(|value| !value.is_null()) {
        if quota.as_i64().map(|value| value < 1).unwrap_or(true) {
            return Err(
                "configuration.worktrees_image.slot_quota_bytes must be a positive integer"
                    .to_string(),
            );
        }
    }
    let mount_at = map
        .get("mount_at")
        .and_then(Value::as_str)
        .unwrap_or("binds");
    if !matches!(mount_at, "binds" | "worktrees_dir") {
        return Err(format!(
            "configuration.worktrees_image.mount_at must be one of binds, worktrees_dir, not {}",
            py_repr(&json!(mount_at))
        ));
    }
    let quota_mode = map
        .get("quota_mode")
        .and_then(Value::as_str)
        .unwrap_or("simple");
    if !matches!(quota_mode, "simple" | "full") {
        return Err(format!(
            "configuration.worktrees_image.quota_mode must be one of simple, full, not {}",
            py_repr(&json!(quota_mode))
        ));
    }
    // Validated on every host, named or not: a malformed scope
    // must never silently read as applies-everywhere or nowhere.
    let machines = match map.get("machines") {
        // The normalized config spells an absent scope as null.
        None | Some(Value::Null) => None,
        Some(value) => {
            let Some(names) = value.as_array() else {
                return Err(
                    "configuration.worktrees_image.machines must be a non-empty list of unique non-empty machine names"
                        .to_string(),
                );
            };
            let mut parsed: Vec<String> = Vec::new();
            for name in names {
                let Some(name) = name.as_str() else {
                    return Err(
                        "configuration.worktrees_image.machines must be a non-empty list of unique non-empty machine names"
                            .to_string(),
                    );
                };
                if name.trim().is_empty() || parsed.iter().any(|seen| seen == name) {
                    return Err(
                        "configuration.worktrees_image.machines must be a non-empty list of unique non-empty machine names"
                            .to_string(),
                    );
                }
                parsed.push(name.to_string());
            }
            if parsed.is_empty() {
                return Err(
                    "configuration.worktrees_image.machines must be a non-empty list of unique non-empty machine names"
                        .to_string(),
                );
            }
            Some(parsed)
        }
    };
    let eden_backing_repos = match map.get("eden_backing_repo") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_eden_backing(value)?),
    };
    Ok(WorktreesImageSettings {
        relative_path: raw_path.replace('\\', "/"),
        size_bytes: size.unwrap_or_default(),
        filesystem: filesystem.to_string(),
        mount: mount.to_string(),
        slot_quota_bytes: quota.and_then(Value::as_i64),
        machines,
        mount_at: mount_at.to_string(),
        quota_mode: quota_mode.to_string(),
        eden_backing_repos,
    })
}

fn eden_backing_name_invalid(name: &str) -> bool {
    name.is_empty()
        || name.trim() != name
        || name.contains('/')
        || matches!(name, "." | ".." | "validate")
        || name.chars().any(char::is_whitespace)
}

pub(crate) fn parse_eden_backing(value: &Value) -> Result<Vec<(String, String)>, String> {
    let invalid = |what: &str| format!("configuration.worktrees_image.eden_backing_repo {what}");
    let mut pairs: Vec<(String, String)> = Vec::new();
    match value {
        Value::String(name) => pairs.push((name.clone(), name.clone())),
        Value::Array(items) => {
            for item in items {
                let Some(name) = item.as_str() else {
                    return Err(invalid(
                        "must be one plain directory name, a non-empty list of names, or a non-empty map of name to relative path",
                    ));
                };
                pairs.push((name.to_string(), name.to_string()));
            }
        }
        Value::Object(map) => {
            for (name, suffix) in map {
                let Some(suffix) = suffix.as_str() else {
                    return Err(invalid(
                        "paths must be non-empty relative paths under .eden-backing/",
                    ));
                };
                pairs.push((name.clone(), suffix.to_string()));
            }
        }
        _ => {}
    }
    if pairs.is_empty() {
        return Err(invalid(
            "must be one plain directory name, a non-empty list of names, or a non-empty map of name to relative path",
        ));
    }
    validate_eden_backing_pairs(&pairs)?;
    Ok(pairs)
}

/// The name and suffix rules both Eden backing readers share, once
/// each has turned its own spelling into pairs.
fn validate_eden_backing_pairs(pairs: &[(String, String)]) -> Result<(), String> {
    let invalid = |what: &str| format!("configuration.worktrees_image.eden_backing_repo {what}");
    let mut seen = std::collections::BTreeSet::new();
    for (name, suffix) in pairs {
        if eden_backing_name_invalid(name) {
            return Err(invalid(
                "names must be plain directory names (no path separators, spaces, or 'validate')",
            ));
        }
        if !seen.insert(name.clone()) {
            return Err(format!(
                "configuration.worktrees_image.eden_backing_repo has a duplicate name: {name:?}"
            ));
        }
        let parts: Vec<&str> = suffix.split('/').collect();
        if suffix.is_empty()
            || suffix.trim() != suffix.as_str()
            || suffix.contains('\\')
            || suffix.starts_with('/')
            || parts
                .iter()
                .any(|part| part.is_empty() || *part == "." || *part == "..")
            || parts[0] == "validate"
        {
            return Err(invalid(
                "paths must be normalized relative paths under .eden-backing/ (no absolute paths, '..', or 'validate')",
            ));
        }
    }
    Ok(())
}

/// Read a `worktrees_image` section `load_config` already
/// normalized, where `eden_backing_repo` is a list of
/// `[name, suffix]` pairs or null.
///
/// This stays separate from [`settings_from_obj`] because the raw
/// parser has to refuse that spelling, as Python's does. The pairs
/// also aren't round-tripped through a map, since that would lose
/// the order an unsorted list configured.
pub(crate) fn settings_from_normalized_obj(
    value: &Value,
) -> Result<WorktreesImageSettings, String> {
    let Some(map) = value.as_object() else {
        return settings_from_obj(value);
    };
    let mut rest = map.clone();
    let eden = rest.remove("eden_backing_repo");
    let mut settings = settings_from_obj(&Value::Object(rest))?;
    settings.eden_backing_repos = match eden {
        None | Some(Value::Null) => None,
        Some(value) => {
            let malformed = || {
                "internal error: normalized configuration.worktrees_image.eden_backing_repo must be null or a non-empty list of [name, suffix] string pairs"
                    .to_string()
            };
            let Some(items) = value.as_array().filter(|items| !items.is_empty()) else {
                return Err(malformed());
            };
            let mut pairs = Vec::new();
            for item in items {
                let Some(pair) = item.as_array() else {
                    return Err(malformed());
                };
                let [Value::String(name), Value::String(suffix)] = pair.as_slice() else {
                    return Err(malformed());
                };
                pairs.push((name.clone(), suffix.clone()));
            }
            validate_eden_backing_pairs(&pairs)?;
            Some(pairs)
        }
    };
    Ok(settings)
}

/// Classify the slots directory's mount state from an injected
/// mount table, mirroring Python `classify_mount`.
pub(crate) fn classify_mount(
    slots_dir: &Path,
    entries: &[MountEntry],
    slots_dir_exists: bool,
    slots_dir_empty: bool,
) -> &'static str {
    if !slots_dir_exists {
        return MISSING;
    }
    let target = crate::image_mounts::normalize_absolute(slots_dir);
    let top = entries
        .iter()
        .rev()
        .find(|entry| crate::image_mounts::normalize_absolute(&entry.mount_point) == target);
    let Some(top) = top else {
        return if slots_dir_empty {
            NOT_MOUNTED
        } else {
            NOT_EMPTY_UNMOUNTED
        };
    };
    if top.fstype != "btrfs" {
        return WRONG_MOUNT;
    }
    MOUNTED
}

pub(crate) fn image_mount_dir(control: &Path) -> PathBuf {
    control.join(IMAGE_MOUNT_NAME)
}

pub(crate) fn record_path(control: &Path) -> PathBuf {
    control.join(RECORD_NAME)
}

/// One slot's recorded bind, mirroring Python `BindRecord`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BindRecord {
    pub(crate) subvolume: String,
    pub(crate) mount_id: Option<i64>,
    pub(crate) target: Option<String>,
}

/// Load `.worktrees-image.json`, accepting the earlier string form,
/// mirroring Python `load_bind_records`.
pub(crate) fn load_bind_records(control: &Path) -> Result<BTreeMap<String, BindRecord>, String> {
    let path = record_path(control);
    if !path.is_file() {
        return Ok(BTreeMap::new());
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read worktrees image record {path:?}: {error}"))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| format!("cannot read worktrees image record {path:?}: {error}"))?;
    let Some(binds) = value.get("binds").and_then(Value::as_object) else {
        return Err(format!(
            "malformed worktrees image record: {}",
            path.display()
        ));
    };
    let mut records = BTreeMap::new();
    for (slot, item) in binds {
        if let Some(subvolume) = item.as_str() {
            records.insert(
                slot.clone(),
                BindRecord {
                    subvolume: subvolume.to_string(),
                    mount_id: None,
                    target: None,
                },
            );
        } else if let Some(subvolume) = item.get("subvolume").and_then(Value::as_str) {
            records.insert(
                slot.clone(),
                BindRecord {
                    subvolume: subvolume.to_string(),
                    mount_id: item.get("mount_id").and_then(Value::as_i64),
                    target: item
                        .get("target")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                },
            );
        } else {
            return Err(format!(
                "malformed worktrees image record: {}",
                path.display()
            ));
        }
    }
    Ok(records)
}

pub(crate) const RECORD_LOCK_NAME: &str = ".worktrees-image.json.lock";

fn write_bind_records_locked(
    control: &Path,
    records: &BTreeMap<String, BindRecord>,
) -> Result<(), String> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NONCE: AtomicU64 = AtomicU64::new(0);
    let path = record_path(control);
    let nonce = format!(
        "{}.{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0),
        NONCE.fetch_add(1, Ordering::Relaxed)
    );
    let temporary = control.join(format!(
        "{RECORD_NAME}.tmp.{}.{}",
        std::process::id(),
        nonce
    ));
    let binds: serde_json::Map<String, Value> = records
        .iter()
        .map(|(slot, record)| {
            (
                slot.clone(),
                json!({
                    "subvolume": record.subvolume,
                    "mount_id": record.mount_id,
                    "target": record.target,
                }),
            )
        })
        .collect();
    let payload = json!({ "binds": binds });
    let text = format!(
        "{}\n",
        serde_json::to_string_pretty(&crate::batch_text::sort_keys(&payload)).unwrap_or_default()
    );
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|error| format!("cannot write worktrees image record {temporary:?}: {error}"))?;
    if let Err(error) = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
    {
        let _ = std::fs::remove_file(&temporary);
        return Err(format!(
            "cannot write worktrees image record {temporary:?}: {error}"
        ));
    }
    drop(file);
    if let Err(error) = std::fs::rename(&temporary, &path) {
        let _ = std::fs::remove_file(&temporary);
        return Err(format!(
            "cannot replace worktrees image record {path:?}: {error}"
        ));
    }
    std::fs::File::open(control)
        .and_then(|dir| dir.sync_all())
        .map_err(|error| format!("cannot sync worktrees image directory {control:?}: {error}"))
}

/// The only bind-record mutation path, mirroring Python
/// `_update_bind_records`: hold the one flock, load, mutate, and
/// write only if something changed. Mounts stay outside the lock.
pub(crate) fn update_bind_records(
    control: &Path,
    mutate: impl FnOnce(BTreeMap<String, BindRecord>) -> BTreeMap<String, BindRecord>,
) -> Result<BTreeMap<String, BindRecord>, String> {
    let _ = std::fs::create_dir_all(control);
    let lock_path = control.join(RECORD_LOCK_NAME);
    let _lock = crate::ensure_states::acquire_lock(&lock_path, &lock_path)?;
    let before = load_bind_records(control)?;
    let after = mutate(before.clone());
    if after != before {
        write_bind_records_locked(control, &after)?;
    }
    Ok(after)
}

/// Persist bind records atomically beside the registry, under the
/// same records flock as every other bind-record writer.
pub(crate) fn save_bind_records(
    control: &Path,
    records: &BTreeMap<String, BindRecord>,
) -> Result<(), String> {
    let replacement = records.clone();
    update_bind_records(control, move |_| replacement)?;
    Ok(())
}

/// Sorted `(path, kind, size, mode, proof)` for every migratable
/// entry under a temp/fixture tree, mirroring Python
/// `listing_signature`: proof is the link target for a symlink and
/// the SHA-256 of the contents for a file. Special files skipped.
pub(crate) fn listing_signature(root: &Path) -> Vec<(String, String, u64, u32, String)> {
    use std::os::unix::fs::MetadataExt as _;
    let mut signature = Vec::new();
    fn content_hash(path: &Path) -> String {
        use sha2::{Digest, Sha256};
        use std::io::Read as _;
        let mut digest = Sha256::new();
        if let Ok(mut file) = std::fs::File::open(path) {
            let mut buffer = vec![0_u8; 1024 * 1024];
            loop {
                match file.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => digest.update(&buffer[..count]),
                }
            }
        }
        format!("{:x}", digest.finalize())
    }
    fn walk(
        root: &Path,
        current: &Path,
        out: &mut Vec<(String, String, u64, u32, String)>,
        hash: &dyn Fn(&Path) -> String,
    ) {
        let Ok(entries) = std::fs::read_dir(current) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        paths.sort();
        for entry in paths {
            let relative = entry
                .strip_prefix(root)
                .unwrap_or(&entry)
                .to_string_lossy()
                .replace('\\', "/");
            let Ok(meta) = entry.symlink_metadata() else {
                continue;
            };
            let mode = meta.mode() & 0o7777;
            let kind = meta.file_type();
            if kind.is_symlink() {
                let proof = std::fs::read_link(&entry)
                    .map(|target| target.to_string_lossy().into_owned())
                    .unwrap_or_default();
                out.push((relative, "link".to_string(), 0, mode, proof));
            } else if kind.is_dir() {
                out.push((relative.clone(), "dir".to_string(), 0, mode, String::new()));
                walk(root, &entry, out, hash);
            } else if kind.is_file() {
                out.push((relative, "file".to_string(), meta.len(), mode, hash(&entry)));
            }
        }
    }
    walk(root, root, &mut signature, &content_hash);
    signature.sort();
    signature
}

/// Sorted `(checkout, HEAD, status)` per Git checkout under root,
/// mirroring Python `git_state_signature` (status with
/// `--untracked-files=no`, both reads `--no-optional-locks`).
pub(crate) fn git_state_signature(root: &Path) -> Vec<(String, String, String)> {
    let mut states = Vec::new();
    fn git_value(directory: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("--no-optional-locks")
            .arg("-C")
            .arg(directory)
            .args(args)
            .output();
        match output {
            Ok(out) if out.status.success() => {
                String::from_utf8_lossy(&out.stdout).trim().to_string()
            }
            Ok(out) => {
                let text = if out.stderr.is_empty() {
                    String::from_utf8_lossy(&out.stdout).trim().to_string()
                } else {
                    String::from_utf8_lossy(&out.stderr).trim().to_string()
                };
                format!("unreadable: {text}")
            }
            Err(error) => format!("unreadable: {error}"),
        }
    }
    fn walk(root: &Path, current: &Path, out: &mut Vec<(String, String, String)>) {
        let Ok(entries) = std::fs::read_dir(current) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        paths.sort();
        let has_git = paths
            .iter()
            .any(|path| path.file_name().map(|name| name == ".git").unwrap_or(false));
        if has_git {
            let relative = current
                .strip_prefix(root)
                .unwrap_or(current)
                .to_string_lossy()
                .replace('\\', "/");
            let relative = if relative.is_empty() {
                ".".to_string()
            } else {
                relative
            };
            out.push((
                relative,
                git_value(current, &["rev-parse", "HEAD"]),
                git_value(
                    current,
                    &["status", "--porcelain=v1", "--untracked-files=no"],
                ),
            ));
        }
        for entry in paths {
            let is_git = entry
                .file_name()
                .map(|name| name == ".git")
                .unwrap_or(false);
            if !is_git
                && entry.is_dir()
                && !entry
                    .symlink_metadata()
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(false)
            {
                walk(root, &entry, out);
            }
        }
    }
    walk(root, root, &mut states);
    states.sort();
    states
}

// ------------------------------------------------------------- ops (S6)
//
// Privileged btrfs/mount argv construction, mirroring Python
// `worktreesimage._run` (`sudo -n` prefix, failure string naming the
// whole command). Effects go through `image_ops::PrivilegedRunner`;
// tests use a recording fake and no command ever runs here.

use crate::image_ops::{CommandSpec, PrivilegedRunner};
use std::time::Duration;

fn sudo_argv(argv: &[String]) -> Vec<String> {
    let mut out = vec!["sudo".to_string(), "-n".to_string()];
    out.extend(argv.iter().cloned());
    out
}

fn spec(argv: Vec<String>) -> CommandSpec {
    CommandSpec::new(argv, Duration::from_secs(120))
}

/// Run specs in order through the runner, mirroring Python `_run`'s
/// failure: `"<whole command> failed: <stderr or stdout>"`.
pub(crate) fn run_sequence(
    runner: &impl PrivilegedRunner,
    specs: &[CommandSpec],
) -> Result<Vec<String>, String> {
    let mut stdouts = Vec::new();
    for item in specs {
        let outcome = runner.run(item)?;
        if outcome.returncode != 0 {
            let detail = if outcome.stderr.trim().is_empty() {
                outcome.stdout.trim()
            } else {
                outcome.stderr.trim()
            };
            return Err(format!("{} failed: {detail}", item.argv.join(" ")));
        }
        stdouts.push(outcome.stdout);
    }
    Ok(stdouts)
}

/// The format steps of `create_image` (the caller creates the
/// zero-byte file first and truncates after NOCOW, as the oracle's
/// load-bearing order requires): `chattr +C`, then `mkfs.btrfs`.
pub(crate) fn create_format_plan(image_file: &Path) -> Vec<CommandSpec> {
    let file = image_file.to_string_lossy().into_owned();
    vec![
        spec(vec!["chattr".to_string(), "+C".to_string(), file.clone()]),
        spec(sudo_argv(&[
            "mkfs.btrfs".to_string(),
            "-f".to_string(),
            "-m".to_string(),
            "single".to_string(),
            "-d".to_string(),
            "single".to_string(),
            "-L".to_string(),
            "wrkslots-worktrees".to_string(),
            file,
        ])),
    ]
}

/// Whether mounting may proceed, mirroring `mount_image`'s refusals.
pub(crate) fn mount_refusal(state: &str, mount_point: &Path) -> Option<String> {
    match state {
        MOUNTED => None,
        WRONG_MOUNT | NOT_EMPTY_UNMOUNTED => Some(format!(
            "refusing to mount over {}: state is {state}; inspect the directory and any existing mount first",
            mount_point.display()
        )),
        _ => None,
    }
}

/// The mount steps: `mount -o loop,...` then `btrfs quota enable`.
pub(crate) fn mount_plan(image_file: &Path, mount_point: &Path) -> Vec<CommandSpec> {
    let point = mount_point.to_string_lossy().into_owned();
    vec![
        spec(sudo_argv(&[
            "mount".to_string(),
            "-o".to_string(),
            "loop,compress=zstd:3,noatime".to_string(),
            image_file.to_string_lossy().into_owned(),
            point.clone(),
        ])),
        spec(sudo_argv(&[
            "btrfs".to_string(),
            "quota".to_string(),
            "enable".to_string(),
            point,
        ])),
    ]
}

pub(crate) fn unmount_plan(mount_point: &Path) -> Vec<CommandSpec> {
    vec![spec(sudo_argv(&[
        "umount".to_string(),
        mount_point.to_string_lossy().into_owned(),
    ]))]
}

pub(crate) fn trim_plan(mount_point: &Path) -> Vec<CommandSpec> {
    vec![spec(sudo_argv(&[
        "fstrim".to_string(),
        "-v".to_string(),
        mount_point.to_string_lossy().into_owned(),
    ]))]
}

/// Loop devices holding `image_file`, parsed from `losetup -j`
/// output lines (`/dev/loopN: [..]:..`), for the grow refresh.
pub(crate) fn losetup_devices(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|line| line.split(':').next())
        .map(|device| device.trim().to_string())
        .filter(|device| !device.is_empty())
        .collect()
}

/// The grow refresh steps after the caller truncates: one
/// `losetup -c` per holder, then `btrfs filesystem resize max`.
pub(crate) fn grow_plan(devices: &[String], mount_point: &Path) -> Vec<CommandSpec> {
    let mut specs: Vec<CommandSpec> = devices
        .iter()
        .map(|device| {
            spec(sudo_argv(&[
                "losetup".to_string(),
                "-c".to_string(),
                device.clone(),
            ]))
        })
        .collect();
    specs.push(spec(sudo_argv(&[
        "btrfs".to_string(),
        "filesystem".to_string(),
        "resize".to_string(),
        "max".to_string(),
        mount_point.to_string_lossy().into_owned(),
    ])));
    specs
}

/// The grow ceiling refusal, mirroring `grow_image`.
pub(crate) fn grow_refusal(current_bytes: u64, new_size_bytes: u64) -> Option<String> {
    if new_size_bytes <= current_bytes {
        Some(format!(
            "new size {new_size_bytes} does not exceed current apparent size {current_bytes}"
        ))
    } else {
        None
    }
}

/// `btrfs subvolume create` plus `chown`, and the optional qgroup
/// limit, mirroring `create_slot_subvolume`.
pub(crate) fn subvolume_plan(
    path: &Path,
    quota_bytes: Option<i64>,
    uid: u32,
    gid: u32,
) -> Vec<CommandSpec> {
    let target = path.to_string_lossy().into_owned();
    let mut specs = vec![
        spec(sudo_argv(&[
            "btrfs".to_string(),
            "subvolume".to_string(),
            "create".to_string(),
            target.clone(),
        ])),
        spec(sudo_argv(&[
            "chown".to_string(),
            format!("{uid}:{gid}"),
            target.clone(),
        ])),
    ];
    if let Some(quota) = quota_bytes {
        specs.push(spec(sudo_argv(&[
            "btrfs".to_string(),
            "qgroup".to_string(),
            "limit".to_string(),
            quota.to_string(),
            target,
        ])));
    }
    specs
}

pub(crate) fn bind_plan(source: &Path, target: &Path) -> Vec<CommandSpec> {
    // #1733: a bind created shared is copied into every private
    // namespace that starts while it exists, so privatising the new
    // bind is part of creating it, never a later fix-up.
    vec![
        spec(sudo_argv(&[
            "mount".to_string(),
            "--bind".to_string(),
            source.to_string_lossy().into_owned(),
            target.to_string_lossy().into_owned(),
        ])),
        spec(sudo_argv(&[
            "mount".to_string(),
            "--make-private".to_string(),
            target.to_string_lossy().into_owned(),
        ])),
    ]
}

/// Every mount point showing the same bind as `target` (same device
/// and mount root), mirroring Python `peer_views` (#1733).
pub(crate) fn peer_views(target: &Path, entries: &[MountEntry]) -> Vec<PathBuf> {
    let Some(top) = crate::image_mounts::top_entry(target, entries) else {
        return vec![target.to_path_buf()];
    };
    let mut views: Vec<PathBuf> = entries
        .iter()
        .filter(|entry| entry.device == top.device && entry.root == top.root)
        .map(|entry| entry.mount_point.clone())
        .collect();
    if !views.contains(&target.to_path_buf()) {
        views.push(target.to_path_buf());
    }
    views.sort();
    views.dedup();
    views
}

/// Prove a fresh bind present and private in one host table:
/// the mount must show at `target`, and no view of it may still
/// carry a shared peer group. Mirrors Python `_verify_bind_private`.
pub(crate) fn verify_bind_private(
    target: &Path,
    entries: &[MountEntry],
) -> std::result::Result<(), String> {
    let Some(_top) = crate::image_mounts::top_entry(target, entries) else {
        return Err(format!(
            "bind at {} is not visible in the host mount namespace",
            target.display()
        ));
    };
    for view in peer_views(target, entries) {
        if let Some(top) = crate::image_mounts::top_entry(&view, entries) {
            if top.propagation.contains("shared:") {
                return Err(format!(
                    "bind at {} is still shared in the host mount namespace ({}); refusing to leave a shared slot bind",
                    view.display(),
                    top.propagation
                ));
            }
        }
    }
    Ok(())
}

/// Post-bind host verification through the runner: a runner with a
/// live table proves the bind; on any doubt the bind comes down.
fn verify_bind_after(
    runner: &dyn crate::image_ops::PrivilegedRunner,
    target: &Path,
    command: &str,
) -> std::result::Result<(), HandlerOutcome> {
    let Some(entries) = runner.live_host_entries() else {
        return Ok(());
    };
    let verdict = entries.and_then(|entries| verify_bind_private(target, &entries));
    if let Err(message) = verdict {
        let undo = spec(sudo_argv(&[
            "umount".to_string(),
            target.to_string_lossy().into_owned(),
        ]));
        let _ = runner.run(&undo);
        return Err(wt_refusal_for(&message, command));
    }
    Ok(())
}

/// `mount --make-private` for `target` and every peer view (#1733).
/// Private, not slave: nothing outside wrkslots legitimately needs
/// mounts to propagate into a slot bind.
pub(crate) fn make_private_plan(target: &Path, entries: &[MountEntry]) -> Vec<CommandSpec> {
    peer_views(target, entries)
        .iter()
        .map(|view| {
            spec(sudo_argv(&[
                "mount".to_string(),
                "--make-private".to_string(),
                view.to_string_lossy().into_owned(),
            ]))
        })
        .collect()
}

/// Slots with an outstanding removal journal in `control`,
/// mirroring Python `removal_journaled_slots` (#1733).
pub(crate) fn removal_journaled_slots(control: &Path) -> std::collections::BTreeSet<String> {
    let mut slots = std::collections::BTreeSet::new();
    let Ok(read) = std::fs::read_dir(control) else {
        return slots;
    };
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let journal = (name.starts_with("FINISH.") && name.ends_with(".journal"))
            || (name.starts_with("VALIDATE-BATCH-SEAL.") && name.ends_with(".journal"));
        if !journal {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(raw) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let record = raw.get("journal").unwrap_or(&raw);
        if let Some(slot) = record.get("slot").and_then(Value::as_str) {
            slots.insert(slot.to_string());
        }
        if let Some(targets) = record.get("targets").and_then(Value::as_array) {
            for item in targets {
                if let Some(slot) = item.get("slot").and_then(Value::as_str) {
                    slots.insert(slot.to_string());
                } else if let Some(slot) = item
                    .as_array()
                    .and_then(|row| row.first())
                    .and_then(Value::as_str)
                {
                    slots.insert(slot.to_string());
                }
            }
        }
        if let Some(listed) = record.get("slots").and_then(Value::as_array) {
            for item in listed {
                if let Some(slot) = item.as_str() {
                    slots.insert(slot.to_string());
                }
            }
        }
    }
    slots
}

/// Per-slot reclaim marker prefix (#2238), mirroring Python
/// `RECLAIM_MARKER_PREFIX`: `<control>/RECLAIM.<slot>.lock`. A
/// reclaimer holds an exclusive flock on it from before its first
/// unmount until the slot's bind record is dropped. The `.lock`
/// suffix keeps it out of every reader's registry identity.
pub(crate) const RECLAIM_MARKER_PREFIX: &str = "RECLAIM.";
/// Reclaim marker suffix (#2238).
pub(crate) const RECLAIM_MARKER_SUFFIX: &str = ".lock";
/// A reclaimer holds the marker: the slot's bind is left alone.
pub(crate) const RECLAIM_LIVE: &str = "live";
/// Nobody holds the marker (its reclaimer exited): it is ignored.
pub(crate) const RECLAIM_STALE: &str = "stale";
/// Not an openable regular file: honoured as live.
pub(crate) const RECLAIM_UNVERIFIABLE: &str = "unverifiable";
/// How long a reclaimer waits for another reclaimer of one slot.
pub(crate) const RECLAIM_MARKER_TIMEOUT: Duration = Duration::from_secs(120);
/// Re-opens when the marker path stopped naming the locked inode.
pub(crate) const RECLAIM_MARKER_OPEN_ATTEMPTS: usize = 5;

/// The reclaim marker of `slot` in `control` (#2238).
pub(crate) fn reclaim_marker_path(control: &Path, slot: &str) -> PathBuf {
    control.join(format!(
        "{RECLAIM_MARKER_PREFIX}{slot}{RECLAIM_MARKER_SUFFIX}"
    ))
}

/// Whether a reclaimer holds `slot`'s reclaim marker, mirroring
/// Python `reclaim_marker_state`: None when absent; otherwise the
/// marker is opened read-only (never created) and tested with a
/// non-blocking shared flock: blocked is live, acquired is stale
/// (released at once), anything else is unverifiable.
pub(crate) fn reclaim_marker_state(control: &Path, slot: &str) -> Option<&'static str> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let path = reclaim_marker_path(control, slot);
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => return Some(RECLAIM_UNVERIFIABLE),
    };
    match file.metadata() {
        Ok(metadata) if metadata.file_type().is_file() => {}
        _ => return Some(RECLAIM_UNVERIFIABLE),
    }
    match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockShared) {
        Ok(()) => {
            let _ = rustix::fs::flock(&file, rustix::fs::FlockOperation::Unlock);
            Some(RECLAIM_STALE)
        }
        Err(error) if error == rustix::io::Errno::WOULDBLOCK => Some(RECLAIM_LIVE),
        Err(_) => Some(RECLAIM_UNVERIFIABLE),
    }
}

/// Whether bind establishment must leave `slot` alone (#2238).
pub(crate) fn reclaim_marker_honoured(control: &Path, slot: &str) -> bool {
    matches!(
        reclaim_marker_state(control, slot),
        Some(RECLAIM_LIVE) | Some(RECLAIM_UNVERIFIABLE)
    )
}

/// Every reclaim marker in `control` and its state, by slot,
/// mirroring Python `reclaim_markers` (status).
pub(crate) fn reclaim_markers(control: &Path) -> BTreeMap<String, &'static str> {
    let mut markers = BTreeMap::new();
    let Ok(read) = std::fs::read_dir(control) else {
        return markers;
    };
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.len() <= RECLAIM_MARKER_PREFIX.len() + RECLAIM_MARKER_SUFFIX.len()
            || !name.starts_with(RECLAIM_MARKER_PREFIX)
            || !name.ends_with(RECLAIM_MARKER_SUFFIX)
        {
            continue;
        }
        let slot = &name[RECLAIM_MARKER_PREFIX.len()..name.len() - RECLAIM_MARKER_SUFFIX.len()];
        if let Some(state) = reclaim_marker_state(control, slot) {
            markers.insert(slot.to_string(), state);
        }
    }
    markers
}

/// A reclaim marker this process holds, mirroring Python
/// `ReclaimMarker`: dropping it removes the file (only the inode it
/// locked) and then releases the flock by closing the descriptor.
pub(crate) struct ReclaimMarkerHold {
    file: std::fs::File,
    path: PathBuf,
    unlinked: std::cell::Cell<bool>,
}

impl ReclaimMarkerHold {
    /// Remove the marker file, still holding its flock (idempotent).
    pub(crate) fn unlink(&self) {
        use std::os::unix::fs::MetadataExt as _;
        if self.unlinked.replace(true) {
            return;
        }
        let (Ok(current), Ok(held)) = (std::fs::symlink_metadata(&self.path), self.file.metadata())
        else {
            return;
        };
        if (current.dev(), current.ino()) == (held.dev(), held.ino()) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Drop for ReclaimMarkerHold {
    fn drop(&mut self) {
        self.unlink();
    }
}

/// Take `slot`'s reclaim marker for one reclaim, mirroring Python
/// `hold_reclaim_marker`: open (creating), exclusive flock bounded by
/// `RECLAIM_MARKER_TIMEOUT`, confirm the path still names the locked
/// inode, then write the diagnostic payload.
pub(crate) fn hold_reclaim_marker(
    control: &Path,
    slot: &str,
    writer: &str,
) -> Result<ReclaimMarkerHold, String> {
    hold_reclaim_marker_until(
        control,
        slot,
        writer,
        std::time::Instant::now() + RECLAIM_MARKER_TIMEOUT,
    )
}

/// `hold_reclaim_marker` with an explicit deadline (tests).
pub(crate) fn hold_reclaim_marker_until(
    control: &Path,
    slot: &str,
    writer: &str,
    deadline: std::time::Instant,
) -> Result<ReclaimMarkerHold, String> {
    use std::io::Write as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let path = reclaim_marker_path(control, slot);
    let _ = std::fs::create_dir_all(control);
    for _attempt in 0..RECLAIM_MARKER_OPEN_ATTEMPTS {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o644)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|error| format!("cannot open reclaim marker {}: {error}", path.display()))?;
        if crate::ensure_states::flock_wait(&file, deadline).is_err() {
            return Err(format!(
                "reclaim marker is busy: {} was not free within {}s; another reclaimer of \
                 this slot holds it; retry after it exits",
                path.display(),
                RECLAIM_MARKER_TIMEOUT.as_secs()
            ));
        }
        let locked = file.metadata().map_err(|error| {
            format!("cannot inspect reclaim marker {}: {error}", path.display())
        })?;
        let same = std::fs::symlink_metadata(&path)
            .map(|current| (current.dev(), current.ino()) == (locked.dev(), locked.ino()))
            .unwrap_or(false);
        if !same {
            // Another reclaimer unlinked the file we opened before we
            // locked it: our lock guards nothing. Open the path again.
            continue;
        }
        let started_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|age| i64::try_from(age.as_secs()).ok())
            .and_then(|seconds| chrono::DateTime::<chrono::Utc>::from_timestamp(seconds, 0))
            .map(|when| when.format("%Y-%m-%dT%H:%M:%SZ").to_string())
            .unwrap_or_default();
        let payload = json!({
            "kind": "wrkslots-bind-reclaim",
            "version": 1,
            "slot": slot,
            "pid": std::process::id(),
            "started_at": started_at,
            "writer": writer,
        });
        let hold = ReclaimMarkerHold {
            file,
            path: path.clone(),
            unlinked: std::cell::Cell::new(false),
        };
        hold.file
            .set_len(0)
            .and_then(|()| {
                (&hold.file)
                    .write_all(format!("{}\n", crate::batch_text::sort_keys(&payload)).as_bytes())
            })
            .map_err(|error| format!("cannot write reclaim marker {}: {error}", path.display()))?;
        return Ok(hold);
    }
    Err(format!(
        "reclaim marker {} was replaced on each of {RECLAIM_MARKER_OPEN_ATTEMPTS} attempts to \
         take it; retry",
        path.display()
    ))
}

fn unit_for_pid(proc_root: &Path, pid: &str) -> Option<String> {
    let text = std::fs::read_to_string(proc_root.join(pid).join("cgroup")).ok()?;
    for line in text.lines() {
        for part in line.rsplit('/').next().unwrap_or_default().split('/') {
            if part.ends_with(".service") || part.ends_with(".scope") {
                return Some(part.to_string());
            }
        }
    }
    None
}

/// One process whose mount namespace still holds a slot bind (#1743).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MountHolder {
    pub(crate) pid: String,
    pub(crate) comm: Option<String>,
    pub(crate) namespace: Option<String>,
    pub(crate) unit: Option<String>,
    pub(crate) start_epoch: Option<f64>,
}

impl MountHolder {
    pub(crate) fn signature(&self) -> (String, Option<String>) {
        (self.pid.clone(), self.namespace.clone())
    }

    /// Whether this holder certainly predates the slot's bind.
    pub(crate) fn proven_older_than(&self, bind_epoch: Option<f64>) -> bool {
        match (bind_epoch, self.start_epoch) {
            (Some(bind), Some(start)) => start <= bind,
            _ => false,
        }
    }

    pub(crate) fn describe(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(comm) = &self.comm {
            parts.push(comm.clone());
        }
        if let Some(namespace) = &self.namespace {
            parts.push(format!("mnt:[{namespace}]"));
        }
        if let Some(unit) = &self.unit {
            parts.push(unit.clone());
        }
        if parts.is_empty() {
            format!("pid {}", self.pid)
        } else {
            format!("pid {} ({})", self.pid, parts.join(", "))
        }
    }
}

fn process_start_epoch(proc_root: &Path, pid_dir: &Path) -> Option<f64> {
    let text = std::fs::read_to_string(pid_dir.join("stat")).ok()?;
    let boot = std::fs::read_to_string(proc_root.join("stat")).ok()?;
    let close = text.rfind(')')?;
    let fields: Vec<&str> = text[close + 1..].split_whitespace().collect();
    if fields.len() <= 19 {
        return None;
    }
    let btime: i64 = boot
        .lines()
        .find(|line| line.starts_with("btime "))?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()?;
    let ticks: i64 = fields[19].parse().ok()?;
    // AT_CLKTCK from our own auxv: no unsafe block needed.
    let auxv = std::fs::read("/proc/self/auxv").ok()?;
    let mut hertz: Option<i64> = None;
    for pair in auxv.chunks_exact(16) {
        let kind = u64::from_ne_bytes(pair[..8].try_into().ok()?);
        let value = u64::from_ne_bytes(pair[8..].try_into().ok()?);
        if kind == 17 {
            hertz = i64::try_from(value).ok();
            break;
        }
        if kind == 0 {
            break;
        }
    }
    let hertz = hertz.filter(|value| *value > 0)?;
    Some(btime as f64 + ticks as f64 / hertz as f64)
}

fn namespace_id(pid_dir: &Path) -> Option<String> {
    let link = pid_dir.join("ns").join("mnt");
    let raw = std::fs::read_link(&link)
        .map(|target| target.to_string_lossy().into_owned())
        .or_else(|_| std::fs::read_to_string(&link).map(|text| text.trim().to_string()))
        .ok()?;
    let start = raw.find('[')?;
    let end = raw[start + 1..].find(']')? + start + 1;
    let id = &raw[start + 1..end];
    (!id.is_empty()).then(|| id.to_string())
}

/// Every holder of `target`; None when the process tree is unreadable.
/// Read-only (#1743): a holder is never killed or entered, only named.
pub(crate) fn scan_mount_holders(
    proc_root: &Path,
    target: &Path,
    entries: &[MountEntry],
) -> Option<Vec<MountHolder>> {
    let top = crate::image_mounts::top_entry(target, entries);
    let views = peer_views(target, entries);
    let read = std::fs::read_dir(proc_root).ok()?;
    let mut pids: Vec<String> = read
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_digit()))
        .collect();
    pids.sort_by_key(|name| name.parse::<u64>().unwrap_or(0));
    let mut holders = Vec::new();
    for pid in pids {
        let pid_dir = proc_root.join(&pid);
        let Ok(text) = std::fs::read_to_string(pid_dir.join("mountinfo")) else {
            continue;
        };
        let theirs = crate::image_mounts::parse_mountinfo(&text);
        let held = theirs.iter().any(|entry| {
            views.contains(&entry.mount_point)
                || top.is_some_and(|top| entry.device == top.device && entry.root == top.root)
        });
        if !held {
            continue;
        }
        let comm = std::fs::read_to_string(pid_dir.join("comm"))
            .ok()
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty());
        holders.push(MountHolder {
            unit: unit_for_pid(proc_root, &pid),
            namespace: namespace_id(&pid_dir),
            start_epoch: process_start_epoch(proc_root, &pid_dir),
            pid,
            comm,
        });
    }
    Some(holders)
}

/// Name the processes whose mount namespaces still hold `target`,
/// mirroring Python `describe_mount_holders` (#1743): pid, comm,
/// namespace id and, when the cgroup names one, its unit.
pub(crate) fn describe_mount_holders(
    proc_root: &Path,
    target: &Path,
    entries: &[MountEntry],
) -> String {
    match scan_mount_holders(proc_root, target, entries) {
        None => "holder scan unavailable (process tree unreadable)".to_string(),
        Some(holders) if holders.is_empty() => {
            "no process mount namespace still holds it".to_string()
        }
        Some(holders) => holders
            .iter()
            .map(MountHolder::describe)
            .collect::<Vec<_>>()
            .join(", "),
    }
}

/// Bounded unmount attempts after privatising (#1733).
pub(crate) const UMOUNT_ATTEMPTS: usize = 3;

/// Re-checks of the holder scan waited on between unmount attempts
/// (#1743): the wait ends when the holder set changes or vanishes, and
/// is bounded by this count, never by a wall-clock budget.
pub(crate) const UMOUNT_RECHECKS: usize = 5;

// ---------------------------------------------------------- handlers (#1141)
//
// Dispatch-shaped worktrees-image handlers. Each returns the
// shared HandlerOutcome byte-identical to the Python edition on
// post-load inputs; privileged effects go through the
// PrivilegedRunner seam and bind/mount facts are injected.

use crate::imagecmd::HandlerOutcome;

/// Inputs the dispatch glue supplies for this family.
pub(crate) struct WtCtx<'a> {
    pub(crate) root: &'a Path,
    pub(crate) control: &'a Path,
    pub(crate) worktrees: &'a Path,
    pub(crate) entries: &'a [MountEntry],
    /// Why the configured section is skipped on this host, when it is.
    pub(crate) skipped: Option<&'a str>,
}

fn wt_refusal(message: &str) -> HandlerOutcome {
    HandlerOutcome {
        exit: 3,
        stdout: String::new(),
        stderr: format!(
            "REFUSED: {message}\nREMEDY: run 'wrkslots worktrees-image --help', correct the named condition, then rerun 'wrkslots worktrees-image' with the required arguments\n"
        ),
    }
}

fn wt_refusal_for(message: &str, command: &str) -> HandlerOutcome {
    HandlerOutcome {
        exit: 3,
        stdout: String::new(),
        stderr: format!(
            "REFUSED: {message}\nREMEDY: run 'wrkslots {command} --help', correct the named condition, then rerun 'wrkslots {command}' with the required arguments\n"
        ),
    }
}

fn wt_settings_for(
    settings: Option<WorktreesImageSettings>,
    skipped: Option<&str>,
    command: &str,
) -> Result<WorktreesImageSettings, HandlerOutcome> {
    if let Some(settings) = settings {
        return Ok(settings);
    }
    if let Some(reason) = skipped {
        return Err(wt_refusal_for(
            &format!("worktrees_image does not apply on this host: {reason}"),
            command,
        ));
    }
    Err(wt_refusal_for(
        "no worktrees_image configured; add a worktrees_image section (path, size_bytes, fs: btrfs, mount: kernel) to enable it",
        command,
    ))
}

fn wt_settings(
    settings: Option<WorktreesImageSettings>,
    skipped: Option<&str>,
) -> Result<WorktreesImageSettings, HandlerOutcome> {
    wt_settings_for(settings, skipped, "worktrees-image")
}

fn run_one_for(
    runner: &dyn crate::image_ops::PrivilegedRunner,
    spec: &CommandSpec,
    command: &str,
) -> Result<crate::image_ops::RunOutcome, HandlerOutcome> {
    match runner.run(spec) {
        Ok(outcome) if outcome.returncode == 0 => Ok(outcome),
        Ok(outcome) => {
            let detail = if outcome.stderr.trim().is_empty() {
                outcome.stdout.trim()
            } else {
                outcome.stderr.trim()
            };
            Err(wt_refusal_for(
                &format!("{} failed: {detail}", spec.argv.join(" ")),
                command,
            ))
        }
        Err(message) => Err(wt_refusal_for(&message, command)),
    }
}

fn run_one(
    runner: &dyn crate::image_ops::PrivilegedRunner,
    spec: &CommandSpec,
) -> Result<crate::image_ops::RunOutcome, HandlerOutcome> {
    run_one_for(runner, spec, "worktrees-image")
}

/// The image's state, classifying the settings' own mount point,
/// mirroring Python `current_state`. Doctor reads it here rather
/// than deriving a directory of its own, which is how the nested
/// layout (control is the slots directory) came to read its parent.
pub(crate) fn current_state(
    settings: &WorktreesImageSettings,
    control: &Path,
    worktrees: &Path,
    entries: &[MountEntry],
) -> &'static str {
    let mount_dir = settings.mount_point(control, worktrees);
    let (exists, empty) = dir_facts(&mount_dir);
    classify_mount(&mount_dir, entries, exists, empty)
}

fn dir_facts(path: &Path) -> (bool, bool) {
    let exists = path.is_dir();
    let empty = if exists {
        std::fs::read_dir(path)
            .map(|mut it| it.next().is_none())
            .unwrap_or(false)
    } else {
        true
    };
    (exists, empty)
}

/// Where validation slots surface, mirroring Python
/// `validate_external_dir`: beside a slots directory named
/// `slots`, else inside it.
pub(crate) fn validate_external_dir(slots_dir: &Path) -> PathBuf {
    let managed = if slots_dir.file_name().is_some_and(|name| name == "slots") {
        slots_dir.parent().unwrap_or(slots_dir)
    } else {
        slots_dir
    };
    managed.join("validate")
}

/// Render one worktrees-image status report (human or JSON) the
/// way Python `_cmd_wt_image_status` does, including the validate
/// surface and lock-check fields when present.
pub(crate) fn render_wt_status(report: &Value, format: &str) -> String {
    if format == "json" {
        return format!("{}\n", render_report_json(report));
    }
    let text = |key: &str| report.get(key).and_then(Value::as_str).unwrap_or_default();
    let mut out = format!(
        "image: {} (exists={})\n",
        text("image_file"),
        if report["image_exists"].as_bool().unwrap_or(false) {
            "True"
        } else {
            "False"
        }
    );
    out.push_str(&format!(
        "mount point: {} state={} mount_at={} quota={}\n",
        text("mount_point"),
        text("state"),
        text("mount_at"),
        text("quota_mode"),
    ));
    out.push_str(&format!(
        "validate: {} bind={}\n",
        text("validate_dir"),
        text("validate_bind")
    ));
    if let Some(doubled) = report.get("doubled_binds").and_then(Value::as_array) {
        for entry in doubled {
            out.push_str(&format!(
                "doubled binds: slot {} at {} ({} layers, identical={}); repair with 'wrkslots worktrees-image collapse-binds'\n",
                entry["slot"].as_str().unwrap_or_default(),
                entry["target"].as_str().unwrap_or_default(),
                entry["layers"],
                if entry["identical"].as_bool().unwrap_or(false) {
                    "True"
                } else {
                    "False"
                },
            ));
        }
    }
    if let Some(markers) = report.get("reclaim_markers").and_then(Value::as_object) {
        for (slot, state) in markers {
            let state = state.as_str().unwrap_or_default();
            let meaning = match state {
                RECLAIM_LIVE => "a reclaimer holds it; its bind is not re-established",
                RECLAIM_STALE => "its reclaimer exited; ignored, reused by the next reclaim",
                _ => "not a lockable regular file; honoured as live",
            };
            out.push_str(&format!(
                "reclaim marker: slot {slot} {state} ({meaning})\n"
            ));
        }
    }
    if report["image_exists"].as_bool().unwrap_or(false) {
        out.push_str(&format!(
            "apparent={} allocated={}\n",
            report["apparent_bytes"], report["allocated_bytes"]
        ));
    }
    if let Some(missing) = report.get("lock_missing").and_then(Value::as_array) {
        for entry in missing {
            out.push_str(&format!(
                "lock missing: {}\n",
                entry.as_str().unwrap_or_default()
            ));
        }
    }
    if let Some(error) = report.get("lock_check_error").and_then(Value::as_str) {
        out.push_str(&format!("lock check unavailable: {error}\n"));
    }
    if text("state") != MOUNTED {
        out.push_str("remedy: wrkslots worktrees-image mount\n");
    }
    out
}

/// The status report value, mirroring Python `status_report`.
pub(crate) fn status_report(
    ctx: &WtCtx<'_>,
    settings: &WorktreesImageSettings,
) -> serde_json::Value {
    status_report_with_quota(ctx, settings, None)
}

/// `status_report` with the active quota mode injected (the
/// caller reads it from the mounted file system at dispatch).
pub(crate) fn status_report_with_quota(
    ctx: &WtCtx<'_>,
    settings: &WorktreesImageSettings,
    active_quota_mode: Option<&str>,
) -> serde_json::Value {
    use std::os::unix::fs::MetadataExt as _;
    let image_file = settings.image_file(ctx.root);
    // Python status_report, through the settings' own mount point:
    // under control for binds, the slots directory itself when direct.
    let mount_dir = settings.mount_point(ctx.control, ctx.worktrees);
    let (exists, empty) = dir_facts(&mount_dir);
    let state = classify_mount(&mount_dir, ctx.entries, exists, empty);
    let mut report = serde_json::Map::new();
    report.insert("image_file".into(), json!(image_file.to_string_lossy()));
    report.insert("mount_point".into(), json!(mount_dir.to_string_lossy()));
    report.insert("mount_at".into(), json!(settings.mount_at));
    report.insert("configured_size_bytes".into(), json!(settings.size_bytes));
    report.insert("state".into(), json!(state));
    let is_file = image_file.is_file();
    report.insert("image_exists".into(), json!(is_file));
    report.insert(
        "quota_mode".into(),
        json!(if state == MOUNTED {
            active_quota_mode.unwrap_or("unknown")
        } else {
            "unknown"
        }),
    );
    report.insert("configured_quota_mode".into(), json!(settings.quota_mode));
    let binds: serde_json::Map<String, Value> = if settings.direct() {
        serde_json::Map::new()
    } else {
        let binds_root = ctx.control;
        load_bind_records(binds_root)
            .unwrap_or_default()
            .into_iter()
            .map(|(slot, record)| (slot, json!(record.subvolume)))
            .collect()
    };
    report.insert("binds".into(), Value::Object(binds));
    // Python `doubled_bind_targets`: recorded targets with more
    // than one bind layer, read-only (#2178).
    let doubled: Vec<Value> = if settings.direct() {
        Vec::new()
    } else {
        let binds_root = ctx.control;
        let records = load_bind_records(binds_root).unwrap_or_default();
        records
            .iter()
            .filter_map(|(slot, record)| {
                let canonical = ctx.worktrees.join(slot);
                let target = record
                    .target
                    .clone()
                    .map(PathBuf::from)
                    .unwrap_or(canonical);
                let normalized = crate::image_mounts::normalize_absolute(&target);
                let layers: Vec<&crate::image_mounts::MountEntry> = ctx
                    .entries
                    .iter()
                    .filter(|entry| {
                        crate::image_mounts::normalize_absolute(&entry.mount_point) == normalized
                    })
                    .collect();
                if layers.len() < 2 {
                    return None;
                }
                let first = layers[0];
                let identical = layers.iter().all(|entry| {
                    entry.device == first.device
                        && entry.root == first.root
                        && entry.source == first.source
                        && entry.fstype == first.fstype
                        && entry.options == first.options
                        && entry.propagation == first.propagation
                });
                Some(json!({
                    "slot": slot,
                    "target": target.to_string_lossy(),
                    "layers": layers.len(),
                    "identical": identical,
                }))
            })
            .collect()
    };
    report.insert("doubled_binds".into(), Value::Array(doubled));
    // Python `reclaim_markers` (#2238), read where the binds are.
    let markers: serde_json::Map<String, Value> = if settings.direct() {
        serde_json::Map::new()
    } else {
        let binds_root = ctx.control;
        reclaim_markers(binds_root)
            .into_iter()
            .map(|(slot, state)| (slot, json!(state)))
            .collect()
    };
    report.insert("reclaim_markers".into(), Value::Object(markers));
    let validate_dir = validate_external_dir(ctx.worktrees);
    report.insert("validate_dir".into(), json!(validate_dir.to_string_lossy()));
    let validate_mounted = ctx.entries.iter().any(|entry| {
        crate::image_mounts::normalize_absolute(&entry.mount_point)
            == crate::image_mounts::normalize_absolute(&validate_dir)
    });
    report.insert(
        "validate_bind".into(),
        json!(if settings.direct() && validate_mounted {
            "mounted"
        } else if settings.direct() {
            "not-mounted"
        } else {
            "n/a"
        }),
    );
    if is_file {
        if let Ok(meta) = std::fs::metadata(&image_file) {
            report.insert("apparent_bytes".into(), json!(meta.len()));
            report.insert("allocated_bytes".into(), json!(meta.blocks() * 512));
        }
    }
    if let Some(entries) = &settings.eden_backing_repos {
        let rendered: Vec<Value> = entries
            .iter()
            .map(|(name, suffix)| {
                let backing_path = mount_dir.join(EDEN_BACKING_SUBDIR).join(suffix);
                // Present only as a real directory at the configured
                // spelling, as Python reports it: a link onto the
                // host isn't the in-image store (#1567).
                let present =
                    state == MOUNTED && crate::active_state::real_directory(&backing_path);
                let problem = present
                    .then(|| crate::active_state::backing_repo_problem(&backing_path))
                    .flatten();
                let repo_ok = present && problem.is_none();
                json!({
                    "configured_name": name,
                    "path": backing_path.to_string_lossy(),
                    "present": present,
                    "repo_ok": repo_ok,
                })
            })
            .collect();
        report.insert(
            "eden_backing".into(),
            if rendered.len() == 1 {
                rendered.into_iter().next().unwrap_or(Value::Null)
            } else {
                Value::Array(rendered)
            },
        );
    }
    Value::Object(report)
}

fn py_str(text: &str) -> String {
    // Python json.dumps default escaping (ensure_ascii=True).
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch if (ch as u32) < 0x7f => out.push(ch),
            ch => {
                let mut buf = [0_u16; 2];
                for unit in ch.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    out.push('"');
    out
}

/// `wrkslots worktrees-image status [--format human|json]`.
pub(crate) fn wt_status(
    ctx: &WtCtx<'_>,
    settings: Option<WorktreesImageSettings>,
    format: &str,
) -> HandlerOutcome {
    let settings = match wt_settings(settings, ctx.skipped) {
        Ok(settings) => settings,
        Err(outcome) => return outcome,
    };
    let report = status_report(ctx, &settings);
    HandlerOutcome {
        exit: 0,
        stdout: render_wt_status(&report, format),
        stderr: String::new(),
    }
}

fn render_report_json(report: &Value) -> String {
    // Python `json.dumps(report, indent=2)`, with the report's own
    // key order at every level this report builds. The binds map
    // isn't one of those levels: it arrives from a BTreeMap, so a
    // hand-written record with unsorted keys prints sorted here and
    // in file order in Python, though the record's own writer sorts
    // them. A renderer that only knew string arrays turned several
    // Eden backings (and any doubled bind) into empty strings.
    fn render(value: &Value, indent: usize, order: Option<&[&str]>) -> String {
        let pad = "  ".repeat(indent);
        let inner_pad = "  ".repeat(indent + 1);
        match value {
            Value::Object(map) if map.is_empty() => "{}".to_string(),
            Value::Object(map) => {
                let mut keys: Vec<&str> = match order {
                    Some(order) => order
                        .iter()
                        .copied()
                        .filter(|key| map.contains_key(*key))
                        .collect(),
                    None => Vec::new(),
                };
                let rest: Vec<&str> = map
                    .keys()
                    .map(String::as_str)
                    .filter(|key| !keys.contains(key))
                    .collect();
                keys.extend(rest);
                let inner: Vec<String> = keys
                    .iter()
                    .map(|key| {
                        let nested: Option<&[&str]> = match *key {
                            "doubled_binds" => Some(&["slot", "target", "layers", "identical"]),
                            "eden_backing" => {
                                Some(&["configured_name", "path", "present", "repo_ok"])
                            }
                            _ => None,
                        };
                        format!(
                            "{inner_pad}{}: {}",
                            py_str(key),
                            render(&map[*key], indent + 1, nested)
                        )
                    })
                    .collect();
                format!("{{\n{}\n{pad}}}", inner.join(",\n"))
            }
            Value::Array(items) if items.is_empty() => "[]".to_string(),
            Value::Array(items) => {
                let inner: Vec<String> = items
                    .iter()
                    .map(|item| format!("{inner_pad}{}", render(item, indent + 1, order)))
                    .collect();
                format!("[\n{}\n{pad}]", inner.join(",\n"))
            }
            Value::String(text) => py_str(text),
            other => other.to_string(),
        }
    }
    render(
        report,
        0,
        Some(&[
            "image_file",
            "mount_point",
            "mount_at",
            "configured_size_bytes",
            "state",
            "image_exists",
            "quota_mode",
            "configured_quota_mode",
            "binds",
            "doubled_binds",
            "reclaim_markers",
            "validate_dir",
            "validate_bind",
            "apparent_bytes",
            "allocated_bytes",
            "eden_backing",
            "lock_missing",
            "lock_check_error",
        ]),
    )
}

/// `wrkslots worktrees-image create`: zero-byte file, NOCOW, then
/// truncate, then mkfs — the oracle's load-bearing order. Any
/// failure deletes the partial file, as `create_image` does.
pub(crate) fn wt_create(
    ctx: &WtCtx<'_>,
    settings: Option<WorktreesImageSettings>,
    runner: &dyn crate::image_ops::PrivilegedRunner,
) -> HandlerOutcome {
    let settings = match wt_settings(settings, ctx.skipped) {
        Ok(settings) => settings,
        Err(outcome) => return outcome,
    };
    let image_file = settings.image_file(ctx.root);
    if image_file.exists() {
        return wt_refusal(&format!(
            "worktrees image already exists: {}",
            image_file.display()
        ));
    }
    if let Some(parent) = image_file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let created = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&image_file);
    if let Err(error) = created {
        return HandlerOutcome {
            exit: 1,
            stdout: String::new(),
            stderr: format!("{error}\n"),
        };
    }
    // Image files are owner-only from creation (#1151).
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&image_file, std::fs::Permissions::from_mode(0o600));
    }
    let plan = create_format_plan(&image_file);
    // chattr first, then truncate, then mkfs.
    let result = run_one(runner, &plan[0]).and_then(|_| {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&image_file)
            .map_err(|error| HandlerOutcome {
                exit: 1,
                stdout: String::new(),
                stderr: format!("{error}\n"),
            })?;
        file.set_len(settings.size_bytes as u64)
            .map_err(|error| HandlerOutcome {
                exit: 1,
                stdout: String::new(),
                stderr: format!("{error}\n"),
            })?;
        run_one(runner, &plan[1])
    });
    if let Err(outcome) = result {
        let _ = std::fs::remove_file(&image_file);
        return outcome;
    }
    HandlerOutcome {
        exit: 0,
        stdout: format!(
            "created {} ({} bytes, sparse btrfs)\n",
            image_file.display(),
            settings.size_bytes
        ),
        stderr: String::new(),
    }
}

/// `wrkslots worktrees-image mount`: mount (idempotent) and
/// re-establish recorded binds whose targets are not mounted.
/// `mount_id` records the bind's live mount id for the record.
pub(crate) fn wt_mount(
    ctx: &WtCtx<'_>,
    settings: Option<WorktreesImageSettings>,
    mount_id: &dyn Fn(&Path) -> Option<i64>,
    runner: &dyn crate::image_ops::PrivilegedRunner,
) -> HandlerOutcome {
    let settings = match wt_settings(settings, ctx.skipped) {
        Ok(settings) => settings,
        Err(outcome) => return outcome,
    };
    let mount_dir = settings.mount_point(ctx.control, ctx.worktrees);
    let _ = std::fs::create_dir_all(&mount_dir);
    let (exists, empty) = dir_facts(&mount_dir);
    let state = classify_mount(&mount_dir, ctx.entries, exists, empty);
    if let Some(message) = mount_refusal(state, &mount_dir) {
        return wt_refusal(&message);
    }
    if state != MOUNTED {
        if !settings.image_file(ctx.root).is_file() {
            return wt_refusal(&format!(
                "worktrees image file is missing: {}",
                settings.image_file(ctx.root).display()
            ));
        }
        for spec in mount_plan(&settings.image_file(ctx.root), &mount_dir) {
            if let Err(outcome) = run_one(runner, &spec) {
                return outcome;
            }
        }
    }
    // ensure_binds: fenced canonical slots, slots under reclaim
    // (#2238) and mounted targets are left alone; a record whose
    // subvolume is gone is skipped without error or re-creation.
    // Each bind mounts first, then records. The whole pass holds the
    // records flock and iterates the records loaded under it (#2238,
    // a consumer's binding requirement): a reclaimer that popped a
    // record and unlinked its marker before this lock is never
    // re-bound from a stale list, and one that has not popped yet
    // still holds its marker, probed per slot right before the bind.
    if settings.direct() {
        return mounted_outcome(&settings, ctx.root, &mount_dir);
    }
    let _ = std::fs::create_dir_all(ctx.control);
    let lock_path = ctx.control.join(RECORD_LOCK_NAME);
    let _records_lock = match crate::ensure_states::acquire_lock(&lock_path, &lock_path) {
        Ok(lock) => lock,
        Err(message) => return wt_refusal(&message),
    };
    if let Ok(records) = load_bind_records(ctx.control) {
        let mut current = records.clone();
        let mounted_points: Vec<PathBuf> = ctx
            .entries
            .iter()
            .map(|e| crate::image_mounts::normalize_absolute(&e.mount_point))
            .collect();
        // #1733: never re-bind a slot whose removal is journaled, and
        // migrate an already-mounted shared bind to private here.
        let journaled = removal_journaled_slots(ctx.control);
        for (slot, record) in records {
            if journaled.contains(&slot) {
                continue;
            }
            let canonical = ctx.worktrees.join(&slot);
            let target = record
                .target
                .clone()
                .map(PathBuf::from)
                .unwrap_or_else(|| canonical.clone());
            if target == canonical {
                let fenced_prefix = format!(".{slot}.fenced.");
                let has_fenced = std::fs::read_dir(ctx.worktrees)
                    .map(|entries| {
                        entries.flatten().any(|entry| {
                            entry
                                .file_name()
                                .to_string_lossy()
                                .starts_with(&fenced_prefix)
                        })
                    })
                    .unwrap_or(false);
                if has_fenced {
                    continue;
                }
            }
            if mounted_points.contains(&crate::image_mounts::normalize_absolute(&target)) {
                // Migration (#1733): a still-shared bind becomes
                // private at this re-establish, peer views included.
                let shared = crate::image_mounts::top_entry(&target, ctx.entries)
                    .is_some_and(|top| top.propagation.contains("shared:"));
                // #2238: a slot under reclaim is left alone.
                if shared && !reclaim_marker_honoured(ctx.control, &slot) {
                    for spec in make_private_plan(&target, ctx.entries) {
                        if let Err(outcome) = run_one(runner, &spec) {
                            return outcome;
                        }
                    }
                }
                continue;
            }
            let source = mount_dir.join(&record.subvolume);
            if !source.is_dir() {
                continue;
            }
            // #2238: a reclaimer holds the slot: it unmounted the bind
            // and drops the record next. The mount table was read
            // before this test, and every reclaimer takes the marker
            // before its first unmount, so a target unmounted by a
            // live reclaimer always finds its marker held.
            if reclaim_marker_honoured(ctx.control, &slot) {
                continue;
            }
            let _ = std::fs::create_dir_all(&target);
            for spec in bind_plan(&source, &target) {
                if let Err(outcome) = run_one(runner, &spec) {
                    return outcome;
                }
            }
            for view in peer_views(&target, ctx.entries) {
                if view == target {
                    continue;
                }
                let spec = spec(sudo_argv(&[
                    "mount".to_string(),
                    "--make-private".to_string(),
                    view.to_string_lossy().into_owned(),
                ]));
                if let Err(outcome) = run_one(runner, &spec) {
                    return outcome;
                }
            }
            if let Err(outcome) = verify_bind_after(runner, &target, "worktrees-image") {
                return outcome;
            }
            let recorded = BindRecord {
                subvolume: record.subvolume.clone(),
                mount_id: mount_id(&target),
                target: Some(target.to_string_lossy().into_owned()),
            };
            // Still under the records flock taken above (not
            // reentrant, so the locked writer is used directly).
            current.insert(slot.clone(), recorded);
            if let Err(message) = write_bind_records_locked(ctx.control, &current) {
                return wt_refusal(&message);
            }
        }
    }
    mounted_outcome(&settings, ctx.root, &mount_dir)
}

fn mounted_outcome(
    settings: &WorktreesImageSettings,
    root: &Path,
    mount_dir: &Path,
) -> HandlerOutcome {
    HandlerOutcome {
        exit: 0,
        stdout: format!(
            "mounted {} at {}{}\n",
            settings.image_file(root).display(),
            mount_dir.display(),
            if settings.direct() {
                ""
            } else {
                " (binds re-established)"
            }
        ),
        stderr: String::new(),
    }
}

/// `wrkslots worktrees-image unmount`.
pub(crate) fn wt_unmount(
    ctx: &WtCtx<'_>,
    settings: Option<WorktreesImageSettings>,
    runner: &dyn crate::image_ops::PrivilegedRunner,
) -> HandlerOutcome {
    let settings = match wt_settings(settings, ctx.skipped) {
        Ok(settings) => settings,
        Err(outcome) => return outcome,
    };
    let mount_dir = settings.mount_point(ctx.control, ctx.worktrees);
    for spec in unmount_plan(&mount_dir) {
        if let Err(outcome) = run_one(runner, &spec) {
            return outcome;
        }
    }
    HandlerOutcome {
        exit: 0,
        stdout: format!("unmounted {}\n", mount_dir.display()),
        stderr: String::new(),
    }
}

/// `wrkslots worktrees-image grow --to-size-bytes N`: truncate,
/// refresh each holder's loop capacity, resize to max.
pub(crate) fn wt_grow(
    ctx: &WtCtx<'_>,
    settings: Option<WorktreesImageSettings>,
    to_size_bytes: i64,
    runner: &dyn crate::image_ops::PrivilegedRunner,
) -> HandlerOutcome {
    let settings = match wt_settings(settings, ctx.skipped) {
        Ok(settings) => settings,
        Err(outcome) => return outcome,
    };
    let image_file = settings.image_file(ctx.root);
    let current = std::fs::metadata(&image_file).map(|m| m.len()).unwrap_or(0);
    if let Some(message) = grow_refusal(current, to_size_bytes as u64) {
        return wt_refusal(&message);
    }
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(&image_file) {
        let _ = file.set_len(to_size_bytes as u64);
    }
    // losetup -j through the runner, then the refresh plan.
    let list_spec = spec(sudo_argv(&[
        "losetup".to_string(),
        "-j".to_string(),
        image_file.to_string_lossy().into_owned(),
    ]));
    let devices = match run_one(runner, &list_spec) {
        Ok(outcome) => losetup_devices(&outcome.stdout),
        Err(outcome) => return outcome,
    };
    for spec_item in grow_plan(&devices, &settings.mount_point(ctx.control, ctx.worktrees)) {
        if let Err(outcome) = run_one(runner, &spec_item) {
            return outcome;
        }
    }
    HandlerOutcome {
        exit: 0,
        stdout: format!("grew {} to {} bytes\n", image_file.display(), to_size_bytes),
        stderr: String::new(),
    }
}

/// `wrkslots worktrees-image trim`: fstrim output or "trimmed".
pub(crate) fn wt_trim(
    ctx: &WtCtx<'_>,
    settings: Option<WorktreesImageSettings>,
    runner: &dyn crate::image_ops::PrivilegedRunner,
) -> HandlerOutcome {
    let settings = match wt_settings(settings, ctx.skipped) {
        Ok(settings) => settings,
        Err(outcome) => return outcome,
    };
    let plan = trim_plan(&settings.mount_point(ctx.control, ctx.worktrees));
    match run_one(runner, &plan[0]) {
        Ok(outcome) => {
            let text = outcome.stdout.trim();
            HandlerOutcome {
                exit: 0,
                stdout: format!("{}\n", if text.is_empty() { "trimmed" } else { text }),
                stderr: String::new(),
            }
        }
        Err(outcome) => outcome,
    }
}

/// Whether any process's cwd is inside `path`, mirroring Python
/// `process_inside` (a /proc scan; unreadable /proc counts as use).
pub(crate) fn process_inside(path: &Path) -> bool {
    let target = path.to_string_lossy().into_owned();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return true;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.bytes().all(|b| b.is_ascii_digit()) || name.is_empty() {
            continue;
        }
        if let Ok(cwd) = std::fs::read_link(entry.path().join("cwd")) {
            let cwd = cwd.to_string_lossy().into_owned();
            if cwd == target || cwd.starts_with(&format!("{target}/")) {
                return true;
            }
        }
    }
    false
}

fn copy_tree_skip_special(source: &Path, destination: &Path) -> Result<(), String> {
    // Mirrors shutil.copytree(symlinks=True, ignore=_skip_special):
    // links are recreated, special files are skipped.
    std::fs::create_dir_all(destination).map_err(|e| {
        format!(
            "cannot copy {} to {}: {e}",
            source.display(),
            destination.display()
        )
    })?;
    let mut entries: Vec<PathBuf> = std::fs::read_dir(source)
        .map_err(|e| format!("cannot copy {}: {e}", source.display()))?
        .flatten()
        .map(|e| e.path())
        .collect();
    entries.sort();
    for entry in entries {
        let target = destination.join(entry.file_name().expect("name"));
        let meta = entry.symlink_metadata().map_err(|e| e.to_string())?;
        let kind = meta.file_type();
        if kind.is_symlink() {
            let pointed = std::fs::read_link(&entry).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(&pointed, &target).map_err(|e| e.to_string())?;
        } else if kind.is_dir() {
            copy_tree_skip_special(&entry, &target)?;
        } else if kind.is_file() {
            std::fs::copy(&entry, &target).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// `wrkslots migrate SLOT` (#1161): copy one idle slot into the
/// worktrees image and bind it at the same path. `state` is the
/// injected mount classification of the image mount directory;
/// `mount_id` records a bind's live id. The registry/lock side
/// stays with the dispatch glue, as in the other handlers.
/// Unbind one slot, mirroring Python `unbind_slot`: hold the slot's
/// reclaim marker (#2238), unmount, then drop the record and the
/// marker under the records flock, so no re-establish binds the slot
/// in between and an interrupted remove retries from the bound state.
/// A failed unmount removes the marker and keeps the record.
pub(crate) fn unbind_slot(
    ctx: &WtCtx<'_>,
    slot: &str,
    slot_path: &Path,
    runner: &dyn crate::image_ops::PrivilegedRunner,
    proc_root: &Path,
) -> HandlerOutcome {
    let reclaim = match hold_reclaim_marker(ctx.control, slot, "wrkslots unbind") {
        Ok(reclaim) => reclaim,
        Err(message) => return wt_refusal(&message),
    };
    // #1733: privatise every view after the fence, then unmount with
    // a bounded busy retry; a still-busy unmount names its holders.
    let views = peer_views(slot_path, ctx.entries);
    let mut unmounted = false;
    for attempt in 0..UMOUNT_ATTEMPTS {
        let mut busy = false;
        let mut failed: Option<HandlerOutcome> = None;
        for spec in make_private_plan(slot_path, ctx.entries) {
            if let Err(outcome) = run_one(runner, &spec) {
                failed = Some(outcome);
                break;
            }
        }
        if failed.is_none() {
            for view in &views {
                let spec = spec(sudo_argv(&[
                    "umount".to_string(),
                    view.to_string_lossy().into_owned(),
                ]));
                match runner.run(&spec) {
                    Ok(outcome) if outcome.returncode == 0 => {}
                    Ok(outcome) => {
                        let detail = format!("{} {}", outcome.stdout, outcome.stderr);
                        if detail.to_lowercase().contains("busy") {
                            busy = true;
                        } else {
                            failed = Some(wt_refusal(&format!(
                                "{} failed: {}",
                                spec.argv.join(" "),
                                detail.trim()
                            )));
                        }
                        break;
                    }
                    Err(message) => {
                        failed = Some(wt_refusal(&message));
                        break;
                    }
                }
                if failed.is_some() {
                    break;
                }
            }
        }
        if failed.is_none() && !busy {
            unmounted = true;
            break;
        }
        if let Some(outcome) = failed {
            return outcome;
        }
        if attempt + 1 < UMOUNT_ATTEMPTS {
            // #1743: wait on holder re-checks, not a fixed sleep
            // budget. A holder proven older than the bind ends the
            // retry at once; otherwise rescan until the holder set
            // changes or vanishes, bounded by UMOUNT_RECHECKS.
            let bind_epoch = std::fs::metadata(slot_path)
                .and_then(|meta| meta.created())
                .ok()
                .and_then(|when| when.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|age| age.as_secs_f64());
            let holders_now = scan_mount_holders(proc_root, slot_path, ctx.entries);
            if let Some(holders) = &holders_now {
                if !holders.is_empty()
                    && holders
                        .iter()
                        .all(|holder| holder.proven_older_than(bind_epoch))
                {
                    break;
                }
            }
            let before: Vec<_> = holders_now
                .unwrap_or_default()
                .iter()
                .map(MountHolder::signature)
                .collect();
            for _recheck in 0..UMOUNT_RECHECKS {
                std::thread::sleep(std::time::Duration::from_millis(50));
                let current = scan_mount_holders(proc_root, slot_path, ctx.entries);
                let now: Vec<_> = current
                    .unwrap_or_default()
                    .iter()
                    .map(MountHolder::signature)
                    .collect();
                if now.is_empty() || now != before {
                    break;
                }
            }
        }
    }
    if !unmounted {
        let holders = describe_mount_holders(proc_root, slot_path, ctx.entries);
        return wt_refusal(&format!(
            "umount {}: target is busy after {UMOUNT_ATTEMPTS} attempts; still held by {holders}",
            slot_path.display()
        ));
    }
    let slot_name = slot.to_string();
    if let Err(message) = update_bind_records(ctx.control, |mut records| {
        records.remove(&slot_name);
        // Still under the records flock: the record and its marker
        // go together.
        reclaim.unlink();
        records
    }) {
        return wt_refusal(&message);
    }
    HandlerOutcome {
        exit: 0,
        stdout: String::new(),
        stderr: String::new(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn wt_migrate(
    ctx: &WtCtx<'_>,
    settings: Option<WorktreesImageSettings>,
    slot: &str,
    slot_path: &Path,
    state: &str,
    process_in_use: bool,
    owner_ids: (u32, u32),
    aside_suffix: &str,
    displaced_unused: &dyn Fn(&Path) -> Result<(), String>,
    mount_id: &dyn Fn(&Path) -> Option<i64>,
    runner: &dyn crate::image_ops::PrivilegedRunner,
) -> HandlerOutcome {
    let settings = match wt_settings_for(settings, ctx.skipped, "migrate") {
        Ok(settings) => settings,
        Err(outcome) => return outcome,
    };
    if state != MOUNTED {
        return wt_refusal_for(
            &format!("worktrees image is {state}; run 'wrkslots worktrees-image mount' first"),
            "migrate",
        );
    }
    if !slot_path.is_dir() {
        return wt_refusal_for(
            &format!("slot directory is missing: {}", slot_path.display()),
            "migrate",
        );
    }
    let records = match load_bind_records(ctx.control) {
        Ok(records) => records,
        Err(message) => return wt_refusal_for(&message, "migrate"),
    };
    if records.contains_key(slot) {
        return HandlerOutcome {
            exit: 0,
            stdout: format!("{slot} is already bound from the worktrees image\n"),
            stderr: String::new(),
        };
    }
    if process_in_use {
        return wt_refusal_for(
            &format!(
                "a process is working inside {}; migrate only a stopped slot",
                slot_path.display()
            ),
            "migrate",
        );
    }
    let before = listing_signature(slot_path);
    let mount_dir = image_mount_dir(ctx.control);
    let subvolume = mount_dir.join(slot);
    if subvolume.exists() {
        return wt_refusal_for(
            &format!(
                "image subvolume already exists: {}; inspect it first",
                subvolume.display()
            ),
            "migrate",
        );
    }
    for spec in subvolume_plan(
        &subvolume,
        settings.slot_quota_bytes,
        owner_ids.0,
        owner_ids.1,
    ) {
        if let Err(outcome) = run_one_for(runner, &spec, "migrate") {
            return outcome;
        }
    }
    if let Err(message) = copy_tree_skip_special(slot_path, &subvolume) {
        // A failed copy leaves no partial subvolume behind.
        let delete = spec(sudo_argv(&[
            "btrfs".to_string(),
            "subvolume".to_string(),
            "delete".to_string(),
            subvolume.to_string_lossy().into_owned(),
        ]));
        let _ = runner.run(&delete);
        return HandlerOutcome {
            exit: 1,
            stdout: String::new(),
            stderr: format!("{message}\n"),
        };
    }
    let before_git = git_state_signature(slot_path);
    if listing_signature(&subvolume) != before || git_state_signature(&subvolume) != before_git {
        let delete = spec(sudo_argv(&[
            "btrfs".to_string(),
            "subvolume".to_string(),
            "delete".to_string(),
            subvolume.to_string_lossy().into_owned(),
        ]));
        let _ = runner.run(&delete);
        return wt_refusal_for(
            "migrated copy does not match the slot file by file; original kept",
            "migrate",
        );
    }
    // Reclaim (#1149): move the verified original aside, bind at
    // the original path, prove the displaced tree unused, delete.
    let displaced = slot_path
        .parent()
        .map(|parent| parent.join(format!(".{slot}.premigrate-{aside_suffix}")))
        .unwrap_or_default();
    if let Err(error) = std::fs::rename(slot_path, &displaced) {
        return HandlerOutcome {
            exit: 1,
            stdout: String::new(),
            stderr: format!("{error}\n"),
        };
    }
    let bind_result = bind_plan(&mount_dir.join(slot), slot_path)
        .iter()
        .try_for_each(|item| run_one_for(runner, item, "migrate").map(|_| ()));
    if let Err(outcome) = bind_result {
        if slot_path.is_dir()
            && std::fs::read_dir(slot_path)
                .map(|mut it| it.next().is_none())
                .unwrap_or(false)
        {
            let _ = std::fs::remove_dir(slot_path);
        }
        let _ = std::fs::rename(&displaced, slot_path);
        let delete = spec(sudo_argv(&[
            "btrfs".to_string(),
            "subvolume".to_string(),
            "delete".to_string(),
            subvolume.to_string_lossy().into_owned(),
        ]));
        let _ = runner.run(&delete);
        return outcome;
    }
    if let Err(outcome) = verify_bind_after(runner, slot_path, "migrate") {
        if slot_path.is_dir()
            && std::fs::read_dir(slot_path)
                .map(|mut it| it.next().is_none())
                .unwrap_or(false)
        {
            let _ = std::fs::remove_dir(slot_path);
        }
        let _ = std::fs::rename(&displaced, slot_path);
        let delete = spec(sudo_argv(&[
            "btrfs".to_string(),
            "subvolume".to_string(),
            "delete".to_string(),
            subvolume.to_string_lossy().into_owned(),
        ]));
        let _ = runner.run(&delete);
        return outcome;
    }
    let recorded = BindRecord {
        subvolume: slot.to_string(),
        mount_id: mount_id(slot_path),
        target: Some(slot_path.to_string_lossy().into_owned()),
    };
    let slot_name = slot.to_string();
    let _ = update_bind_records(ctx.control, move |mut current| {
        current.insert(slot_name, recorded);
        current
    });
    if let Err(reason) = displaced_unused(&displaced) {
        return wt_refusal_for(
            &format!(
                "migrated {slot} into the worktrees image, bound at {}, but the verified original at {} could not be proven unused for reclaim: {reason}; delete it once inspected",
                slot_path.display(),
                displaced.display()
            ),
            "migrate",
        );
    }
    if let Err(error) = std::fs::remove_dir_all(&displaced) {
        return wt_refusal_for(
            &format!(
                "migrated {slot} into the worktrees image, bound at {}, but the verified original remains at {}: {error}; delete it once inspected",
                slot_path.display(),
                displaced.display()
            ),
            "migrate",
        );
    }
    HandlerOutcome {
        exit: 0,
        stdout: format!(
            "migrated {slot} into the worktrees image, bound at {} (original reclaimed)\n",
            slot_path.display()
        ),
        stderr: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_root(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wrkslotsd-wt-image-{tag}-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn settings_validation_matches_python() {
        let ok =
            settings_from_obj(&json!({"path": "wt.img", "size_bytes": 1073741824})).expect("ok");
        assert_eq!(ok.filesystem, "btrfs");
        assert_eq!(ok.mount, "kernel");
        assert_eq!(ok.mount_at, "binds");
        assert_eq!(ok.quota_mode, "simple");
        assert!(!ok.direct());
        let direct = settings_from_obj(
            &json!({"path": "wt.img", "size_bytes": 1073741824, "mount_at": "worktrees_dir", "quota_mode": "full"}),
        )
        .expect("direct ok");
        assert!(direct.direct());
        assert_eq!(direct.quota_mode, "full");
        assert!(settings_from_obj(
            &json!({"path": "wt.img", "size_bytes": 1073741824, "mount_at": "elsewhere"})
        )
        .is_err());
        assert!(settings_from_obj(
            &json!({"path": "wt.img", "size_bytes": 1073741824, "quota_mode": "none"})
        )
        .is_err());
        assert!(
            settings_from_obj(&json!({"path": "../wt.img", "size_bytes": 1073741824})).is_err()
        );
        assert!(settings_from_obj(&json!({"path": "wt.img", "size_bytes": 5})).is_err());
        let multi = settings_from_obj(
            &json!({"path": "wt.img", "size_bytes": 1073741824, "eden_backing_repo": ["alpha", "beta"]}),
        )
        .expect("list ok");
        assert_eq!(
            multi.eden_backing_repos,
            Some(vec![
                ("alpha".to_string(), "alpha".to_string()),
                ("beta".to_string(), "beta".to_string())
            ])
        );
        assert_eq!(multi.eden_backing_repo(), None);
        let mapped = settings_from_obj(
            &json!({"path": "wt.img", "size_bytes": 1073741824, "eden_backing_repo": {"alpha": "team/alpha-store"}}),
        )
        .expect("map ok");
        assert_eq!(mapped.eden_backing_repo(), Some("alpha"));
        for bad in [
            json!(["alpha", "alpha"]),
            json!({"alpha": "../escape"}),
            json!({"alpha": "/absolute"}),
            json!({"alpha": "a/../b"}),
            json!([]),
            json!({}),
        ] {
            assert!(
                settings_from_obj(
                    &json!({"path": "wt.img", "size_bytes": 1073741824, "eden_backing_repo": bad})
                )
                .is_err(),
                "{bad}"
            );
        }
        let fuse = settings_from_obj(
            &json!({"path": "wt.img", "size_bytes": 1073741824, "mount": "fuse"}),
        )
        .expect_err("fuse refused");
        assert!(fuse.contains("no unprivileged FUSE driver"), "{fuse}");
    }

    #[test]
    fn normalized_eden_backing_reads_back_in_configuration_order() {
        // Through `load_config`, not a hand-built section: a direct
        // raw object is exactly how the normalized pairs went
        // unread by every image command (#1567).
        for (label, spelling, want) in [
            (
                "scalar",
                "  eden_backing_repo: repo\n",
                vec![("repo", "repo")],
            ),
            (
                "list",
                "  eden_backing_repo: [repo-z, repo-a, repo-m]\n",
                vec![
                    ("repo-z", "repo-z"),
                    ("repo-a", "repo-a"),
                    ("repo-m", "repo-m"),
                ],
            ),
            (
                "map",
                "  eden_backing_repo:\n    zeta: zeta-store\n    alpha: team/alpha-store\n",
                vec![("zeta", "zeta-store"), ("alpha", "team/alpha-store")],
            ),
        ] {
            let root = temp_root(label);
            std::fs::create_dir_all(root.join("worktrees")).expect("worktrees");
            std::fs::write(root.join("live.py"), "# probe\n").expect("probe");
            std::fs::write(
                root.join(".wrkslots.yml"),
                format!(
                    "schema: 2\nmachine: node-a\nworktrees_dir: worktrees\n\
                     default_remote: origin\n\
                     default_landed_ref: refs/remotes/origin/main\n\
                     heartbeat_ttl_seconds: 60\nliveness_command: live.py\n\
                     worktrees_image:\n  path: wt.img\n  size_bytes: 2147483648\n{spelling}"
                ),
            )
            .expect("config");
            let config =
                crate::config_validate::load_config(Some(&root), None).expect("load config");
            let section = config.get("worktrees_image").expect("section");
            let settings = settings_from_normalized_obj(section).expect("normalized settings");
            assert_eq!(
                settings.eden_backing_repos,
                Some(
                    want.iter()
                        .map(|(name, suffix)| (name.to_string(), suffix.to_string()))
                        .collect::<Vec<_>>()
                ),
                "{label}"
            );
            // The raw parser still refuses the pairs, as Python's
            // refuses a config that spells them.
            assert!(settings_from_obj(section).is_err(), "{label}");
            std::fs::remove_dir_all(&root).expect("cleanup");
        }
        // A JSON document keeps its map order the same way: the strict
        // visitor collects pairs in document order.
        let root = temp_root("json-map");
        std::fs::create_dir_all(root.join("worktrees")).expect("worktrees");
        std::fs::write(root.join("live.py"), "# probe\n").expect("probe");
        std::fs::write(
            root.join(".wrkslots.yml"),
            r#"{"schema": 2, "machine": "node-a", "worktrees_dir": "worktrees", "default_remote": "origin", "default_landed_ref": "refs/remotes/origin/main", "heartbeat_ttl_seconds": 60, "liveness_command": "live.py", "worktrees_image": {"path": "wt.img", "size_bytes": 2147483648, "eden_backing_repo": {"zeta": "zeta-store", "alpha": "team/alpha-store"}}}"#,
        )
        .expect("config");
        let config = crate::config_validate::load_config(Some(&root), None).expect("load config");
        let settings =
            settings_from_normalized_obj(config.get("worktrees_image").expect("section"))
                .expect("normalized settings");
        assert_eq!(
            settings.eden_backing_repos,
            Some(vec![
                ("zeta".to_string(), "zeta-store".to_string()),
                ("alpha".to_string(), "team/alpha-store".to_string()),
            ])
        );
        std::fs::remove_dir_all(&root).expect("cleanup");
        let base = |eden: Value| json!({"path": "wt.img", "size_bytes": 1073741824, "eden_backing_repo": eden});
        assert_eq!(
            settings_from_normalized_obj(&json!({"path": "wt.img", "size_bytes": 1073741824}))
                .expect("absent")
                .eden_backing_repos,
            None
        );
        assert_eq!(
            settings_from_normalized_obj(&base(Value::Null))
                .expect("null")
                .eden_backing_repos,
            None
        );
        for bad in [
            json!([]),
            json!("repo"),
            json!(["repo"]),
            json!([["repo"]]),
            json!([["repo", "repo", "extra"]]),
            json!([["repo", 1]]),
            json!([[1, "repo"]]),
            json!({"repo": "repo"}),
            json!(5),
        ] {
            let error = settings_from_normalized_obj(&base(bad.clone()))
                .expect_err("malformed pairs refuse");
            assert!(error.starts_with("internal error:"), "{bad}: {error}");
        }
        for bad in [
            json!([["repo", "repo"], ["repo", "other"]]),
            json!([["repo", "../escape"]]),
            json!([["validate", "validate"]]),
        ] {
            assert!(
                settings_from_normalized_obj(&base(bad.clone())).is_err(),
                "{bad}"
            );
        }
        assert_eq!(
            settings_from_normalized_obj(&json!([])),
            settings_from_obj(&json!([]))
        );
    }

    #[test]
    fn classify_and_records_and_signature() {
        let root = temp_root("classify");
        let slots = root.join("slots");
        assert_eq!(classify_mount(&slots, &[], false, true), MISSING);
        assert_eq!(classify_mount(&slots, &[], true, true), NOT_MOUNTED);
        assert_eq!(
            classify_mount(&slots, &[], true, false),
            NOT_EMPTY_UNMOUNTED
        );
        let btrfs = [MountEntry {
            mount_point: slots.clone(),
            fstype: "btrfs".to_string(),
            source: "/dev/loop0".to_string(),
            device: "0:7".to_string(),
            root: "/".to_string(),
            propagation: String::new(),
            options: String::new(),
        }];
        assert_eq!(classify_mount(&slots, &btrfs, true, false), MOUNTED);

        let control = root.join("control");
        std::fs::create_dir_all(&control).expect("control");
        let mut records = BTreeMap::new();
        records.insert(
            "slot-a".to_string(),
            BindRecord {
                subvolume: "slot-a".to_string(),
                mount_id: Some(42),
                target: None,
            },
        );
        save_bind_records(&control, &records).expect("save");
        assert_eq!(load_bind_records(&control).expect("load"), records);

        std::fs::create_dir_all(root.join("tree/sub")).expect("tree");
        std::fs::write(root.join("tree/sub/file.txt"), "abc").expect("file");
        let signature = listing_signature(&root.join("tree"));
        assert!(signature.iter().any(|row| row.0 == "sub" && row.1 == "dir"));
        assert!(signature.iter().any(|row| row.0 == "sub/file.txt"
            && row.1 == "file"
            && row.2 == 3
            && row.4.len() == 64));
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn ops_plans_match_python_argv() {
        use crate::image_ops::RunOutcome;
        use std::cell::RefCell;

        struct Fake {
            calls: RefCell<Vec<Vec<String>>>,
            returncode: i32,
        }
        impl PrivilegedRunner for Fake {
            fn run(&self, spec: &CommandSpec) -> Result<RunOutcome, String> {
                self.calls.borrow_mut().push(spec.argv.clone());
                Ok(RunOutcome {
                    returncode: self.returncode,
                    stdout: String::new(),
                    stderr: "boom".to_string(),
                })
            }
        }

        let file = Path::new("/proj/wt.img");
        let point = Path::new("/proj/worktrees/.slots-image");
        let format = create_format_plan(file);
        assert_eq!(format[0].argv, ["chattr", "+C", "/proj/wt.img"]);
        assert_eq!(format[1].argv[0..3], ["sudo", "-n", "mkfs.btrfs"]);
        let mount = mount_plan(file, point);
        assert!(mount[0]
            .argv
            .contains(&"loop,compress=zstd:3,noatime".to_string()));
        assert_eq!(mount[1].argv[2], "btrfs");
        assert!(mount_refusal(WRONG_MOUNT, point).is_some());
        assert!(mount_refusal(MOUNTED, point).is_none());
        assert_eq!(
            losetup_devices("/dev/loop3: [0806]:1 (/x)\n/dev/loop4: [0806]:2 (/x)\n"),
            ["/dev/loop3", "/dev/loop4"]
        );
        let grow = grow_plan(&["/dev/loop3".to_string()], point);
        assert_eq!(grow.len(), 2);
        assert!(grow_refusal(10, 10).is_some());

        let fake = Fake {
            calls: RefCell::new(Vec::new()),
            returncode: 0,
        };
        run_sequence(&fake, &mount).expect("sequence");
        assert_eq!(fake.calls.borrow().len(), 2);
        let failing = Fake {
            calls: RefCell::new(Vec::new()),
            returncode: 1,
        };
        let error = run_sequence(&failing, &mount).expect_err("failure string");
        assert!(error.contains("failed: boom"), "{error}");
    }

    #[test]
    fn handlers_match_python_outputs() {
        use crate::image_ops::RunOutcome;
        use std::cell::RefCell;
        struct Fake {
            calls: RefCell<Vec<Vec<String>>>,
        }
        impl crate::image_ops::PrivilegedRunner for Fake {
            fn run(&self, spec: &CommandSpec) -> Result<RunOutcome, String> {
                self.calls.borrow_mut().push(spec.argv.clone());
                let stdout = if spec.argv.iter().any(|a| a == "-j") {
                    "/dev/loop3: [0806]:1 (/x)\n".to_string()
                } else {
                    String::new()
                };
                Ok(RunOutcome {
                    returncode: 0,
                    stdout,
                    stderr: String::new(),
                })
            }
        }
        let root = temp_root("handlers");
        let control = root.join("control");
        let worktrees = root.join("worktrees");
        std::fs::create_dir_all(&control).expect("control");
        std::fs::create_dir_all(&worktrees).expect("worktrees");
        let settings = WorktreesImageSettings {
            relative_path: "wt.img".to_string(),
            size_bytes: 2 * 1_073_741_824,
            filesystem: "btrfs".to_string(),
            mount: "kernel".to_string(),
            slot_quota_bytes: None,
            machines: None,
            mount_at: "binds".to_string(),
            quota_mode: "simple".to_string(),
            eden_backing_repos: None,
        };
        let ctx = WtCtx {
            root: &root,
            control: &control,
            worktrees: &worktrees,
            entries: &[],
            skipped: None,
        };

        // Unconfigured refuses for every handler entry point.
        assert_eq!(wt_status(&ctx, None, "human").exit, 3);

        // Status on a sparse temp image, unmounted (empty mount dir).
        std::fs::create_dir_all(control.join(IMAGE_MOUNT_NAME)).expect("mount dir");
        std::fs::File::create(settings.image_file(&root))
            .expect("img")
            .set_len(2 * 1_073_741_824)
            .expect("size");
        let human = wt_status(&ctx, Some(settings.clone()), "human");
        assert!(
            human.stdout.contains("state=not-mounted"),
            "{}",
            human.stdout
        );
        assert!(
            human
                .stdout
                .contains("remedy: wrkslots worktrees-image mount"),
            "{}",
            human.stdout
        );
        let json_out = wt_status(&ctx, Some(settings.clone()), "json");
        assert!(
            json_out.stdout.contains("\"state\": \"not-mounted\""),
            "{}",
            json_out.stdout
        );

        let fake = Fake {
            calls: RefCell::new(Vec::new()),
        };
        let created = wt_create(&ctx, Some(settings.clone()), &fake);
        assert_eq!(created.exit, 3); // already exists from the status fixture
        std::fs::remove_file(settings.image_file(&root)).expect("remove");
        let created = wt_create(&ctx, Some(settings.clone()), &fake);
        assert_eq!(created.exit, 0, "{}", created.stderr);
        assert!(created.stdout.starts_with("created "));

        let fake = Fake {
            calls: RefCell::new(Vec::new()),
        };
        let mounted = wt_mount(&ctx, Some(settings.clone()), &|_| Some(42), &fake);
        assert_eq!(mounted.exit, 0, "{}", mounted.stderr);
        let fake = Fake {
            calls: RefCell::new(Vec::new()),
        };
        let grown = wt_grow(&ctx, Some(settings.clone()), 4 * 1_073_741_824, &fake);
        assert_eq!(grown.exit, 0, "{}", grown.stderr);
        assert!(
            grown.stdout.contains("to 4294967296 bytes"),
            "{}",
            grown.stdout
        );
        let trimmed = wt_trim(&ctx, Some(settings.clone()), &fake);
        assert_eq!(trimmed.stdout, "trimmed\n");
        let unmounted = wt_unmount(&ctx, Some(settings), &fake);
        assert_eq!(unmounted.exit, 0);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn verify_bind_private_refuses_missing_and_shared() {
        let target = Path::new("/slots/s1");
        assert!(verify_bind_private(target, &[]).is_err());
        let entry = |propagation: &str| MountEntry {
            mount_point: target.to_path_buf(),
            fstype: "btrfs".to_string(),
            source: "/dev/loop1".to_string(),
            device: "0:41".to_string(),
            root: "/s1".to_string(),
            propagation: propagation.to_string(),
            options: String::new(),
        };
        let shared = verify_bind_private(target, &[entry("shared:1129")]).unwrap_err();
        assert!(shared.contains("still shared"), "{shared}");
        assert!(verify_bind_private(target, &[entry("")]).is_ok());
        assert!(verify_bind_private(target, &[entry("master:8")]).is_ok());
    }

    #[test]
    fn unbind_drops_record_only_after_successful_unmount() {
        use crate::image_ops::RunOutcome;
        struct Fake {
            returncode: i32,
        }
        impl crate::image_ops::PrivilegedRunner for Fake {
            fn run(&self, _spec: &CommandSpec) -> Result<RunOutcome, String> {
                Ok(RunOutcome {
                    returncode: self.returncode,
                    stdout: String::new(),
                    stderr: "unmount failed".to_string(),
                })
            }
        }
        let root = temp_root("unbind");
        let control = root.join("control");
        let worktrees = root.join("worktrees");
        std::fs::create_dir_all(&control).expect("control");
        std::fs::create_dir_all(&worktrees).expect("worktrees");
        let slot_path = worktrees.join("slot-a");
        std::fs::create_dir_all(&slot_path).expect("slot");
        let mut records = BTreeMap::new();
        records.insert(
            "slot-a".to_string(),
            BindRecord {
                subvolume: "slot-a".to_string(),
                mount_id: Some(9),
                target: Some(slot_path.to_string_lossy().into_owned()),
            },
        );
        save_bind_records(&control, &records).expect("seed record");
        let ctx = WtCtx {
            root: &root,
            control: &control,
            worktrees: &worktrees,
            entries: &[],
            skipped: None,
        };
        let proc_root = root.join("proc");
        std::fs::create_dir_all(&proc_root).expect("proc root");
        let failed = unbind_slot(
            &ctx,
            "slot-a",
            &slot_path,
            &Fake { returncode: 1 },
            &proc_root,
        );
        assert_eq!(failed.exit, 3);
        assert!(
            load_bind_records(&control)
                .expect("records after failed unmount")
                .contains_key("slot-a"),
            "failed unmount must keep the bind record"
        );
        let done = unbind_slot(
            &ctx,
            "slot-a",
            &slot_path,
            &Fake { returncode: 0 },
            &proc_root,
        );
        assert_eq!(done.exit, 0, "{}", done.stderr);
        assert!(
            !load_bind_records(&control)
                .expect("records after unmount")
                .contains_key("slot-a"),
            "successful unmount must drop the bind record"
        );
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn bind_plan_privatizes_and_holders_are_named() {
        // #1733: bind creation privatises; peer views share the
        // bind identity; a busy holder is named by pid and unit.
        let plan = bind_plan(Path::new("/img/s1"), Path::new("/slots/s1"));
        assert_eq!(plan.len(), 2);
        assert!(plan[1].argv.contains(&"--make-private".to_string()));
        let entries = vec![
            MountEntry {
                mount_point: PathBuf::from("/slots/s1"),
                fstype: "btrfs".to_string(),
                source: "/dev/loop9".to_string(),
                device: "0:999".to_string(),
                root: "/s1".to_string(),
                propagation: "shared:42".to_string(),
                options: String::new(),
            },
            MountEntry {
                mount_point: PathBuf::from("/mirror/s1"),
                fstype: "btrfs".to_string(),
                source: "/dev/loop9".to_string(),
                device: "0:999".to_string(),
                root: "/s1".to_string(),
                propagation: "shared:42".to_string(),
                options: String::new(),
            },
        ];
        assert_eq!(
            peer_views(Path::new("/slots/s1"), &entries),
            [PathBuf::from("/mirror/s1"), PathBuf::from("/slots/s1")]
        );
        assert_eq!(make_private_plan(Path::new("/slots/s1"), &entries).len(), 2);

        let root = temp_root("holders");
        let proc_root = root.join("proc");
        let holder = proc_root.join("4321");
        std::fs::create_dir_all(&holder).expect("holder");
        std::fs::write(
            holder.join("mountinfo"),
            "36 25 0:999 /s1 /slots/s1 rw,relatime shared:7 - btrfs /dev/loop9 rw\n",
        )
        .expect("mountinfo");
        std::fs::write(
            holder.join("cgroup"),
            "0::/system.slice/holder-crash.service\n",
        )
        .expect("cgroup");
        assert_eq!(
            describe_mount_holders(&proc_root, Path::new("/slots/s1"), &entries),
            "pid 4321 (holder-crash.service)"
        );
        // #1743: comm and namespace id join the unit in the naming,
        // and a holder's age against the bind is proven, not guessed.
        std::fs::write(holder.join("comm"), "old-svc\n").expect("comm");
        std::fs::create_dir_all(holder.join("ns")).expect("ns");
        std::os::unix::fs::symlink("mnt:[4026532001]", holder.join("ns/mnt")).expect("ns link");
        let mut fields = vec!["0"; 20];
        fields[0] = "S";
        fields[19] = "50000";
        std::fs::write(
            holder.join("stat"),
            format!("4321 (old-svc) {}\n", fields.join(" ")),
        )
        .expect("stat");
        std::fs::write(proc_root.join("stat"), "btime 0\n").expect("boot");
        assert_eq!(
            describe_mount_holders(&proc_root, Path::new("/slots/s1"), &entries),
            "pid 4321 (old-svc, mnt:[4026532001], holder-crash.service)"
        );
        let holders =
            scan_mount_holders(&proc_root, Path::new("/slots/s1"), &entries).expect("scan");
        assert_eq!(holders.len(), 1);
        assert!(holders[0].proven_older_than(Some(1000.0)));
        assert!(!holders[0].proven_older_than(Some(100.0)));
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn journaled_slots_are_not_rebound() {
        // #1733: finish and seal journals block re-establishing.
        let root = temp_root("journaled");
        std::fs::create_dir_all(&root).expect("control");
        std::fs::write(
            root.join("FINISH.1.s1.journal"),
            "{\"kind\":\"finish\",\"slot\":\"s1\"}",
        )
        .expect("finish");
        std::fs::write(
            root.join("VALIDATE-BATCH-SEAL.testhost.journal"),
            "{\"kind\":\"validate-batch-seal\",\"targets\":[{\"slot\":\"s2\"}]}",
        )
        .expect("seal");
        let slots = removal_journaled_slots(&root);
        assert!(slots.contains("s1") && slots.contains("s2"));
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn unbind_busy_names_holders_after_bounded_retries() {
        use crate::image_ops::RunOutcome;
        use std::cell::RefCell;
        struct Busy {
            umounts: RefCell<usize>,
        }
        impl crate::image_ops::PrivilegedRunner for Busy {
            fn run(&self, spec: &CommandSpec) -> Result<RunOutcome, String> {
                let busy = spec.argv.iter().any(|arg| arg == "umount");
                if busy {
                    *self.umounts.borrow_mut() += 1;
                }
                Ok(RunOutcome {
                    returncode: if busy { 1 } else { 0 },
                    stdout: String::new(),
                    stderr: if busy {
                        "umount: target is busy".to_string()
                    } else {
                        String::new()
                    },
                })
            }
        }
        let root = temp_root("unbind-busy");
        let control = root.join("control");
        let worktrees = root.join("worktrees");
        std::fs::create_dir_all(&control).expect("control");
        std::fs::create_dir_all(&worktrees).expect("worktrees");
        let slot_path = worktrees.join("slot-a");
        std::fs::create_dir_all(&slot_path).expect("slot");
        let ctx = WtCtx {
            root: &root,
            control: &control,
            worktrees: &worktrees,
            entries: &[],
            skipped: None,
        };
        let busy = Busy {
            umounts: RefCell::new(0),
        };
        // An empty fake /proc: the retry is bounded by attempts, and
        // rescanning the host's whole process table between them made
        // this test's duration a function of host size and load.
        let proc_root = root.join("proc");
        std::fs::create_dir_all(&proc_root).expect("proc root");
        let outcome = unbind_slot(&ctx, "slot-a", &slot_path, &busy, &proc_root);
        assert_eq!(outcome.exit, 3);
        assert!(
            outcome.stderr.contains("target is busy after 3 attempts"),
            "{}",
            outcome.stderr
        );
        assert_eq!(*busy.umounts.borrow(), UMOUNT_ATTEMPTS);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn migrate_handlers_match_contract() {
        use crate::image_ops::RunOutcome;
        use std::cell::RefCell;
        struct Fake {
            calls: RefCell<Vec<Vec<String>>>,
        }
        impl crate::image_ops::PrivilegedRunner for Fake {
            fn run(&self, spec: &CommandSpec) -> Result<RunOutcome, String> {
                self.calls.borrow_mut().push(spec.argv.clone());
                Ok(RunOutcome {
                    returncode: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
        }
        let root = temp_root("migrate");
        let control = root.join("control");
        let worktrees = root.join("worktrees");
        let mount_dir = image_mount_dir(&control);
        std::fs::create_dir_all(&mount_dir).expect("mount dir");
        let slot_path = worktrees.join("slot-a");
        std::fs::create_dir_all(slot_path.join("sub")).expect("slot");
        std::fs::write(slot_path.join("sub/file.txt"), "abc").expect("file");
        let settings = WorktreesImageSettings {
            relative_path: "wt.img".into(),
            size_bytes: 1073741824,
            filesystem: "btrfs".into(),
            mount: "kernel".into(),
            slot_quota_bytes: None,
            machines: None,
            mount_at: "binds".to_string(),
            quota_mode: "simple".to_string(),
            eden_backing_repos: None,
        };
        let ctx = WtCtx {
            root: &root,
            control: &control,
            worktrees: &worktrees,
            entries: &[],
            skipped: None,
        };
        let fake = Fake {
            calls: RefCell::new(Vec::new()),
        };
        let outcome = wt_migrate(
            &ctx,
            Some(settings.clone()),
            "slot-a",
            &slot_path,
            MOUNTED,
            false,
            (1000, 1000),
            "0123abcd0123abcd",
            &|_: &Path| Ok(()),
            &|_| Some(9),
            &fake,
        );
        assert_eq!(outcome.exit, 0, "{}", outcome.stderr);
        assert!(outcome.stdout.contains("original reclaimed"));
        assert!(!worktrees
            .join(".slot-a.premigrate-0123abcd0123abcd")
            .exists());
        assert!(mount_dir.join("slot-a/sub/file.txt").exists());
        std::fs::create_dir_all(&slot_path).expect("bound slot dir");
        let again = wt_migrate(
            &ctx,
            Some(settings.clone()),
            "slot-a",
            &slot_path,
            MOUNTED,
            false,
            (1000, 1000),
            "0123abcd0123abcd",
            &|_: &Path| Ok(()),
            &|_| Some(9),
            &fake,
        );
        assert!(again.stdout.contains("already bound"));
        let unmounted = wt_migrate(
            &ctx,
            Some(settings),
            "slot-b",
            &slot_path,
            NOT_MOUNTED,
            false,
            (1000, 1000),
            "0123abcd0123abcd",
            &|_: &Path| Ok(()),
            &|_| None,
            &fake,
        );
        assert_eq!(unmounted.exit, 3);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn machines_scope_matches_python() {
        let base = json!({"path": "wt.img", "size_bytes": 1073741824});
        let mut scoped = base.clone();
        scoped["machines"] = json!(["image-host"]);
        let settings = settings_from_obj(&scoped).expect("scoped");
        assert!(settings.applies_on("image-host"));
        assert!(!settings.applies_on("donor-host"));
        assert_eq!(
            settings.skipped_reason("donor-host").as_deref(),
            Some("configuration.worktrees_image applies on machines [image-host] only; this host is donor-host")
        );
        let root = Path::new("/proj");
        let worktrees = Path::new("/proj/worktrees");
        let (named, skipped) =
            parse_worktrees_image(Some(&scoped), root, worktrees, "image-host").expect("named");
        assert!(named.is_some() && skipped.is_none());
        let (unnamed, reason) =
            parse_worktrees_image(Some(&scoped), root, worktrees, "donor-host").expect("unnamed");
        assert!(unnamed.is_none());
        assert!(reason.expect("reason").contains("image-host"));
        let (unscoped, skipped) =
            parse_worktrees_image(Some(&base), root, worktrees, "any-host").expect("unscoped");
        assert!(unscoped.is_some() && skipped.is_none());
        for machines in [
            json!([]),
            json!("image-host"),
            json!([""]),
            json!(["  "]),
            json!([7]),
            json!(["a", "a"]),
            json!(["a", 1]),
        ] {
            let mut bad = base.clone();
            bad["machines"] = machines;
            assert!(settings_from_obj(&bad).is_err(), "{bad}");
        }
        // Handler refusal on an unlisted host has Python's wording.
        let root = temp_root("scope");
        let control = root.join("control");
        let worktrees = root.join("worktrees");
        let ctx = WtCtx {
            root: &root,
            control: &control,
            worktrees: &worktrees,
            entries: &[],
            skipped: Some("configuration.worktrees_image applies on machines [image-host] only; this host is donor-host"),
        };
        let outcome = wt_status(&ctx, None, "human");
        assert_eq!(outcome.exit, 3);
        assert!(outcome.stderr.contains("worktrees_image does not apply on this host: configuration.worktrees_image applies on machines [image-host] only"), "{}", outcome.stderr);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    // --- #2238: reclaim markers. Fake runners only; nothing mounts. A
    // flock held on one open file description blocks a test made
    // through another, even in one process.

    #[test]
    fn reclaim_marker_states_and_listing() {
        let control = temp_root("reclaim-states");
        assert_eq!(reclaim_marker_state(&control, "s1"), None);
        std::fs::write(reclaim_marker_path(&control, "s2"), "{}\n").expect("stale");
        assert_eq!(reclaim_marker_state(&control, "s2"), Some(RECLAIM_STALE));
        std::fs::create_dir(reclaim_marker_path(&control, "s3")).expect("dir");
        assert_eq!(
            reclaim_marker_state(&control, "s3"),
            Some(RECLAIM_UNVERIFIABLE)
        );
        std::fs::write(control.join("RECLAIM.lock"), "").expect("names no slot");
        let hold = hold_reclaim_marker(&control, "s1", "test").expect("hold");
        assert_eq!(reclaim_marker_state(&control, "s1"), Some(RECLAIM_LIVE));
        assert!(reclaim_marker_honoured(&control, "s1"));
        assert!(!reclaim_marker_honoured(&control, "s2"));
        assert!(reclaim_marker_honoured(&control, "s3"));
        let payload: Value = serde_json::from_str(
            &std::fs::read_to_string(reclaim_marker_path(&control, "s1")).expect("payload"),
        )
        .expect("json payload");
        assert_eq!(payload["kind"], "wrkslots-bind-reclaim");
        assert_eq!(payload["version"], 1);
        assert_eq!(payload["slot"], "s1");
        assert_eq!(payload["writer"], "test");
        let listed: Vec<(String, &str)> = reclaim_markers(&control).into_iter().collect();
        assert_eq!(
            listed,
            vec![
                ("s1".to_string(), RECLAIM_LIVE),
                ("s2".to_string(), RECLAIM_STALE),
                ("s3".to_string(), RECLAIM_UNVERIFIABLE),
            ]
        );
        drop(hold);
        assert!(!reclaim_marker_path(&control, "s1").exists());
        std::fs::remove_dir_all(&control).expect("cleanup");
    }

    #[test]
    fn a_second_reclaimer_of_one_slot_refuses_after_its_deadline() {
        let control = temp_root("reclaim-busy");
        let hold = hold_reclaim_marker(&control, "s1", "first").expect("first");
        let second = hold_reclaim_marker_until(
            &control,
            "s1",
            "second",
            std::time::Instant::now() + Duration::from_millis(200),
        );
        let Err(message) = second else {
            panic!("a second reclaimer must not take a held marker");
        };
        assert!(message.contains("reclaim marker is busy"), "{message}");
        assert_eq!(reclaim_marker_state(&control, "s1"), Some(RECLAIM_LIVE));
        drop(hold);
        let next = hold_reclaim_marker(&control, "s1", "next").expect("takes over");
        drop(next);
        std::fs::remove_dir_all(&control).expect("cleanup");
    }

    #[test]
    fn wt_mount_leaves_a_slot_under_reclaim_alone() {
        use crate::image_ops::RunOutcome;
        use std::cell::RefCell;
        struct Fake {
            calls: RefCell<Vec<Vec<String>>>,
        }
        impl crate::image_ops::PrivilegedRunner for Fake {
            fn run(&self, spec: &CommandSpec) -> Result<RunOutcome, String> {
                self.calls.borrow_mut().push(spec.argv.clone());
                Ok(RunOutcome {
                    returncode: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
        }
        let root = temp_root("reclaim-mount");
        let control = root.join("worktrees");
        let worktrees = control.join("slots");
        let mount_dir = control.join(IMAGE_MOUNT_NAME);
        let mut records = BTreeMap::new();
        for slot in ["s1", "s2"] {
            std::fs::create_dir_all(mount_dir.join(slot)).expect("subvolume");
            records.insert(
                slot.to_string(),
                BindRecord {
                    subvolume: slot.to_string(),
                    mount_id: Some(100),
                    target: Some(worktrees.join(slot).to_string_lossy().into_owned()),
                },
            );
        }
        save_bind_records(&control, &records).expect("seed records");
        // Namespace B's table: the image is mounted, every bind target
        // is unmounted (namespace A's reclaimer unmounted it there).
        let entries = vec![MountEntry {
            mount_point: mount_dir.clone(),
            fstype: "btrfs".to_string(),
            source: "/dev/loop9".to_string(),
            device: "0:999".to_string(),
            root: "/".to_string(),
            propagation: String::new(),
            options: "rw".to_string(),
        }];
        let ctx = WtCtx {
            root: &root,
            control: &control,
            worktrees: &worktrees,
            entries: &entries,
            skipped: None,
        };
        let settings =
            settings_from_obj(&json!({"path": "wt.img", "size_bytes": 2_147_483_648_i64}))
                .expect("settings");
        let bound = |fake: &Fake| -> Vec<String> {
            fake.calls
                .borrow()
                .iter()
                .filter(|argv| argv.iter().any(|arg| arg == "--bind"))
                .map(|argv| argv.last().cloned().unwrap_or_default())
                .collect()
        };

        let hold = hold_reclaim_marker(&control, "s1", "test reclaimer").expect("hold");
        let fake = Fake {
            calls: RefCell::new(Vec::new()),
        };
        let mounted = wt_mount(&ctx, Some(settings.clone()), &|_| Some(777), &fake);
        assert_eq!(mounted.exit, 0, "{}", mounted.stderr);
        assert_eq!(
            bound(&fake),
            vec![worktrees.join("s2").to_string_lossy().into_owned()]
        );
        let after = load_bind_records(&control).expect("records");
        assert_eq!(
            after["s1"], records["s1"],
            "the slot under reclaim keeps its record"
        );
        assert_eq!(after["s2"].mount_id, Some(777));

        // Released (the reclaim was abandoned): binds behave as before.
        drop(hold);
        let fake = Fake {
            calls: RefCell::new(Vec::new()),
        };
        let mounted = wt_mount(&ctx, Some(settings), &|_| Some(778), &fake);
        assert_eq!(mounted.exit, 0, "{}", mounted.stderr);
        assert!(bound(&fake).contains(&worktrees.join("s1").to_string_lossy().into_owned()));
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn unbind_holds_the_reclaim_marker_until_the_record_is_dropped() {
        use crate::image_ops::RunOutcome;
        use std::cell::RefCell;
        struct Fake<'a> {
            control: &'a Path,
            returncode: i32,
            seen: RefCell<Vec<Option<&'static str>>>,
        }
        impl crate::image_ops::PrivilegedRunner for Fake<'_> {
            fn run(&self, _spec: &CommandSpec) -> Result<RunOutcome, String> {
                // Every privatise and unmount runs under the marker.
                self.seen
                    .borrow_mut()
                    .push(reclaim_marker_state(self.control, "slot-a"));
                Ok(RunOutcome {
                    returncode: self.returncode,
                    stdout: String::new(),
                    stderr: "unmount failed".to_string(),
                })
            }
        }
        let root = temp_root("reclaim-unbind");
        let control = root.join("control");
        let worktrees = root.join("worktrees");
        let slot_path = worktrees.join("slot-a");
        std::fs::create_dir_all(&control).expect("control");
        std::fs::create_dir_all(&slot_path).expect("slot");
        let mut records = BTreeMap::new();
        records.insert(
            "slot-a".to_string(),
            BindRecord {
                subvolume: "slot-a".to_string(),
                mount_id: Some(9),
                target: Some(slot_path.to_string_lossy().into_owned()),
            },
        );
        save_bind_records(&control, &records).expect("seed record");
        let entries = vec![MountEntry {
            mount_point: slot_path.clone(),
            fstype: "btrfs".to_string(),
            source: "/dev/loop9".to_string(),
            device: "0:999".to_string(),
            root: "/slot-a".to_string(),
            propagation: String::new(),
            options: "rw".to_string(),
        }];
        let ctx = WtCtx {
            root: &root,
            control: &control,
            worktrees: &worktrees,
            entries: &entries,
            skipped: None,
        };
        let proc_root = root.join("proc");
        std::fs::create_dir_all(&proc_root).expect("proc root");

        let failing = Fake {
            control: &control,
            returncode: 1,
            seen: RefCell::new(Vec::new()),
        };
        let failed = unbind_slot(&ctx, "slot-a", &slot_path, &failing, &proc_root);
        assert_eq!(failed.exit, 3);
        assert_eq!(failing.seen.borrow().first(), Some(&Some(RECLAIM_LIVE)));
        assert!(!reclaim_marker_path(&control, "slot-a").exists());
        assert!(load_bind_records(&control)
            .expect("records")
            .contains_key("slot-a"));

        let fake = Fake {
            control: &control,
            returncode: 0,
            seen: RefCell::new(Vec::new()),
        };
        let done = unbind_slot(&ctx, "slot-a", &slot_path, &fake, &proc_root);
        assert_eq!(done.exit, 0, "{}", done.stderr);
        assert!(!fake.seen.borrow().is_empty());
        assert!(fake
            .seen
            .borrow()
            .iter()
            .all(|state| *state == Some(RECLAIM_LIVE)));
        assert!(!reclaim_marker_path(&control, "slot-a").exists());
        assert!(!load_bind_records(&control)
            .expect("records")
            .contains_key("slot-a"));
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn wt_mount_binds_from_records_loaded_under_the_records_lock() {
        // #2238 R1: the re-establish pass holds the records flock and
        // iterates the records loaded under it. A reclaimer holding
        // that lock pops a record and unlinks its marker, then
        // releases it: the waiting mount binds only what is still
        // recorded, whenever it got to the lock.
        use crate::image_ops::RunOutcome;
        use std::sync::Mutex;
        struct Fake {
            calls: Mutex<Vec<Vec<String>>>,
        }
        impl crate::image_ops::PrivilegedRunner for Fake {
            fn run(&self, spec: &CommandSpec) -> Result<RunOutcome, String> {
                self.calls.lock().expect("calls").push(spec.argv.clone());
                Ok(RunOutcome {
                    returncode: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
        }
        let root = temp_root("reclaim-locked-pass");
        let control = root.join("worktrees");
        let worktrees = control.join("slots");
        let mount_dir = control.join(IMAGE_MOUNT_NAME);
        let mut records = BTreeMap::new();
        for slot in ["s1", "s2"] {
            std::fs::create_dir_all(mount_dir.join(slot)).expect("subvolume");
            records.insert(
                slot.to_string(),
                BindRecord {
                    subvolume: slot.to_string(),
                    mount_id: Some(100),
                    target: Some(worktrees.join(slot).to_string_lossy().into_owned()),
                },
            );
        }
        save_bind_records(&control, &records).expect("seed records");
        let entries = vec![MountEntry {
            mount_point: mount_dir.clone(),
            fstype: "btrfs".to_string(),
            source: "/dev/loop9".to_string(),
            device: "0:999".to_string(),
            root: "/".to_string(),
            propagation: String::new(),
            options: "rw".to_string(),
        }];
        let ctx = WtCtx {
            root: &root,
            control: &control,
            worktrees: &worktrees,
            entries: &entries,
            skipped: None,
        };
        let settings =
            settings_from_obj(&json!({"path": "wt.img", "size_bytes": 2_147_483_648_i64}))
                .expect("settings");
        let fake = Fake {
            calls: Mutex::new(Vec::new()),
        };
        let reclaim = hold_reclaim_marker(&control, "s1", "test reaper").expect("marker");
        let lock_path = control.join(RECORD_LOCK_NAME);
        let records_lock =
            crate::ensure_states::acquire_lock(&lock_path, &lock_path).expect("records lock");
        let outcome = std::thread::scope(|scope| {
            let mounting =
                scope.spawn(|| wt_mount(&ctx, Some(settings.clone()), &|_| Some(777), &fake));
            // The reaper finishes under the records lock: pop, unlink.
            let mut remaining = load_bind_records(&control).expect("records");
            remaining.remove("s1");
            write_bind_records_locked(&control, &remaining).expect("pop");
            reclaim.unlink();
            drop(records_lock);
            mounting.join().expect("mount thread")
        });
        drop(reclaim);
        assert_eq!(outcome.exit, 0, "{}", outcome.stderr);
        let bound: Vec<String> = fake
            .calls
            .lock()
            .expect("calls")
            .iter()
            .filter(|argv| argv.iter().any(|arg| arg == "--bind"))
            .map(|argv| argv.last().cloned().unwrap_or_default())
            .collect();
        assert_eq!(
            bound,
            vec![worktrees.join("s2").to_string_lossy().into_owned()]
        );
        let after = load_bind_records(&control).expect("records");
        assert_eq!(
            after.keys().cloned().collect::<Vec<_>>(),
            vec!["s2".to_string()]
        );
        assert!(!reclaim_marker_path(&control, "s1").exists());
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn nested_layout_classifies_its_own_mount_for_status_and_doctor() {
        // Control is the slots directory itself, so the binds mount is
        // <worktrees>/.slots-image and the old parent derivation read
        // a different path altogether (#1567). Doctor reads
        // `current_state`, status its own report; both stand here.
        let root = temp_root("nested-mount");
        let worktrees = root.join("worktrees");
        let mount_dir = worktrees.join(IMAGE_MOUNT_NAME);
        std::fs::create_dir_all(mount_dir.join("s1")).expect("mount");
        std::fs::create_dir_all(root.join("hostroot/repo/.hg/store")).expect("host store");
        std::fs::write(root.join("hostroot/repo/.hg/requires"), "store\n").expect("requires");
        std::os::unix::fs::symlink(root.join("hostroot"), mount_dir.join(EDEN_BACKING_SUBDIR))
            .expect("linked root");
        let entries = vec![MountEntry {
            mount_point: mount_dir.clone(),
            fstype: "btrfs".to_string(),
            source: "/dev/loop99".to_string(),
            device: "0:999".to_string(),
            root: "/".to_string(),
            propagation: String::new(),
            options: "rw".to_string(),
        }];
        let settings = settings_from_obj(&json!({
            "path": "wt.img", "size_bytes": 2_147_483_648_i64,
            "eden_backing_repo": "repo"
        }))
        .expect("settings");
        assert_eq!(
            current_state(&settings, &worktrees, &worktrees, &entries),
            MOUNTED
        );
        let ctx = WtCtx {
            root: &root,
            control: &worktrees,
            worktrees: &worktrees,
            entries: &entries,
            skipped: None,
        };
        let report = status_report(&ctx, &settings);
        assert_eq!(
            report["mount_point"],
            mount_dir.to_string_lossy().into_owned()
        );
        assert_eq!(report["state"], MOUNTED);
        // A linked root isn't the in-image store, whatever stands
        // behind it on the host.
        assert_eq!(
            report["eden_backing"]["path"],
            mount_dir
                .join(EDEN_BACKING_SUBDIR)
                .join("repo")
                .to_string_lossy()
                .into_owned()
        );
        assert_eq!(report["eden_backing"]["present"], false);
        assert_eq!(report["eden_backing"]["repo_ok"], false);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }
}
