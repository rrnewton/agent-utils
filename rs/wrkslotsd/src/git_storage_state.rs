//! Registry storage inconsistency parity (Git scope).
//!
//! Reproduces the Git half of the existing storage diagnosis with the
//! same controlled Git invocation (environment stripped of `GIT_*`,
//! no system/global config, replace objects disabled): repository
//! evidence, worktree registration, and checkout identity findings.
//! Repository evidence that cannot be inspected refuses the whole
//! command, matching the non-tolerating callers. Slot-image records
//! refuse here as in `parse-storage`. Read-only.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};

use crate::active_state::{load_cfg, parse_state_ordered_unguarded, Cfg};
use crate::global_state::discover_machines;
use crate::storage_state::{py_repr, slot_census_roots, slot_root, storage_sort_key};

type Result<T> = std::result::Result<T, String>;

/// One census finding plus, for `git-registration-without-row`, the
/// registered path itself (#2790): internal only, never serialized, so
/// a path holding " registers " or " inside" is never parsed from prose.
pub(crate) struct CensusFinding {
    pub(crate) value: Value,
    pub(crate) registered_path: Option<PathBuf>,
}

impl CensusFinding {
    pub(crate) fn plain(value: Value) -> Self {
        Self {
            value,
            registered_path: None,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn note(
    kind: &str,
    scope: &str,
    slot: Option<&str>,
    slot_type: Option<&str>,
    machine: Option<&str>,
    checkout: Option<&str>,
    detail: String,
    remedy: String,
) -> CensusFinding {
    CensusFinding::plain(json!({
        "kind": kind,
        "scope": scope,
        "slot": slot,
        "slot_type": slot_type,
        "machine": machine,
        "checkout": checkout,
        "detail": detail,
        "remedy": remedy,
    }))
}

pub(crate) fn git_run(repository: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8_lossy(&git_run_bytes(repository, args)?).into_owned())
}

/// [`git_run`] keeping stdout bytes (#2790): Git reports worktree paths
/// as bytes, and a lossy decode makes a present non-UTF8 tree read absent.
fn git_run_bytes(repository: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut command = Command::new("git");
    command.args([
        "--no-replace-objects",
        "-c",
        "core.useReplaceRefs=false",
        "-C",
    ]);
    command.arg(repository);
    command.args(args);
    command.env_clear();
    for (key, value) in crate::config_validate::caller_env() {
        if !crate::config_validate::env_key_matches(&key, |name| name.starts_with("GIT_")) {
            command.env(key, value);
        }
    }
    command.env("LC_ALL", "C");
    command.env("GIT_CONFIG_NOSYSTEM", "1");
    command.env("GIT_CONFIG_GLOBAL", "/dev/null");
    command.env("GIT_CONFIG_SYSTEM", "/dev/null");
    command.env("GIT_NO_REPLACE_OBJECTS", "1");
    // Recycle's boundary covers this runner too (#3137); every other
    // command sees the flag down and runs exactly as before.
    crate::finish_write::judge_git_network(&mut command, args)?;
    let output = command
        .output()
        .map_err(|error| format!("cannot execute Git: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = if stderr.trim().is_empty() {
            stdout.trim().to_string()
        } else {
            stderr.trim().to_string()
        };
        let suffix = if detail.is_empty() {
            String::new()
        } else {
            format!(": {detail}")
        };
        return Err(format!(
            "Git refused in {}: git {}{}",
            repository.display(),
            args.join(" "),
            suffix
        ));
    }
    Ok(output.stdout)
}

fn is_sha(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn unsafe_path(path: &Path) -> bool {
    path.symlink_metadata()
        .map(|meta| meta.file_type().is_symlink() || !meta.is_dir())
        .unwrap_or(true)
}

fn git_common_directory(repository: &Path) -> Result<PathBuf> {
    let stdout = git_run(
        repository,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let common = PathBuf::from(stdout.trim());
    if unsafe_path(&common) {
        return Err(format!(
            "Git reported an unsafe common directory: {}",
            common.display()
        ));
    }
    Ok(common)
}

/// One `git worktree list --porcelain -z` record: every field Git
/// printed, its value as bytes, `None` for a field printed without
/// one (`detached`, `bare`, a reasonless `locked`).
pub(crate) type WorktreeRecord = BTreeMap<String, Option<Vec<u8>>>;

/// Records of a `-z` worktree listing, byte-structural (#2790,
/// Python `_parse_worktree_list_z`): NUL ends a field and an empty
/// field ends a record, so a path holding a newline, a trailing
/// carriage return, a Unicode line separator or non-UTF8 bytes stays
/// itself, and `HEAD`, `branch`, `detached`, `bare`, `locked` and
/// `prunable` keep the values Git printed, a reason's newlines
/// included. Nothing is trimmed.
pub(crate) fn parse_worktree_list_z(stdout: &[u8]) -> Vec<WorktreeRecord> {
    let mut records = Vec::new();
    let mut current = WorktreeRecord::new();
    for field in stdout.split(|byte| *byte == 0) {
        if field.is_empty() {
            if !current.is_empty() {
                records.push(std::mem::take(&mut current));
            }
            continue;
        }
        let (key, value) = match field.iter().position(|byte| *byte == b' ') {
            Some(at) => (&field[..at], Some(field[at + 1..].to_vec())),
            None => (field, None),
        };
        current.insert(String::from_utf8_lossy(key).into_owned(), value);
    }
    if !current.is_empty() {
        records.push(current);
    }
    records
}

/// The path one listing record names, byte for byte.
pub(crate) fn worktree_record_path(record: &WorktreeRecord) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt as _;
    record
        .get("worktree")
        .and_then(Option::as_ref)
        .map(|path| PathBuf::from(std::ffi::OsStr::from_bytes(path)))
}

/// One listing field as text, empty when absent or valueless: only
/// for the fields Git prints as text (`HEAD`, `branch`, a reason),
/// never for the path.
pub(crate) fn worktree_record_text(record: &WorktreeRecord, key: &str) -> String {
    record
        .get(key)
        .and_then(Option::as_ref)
        .map(|value| String::from_utf8_lossy(value).into_owned())
        .unwrap_or_default()
}

/// One `worktree list --porcelain -z` call's records (#2790): the
/// same one Git process the line listing took.
pub(crate) fn git_worktree_records(repository: &Path) -> Result<Vec<WorktreeRecord>> {
    Ok(parse_worktree_list_z(&git_run_bytes(
        repository,
        &["worktree", "list", "--porcelain", "-z"],
    )?))
}

pub(crate) fn git_listed_worktrees(repository: &Path) -> Result<BTreeSet<PathBuf>> {
    Ok(git_worktree_records(repository)?
        .iter()
        .filter_map(worktree_record_path)
        .collect())
}

fn git_worktree_identity(checkout: &Path) -> Result<(PathBuf, PathBuf, String)> {
    let stdout = git_run(
        checkout,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
            "--verify",
            "HEAD^{commit}",
        ],
    )?;
    let lines: Vec<&str> = stdout.lines().collect();
    if lines.len() != 3 {
        return Err(format!(
            "Git did not report one worktree identity for {}: expected three lines, got {}",
            checkout.display(),
            lines.len()
        ));
    }
    let root = PathBuf::from(lines[0].trim());
    if unsafe_path(&root) {
        return Err(format!(
            "Git reported an unsafe repository root: {}",
            root.display()
        ));
    }
    let common = PathBuf::from(lines[1].trim());
    if unsafe_path(&common) {
        return Err(format!(
            "Git reported an unsafe common directory: {}",
            common.display()
        ));
    }
    let sha = lines[2].trim().to_string();
    if !is_sha(&sha) {
        return Err(format!(
            "checkout HEAD is not a full commit: {}",
            checkout.display()
        ));
    }
    Ok((root, common, sha))
}

fn normalize_relative(raw: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    for part in raw.split('/') {
        match part {
            "" | "." => {}
            _ => parts.push(part.to_string()),
        }
    }
    parts
}

fn stored_path_reference(cfg: &Cfg, raw: &str) -> Result<PathBuf> {
    if raw.starts_with('/') {
        return crate::active_state::stored_path_reference(cfg, raw, "checkout path");
    }
    let raw_parts: Vec<&str> = raw.split('/').filter(|part| !part.is_empty()).collect();
    if raw_parts.is_empty() || raw_parts.contains(&"..") {
        return Err(format!(
            "checkout path must be a relative path inside {}: {}",
            cfg.root.display(),
            py_repr(raw)
        ));
    }
    let parts = normalize_relative(raw);
    if parts.is_empty() {
        return Err("checkout path must not be the project root".to_string());
    }
    let mut path = cfg.root.clone();
    for part in parts {
        path.push(part);
    }
    Ok(path)
}

fn stored_repository_path(cfg: &Cfg, raw: &str) -> Result<PathBuf> {
    let (stored, unresolved, allowed_root) =
        crate::active_state::stored_repository_parts(cfg, raw)?;
    crate::config_validate::ensure_no_symlink_components(&allowed_root, &unresolved, "repository")?;
    let absolute = unresolved.canonicalize().map_err(|_| {
        format!(
            "source repository {} does not exist or cannot be resolved: {}",
            py_repr(&stored),
            unresolved.display()
        )
    })?;
    if !absolute.is_dir() {
        return Err(format!(
            "repository does not exist or is unsafe: {}",
            absolute.display()
        ));
    }
    if crate::active_state::within_managed_worktrees(cfg, &absolute) {
        return Err(format!(
            "source repository must be outside the managed worktrees directory: {}",
            absolute.display()
        ));
    }
    Ok(absolute)
}

/// Diagnose Git drift between the active rows and worktree
/// registrations, printing the sorted findings.
pub(crate) fn parse_storage_git(root: Option<&Path>) -> Result<Value> {
    storage_git_document(root, false)
}

fn storage_git_document(root: Option<&Path>, tolerate_unavailable: bool) -> Result<Value> {
    let (machines, findings) = parse_storage_git_inner(root, tolerate_unavailable)?;
    Ok(json!({
        "machines": machines,
        "findings": findings.into_iter().map(|finding| finding.value).collect::<Vec<_>>(),
    }))
}

/// The Git census findings with their registered paths (#2790).
pub(crate) fn parse_storage_git_findings(
    root: Option<&Path>,
    tolerate_unavailable: bool,
) -> Result<Vec<CensusFinding>> {
    Ok(parse_storage_git_inner(root, tolerate_unavailable)?.1)
}

/// Like [`parse_storage_git`], but an unavailable source repository
/// becomes a `repository-evidence-unavailable` finding per checkout
/// and the census continues, as the Python status and doctor tolerate
/// it.  Other resolution failures still refuse.
pub(crate) fn parse_storage_git_tolerant(root: Option<&Path>) -> Result<Value> {
    storage_git_document(root, true)
}

fn parse_storage_git_inner(
    root: Option<&Path>,
    tolerate_unavailable: bool,
) -> Result<(Vec<String>, Vec<CensusFinding>)> {
    let (cfg, _selected) = load_cfg(root, None)?;
    let machines = discover_machines(&cfg.control)?;
    let mut findings: Vec<CensusFinding> = Vec::new();
    let mut records: Vec<(String, String, String, Value)> = Vec::new();
    let mut actives: Vec<Value> = Vec::new();
    for machine in &machines {
        let (active, order) = parse_state_ordered_unguarded(root, Some(machine))?;
        let slots = active
            .get("slots")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        actives.push(active);
        let by_slot: HashMap<String, Value> = slots
            .into_iter()
            .filter_map(|slot| {
                let name = slot.get("slot")?.as_str()?.to_string();
                Some((name, slot))
            })
            .collect();
        for item in &order {
            let stored = by_slot.get(&item.slot).cloned().unwrap_or(Value::Null);
            records.push((
                machine.clone(),
                item.slot.clone(),
                item.slot_type.clone(),
                stored,
            ));
        }
    }
    // Every shard loaded first (#2698), then one root refusal.
    crate::active_state::assert_validate_root_config_matches_documents(&cfg, &actives)?;
    records.sort_by(|left, right| (&left.0, &left.1).cmp(&(&right.0, &right.1)));
    let mut listed_by_repository: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();
    let mut common_by_repository: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    let mut listed_by_common: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();
    let mut recorded_by_common: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();
    let mut source_by_common: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    // Keyed by the row's own census root too (#2698): a same-named
    // directory under the other validate root is not this row.
    let mut record_by_identity: HashMap<(String, PathBuf, String), String> = HashMap::new();
    for (machine, slot, slot_type, stored) in &records {
        let slot_path =
            crate::active_state::record_value_slot_directory(&cfg, slot, slot_type, stored)
                .unwrap_or_else(|_| slot_root(&cfg, slot_type).join(slot));
        if let Some(root) = slot_path.parent() {
            record_by_identity.insert(
                (slot_type.clone(), root.to_path_buf(), slot.clone()),
                machine.clone(),
            );
        }
    }
    for (machine, slot, slot_type, stored) in &records {
        let slot_path =
            crate::active_state::record_value_slot_directory(&cfg, slot, slot_type, stored)
                .unwrap_or_else(|_| slot_root(&cfg, slot_type).join(slot));
        // An unmounted image is never Git-inspected (the filesystem
        // diagnosis owns the image-not-mounted finding), but its
        // checkouts still join the repository census below, exactly as
        // the oracle's `slot_inspectable = False` path does.
        let unmounted =
            crate::storage_state::unmounted_image_detail(&cfg, slot, slot_type, &slot_path)
                .is_some();
        let mut inspectable = !unmounted
            && slot_path.is_dir()
            && !slot_path
                .symlink_metadata()
                .map(|meta| meta.file_type().is_symlink())
                .unwrap_or(false);
        let layout = stored
            .get("layout")
            .and_then(Value::as_str)
            .unwrap_or(&cfg.layout);
        if inspectable && layout == "nested" {
            let readable = match std::fs::read_dir(&slot_path) {
                Ok(entries) => entries.collect::<std::io::Result<Vec<_>>>().is_ok(),
                Err(_) => false,
            };
            if !readable {
                inspectable = false;
            }
        }
        let checkouts = stored
            .get("checkouts")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for checkout in &checkouts {
            if checkout.get("vcs").and_then(Value::as_str) == Some("eden") {
                // Eden backing repos live outside the project by
                // design and have no Git worktree registration to
                // compare (#2520); the Eden paths judge them.
                continue;
            }
            let name = checkout
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let raw_path = checkout
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let path = stored_path_reference(&cfg, raw_path)?;
            let raw_repository = checkout
                .get("repository")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let repository = match stored_repository_path(&cfg, raw_repository) {
                Ok(repository) => repository,
                Err(error)
                    if tolerate_unavailable
                        && error.contains("does not exist or cannot be resolved") =>
                {
                    findings.push(CensusFinding::plain(json!({
                        "kind": "repository-evidence-unavailable",
                        "scope": "row",
                        "slot": slot,
                        "slot_type": slot_type,
                        "machine": machine,
                        "checkout": name,
                        "detail": format!(
                            "cannot inspect repository for checkout {name}: {error}"
                        ),
                        "remedy": "restore the recorded source repository, or record where it moved with 'wrkslots relocate-repository', then rerun 'wrkslots status'; no mutation may rely on unavailable Git evidence",
                    })));
                    continue;
                }
                Err(error) => return Err(error),
            };
            if !listed_by_repository.contains_key(&repository) {
                let common = git_common_directory(&repository)?;
                let listed = git_listed_worktrees(&repository)?;
                common_by_repository.insert(repository.clone(), common);
                listed_by_repository.insert(repository.clone(), listed);
            }
            let common = common_by_repository[&repository].clone();
            let listed = listed_by_repository[&repository].clone();
            source_by_common
                .entry(common.clone())
                .or_insert_with(|| repository.clone());
            listed_by_common
                .entry(common.clone())
                .or_default()
                .extend(listed.iter().cloned());
            recorded_by_common
                .entry(common.clone())
                .or_default()
                .insert(path.clone());
            if !inspectable {
                continue;
            }
            let registered = listed.contains(&path);
            let present = path.symlink_metadata().is_ok();
            if !present {
                if let Some(point) = crate::storage_state::dead_mount_at(&path) {
                    findings.push(note(
                        "dead-fuse-entry",
                        "row",
                        Some(slot),
                        Some(slot_type),
                        Some(machine),
                        Some(&name),
                        crate::storage_state::dead_mount_detail(&point, Some(slot)),
                        crate::storage_state::dead_mount_remedy(&point),
                    ));
                    continue;
                }
                if registered {
                    findings.push(note(
                        "git-registration-without-directory",
                        "row",
                        Some(slot),
                        Some(slot_type),
                        Some(machine),
                        Some(&name),
                        format!(
                            "Git still registers absent checkout path {}",
                            path.display()
                        ),
                        "inspect 'git worktree list --porcelain' and repair or remove the stale registration through Git before reusing this path".to_string(),
                    ));
                }
                continue;
            }
            let is_symlink = path
                .symlink_metadata()
                .map(|meta| meta.file_type().is_symlink())
                .unwrap_or(false);
            if is_symlink || !path.is_dir() {
                findings.push(note(
                    "unsafe-checkout-path",
                    "row",
                    Some(slot),
                    Some(slot_type),
                    Some(machine),
                    Some(&name),
                    format!(
                        "recorded checkout path is not a real directory: {}",
                        path.display()
                    ),
                    "preserve and inspect the recorded path; replace no filesystem object until its ownership is established".to_string(),
                ));
                continue;
            }
            if !registered {
                findings.push(note(
                    "checkout-without-git-registration",
                    "row",
                    Some(slot),
                    Some(slot_type),
                    Some(machine),
                    Some(&name),
                    format!(
                        "checkout exists but Git does not register it at {}",
                        path.display()
                    ),
                    "inspect 'git worktree list --porcelain' and repair the exact worktree registration before mutation".to_string(),
                ));
                continue;
            }
            match git_worktree_identity(&path) {
                Err(message) => findings.push(note(
                    "git-worktree-unreadable",
                    "row",
                    Some(slot),
                    Some(slot_type),
                    Some(machine),
                    Some(&name),
                    format!(
                        "cannot verify recorded checkout {}: {message}",
                        path.display()
                    ),
                    "preserve the checkout and repair its Git metadata before mutation".to_string(),
                )),
                Ok((worktree_root, worktree_common, _head)) => {
                    if worktree_root != path || worktree_common != common {
                        findings.push(note(
                            "git-worktree-mismatch",
                            "row",
                            Some(slot),
                            Some(slot_type),
                            Some(machine),
                            Some(&name),
                            format!(
                                "checkout {} does not identify the recorded repository worktree",
                                path.display()
                            ),
                            "preserve the checkout and repair the exact Git worktree registration before mutation".to_string(),
                        ));
                    }
                }
            }
        }
    }
    let mut roots: Vec<(String, PathBuf)> = slot_census_roots(&cfg);
    // Stable, deepest first: `worktrees/validate/...` is validate,
    // not its agent parent.
    roots.sort_by_key(|(_, path)| std::cmp::Reverse(path.components().count()));
    for (common, registered_paths) in &listed_by_common {
        let source = &source_by_common[common];
        let recorded = recorded_by_common.get(common).cloned().unwrap_or_default();
        let mut extra: Vec<&PathBuf> = registered_paths.difference(&recorded).collect();
        extra.sort();
        for registered_path in extra {
            let managed = roots
                .iter()
                .find(|(_, root)| registered_path == root || registered_path.starts_with(root));
            let Some((slot_type, managed_root_path)) = managed else {
                continue;
            };
            let relative = registered_path
                .strip_prefix(managed_root_path)
                .unwrap_or(Path::new(""));
            let slot = relative.components().next().map(|part| {
                use std::os::unix::ffi::OsStrExt as _;
                crate::transfer_write::python_bytes_text(part.as_os_str().as_bytes())
            });
            let matched_machine = slot.as_ref().and_then(|slot_name| {
                record_by_identity.get(&(
                    slot_type.clone(),
                    managed_root_path.clone(),
                    slot_name.clone(),
                ))
            });
            let (scope, machine) = match matched_machine {
                Some(machine) => ("row", Some(machine.as_str())),
                None => ("directory", None),
            };
            let remedy = if slot_type == "validate" {
                format!(
                    "inspect 'git -C {} worktree list --porcelain'; for a present ownerless validation checkout preserve and inspect it; destructive recovery is disabled because the checkout and Git administration cannot both be fenced against same-UID replacement; use import-existing only for a demonstrably live owner, and repair a missing stale registration before reusing any overlapping path",
                    crate::transfer_write::python_path_text(source)
                )
            } else {
                format!(
                    "inspect 'git -C {} worktree list --porcelain'; declare the worktree with 'wrkslots adopt-checkout SLOT --repo <name>=<path> --coordinator-pid PID --expected-generation N', move it out of the slot with 'git worktree move', or remove the stale Git registration before reusing any overlapping path",
                    crate::transfer_write::python_path_text(source)
                )
            };
            let mut finding = note(
                "git-registration-without-row",
                scope,
                slot.as_deref(),
                Some(slot_type),
                machine,
                None,
                format!(
                    "source repository {} (Git common directory {}) registers {} inside the managed {slot_type} root, but no active checkout row for that repository names it",
                    crate::transfer_write::python_path_text(source),
                    crate::transfer_write::python_path_text(common),
                    crate::transfer_write::python_path_text(registered_path)
                ),
                remedy,
            );
            finding.registered_path = Some(registered_path.clone());
            findings.push(finding);
        }
    }
    findings.sort_by_key(|finding| storage_sort_key(&finding.value));
    Ok((machines, findings))
}
