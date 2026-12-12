//! Stray Git worktree reap (`reap-stray-worktrees`, #775).
//!
//! Reports registrations belonging to no slot and no live process;
//! with apply, preserves a rescue ref and removes each clean,
//! present, unlocked stray with a plain `git worktree remove`.
//! An unowned absent registration is reported by name and never
//! retired in either edition (the Python edition, which the soak
//! wrapper routes --apply to, names the storage proof that kept
//! it); dirty or untracked work is refused with its remedy, never
//! force-removed. No repository-wide prune runs. Live or unpushed
//! work is retained.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::active_state::{
    assert_validate_root_config_matches_documents, load_cfg, record_value_slot_directory,
};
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

/// Python's `assert_ordinary_index`, as the removal routes run
/// it: one `-v` listing, a lowercase tag is assume-unchanged and
/// `S` is skip-worktree, assume-unchanged reported first (#1284).
fn assert_ordinary_index(checkout: &Path) -> Result<()> {
    let listed = git(checkout, &["ls-files", "-v"])?;
    for line in listed.lines() {
        if line
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_lowercase())
        {
            return Err(format!(
                "checkout has assume-unchanged index state: {}",
                line.get(2..).unwrap_or_default()
            ));
        }
    }
    for line in listed.lines() {
        if let Some(rest) = line.strip_prefix("S ") {
            return Err(format!("checkout has skip-worktree index state: {rest}"));
        }
    }
    Ok(())
}

/// Why a stray may not be reaped, or None for a clean present
/// checkout, as in Python's `_stray_retention`: an absent stray
/// is kept and named (never retired: no slot record owns it, so a
/// deleted checkout cannot be told from another project's
/// checkout hidden behind storage this registry does not record);
/// a present one must be a directory, still registered, unlocked,
/// still at the listed HEAD, and clean -- an ordinary index (an
/// assume-unchanged or skip-worktree bit hides edits from both
/// `git status` and a plain `git worktree remove`) and no staged,
/// unstaged, unmerged or untracked path, submodules included. The HEAD
/// rescue ref covers none of that uncommitted work, so a dirty
/// stray is refused by name with its remedy, never force-removed.
fn stray_retention(repository: &Path, path: &Path, head: &str) -> Option<(String, String)> {
    let kept = "retained-registration-kept".to_string();
    let locked = |reason: Option<String>| {
        (
            "retained-locked".to_string(),
            format!(
                "{} is locked in {} ({}); a stray's lock is never dropped",
                path.display(),
                repository.display(),
                reason.as_deref().unwrap_or("no reason given")
            ),
        )
    };
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Some(match worktree_lock_state(repository, path) {
                Ok(Some((true, reason))) => locked(reason),
                Ok(Some((false, _))) => (
                    "retained-absent-unowned".to_string(),
                    format!(
                        "{} is absent and unlocked in {}, but no slot record owns it; \
                         an unowned invisible registration is never retired by reap, \
                         because a deleted checkout cannot be told from another \
                         project's checkout hidden behind storage this registry does \
                         not record. Remedy: restore or mount the checkout, or have \
                         the owning project -- or an operator who can prove it was \
                         deleted -- retire exactly this registration; do not run a \
                         repository-wide prune",
                        path.display(),
                        repository.display()
                    ),
                ),
                Ok(None) => (
                    "reaped".to_string(),
                    "registration already gone; read back unlisted".to_string(),
                ),
                Err(error) => (
                    kept,
                    format!("registration kept: its lock state could not be read ({error})"),
                ),
            });
        }
        Err(error) => {
            return Some((
                kept,
                format!(
                    "registration kept: path {} cannot be inspected ({error})",
                    path.display()
                ),
            ));
        }
    };
    if !metadata.is_dir() {
        return Some((
            kept,
            format!(
                "registration kept: path {} is present but is not a directory",
                path.display()
            ),
        ));
    }
    match worktree_lock_state(repository, path) {
        Ok(Some((true, reason))) => return Some(locked(reason)),
        Ok(Some((false, _))) => {}
        Ok(None) => {
            return Some((
                kept,
                format!(
                    "registration kept: Git no longer registers {} in {}",
                    path.display(),
                    repository.display()
                ),
            ));
        }
        Err(error) => {
            return Some((
                kept,
                format!("registration kept: its lock state could not be read ({error})"),
            ));
        }
    }
    match git(path, &["rev-parse", "--verify", "HEAD"]) {
        Ok(current) if current.trim() == head => {}
        Ok(current) => {
            return Some((
                kept,
                format!(
                    "registration kept: {} is no longer at the listed HEAD {head} ({})",
                    path.display(),
                    current.trim()
                ),
            ));
        }
        Err(error) => {
            return Some((
                kept,
                format!(
                    "registration kept: {} is no longer at the listed HEAD {head} ({error})",
                    path.display()
                ),
            ));
        }
    }
    if let Err(error) = assert_ordinary_index(path) {
        if !error.contains("index state:") {
            return Some((
                kept,
                format!(
                    "registration kept: the index of {} could not be read ({error})",
                    path.display()
                ),
            ));
        }
        return Some((
            "retained-dirty".to_string(),
            format!(
                "{} may hide uncommitted work ({error}); git status and a plain \
                 git worktree remove cannot see edits under an assume-unchanged \
                 or skip-worktree bit, and the HEAD rescue ref does not cover \
                 them, so reap never removes it. Remedy: clear the bit (git \
                 update-index --no-assume-unchanged or --no-skip-worktree on \
                 the named path), commit, stash, or copy any work it hid out \
                 (or delete it yourself), then rerun reap on the clean checkout",
                path.display()
            ),
        ));
    }
    let status = match git(
        path,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    ) {
        Ok(status) => status,
        Err(error) => {
            return Some((
                kept,
                format!(
                    "registration kept: the status of {} could not be read ({error})",
                    path.display()
                ),
            ));
        }
    };
    let entries: Vec<&str> = status
        .split('\0')
        .filter(|entry| !entry.is_empty())
        .collect();
    if !entries.is_empty() {
        let mut shown = entries
            .iter()
            .take(5)
            .map(|entry| entry.get(3..).unwrap_or(entry))
            .collect::<Vec<_>>()
            .join(", ");
        if entries.len() > 5 {
            shown.push_str(", ...");
        }
        return Some((
            "retained-dirty".to_string(),
            format!(
                "{} has {} dirty or untracked path(s) ({shown}); the HEAD rescue ref \
                 does not cover dirty or untracked work, so reap never force-removes \
                 it. Remedy: commit, stash, or copy that work out (or delete it \
                 yourself), then rerun reap on the clean checkout",
                path.display(),
                entries.len()
            ),
        ));
    }
    None
}

pub(crate) fn reap_stray_worktrees(
    root: Option<&Path>,
    machine_override: Option<&str>,
    repositories_in: &[String],
    apply: bool,
    format_json: bool,
) -> Result<(String, bool)> {
    let (cfg, selected) = load_cfg(root, machine_override)?;
    // The whole apply under the mutation locks, as in Python:
    // journals and the owned set are read, and every removal made,
    // in one locked section, so a slot created or a checkout
    // adopted meanwhile cannot be listed after an unlocked
    // snapshot and reaped as a stray.
    let _locks = if apply {
        Some(crate::hold_write::acquire_mutation_locks(
            root,
            machine_override,
            &cfg,
            &selected,
        )?)
    } else {
        None
    };
    if apply {
        // Outstanding journals include event-log pending operations,
        // as the Python edition counts them; a listing failure
        // refuses rather than passing silently.
        let journals = crate::journals_state::parse_journals(root)?;
        if let Some(first) = journals
            .get("journals")
            .and_then(Value::as_array)
            .and_then(|names| names.first())
            .and_then(Value::as_str)
        {
            return Err(format!(
                "an interrupted mutation is recorded in {}; run 'wrkslots recover' first; nothing was reaped",
                cfg.control.join(first).display()
            ));
        }
    }
    let mut owned: BTreeSet<PathBuf> = BTreeSet::new();
    let mut repositories: BTreeSet<PathBuf> = BTreeSet::new();
    // #1433: archived rows whose source repository is gone cannot own
    // any live registration: both modes skip and name them. Active
    // rows with an unresolvable repository refuse (see the walk).
    let mut unresolvable_archives: Vec<Value> = Vec::new();
    let machines = discover_machines(&cfg.control)?;
    // One raw shard, or None for a tolerated archive absence/shape.
    let read_doc = |machine: &str, doc_name: &str, key: &str| -> Result<Option<(PathBuf, Value)>> {
        let doc_path = cfg.control.join(doc_name);
        let text = match std::fs::read_to_string(&doc_path) {
            Ok(text) => text,
            Err(error) if key == "records" && error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(error) if key == "slots" && error.kind() == std::io::ErrorKind::NotFound => {
                // A missing ACTIVE shard never means the machine
                // owns nothing: refuse, as the Python edition
                // does ("missing active state").
                let hint = if cfg.control.join(format!("EVENTS.{machine}")).is_dir() {
                    "; its event log is not folded by this edition, run reap-stray-worktrees through the Python edition"
                } else {
                    ""
                };
                return Err(format!(
                    "missing active state for machine {machine} ({}){hint}",
                    doc_path.display()
                ));
            }
            Err(error) => return Err(format!("cannot read {}: {error}", doc_path.display())),
        };
        let doc = match serde_json::from_str::<Value>(&text) {
            Ok(doc) => doc,
            Err(_error) if key == "records" => return Ok(None),
            Err(error) => return Err(format!("cannot parse {}: {error}", doc_path.display())),
        };
        if doc.get(key).and_then(Value::as_array).is_none() {
            if key == "records" {
                return Ok(None);
            }
            return Err(format!("{} has no {key} array", doc_path.display()));
        }
        Ok(Some((doc_path, doc)))
    };
    // Python reap loads every active shard, then refuses an
    // unset/changed validate_root once (#2698), before ownership
    // is judged under the incoherent config -- a stored scratch
    // checkout would otherwise refuse by its path first.
    let mut actives: Vec<(PathBuf, Value)> = Vec::new();
    for machine in &machines {
        if let Some(doc) = read_doc(machine, &format!("ACTIVE.{machine}.json"), "slots")? {
            actives.push(doc);
        }
    }
    assert_validate_root_config_matches_documents(
        &cfg,
        &actives
            .iter()
            .map(|(_path, doc)| doc.clone())
            .collect::<Vec<_>>(),
    )?;
    for (machine, active) in machines.iter().zip(actives) {
        let mut docs = vec![(active.0, "slots", active.1)];
        if let Some((path, doc)) =
            read_doc(machine, &format!("ARCHIVED.{machine}.json"), "records")?
        {
            docs.push((path, "records", doc));
        }
        for (doc_path, key, doc) in docs {
            let Some(records) = doc.get(key).and_then(Value::as_array) else {
                continue;
            };
            for record in records {
                if key == "slots" {
                    let slot = record.get("slot").and_then(Value::as_str).ok_or_else(|| {
                        format!("{}: an active record has no slot name", doc_path.display())
                    })?;
                    let slot_type = record
                        .get("slot_type")
                        .and_then(Value::as_str)
                        .unwrap_or("agent");
                    // The record's own directory (#2698): a validate
                    // row resolves under its recorded root, or the
                    // legacy root when it carries no field, so the
                    // fenced and ownerless siblings below are read
                    // from that root -- never the other validation
                    // root, where a same-named tree is not this row's.
                    let dir = record_value_slot_directory(&cfg, slot, slot_type, record)?;
                    // A checkout under a live removal's fenced path is
                    // mid-removal, never a stray.
                    let generation = record
                        .get("generation")
                        .and_then(Value::as_i64)
                        .unwrap_or(1);
                    if let Some(parent) = dir.parent() {
                        let entries: Vec<_> = match std::fs::read_dir(parent) {
                            Ok(entries) => entries.collect(),
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                                Vec::new()
                            }
                            Err(error) => {
                                return Err(format!(
                                    "cannot list {} to find fenced siblings ({error}); nothing was reaped",
                                    parent.display()
                                ))
                            }
                        };
                        for entry in entries {
                            let entry = entry.map_err(|error| {
                                format!(
                                    "cannot list {} to find fenced siblings ({error}); nothing was reaped",
                                    parent.display()
                                )
                            })?;
                            let name = entry.file_name().to_string_lossy().into_owned();
                            if name.starts_with(&format!(".{slot}.fenced.{generation}."))
                                || (slot_type == "validate"
                                    && name.starts_with(&format!(".{slot}.ownerless-validate.")))
                            {
                                owned.insert(entry.path());
                            }
                        }
                    }
                    owned.insert(dir);
                }
                if key == "slots"
                    && record.get("checkouts").is_some()
                    && record.get("checkouts").and_then(Value::as_array).is_none()
                {
                    return Err(format!(
                        "{}: an active record's checkouts is not an array",
                        doc_path.display()
                    ));
                }
                if let Some(checkouts) = record.get("checkouts").and_then(Value::as_array) {
                    for checkout in checkouts {
                        if key == "slots" {
                            let raw =
                                checkout
                                    .get("path")
                                    .and_then(Value::as_str)
                                    .ok_or_else(|| {
                                        format!(
                                            "{}: an active checkout has no path",
                                            doc_path.display()
                                        )
                                    })?;
                            owned.insert(stored_path(&cfg, raw, "checkout path")?);
                            if checkout.get("repository").and_then(Value::as_str).is_none() {
                                return Err(format!(
                                    "{}: an active checkout has no repository",
                                    doc_path.display()
                                ));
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
            if let Some((outcome, reason)) = stray_retention(repository, &path, &head) {
                if outcome == "reaped" {
                    // Already gone when rechecked: the dry run has
                    // nothing to plan, --apply reports the read-back.
                    if apply {
                        stray.push(json!({
                            "repository": row["repository"], "path": row["path"],
                            "head": row["head"], "branch": row["branch"],
                            "outcome": outcome, "rescue_ref": "",
                        }));
                    }
                } else {
                    retained.push(json!({
                        "repository": row["repository"], "path": row["path"],
                        "head": row["head"], "branch": row["branch"],
                        "outcome": outcome, "reason": reason,
                    }));
                }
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
            // The guards again, after the rescue ref, index-hidden
            // work included; the plain remove below (never --force)
            // re-checks only ordinary work.
            if let Some((outcome, reason)) = stray_retention(repository, &path, &head) {
                if outcome == "reaped" {
                    // Already gone when rechecked: the dry run has
                    // nothing to plan, --apply reports the read-back.
                    if apply {
                        stray.push(json!({
                            "repository": row["repository"], "path": row["path"],
                            "head": row["head"], "branch": row["branch"],
                            "outcome": outcome, "rescue_ref": rescue_ref,
                        }));
                    }
                } else {
                    retained.push(json!({
                        "repository": row["repository"], "path": row["path"],
                        "head": row["head"], "branch": row["branch"],
                        "outcome": outcome, "reason": reason,
                    }));
                }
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
            match git(
                repository,
                &["worktree", "remove", "--", &path.to_string_lossy()],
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
                    if still_listed || path.symlink_metadata().is_ok() {
                        retained.push(json!({
                            "repository": row["repository"], "path": row["path"],
                            "head": row["head"], "branch": row["branch"],
                            "outcome": "retained-registration-kept",
                            "reason": "registration kept: Git still lists the path after the removal, or the path is still present; read back still registered",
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
                    if let Ok(dir) = record_value_slot_directory(&cfg, slot, slot_type, record) {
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
        let source: String = include_str!("reap_strays.rs")
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let pattern = format!("\"worktree\",\"{}\"", "prune");
        assert!(
            !source.contains(&pattern),
            "repository-wide worktree prune call site reintroduced"
        );
    }
}
