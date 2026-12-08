//! Writer: refresh one slot's heartbeat for its exact owner.
//!
//! Reproduces the existing `heartbeat` mutation: caller-process
//! capture and ancestry proof, owner authorization, the seal and
//! cleanup-journal disjointness guards, the owner-release refusal,
//! and the `active-state-recorded` event plus ACTIVE shard rewrite
//! at the next revision. Fixture registries only until the edition
//! cutover (see `ensure_states::require_fixture`).

use std::path::Path;

use serde_json::{json, Value};

use crate::active_state::{load_cfg, Cfg};
use crate::canonical::canonical_sha256;
use crate::config_validate::validate_name;
use crate::ensure_states::{
    append_event, atomic_write_json, ensure_event_log, refuse_partial_state_allow_seals,
    require_fixture, utc_now,
};
use crate::global_state::{event_log_status, load_event_chain, EventLogStatus};
use crate::hold_write::{
    active_document, refuse_target_storage_except_nested_tolerant, validate_global_tolerating,
};
use crate::journals_state::parse_journals;
use crate::status_state::{process_state, read_process_identity, Identity};

type Result<T> = std::result::Result<T, String>;

fn parent_pid(pid: i64) -> Option<i64> {
    let raw = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    let text = String::from_utf8_lossy(&raw);
    let closing = text.rfind(") ")?;
    let fields: Vec<&str> = text[closing + 2..].split_whitespace().collect();
    fields.get(1).and_then(|value| value.parse().ok())
}

pub(crate) fn assert_caller(identity: &Identity, label: &str) -> Result<()> {
    if label == "owner" {
        if let Some(proof) = crate::relay::current_proof() {
            if *identity == proof.owner {
                return crate::relay::assert_holder_current(&proof);
            }
        }
    }
    let mut current: Option<i64> = Some(std::process::id() as i64);
    let mut seen: Vec<i64> = Vec::new();
    for _ in 0..256 {
        let Some(pid) = current else { break };
        if seen.contains(&pid) {
            break;
        }
        seen.push(pid);
        if let Ok(candidate) = read_process_identity(pid) {
            if candidate == *identity {
                return Ok(());
            }
        }
        current = parent_pid(pid);
    }
    Err(format!(
        "{label} PID {} is not in the invoking process ancestry",
        identity.pid
    ))
}

pub(crate) fn identity_value(identity: &Identity) -> Value {
    crate::status_state::identity_to_value(identity)
}

fn record_identity(record: &Value, key: &str) -> Option<Identity> {
    let value = record.get(key)?;
    if value.is_null() {
        return None;
    }
    Some(Identity {
        pid: value.get("pid")?.as_i64()?,
        start_ticks: value.get("start_ticks")?.as_i64()?,
        boot_id: value.get("boot_id")?.as_str()?.to_string(),
        host_id: value.get("host_id")?.as_str()?.to_string(),
        cgroup_path: value.get("cgroup_path")?.as_str()?.to_string(),
        namespace_pid: crate::status_state::optional_namespace_pid(value),
        pidns_inode: crate::status_state::optional_pidns_inode(value),
    })
}

pub(crate) fn seal_paths(cfg: &Cfg) -> Vec<std::path::PathBuf> {
    let mut seals: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&cfg.control) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("VALIDATE-BATCH-SEAL.") && name.ends_with(".journal") {
                seals.push(entry.path());
            }
        }
    }
    seals.sort();
    seals
}

pub(crate) fn refuse_seal_overlap(cfg: &Cfg, record: &Value) -> Result<()> {
    refuse_seal_overlap_action(cfg, record, "heartbeat")
}

pub(crate) fn refuse_seal_overlap_action(cfg: &Cfg, record: &Value, action: &str) -> Result<()> {
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let slot_type = record
        .get("slot_type")
        .and_then(Value::as_str)
        .unwrap_or("agent");
    let requested = crate::active_state::slot_directory(cfg, slot, slot_type)?;
    for path in seal_paths(cfg) {
        let text = std::fs::read_to_string(&path).map_err(|error| {
            format!(
                "cannot read validation-batch seal journal {}: {error}",
                path.display()
            )
        })?;
        let value: Value = serde_json::from_str(&text).map_err(|error| {
            format!(
                "validation-batch seal journal {} is invalid: {error}",
                path.display()
            )
        })?;
        let machine = value
            .get("machine")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let expected = cfg
            .control
            .join(format!("VALIDATE-BATCH-SEAL.{machine}.journal"));
        if path != expected {
            return Err(
                "validation-batch seal journal filename does not match its machine".to_string(),
            );
        }
        let targets = value
            .get("targets")
            .and_then(Value::as_array)
            .ok_or_else(|| "validation-batch seal journal.targets is not a list".to_string())?;
        for target in targets {
            let sealed = target
                .get("slot")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let generation = target
                .get("generation")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let target_path = target
                .get("path")
                .and_then(Value::as_str)
                .map(|raw| cfg.root.join(raw));
            let overlaps = sealed == slot
                || target_path
                    .as_ref()
                    .map(|target| requested.starts_with(target) || target.starts_with(&requested))
                    .unwrap_or(false);
            if overlaps {
                return Err(format!(
                    "{action} target '{slot}' overlaps validation cleanup seal {} target '{sealed}' generation {generation}",
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default()
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn release_in_effect(
    cfg: &Cfg,
    record: &Value,
    events: &[Value],
) -> Result<Option<Value>> {
    if record.get("slot_type").and_then(Value::as_str) != Some("agent") {
        return Ok(None);
    }
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let generation = record
        .get("generation")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let mut release: Option<Value> = None;
    for event in events {
        if event.get("kind").and_then(Value::as_str) != Some("owner-released") {
            continue;
        }
        let payload = event.get("payload").cloned().unwrap_or(Value::Null);
        if payload.get("slot").and_then(Value::as_str) != Some(slot)
            || payload.get("generation").and_then(Value::as_i64) != Some(generation)
        {
            continue;
        }
        let handoff = payload.get("handoff").cloned().unwrap_or(Value::Null);
        let mut handoff_keys: Vec<&str> = handoff
            .as_object()
            .map(|object| object.keys().map(String::as_str).collect())
            .unwrap_or_default();
        handoff_keys.sort();
        let sha = handoff
            .get("sha256")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if handoff_keys != ["intent_sequence", "path", "sha256", "source"]
            || sha.len() != 64
            || !sha.chars().all(|ch| ch.is_ascii_hexdigit())
            || handoff.get("source").and_then(Value::as_str) != Some("write-handoff")
        {
            return Err("owner-released event handoff is invalid".to_string());
        }
        let canonical = crate::handoff_state::sidecar_path(
            &cfg.control,
            record
                .get("machine")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            slot,
            generation,
        );
        if handoff.get("path").and_then(Value::as_str) != Some(canonical.to_string_lossy().as_ref())
        {
            return Ok(None);
        }
        let mut keys: Vec<&str> = payload
            .as_object()
            .map(|object| object.keys().map(String::as_str).collect())
            .unwrap_or_default();
        keys.sort();
        if keys
            != [
                "agent",
                "generation",
                "handoff",
                "heartbeat_at",
                "owner",
                "slot",
            ]
        {
            return Err("owner-released event payload has the wrong keys".to_string());
        }
        release = Some(event.clone());
    }
    let Some(event) = release else {
        return Ok(None);
    };
    let payload = event.get("payload").cloned().unwrap_or(Value::Null);
    // Void rules: agent, owner, or heartbeat changed; handoff
    // publication superseded or incomplete; sidecar missing/changed.
    if payload.get("agent").and_then(Value::as_str) != record.get("agent").and_then(Value::as_str) {
        return Ok(None);
    }
    let owner = record_identity(record, "owner");
    let released_owner = payload.get("owner").cloned().unwrap_or(Value::Null);
    if !owner.is_some_and(|identity| {
        crate::status_state::identity_matches_value(&identity, &released_owner)
    }) {
        return Ok(None);
    }
    if payload.get("heartbeat_at").and_then(Value::as_str)
        != record.get("heartbeat_at").and_then(Value::as_str)
    {
        return Ok(None);
    }
    let handoff = payload.get("handoff").cloned().unwrap_or(Value::Null);
    let intent_sequence = handoff
        .get("intent_sequence")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let mut intents: Vec<i64> = Vec::new();
    let mut completed: Vec<i64> = Vec::new();
    let mut latest_artifact = Value::Null;
    for event in events {
        let payload = event.get("payload").cloned().unwrap_or(Value::Null);
        if payload.get("slot").and_then(Value::as_str) != Some(slot)
            || payload.get("generation").and_then(Value::as_i64) != Some(generation)
        {
            continue;
        }
        match event.get("kind").and_then(Value::as_str) {
            Some("handoff-write-intended") => {
                if let Some(sequence) = event.get("sequence").and_then(Value::as_i64) {
                    intents.push(sequence);
                    if sequence >= intents.iter().max().copied().unwrap_or(0) {
                        latest_artifact = payload.get("artifact").cloned().unwrap_or(Value::Null);
                    }
                }
            }
            Some("handoff-write-completed") => {
                if let Some(sequence) = payload.get("intent_sequence").and_then(Value::as_i64) {
                    completed.push(sequence);
                }
            }
            _ => {}
        }
    }
    let latest = intents.iter().max().copied();
    if latest != Some(intent_sequence) || !completed.contains(&intent_sequence) {
        return Ok(None);
    }
    let handoff_path = handoff
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let sidecar_path = if Path::new(handoff_path).is_absolute() {
        std::path::PathBuf::from(handoff_path)
    } else {
        cfg.root.join(handoff_path)
    };
    let Ok(sidecar_text) = std::fs::read_to_string(&sidecar_path) else {
        return Ok(None);
    };
    let Ok(sidecar) = serde_json::from_str::<Value>(&sidecar_text) else {
        return Ok(None);
    };
    if sidecar.get("sha256") != handoff.get("sha256")
        || sidecar.get("source").and_then(Value::as_str) != Some("write-handoff")
        || sidecar != latest_artifact
    {
        return Ok(None);
    }
    Ok(Some(event))
}

/// Resolve the source repositories this heartbeat's own row names
/// (#2396), mirroring the Python edition's `_assert_own_record_paths`:
/// other rows' repositories are never resolved by a heartbeat (its
/// storage census runs tolerant), but a missing repository of its own
/// row refuses, naming the row.
fn refuse_own_repositories(cfg: &Cfg, record: &Value, slot: &str) -> Result<()> {
    let checkouts = record
        .get("checkouts")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    for checkout in checkouts {
        if checkout.get("vcs").and_then(Value::as_str) == Some("eden") {
            // Eden backing repositories live outside the project by
            // design (#1204); the Eden checks judge them.
            continue;
        }
        let raw = checkout
            .get("repository")
            .and_then(Value::as_str)
            .unwrap_or_default();
        crate::finish_write::stored_repository_path(cfg, raw)
            .map_err(|error| format!("slot {slot}: {error}"))?;
    }
    Ok(())
}

/// A slot record's heartbeat TTL in seconds (600 when it names none).
fn record_ttl_seconds(record: &Value) -> f64 {
    record
        .get("heartbeat_ttl_seconds")
        .and_then(Value::as_i64)
        .unwrap_or(600) as f64
}

/// The heartbeat's lock wait, as the Python edition bounds it (#1808-C):
/// an explicit WRKSLOTS_WAIT_LOCK wins, otherwise the shorter of 10 s and
/// a third of the record's TTL.
fn heartbeat_lock_wait(ttl_seconds: f64) -> std::time::Duration {
    if std::env::var_os("WRKSLOTS_WAIT_LOCK").is_some() {
        crate::ensure_states::lock_wait()
    } else {
        std::time::Duration::from_secs_f64((ttl_seconds / 3.0).clamp(1.0, 10.0))
    }
}

/// This registry's outstanding recover-absent-validate-rows batch:
/// its item slots and its journal file name with the item count.
/// Mirrors the Python edition's `_outstanding_absent_validate_batch`
/// for the heartbeat's beside-batch tolerance (#2570).
fn absent_validate_batch(
    cfg: &Cfg,
) -> (
    std::collections::HashMap<String, i64>,
    Option<(String, usize)>,
) {
    let mut slots = std::collections::HashMap::new();
    let mut journal: Option<(String, usize)> = None;
    let Ok(entries) = std::fs::read_dir(&cfg.control) else {
        return (slots, journal);
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("ACTIVE.") || !name.ends_with(".journal") {
            continue;
        }
        let Ok(contents) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(raw) = serde_json::from_str::<Value>(&contents) else {
            continue;
        };
        let Some(raw) = raw.as_object() else {
            continue;
        };
        if raw.get("kind").and_then(Value::as_str) != Some("recover-absent-validate-rows") {
            continue;
        }
        // Only a well-formed batch of this machine is tolerated
        // (#2570 review, mirroring `_absent_validate_batch_items`):
        // anything malformed leaves the strict refusal in place.
        if raw.get("machine").and_then(Value::as_str) != Some(cfg.machine.as_str()) {
            continue;
        }
        let Some(items) = raw.get("items").and_then(Value::as_array) else {
            continue;
        };
        let mut batch: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
        let mut well_formed = !items.is_empty();
        for item in items {
            let input = item.get("input");
            let slot = input
                .and_then(|input| input.get("slot"))
                .and_then(Value::as_str);
            let generation = input
                .and_then(|input| input.get("generation"))
                .and_then(Value::as_i64);
            let valid = slot.is_some_and(|slot| validate_name(slot, "slot").is_ok())
                && input
                    .and_then(|input| input.get("machine"))
                    .and_then(Value::as_str)
                    == Some(cfg.machine.as_str())
                && generation.is_some_and(|generation| generation >= 1)
                && item.get("record").is_some_and(Value::is_object)
                && item.get("archive_entry").is_some_and(Value::is_object);
            if !valid {
                well_formed = false;
                break;
            }
            batch.insert(slot.unwrap().to_string(), generation.unwrap());
        }
        if well_formed {
            journal = Some((name, batch.len()));
            slots.extend(batch);
        }
    }
    (slots, journal)
}

/// Refresh the named slot's heartbeat, printing the outcome.
pub(crate) fn heartbeat(
    root: Option<&Path>,
    machine_override: Option<&str>,
    slot: &str,
    agent: &str,
    owner_pid: i64,
    expected_generation: i64,
) -> Result<Value> {
    require_fixture()?;
    let (cfg, selected) = load_cfg(root, machine_override)?;
    validate_name(&selected, "machine")?;
    validate_name(slot, "slot")?;
    validate_name(agent, "agent")?;
    let supplied = read_process_identity(owner_pid)?;
    assert_caller(&supplied, "owner")?;
    // A failed create has no ACTIVE row to keep alive (#2457): its own
    // heartbeat refuses by name with the cleanup command.
    if let Ok(journals) = parse_journals(root) {
        if let Some(names) = journals.get("journals").and_then(Value::as_array) {
            for name in names.iter().filter_map(Value::as_str) {
                let path = cfg.control.join(name);
                let Ok(contents) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(raw) = serde_json::from_str::<Value>(&contents) else {
                    continue;
                };
                let Some(raw) = raw.as_object() else {
                    continue;
                };
                if crate::journals_state::verified_failed_create_slot(raw, name).as_deref()
                    == Some(slot)
                {
                    return Err(format!(
                        "slot '{slot}' is a failed create (its \
                         post-provision hook failed); clean it up with '{}'",
                        crate::journals_state::failed_create_cleanup_command(slot)
                    ));
                }
            }
        }
    }
    // Lock-free prepare (#1808-A, following the Python edition): the
    // partial-state refusal first (keeping its old precedence), then the
    // fleet validation, the storage scan and the event-log load, holding
    // no lock. Under the locks below only the touched record is
    // re-checked and written. This edition has no registry-identity
    // compare yet, so a change that lands between prepare and the locks
    // is caught by the under-lock record re-check (generation, agent,
    // owner), never trusted.
    //
    // A partial update found without the locks is judged under them
    // (#2352): every writer of those temporary files holds the exclusive
    // registry locks while the file exists, so a file seen lock-free may
    // be a live peer's write between its fsync and its rename. Still there
    // under the locks, no live writer can hold it and the refusal stands;
    // gone, the peer finished and this prepare goes on. The check under
    // the commit's locks judges any later file the same way.
    if refuse_partial_state_allow_seals(&cfg.control).is_err() {
        let ttl_seconds = active_document(root, &cfg, &selected)
            .ok()
            .and_then(|active| {
                active
                    .get("slots")
                    .and_then(Value::as_array)
                    .and_then(|slots| {
                        slots
                            .iter()
                            .find(|item| item.get("slot").and_then(Value::as_str) == Some(slot))
                            .map(record_ttl_seconds)
                    })
            })
            .unwrap_or(600.0);
        let _locks = crate::hold_write::acquire_mutation_locks_with_wait_releasing_config(
            root,
            machine_override,
            &cfg,
            &selected,
            heartbeat_lock_wait(ttl_seconds),
        )?;
        refuse_partial_state_allow_seals(&cfg.control)?;
    }
    // Only the caller's row is judged (#2570): the exact overlap of
    // an outstanding absent-validation batch is tolerated, as the
    // Python edition's shared beside-batch helper tolerates it, and
    // this slot belonging to that batch still refuses by name.
    let (batch_slots, batch_journal) = absent_validate_batch(&cfg);
    if batch_slots.contains_key(slot) {
        return Err(format!(
            "slot '{slot}' belongs to the interrupted absent-validation-row batch; \
             replay it with 'wrkslots recover' first"
        ));
    }
    if let Some((name, count)) = &batch_journal {
        eprintln!(
            "wrkslots: proceeding beside the interrupted absent-validation-row batch in \
             {}: its {count} row(s) stay active and archived until it is replayed; \
             'wrkslots recover' will finish it",
            cfg.control.join(name).display()
        );
    }
    validate_global_tolerating(root, &cfg, &batch_slots)?;
    let prepared_active = active_document(root, &cfg, &selected)?;
    let record = prepared_active
        .get("slots")
        .and_then(Value::as_array)
        .and_then(|slots| {
            slots
                .iter()
                .find(|item| item.get("slot").and_then(Value::as_str) == Some(slot))
        })
        .cloned()
        .ok_or_else(|| format!("slot '{slot}' is not active on machine {selected}"))?;
    refuse_own_repositories(&cfg, &record, slot)?;
    let generation = record
        .get("generation")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if generation != expected_generation {
        return Err(format!(
            "stale generation for slot {slot}: expected {expected_generation}, current {generation}"
        ));
    }
    let record_agent = record
        .get("agent")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if record_agent != agent {
        return Err(format!(
            "ownership mismatch for slot {slot}: expected {record_agent}, got {agent}"
        ));
    }
    let owner = record_identity(&record, "owner")
        .ok_or_else(|| format!("slot {slot} has no bound owner process; adopt it first"))?;
    if supplied != owner {
        let (state, detail) = process_state(Some(&owner));
        return Err(format!(
            "owner process generation mismatch for slot {slot}; recorded owner is {state}: {detail}"
        ));
    }
    assert_caller(&supplied, "owner")?;
    refuse_seal_overlap(&cfg, &record)?;
    let directory = cfg.control.join(format!("EVENTS.{selected}"));
    let sealed = matches!(event_log_status(&directory), EventLogStatus::Derived)
        && std::fs::read_dir(&cfg.control)
            .map(|entries| {
                entries.flatten().any(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("VALIDATE-BATCH-SEAL.")
                })
            })
            .unwrap_or(false);
    if !sealed {
        let journals = parse_journals(root)?;
        if let Some(names) = journals.get("journals").and_then(Value::as_array) {
            for name in names.iter().filter_map(Value::as_str) {
                if let Some(message) = crate::journals_state::journal_blocker_message_heartbeat(
                    &cfg.control,
                    name,
                    slot,
                ) {
                    return Err(message);
                }
            }
        }
    }
    // #1492: a nested worktree Git registers inside this slot is a
    // warning, not a refusal — heartbeat still records. Scope is
    // strictly heartbeat; remove/retire/write-handoff keep their own
    // nested handling (see #1400).
    let _nested_warnings = refuse_target_storage_except_nested_tolerant(root, slot)?;
    crate::hold_write::report_dead_findings_tolerant(root, slot)?;
    for detail in &_nested_warnings {
        // Only a PRESENT nested worktree is tolerated; a deleted path is
        // stale bookkeeping and still refuses (Python parity).
        if let Some(start) = detail.find(" registers ") {
            let rest = &detail[start + " registers ".len()..];
            if let Some(end) = rest.find(" inside") {
                let registered = &rest[..end];
                if !Path::new(registered).exists() {
                    return Err(detail.clone());
                }
            }
        }
        eprintln!(
            "WARNING: slot {slot} has a nested worktree Git registers without a checkout row: {detail}. state: heartbeat recorded anyway; the nested worktree is retained and not inspected"
        );
    }
    if let EventLogStatus::Derived = event_log_status(&directory) {
        let events = load_event_chain(&directory, &selected)?;
        if let Some(event) = release_in_effect(&cfg, &record, &events)? {
            let recorded_at = event
                .get("recorded_at")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let sequence = event.get("sequence").cloned().unwrap_or(json!(0));
            return Err(format!(
                "slot {slot} generation {generation} was released by its owner at {recorded_at} (event {sequence}), which stopped this generation's heartbeat. state: REFUSED -- the heartbeat was not renewed and the slot stays released for removal. remedy: stop using this slot and leave it; if more work is needed, create a new slot with 'wrkslots create'"
            ));
        }
    }
    // Commit (#1808-A): take the locks, refuse partial state, and re-check
    // only the touched record before the one write. The wait is bounded
    // like the Python edition's heartbeat: an explicit WRKSLOTS_WAIT_LOCK
    // wins, otherwise the shorter of 10 s and a third of the record's TTL.
    let heartbeat_wait = heartbeat_lock_wait(record_ttl_seconds(&record));
    // Queue for the registry locks without the configuration locks,
    // as the Python edition's heartbeat does (#2000).
    let _locks = crate::hold_write::acquire_mutation_locks_with_wait_releasing_config(
        root,
        machine_override,
        &cfg,
        &selected,
        heartbeat_wait,
    )?;
    refuse_partial_state_allow_seals(&cfg.control)?;
    // The seal picture may have changed since prepare; judge it fresh.
    let sealed = matches!(event_log_status(&directory), EventLogStatus::Derived)
        && std::fs::read_dir(&cfg.control)
            .map(|entries| {
                entries.flatten().any(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("VALIDATE-BATCH-SEAL.")
                })
            })
            .unwrap_or(false);
    let active = active_document(root, &cfg, &selected)?;
    let record = active
        .get("slots")
        .and_then(Value::as_array)
        .and_then(|slots| {
            slots
                .iter()
                .find(|item| item.get("slot").and_then(Value::as_str) == Some(slot))
        })
        .cloned()
        .ok_or_else(|| format!("slot '{slot}' is not active on machine {selected}"))?;
    let generation = record
        .get("generation")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if generation != expected_generation {
        return Err(format!(
            "stale generation for slot {slot}: expected {expected_generation}, current {generation}"
        ));
    }
    let record_agent = record
        .get("agent")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if record_agent != agent {
        return Err(format!(
            "ownership mismatch for slot {slot}: expected {record_agent}, got {agent}"
        ));
    }
    let owner_now = record_identity(&record, "owner")
        .ok_or_else(|| format!("slot {slot} has no bound owner process; adopt it first"))?;
    if supplied != owner_now {
        let (state, detail) = process_state(Some(&owner_now));
        return Err(format!(
            "owner process generation mismatch for slot {slot}; recorded owner is {state}: {detail}"
        ));
    }
    // Re-judge every refusal condition that can change in the window
    // between the lock-free prepare and these locks (#1808-A review): a
    // release, seal or journal that landed meanwhile must still refuse,
    // exactly as the pre-split code running wholly under the locks did.
    refuse_seal_overlap(&cfg, &record)?;
    if !sealed {
        let journals = parse_journals(root)?;
        if let Some(names) = journals.get("journals").and_then(Value::as_array) {
            for name in names.iter().filter_map(Value::as_str) {
                if let Some(message) = crate::journals_state::journal_blocker_message_heartbeat(
                    &cfg.control,
                    name,
                    slot,
                ) {
                    return Err(message);
                }
            }
        }
    }
    if let EventLogStatus::Derived = event_log_status(&directory) {
        let events = load_event_chain(&directory, &selected)?;
        if let Some(event) = release_in_effect(&cfg, &record, &events)? {
            let recorded_at = event
                .get("recorded_at")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let sequence = event.get("sequence").cloned().unwrap_or(json!(0));
            return Err(format!(
                "slot {slot} generation {generation} was released by its owner at {recorded_at} (event {sequence}), which stopped this generation's heartbeat. state: REFUSED -- the heartbeat was not renewed and the slot stays released for removal. remedy: stop using this slot and leave it; if more work is needed, create a new slot with 'wrkslots create'"
            ));
        }
    }
    ensure_event_log(root, &cfg, &selected)?;
    let previous_revision = active.get("revision").and_then(Value::as_i64).unwrap_or(0);
    let mut updated = record.clone();
    let stamp = utc_now();
    if let Some(object) = updated.as_object_mut() {
        object.insert("heartbeat_at".to_string(), json!(stamp));
    }
    let previous_digest = canonical_sha256(&record).map_err(|error| error.to_string())?;
    let mut slots: Vec<Value> = active
        .get("slots")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for item in slots.iter_mut() {
        if item.get("slot").and_then(Value::as_str) == Some(slot) {
            *item = updated.clone();
        }
    }
    append_event(
        &cfg,
        &selected,
        "active-state-recorded",
        json!({
            "action": "ttl-renewed",
            "slot": slot,
            "previous_revision": previous_revision,
            "revision": previous_revision + 1,
            "previous_record_sha256": previous_digest,
            "record": updated,
            "evidence": {"heartbeat_at": stamp},
        }),
    )?;
    let mut document = active.clone();
    if let Some(object) = document.as_object_mut() {
        object.insert("revision".to_string(), json!(previous_revision + 1));
        object.insert("slots".to_string(), json!(slots));
    }
    let active_path = cfg.control.join(format!("ACTIVE.{selected}.json"));
    atomic_write_json(&active_path, &document)?;
    Ok(json!({
        "machine": selected,
        "slot": slot,
        "generation": generation,
        "heartbeat_at": stamp,
    }))
}
