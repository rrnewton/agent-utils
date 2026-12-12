//! Writer: protect one active slot from cleanup and removal.
//!
//! Reproduces the existing `hold` mutation behind the registry locks:
//! partial-state and journal refusals, global-state validation, the
//! target slot's storage findings, the `slot-held` event, and the
//! atomic HOLD record write. Fixture registries only until the
//! edition cutover (see `ensure_states::require_fixture`).

use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::active_state::{load_cfg, Cfg};
use crate::archive_state::parse_archive;
use crate::config_validate::validate_name;
use crate::ensure_states::{
    append_event, atomic_write_json, ensure_event_log, refuse_partial_state, require_fixture,
    utc_now,
};
use crate::git_storage_state::parse_storage_git;
use crate::global_state::discover_machines;
use crate::global_state::{event_log_status, load_event_chain, EventLogStatus};
use crate::hold_state::parse_hold;
use crate::journals_state::parse_journals;
use crate::storage_state::parse_storage;
type Result<T> = std::result::Result<T, String>;

/// Validate every machine's snapshot state the way the existing
/// global-state validation does: duplicate slots and agents across
/// machines, duplicate archived slots, and active/archived overlap.
pub(crate) fn validate_global(root: Option<&Path>, cfg: &Cfg) -> Result<()> {
    validate_global_tolerating(root, cfg, &std::collections::HashMap::new())
}

/// `validate_global` tolerating the active/archived overlap of the
/// given slot-to-generation rows only, on one machine: the exact
/// rows of an outstanding recover-absent-validate-rows batch, whose
/// archive and removal now commit together (#2571) but whose
/// interrupted journal a heartbeat may still meet (#2570, mirroring
/// the Python edition's `_validate_global_state_beside_absent_batch`,
/// which likewise matches machine, generation, and recovery
/// identity before tolerating).
pub(crate) fn validate_global_tolerating(
    root: Option<&Path>,
    cfg: &Cfg,
    tolerated: &std::collections::HashMap<String, i64>,
) -> Result<()> {
    // Python `_validate_global_state_once` order (#2698): every
    // active shard, cross-shard duplicates, every archive, archived
    // duplicates, the root-change refusal, then overlap. No shard's
    // root error preempts a later error or duplicate.
    let machines = discover_machines(&cfg.control)?;
    let mut actives: Vec<Value> = Vec::new();
    let mut orders: Vec<Vec<crate::active_state::RecordOrder>> = Vec::new();
    for machine in &machines {
        let (active, order) =
            crate::active_state::parse_state_ordered_unguarded(root, Some(machine))?;
        actives.push(active);
        orders.push(order);
    }
    let mut slot_machine: Vec<(String, String)> = Vec::new();
    let mut agent_slot: Vec<(String, String)> = Vec::new();
    for (machine, order) in machines.iter().zip(&orders) {
        for record in order {
            let name = &record.slot;
            if let Some((_, previous)) = slot_machine.iter().find(|(slot, _)| slot == name) {
                if previous != machine {
                    return Err(format!(
                        "slot '{name}' is active in both {previous} and {machine}"
                    ));
                }
            } else {
                slot_machine.push((name.clone(), machine.clone()));
            }
            if record.slot_type == "agent" && !record.imported {
                if let Some((_, previous)) =
                    agent_slot.iter().find(|(agent, _)| *agent == record.agent)
                {
                    if *previous != record.slot {
                        return Err(format!(
                            "agent '{}' owns both {previous} and {}",
                            record.agent, record.slot
                        ));
                    }
                } else {
                    agent_slot.push((record.agent.clone(), record.slot.clone()));
                }
            }
        }
    }
    let mut archives: Vec<Value> = Vec::new();
    for machine in &machines {
        archives.push(parse_archive(root, Some(machine))?);
    }
    let mut archived: Vec<(String, String, Option<i64>)> = Vec::new();
    for (machine, archive) in machines.iter().zip(&archives) {
        if let Some(records) = archive.get("records").and_then(Value::as_array) {
            for record in records {
                let name = record
                    .get("slot")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if let Some((_, previous, _)) = archived.iter().find(|(slot, _, _)| slot == name) {
                    if previous != machine {
                        return Err(format!(
                            "slot '{name}' is archived in both {previous} and {machine}"
                        ));
                    }
                } else {
                    archived.push((
                        name.to_string(),
                        machine.clone(),
                        record.get("generation").and_then(Value::as_i64),
                    ));
                }
            }
        }
    }
    crate::active_state::assert_validate_root_config_matches_documents(cfg, &actives)?;
    for (name, archive_machine, generation) in &archived {
        if let Some((_, active_machine)) = slot_machine.iter().find(|(slot, _)| slot == name) {
            // Tolerated only as the batch's exact row: same machine
            // on both sides and the batch item's generation (#2570
            // review).
            if *active_machine == *archive_machine
                && generation.is_some()
                && tolerated.get(name) == generation.as_ref()
            {
                continue;
            }
            return Err(format!(
                "slot '{name}' is active on {active_machine} and archived on {archive_machine}"
            ));
        }
    }
    Ok(())
}

/// Take the config-directory, global, and machine locks in the
/// existing order, refusing a configuration changed while starting.
pub(crate) struct MutationLocks {
    _config: Option<ConfigLock>,
    _global: crate::ensure_states::Flock,
    _machine: crate::ensure_states::Flock,
}

pub(crate) fn acquire_mutation_locks(
    root: Option<&Path>,
    machine_override: Option<&str>,
    cfg: &Cfg,
    selected: &str,
) -> Result<MutationLocks> {
    acquire_mutation_locks_with_wait(
        root,
        machine_override,
        cfg,
        selected,
        crate::ensure_states::lock_wait(),
    )
}

pub(crate) fn acquire_mutation_locks_with_wait(
    root: Option<&Path>,
    machine_override: Option<&str>,
    cfg: &Cfg,
    selected: &str,
    wait: std::time::Duration,
) -> Result<MutationLocks> {
    acquire_mutation_locks_inner(root, machine_override, cfg, selected, wait)
}

/// Whether a reloaded configuration still matches the starting one:
/// the configuration file's SHA-256 (mirroring the Python registry
/// identity's `config_sha256`) plus every field this edition's `Cfg`
/// carries. A hand-built fixture `Cfg` has no file hash; the field
/// comparison still gates it. Anything the Rust `Cfg` does not carry
/// at all is covered by the file hash, because `load_cfg` hashes the
/// bytes it parsed (#2833).
fn cfg_matches(reloaded: &Cfg, reloaded_selected: &str, cfg: &Cfg, selected: &str) -> bool {
    reloaded_selected == selected
        && reloaded.root == cfg.root
        && reloaded.control == cfg.control
        && reloaded.worktrees == cfg.worktrees
        && reloaded.layout == cfg.layout
        && reloaded.default_remote == cfg.default_remote
        && reloaded.default_landed_ref == cfg.default_landed_ref
        && reloaded.machine == cfg.machine
        && reloaded.harness_repo == cfg.harness_repo
        && reloaded.eden_mount_root == cfg.eden_mount_root
        && reloaded.validate_root == cfg.validate_root
        && reloaded.validation_exclusion_roots == cfg.validation_exclusion_roots
        && reloaded.remote_ssh_commands == cfg.remote_ssh_commands
        && (cfg.config_sha256.is_empty() || reloaded.config_sha256 == cfg.config_sha256)
}

fn acquire_mutation_locks_inner(
    root: Option<&Path>,
    machine_override: Option<&str>,
    cfg: &Cfg,
    selected: &str,
    wait: std::time::Duration,
) -> Result<MutationLocks> {
    // One shared deadline across the config, global and machine locks
    // (#1808 review), as in the Python edition's _mutation_locks: the
    // caller's wait bounds the whole acquisition, never each lock.
    // The config pair is held only for the re-check and released
    // before queueing (#2833); the SHA gate under global+machine
    // proves the checked configuration is still current.
    let deadline = std::time::Instant::now() + wait;
    let config_sha256 = {
        // A caller already holding the registry lock cannot take the
        // config pair without inverting the global lock order; it
        // reloads without the pair and the hash coherence check
        // still refuses a torn or changed configuration.
        let _config = if crate::ensure_states::thread_holds(&cfg.control.join("ACTIVE.global.lock"))
        {
            None
        } else {
            Some(acquire_config_lock_with_deadline(cfg, deadline)?)
        };
        let (reloaded, reloaded_selected) = load_cfg(root, machine_override)?;
        if !cfg_matches(&reloaded, &reloaded_selected, cfg, selected) {
            return Err(
                "configuration changed while this command was starting; rerun so it uses one coherent policy"
                    .to_string(),
            );
        }
        reloaded.config_sha256
    };
    let global = crate::ensure_states::acquire_lock_with_deadline(
        &cfg.control.join("ACTIVE.global.lock"),
        &cfg.control.join("ACTIVE"),
        deadline,
    )?;
    let machine = crate::ensure_states::acquire_lock_with_deadline(
        &cfg.control.join(format!("ACTIVE.{selected}.json.lock")),
        &cfg.control.join(format!("ACTIVE.{selected}.json")),
        deadline,
    )?;
    let (gated, gated_selected) = load_cfg(root, machine_override)?;
    if !cfg_matches(&gated, &gated_selected, cfg, selected)
        || (!config_sha256.is_empty() && gated.config_sha256 != config_sha256)
    {
        return Err(
            "configuration changed while this command was queueing for its locks. state: REFUSED -- nothing was written"
                .to_string(),
        );
    }
    Ok(MutationLocks {
        _config: None,
        _global: global,
        _machine: machine,
    })
}

/// A finding as a refusal message: its detail plus its remedy, the
/// way the Python edition prints REFUSED and REMEDY together.
fn finding_error(finding: &Value) -> String {
    let detail = finding
        .get("detail")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let remedy = finding
        .get("remedy")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if remedy.is_empty() {
        detail.to_string()
    } else {
        format!("{detail}\nremedy: {remedy}")
    }
}

pub(crate) fn refuse_target_storage(root: Option<&Path>, slot: &str) -> Result<()> {
    for value in [parse_storage(root)?, parse_storage_git(root)?] {
        if let Some(findings) = value.get("findings").and_then(Value::as_array) {
            for finding in findings {
                if finding.get("slot").and_then(Value::as_str) == Some(slot) {
                    return Err(finding_error(finding));
                }
            }
        }
    }
    Ok(())
}

/// Undeclared linked worktrees of other repositories inside a slot
/// (#1400), mirroring the Python edition's `_foreign_checkouts_in_slot`:
/// `(repository, project-relative path)` pairs from top-level slot
/// entries no checkout names, plus worktrees a declared repository
/// registers inside the slot that this record does not explain.
pub(crate) fn foreign_checkouts(
    cfg: &crate::active_state::Cfg,
    active: &Value,
    record: &Value,
) -> Vec<(String, String)> {
    use std::collections::BTreeMap;
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let slot_type = record
        .get("slot_type")
        .and_then(Value::as_str)
        .unwrap_or("agent");
    let recorded = record
        .get("validate_root")
        .and_then(Value::as_str)
        .map(std::path::PathBuf::from);
    let Ok(slot_directory) =
        crate::active_state::record_slot_directory(cfg, slot, slot_type, recorded.as_deref())
    else {
        return Vec::new();
    };
    let mut foreign: BTreeMap<String, String> = BTreeMap::new();
    let mut note = |repository: &Path, path: &Path| {
        let relative = path
            .strip_prefix(&cfg.root)
            .map(|rel| rel.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| path.display().to_string());
        foreign.insert(relative.clone(), repository.display().to_string());
    };
    let named: Vec<String> = record
        .get("checkouts")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("name").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if let Ok(entries) = std::fs::read_dir(&slot_directory) {
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            if named.contains(&name) || name == "HANDOFF.md" {
                continue;
            }
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() || !file_type.is_dir() {
                continue;
            }
            if !path.join(".git").exists() {
                continue;
            }
            if let Ok(common_raw) =
                crate::git_storage_state::git_run(&path, &["rev-parse", "--git-common-dir"])
            {
                let common = {
                    let raw = common_raw.trim();
                    if Path::new(raw).is_absolute() {
                        PathBuf::from(raw)
                    } else {
                        path.join(raw)
                    }
                };
                let repository = if common.file_name().is_some_and(|part| part == ".git") {
                    common
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or(common.clone())
                } else {
                    common
                };
                note(&repository, &path);
            }
        }
    }
    // Worktrees a declared repository registers inside this slot.
    let mut repositories: Vec<PathBuf> = Vec::new();
    if let Some(slots) = active.get("slots").and_then(Value::as_array) {
        for item in slots {
            if let Some(checkouts) = item.get("checkouts").and_then(Value::as_array) {
                for checkout in checkouts {
                    if let Ok((_, repository)) = crate::finish_write::stored_repository_path(
                        cfg,
                        checkout
                            .get("repository")
                            .and_then(Value::as_str)
                            .unwrap_or_default(),
                    ) {
                        if !repositories.contains(&repository) {
                            repositories.push(repository);
                        }
                    }
                }
            }
        }
    }
    for repository in &repositories {
        let Ok(listing) =
            crate::git_storage_state::git_run(repository, &["worktree", "list", "--porcelain"])
        else {
            continue;
        };
        for line in listing.lines() {
            let Some(raw) = line.strip_prefix("worktree ") else {
                continue;
            };
            let registered = PathBuf::from(raw.trim());
            if !registered.starts_with(&slot_directory) {
                continue;
            }
            let explained = record
                .get("checkouts")
                .and_then(Value::as_array)
                .is_some_and(|checkouts| {
                    checkouts.iter().any(|checkout| {
                        cfg.root.join(
                            checkout
                                .get("path")
                                .and_then(Value::as_str)
                                .unwrap_or_default(),
                        ) == registered
                    })
                });
            if !explained {
                note(repository, &registered);
            }
        }
    }
    foreign
        .into_iter()
        .map(|(path, repository)| (repository, path))
        .collect()
}

/// Like `refuse_target_storage`, but findings that only report a
/// foreign nested checkout from `foreign_checkouts` are tolerated:
/// write-handoff warns and records them instead of refusing (#1400).
pub(crate) fn refuse_target_storage_tolerating_foreign(
    root: Option<&Path>,
    slot: &str,
    foreign: &[(String, String)],
) -> Result<()> {
    let foreign_names: Vec<String> = foreign
        .iter()
        .map(|(_, path)| path.rsplit('/').next().unwrap_or(path.as_str()).to_string())
        .collect();
    for value in [parse_storage(root)?, parse_storage_git(root)?] {
        if let Some(findings) = value.get("findings").and_then(Value::as_array) {
            for finding in findings {
                if finding.get("slot").and_then(Value::as_str) == Some(slot) {
                    let kind = finding
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let detail = finding
                        .get("detail")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let tolerated = (kind == "unexpected-entry"
                        && finding
                            .get("checkout")
                            .and_then(Value::as_str)
                            .is_some_and(|name| foreign_names.iter().any(|item| item == name)))
                        || (kind == "git-registration-without-row"
                            && foreign
                                .iter()
                                .any(|(_, path)| detail.contains(path.as_str())));
                    if tolerated {
                        continue;
                    }
                    return Err(finding_error(finding));
                }
            }
        }
    }
    Ok(())
}

/// Like `refuse_target_storage`, but `git-registration-without-row`
/// findings for the target slot are collected as warnings instead of
/// refusing: transfer-owner, heartbeat and hold (#2122) tolerate
/// unregistered nested worktrees.
pub(crate) fn refuse_target_storage_except_nested(
    root: Option<&Path>,
    slot: &str,
) -> Result<Vec<(String, Option<PathBuf>)>> {
    refuse_target_storage_except_nested_census(root, slot, false)
}

/// [`refuse_target_storage_except_nested`] over the tolerant Git census
/// (#2396), for heartbeat: another row whose source repository was
/// deleted becomes that row's own finding, which this slot's command
/// ignores, instead of refusing every heartbeat on the host. The
/// target's own unavailable repository is still one of its findings and
/// refuses. Hold and transfer-owner keep the strict census until #2397
/// narrows them in both editions.
pub(crate) fn refuse_target_storage_except_nested_tolerant(
    root: Option<&Path>,
    slot: &str,
) -> Result<Vec<(String, Option<PathBuf>)>> {
    refuse_target_storage_except_nested_census(root, slot, true)
}

fn refuse_target_storage_except_nested_census(
    root: Option<&Path>,
    slot: &str,
    tolerate_unavailable: bool,
) -> Result<Vec<(String, Option<PathBuf>)>> {
    // Each tolerated registration carries the census's own path
    // (#2790), never a path re-parsed from its detail prose.
    let mut warnings: Vec<(String, Option<PathBuf>)> = Vec::new();
    let mut findings: Vec<crate::git_storage_state::CensusFinding> = Vec::new();
    if let Some(items) = parse_storage(root)?
        .get("findings")
        .and_then(Value::as_array)
    {
        findings.extend(
            items
                .iter()
                .cloned()
                .map(crate::git_storage_state::CensusFinding::plain),
        );
    }
    findings.extend(crate::git_storage_state::parse_storage_git_findings(
        root,
        tolerate_unavailable,
    )?);
    for finding in findings {
        if finding.value.get("slot").and_then(Value::as_str) == Some(slot) {
            let detail = finding
                .value
                .get("detail")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if finding.value.get("kind").and_then(Value::as_str)
                == Some("git-registration-without-row")
            {
                // Row scope only (#2790, #2698, Python
                // `_assert_registry_storage_consistent`): the census
                // attributes a registration to a row only under the
                // root that row was recorded under, so a same-name
                // directory-scope namesake in the other validation
                // root is never counted or recorded as the target's
                // nested work. A present namesake directory is its
                // own finding above and still refuses.
                if finding.value.get("scope").and_then(Value::as_str) == Some("row") {
                    warnings.push((detail, finding.registered_path));
                }
            } else {
                return Err(detail);
            }
        }
    }
    Ok(warnings)
}

/// Report dead FUSE findings (#1802), mirroring the Python
/// `_report_dead_mounts`: another slot's dead entry is warned about
/// and retained; the acted-on slot's dead entry refuses, naming it.
pub(crate) fn report_dead_findings(root: Option<&Path>, acted_slot: &str) -> Result<()> {
    report_dead_findings_census(root, acted_slot, false)
}

/// [`report_dead_findings`] over the tolerant Git census (#2396): a row
/// whose source repository was deleted is that row's finding, not a
/// refusal of the command acting on `acted_slot`. Python's
/// `_report_dead_mounts` resolves no repository at all.
pub(crate) fn report_dead_findings_tolerant(root: Option<&Path>, acted_slot: &str) -> Result<()> {
    report_dead_findings_census(root, acted_slot, true)
}

fn report_dead_findings_census(
    root: Option<&Path>,
    acted_slot: &str,
    tolerate_unavailable: bool,
) -> Result<()> {
    let git = if tolerate_unavailable {
        crate::git_storage_state::parse_storage_git_tolerant(root)?
    } else {
        crate::git_storage_state::parse_storage_git(root)?
    };
    for value in [crate::storage_state::parse_storage(root)?, git] {
        let Some(findings) = value.get("findings").and_then(Value::as_array) else {
            continue;
        };
        for finding in findings {
            if finding.get("kind").and_then(Value::as_str) != Some("dead-fuse-entry") {
                continue;
            }
            let detail = finding
                .get("detail")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let remedy = finding
                .get("remedy")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if finding.get("slot").and_then(Value::as_str) == Some(acted_slot) {
                return Err(format!(
                    "{detail}; it lies in slot {acted_slot}, the slot this command acts on, so the command refuses and nothing was changed\nremedy: {remedy}"
                ));
            }
            eprintln!(
                "WARNING: {detail}. state: RETAINED -- this command acts on slot {acted_slot}, does not inspect the dead entry, and changed nothing for its owning slot. remedy: {remedy}"
            );
        }
    }
    Ok(())
}

pub(crate) struct ConfigLock {
    _file: std::fs::File,
    _config_file: Option<std::fs::File>,
}

impl Drop for ConfigLock {
    fn drop(&mut self) {
        if self._config_file.is_some() {
            crate::ensure_states::lock_order_release("config.lock");
        }
        crate::ensure_states::lock_order_release("project-root");
    }
}

pub(crate) fn acquire_config_lock(cfg: &Cfg) -> Result<ConfigLock> {
    acquire_config_lock_with_wait(cfg, crate::ensure_states::lock_wait())
}

pub(crate) fn acquire_config_lock_with_wait(
    cfg: &Cfg,
    wait: std::time::Duration,
) -> Result<ConfigLock> {
    acquire_config_lock_with_deadline(cfg, std::time::Instant::now() + wait)
}

pub(crate) fn acquire_config_lock_with_deadline(
    cfg: &Cfg,
    deadline: std::time::Instant,
) -> Result<ConfigLock> {
    // Dual lock in the fixed order (#1808-D): the legacy flock on the
    // project root directory first (the lock every released version
    // takes), then the dedicated config.lock file, one shared deadline.
    let started = std::time::Instant::now();
    let busy = |member: &Path, member_name: &str| {
        format!(
            "configuration lock is busy for {}; waited {:.1}s for the {} lock; held by {} at refusal; retry after the other wrkslots mutation exits",
            member.display(),
            started.elapsed().as_secs_f64(),
            member_name,
            crate::ensure_states::holder_class(member, true)
        )
    };
    let file = std::fs::File::open(&cfg.root).map_err(|error| {
        format!(
            "cannot open configuration lock {}: {error}",
            cfg.root.display()
        )
    })?;
    crate::ensure_states::flock_wait(&file, deadline)
        .map_err(|_| busy(&cfg.root, "project-root"))?;
    crate::ensure_states::lock_order_acquire("project-root")?;
    let lock_file_path = cfg.control.join("config.lock");
    let config_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_file_path)
        .map_err(|error| {
            // The order record is thread-local: never leak it on an
            // error path (see ensure_states::acquire_lock_with_deadline).
            crate::ensure_states::lock_order_release("project-root");
            format!(
                "cannot open configuration lock {}: {error}",
                lock_file_path.display()
            )
        })?;
    match crate::ensure_states::flock_wait(&config_file, deadline) {
        Ok(()) => {
            if let Err(error) = crate::ensure_states::lock_order_acquire("config.lock") {
                crate::ensure_states::lock_order_release("project-root");
                return Err(error);
            }
            Ok(ConfigLock {
                _file: file,
                _config_file: Some(config_file),
            })
        }
        Err(_) => {
            crate::ensure_states::lock_order_release("project-root");
            Err(busy(&lock_file_path, "config.lock"))
        }
    }
}

/// One slot's hold replayed from a machine event chain: the imported
/// holds, then `slot-held` / `slot-hold-released` in chain order.
/// Mirrors `_holds_from_events` for a single slot.
pub(crate) fn hold_from_events(events: &[Value], machine: &str, slot: &str) -> Value {
    let mut held: Option<Value> = None;
    for event in events {
        let payload = event.get("payload").cloned().unwrap_or(Value::Null);
        match event.get("kind").and_then(Value::as_str) {
            Some("state-imported") => {
                if let Some(holds) = payload.get("holds").and_then(Value::as_array) {
                    for hold in holds {
                        if hold.get("slot").and_then(Value::as_str) == Some(slot) {
                            held = Some(hold.clone());
                        }
                    }
                }
            }
            Some("slot-held") if payload.get("slot").and_then(Value::as_str) == Some(slot) => {
                held = Some(json!({
                    "schema": 1,
                    "machine": machine,
                    "slot": slot,
                    "held_at": event.get("recorded_at").cloned().unwrap_or(Value::Null),
                    "reason": payload.get("reason").cloned().unwrap_or(Value::Null),
                }));
            }
            Some("slot-hold-released")
                if payload.get("slot").and_then(Value::as_str) == Some(slot) =>
            {
                held = None;
            }
            _ => {}
        }
    }
    held.unwrap_or(Value::Null)
}

/// Every requested slot's hold from one replay of a machine event
/// chain: the batch form of `hold_from_events` (#1284), so an audit
/// folds the log once per machine instead of once per row. A slot with
/// no hold maps to `Value::Null`, as `hold_from_events` returns.
pub(crate) fn holds_from_events(
    events: &[Value],
    machine: &str,
    slots: &std::collections::BTreeSet<String>,
) -> std::collections::BTreeMap<String, Value> {
    let mut held: std::collections::BTreeMap<String, Option<Value>> =
        slots.iter().map(|slot| (slot.clone(), None)).collect();
    for event in events {
        let Some(payload) = event.get("payload") else {
            continue;
        };
        match event.get("kind").and_then(Value::as_str) {
            Some("state-imported") => {
                if let Some(holds) = payload.get("holds").and_then(Value::as_array) {
                    for hold in holds {
                        if let Some(slot) = hold.get("slot").and_then(Value::as_str) {
                            if let Some(entry) = held.get_mut(slot) {
                                *entry = Some(hold.clone());
                            }
                        }
                    }
                }
            }
            Some("slot-held") => {
                if let Some(slot) = payload.get("slot").and_then(Value::as_str) {
                    if let Some(entry) = held.get_mut(slot) {
                        *entry = Some(json!({
                            "schema": 1,
                            "machine": machine,
                            "slot": slot,
                            "held_at": event
                                .get("recorded_at")
                                .cloned()
                                .unwrap_or(Value::Null),
                            "reason": payload.get("reason").cloned().unwrap_or(Value::Null),
                        }));
                    }
                }
            }
            Some("slot-hold-released") => {
                if let Some(slot) = payload.get("slot").and_then(Value::as_str) {
                    if let Some(entry) = held.get_mut(slot) {
                        *entry = None;
                    }
                }
            }
            _ => {}
        }
    }
    held.into_iter()
        .map(|(slot, hold)| (slot, hold.unwrap_or(Value::Null)))
        .collect()
}

/// The current hold for one slot: replayed from the event log when the
/// log derives the machine, else the snapshot HOLD record.
pub(crate) fn current_hold(
    root: Option<&Path>,
    cfg: &Cfg,
    selected: &str,
    slot: &str,
) -> Result<Value> {
    let directory = cfg.control.join(format!("EVENTS.{selected}"));
    match event_log_status(&directory) {
        EventLogStatus::Invalid(message) => return Err(message),
        EventLogStatus::Derived => {
            let events = load_event_chain(&directory, selected)?;
            return Ok(hold_from_events(&events, selected, slot));
        }
        EventLogStatus::Snapshot => {}
    }
    parse_hold(root, Some(selected), slot)
}

/// The active document for the selected machine: the event fold
/// when the log derives the machine (import plus
/// `active-state-recorded` replacements), else the snapshot shard.
/// The #2698 root-change refusal judges the spliced final rows --
/// never the import, whose scratch row a later event may have
/// removed, and never missing one a later event added.
pub(crate) fn active_document(root: Option<&Path>, cfg: &Cfg, selected: &str) -> Result<Value> {
    let document = active_document_unguarded(root, cfg, selected)?;
    crate::active_state::assert_validate_root_config_matches_rows(cfg, &document)?;
    Ok(document)
}

/// `active_document` without the root-change refusal, for a caller
/// that loads every shard and archive first, or names its own
/// refusal order (slot-blockers' unknown slot) (#2698).
pub(crate) fn active_document_unguarded(
    root: Option<&Path>,
    cfg: &Cfg,
    selected: &str,
) -> Result<Value> {
    let directory = cfg.control.join(format!("EVENTS.{selected}"));
    if let EventLogStatus::Derived = event_log_status(&directory) {
        let events = load_event_chain(&directory, selected)?;
        let imports: Vec<&Value> = events
            .iter()
            .filter(|event| event.get("kind").and_then(Value::as_str) == Some("state-imported"))
            .collect();
        if imports.len() > 1 {
            return Err("append-only event log imports state more than once".to_string());
        }
        if let Some(event) = imports.first() {
            let raw = event
                .get("payload")
                .and_then(|payload| payload.get("active"))
                .cloned()
                .ok_or_else(|| "state-imported event has no active state".to_string())?;
            let mut document = crate::active_state::normalize_active_value(
                cfg,
                &raw,
                selected,
                "state-imported event active",
            )?;
            for event in &events {
                if event.get("kind").and_then(Value::as_str) != Some("active-state-recorded") {
                    continue;
                }
                let payload = event.get("payload").cloned().unwrap_or(Value::Null);
                let slot = payload
                    .get("slot")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let mut slots: Vec<Value> = document
                    .get("slots")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                match payload.get("record") {
                    Some(Value::Null) | None => {
                        slots.retain(|item| item.get("slot").and_then(Value::as_str) != Some(slot));
                    }
                    Some(record) => {
                        if let Some(item) = slots
                            .iter_mut()
                            .find(|item| item.get("slot").and_then(Value::as_str) == Some(slot))
                        {
                            *item = record.clone();
                        } else {
                            slots.push(record.clone());
                        }
                    }
                }
                if let Some(object) = document.as_object_mut() {
                    object.insert("slots".to_string(), json!(slots));
                    if let Some(revision) = payload.get("revision").cloned() {
                        object.insert("revision".to_string(), revision);
                    }
                }
            }
            if let Some(object) = document.as_object_mut() {
                if let Some(slots) = object.get_mut("slots").and_then(Value::as_array_mut) {
                    slots.sort_by(|left, right| {
                        left.get("slot")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .cmp(
                                right
                                    .get("slot")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default(),
                            )
                    });
                }
            }
            return Ok(document);
        }
    }
    Ok(crate::active_state::parse_state_ordered_unguarded(root, Some(selected))?.0)
}

pub(crate) fn hold_slot(
    root: Option<&Path>,
    machine_override: Option<&str>,
    slot: &str,
    reason: &str,
) -> Result<Value> {
    require_fixture()?;
    let (cfg, selected): (Cfg, String) = load_cfg(root, machine_override)?;
    validate_name(&selected, "machine")?;
    validate_name(slot, "slot")?;
    let reason = reason.trim();
    if reason.is_empty() {
        return Err("hold requires a non-empty --reason".to_string());
    }
    // Queues without the configuration locks (#2000): the hold write is built
    // only from the re-judged record and the reason argument.
    let _locks = acquire_mutation_locks(root, machine_override, &cfg, &selected)?;
    refuse_partial_state(&cfg.control)?;
    let journals = parse_journals(root)?;
    if let Some(names) = journals.get("journals").and_then(Value::as_array) {
        for name in names.iter().filter_map(Value::as_str) {
            if let Some(message) =
                crate::journals_state::journal_blocker_message_scoped(&cfg.control, name, slot)
            {
                return Err(message);
            }
        }
    }
    validate_global(root, &cfg)?;
    // #2122: a hold is the protective direction, so a nested worktree
    // Git registers inside this slot without a checkout row warns
    // instead of refusing, as heartbeat (#1492) and transfer-owner
    // already do. #2790: a registration whose directory is absent here
    // is tolerated too (it may be storage out of this view, exactly
    // when a hold matters most), warned about, and counted.
    let nested_warnings = refuse_target_storage_except_nested(root, slot)?;
    let mut present_count = 0usize;
    let mut absent_count = 0usize;
    let mut other_count = 0usize;
    for (detail, registered) in &nested_warnings {
        match crate::status_state::registration_path_state(registered.as_deref()) {
            "absent" => {
                absent_count += 1;
                eprintln!(
                    "WARNING: slot {slot} has a nested registration whose directory is absent here: {detail}. state: hold recorded anyway; {}",
                    crate::status_state::NESTED_REGISTRATION_ABSENT_REMEDY
                );
            }
            "other" => {
                // A symlink, file or unreadable path is not a present
                // worktree, but a hold still must not refuse over it.
                other_count += 1;
                eprintln!(
                    "WARNING: slot {slot} has a nested registration whose path is not a directory here: {detail}. state: hold recorded anyway; it is retained and not inspected, and is not counted as a present worktree"
                );
            }
            _ => {
                present_count += 1;
                eprintln!(
                    "WARNING: slot {slot} has a nested worktree Git registers without a checkout row: {detail}. state: hold recorded anyway; the nested worktree is retained and not inspected"
                );
            }
        }
    }
    if present_count + absent_count + other_count > 0 {
        eprintln!(
            "hold: {} nested registrations ({present_count} present, {absent_count} absent{})",
            present_count + absent_count + other_count,
            if other_count > 0 {
                format!(", {other_count} not a directory")
            } else {
                String::new()
            }
        );
    }
    report_dead_findings(root, slot)?;
    let active = active_document(root, &cfg, &selected)?;
    let record = active
        .get("slots")
        .and_then(Value::as_array)
        .and_then(|slots| {
            slots
                .iter()
                .find(|item| item.get("slot").and_then(Value::as_str) == Some(slot))
        })
        .ok_or_else(|| format!("slot '{slot}' is not active on machine {selected}"))?;
    let generation = record.get("generation").cloned().unwrap_or(json!(0));
    let existing = current_hold(root, &cfg, &selected, slot)?;
    if !existing.is_null() {
        let existing_reason = existing
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if existing_reason != reason {
            return Err(format!(
                "slot {slot} is already held for a different reason: {existing_reason}"
            ));
        }
        return Ok(json!({
            "machine": selected,
            "slot": slot,
            "reason": reason,
            "already_held": true,
        }));
    }
    ensure_event_log(root, &cfg, &selected)?;
    append_event(
        &cfg,
        &selected,
        "slot-held",
        json!({"slot": slot, "generation": generation, "reason": reason}),
    )?;
    let path = cfg.control.join(format!(
        "HOLD.{}.{}.{}.json",
        selected.chars().count(),
        selected,
        slot
    ));
    atomic_write_json(
        &path,
        &json!({
            "schema": 1,
            "machine": selected,
            "slot": slot,
            "held_at": utc_now(),
            "reason": reason,
        }),
    )?;
    Ok(json!({
        "machine": selected,
        "slot": slot,
        "reason": reason,
        "already_held": false,
    }))
}

fn remove_control_file(path: &Path) -> Result<()> {
    if path
        .symlink_metadata()
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Err(format!(
            "control file must not be a symlink: {}",
            path.display()
        ));
    }
    std::fs::remove_file(path)
        .map_err(|error| format!("cannot remove control file {}: {error}", path.display()))?;
    let parent = path.parent().unwrap_or(Path::new("."));
    let dir = std::fs::File::open(parent)
        .map_err(|error| format!("cannot remove control file {}: {error}", path.display()))?;
    dir.sync_all()
        .map_err(|error| format!("cannot remove control file {}: {error}", path.display()))?;
    Ok(())
}

pub(crate) fn storage_absent(cfg: &Cfg, record: &Value) -> bool {
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let slot_type = record
        .get("slot_type")
        .and_then(Value::as_str)
        .unwrap_or("agent");
    let recorded = record
        .get("validate_root")
        .and_then(Value::as_str)
        .map(std::path::PathBuf::from);
    let Ok(slot_dir) =
        crate::active_state::record_slot_directory(cfg, slot, slot_type, recorded.as_deref())
    else {
        return false;
    };
    let mut all = vec![slot_dir];
    if let Some(checkouts) = record.get("checkouts").and_then(Value::as_array) {
        for checkout in checkouts {
            if let Some(path) = checkout.get("path").and_then(Value::as_str) {
                if Path::new(path).is_absolute() {
                    return false;
                }
                all.push(cfg.root.join(path));
            }
        }
    }
    all.iter().all(|path| path.symlink_metadata().is_err())
}

/// Release the named slot's hold, printing the outcome.
pub(crate) fn unhold_slot(
    root: Option<&Path>,
    machine_override: Option<&str>,
    slot: &str,
) -> Result<Value> {
    require_fixture()?;
    let (cfg, selected): (Cfg, String) = load_cfg(root, machine_override)?;
    validate_name(&selected, "machine")?;
    validate_name(slot, "slot")?;
    // Queues without the configuration locks (#2000): releasing a hold writes
    // only a hold-released event from the re-judged record.
    let _locks = acquire_mutation_locks(root, machine_override, &cfg, &selected)?;
    refuse_partial_state(&cfg.control)?;
    let journals = parse_journals(root)?;
    if let Some(names) = journals.get("journals").and_then(Value::as_array) {
        for name in names.iter().filter_map(Value::as_str) {
            if let Some(message) =
                crate::journals_state::journal_blocker_message_scoped(&cfg.control, name, slot)
            {
                return Err(message);
            }
        }
    }
    validate_global(root, &cfg)?;
    let active = active_document(root, &cfg, &selected)?;
    let record = active
        .get("slots")
        .and_then(Value::as_array)
        .and_then(|slots| {
            slots
                .iter()
                .find(|item| item.get("slot").and_then(Value::as_str) == Some(slot))
        })
        .cloned();
    let mut storage_absent_note = false;
    if let Err(error) = refuse_target_storage(root, slot) {
        match &record {
            Some(record) if storage_absent(&cfg, record) => {
                eprintln!(
                    "NOTE: slot {slot} storage is absent ({error}); releasing its hold changes nothing on disk, and recover-absent-agent-rows still proves everything else before retiring the row"
                );
                storage_absent_note = true;
            }
            _ => return Err(error),
        }
    }
    if !storage_absent_note {
        report_dead_findings(root, slot)?;
    }
    let record =
        record.ok_or_else(|| format!("slot '{slot}' is not active on machine {selected}"))?;
    let generation = record.get("generation").cloned().unwrap_or(json!(0));
    let existing = current_hold(root, &cfg, &selected, slot)?;
    if existing.is_null() {
        return Err(format!("slot {slot} is not held"));
    }
    ensure_event_log(root, &cfg, &selected)?;
    append_event(
        &cfg,
        &selected,
        "slot-hold-released",
        json!({"slot": slot, "generation": generation}),
    )?;
    let path = cfg.control.join(format!(
        "HOLD.{}.{}.{}.json",
        selected.chars().count(),
        selected,
        slot
    ));
    remove_control_file(&path)?;
    Ok(json!({
        "machine": selected,
        "slot": slot,
        "released": true,
        "storage_absent_note": storage_absent_note,
    }))
}
