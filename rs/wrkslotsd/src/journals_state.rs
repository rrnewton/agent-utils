//! Outstanding recovery-journal listing parity.
//!
//! Reproduces the existing outstanding-journal enumeration: the
//! ACTIVE/CREATE/FINISH journal files in the control directory, plus
//! the journal paths still pending in each machine's append-only
//! history (an operation-progress event without its matching
//! completion). Event chains are validated as they are folded, so a
//! corrupt log refuses with the event loader's message. Read-only.
//! The listing doesn't validate journal contents (see
//! `parse-journal`); a journal report validates a recycle whole
//! before it carries that recycle's target (#3137).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{json, Value};

use crate::active_state::{as_mapping, as_str, load_cfg, Cfg};
use crate::config_validate::validate_name;
use crate::global_state::{event_log_status, load_event_chain, EventLogStatus};

type Result<T> = std::result::Result<T, String>;

fn journal_path_name(
    control: &Path,
    machine: &str,
    payload: &serde_json::Map<String, Value>,
    journal: Option<&serde_json::Map<String, Value>>,
) -> Result<String> {
    let default = format!("ACTIVE.{machine}.journal");
    let name = match payload.get("journal_path") {
        None | Some(Value::Null) => return Ok(default),
        Some(value) => as_str(value, "append-only operation journal_path")?,
    };
    if name.contains('/') || name == "." || name == ".." {
        return Err("append-only operation journal_path is not a filename".to_string());
    }
    let operation = as_str(
        payload.get("operation").unwrap_or(&Value::Null),
        "append-only operation kind",
    )?;
    let slot = validate_name(
        as_str(
            payload.get("slot").unwrap_or(&Value::Null),
            "append-only operation slot",
        )?,
        "slot",
    )?;
    let slot_part = format!("{}.{}", slot.chars().count(), slot);
    let expected = if operation == "create" && name.starts_with("CREATE.") {
        format!(
            "CREATE.{}.{}.{}.journal",
            machine.chars().count(),
            machine,
            slot_part
        )
    } else if operation == "finish" && name.starts_with("FINISH.") {
        format!(
            "FINISH.{}.{}.{}.journal",
            machine.chars().count(),
            machine,
            slot_part
        )
    } else {
        default.clone()
    };
    let _ = control;
    if name != expected {
        return Err(
            "append-only operation journal_path does not match its operation identity".to_string(),
        );
    }
    if let Some(journal) = journal {
        if journal.get("kind").and_then(Value::as_str) != Some(operation)
            || journal.get("slot").and_then(Value::as_str) != Some(slot.as_str())
            || journal.get("machine").and_then(Value::as_str) != Some(machine)
        {
            return Err(
                "append-only operation event does not match its embedded journal".to_string(),
            );
        }
    }
    Ok(name.to_string())
}

fn pending_journals(control: &Path, machine: &str, events: &[Value]) -> Result<Vec<String>> {
    let mut pending: Vec<(String, Value)> = Vec::new();
    for event in events {
        let payload_value = event.get("payload").cloned().unwrap_or(Value::Null);
        let payload = as_mapping(&payload_value, "append-only event.payload")?;
        let kind = as_str(
            event.get("kind").unwrap_or(&Value::Null),
            "append-only event.kind",
        )?;
        if kind == "operation-progress-recorded" {
            let journal_value = payload.get("journal").cloned().unwrap_or(Value::Null);
            let journal = as_mapping(&journal_value, "append-only operation journal")?;
            let name = journal_path_name(control, machine, payload, Some(journal))?;
            let identity = (
                journal.get("kind").cloned().unwrap_or(Value::Null),
                journal.get("slot").cloned().unwrap_or(Value::Null),
            );
            for (existing_name, existing) in &pending {
                let existing_identity = (
                    existing.get("kind").cloned().unwrap_or(Value::Null),
                    existing.get("slot").cloned().unwrap_or(Value::Null),
                );
                if *existing_name != name && existing_identity == identity {
                    return Err(
                        "append-only history has the same pending operation under multiple journal paths"
                            .to_string(),
                    );
                }
            }
            if let Some(slot) = pending.iter_mut().find(|(n, _)| *n == name) {
                slot.1 = journal_value;
            } else {
                pending.push((name, journal_value));
            }
        } else if kind == "operation-completed" || kind == "operation-quarantined" {
            let name = journal_path_name(control, machine, payload, None)?;
            if let Some(index) = pending.iter().position(|(n, _)| *n == name) {
                let current = &pending[index].1;
                if payload.get("slot") == current.get("slot")
                    && payload.get("operation") == current.get("kind")
                {
                    pending.remove(index);
                } else {
                    return Err(
                        "append-only completion does not match its pending operation".to_string(),
                    );
                }
            }
        }
    }
    Ok(pending.into_iter().map(|(name, _)| name).collect())
}

/// List the outstanding recovery-journal file names for the registry.
pub(crate) fn parse_journals(root: Option<&Path>) -> Result<Value> {
    let (cfg, _selected) = load_cfg(root, None)?;
    let mut names: BTreeSet<String> = BTreeSet::new();
    let mut machines: Vec<String> = Vec::new();
    let entries = std::fs::read_dir(&cfg.control).map_err(|error| {
        format!(
            "cannot list control directory {}: {error}",
            cfg.control.display()
        )
    })?;
    let mut event_dirs: Vec<(String, std::path::PathBuf)> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "cannot list control directory {}: {error}",
                cfg.control.display()
            )
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let journal_file = ["ACTIVE.", "CREATE.", "FINISH."].iter().any(|prefix| {
            name.starts_with(prefix)
                && name.ends_with(".journal")
                && name.len() >= prefix.len() + ".journal".len()
        });
        if journal_file {
            names.insert(name);
        } else if let Some(machine) = name.strip_prefix("EVENTS.") {
            if machine.is_empty() {
                continue;
            }
            let path = entry.path();
            if path
                .symlink_metadata()
                .map(|meta| meta.is_dir())
                .unwrap_or(false)
            {
                validate_name(machine, "machine")?;
                event_dirs.push((machine.to_string(), path));
            }
        }
    }
    event_dirs.sort();
    for (machine, directory) in &event_dirs {
        machines.push(machine.clone());
        match event_log_status(directory) {
            EventLogStatus::Invalid(message) => return Err(message),
            EventLogStatus::Snapshot => {}
            EventLogStatus::Derived => {
                let events = load_event_chain(directory, machine)?;
                for name in pending_journals(&cfg.control, machine, &events)? {
                    names.insert(name);
                }
            }
        }
    }
    Ok(json!({
        "machines": machines,
        "journals": names.iter().collect::<Vec<_>>(),
    }))
}

fn identity_from_value(value: Option<&Value>) -> Option<crate::status_state::Identity> {
    let map = value?.as_object()?;
    Some(crate::status_state::Identity {
        pid: map.get("pid")?.as_i64()?,
        start_ticks: map.get("start_ticks")?.as_i64()?,
        boot_id: map.get("boot_id")?.as_str()?.to_string(),
        host_id: map.get("host_id")?.as_str()?.to_string(),
        cgroup_path: map.get("cgroup_path")?.as_str()?.to_string(),
        namespace_pid: map.get("namespace_pid").and_then(Value::as_i64),
        pidns_inode: map
            .get("pidns_inode")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

pub(crate) fn journal_actor_identities(
    raw: &serde_json::Map<String, Value>,
) -> Vec<crate::status_state::Identity> {
    let mut identities: Vec<crate::status_state::Identity> = Vec::new();
    let mut push = |value: Option<&Value>| {
        if let Some(identity) = identity_from_value(value) {
            if !identities.contains(&identity) {
                identities.push(identity);
            }
        }
    };
    match raw.get("kind").and_then(Value::as_str) {
        Some("create") => {
            push(raw.get("owner"));
            push(raw.get("coordinator_lease"));
        }
        Some("import-existing") => {
            push(raw.get("record").and_then(|record| record.get("owner")));
        }
        _ => {}
    }
    push(raw.get("actor"));
    push(raw.get("owner"));
    push(
        raw.get("authorization")
            .and_then(|authorization| authorization.get("actor")),
    );
    identities
}

pub(crate) fn journal_since(raw: &serde_json::Map<String, Value>, path: &Path) -> Option<String> {
    for field in ["finished_at", "created_at", "recorded_at"] {
        if let Some(value) = raw.get(field).and_then(Value::as_str) {
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let seconds = modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs() as i64;
    Some(format_unix_utc(seconds))
}

fn format_unix_utc(total_seconds: i64) -> String {
    let days = total_seconds.div_euclid(86_400);
    let seconds = total_seconds.rem_euclid(86_400);
    let (hour, minute, second) = (seconds / 3600, (seconds % 3600) / 60, seconds % 60);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let shifted = days_since_epoch + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_prime + 2) / 5 + 1) as u32;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    } as u32;
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}

/// Refusal text for an outstanding journal, by actor liveness (#1367).
///
/// Mirrors the Python `_assert_no_journal` classification: a live actor is
/// busy, a journal with no recorded actor generation is legacy, and every
/// other journal is interrupted.
pub(crate) fn journal_blocker_message(control: &Path, name: &str) -> String {
    let path = control.join(name);
    let interrupted = format!(
        "interrupted mutation recorded in {}; run 'wrkslots recover' first",
        path.display()
    );
    let Ok(contents) = std::fs::read_to_string(&path) else {
        return interrupted;
    };
    let Ok(raw) = serde_json::from_str::<Value>(&contents) else {
        return interrupted;
    };
    let Some(raw) = raw.as_object() else {
        return interrupted;
    };
    let identities = journal_actor_identities(raw);
    if identities.is_empty() {
        return format!(
            "interrupted mutation recorded in {}; unknown actor (legacy journal); \
             if no wrkslots process is running, run 'wrkslots recover' first",
            path.display()
        );
    }
    // A create or import journal records its slot owner and coordinator,
    // not the process writing it; never its busy actor (#1367).
    let actor_is_writer = !matches!(
        raw.get("kind").and_then(Value::as_str),
        Some("create") | Some("import-existing")
    );
    for identity in &identities {
        let (state, _detail) = crate::status_state::process_state(Some(identity));
        if actor_is_writer && state == "live" {
            let kind = raw
                .get("kind")
                .and_then(Value::as_str)
                .map(|value| format!("'{value}'"))
                .unwrap_or_else(|| "None".to_string());
            return match journal_since(raw, &path) {
                Some(since) => format!(
                    "busy: live {kind} mutation {name} by pid {} since {since}; retry",
                    identity.pid
                ),
                None => format!(
                    "busy: live {kind} mutation {name} by pid {}; retry",
                    identity.pid
                ),
            };
        }
    }
    interrupted
}

/// Block until the control directory changes or the timeout passes
/// (#1755), mirroring `_wait_for_control_change`: inotify, never a
/// sleep poll. Where inotify is unavailable the wait degrades to a
/// single bounded sleep of the remaining budget.
pub(crate) fn wait_for_control_change(control: &Path, timeout: std::time::Duration) {
    use rustix::event::{poll, PollFd, PollFlags};
    use rustix::fs::inotify::{add_watch, init, CreateFlags, WatchFlags};
    if timeout.is_zero() {
        return;
    }
    let fallback = |timeout: std::time::Duration| std::thread::sleep(timeout);
    let Ok(fd) = init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC) else {
        fallback(timeout);
        return;
    };
    if add_watch(&fd, control, WatchFlags::ALL_EVENTS).is_err() {
        fallback(timeout);
        return;
    }
    let timespec = rustix::event::Timespec {
        tv_sec: timeout.as_secs() as _,
        tv_nsec: timeout.subsec_nanos() as _,
    };
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    let _ = poll(&mut fds, Some(&timespec));
}

/// The slot a failed create journal provably concerns, or None (#2457).
///
/// Mirrors the Python `_verified_failed_create_slot`: only a create
/// journal recording a finished hook failure whose slot and machine
/// agree with its scoped filename is a named failed create.
pub(crate) fn verified_failed_create_slot(
    raw: &serde_json::Map<String, Value>,
    name: &str,
) -> Option<String> {
    let kind = raw.get("kind").and_then(Value::as_str)?;
    if kind != "create" && kind != "create-eden" {
        return None;
    }
    let status = raw
        .get("hook_failure")
        .and_then(Value::as_object)
        .and_then(|failure| failure.get("status"))
        .and_then(Value::as_str)?;
    if status != "failed" && status != "failed-to-start" {
        return None;
    }
    let slot = raw.get("slot").and_then(Value::as_str)?;
    let machine = raw.get("machine").and_then(Value::as_str)?;
    if slot.is_empty() || machine.is_empty() {
        return None;
    }
    let expected = format!(
        "CREATE.{}.{}.{}.{}.journal",
        machine.len(),
        machine,
        slot.len(),
        slot
    );
    if name != expected {
        return None;
    }
    Some(slot.to_string())
}

pub(crate) fn failed_create_cleanup_command(slot: &str) -> String {
    format!("wrkslots recover --coordinator-pid PID --slot {slot} --abort-create")
}

/// Journal refusal for a slot-scoped mutation, or None when the
/// journal is a failed create of another slot and may be stepped
/// past with a note by the caller (#2457).
pub(crate) fn journal_blocker_message_scoped(
    control: &Path,
    name: &str,
    target_slot: &str,
) -> Option<String> {
    let path = control.join(name);
    if let Ok(contents) = std::fs::read_to_string(&path) {
        if let Ok(raw) = serde_json::from_str::<Value>(&contents) {
            if let Some(raw) = raw.as_object() {
                if let Some(failed) = verified_failed_create_slot(raw, name) {
                    if failed != target_slot {
                        return None;
                    }
                    return Some(format!(
                        "slot '{failed}' is a failed create (its \
                         post-provision hook failed); clean it up with \
                         '{}'",
                        failed_create_cleanup_command(&failed)
                    ));
                }
            }
        }
    }
    Some(journal_blocker_message(control, name))
}

/// The slots a journal is provably scoped to, for the kinds a
/// heartbeat may step past: a finish (its recorded slot), an
/// absent-agent recovery (its slot), and an absent-validation batch
/// (its journal items). None when the scope cannot be proven, so the
/// caller keeps the strict refusal. Mirrors the Python edition's
/// `_journal_scoped_slots` (#2570).
pub(crate) fn journal_scoped_slots(
    raw: &serde_json::Map<String, Value>,
) -> Option<std::collections::HashSet<String>> {
    match raw.get("kind").and_then(Value::as_str) {
        Some("finish") => {
            // Only the verified scope counts (#2570 review): the
            // slot must agree with the embedded record and machine,
            // as the Python edition's `_verified_finish_slot` proves.
            let slot = raw.get("slot").and_then(Value::as_str)?;
            let machine = raw.get("machine").and_then(Value::as_str)?;
            let record = raw.get("record")?;
            if slot.is_empty()
                || record.get("slot").and_then(Value::as_str) != Some(slot)
                || record.get("machine").and_then(Value::as_str) != Some(machine)
            {
                return None;
            }
            Some(std::collections::HashSet::from([slot.to_string()]))
        }
        Some("recover-absent-agent-row") => {
            let slot = raw.get("slot").and_then(Value::as_str)?;
            if slot.is_empty() {
                return None;
            }
            Some(std::collections::HashSet::from([slot.to_string()]))
        }
        Some("recover-absent-validate-rows") => {
            let items = raw.get("items").and_then(Value::as_array)?;
            let mut slots = std::collections::HashSet::new();
            for item in items {
                let slot = item
                    .get("input")
                    .and_then(|input| input.get("slot"))
                    .and_then(Value::as_str)?;
                slots.insert(slot.to_string());
            }
            if slots.is_empty() {
                None
            } else {
                Some(slots)
            }
        }
        _ => None,
    }
}

/// Heartbeat's journal refusal (#2570, closing #1799 for this
/// edition): a journal provably scoped to other slots never blocks a
/// heartbeat, whatever its actor's liveness; it is named on stderr
/// with its finisher. Anything else defers to
/// `journal_blocker_message_scoped`.
pub(crate) fn journal_blocker_message_heartbeat(
    control: &Path,
    name: &str,
    target_slot: &str,
) -> Option<String> {
    let path = control.join(name);
    if let Ok(contents) = std::fs::read_to_string(&path) {
        if let Ok(raw) = serde_json::from_str::<Value>(&contents) {
            if let Some(raw) = raw.as_object() {
                if let Some(scoped) = journal_scoped_slots(raw) {
                    if !scoped.contains(target_slot) {
                        // The absent-validation batch already got its
                        // own announcement from the heartbeat's
                        // beside-batch handling; naming it here too
                        // would print the note three times (#2570
                        // review).
                        if raw.get("kind").and_then(Value::as_str)
                            != Some("recover-absent-validate-rows")
                        {
                            let mut slots: Vec<&String> = scoped.iter().collect();
                            slots.sort();
                            let joined = slots
                                .iter()
                                .map(|slot| slot.as_str())
                                .collect::<Vec<_>>()
                                .join(", ");
                            eprintln!(
                                "wrkslots: proceeding beside the '{}' journal in {name} \
                                 (slot(s) {joined}); 'wrkslots recover' will finish it",
                                raw.get("kind").and_then(Value::as_str).unwrap_or_default()
                            );
                        }
                        return None;
                    }
                }
            }
        }
    }
    journal_blocker_message_scoped(control, name, target_slot)
}

/// The exact command that resumes one interrupted mutation (#1700).
pub(crate) fn recover_command(slot: Option<&str>, kind: Option<&str>) -> String {
    match (slot, kind) {
        (Some(slot), Some("create" | "create-eden" | "finish" | "recycle")) => {
            format!("wrkslots recover --coordinator-pid PID --slot {slot}")
        }
        _ => "wrkslots recover --coordinator-pid PID".to_string(),
    }
}

/// The append-only copy of one journal whose file isn't there, as
/// Python's `_pending_journal_for_path` reads it.
///
/// A writer appends the event before it writes the file, so a crash
/// between the two leaves exactly this shape, and the report should
/// name the operation rather than call it unreadable. Only a missing
/// file pays for the event chains. Anything the fold refuses -- an
/// invalid log, two histories claiming the path -- reports None, the
/// same answer Python's report gives a journal it couldn't read.
fn pending_journal(cfg: &Cfg, path: &Path) -> Option<serde_json::Map<String, Value>> {
    let mut events_by_machine: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for entry in std::fs::read_dir(&cfg.control).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(machine) = name.strip_prefix("EVENTS.").filter(|name| !name.is_empty()) else {
            continue;
        };
        let directory = entry.path();
        if !directory
            .symlink_metadata()
            .map(|meta| meta.is_dir())
            .unwrap_or(false)
        {
            continue;
        }
        match event_log_status(&directory) {
            EventLogStatus::Invalid(_) => return None,
            EventLogStatus::Snapshot => {}
            EventLogStatus::Derived => {
                events_by_machine.insert(
                    machine.to_string(),
                    load_event_chain(&directory, machine).ok()?,
                );
            }
        }
    }
    crate::journal_state::pending_journal_for_path(cfg, &events_by_machine, path).ok()?
}

/// The recycle one journal would finish, or None (#3137), mirroring
/// Python's `_recycle_journal_target` field for field.
///
/// A slot and a kind don't say whose recycle a journal is: somebody
/// else can recycle the same slot for another task while a caller is
/// down, and a row still at the starting generation looks the same
/// either way. Status therefore carries the journaled plan itself --
/// the machine, the old row's agent, generation and task, the new
/// agent, task and purpose, and every checkout's old branch and head
/// beside its new branch, base ref and exact base commit, in the
/// journal's own order -- so a caller can hold the journal to the
/// plan it recorded before it recovers anything. The whole old row
/// stays out: its caches, handoff and containing refs identify
/// nothing a caller planned, and a sidecarred row would make a
/// status read as large as the journal.
///
/// Only a journal that passes the whole shape check recovery trusts
/// (sidecars expanded, filename, schema, cross-checks against the
/// embedded row and any final row included) earns a target. Another
/// kind, an unreadable journal and a recycle that fails that check
/// all report none, so a caller that compares the plan refuses
/// instead of believing fields wrkslots itself wouldn't act on.
/// Provenance against the event copy isn't rechecked here, because
/// recover judges it before it mutates anything.
fn recycle_journal_target(
    cfg: &Cfg,
    name: &str,
    raw: &serde_json::Map<String, Value>,
) -> Option<Value> {
    if raw.get("kind").and_then(Value::as_str) != Some("recycle") {
        return None;
    }
    crate::journal_state::validate_journal_shape(cfg, name, raw).ok()?;
    let record = raw.get("record")?.as_object()?;
    let text = |map: &serde_json::Map<String, Value>, field: &str| {
        map.get(field).and_then(Value::as_str).map(str::to_string)
    };
    let checkouts = raw
        .get("checkouts")?
        .as_array()?
        .iter()
        .map(|item| {
            let item = item.as_object()?;
            Some(json!({
                "name": text(item, "name")?,
                "old_branch": text(item, "old_branch")?,
                "old_head": text(item, "old_head")?,
                "new_branch": text(item, "new_branch")?,
                "base_ref": text(item, "base_ref")?,
                "base_sha": text(item, "base_sha")?,
            }))
        })
        .collect::<Option<Vec<Value>>>()?;
    Some(json!({
        "machine": text(raw, "machine")?,
        "previous": {
            "agent": text(record, "agent")?,
            "generation": record.get("generation")?.as_i64()?,
            "task": text(record, "task")?,
        },
        "new_agent": text(raw, "new_agent")?,
        "task": text(raw, "task")?,
        "purpose": text(raw, "purpose")?,
        "checkouts": checkouts,
    }))
}

/// One outstanding journal as status and doctor report it (#1700).
///
/// Mirrors the Python `_journal_report`: the journal is parsed -- or
/// read from its append-only copy when the file isn't there -- and
/// its recorded actor generation is checked with the start-time
/// identity proof, never by PID existence alone. A journal that
/// cannot be read still reports, with `slot`, `kind` and `alive`
/// null. Every report carries `recycle_target`: the validated plan
/// for a recycle journal, and null for every other journal,
/// unreadable ones included (#3137).
pub(crate) fn journal_reports(cfg: &Cfg, names: &[String]) -> Vec<Value> {
    names
        .iter()
        .map(|name| {
            let path = cfg.control.join(name);
            let _file_age = crate::classify_journals::journal_age_seconds(&path);
            // A symlinked journal is unreadable, as Python's reader
            // has it, rather than a pointer status follows.
            let raw = match path.symlink_metadata() {
                Ok(meta) if meta.file_type().is_symlink() => None,
                Ok(_) => std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                    .and_then(|value| value.as_object().cloned()),
                Err(_) => pending_journal(cfg, &path),
            };
            let Some(raw) = raw else {
                return json!({
                    "journal": name,
                    "slot": null,
                    "kind": null,
                    "schema": null,
                    "actor_pid": null,
                    "alive": null,
                    "state": "interrupted",
                    "age_seconds": null,
                    "recover_command": recover_command(None, None),
                    "recycle_target": null,
                    "reason": "journal cannot be read",
                });
            };
            let slot = raw.get("slot").and_then(Value::as_str);
            let kind = raw.get("kind").and_then(Value::as_str);
            // Age from the record's own start stamp only, as the
            // Python report does: a file mtime would make two readers
            // of the same journal disagree by the time between runs.
            let mut stamped_age: Option<u64> = None;
            for field in ["finished_at", "created_at", "recorded_at"] {
                if let Some(stamp) = raw.get(field).and_then(Value::as_str) {
                    if let Some(started) = parse_journal_timestamp(stamp) {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|elapsed| elapsed.as_secs() as i64)
                            .unwrap_or(started);
                        stamped_age = Some(u64::try_from((now - started).max(0)).unwrap_or(0));
                        break;
                    }
                }
            }
            let age = stamped_age;
            let identities = journal_actor_identities(&raw);
            let actor_pid = identities.first().map(|identity| identity.pid);
            let writer_kind = !matches!(
                kind,
                Some("create") | Some("create-eden") | Some("import-existing")
            );
            let mut alive: Option<bool> = None;
            let mut state = "interrupted";
            let mut reason = "the journal records no actor process generation".to_string();
            if !identities.is_empty() {
                let states: Vec<String> = identities
                    .iter()
                    .map(|identity| crate::status_state::process_state(Some(identity)).0)
                    .collect();
                if writer_kind {
                    if let Some(index) = states.iter().position(|value| value == "live") {
                        state = "in-progress";
                        alive = Some(true);
                        reason = format!("actor PID {} is live", identities[index].pid);
                    }
                }
                if state != "in-progress" {
                    if states.iter().all(|value| value == "dead") {
                        alive = Some(false);
                        reason = format!("actor PID {} is dead", identities[0].pid);
                    } else {
                        reason = "actor liveness is indeterminate".to_string();
                    }
                }
            }
            let live_pid = if state == "in-progress" {
                identities
                    .iter()
                    .find(|identity| crate::status_state::process_state(Some(identity)).0 == "live")
                    .map(|identity| identity.pid)
            } else {
                None
            };
            let failed = verified_failed_create_slot(&raw, name);
            json!({
                "journal": name,
                "slot": slot,
                "kind": kind,
                "schema": raw.get("schema").cloned().unwrap_or(Value::Null),
                "actor_pid": live_pid.or(actor_pid),
                "alive": alive,
                "state": if failed.is_some() { "failed-create" } else { state },
                "age_seconds": age,
                "recover_command": match &failed {
                    Some(slot) => failed_create_cleanup_command(slot),
                    None => recover_command(slot, kind),
                },
                "recycle_target": recycle_journal_target(cfg, name, &raw),
                "reason": match &failed {
                    Some(slot) => format!(
                        "post-provision hook failed; clean it up with '{}'",
                        failed_create_cleanup_command(slot)
                    ),
                    None => reason,
                },
            })
        })
        .collect()
}

/// Human form of one journal report (#1700).
pub(crate) fn format_journal_report(report: &Value) -> String {
    let text = |key: &str| match report.get(key) {
        Some(Value::String(value)) => value.clone(),
        Some(Value::Number(value)) => value.to_string(),
        _ => "None".to_string(),
    };
    let alive = match report.get("alive") {
        Some(Value::Bool(true)) => "true",
        Some(Value::Bool(false)) => "false",
        _ => "unknown",
    };
    let age = match report.get("age_seconds") {
        Some(Value::Number(value)) => format!("{value}s"),
        _ => "unknown".to_string(),
    };
    let label = match report.get("state").and_then(Value::as_str) {
        Some("in-progress") => "IN-PROGRESS",
        Some("failed-create") => "FAILED-CREATE",
        _ => "INTERRUPTED",
    };
    format!(
        "{label} slot={} kind={} schema={} actor_pid={} alive={alive} age={age} recover=\"{}\" journal={}",
        text("slot"),
        text("kind"),
        text("schema"),
        text("actor_pid"),
        text("recover_command"),
        text("journal"),
    )
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let adjusted = if month <= 2 { year - 1 } else { year };
    let era = adjusted.div_euclid(400);
    let year_of_era = adjusted.rem_euclid(400);
    let month_prime = if month > 2 { month - 3 } else { month + 9 } as i64;
    let day_of_year = (153 * month_prime + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Epoch seconds for a `YYYY-MM-DDTHH:MM:SSZ` journal timestamp.
fn parse_journal_timestamp(value: &str) -> Option<i64> {
    let bytes = value.as_bytes();
    if bytes.len() < 20 || bytes[10] != b'T' {
        return None;
    }
    let number =
        |start: usize, len: usize| -> Option<i64> { value.get(start..start + len)?.parse().ok() };
    let days = days_from_civil(number(0, 4)?, number(5, 2)? as u32, number(8, 2)? as u32);
    Some(days * 86_400 + number(11, 2)? * 3600 + number(14, 2)? * 60 + number(17, 2)?)
}

#[cfg(test)]
mod tests {
    use super::{failed_create_cleanup_command, journal_scoped_slots, verified_failed_create_slot};
    use serde_json::json;

    fn failed_raw(status: &str) -> serde_json::Map<String, serde_json::Value> {
        json!({
            "kind": "create",
            "machine": "testhost",
            "slot": "badslot",
            "hook_failure": {"status": status},
        })
        .as_object()
        .unwrap()
        .clone()
    }

    #[test]
    fn failed_create_needs_exact_scoped_name_and_finished_failure() {
        let name = "CREATE.8.testhost.7.badslot.journal";
        assert_eq!(
            verified_failed_create_slot(&failed_raw("failed"), name),
            Some("badslot".to_string())
        );
        assert_eq!(
            verified_failed_create_slot(&failed_raw("failed-to-start"), name),
            Some("badslot".to_string())
        );
        assert_eq!(
            verified_failed_create_slot(&failed_raw("running"), name),
            None
        );
        assert_eq!(
            verified_failed_create_slot(&failed_raw("failed"), "CREATE.8.testhost.7.other.journal"),
            None
        );
        assert_eq!(
            failed_create_cleanup_command("badslot"),
            "wrkslots recover --coordinator-pid PID --slot badslot --abort-create"
        );
    }

    #[test]
    fn scoped_slots_cover_only_the_steppable_kinds() {
        // #2570: a heartbeat steps past journals provably scoped to
        // other slots; unscoped kinds stay strict (None).
        let finish = json!({
            "kind": "finish", "slot": "victim", "machine": "node-a",
            "record": {"slot": "victim", "machine": "node-a"},
        });
        assert_eq!(
            journal_scoped_slots(finish.as_object().unwrap()),
            Some(std::collections::HashSet::from(["victim".to_string()]))
        );
        // A finish whose raw slot disagrees with its record is
        // unscoped and blocks (#2570 review).
        let mismatched = json!({
            "kind": "finish", "slot": "victim", "machine": "node-a",
            "record": {"slot": "caller", "machine": "node-a"},
        });
        assert_eq!(journal_scoped_slots(mismatched.as_object().unwrap()), None);
        let batch = json!({
            "kind": "recover-absent-validate-rows",
            "items": [
                {"input": {"slot": "gone-a"}},
                {"input": {"slot": "gone-b"}},
            ],
        });
        assert_eq!(
            journal_scoped_slots(batch.as_object().unwrap()),
            Some(std::collections::HashSet::from([
                "gone-a".to_string(),
                "gone-b".to_string()
            ]))
        );
        let create = json!({"kind": "create", "slot": "newslot"});
        assert_eq!(journal_scoped_slots(create.as_object().unwrap()), None);
        let empty_batch = json!({"kind": "recover-absent-validate-rows", "items": []});
        assert_eq!(journal_scoped_slots(empty_batch.as_object().unwrap()), None);
    }
}
