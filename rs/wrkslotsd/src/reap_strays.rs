//! Stray Git worktree reap (`reap-stray-worktrees`, #775).
//!
//! Reports registrations belonging to no slot and no live process;
//! with apply, preserves a rescue ref and removes each reapable
//! registration. An absent stray's registration is retired exactly
//! (only its own admin directory, proven by its gitdir, read back
//! after); no repository-wide prune runs. Live or unpushed work is
//! retained. Mirrors the Python edition.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::active_state::{load_cfg, slot_directory, Cfg};
use crate::batch_text::sort_keys;
use crate::finish_write::stored_path;
use crate::git_storage_state::git_run;
use crate::global_state::discover_machines;

type Result<T> = std::result::Result<T, String>;

fn within(candidate: &Path, parent: &Path) -> bool {
    candidate == parent || candidate.starts_with(parent)
}

fn live_use(path: &Path) -> Option<String> {
    let proc_dir = Path::new("/proc");
    let entries = std::fs::read_dir(proc_dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.chars().all(|c| c.is_ascii_digit()) || name.is_empty() {
            continue;
        }
        for link in ["cwd", "root", "exe"] {
            if let Ok(target) = std::fs::read_link(entry.path().join(link)) {
                let absolute = if target.is_absolute() {
                    target
                } else {
                    entry.path().join(&target)
                };
                if within(&absolute, path) {
                    return Some(format!("pid {name}: {link}={}", absolute.display()));
                }
            }
        }
    }
    None
}

fn git(repo: &Path, args: &[&str]) -> std::result::Result<String, String> {
    git_run(repo, args)
}

/// wrkslots' own worktree lock reason, mirroring the Python edition.
const OWN_WORKTREE_LOCK_REASON: &str = "in worktrees image";
const GITDIR_FILE_LIMIT: u64 = 64 * 1024;
const RETIRED_REGISTRATIONS_DIR: &str = "wrkslots-retired-worktrees";

fn norm_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    };
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push("/");
    }
    out
}

fn path_forms(path: &Path) -> BTreeSet<PathBuf> {
    let absolute = norm_path(path);
    let mut forms = BTreeSet::new();
    forms.insert(absolute.clone());
    if let (Some(parent), Some(name)) = (absolute.parent(), absolute.file_name()) {
        if let Ok(real_parent) = std::fs::canonicalize(parent) {
            forms.insert(real_parent.join(name));
        }
    }
    forms
}

fn lexists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn mount_entries() -> Result<Vec<crate::image_mounts::MountEntry>> {
    let text = std::fs::read_to_string("/proc/self/mountinfo")
        .map_err(|error| format!("the mount table cannot be read ({error})"))?;
    Ok(crate::image_mounts::parse_mountinfo(&text))
}

/// Why an absent stray path is not proven deleted here, or None.
/// Mirrors the Python `_stray_absence_unproven`: every spelling
/// absent, the parent chain reaches a directory, nothing mounted at
/// or below the path, and -- under the worktrees root of an image
/// project -- the image mounted here with no unmounted bind target
/// covering the path.
fn stray_absence_unproven(cfg: &Cfg, path: &Path) -> Option<String> {
    for form in path_forms(path) {
        if lexists(&form) {
            return Some(format!("path {} exists again", form.display()));
        }
    }
    let mut ancestor = path.parent().map(Path::to_path_buf);
    while let Some(candidate) = ancestor.clone() {
        if lexists(&candidate) {
            break;
        }
        ancestor = candidate.parent().map(Path::to_path_buf);
    }
    let Some(ancestor) = ancestor else {
        return Some("no existing parent directory".to_string());
    };
    match std::fs::symlink_metadata(&ancestor) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Some(format!("parent {} is not a directory", ancestor.display())),
        Err(error) => {
            return Some(format!(
                "parent {} cannot be inspected ({error})",
                ancestor.display()
            ))
        }
    }
    let table = match mount_entries() {
        Ok(table) => table,
        Err(reason) => return Some(reason),
    };
    for entry in &table {
        if within(&entry.mount_point, path) {
            return Some(format!(
                "a mount at {} covers the absent path",
                entry.mount_point.display()
            ));
        }
    }
    if within(path, &cfg.worktrees) && crate::worktrees_image::record_path(&cfg.control).is_file() {
        let image_dir = crate::worktrees_image::image_mount_dir(&cfg.control);
        let image_mounted = table.iter().any(|entry| {
            (entry.mount_point == image_dir || entry.mount_point == cfg.worktrees)
                && entry.fstype == "btrfs"
        });
        if !image_mounted {
            return Some(format!(
                "its absence cannot be seen here (the worktrees image is not mounted at {})",
                image_dir.display()
            ));
        }
        let records = match crate::worktrees_image::load_bind_records(&cfg.control) {
            Ok(records) => records,
            Err(error) => {
                return Some(format!(
                    "the worktrees-image bind records cannot be read ({error})"
                ))
            }
        };
        for (key, record) in &records {
            let Some(target) = &record.target else {
                continue;
            };
            let target = norm_path(Path::new(target));
            if within(path, &target) && !table.iter().any(|entry| entry.mount_point == target) {
                return Some(format!(
                    "the worktrees-image bind record {key} (subvolume {}) still targets {}, which is not mounted here",
                    record.subvolume,
                    target.display()
                ));
            }
        }
    }
    None
}

fn listed_worktrees(repository: &Path) -> Result<Vec<PathBuf>> {
    let listed = git(repository, &["worktree", "list", "--porcelain", "-z"])?;
    let mut paths = Vec::new();
    for field in listed.split('\0') {
        for line in field.lines() {
            if let Some(value) = line.strip_prefix("worktree ") {
                paths.push(norm_path(Path::new(value)));
            }
        }
    }
    Ok(paths)
}

fn worktree_lock_state(
    repository: &Path,
    registered: &Path,
) -> Result<Option<(bool, Option<String>)>> {
    let listed = git(repository, &["worktree", "list", "--porcelain", "-z"])?;
    let target = norm_path(registered);
    let mut current: Option<(PathBuf, bool, Option<String>)> = None;
    for field in listed.split('\0') {
        for line in field.lines() {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            match key {
                "worktree" => {
                    if let Some((path, locked, reason)) = current.take() {
                        if path == target {
                            return Ok(Some((locked, reason)));
                        }
                    }
                    current = Some((norm_path(Path::new(value)), false, None));
                }
                "locked" => {
                    if let Some((_, locked, reason)) = current.as_mut() {
                        *locked = true;
                        *reason = if value.is_empty() {
                            None
                        } else {
                            Some(value.to_string())
                        };
                    }
                }
                _ => {}
            }
        }
    }
    match current {
        Some((path, locked, reason)) if path == target => Ok(Some((locked, reason))),
        _ => Ok(None),
    }
}

fn common_directory(repository: &Path) -> Result<PathBuf> {
    let out = git(repository, &["rev-parse", "--git-common-dir"])?;
    let raw = out.trim();
    let path = PathBuf::from(raw);
    Ok(norm_path(&if path.is_absolute() {
        path
    } else {
        repository.join(path)
    }))
}

/// Every linked-worktree admin directory: name -> (checkout, lock,
/// HEAD), mirroring the Python `_registration_admin_entries`.
/// Fail-closed: an unreadable entry is an error, never skipped past.
fn admin_entries(
    common: &Path,
) -> Result<std::collections::BTreeMap<String, (PathBuf, Option<String>, String)>> {
    let root = common.join("worktrees");
    let mut entries = std::collections::BTreeMap::new();
    let listing = match std::fs::read_dir(&root) {
        Ok(listing) => listing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(entries),
        Err(error) => {
            return Err(format!(
            "cannot read {} to count the registrations of the path ({error}); nothing was changed",
            root.display()
        ))
        }
    };
    let mut names: Vec<String> = Vec::new();
    for entry in listing {
        let entry = entry.map_err(|error| {
            format!(
                "cannot read {} to count the registrations of the path ({error}); nothing was changed",
                root.display()
            )
        })?;
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    for name in names {
        let admin = root.join(&name);
        let metadata = match std::fs::symlink_metadata(&admin) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!(
                    "cannot read {} to count the registrations of the path ({error}); nothing was changed",
                    admin.display()
                ))
            }
        };
        if !metadata.is_dir() {
            continue;
        }
        let gitdir_path = admin.join("gitdir");
        let gitdir_metadata = match std::fs::symlink_metadata(&gitdir_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!(
                    "cannot read {} to count the registrations of the path ({error}); nothing was changed",
                    gitdir_path.display()
                ))
            }
        };
        if !gitdir_metadata.is_file() || gitdir_metadata.len() > GITDIR_FILE_LIMIT {
            return Err(format!(
                "cannot read {} to count the registrations of the path (not a readable gitdir file); nothing was changed",
                gitdir_path.display()
            ));
        }
        let text = std::fs::read(&gitdir_path).map_err(|error| {
            format!(
                "cannot read {} to count the registrations of the path ({error}); nothing was changed",
                gitdir_path.display()
            )
        })?;
        let named = String::from_utf8_lossy(&text).trim().to_string();
        if named.is_empty() {
            return Err(format!(
                "cannot read {} to count the registrations of the path (not a readable gitdir file); nothing was changed",
                gitdir_path.display()
            ));
        }
        let named_path = PathBuf::from(&named);
        let named_path = if named_path.is_absolute() {
            named_path
        } else {
            admin.join(named_path)
        };
        let checkout = norm_path(&named_path)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| norm_path(&named_path));
        let mut texts: std::collections::BTreeMap<&str, Option<String>> =
            std::collections::BTreeMap::new();
        for field in ["locked", "HEAD"] {
            match std::fs::read_to_string(admin.join(field)) {
                Ok(value) => {
                    texts.insert(field, Some(value.trim().to_string()));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    texts.insert(field, None);
                }
                Err(error) => {
                    return Err(format!(
                        "cannot read {} to count the registrations of the path ({error}); nothing was changed",
                        admin.join(field).display()
                    ))
                }
            }
        }
        entries.insert(
            name,
            (
                checkout,
                texts.get("locked").cloned().unwrap_or_default(),
                texts
                    .get("HEAD")
                    .cloned()
                    .unwrap_or_default()
                    .unwrap_or_default(),
            ),
        );
    }
    Ok(entries)
}

/// Whether the private submodule admin inside one admin directory
/// can be counted completely: a bounded walk that never follows a
/// symlink and fails on any unreadable entry.
fn submodule_inventory_complete(admin: &Path) -> Result<()> {
    fn walk(dir: &Path, seen: &mut usize, depth: usize) -> Result<()> {
        if depth > 32 {
            return Err("the private submodule walk exceeded its depth bound".to_string());
        }
        let listing = std::fs::read_dir(dir)
            .map_err(|error| format!("cannot list {} ({error})", dir.display()))?;
        for entry in listing {
            let entry =
                entry.map_err(|error| format!("cannot list {} ({error})", dir.display()))?;
            *seen += 1;
            if *seen > 100_000 {
                return Err("the private submodule walk exceeded its entry bound".to_string());
            }
            let metadata = std::fs::symlink_metadata(entry.path())
                .map_err(|error| format!("cannot inspect {} ({error})", entry.path().display()))?;
            if metadata.is_dir() {
                walk(&entry.path(), seen, depth + 1)?;
            }
        }
        Ok(())
    }
    let modules = admin.join("modules");
    if !lexists(&modules) {
        return Ok(());
    }
    let mut seen = 0usize;
    walk(&modules, &mut seen, 0)
}

/// Move one inspected admin directory out, re-prove it, delete it.
/// Mirrors the Python `_retire_one`: the moved entry must still be
/// the inspected directory (dev/ino), its gitdir must still name a
/// target, it must be unlocked and its checkout still absent; a
/// durable proof marker precedes the delete, and any failure puts
/// the entry back or parks it `.kept`.
fn retire_one_admin(common: &Path, name: &str, forms: &BTreeSet<PathBuf>) -> Result<()> {
    use std::os::unix::fs::MetadataExt as _;
    let admin_root = common.join("worktrees");
    let admin = admin_root.join(name);
    let inspected = std::fs::symlink_metadata(&admin)
        .map_err(|error| format!("cannot inspect {} ({error})", admin.display()))?;
    let identity = (inspected.dev(), inspected.ino());
    if lexists(&admin.join("locked")) {
        return Err("kept-locked".to_string());
    }
    let retired_root = common.join(RETIRED_REGISTRATIONS_DIR);
    std::fs::create_dir_all(&retired_root)
        .map_err(|error| format!("cannot create {} ({error})", retired_root.display()))?;
    let retired_file = std::fs::File::open(&retired_root)
        .map_err(|error| format!("cannot open {} ({error})", retired_root.display()))?;
    crate::ensure_states::flock_wait(
        &retired_file,
        std::time::Instant::now() + std::time::Duration::from_secs(60),
    )
    .map_err(|error| {
        format!(
            "{} is locked by another retirement; kept ({error})",
            retired_root.display()
        )
    })?;
    let suffix = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let moved_name = format!("{name}.{suffix}");
    let moved = retired_root.join(&moved_name);
    std::fs::rename(&admin, &moved)
        .map_err(|error| format!("cannot move {} aside ({error})", admin.display()))?;
    let proof_path = retired_root.join(format!("{moved_name}.proven"));
    let put_back = |why: String| -> String {
        let _ = std::fs::remove_file(&proof_path);
        match std::fs::rename(&moved, &admin) {
            Ok(()) => why,
            Err(error) => {
                let parked = retired_root.join(format!("{moved_name}.kept"));
                match std::fs::rename(&moved, &parked) {
                    Ok(()) => format!(
                        "{why}; put back failed ({error}); left at {}",
                        parked.display()
                    ),
                    Err(park_error) => format!(
                        "{why}; put back failed ({error}); parking failed ({park_error}); left at {}",
                        moved.display()
                    ),
                }
            }
        }
    };
    let recheck = (|| -> Result<()> {
        let found = std::fs::symlink_metadata(&moved)
            .map_err(|error| format!("cannot inspect the moved entry ({error})"))?;
        if (found.dev(), found.ino()) != identity {
            return Err(
                "kept: the entry moved was not the directory inspected (its name was reused)"
                    .to_string(),
            );
        }
        // Re-read this entry's gitdir from the moved directory itself.
        let gitdir_text = std::fs::read_to_string(moved.join("gitdir"))
            .map_err(|error| format!("kept: its gitdir changed while it was retired ({error})"))?;
        let named = PathBuf::from(gitdir_text.trim());
        let named = if named.is_absolute() {
            named
        } else {
            moved.join(named)
        };
        let checkout = norm_path(&named)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| norm_path(&named));
        if path_forms(&checkout).is_disjoint(forms) {
            return Err("kept: its gitdir changed while it was retired".to_string());
        }
        if lexists(&moved.join("locked")) {
            return Err("kept-locked".to_string());
        }
        for form in forms {
            if lexists(form) {
                return Err("kept-path-exists".to_string());
            }
        }
        Ok(())
    })();
    if let Err(why) = recheck {
        return Err(put_back(why));
    }
    let proof = format!("{}:{}\n", identity.0, identity.1);
    if let Err(error) = std::fs::write(&proof_path, proof) {
        return Err(put_back(format!(
            "kept: it could not be re-checked after the move ({error})"
        )));
    }
    match std::fs::remove_dir_all(&moved) {
        Ok(()) => {
            let _ = std::fs::remove_file(&proof_path);
            Ok(())
        }
        Err(error) => Err(put_back(format!(
            "kept: the retired entry could not be deleted ({error})"
        ))),
    }
}

/// Retire exactly one absent stray registration; (retired, reason).
/// Mirrors the Python `_retire_absent_stray_registration`.
fn retire_absent_stray_registration(cfg: &Cfg, repository: &Path, path: &Path) -> (bool, String) {
    let kept = |reason: String| (false, reason);
    if let Some(unproven) = stray_absence_unproven(cfg, path) {
        return kept(format!("registration kept: {unproven}"));
    }
    let forms = path_forms(path);
    let common = match common_directory(repository) {
        Ok(common) => common,
        Err(error) => return kept(format!("registration kept: {error}")),
    };
    let entries = match admin_entries(&common) {
        Ok(entries) => entries,
        Err(error) => return kept(format!("registration kept: {error}")),
    };
    let matches: Vec<(&String, &(PathBuf, Option<String>, String))> = entries
        .iter()
        .filter(|(_, entry)| !path_forms(&entry.0).is_disjoint(&forms))
        .collect();
    let listed: Vec<PathBuf> = match listed_worktrees(repository) {
        Ok(listed) => listed
            .into_iter()
            .filter(|listed_path| !path_forms(listed_path).is_disjoint(&forms))
            .collect(),
        Err(error) => return kept(format!("registration kept: {error}")),
    };
    if matches.is_empty() {
        if listed.is_empty() {
            return (
                true,
                "registration already gone; read back unlisted".to_string(),
            );
        }
        return kept(format!(
            "no admin directory under {} has a gitdir naming {}; the registration is kept",
            common.join("worktrees").display(),
            path.display()
        ));
    }
    if matches.len() != 1 {
        return kept(format!(
            "{} admin directories under {} name {}; expected exactly one; the registration is kept",
            matches.len(),
            common.join("worktrees").display(),
            path.display()
        ));
    }
    if listed.len() != 1 {
        return kept(format!(
            "Git lists {} spellings of {} in {}; expected exactly one; the registration is kept",
            listed.len(),
            path.display(),
            repository.display()
        ));
    }
    let (admin, (_named, lock, _head)) = matches[0];
    let registered = listed[0].clone();
    let state = match worktree_lock_state(repository, &registered) {
        Ok(state) => state,
        Err(error) => return kept(format!("registration kept: {error}")),
    };
    let agrees = match &state {
        Some((locked, reason)) => {
            *locked == lock.is_some()
                && match lock {
                    Some(expected) => reason.as_deref().unwrap_or("") == expected.as_str(),
                    None => true,
                }
        }
        None => false,
    };
    if !agrees {
        return kept(format!(
            "Git's lock state for {} disagrees with its admin directory {admin}; the registration is kept",
            registered.display()
        ));
    }
    if let Some(lock) = lock {
        if lock != OWN_WORKTREE_LOCK_REASON {
            return kept(format!(
                "registration kept: {} is locked in {} ({}); only wrkslots' own lock ({OWN_WORKTREE_LOCK_REASON:?}) is ever dropped",
                registered.display(),
                repository.display(),
                if lock.is_empty() { "no reason given" } else { lock.as_str() }
            ));
        }
    }
    if let Err(error) = submodule_inventory_complete(&common.join("worktrees").join(admin)) {
        return kept(format!(
            "registration kept: the private submodule repositories inside it cannot be counted: {error}"
        ));
    }
    if let Some(unproven) = stray_absence_unproven(cfg, path) {
        return kept(format!("registration kept: {unproven}"));
    }
    if lock.is_some() {
        let _ = git(
            repository,
            &["worktree", "unlock", &registered.to_string_lossy()],
        );
    }
    let retired = retire_one_admin(&common, admin, &forms);
    let still_listed = listed_worktrees(repository)
        .map(|listed| {
            listed
                .iter()
                .any(|listed_path| !path_forms(listed_path).is_disjoint(&forms))
        })
        .unwrap_or(true);
    match retired {
        Ok(()) if !lexists(&common.join("worktrees").join(admin)) && !still_listed => {
            (true, "exactly this registration retired; read back unlisted".to_string())
        }
        Ok(()) => kept(format!(
            "registration kept: the exact retirement kept {admin} in {}; read back still registered",
            repository.display()
        )),
        Err(reason) => kept(format!(
            "registration kept: the exact retirement kept {admin} in {} ({reason}); read back still registered",
            repository.display()
        )),
    }
}

pub(crate) fn reap_stray_worktrees(
    root: Option<&Path>,
    machine_override: Option<&str>,
    repositories_in: &[String],
    apply: bool,
    format_json: bool,
) -> Result<(String, bool)> {
    let (cfg, _selected) = load_cfg(root, machine_override)?;
    let mut owned: BTreeSet<PathBuf> = BTreeSet::new();
    let mut repositories: BTreeSet<PathBuf> = BTreeSet::new();
    // #1433: archived rows whose source repository is gone cannot own
    // any live registration: both modes skip and name them. Active
    // rows with an unresolvable repository refuse (see the walk).
    let mut unresolvable_archives: Vec<Value> = Vec::new();
    for machine in discover_machines(&cfg.control)? {
        for (doc_name, key) in [
            (format!("ACTIVE.{machine}.json"), "slots"),
            (format!("ARCHIVED.{machine}.json"), "records"),
        ] {
            let Ok(text) = std::fs::read_to_string(cfg.control.join(&doc_name)) else {
                continue;
            };
            let Ok(doc) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let Some(records) = doc.get(key).and_then(Value::as_array) else {
                continue;
            };
            for record in records {
                if key == "slots" {
                    let slot = record
                        .get("slot")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let slot_type = record
                        .get("slot_type")
                        .and_then(Value::as_str)
                        .unwrap_or("agent");
                    if let Ok(dir) = slot_directory(&cfg, slot, slot_type) {
                        owned.insert(dir);
                    }
                }
                if let Some(checkouts) = record.get("checkouts").and_then(Value::as_array) {
                    for checkout in checkouts {
                        if key == "slots" {
                            if let Some(raw) = checkout.get("path").and_then(Value::as_str) {
                                if let Ok(path) = stored_path(&cfg, raw, "checkout path") {
                                    owned.insert(path);
                                }
                            }
                        }
                        if let Some(raw) = checkout.get("repository").and_then(Value::as_str) {
                            match crate::finish_write::stored_repository_path(&cfg, raw) {
                                Ok((_, repo)) => {
                                    repositories.insert(repo);
                                }
                                Err(reason) if key == "records" => {
                                    let row = json!({
                                        "machine": machine,
                                        "slot": record
                                            .get("slot")
                                            .and_then(Value::as_str)
                                            .map(str::to_owned),
                                        "repository": raw,
                                        "reason": reason,
                                    });
                                    if !unresolvable_archives.contains(&row) {
                                        unresolvable_archives.push(row);
                                    }
                                }
                                // #1433: an active row's repository must
                                // resolve in both modes.
                                Err(reason) if key == "slots" => return Err(reason),
                                Err(_) => {}
                            }
                        }
                    }
                }
            }
        }
    }
    for raw in repositories_in {
        let candidate = PathBuf::from(raw);
        repositories.insert(if candidate.is_absolute() {
            candidate
        } else {
            cfg.root.join(candidate)
        });
    }
    if repositories.is_empty() {
        return Err("no source repository is known; pass --repository PATH".to_string());
    }
    let mut stray: Vec<Value> = Vec::new();
    let mut retained: Vec<Value> = Vec::new();
    for repository in &repositories {
        let listed = git(repository, &["worktree", "list", "--porcelain", "-z"])
            .map_err(|e| format!("cannot list worktrees of {}: {e}", repository.display()))?;
        // git_run returns stdout text; -z fields separated by NUL.
        let mut entries: Vec<std::collections::BTreeMap<String, String>> = Vec::new();
        let mut current = std::collections::BTreeMap::new();
        for field in listed.split('\0') {
            // Records also split on blank lines encoded as empty fields.
            if field.is_empty() {
                if !current.is_empty() {
                    entries.push(current);
                    current = std::collections::BTreeMap::new();
                }
                continue;
            }
            for line in field.lines() {
                let (key, value) = line.split_once(' ').unwrap_or((line, ""));
                current.insert(key.to_string(), value.to_string());
            }
        }
        if !current.is_empty() {
            entries.push(current);
        }
        entries.sort_by_key(|entry| entry.get("worktree").cloned().unwrap_or_default());
        for entry in &entries {
            let Some(raw_path) = entry.get("worktree") else {
                continue;
            };
            if entry.contains_key("bare") {
                continue;
            }
            let path = PathBuf::from(raw_path);
            if path == *repository {
                continue;
            }
            if owned
                .iter()
                .any(|owned_path| within(&path, owned_path) || within(owned_path, &path))
            {
                continue;
            }
            let head = entry.get("HEAD").cloned().unwrap_or_default();
            let row = json!({
                "repository": repository.to_string_lossy(),
                "path": path.to_string_lossy(),
                "head": head,
                "branch": entry.get("branch").cloned().unwrap_or_default(),
            });
            if let Some(found) = live_use(&path) {
                retained.push(json!({
                    "repository": row["repository"], "path": row["path"],
                    "head": row["head"], "branch": row["branch"],
                    "outcome": "retained-live", "reason": found,
                }));
                continue;
            }
            let is_sha = head.len() == 40 && head.chars().all(|c| c.is_ascii_hexdigit());
            let contained = is_sha
                && git(repository, &["branch", "-r", "--contains", &head])
                    .map(|out| !out.trim().is_empty())
                    .unwrap_or(false);
            if !contained && !entry.contains_key("prunable") {
                retained.push(json!({
                    "repository": row["repository"], "path": row["path"],
                    "head": row["head"], "branch": row["branch"],
                    "outcome": "retained-unpushed",
                    "reason": "HEAD is not contained in any remote branch",
                }));
                continue;
            }
            if !apply {
                stray.push(json!({
                    "repository": row["repository"], "path": row["path"],
                    "head": row["head"], "branch": row["branch"],
                    "outcome": "would-reap",
                    "reason": "no slot, live process, or unpushed work owns it",
                }));
                continue;
            }
            if live_use(&path).is_some() {
                retained.push(json!({
                    "repository": row["repository"], "path": row["path"],
                    "head": row["head"], "branch": row["branch"],
                    "outcome": "retained-live", "reason": "a live process began using it",
                }));
                continue;
            }
            let mut rescue_ref = String::new();
            if is_sha {
                let label: String = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "worktree".to_string())
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                            c
                        } else {
                            '-'
                        }
                    })
                    .collect();
                rescue_ref = format!(
                    "refs/rescue/wrkslots/stray-{}-{}",
                    label.trim_matches('-'),
                    &head[..12]
                );
                if git(repository, &["update-ref", &rescue_ref, &head]).is_err()
                    || git(repository, &["rev-parse", "--verify", &rescue_ref])
                        .map(|out| out.trim().to_string())
                        .unwrap_or_default()
                        != head
                {
                    retained.push(json!({
                        "repository": row["repository"], "path": row["path"],
                        "head": row["head"], "branch": row["branch"],
                        "outcome": "retained-rescue-failed", "reason": "rescue ref did not read back",
                    }));
                    continue;
                }
            }
            if path.exists() {
                if let Ok(Some((true, reason))) = worktree_lock_state(repository, &path) {
                    if reason.as_deref() == Some(OWN_WORKTREE_LOCK_REASON) {
                        let _ = git(repository, &["worktree", "unlock", &path.to_string_lossy()]);
                    }
                }
                match git(
                    repository,
                    &["worktree", "remove", "--force", &path.to_string_lossy()],
                ) {
                    Ok(_) => {
                        let forms = path_forms(&path);
                        let still_listed = listed_worktrees(repository)
                            .map(|listed| {
                                listed
                                    .iter()
                                    .any(|listed_path| !path_forms(listed_path).is_disjoint(&forms))
                            })
                            .unwrap_or(true);
                        if still_listed {
                            retained.push(json!({
                                "repository": row["repository"], "path": row["path"],
                                "head": row["head"], "branch": row["branch"],
                                "outcome": "retained-registration-kept",
                                "reason": "registration kept: Git still lists the path after the removal; read back still registered",
                            }));
                        } else {
                            stray.push(json!({
                                "repository": row["repository"], "path": row["path"],
                                "head": row["head"], "branch": row["branch"],
                                "outcome": "reaped", "rescue_ref": rescue_ref,
                            }));
                        }
                    }
                    Err(error) => retained.push(json!({
                        "repository": row["repository"], "path": row["path"],
                        "head": row["head"], "branch": row["branch"],
                        "outcome": "retained-remove-failed", "reason": error,
                    })),
                }
            } else if lexists(&path) {
                retained.push(json!({
                    "repository": row["repository"], "path": row["path"],
                    "head": row["head"], "branch": row["branch"],
                    "outcome": "retained-registration-kept",
                    "reason": format!(
                        "registration kept: path {} is present but is not a directory",
                        path.display()
                    ),
                }));
            } else {
                let (retired, reason) = retire_absent_stray_registration(&cfg, repository, &path);
                if retired {
                    stray.push(json!({
                        "repository": row["repository"], "path": row["path"],
                        "head": row["head"], "branch": row["branch"],
                        "outcome": "reaped", "rescue_ref": rescue_ref,
                    }));
                } else {
                    retained.push(json!({
                        "repository": row["repository"], "path": row["path"],
                        "head": row["head"], "branch": row["branch"],
                        "outcome": "retained-registration-kept", "reason": reason,
                    }));
                }
            }
        }
    }
    if format_json {
        let payload = json!({
            "schema": 1,
            "applied": apply,
            "repositories": repositories.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>(),
            "stray": stray,
            "retained": retained,
            // #877: this reader is already lenient per record, so the
            // named-malformed list is empty here.
            "malformed_archives": Vec::<Value>::new(),
            "unresolvable_archives": unresolvable_archives,
        });
        return Ok((
            format!(
                "{}\n",
                serde_json::to_string_pretty(&sort_keys(&payload)).unwrap_or_default()
            ),
            !retained.is_empty(),
        ));
    }
    let mut out = format!(
        "applied={} stray={} retained={}\n",
        if apply { "true" } else { "false" },
        stray.len(),
        retained.len()
    );
    for item in &stray {
        out.push_str(&format!(
            "STRAY: {} head={}\n",
            item.get("path").and_then(Value::as_str).unwrap_or_default(),
            item.get("head").and_then(Value::as_str).unwrap_or_default()
        ));
    }
    for item in &retained {
        out.push_str(&format!(
            "RETAINED: {} outcome={} reason={}\n",
            item.get("path").and_then(Value::as_str).unwrap_or_default(),
            item.get("outcome")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            item.get("reason")
                .and_then(Value::as_str)
                .unwrap_or_default()
        ));
    }
    for item in &unresolvable_archives {
        out.push_str(&format!(
            "UNRESOLVABLE-ARCHIVE: machine={} slot={} repository={} reason={}\n",
            item.get("machine")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            item.get("slot").and_then(Value::as_str).unwrap_or_default(),
            item.get("repository")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            item.get("reason")
                .and_then(Value::as_str)
                .unwrap_or_default()
        ));
    }
    Ok((out, !retained.is_empty()))
}

/// Entry budget for one stray worktree's size walk (#1930), as in Python.
const STRAY_SIZE_ENTRY_LIMIT: usize = 20000;

fn bounded_tree_size(path: &Path) -> (u64, bool) {
    fn walk(dir: &Path, total: &mut u64, seen: &mut usize) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let entry_path = entry.path();
            let Ok(metadata) = std::fs::symlink_metadata(&entry_path) else {
                continue;
            };
            if metadata.is_dir() {
                if entry.file_name() == ".git" {
                    continue;
                }
                if walk(&entry_path, total, seen) {
                    return true;
                }
            } else {
                *seen += 1;
                if *seen > STRAY_SIZE_ENTRY_LIMIT {
                    return true;
                }
                *total += metadata.len();
            }
        }
        false
    }
    let mut total = 0u64;
    let mut seen = 0usize;
    let truncated = walk(path, &mut total, &mut seen);
    (total, truncated)
}

fn stray_age_seconds(path: &Path) -> Option<i64> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    if let Ok(out) = git(path, &["log", "-1", "--format=%ct", "HEAD"]) {
        if let Ok(moment) = out.trim().parse::<i64>() {
            return Some((now - moment).max(0));
        }
    }
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| (now - d.as_secs() as i64).max(0))
}

/// Read-only `doctor --stray-worktrees` census (#1930), mirroring Python.
pub(crate) fn doctor_stray_worktrees(
    root: Option<&Path>,
    machine_override: Option<&str>,
    repositories_in: &[String],
    format_json: bool,
) -> Result<String> {
    let (cfg, _selected) = load_cfg(root, machine_override)?;
    let mut owned: BTreeSet<PathBuf> = BTreeSet::new();
    let mut slot_dirs: Vec<(PathBuf, String)> = Vec::new();
    let mut repositories: BTreeSet<PathBuf> = BTreeSet::new();
    for machine in discover_machines(&cfg.control)? {
        for (doc_name, key) in [
            (format!("ACTIVE.{machine}.json"), "slots"),
            (format!("ARCHIVED.{machine}.json"), "records"),
        ] {
            let Ok(text) = std::fs::read_to_string(cfg.control.join(&doc_name)) else {
                continue;
            };
            let Ok(doc) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let Some(records) = doc.get(key).and_then(Value::as_array) else {
                continue;
            };
            for record in records {
                if key == "slots" {
                    let slot = record
                        .get("slot")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let slot_type = record
                        .get("slot_type")
                        .and_then(Value::as_str)
                        .unwrap_or("agent");
                    if let Ok(dir) = slot_directory(&cfg, slot, slot_type) {
                        owned.insert(dir.clone());
                        slot_dirs.push((dir, slot.to_string()));
                    }
                }
                if let Some(checkouts) = record.get("checkouts").and_then(Value::as_array) {
                    for checkout in checkouts {
                        if checkout.get("vcs").and_then(Value::as_str) == Some("eden") {
                            continue;
                        }
                        if key == "slots" {
                            if let Some(raw) = checkout.get("path").and_then(Value::as_str) {
                                if let Ok(path) = stored_path(&cfg, raw, "checkout path") {
                                    owned.insert(path);
                                }
                            }
                        }
                        if let Some(raw) = checkout.get("repository").and_then(Value::as_str) {
                            if let Ok((_, repo)) =
                                crate::finish_write::stored_repository_path(&cfg, raw)
                            {
                                repositories.insert(repo);
                            }
                        }
                    }
                }
            }
        }
    }
    for raw in repositories_in {
        let candidate = PathBuf::from(raw);
        repositories.insert(if candidate.is_absolute() {
            candidate
        } else {
            cfg.root.join(candidate)
        });
    }
    let mut rows: Vec<Value> = Vec::new();
    let mut reported: BTreeSet<PathBuf> = BTreeSet::new();
    let mut add_row = |repository: &Path,
                       path: &Path,
                       branch: &str,
                       head: &str,
                       kind: &str,
                       slot: Option<&str>,
                       rows: &mut Vec<Value>| {
        if !reported.insert(path.to_path_buf()) {
            return;
        }
        let (size, truncated) = if path.is_dir() {
            bounded_tree_size(path)
        } else {
            (0, false)
        };
        let is_sha = head.len() == 40 && head.chars().all(|c| c.is_ascii_hexdigit());
        let unpushed = if is_sha {
            git(repository, &["branch", "-r", "--contains", head])
                .ok()
                .map(|out| out.trim().is_empty())
        } else {
            None
        };
        rows.push(json!({
            "repository": repository.to_string_lossy(),
            "path": path.to_string_lossy(),
            "branch": branch,
            "head": head,
            "kind": kind,
            "slot": slot,
            "age_seconds": stray_age_seconds(path),
            "size_bytes": size,
            "size_truncated": truncated,
            "has_unpushed_commits": unpushed,
        }));
    };
    for repository in &repositories {
        let listed = git(repository, &["worktree", "list", "--porcelain", "-z"])
            .map_err(|e| format!("cannot list worktrees of {}: {e}", repository.display()))?;
        let mut entries: Vec<std::collections::BTreeMap<String, String>> = Vec::new();
        let mut current = std::collections::BTreeMap::new();
        for field in listed.split('\0') {
            if field.is_empty() {
                if !current.is_empty() {
                    entries.push(current);
                    current = std::collections::BTreeMap::new();
                }
                continue;
            }
            for line in field.lines() {
                let (key, value) = line.split_once(' ').unwrap_or((line, ""));
                current.insert(key.to_string(), value.to_string());
            }
        }
        if !current.is_empty() {
            entries.push(current);
        }
        for entry in &entries {
            let Some(raw_path) = entry.get("worktree") else {
                continue;
            };
            if entry.contains_key("bare") {
                continue;
            }
            let path = PathBuf::from(raw_path);
            if path == *repository || owned.contains(&path) {
                continue;
            }
            let enclosing = slot_dirs.iter().find(|(dir, _)| within(&path, dir));
            let branch = entry
                .get("branch")
                .cloned()
                .unwrap_or_default()
                .strip_prefix("refs/heads/")
                .map(str::to_string)
                .unwrap_or_else(|| entry.get("branch").cloned().unwrap_or_default());
            add_row(
                repository,
                &path,
                &branch,
                entry.get("HEAD").map(String::as_str).unwrap_or_default(),
                if enclosing.is_some() {
                    "nested-in-slot"
                } else {
                    "outside-slot"
                },
                enclosing.map(|(_, name)| name.as_str()),
                &mut rows,
            );
        }
    }
    slot_dirs.sort();
    for (slot_dir, slot) in &slot_dirs {
        let Ok(children) = std::fs::read_dir(slot_dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = children.flatten().map(|e| e.path()).collect();
        children.sort();
        for child in children {
            if owned.contains(&child) || !child.join(".git").exists() {
                continue;
            }
            let Ok(head) = git(&child, &["rev-parse", "HEAD"]) else {
                continue;
            };
            let branch = git(&child, &["branch", "--show-current"]).unwrap_or_default();
            let repository = git(
                &child,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )
            .ok()
            .map(|out| {
                PathBuf::from(out.trim())
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| child.clone())
            })
            .unwrap_or_else(|| child.clone());
            add_row(
                &repository,
                &child,
                branch.trim(),
                head.trim(),
                "nested-in-slot",
                Some(slot),
                &mut rows,
            );
        }
    }
    rows.sort_by(|a, b| {
        a.get("path")
            .and_then(Value::as_str)
            .cmp(&b.get("path").and_then(Value::as_str))
    });
    if format_json {
        let payload = json!({"schema": 1, "stray_worktrees": rows});
        return Ok(format!(
            "{}\n",
            serde_json::to_string_pretty(&sort_keys(&payload)).unwrap_or_default()
        ));
    }
    let bool_text = |value: Option<bool>| match value {
        Some(true) => "True",
        Some(false) => "False",
        None => "None",
    };
    let mut out = format!("stray_worktrees={}\n", rows.len());
    for row in &rows {
        let text = |key: &str| row.get(key).and_then(Value::as_str).unwrap_or_default();
        out.push_str(&format!(
            "STRAY-WORKTREE: path={} repository={} branch={} head={} kind={} slot={} age_seconds={} size_bytes={} size_truncated={} has_unpushed_commits={}\n",
            text("path"),
            text("repository"),
            if text("branch").is_empty() { "-" } else { text("branch") },
            text("head"),
            text("kind"),
            row.get("slot").and_then(Value::as_str).unwrap_or("-"),
            row.get("age_seconds")
                .and_then(Value::as_i64)
                .map(|v| v.to_string())
                .unwrap_or_else(|| "None".to_string()),
            row.get("size_bytes").and_then(Value::as_u64).unwrap_or_default(),
            match row.get("size_truncated").and_then(Value::as_bool) {
                Some(true) => "true",
                _ => "false",
            },
            bool_text(row.get("has_unpushed_commits").and_then(Value::as_bool)),
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    /// Pin (#2497/S3): no repository-wide worktree prune call site
    /// returns to this module. The pattern is assembled so this
    /// test's own text does not match it.
    #[test]
    fn no_repository_wide_worktree_prune_call_site() {
        let source = include_str!("reap_strays.rs");
        let pattern = format!("\"worktree\", \"{}\"", "prune");
        assert!(
            !source.contains(&pattern),
            "repository-wide worktree prune call site reintroduced"
        );
    }
}
