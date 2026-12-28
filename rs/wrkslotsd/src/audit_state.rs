//! Reader: audit census (`parse-audit`).
//!
//! Reproduces the Python edition's read-only audit payload for
//! agent rows: per-record verdicts (HELD / DELETABLE / RECOVERABLE /
//! BLOCKED / UNKNOWN) with the oracle's reasons, unregistered
//! on-disk directory rows, interrupted-journal rows, validation-batch
//! seal evidence, stray Git registrations, cache byte accounting,
//! and the disk/gate summary. Validation rows are judged by
//! their run authority, including stable retained run handles.
//! Unregistered agent slots plan their caches from the Git
//! checkouts they contain, and every subject plans under a fair
//! share of the planning work and wall allowances. Resume-state
//! reuse, journal-slot cache planning, and unreadable host
//! evidence stay with the Python edition for now and refuse by
//! name. Read-only.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::active_state::{
    as_int, as_list, as_mapping, as_str, as_u64_int, checkout_from_obj, exact_keys, load_cfg,
    parse_timestamp, slot_directory, Cfg,
};
use crate::canonical::canonical_sha256;
use crate::config_validate::{
    ensure_no_symlink_components, load_config, refuse_symlink, validate_name,
};
use crate::ensure_states::refuse_partial_state_allow_seals;
use crate::finish_write::{
    assert_cache_policy_untracked, assert_record_paths, cache_globs_for, fnmatch_component,
    glob_parts, stored_path, stored_repository_path, verify_existing_worktree,
};
use crate::global_state::{
    discover_machines, event_log_status, load_event_chain_filtered, EventLogStatus,
};
use crate::handoff_state::{
    load_sidecar_artifact, read_regular_file_identity, sidecar_path, strict_json_object,
};
use crate::handoff_write::publication;
use crate::hold_write::{
    active_document_unguarded, current_hold, holds_from_events, validate_global,
};
use crate::journal_state::{journal_forward_compatible, JOURNAL_EXTENSION_KEYS};
use crate::remove_write::{
    assert_slot_unused_snapshot, capture_audit_snapshot, liveness_answer, ProcessSnapshot,
};
use crate::status_state::process_state;

type Result<T> = std::result::Result<T, String>;

use crate::journal_state::{validated_journals, ValidatedJournal};

/// The latest owner release for one generation and why it is void,
/// mirroring `_owner_release_state` / `_owner_release_void_reason`.
pub(crate) fn release_state(
    cfg: &Cfg,
    record: &Value,
    events: &[Value],
) -> Result<(Option<Value>, Option<String>)> {
    if record.get("slot_type").and_then(Value::as_str) != Some("agent") {
        return Ok((None, None));
    }
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let generation = record
        .get("generation")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let mut latest: Option<Value> = None;
    for event in events {
        if event.get("kind").and_then(Value::as_str) != Some("owner-released") {
            continue;
        }
        let payload = event.get("payload").cloned().unwrap_or(Value::Null);
        if payload.get("slot").and_then(Value::as_str) == Some(slot)
            && payload.get("generation").and_then(Value::as_i64) == Some(generation)
        {
            latest = Some(event.clone());
        }
    }
    release_state_with_latest(cfg, record, events, latest.as_ref(), None)
}

/// The latest `owner-released` event of each (slot, generation) in one
/// pass over a machine's chain (#1284): the batch form of the scan
/// `release_state` repeats per row, so an audit folds the log once per
/// machine and hands each row its own latest event.
pub(crate) fn latest_release_events(events: &[Value]) -> BTreeMap<(String, i64), Value> {
    let mut latest: BTreeMap<(String, i64), Value> = BTreeMap::new();
    for event in events {
        if event.get("kind").and_then(Value::as_str) != Some("owner-released") {
            continue;
        }
        let payload = event.get("payload").cloned().unwrap_or(Value::Null);
        let (Some(slot), Some(generation)) = (
            payload.get("slot").and_then(Value::as_str),
            payload.get("generation").and_then(Value::as_i64),
        ) else {
            continue;
        };
        latest.insert((slot.to_string(), generation), event.clone());
    }
    latest
}

/// Event kinds an audit row can still consult after the registry
/// fold, plus the operation kinds journal validation reads (#1794):
/// every other payload is dropped at load, so audit memory follows
/// the retained kinds, not the whole log.
pub(crate) const AUDIT_RETAINED_EVENT_KINDS: &[&str] = &[
    "state-imported",
    "active-state-recorded",
    "slot-held",
    "slot-hold-released",
    "handoff-read",
    "handoff-write-intended",
    "handoff-write-completed",
    "owner-released",
    "operation-progress-recorded",
    "operation-completed",
    "operation-quarantined",
];

/// Every generation's handoff write publication from one pass,
/// mirroring `publication` per record without rescanning per row.
pub(crate) fn handoff_publications(
    events: &[Value],
) -> BTreeMap<(String, i64), (i64, Value, bool)> {
    let mut latest: BTreeMap<(String, i64), (i64, Value)> = BTreeMap::new();
    let mut completed: BTreeMap<(String, i64), Vec<i64>> = BTreeMap::new();
    for event in events {
        let Some(payload) = event.get("payload") else {
            continue;
        };
        let (Some(slot), Some(generation)) = (
            payload.get("slot").and_then(Value::as_str),
            payload.get("generation").and_then(Value::as_i64),
        ) else {
            continue;
        };
        let key = (slot.to_string(), generation);
        match event.get("kind").and_then(Value::as_str) {
            Some("handoff-write-intended") => {
                if let Some(sequence) = event.get("sequence").and_then(Value::as_i64) {
                    let replace = latest
                        .get(&key)
                        .map(|(current, _)| sequence >= *current)
                        .unwrap_or(true);
                    if replace {
                        latest.insert(
                            key,
                            (
                                sequence,
                                payload.get("artifact").cloned().unwrap_or(Value::Null),
                            ),
                        );
                    }
                }
            }
            Some("handoff-write-completed") => {
                if let Some(sequence) = payload.get("intent_sequence").and_then(Value::as_i64) {
                    completed.entry(key).or_default().push(sequence);
                }
            }
            _ => {}
        }
    }
    latest
        .into_iter()
        .map(|(key, (sequence, artifact))| {
            let done = completed
                .get(&key)
                .map(|list| list.contains(&sequence))
                .unwrap_or(false);
            (key, (sequence, artifact, done))
        })
        .collect()
}

/// Every generation's latest handoff-read payload from one pass,
/// mirroring `latest_handoff_read` per record.
pub(crate) fn latest_handoff_reads(events: &[Value]) -> BTreeMap<(String, i64), Value> {
    let mut latest: BTreeMap<(String, i64), Value> = BTreeMap::new();
    for event in events {
        if event.get("kind").and_then(Value::as_str) != Some("handoff-read") {
            continue;
        }
        let Some(payload) = event.get("payload") else {
            continue;
        };
        let (Some(slot), Some(generation)) = (
            payload.get("slot").and_then(Value::as_str),
            payload.get("generation").and_then(Value::as_i64),
        ) else {
            continue;
        };
        latest.insert((slot.to_string(), generation), payload.clone());
    }
    latest
}

/// `release_state` for a row whose latest release event an audit
/// already folded from the machine's chain (#1284).
pub(crate) fn release_state_with_latest(
    cfg: &Cfg,
    record: &Value,
    events: &[Value],
    latest: Option<&Value>,
    precomputed_publication: Option<Option<(i64, Value, bool)>>,
) -> Result<(Option<Value>, Option<String>)> {
    if record.get("slot_type").and_then(Value::as_str) != Some("agent") {
        return Ok((None, None));
    }
    let Some(event) = latest else {
        return Ok((None, None));
    };
    let payload = event.get("payload").cloned().unwrap_or(Value::Null);
    let handoff = payload.get("handoff").cloned().unwrap_or(Value::Null);
    let release = json!({
        "sequence": event.get("sequence").cloned().unwrap_or(Value::Null),
        "recorded_at": event.get("recorded_at").cloned().unwrap_or(Value::Null),
        "heartbeat_at": payload.get("heartbeat_at").cloned().unwrap_or(Value::Null),
        "owner": payload.get("owner").cloned().unwrap_or(Value::Null),
        "agent": payload.get("agent").cloned().unwrap_or(Value::Null),
        "handoff_path": handoff.get("path").cloned().unwrap_or(Value::Null),
        "sha256": handoff.get("sha256").cloned().unwrap_or(Value::Null),
        "intent_sequence": handoff.get("intent_sequence").cloned().unwrap_or(Value::Null),
    });
    let void = release_void_reason(
        cfg,
        record,
        events,
        &payload,
        &handoff,
        precomputed_publication,
    )?;
    Ok((Some(release), void))
}

fn release_void_reason(
    cfg: &Cfg,
    record: &Value,
    events: &[Value],
    payload: &Value,
    handoff: &Value,
    precomputed_publication: Option<Option<(i64, Value, bool)>>,
) -> Result<Option<String>> {
    let record_agent = record
        .get("agent")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let release_agent = payload
        .get("agent")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if release_agent != record_agent {
        return Ok(Some(format!(
            "the slot now belongs to agent {record_agent}, not {release_agent}"
        )));
    }
    if payload.get("owner") != record.get("owner") {
        return Ok(Some(
            "the recorded owner process generation changed after the release".to_string(),
        ));
    }
    let released_heartbeat = payload
        .get("heartbeat_at")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let current_heartbeat = record
        .get("heartbeat_at")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if released_heartbeat != current_heartbeat {
        return Ok(Some(format!(
            "the heartbeat was renewed after the release (released at heartbeat {released_heartbeat}, now {current_heartbeat})"
        )));
    }
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let generation = record
        .get("generation")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let intent_sequence = handoff.get("intent_sequence").and_then(Value::as_i64);
    let published = match precomputed_publication {
        Some(publication) => publication,
        None => publication(events, slot, generation),
    };
    let publication_ok = match &published {
        Some((sequence, _artifact, completed)) => Some(*sequence) == intent_sequence && *completed,
        None => false,
    };
    if !publication_ok {
        return Ok(Some(
            "the handoff publication changed after the release".to_string(),
        ));
    }
    let slot_type = record
        .get("slot_type")
        .and_then(Value::as_str)
        .unwrap_or("agent");
    let machine = record
        .get("machine")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let slot_dir =
        match crate::active_state::record_value_slot_directory(cfg, slot, slot_type, record) {
            Ok(path) => path,
            Err(error) => {
                return Ok(Some(format!(
                    "the released handoff sidecar cannot be read: {error}"
                )));
            }
        };
    let artifact = match load_sidecar_artifact(cfg, machine, slot, &slot_dir, generation) {
        Ok(value) => value,
        Err(error) => {
            return Ok(Some(format!(
                "the released handoff sidecar cannot be read: {error}"
            )));
        }
    };
    let Some(artifact) = artifact else {
        return Ok(Some("the released handoff sidecar is missing".to_string()));
    };
    let expected_path = sidecar_path(&cfg.control, machine, slot, generation);
    let published_artifact = published
        .as_ref()
        .map(|(_sequence, artifact, _done)| artifact);
    if artifact.value.get("source").and_then(Value::as_str) != Some("write-handoff")
        || handoff.get("path").and_then(Value::as_str)
            != Some(expected_path.to_string_lossy().as_ref())
        || artifact.value.get("sha256") != handoff.get("sha256")
        || published_artifact != Some(&artifact.value)
    {
        return Ok(Some(
            "the handoff sidecar no longer matches the released bytes".to_string(),
        ));
    }
    Ok(None)
}

pub(crate) fn release_obj(release: &Value, void_reason: Option<&str>) -> Value {
    let recorded_at = release
        .get("recorded_at")
        .and_then(Value::as_str)
        .unwrap_or_default();
    json!({
        "state": if void_reason.is_none() { "released" } else { "void" },
        "summary": match void_reason {
            None => format!("RELEASED by live owner at {recorded_at}"),
            Some(reason) => format!("release at {recorded_at} no longer applies: {reason}"),
        },
        "event_sequence": release.get("sequence").cloned().unwrap_or(Value::Null),
        "recorded_at": release.get("recorded_at").cloned().unwrap_or(Value::Null),
        "heartbeat_at": release.get("heartbeat_at").cloned().unwrap_or(Value::Null),
        "owner": release.get("owner").cloned().unwrap_or(Value::Null),
        "handoff_sha256": release.get("sha256").cloned().unwrap_or(Value::Null),
        "void_reason": void_reason,
    })
}

/// Latest handoff-read payload for one generation (audit's read gate).
fn latest_handoff_read(events: &[Value], record: &Value) -> Option<Value> {
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let generation = record
        .get("generation")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let mut latest: Option<Value> = None;
    for event in events {
        if event.get("kind").and_then(Value::as_str) != Some("handoff-read") {
            continue;
        }
        let payload = event.get("payload").cloned().unwrap_or(Value::Null);
        if payload.get("slot").and_then(Value::as_str) == Some(slot)
            && payload.get("generation").and_then(Value::as_i64) == Some(generation)
        {
            latest = Some(payload);
        }
    }
    latest
}

/// The oracle's `_assert_handoff_read` as an audit reason producer.
/// A slot proven to stand only as its own empty subvolume
/// (`slot_proven_empty`, #3499) excuses a recorded read whose
/// artifact is gone with the slot's contents, exactly as an
/// absent slot does there; an unread sidecar still blocks.
fn handoff_read_reason(
    cfg: &Cfg,
    record: &Value,
    events: &[Value],
    slot_path: &Path,
    precomputed_read: Option<Option<Value>>,
    slot_proven_empty: bool,
) -> Option<String> {
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let generation = record
        .get("generation")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let machine = record
        .get("machine")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let sidecar = load_sidecar_artifact(cfg, machine, slot, slot_path, generation);
    let latest = match precomputed_read {
        Some(read) => read,
        None => latest_handoff_read(events, record),
    };
    match sidecar {
        Err(error) => Some(error),
        Ok(None) => {
            let legacy = slot_path.join("HANDOFF.md");
            if legacy.exists() || legacy.is_symlink() {
                // Legacy artifacts need the file-identity projection the
                // finish/remove slices still leave to Python for
                // quarantine; audit treats an unread legacy file like
                // the oracle's unread refusal below.
                let read_matches = latest.as_ref().is_some_and(|read| {
                    read.get("source").and_then(Value::as_str) == Some("legacy-slot-file")
                });
                if !read_matches {
                    return Some(format!(
                        "slot {slot} contains an unread HANDOFF.md or handoff sidecar. state: REFUSED -- no checkout was salvaged or removed. remedy: run 'wrkslots read-handoff {slot} --coordinator-authorized --coordinator-pid <current-coordinator-pid>' and read its output, then retry remove"
                    ));
                }
                return None;
            }
            if latest.is_some() && !slot_proven_empty {
                return Some(format!(
                    "slot {slot} handoff artifact disappeared after it was read. state: REFUSED -- no checkout was salvaged or removed. remedy: restore the exact generation-bound sidecar or legacy HANDOFF.md"
                ));
            }
            None
        }
        Ok(Some(artifact)) => {
            let matches = latest.as_ref().is_some_and(|read| {
                read.get("sha256") == artifact.value.get("sha256")
                    && read.get("source") == artifact.value.get("source")
                    && read.get("source_path") == artifact.value.get("source_path")
                    && read.get("source_identity") == artifact.value.get("source_identity")
            });
            if !matches {
                return Some(format!(
                    "slot {slot} contains an unread HANDOFF.md or handoff sidecar. state: REFUSED -- no checkout was salvaged or removed. remedy: run 'wrkslots read-handoff {slot} --coordinator-authorized --coordinator-pid <current-coordinator-pid>' and read its output, then retry remove"
                ));
            }
            None
        }
    }
}

/// One invocation's cache-census request, mirroring the Python
/// audit options.
#[derive(Default)]
pub struct CensusRequest {
    pub state: Option<String>,
    pub work_limit: i64,
    pub wall_seconds: f64,
    /// Total cache-glob planning time across every subject
    /// (`--cache-plan-total-seconds`).
    pub plan_total_seconds: f64,
}

/// One planned cache directory, mirroring the Python
/// `CacheDirectory`: the directory, its checkout, the checkout
/// identity bound at planning, and how a nested `.git` inside it
/// is treated (`validation_complete` judges nested repositories
/// as completed validation removal judges them).
#[derive(Clone)]
struct CacheRoot {
    path: PathBuf,
    checkout_root: PathBuf,
    checkout_dev: u64,
    checkout_ino: u64,
    checkout_mount: i64,
    validation_complete: bool,
}

/// One census subject, keyed as the Python audit keys it:
/// `record:{machine}:{slot}:{generation}` or
/// `unregistered:{slot_type}:{slot}`.
struct CensusSubject {
    key: String,
    caches: Vec<CacheRoot>,
    error: Option<String>,
}

/// A planned cache root for one checkout candidate, binding the
/// checkout identity the census later re-checks.
fn planned_cache_root(
    path: PathBuf,
    checkout_root: &Path,
    validation_complete: bool,
    mounts: &PlanMounts,
) -> CacheRoot {
    use std::os::unix::fs::MetadataExt as _;
    let mounts_vec: Vec<(i64, PathBuf)> = match mounts {
        Ok(list) => list.clone(),
        Err(_) => Vec::new(),
    };
    let (dev, ino) = std::fs::metadata(checkout_root)
        .map(|meta| (meta.dev(), meta.ino()))
        .unwrap_or((0, 0));
    CacheRoot {
        path,
        checkout_root: checkout_root.to_path_buf(),
        checkout_dev: dev,
        checkout_ino: ino,
        checkout_mount: mount_id_of(checkout_root, &mounts_vec).unwrap_or(0),
        validation_complete,
    }
}

#[derive(Clone)]
struct CacheMeasurement {
    bytes: Option<i64>,
    status: &'static str,
    error: Option<String>,
}

impl CacheMeasurement {
    fn complete(bytes: i64) -> Self {
        Self {
            bytes: Some(bytes),
            status: "complete",
            error: None,
        }
    }
    fn partial() -> Self {
        Self {
            bytes: None,
            status: "partial",
            error: None,
        }
    }
    fn error(message: String) -> Self {
        Self {
            bytes: None,
            status: "error",
            error: Some(message),
        }
    }
}

/// The mount table planning judges candidates against, read
/// once per audit: the parsed mount points, or the read failure
/// the oracle reports when it cannot prove a candidate safe.
pub(crate) type PlanMounts = std::result::Result<Vec<(i64, PathBuf)>, String>;

pub(crate) fn read_plan_mounts() -> PlanMounts {
    let text =
        std::fs::read_to_string("/proc/self/mountinfo").map_err(|error| error.to_string())?;
    let mut mounts = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 5 {
            continue;
        }
        let Ok(id) = fields[0].parse::<i64>() else {
            continue;
        };
        mounts.push((id, PathBuf::from(audit_unescape_mount(fields[4]))));
    }
    Ok(mounts)
}

/// Judge one planned candidate exactly as the oracle's
/// `_cache_directories_for_path` judges every glob match: no
/// symlink component, no mount component, and no mount point
/// crossed or contained. Returns the refusal, if any.
fn judge_planned_candidate(
    checkout_path: &Path,
    candidate: &Path,
    mounts: &PlanMounts,
) -> Option<String> {
    let relative = candidate.strip_prefix(checkout_path).ok()?;
    let mut current = checkout_path.to_path_buf();
    for part in relative.components() {
        current.push(part.as_os_str());
        let is_link = current
            .symlink_metadata()
            .map(|meta| meta.file_type().is_symlink())
            .unwrap_or(false);
        if is_link {
            return Some(format!(
                "cache path crosses a symlink: {}",
                current.display()
            ));
        }
    }
    let mounts = match mounts {
        Ok(mounts) => mounts,
        Err(error) => {
            return Some(format!(
                "cannot prove cache path contains no mount points because \
                 /proc/self/mountinfo is unreadable: {error}"
            ));
        }
    };
    let mut current = checkout_path.to_path_buf();
    for part in relative.components() {
        current.push(part.as_os_str());
        if mounts.iter().any(|(_, point)| point == &current) {
            return Some(format!(
                "cache path crosses a mount point: {}",
                current.display()
            ));
        }
    }
    for (_, point) in mounts {
        if point != checkout_path
            && point.starts_with(checkout_path)
            && (candidate.starts_with(point) || point.starts_with(candidate))
        {
            return Some(format!(
                "cache path crosses or contains a mount point: {}",
                point.display()
            ));
        }
    }
    None
}

/// Python's `{value:g}` rendering for the wall allowance:
/// six significant digits, fixed notation from 1e-4 up to (but
/// not including) 1e6, scientific outside, exponent signed and
/// at least two digits.
pub(crate) fn fmt_g(value: f64) -> String {
    if value == 0.0 {
        return "0".to_string();
    }
    if !value.is_finite() {
        return format!("{value}");
    }
    let scientific = format!("{value:.5e}");
    let (mantissa, exponent) = scientific
        .split_once('e')
        .unwrap_or((scientific.as_str(), "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let digits: String = mantissa
        .chars()
        .filter(|character| *character != '.' && *character != '-')
        .collect::<String>()
        .trim_end_matches('0')
        .to_string();
    let digits = if digits.is_empty() {
        "0".to_string()
    } else {
        digits
    };
    let sign = if value < 0.0 { "-" } else { "" };
    if !(-4..6).contains(&exponent) {
        let fraction = if digits.len() > 1 {
            format!(".{}", &digits[1..])
        } else {
            String::new()
        };
        return format!("{sign}{}{fraction}e{exponent:+03}", &digits[..1]);
    }
    if exponent >= 0 {
        let split = (exponent + 1) as usize;
        let mut integer = digits.to_string();
        while integer.len() < split {
            integer.push('0');
        }
        let (integer, fraction) = integer.split_at(split);
        if fraction.is_empty() {
            return format!("{sign}{integer}");
        }
        return format!("{sign}{integer}.{fraction}");
    }
    format!("{sign}0.{}{digits}", "0".repeat((-exponent - 1) as usize))
}

#[cfg(test)]
mod census_budget_tests {
    use super::{process_cpu_seconds, wall_backstop_seconds, CensusBudget};

    fn budget(cpu_elapsed: f64, wall_elapsed: f64) -> CensusBudget {
        CensusBudget {
            cpu_limit: 5.0,
            wall_limit: wall_backstop_seconds(5.0),
            cpu_started: process_cpu_seconds() - cpu_elapsed,
            wall_started: std::time::Instant::now()
                - std::time::Duration::from_secs_f64(wall_elapsed),
        }
    }

    #[test]
    fn wall_beyond_old_budget_under_cpu_budget_does_not_expire() {
        // Wall past the old 5-second wall budget, CPU under: no expiry.
        assert_eq!(budget(2.0, 10.0).expired(), None);
    }

    #[test]
    fn cpu_over_budget_names_cpu_budget() {
        let over = budget(6.0, 1.0);
        assert_eq!(over.expired(), Some("cpu"));
        let text = over.timeout_text("traversal");
        assert!(text.contains("CPU work budget of 5 seconds"), "{text}");
        assert!(text.contains("CPU 6.0 seconds"), "{text}");
    }

    #[test]
    fn wall_past_backstop_names_hang_backstop() {
        let over = budget(1.0, 400.0);
        assert_eq!(over.expired(), Some("wall"));
        let text = over.timeout_text("traversal");
        assert!(
            text.contains("wall-clock hang backstop of 300 seconds"),
            "{text}"
        );
    }
}

#[cfg(test)]
mod fmt_g_tests {
    use super::fmt_g;

    #[test]
    fn renders_like_python_g() {
        assert_eq!(fmt_g(60.0), "60");
        assert_eq!(fmt_g(5.0), "5");
        assert_eq!(fmt_g(2.5), "2.5");
        assert_eq!(fmt_g(100_000.0), "100000");
        assert_eq!(fmt_g(123_456.0), "123456");
        assert_eq!(fmt_g(999_999.9), "1e+06");
        assert_eq!(fmt_g(1_000_000.0), "1e+06");
        assert_eq!(fmt_g(1_234_567.0), "1.23457e+06");
        assert_eq!(fmt_g(0.001), "0.001");
        assert_eq!(fmt_g(0.0001), "0.0001");
        assert_eq!(fmt_g(0.00001), "1e-05");
        assert_eq!(fmt_g(1e-9), "1e-09");
        assert_eq!(fmt_g(0.0), "0");
    }
}

/// One audit subject's cache-glob planning budget, mirroring
/// the oracle's `_CachePlanBudget`: one work unit per directory
/// listing (a fair share of what earlier subjects left), the
/// full wall allowance for this subject alone, and the oracle's
/// two exhaustion spellings.
pub(crate) struct PlanBudget {
    work_limit: i64,
    work_consumed: i64,
    seconds: f64,
    wall_total: f64,
    plan_total: f64,
    spent: f64,
}

impl PlanBudget {
    /// Python passes `budget=None` for recycle: no listing or CPU cap.
    pub(crate) fn unlimited() -> Self {
        Self {
            work_limit: i64::MAX,
            work_consumed: 0,
            seconds: f64::INFINITY,
            wall_total: f64::INFINITY,
            plan_total: f64::INFINITY,
            spent: 0.0,
        }
    }

    fn check(&self, walking: f64) -> Result<()> {
        if self.spent + walking >= self.seconds {
            if self.seconds < self.wall_total && self.plan_total.is_finite() {
                return Err(format!(
                    "cache planning exhausted the audit's total planning CPU allowance of {} \
                     seconds before this subject's CPU work budget of {} seconds; \
                     no cache total can be published within this allowance",
                    fmt_g(self.plan_total),
                    fmt_g(self.wall_total)
                ));
            }
            return Err(format!(
                "cache planning exhausted this subject's CPU work budget of {} \
                 seconds; no cache total can be published within this allowance",
                fmt_g(self.wall_total)
            ));
        }
        if self.work_limit - self.work_consumed <= 0 {
            return Err(format!(
                "cache planning exhausted this subject's share of {} directory \
                 listings; no cache total can be published within this allowance",
                self.work_limit
            ));
        }
        Ok(())
    }

    fn debit(&mut self, walking: f64) -> Result<()> {
        self.check(walking)?;
        self.work_consumed += 1;
        Ok(())
    }
}

/// Expand the globs below one checkout exactly as the oracle's
/// `_expand_cache_globs_walk` does: a per-pattern position walk
/// where `**` matches the directory itself and every descendant
/// reached without following a symlink, a non-final component
/// follows symlinks, and each directory listing is debited.
/// Returns the matches per pattern, in the oracle's order.
pub(crate) fn expand_cache_globs(
    checkout_path: &Path,
    globs: &[String],
    budget: &mut PlanBudget,
) -> Result<Vec<Vec<PathBuf>>> {
    let started = process_cpu_seconds();
    let outcome = expand_cache_globs_walk(checkout_path, globs, budget, started);
    budget.spent += process_cpu_seconds() - started;
    outcome
}

/// One directory awaiting its listing in the glob walk: its
/// path, its reach sequence, and the pattern positions it was
/// reached with.
type WalkPending = (PathBuf, i64, std::collections::BTreeSet<(usize, usize)>);

fn expand_cache_globs_walk(
    checkout_path: &Path,
    globs: &[String],
    budget: &mut PlanBudget,
    started: f64,
) -> Result<Vec<Vec<PathBuf>>> {
    use std::collections::BTreeSet;
    let parts: Vec<Vec<String>> = globs.iter().map(|item| glob_parts(item)).collect();
    fn closure(
        parts: &[Vec<String>],
        positions: &BTreeSet<(usize, usize)>,
    ) -> BTreeSet<(usize, usize)> {
        let mut closed = positions.clone();
        for &(index, mut position) in positions {
            while position < parts[index].len() && parts[index][position] == "**" {
                position += 1;
                closed.insert((index, position));
            }
        }
        closed
    }
    let mut matches: Vec<Vec<((i64, i64), PathBuf)>> = parts.iter().map(|_| Vec::new()).collect();
    let mut reached: i64 = 0;
    let initial: BTreeSet<(usize, usize)> = (0..parts.len()).map(|index| (index, 0)).collect();
    let mut pending: Vec<WalkPending> =
        vec![(checkout_path.to_path_buf(), 0, closure(&parts, &initial))];
    while let Some((directory, sequence, positions)) = pending.pop() {
        for &(index, position) in &positions {
            if position == parts[index].len() {
                matches[index].push(((sequence, -1), directory.clone()));
            }
        }
        if positions
            .iter()
            .all(|&(index, position)| position == parts[index].len())
        {
            continue;
        }
        budget.debit(process_cpu_seconds() - started)?;
        let Ok(listing) = std::fs::read_dir(&directory) else {
            continue;
        };
        let mut entries: Vec<std::fs::DirEntry> = Vec::new();
        for entry in listing {
            match entry {
                Ok(entry) => entries.push(entry),
                Err(error) => {
                    return Err(format!(
                        "cannot expand cache globs in {}: {error}",
                        checkout_path.display()
                    ));
                }
            }
        }
        let mut children: Vec<WalkPending> = Vec::new();
        for (entry_index, entry) in entries.iter().enumerate() {
            let child = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let mut advanced: BTreeSet<(usize, usize)> = BTreeSet::new();
            for &(index, position) in &positions {
                let pattern = &parts[index];
                if position == pattern.len() {
                    continue;
                }
                let part = &pattern[position];
                if part == "**" {
                    let descend = entry
                        .file_type()
                        .map(|kind| kind.is_dir() && !kind.is_symlink())
                        .unwrap_or(false);
                    if descend {
                        advanced.insert((index, position));
                    }
                } else if fnmatch_component(part, &name) {
                    if position + 1 == pattern.len() {
                        matches[index].push(((sequence, entry_index as i64), child.clone()));
                    } else if child.is_dir() {
                        advanced.insert((index, position + 1));
                    }
                }
            }
            if !advanced.is_empty() {
                reached += 1;
                children.push((child, reached, closure(&parts, &advanced)));
            }
        }
        pending.extend(children.into_iter().rev());
    }
    Ok(matches
        .into_iter()
        .map(|mut found| {
            found.sort_by_key(|(order, _)| *order);
            found.into_iter().map(|(_, path)| path).collect()
        })
        .collect())
}

/// Plan one checkout's caches: the oracle's
/// `_cache_directories_for_path` checks (allowance, presence,
/// tracked/submodule policy) and glob expansion, then selection
/// of the real directories it names, shallowest first, with a
/// candidate inside a selected one dropped.
/// The identity planning brackets a checkout with: device,
/// inode, and mount id, compared before and after the Git
/// verification so a swapped checkout refuses.
fn directory_identity(path: &Path, mounts: &PlanMounts) -> (u64, u64, Option<i64>) {
    use std::os::unix::fs::MetadataExt as _;
    let (device, inode) = std::fs::metadata(path)
        .map(|meta| (meta.dev(), meta.ino()))
        .unwrap_or((0, 0));
    let mount = mounts
        .as_ref()
        .ok()
        .and_then(|mounts| mount_id_of(path, mounts));
    (device, inode, mount)
}

pub(crate) fn plan_one_checkout(
    config: &Value,
    checkout_path: &Path,
    globs: &[String],
    name: &str,
    source_repository: Option<&Path>,
    budget: &mut PlanBudget,
    mounts: &PlanMounts,
) -> (Vec<PathBuf>, Option<String>) {
    if let Err(error) = budget.check(0.0) {
        return (Vec::new(), Some(error));
    }
    let unsafe_checkout = checkout_path
        .symlink_metadata()
        .map(|meta| meta.file_type().is_symlink() || !meta.is_dir())
        .unwrap_or(true);
    if unsafe_checkout {
        return (
            Vec::new(),
            Some(format!(
                "checkout is missing or unsafe for cache inspection: {}",
                checkout_path.display()
            )),
        );
    }
    let identity = directory_identity(checkout_path, mounts);
    let verified = match source_repository {
        Some(repository) => verify_existing_worktree(repository, checkout_path).map(|_| ()),
        None => repository_root(checkout_path).and_then(|root| {
            if root == checkout_path {
                Ok(())
            } else {
                Err(format!(
                    "cache target is not a Git checkout root: {}",
                    checkout_path.display()
                ))
            }
        }),
    };
    if let Err(error) = verified {
        return (Vec::new(), Some(error));
    }
    if directory_identity(checkout_path, mounts) != identity {
        return (
            Vec::new(),
            Some(format!(
                "checkout changed during cache inspection: {}",
                checkout_path.display()
            )),
        );
    }
    if let Err(error) = assert_cache_policy_untracked(checkout_path, name, globs) {
        return (Vec::new(), Some(error));
    }
    let expanded = match expand_cache_globs(checkout_path, globs, budget) {
        Ok(expanded) => expanded,
        Err(error) => return (Vec::new(), Some(error)),
    };
    let mut candidates: Vec<PathBuf> = Vec::new();
    for (pattern, found) in globs.iter().zip(expanded.iter()) {
        for candidate in found {
            if candidate == checkout_path {
                return (
                    Vec::new(),
                    Some(format!(
                        "cache glob '{pattern}' escaped checkout {}",
                        checkout_path.display()
                    )),
                );
            }
            // An exact routed link (#3472) is the kept cache link it is, not a
            // cache directory of this checkout: its store lives in the build
            // cache root. Any other symlink is judged as before.
            if candidate
                .strip_prefix(checkout_path)
                .ok()
                .and_then(Path::to_str)
                .is_some_and(|relative| {
                    crate::routed_link::exact_routed_link(config, checkout_path, relative)
                })
            {
                continue;
            }
            if let Some(error) = judge_planned_candidate(checkout_path, candidate, mounts) {
                return (Vec::new(), Some(error));
            }
            if candidate.is_dir() && !candidates.contains(candidate) {
                candidates.push(candidate.clone());
            }
        }
    }
    candidates.sort_by(|a, b| {
        a.components()
            .count()
            .cmp(&b.components().count())
            .then_with(|| a.cmp(b))
    });
    let mut selected: Vec<PathBuf> = Vec::new();
    for candidate in candidates {
        if selected
            .iter()
            .any(|parent| candidate != *parent && candidate.starts_with(parent))
        {
            continue;
        }
        selected.push(candidate);
    }
    (selected, None)
}

/// Whether `path` holds a cargo fingerprint, in either layout: the
/// old `.fingerprint`, or cargo 1.100's
/// `build/<package>/<16hex>/fingerprint` (#3001
/// cargo-build-dir-layout), mirroring `_has_cargo_fingerprint`. A
/// fingerprint is required either way: this signature authorises
/// deleting a directory as a cache, so an `out` alone, a malformed
/// hash, or a symlinked layout directory never counts.
fn has_cargo_fingerprint(path: &Path) -> bool {
    let real_dir = |candidate: &Path| candidate.is_dir() && !candidate.is_symlink();
    if real_dir(&path.join(".fingerprint")) {
        return true;
    }
    let build = path.join("build");
    if !real_dir(&build) {
        return false;
    }
    let Ok(packages) = std::fs::read_dir(&build) else {
        return false;
    };
    packages.flatten().any(|package| {
        let package = package.path();
        real_dir(&package)
            && std::fs::read_dir(&package).is_ok_and(|units| {
                units.flatten().any(|unit| {
                    let unit = unit.path();
                    unit.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| {
                            name.len() == 16
                                && name.bytes().all(|byte| {
                                    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
                                })
                        })
                        && real_dir(&unit)
                        && real_dir(&unit.join("fingerprint"))
                })
            })
    })
}

/// Overlapping globs must not count one directory twice: a
/// candidate inside an already-selected candidate is dropped.
/// Whether `path` carries cargo's build-directory signature
/// (#1042), mirroring the oracle's `_is_cargo_target_dir`.
fn is_cargo_target_dir(path: &Path) -> bool {
    if path.join("CACHEDIR.TAG").is_file() && has_cargo_fingerprint(path) {
        return true;
    }
    let profiles = ["debug", "release", "dev", "test", "bench", "check", "doc"];
    let Ok(entries) = std::fs::read_dir(path) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let child = entry.path();
        profiles.contains(&entry.file_name().to_string_lossy().as_ref())
            && !child.is_symlink()
            && has_cargo_fingerprint(&child)
    })
}

#[cfg(test)]
mod cargo_layout_tests {
    use super::*;

    #[test]
    fn cargo_target_signature_reads_both_layouts_and_no_weaker_shape() {
        // #3001 cargo-build-dir-layout: a fingerprint in either layout
        // counts; an out/ alone, a malformed hash, and a symlinked
        // layout directory never authorise deleting a cache.
        let base = std::env::temp_dir().join(format!(
            "wrkslots-cargo-layout-audit-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let make = |relative: &str| {
            std::fs::create_dir_all(base.join(relative)).unwrap();
        };
        make("old/debug/.fingerprint");
        make("new/debug/build/tick-hub/0123456789abcdef/fingerprint");
        make("direct/build/tick-hub/0123456789abcdef/fingerprint");
        std::fs::write(base.join("direct/CACHEDIR.TAG"), "tag\n").unwrap();
        make("out-only/debug/build/tick-hub/0123456789abcdef/out");
        make("short/debug/build/tick-hub/0123456789abcde/fingerprint");
        make("upper/debug/build/tick-hub/0123456789ABCDEF/fingerprint");
        make("stray/debug/build");
        make("outside/0123456789abcdef/fingerprint");
        make("linked/debug/build/tick-hub");
        std::os::unix::fs::symlink(
            base.join("outside/0123456789abcdef"),
            base.join("linked/debug/build/tick-hub/0123456789abcdef"),
        )
        .unwrap();
        make("linked-old/debug");
        std::os::unix::fs::symlink(
            base.join("old/debug/.fingerprint"),
            base.join("linked-old/debug/.fingerprint"),
        )
        .unwrap();
        for name in ["old", "new", "direct"] {
            assert!(is_cargo_target_dir(&base.join(name)), "{name}");
        }
        for name in [
            "out-only",
            "short",
            "upper",
            "stray",
            "linked",
            "linked-old",
        ] {
            assert!(!is_cargo_target_dir(&base.join(name)), "{name}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// Cargo target directories anywhere below `slot_root` (#1042),
/// mirroring the oracle's `_nested_cargo_targets`: depth-bounded,
/// never following symlinks, never crossing filesystems.
pub(crate) fn nested_cargo_targets(slot_root: &Path) -> Vec<PathBuf> {
    nested_cargo_targets_excluding(slot_root, &[])
}

pub(crate) fn nested_cargo_targets_excluding(
    slot_root: &Path,
    excluded: &[PathBuf],
) -> Vec<PathBuf> {
    use std::os::unix::fs::MetadataExt as _;
    let Ok(root_meta) = std::fs::metadata(slot_root) else {
        return Vec::new();
    };
    if slot_root.is_symlink() {
        return Vec::new();
    }
    let device = root_meta.dev();
    let mut found: Vec<PathBuf> = Vec::new();
    let mut pending: Vec<(PathBuf, usize)> = vec![(slot_root.to_path_buf(), 0)];
    let barred: Vec<PathBuf> = excluded
        .iter()
        .map(|path| std::fs::canonicalize(path).unwrap_or_else(|_| path.clone()))
        .collect();
    while let Some((directory, depth)) = pending.pop() {
        // An Eden checkout, mounted or not, is never a cache.
        if directory != slot_root
            && barred.iter().any(|path| {
                std::fs::canonicalize(&directory)
                    .unwrap_or_else(|_| directory.clone())
                    .starts_with(path)
            })
        {
            continue;
        }
        if is_cargo_target_dir(&directory) {
            if directory != slot_root {
                found.push(directory);
            }
            continue;
        }
        if depth >= 6 {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|child| {
                !child.is_symlink()
                    && child.is_dir()
                    && child.file_name().is_some_and(|name| {
                        !matches!(name.to_str(), Some(".git" | ".eden" | ".eden-state"))
                    })
                    && std::fs::metadata(child).is_ok_and(|meta| meta.dev() == device)
            })
            .collect();
        children.sort();
        for child in children {
            pending.push((child, depth + 1));
        }
    }
    found.sort();
    found
}

fn dedup_cache_roots(mut roots: Vec<CacheRoot>) -> Vec<CacheRoot> {
    roots.sort_by(|a, b| a.path.cmp(&b.path));
    let mut deduped: Vec<CacheRoot> = Vec::new();
    for root in roots {
        if deduped
            .iter()
            .any(|selected| root.path != selected.path && root.path.starts_with(&selected.path))
        {
            continue;
        }
        deduped.push(root);
    }
    deduped
}

/// Every cache directory the configured globs name inside one
/// record's checkouts.
fn cache_roots(
    cfg: &Cfg,
    config: &Value,
    record: &Value,
    budget: &mut PlanBudget,
    mounts: &PlanMounts,
) -> (Vec<CacheRoot>, Option<String>) {
    let validation_complete = record.get("slot_type").and_then(Value::as_str) == Some("validate");
    let checkouts = record
        .get("checkouts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut roots: Vec<CacheRoot> = Vec::new();
    for checkout in &checkouts {
        let name = checkout
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        // Configured globs are judged with Git, and an Eden backing
        // isn't a Git repository: the mount contributes no
        // in-checkout caches, default target included.
        match checkout.get("vcs").and_then(Value::as_str) {
            Some("eden") => continue,
            Some("git") | None => {}
            Some(other) => {
                return (
                    Vec::new(),
                    Some(format!(
                        "checkout {name} has unsupported vcs {other:?} \
                         for cache inspection"
                    )),
                );
            }
        }
        let globs = cache_globs_for(config, name);
        let raw_path = checkout
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let checkout_path = match stored_path(cfg, raw_path, "checkout path") {
            Ok(path) => path,
            Err(error) => return (Vec::new(), Some(error)),
        };
        let raw_repository = checkout
            .get("repository")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let repository = match stored_repository_path(cfg, raw_repository) {
            Ok((_relative, repository)) => repository,
            Err(error) => return (Vec::new(), Some(error)),
        };
        let (candidates, error) = plan_one_checkout(
            config,
            &checkout_path,
            &globs,
            name,
            Some(&repository),
            budget,
            mounts,
        );
        if let Some(error) = error {
            return (Vec::new(), Some(error));
        }
        for candidate in candidates {
            roots.push(planned_cache_root(
                candidate,
                &checkout_path,
                validation_complete,
                mounts,
            ));
        }
        // Every registered checkout's own <checkout>/target is
        // covered by default (#1042).
        let target = checkout_path.join("target");
        if target.is_dir() && !target.is_symlink() {
            roots.push(planned_cache_root(
                target,
                &checkout_path,
                validation_complete,
                mounts,
            ));
        }
    }
    // Nested cargo targets anywhere below the slot root (#1042).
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
    if let Ok(slot_root) =
        crate::active_state::record_slot_directory(cfg, slot, slot_type, recorded.as_deref())
    {
        if slot_root.is_dir() && !slot_root.is_symlink() {
            // A dropped exclusion is the failure shape this fix
            // exists to remove, so a path that won't resolve
            // refuses by name the way Python raises (#3478).
            let mut eden_paths: Vec<PathBuf> = Vec::new();
            for checkout in checkouts
                .iter()
                .filter(|checkout| checkout.get("vcs").and_then(Value::as_str) == Some("eden"))
            {
                match stored_path(
                    cfg,
                    checkout
                        .get("path")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                    "checkout path",
                ) {
                    Ok(path) => eden_paths.push(path),
                    Err(error) => return (Vec::new(), Some(error)),
                }
            }
            for target in nested_cargo_targets_excluding(&slot_root, &eden_paths) {
                roots.push(planned_cache_root(
                    target,
                    &slot_root,
                    validation_complete,
                    mounts,
                ));
            }
        }
    }
    (dedup_cache_roots(roots), None)
}

/// The Git worktree root containing `path`, with the oracle's
/// runner and refusal spellings.
fn repository_root(path: &Path) -> Result<PathBuf> {
    let stdout = crate::git_storage_state::git_run(path, &["rev-parse", "--show-toplevel"])?;
    let root = PathBuf::from(stdout.trim());
    let unsafe_root = root
        .symlink_metadata()
        .map(|meta| meta.file_type().is_symlink() || !meta.is_dir())
        .unwrap_or(true);
    if unsafe_root {
        return Err(format!(
            "Git reported an unsafe repository root: {}",
            root.display()
        ));
    }
    Ok(root)
}

/// The checkout roots an unregistered slot contains, judged
/// exactly as the oracle's `_unregistered_cache_roots` judges
/// them: the slot itself under flat layout, otherwise every
/// entry, and each must be a Git checkout root.
fn unregistered_cache_roots(cfg: &Cfg, slot: &str) -> Result<Vec<PathBuf>> {
    let slot_path = cfg.worktrees.join(slot);
    let unsafe_slot = slot_path
        .symlink_metadata()
        .map(|meta| meta.file_type().is_symlink() || !meta.is_dir())
        .unwrap_or(true);
    if unsafe_slot {
        return Err(format!(
            "unregistered slot is missing or unsafe: {}",
            slot_path.display()
        ));
    }
    let candidates: Vec<PathBuf> = if cfg.layout == "flat" {
        vec![slot_path.clone()]
    } else {
        let listing = std::fs::read_dir(&slot_path)
            .map_err(|error| format!("cannot list unregistered slot {slot}: {error}"))?;
        let mut paths: Vec<PathBuf> = Vec::new();
        for entry in listing {
            let entry =
                entry.map_err(|error| format!("cannot list unregistered slot {slot}: {error}"))?;
            paths.push(entry.path());
        }
        paths
    };
    let mut roots: Vec<PathBuf> = Vec::new();
    for candidate in &candidates {
        let unsafe_entry = candidate
            .symlink_metadata()
            .map(|meta| meta.file_type().is_symlink() || !meta.is_dir())
            .unwrap_or(true);
        if unsafe_entry {
            return Err(format!(
                "unregistered slot {slot} contains a non-checkout entry: {}",
                candidate.display()
            ));
        }
        if repository_root(candidate)? != *candidate {
            return Err(format!(
                "unregistered slot {slot} entry is not a Git checkout root: {}",
                candidate.display()
            ));
        }
        roots.push(candidate.clone());
    }
    if roots.is_empty() {
        return Err(format!(
            "unregistered slot {slot} contains no Git checkouts"
        ));
    }
    Ok(roots)
}

/// One unregistered agent slot's census subject: its caches are
/// planned from the checkouts it contains under the global
/// `cache_globs` policy alone, because no registered repository
/// name can be trusted for it.
fn unregistered_cache_subject(
    cfg: &Cfg,
    config: &Value,
    subject_key: &str,
    slot: &str,
    budget: &mut PlanBudget,
    mounts: &PlanMounts,
) -> CensusSubject {
    let subject = |caches: Vec<CacheRoot>, error: Option<String>| CensusSubject {
        key: subject_key.to_string(),
        caches,
        error,
    };
    if let Err(error) = budget.check(0.0) {
        return subject(Vec::new(), Some(error));
    }
    let roots = match unregistered_cache_roots(cfg, slot) {
        Ok(roots) => roots,
        Err(error) => return subject(Vec::new(), Some(error)),
    };
    let global_globs: Vec<String> = config
        .get("cache_globs")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let repo_globs_configured = config
        .get("repo_cache_globs")
        .and_then(Value::as_array)
        .is_some_and(|groups| !groups.is_empty());
    if repo_globs_configured && global_globs.is_empty() {
        return subject(
            Vec::new(),
            Some(format!(
                "unregistered slot {slot} has no trusted repository-name mapping; \
                 import it or configure a global cache_globs policy before cleanup"
            )),
        );
    }
    let mut planned: Vec<CacheRoot> = Vec::new();
    for (index, root) in roots.iter().enumerate() {
        let label = format!("unregistered-{}", index + 1);
        let (candidates, error) =
            plan_one_checkout(config, root, &global_globs, &label, None, budget, mounts);
        if let Some(error) = error {
            return subject(Vec::new(), Some(error));
        }
        for candidate in candidates {
            planned.push(planned_cache_root(candidate, root, false, mounts));
        }
    }
    // Nested cargo targets anywhere below the slot root (#1042).
    let slot_root = cfg.worktrees.join(slot);
    if slot_root.is_dir() && !slot_root.is_symlink() {
        for target in nested_cargo_targets(&slot_root) {
            planned.push(planned_cache_root(target, &slot_root, false, mounts));
        }
    }
    subject(dedup_cache_roots(planned), None)
}

/// One journaled checkout that exists and may be planned.
#[derive(Clone)]
struct JournalCheckout {
    name: String,
    destination: PathBuf,
    repository: PathBuf,
}

fn listed_worktrees(repository: &Path) -> Result<BTreeSet<PathBuf>> {
    crate::git_storage_state::git_listed_worktrees(repository)
}

/// Name, stored path, repository and VCS of one journaled checkout.
type JournalCheckoutFields = (String, String, String, String);

/// The present checkouts of one validated journal, inspected
/// exactly as `_cache_slot_for_validated_journal` inspects them.
/// Any refusal here refuses the whole audit, as in the oracle.
fn journal_cache_checkouts(cfg: &Cfg, journal: &ValidatedJournal) -> Result<Vec<JournalCheckout>> {
    let raw = journal
        .raw
        .as_object()
        .ok_or_else(|| "cache recovery journal must be a JSON object".to_string())?;
    let kind = raw.get("kind").and_then(Value::as_str).unwrap_or_default();
    let slot = journal.slot.as_str();
    if kind == "ownerless-agent-remove" {
        // The journal's target is a standalone worktree, not a registry
        // slot: report it as its own cache slot so one pending journal
        // does not make the whole audit unreadable (#950).
        let authorization = raw
            .get("authorization")
            .and_then(Value::as_object)
            .ok_or_else(|| "ownerless agent journal has no authorization".to_string())?;
        let path = authorization
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| "ownerless agent authorization has no path".to_string())?;
        let repository_raw = authorization
            .get("repository")
            .and_then(Value::as_str)
            .ok_or_else(|| "ownerless agent authorization has no repository".to_string())?;
        let (_relative, repository) = stored_repository_path(cfg, repository_raw)?;
        let destination = cfg.root.join(path);
        let mut present = Vec::new();
        if destination.symlink_metadata().is_ok() {
            present.push(JournalCheckout {
                name: slot.to_string(),
                destination,
                repository,
            });
        }
        return Ok(present);
    }
    let (slot_type, mut checkouts, layout, slot_path): (
        String,
        Vec<JournalCheckoutFields>,
        String,
        PathBuf,
    ) = if kind == "create" {
        let slot_type = raw
            .get("slot_type")
            .and_then(Value::as_str)
            .unwrap_or("agent")
            .to_string();
        let mut parsed = Vec::new();
        for (index, item) in raw
            .get("created")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .iter()
            .enumerate()
        {
            let checkout =
                checkout_from_obj(item, &format!("cache recovery journal.created[{index}]"))?;
            parsed.push((
                checkout.name,
                checkout.path,
                checkout.repository,
                checkout.vcs,
            ));
        }
        // Planned, not possibly-empty created, pins the base (#2698).
        let planned = raw
            .get("planned")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let (slot_path, _) = crate::active_state::require_create_journal_slot(
            cfg, slot, &slot_type, &planned, None,
        )?;
        (slot_type, parsed, cfg.layout.clone(), slot_path)
    } else {
        let record_value = raw.get("record").cloned().unwrap_or(Value::Null);
        let record =
            crate::active_state::record_from_obj(&record_value, "cache recovery journal.record")?;
        if record.slot != slot || record.machine != journal.machine {
            return Err(format!(
                "{kind} journal cache record does not match its shard or slot"
            ));
        }
        assert_record_paths(cfg, &record_value)?;
        let removed: BTreeSet<String> = if kind == "finish" {
            raw.get("removed")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
                .iter()
                .enumerate()
                .map(|(index, item)| {
                    item.as_str().map(str::to_owned).ok_or_else(|| {
                        format!("cache recovery journal.removed[{index}] must be a string")
                    })
                })
                .collect::<Result<BTreeSet<String>>>()?
        } else {
            BTreeSet::new()
        };
        let names: BTreeSet<&str> = record
            .checkouts
            .iter()
            .map(|item| item.name.as_str())
            .collect();
        if !removed.iter().all(|name| names.contains(name.as_str())) {
            return Err(
                "finish journal cache record names an unknown removed checkout".to_string(),
            );
        }
        let parsed = record
            .checkouts
            .iter()
            .filter(|item| !removed.contains(&item.name))
            .map(|item| {
                (
                    item.name.clone(),
                    item.path.clone(),
                    item.repository.clone(),
                    item.vcs.clone(),
                )
            })
            .collect();
        let layout = record_value
            .get("layout")
            .and_then(Value::as_str)
            .unwrap_or(&cfg.layout)
            .to_string();
        let recorded = crate::active_state::record_validate_root(cfg, &record);
        let slot_path = crate::active_state::record_slot_directory(
            cfg,
            slot,
            &record.slot_type,
            recorded.as_deref(),
        )?;
        (record.slot_type.clone(), parsed, layout, slot_path)
    };
    if layout == "flat" && checkouts.len() > 1 {
        return Err("flat-layout create journal records multiple checkouts".to_string());
    }
    let mut present: Vec<JournalCheckout> = Vec::new();
    for (name, path, repository_raw, vcs_name) in checkouts.drain(..) {
        if vcs_name == "eden" {
            // The mount contributes no in-checkout caches; cache
            // cleanup needs only its recorded place and a real
            // directory or nothing there, and Git never runs in
            // the backing.
            let mut mount = crate::active_state::eden_mount_path(cfg, slot, &slot_type);
            if path != mount.to_string_lossy() {
                // In-slot and legacy forms readers still accept.
                let candidates = [
                    slot_path.join("checkout"),
                    if layout == "flat" {
                        slot_path.clone()
                    } else {
                        slot_path.join(&name)
                    },
                ];
                match candidates.into_iter().find(|candidate| {
                    crate::active_state::stored_spelling(cfg, candidate)
                        .is_ok_and(|spelling| spelling == path)
                }) {
                    Some(found) => mount = found,
                    None => {
                        return Err(format!(
                            "cache recovery journal checkout {name} escapes slot {slot}"
                        ));
                    }
                }
            }
            if let Ok(meta) = mount.symlink_metadata() {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(format!(
                        "journaled checkout is unsafe for cache cleanup: {}",
                        mount.display()
                    ));
                }
            }
            continue;
        }
        if vcs_name != "git" {
            return Err(format!(
                "journaled checkout {name} has unsupported vcs {vcs_name:?} \
                 for cache inspection"
            ));
        }
        let destination = if layout == "flat" {
            slot_path.clone()
        } else {
            slot_path.join(&name)
        };
        // The symlink anchor follows the chosen path (#2698).
        match &cfg.validate_root {
            Some(root) if slot_type == "validate" && destination.starts_with(root) => {
                ensure_no_symlink_components(root, &destination, "checkout")?;
            }
            _ => ensure_no_symlink_components(&cfg.root, &destination, "checkout")?,
        }
        let relative = crate::active_state::stored_spelling(cfg, &destination)?;
        if path != relative {
            return Err(format!(
                "cache recovery journal checkout {name} escapes slot {slot}"
            ));
        }
        let (_relative, repository) = stored_repository_path(cfg, &repository_raw)?;
        match destination.symlink_metadata() {
            Err(_) => {
                if listed_worktrees(&repository)?.contains(&destination) {
                    return Err(format!(
                        "journaled checkout {name} is missing but Git still registers it"
                    ));
                }
                continue;
            }
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(format!(
                        "journaled checkout is unsafe for cache cleanup: {}",
                        destination.display()
                    ));
                }
            }
        }
        verify_existing_worktree(&repository, &destination)?;
        present.push(JournalCheckout {
            name,
            destination,
            repository,
        });
    }
    Ok(present)
}

/// One journal slot's census subject from its journaled
/// checkouts, planned like a registered slot's.
fn journal_cache_subject(
    cfg: &Cfg,
    config: &Value,
    subject_key: &str,
    checkouts: &[JournalCheckout],
    budget: &mut PlanBudget,
    mounts: &PlanMounts,
) -> CensusSubject {
    let subject = |caches: Vec<CacheRoot>, error: Option<String>| CensusSubject {
        key: subject_key.to_string(),
        caches,
        error,
    };
    if let Err(error) = budget.check(0.0) {
        return subject(Vec::new(), Some(error));
    }
    let mut roots: Vec<CacheRoot> = Vec::new();
    for checkout in checkouts {
        let globs = cache_globs_for(config, &checkout.name);
        let (candidates, error) = plan_one_checkout(
            config,
            &checkout.destination,
            &globs,
            &checkout.name,
            Some(&checkout.repository),
            budget,
            mounts,
        );
        if let Some(error) = error {
            return subject(Vec::new(), Some(error));
        }
        for candidate in candidates {
            roots.push(planned_cache_root(
                candidate,
                &checkout.destination,
                false,
                mounts,
            ));
        }
    }
    let _ = cfg;
    subject(dedup_cache_roots(roots), None)
}

/// Mount identity of one path from /proc/self/mountinfo: the id of
/// the longest mount point covering it.
fn mount_id_of(path: &Path, mounts: &[(i64, PathBuf)]) -> Option<i64> {
    let mut best: Option<(usize, i64)> = None;
    for (id, point) in mounts {
        if path.starts_with(point) {
            let depth = point.components().count();
            if best.is_none_or(|(current, _)| depth >= current) {
                best = Some((depth, *id));
            }
        }
    }
    best.map(|(_, id)| id)
}

fn census_mounts() -> Result<Vec<(i64, PathBuf)>> {
    let text = std::fs::read_to_string("/proc/self/mountinfo")
        .map_err(|error| format!("cannot read /proc/self/mountinfo: {error}"))?;
    let mut mounts = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 5 {
            continue;
        }
        let Ok(id) = fields[0].parse::<i64>() else {
            continue;
        };
        mounts.push((id, PathBuf::from(audit_unescape_mount(fields[4]))));
    }
    Ok(mounts)
}

/// The nested-Git judgment's allowance: 900 seconds per cache
/// root across its Git commands, 120 per command, shared with
/// the census wall deadline.
struct NestedGitBudget {
    total_seconds: f64,
    spent_seconds: f64,
}

impl NestedGitBudget {
    fn command_seconds(&self) -> f64 {
        (self.total_seconds - self.spent_seconds).clamp(0.0, 120.0)
    }
}

struct NestedGitRun {
    success: bool,
    code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// The program `nested_git_run` starts, with the arguments that go before Git's own: Git and
/// none, unless a test on this thread named a stand-in (#2754). A stand-in is an interpreter and
/// its script, so the test never executes a file it has just written (#2792: a fork on another
/// test thread can still hold that file open for writing, and the exec fails with ETXTBSY).
fn nested_git_program() -> (std::ffi::OsString, Vec<std::ffi::OsString>) {
    #[cfg(test)]
    if let Some(program) = nested_git_seams::PROGRAM.with(|program| program.borrow().clone()) {
        return program;
    }
    (std::ffi::OsString::from("git"), Vec::new())
}

/// This process's CPU as `nested_git_run` counts it: the real reading, unless a test on this
/// thread holds it still (#2754).
fn nested_git_cpu_seconds() -> f64 {
    #[cfg(test)]
    if let Some(seconds) = nested_git_seams::OWN_CPU.with(|seconds| seconds.get()) {
        return seconds;
    }
    process_cpu_seconds()
}

/// The running Git child's live CPU as `nested_git_run` counts it: the real reading, unless a
/// test on this thread injects one (#2754).
fn nested_git_live_cpu_seconds(pid: u32) -> Option<f64> {
    #[cfg(test)]
    if let Some(reading) = nested_git_seams::LIVE_CPU
        .with(|reading| reading.borrow_mut().as_mut().map(|reading| reading(pid)))
    {
        return reading;
    }
    live_pid_cpu_seconds(pid)
}

/// Test-only stand-ins for `nested_git_run`'s program and CPU readings, per thread, so a test
/// can make the live child reading alone reach the allowance (#2754).
#[cfg(test)]
mod nested_git_seams {
    use std::cell::{Cell, RefCell};

    type LiveReading = Box<dyn FnMut(u32) -> Option<f64>>;
    type Program = (std::ffi::OsString, Vec<std::ffi::OsString>);

    thread_local! {
        pub(super) static PROGRAM: RefCell<Option<Program>> = const { RefCell::new(None) };
        pub(super) static OWN_CPU: Cell<Option<f64>> = const { Cell::new(None) };
        pub(super) static LIVE_CPU: RefCell<Option<LiveReading>> = const { RefCell::new(None) };
    }
}

/// Run one judgment Git command with the oracle's controlled
/// environment and bound; every failure is the refusal text.
fn nested_git_run(
    dotgit: &Path,
    args: &[std::ffi::OsString],
    budget: &mut NestedGitBudget,
) -> std::result::Result<NestedGitRun, String> {
    let args_text: Vec<String> = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let refuse = |condition: String| {
        format!(
            "cache directory contains nested Git metadata: {}: not provably disposable: {condition}",
            dotgit.display()
        )
    };
    let seconds = budget.command_seconds();
    if seconds <= 0.0 {
        return Err(refuse(format!(
            "nested Git judgment spent its {}-second allowance for this removal before git {}",
            fmt_g(budget.total_seconds),
            args_text.join(" ")
        )));
    }
    let (program, leading) = nested_git_program();
    let mut command = std::process::Command::new(program);
    command.args(leading);
    command.args([
        "--no-pager",
        "--no-replace-objects",
        "-c",
        "core.useReplaceRefs=false",
        "-c",
        "core.commitGraph=false",
        "-c",
        "advice.graftFileDeprecated=false",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.untrackedCache=false",
        "-c",
        "core.excludesFile=/dev/null",
        "-c",
        "core.ignoreStat=false",
        "-c",
        "protocol.allow=never",
    ]);
    let mut git_dir_arg = std::ffi::OsString::from("--git-dir=");
    git_dir_arg.push(dotgit.as_os_str());
    command.arg(git_dir_arg);
    command.args(args);
    command.current_dir("/");
    command.env_clear();
    for (key, value) in std::env::vars_os() {
        use std::os::unix::ffi::OsStrExt as _;
        if !key.as_bytes().starts_with(b"GIT_") {
            command.env(key, value);
        }
    }
    command.env("LC_ALL", "C");
    command.env("GIT_CONFIG_NOSYSTEM", "1");
    command.env("GIT_CONFIG_GLOBAL", "/dev/null");
    command.env("GIT_CONFIG_SYSTEM", "/dev/null");
    command.env("GIT_GRAFT_FILE", "/dev/null");
    command.env("GIT_NO_REPLACE_OBJECTS", "1");
    command.env("GIT_OPTIONAL_LOCKS", "0");
    command.env("GIT_TERMINAL_PROMPT", "0");
    command.env("GIT_NO_LAZY_FETCH", "1");
    command.env("GIT_ATTR_NOSYSTEM", "1");
    command.stdin(std::process::Stdio::null());
    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::piped());
    let started = std::time::Instant::now();
    let cpu_before = nested_git_cpu_seconds();
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            budget.spent_seconds += nested_git_cpu_seconds() - cpu_before;
            return Err(refuse(format!("cannot execute Git: {error}")));
        }
    };
    use std::io::Read as _;
    let mut stdout_pipe = child.stdout.take().expect("piped stdout");
    let mut stderr_pipe = child.stderr.take().expect("piped stderr");
    let stdout_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut bytes);
        bytes
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut bytes);
        bytes
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {
                let live = nested_git_live_cpu_seconds(child.id()).unwrap_or(0.0);
                let cpu_elapsed = nested_git_cpu_seconds() - cpu_before + live;
                let wall_elapsed = started.elapsed().as_secs_f64();
                if cpu_elapsed >= seconds || wall_elapsed >= wall_backstop_seconds(seconds) {
                    let _ = child.kill();
                    let _ = child.wait();
                    budget.spent_seconds += nested_git_cpu_seconds() - cpu_before;
                    return Err(refuse(format!(
                        "git {} did not finish within {} CPU seconds",
                        args_text.join(" "),
                        fmt_g(seconds)
                    )));
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            Err(error) => break Err(error),
        }
    };
    budget.spent_seconds += nested_git_cpu_seconds() - cpu_before;
    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    match status {
        Ok(status) => Ok(NestedGitRun {
            success: status.success(),
            code: status.code().unwrap_or(-1),
            stdout,
            stderr,
        }),
        Err(error) => Err(refuse(format!("cannot execute Git: {error}"))),
    }
}

fn nested_git_detail(run: &NestedGitRun) -> String {
    let bytes = if run.stderr.is_empty() {
        &run.stdout
    } else {
        &run.stderr
    };
    let text = String::from_utf8_lossy(bytes).trim().to_string();
    if text.is_empty() {
        return format!("exit {}", run.code);
    }
    text.lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(300)
        .collect()
}

fn os_args(parts: &[&str]) -> Vec<std::ffi::OsString> {
    parts.iter().map(std::ffi::OsString::from).collect()
}

fn nested_git_output(
    dotgit: &Path,
    args: &[std::ffi::OsString],
    budget: &mut NestedGitBudget,
) -> std::result::Result<String, String> {
    let run = nested_git_run(dotgit, args, budget)?;
    if !run.success {
        let args_text: Vec<String> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        return Err(format!(
            "cache directory contains nested Git metadata: {}: not provably disposable: git {} failed: {}",
            dotgit.display(),
            args_text.join(" "),
            nested_git_detail(&run)
        ));
    }
    Ok(String::from_utf8_lossy(&run.stdout).into_owned())
}

fn nested_refuse(top: &Path, condition: String) -> String {
    format!(
        "cache directory contains nested Git metadata: {}: not provably disposable: {condition}",
        top.display()
    )
}

fn nested_resolve(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn nested_inside(path: &Path, root: &Path) -> bool {
    let resolved = nested_resolve(path);
    let base = nested_resolve(root);
    resolved == base || resolved.starts_with(&base)
}

fn nested_read_pointer(path: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(path).ok()?;
    for line in text.lines() {
        let mut value = line.trim();
        if let Some(rest) = value.strip_prefix("gitdir:") {
            value = rest.trim();
        }
        if !value.is_empty() {
            let target = PathBuf::from(value);
            return Some(if target.is_absolute() {
                target
            } else {
                path.parent()?.join(target)
            });
        }
    }
    None
}

fn nested_check_alternates(
    top: &Path,
    gitdir: &Path,
    root: &Path,
) -> std::result::Result<(), String> {
    for name in ["alternates", "http-alternates"] {
        let data = match std::fs::read(gitdir.join("objects").join("info").join(name)) {
            Ok(data) => data,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(nested_refuse(
                    top,
                    format!("cannot inspect .git/objects/info/{name}: {error}"),
                ));
            }
        };
        for line in String::from_utf8_lossy(&data).lines() {
            let value = line.trim();
            if value.is_empty() || value.starts_with('#') {
                continue;
            }
            let raw = PathBuf::from(value);
            let target = if raw.is_absolute() {
                raw
            } else {
                gitdir.join("objects").join(raw)
            };
            if !nested_inside(&target, root) {
                return Err(nested_refuse(
                    top,
                    format!(
                        "repository borrows objects through .git/objects/info/{name} from outside the cache: {}",
                        nested_resolve(&target).display()
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn nested_module_gitdirs(
    top: &Path,
    dir: &Path,
    root: &Path,
    out: &mut Vec<PathBuf>,
) -> std::result::Result<(), String> {
    nested_module_gitdirs_inner(top, dir, root, out, true)
}

fn nested_module_gitdirs_inner(
    top: &Path,
    dir: &Path,
    root: &Path,
    out: &mut Vec<PathBuf>,
    is_root: bool,
) -> std::result::Result<(), String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };
    let mut names: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if entry
            .file_type()
            .map(|kind| kind.is_symlink())
            .unwrap_or(false)
            && !nested_inside(&path, root)
        {
            return Err(nested_refuse(
                top,
                format!(
                    "submodule repository under .git/modules reaches outside the cache: {}",
                    nested_resolve(&path).display()
                ),
            ));
        }
        names.push(path);
    }
    let is_gitdir =
        dir.join("HEAD").exists() && (dir.join("config").exists() || dir.join("gitdir").exists());
    if is_gitdir && !is_root {
        out.push(dir.to_path_buf());
        return Ok(());
    }
    for path in names {
        if path.is_dir() {
            nested_module_gitdirs_inner(top, &path, root, out, false)?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn nested_check_contained(
    top: &Path,
    gitdir: &Path,
    root: &Path,
    budget: &mut NestedGitBudget,
    seen: &mut std::collections::HashSet<PathBuf>,
) -> std::result::Result<(), String> {
    let resolved = nested_resolve(gitdir);
    if !seen.insert(resolved.clone()) {
        return Ok(());
    }
    if !nested_inside(gitdir, root) {
        return Err(nested_refuse(
            top,
            format!(
                "Git directory reaches outside the cache: {}",
                resolved.display()
            ),
        ));
    }
    let config_path = gitdir.join("config");
    if config_path.exists() {
        let mut config_args = os_args(&["config", "--file"]);
        config_args.push(config_path.clone().into_os_string());
        config_args.extend(os_args(&["--null", "--list", "--name-only"]));
        let names = nested_git_output(gitdir, &config_args, budget).map_err(|error| {
            error.replacen(&gitdir.display().to_string(), &top.display().to_string(), 1)
        })?;
        for key in names.split('\0').filter(|item| !item.is_empty()) {
            if key.to_lowercase().starts_with("include.")
                || key.to_lowercase().starts_with("includeif.")
            {
                return Err(nested_refuse(
                    top,
                    format!("repository config sets {key}, which could load configuration this check does not inspect"),
                ));
            }
        }
        let mut get_args = os_args(&["config", "--file"]);
        get_args.push(config_path.clone().into_os_string());
        get_args.extend(os_args(&["--get", "core.worktree"]));
        let worktree = nested_git_run(gitdir, &get_args, budget)?;
        if worktree.success {
            let raw = String::from_utf8_lossy(&worktree.stdout).trim().to_string();
            let raw_path = PathBuf::from(&raw);
            let target = if raw_path.is_absolute() {
                raw_path
            } else {
                gitdir.join(raw_path)
            };
            if !nested_inside(&target, root) {
                return Err(nested_refuse(
                    top,
                    format!(
                        "repository sets core.worktree outside the cache: {}",
                        nested_resolve(&target).display()
                    ),
                ));
            }
        } else if worktree.code != 1 {
            return Err(nested_refuse(
                top,
                format!(
                    "cannot read core.worktree: {}",
                    nested_git_detail(&worktree)
                ),
            ));
        }
    }
    for pointer_name in ["gitdir", "commondir"] {
        let pointer = gitdir.join(pointer_name);
        if !pointer.exists() {
            continue;
        }
        let target = match nested_read_pointer(&pointer) {
            Some(target) => target,
            None => {
                return Err(nested_refuse(
                    top,
                    format!("cannot inspect .git/{pointer_name} in {}", gitdir.display()),
                ));
            }
        };
        if !nested_inside(&target, root) {
            return Err(nested_refuse(
                top,
                format!(
                    "repository has a worktree registration outside the cache: {}",
                    nested_resolve(&target).display()
                ),
            ));
        }
        if pointer_name == "gitdir" && target.is_file() {
            if let Some(back) = nested_read_pointer(&target) {
                if !nested_inside(&back, root) {
                    return Err(nested_refuse(
                        top,
                        format!(
                            ".git file points to a repository directory outside the cache: {}",
                            nested_resolve(&back).display()
                        ),
                    ));
                }
            }
        }
    }
    nested_check_alternates(top, gitdir, root)?;
    let modules_root = gitdir.join("modules");
    if modules_root.is_dir() {
        let entries: Vec<PathBuf> = match std::fs::read_dir(&modules_root) {
            Ok(listing) => listing.flatten().map(|entry| entry.path()).collect(),
            Err(error) => {
                return Err(nested_refuse(
                    top,
                    format!("cannot inspect .git/modules: {error}"),
                ));
            }
        };
        if !entries.is_empty() {
            let mut gitdirs: Vec<PathBuf> = Vec::new();
            nested_module_gitdirs(top, &modules_root, root, &mut gitdirs)?;
            if gitdirs.is_empty() {
                let first = entries[0]
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                return Err(nested_refuse(
                    top,
                    format!("submodule repositories under .git/modules are not self-contained: {first} is not a well-formed repository directory"),
                ));
            }
            for sub in gitdirs {
                nested_check_contained(top, &sub, root, budget, seen)?;
            }
        }
    }
    let worktrees_root = gitdir.join("worktrees");
    if worktrees_root.is_dir() {
        if let Ok(listing) = std::fs::read_dir(&worktrees_root) {
            for entry in listing.flatten() {
                let admin = entry.path();
                if admin.is_dir() {
                    if !admin.join("gitdir").exists() {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        return Err(nested_refuse(
                            top,
                            format!("registered linked worktree {name} is not a well-formed worktree registration"),
                        ));
                    }
                    nested_check_contained(top, &admin, root, budget, seen)?;
                }
            }
        }
    }
    Ok(())
}

/// Judge one nested repository in a completed validation's
/// cache, as completed validation removal judges it: only
/// whether deleting it reaches outside the cache. The refusal
/// text is the oracle's.
fn judge_nested_git(
    dotgit: &Path,
    root: &Path,
    budget: &mut NestedGitBudget,
) -> std::result::Result<(), String> {
    use std::os::unix::fs::MetadataExt as _;
    let refuse = |condition: String| {
        format!(
            "cache directory contains nested Git metadata: {}: not provably disposable: {condition}",
            dotgit.display()
        )
    };
    let metadata = std::fs::symlink_metadata(dotgit)
        .map_err(|error| refuse(format!("cannot inspect .git: {error}")))?;
    let kind = metadata.file_type();
    if kind.is_symlink() {
        return Err(refuse(
            ".git is a symbolic link, not a repository directory".to_string(),
        ));
    }
    if kind.is_file() {
        // #1790: a .git file disposes only when its gitdir is self-contained.
        if let Some(target) = nested_read_pointer(dotgit) {
            if !nested_inside(&target, root) {
                return Err(refuse(format!(
                    ".git file points to a repository directory outside the cache: {}",
                    nested_resolve(&target).display()
                )));
            }
            if !target.is_dir() {
                return Err(refuse(format!(
                    ".git file points at {}, which is not a repository directory",
                    target.display()
                )));
            }
            let mut seen = std::collections::HashSet::new();
            nested_check_contained(dotgit, &target, root, budget, &mut seen)?;
            let _ = nested_git_run(
                &target,
                &os_args(&["rev-parse", "-q", "--verify", "HEAD^{commit}"]),
                budget,
            )?;
            return Ok(());
        }
        return Err(refuse(
            ".git is a file, not a repository directory (a linked worktree or submodule pointer)"
                .to_string(),
        ));
    }
    if !kind.is_dir() {
        return Err(refuse(".git is not a directory".to_string()));
    }
    let located = nested_git_run(
        dotgit,
        &os_args(&[
            "rev-parse",
            "--path-format=absolute",
            "--git-dir",
            "--git-common-dir",
        ]),
        budget,
    )?;
    if !located.success {
        return Err(refuse(format!(
            "not a well-formed Git repository: {}",
            nested_git_detail(&located)
        )));
    }
    let identity = (metadata.dev(), metadata.ino());
    {
        use std::os::unix::ffi::OsStrExt as _;
        for line in located.stdout.split(|byte| *byte == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() {
                continue;
            }
            let reported = PathBuf::from(std::ffi::OsStr::from_bytes(line));
            let same = std::fs::metadata(&reported)
                .map(|meta| (meta.dev(), meta.ino()) == identity)
                .unwrap_or(false);
            if !same {
                return Err(refuse(format!(
                    "Git reports repository directory {}, not this .git directory",
                    reported.display()
                )));
            }
        }
    }
    for config_name in ["config", "config.worktree"] {
        let config_path = dotgit.join(config_name);
        if config_name != "config" && !config_path.exists() {
            continue;
        }
        let mut config_args = os_args(&["config", "--file"]);
        config_args.push(config_path.clone().into_os_string());
        config_args.extend(os_args(&["--null", "--list", "--name-only"]));
        let names = nested_git_output(dotgit, &config_args, budget)?;
        let keys: std::collections::BTreeSet<&str> =
            names.split('\0').filter(|item| !item.is_empty()).collect();
        for key in keys {
            let lowered = key.to_lowercase();
            if lowered.starts_with("include.") || lowered.starts_with("includeif.") {
                return Err(refuse(format!(
                    "repository config sets {key}, which could load configuration this check does not inspect"
                )));
            }
            if lowered == "core.worktree" {
                return Err(refuse(
                    "repository config sets core.worktree, so its worktree may lie outside this cache"
                        .to_string(),
                ));
            }
        }
    }
    for (subdirectory, what) in [
        ("worktrees", "registered linked worktrees"),
        ("modules", "submodule repositories under .git/modules"),
    ] {
        let held: Vec<String> = match std::fs::read_dir(dotgit.join(subdirectory)) {
            Ok(listing) => {
                let mut names: Vec<String> = Vec::new();
                for entry in listing {
                    match entry {
                        Ok(entry) => names.push(entry.file_name().to_string_lossy().into_owned()),
                        Err(error) => {
                            return Err(refuse(format!(
                                "cannot inspect .git/{subdirectory}: {error}"
                            )));
                        }
                    }
                }
                names.sort();
                names
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                return Err(refuse(format!(
                    "cannot inspect .git/{subdirectory}: {error}"
                )));
            }
        };
        if !held.is_empty() {
            // #1790: self-contained submodule/linked-worktree registrations
            // dispose; any escape refuses and names the escaping path.
            let mut seen = std::collections::HashSet::new();
            nested_check_contained(dotgit, dotgit, root, budget, &mut seen)?;
            continue;
        }
        let _ = what;
    }
    nested_check_alternates(dotgit, dotgit, root)?;
    let _head = nested_git_run(
        dotgit,
        &os_args(&["rev-parse", "-q", "--verify", "HEAD^{commit}"]),
        budget,
    )?;
    Ok(())
}

/// The outcome of judging a completed validation cache's
/// nested repositories: clean, the first refusal, or the wall
/// deadline expiring mid-judgment (which the oracle publishes
/// as a partial root, never an error).
enum NestedJudgment {
    Clean,
    Refused(String),
    TimedOut,
}

/// Judge every nested repository a completed validation cache
/// contains, in the oracle's order; the first refusal wins. The
/// candidates are the root's verified relative paths, minus the
/// root itself, in path-part order.
fn judge_audited_nested(
    root: &Path,
    relatives: &[String],
    deadline: CensusBudget,
) -> NestedJudgment {
    let mut dotgits: Vec<PathBuf> = relatives
        .iter()
        .filter(|relative| {
            relative.as_str() != "."
                && Path::new(relative)
                    .file_name()
                    .is_some_and(|name| name == ".git")
        })
        .map(|relative| root.join(relative))
        .collect();
    dotgits.sort_by(|a, b| {
        let a_parts: Vec<String> = a
            .strip_prefix(root)
            .unwrap_or(a)
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect();
        let b_parts: Vec<String> = b
            .strip_prefix(root)
            .unwrap_or(b)
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect();
        a_parts.cmp(&b_parts)
    });
    if dotgits.is_empty() {
        return NestedJudgment::Clean;
    }
    let remaining = (deadline.cpu_limit - deadline.cpu_elapsed()).max(0.0);
    let mut budget = NestedGitBudget {
        total_seconds: remaining.min(900.0),
        spent_seconds: 0.0,
    };
    for dotgit in &dotgits {
        if deadline.expired().is_some() {
            return NestedJudgment::TimedOut;
        }
        if let Err(error) = judge_nested_git(dotgit, root, &mut budget) {
            if deadline.expired().is_some() {
                return NestedJudgment::TimedOut;
            }
            return NestedJudgment::Refused(error);
        }
    }
    NestedJudgment::Clean
}

#[cfg(test)]
mod nested_git_tests {
    use super::{
        judge_nested_git, nested_git_run, nested_git_seams, NestedGitBudget, NestedGitRun,
    };
    use std::cell::Cell;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    fn git(cwd: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-c")
            .arg("protocol.file.allow=always")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?} in {cwd:?}");
    }

    fn commit(cwd: &Path, file: &str) {
        std::fs::write(cwd.join(file), "x\n").unwrap();
        git(cwd, &["add", file]);
        git(
            cwd,
            &[
                "-c",
                "user.email=t@e.invalid",
                "-c",
                "user.name=T",
                "commit",
                "-q",
                "-m",
                "c",
            ],
        );
    }

    fn fixture(base: &Path) -> (PathBuf, PathBuf) {
        let cache = base.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        let leaf = base.join("leaf-src");
        std::fs::create_dir_all(&leaf).unwrap();
        git(&leaf, &["init", "-q", "-b", "main"]);
        commit(&leaf, "leaf.txt");
        let lib = base.join("lib-src");
        std::fs::create_dir_all(&lib).unwrap();
        git(&lib, &["init", "-q", "-b", "main"]);
        commit(&lib, "lib.txt");
        git(
            &lib,
            &[
                "submodule",
                "add",
                "-q",
                leaf.to_str().unwrap(),
                "third_party",
            ],
        );
        git(
            &lib,
            &[
                "-c",
                "user.email=t@e.invalid",
                "-c",
                "user.name=T",
                "commit",
                "-q",
                "-m",
                "sub",
            ],
        );
        let repo = cache.join("fixture");
        git(
            base,
            &["clone", "-q", lib.to_str().unwrap(), repo.to_str().unwrap()],
        );
        git(&repo, &["submodule", "update", "-q", "--init"]);
        (cache, repo)
    }

    fn judge(repo: &Path, cache: &Path) -> Result<(), String> {
        let mut budget = NestedGitBudget {
            total_seconds: 60.0,
            spent_seconds: 0.0,
        };
        judge_nested_git(&repo.join(".git"), cache, &mut budget)
    }

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("wrkslots-nested-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn self_contained_submodule_is_disposable() {
        let base = temp("contained");
        let (cache, repo) = fixture(&base);
        assert!(repo.join(".git/modules/third_party").is_dir());
        assert!(judge(&repo, &cache).is_ok());
        let mut budget = NestedGitBudget {
            total_seconds: 60.0,
            spent_seconds: 0.0,
        };
        assert!(judge_nested_git(&repo.join("third_party/.git"), &cache, &mut budget).is_ok());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn submodule_gitdir_outside_refuses() {
        let base = temp("gitdir-out");
        let (cache, repo) = fixture(&base);
        let outside = base.join("outside-gitdir");
        std::fs::rename(repo.join(".git/modules/third_party"), &outside).unwrap();
        std::os::unix::fs::symlink(&outside, repo.join(".git/modules/third_party")).unwrap();
        let error = judge(&repo, &cache).unwrap_err();
        assert!(error.contains(&outside.display().to_string()), "{error}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn linked_worktree_outside_refuses() {
        let base = temp("worktree-out");
        let (cache, repo) = fixture(&base);
        let outside = base.join("outside-worktree");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "linked",
                outside.to_str().unwrap(),
            ],
        );
        let error = judge(&repo, &cache).unwrap_err();
        assert!(error.contains(&outside.display().to_string()), "{error}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn alternates_outside_refuses() {
        let base = temp("alternates-out");
        let (cache, repo) = fixture(&base);
        let outside = base.join("outside-objects");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(
            repo.join(".git/objects/info/alternates"),
            format!("{}\n", outside.display()),
        )
        .unwrap();
        let error = judge(&repo, &cache).unwrap_err();
        assert!(error.contains(&outside.display().to_string()), "{error}");
        let _ = std::fs::remove_dir_all(&base);
    }

    // #2754: a running Git child's CPU counts toward the command's allowance through the live
    // reading. A stand-in for Git that waits and burns no CPU, this thread's own CPU held at
    // 0.0 and an injected live reading make that reading alone decide; no verdict depends on
    // real CPU or wall time.

    /// Installs the stand-in program and the readings on this thread; clears them on drop.
    struct Seams;

    impl Seams {
        fn install(program: &Path, live: impl FnMut(u32) -> Option<f64> + 'static) -> Self {
            nested_git_seams::PROGRAM.with(|slot| {
                *slot.borrow_mut() = Some(stand_in_command(program));
            });
            nested_git_seams::OWN_CPU.with(|slot| slot.set(Some(0.0)));
            nested_git_seams::LIVE_CPU.with(|slot| *slot.borrow_mut() = Some(Box::new(live)));
            Seams
        }
    }

    impl Drop for Seams {
        fn drop(&mut self) {
            nested_git_seams::PROGRAM.with(|slot| *slot.borrow_mut() = None);
            nested_git_seams::OWN_CPU.with(|slot| slot.set(None));
            nested_git_seams::LIVE_CPU.with(|slot| *slot.borrow_mut() = None);
        }
    }

    /// A stand-in for Git: a shell script, run through `/bin/sh` and never executed itself
    /// (#2792), so a fork on another test thread that still holds it open for writing cannot
    /// make the start fail with ETXTBSY.
    fn stand_in_git(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join("git");
        std::fs::write(&path, format!("{body}\n")).unwrap();
        path
    }

    /// How a written script is started: its interpreter, then the script (#2792).
    fn stand_in_command(script: &Path) -> (std::ffi::OsString, Vec<std::ffi::OsString>) {
        (
            std::ffi::OsString::from("/bin/sh"),
            vec![script.as_os_str().to_owned()],
        )
    }

    /// #2792: the race that made a written stand-in fail with "Text file busy", forced
    /// deterministically. A fork on another test thread keeps the descriptor it inherited, so the
    /// fresh script stays open for writing until that child's own exec. Here a child holds the
    /// script open for writing the same way (as its standard output), with no raw descriptors
    /// and no sleeps: it waits on a pipe and ends when the pipe closes. While it holds the script,
    /// executing the script itself fails with ETXTBSY, and starting it through its interpreter
    /// does not.
    #[test]
    fn a_stand_in_started_through_its_interpreter_survives_a_writer_holding_it_open() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = temp("etxtbsy-race");
        let script = dir.join("stand-in");
        std::fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let writer = std::fs::OpenOptions::new()
            .append(true)
            .open(&script)
            .unwrap();
        let mut holder = std::process::Command::new("/bin/sh")
            .args(["-c", "read line"])
            .stdin(std::process::Stdio::piped())
            .stdout(writer)
            .spawn()
            .unwrap();
        let direct = std::process::Command::new(&script).status();
        let (program, leading) = stand_in_command(&script);
        let interpreted = std::process::Command::new(program).args(leading).status();
        drop(holder.stdin.take());
        holder.wait().unwrap();
        let error = direct.expect_err("executing the held script itself fails");
        assert_eq!(error.raw_os_error(), Some(libc::ETXTBSY), "{error}");
        let interpreted = interpreted.expect("the interpreter starts the held script");
        assert!(interpreted.success(), "{interpreted:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn run_stand_in(dir: &Path) -> Result<NestedGitRun, String> {
        let mut budget = NestedGitBudget {
            total_seconds: 10.0,
            spent_seconds: 0.0,
        };
        nested_git_run(
            &dir.join(".git"),
            &[std::ffi::OsString::from("rev-parse")],
            &mut budget,
        )
    }

    #[test]
    fn a_live_git_reading_at_the_allowance_refuses_the_command() {
        let dir = temp("live-at-allowance");
        let release = dir.join("release");
        // Ends on its own only when released. The reading releases it at read 200, a hang
        // guard: an allowance that counts the reading kills it at the first read, and one
        // that ignores it lets the command succeed instead of waiting for the wall backstop.
        let program = stand_in_git(
            &dir,
            &format!(
                "while [ ! -e '{}' ]; do sleep 0.01; done",
                release.display()
            ),
        );
        let reads = Rc::new(Cell::new(0_usize));
        let counted = Rc::clone(&reads);
        let seams = Seams::install(&program, move |_pid| {
            counted.set(counted.get() + 1);
            if counted.get() == 200 {
                std::fs::write(&release, b"").unwrap();
            }
            Some(10.0)
        });
        let result = run_stand_in(&dir);
        drop(seams);
        let error = result.err().expect("the allowance refuses the command");
        assert!(
            error.contains("did not finish within 10 CPU seconds"),
            "{error}"
        );
        assert_eq!(reads.get(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_live_git_reading_just_under_the_allowance_lets_the_command_finish() {
        let dir = temp("live-under-allowance");
        let release = dir.join("release");
        // Waits until the first live reading has been taken, then succeeds.
        let program = stand_in_git(
            &dir,
            &format!(
                "while [ ! -e '{}' ]; do sleep 0.01; done",
                release.display()
            ),
        );
        let reads = Rc::new(Cell::new(0_usize));
        let counted = Rc::clone(&reads);
        let seams = Seams::install(&program, move |_pid| {
            counted.set(counted.get() + 1);
            if counted.get() == 1 {
                std::fs::write(&release, b"").unwrap();
            }
            Some(9.99)
        });
        let result = run_stand_in(&dir);
        drop(seams);
        let run = result.expect("a reading under the allowance lets the command finish");
        assert!(run.success, "code {}", run.code);
        assert!(reads.get() >= 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Resolve the census state path like `_audit_cache_state_path`.
/// Explicit-path violations are whole-audit refusals; default-home
/// failures only make the accounting unavailable.
fn census_state_path(cfg: &Cfg, explicit: Option<&str>) -> Result<PathBuf> {
    if let Some(raw) = explicit {
        let candidate = PathBuf::from(raw);
        let normalized = PathBuf::from(normalize_absolute(&candidate));
        if !candidate.is_absolute()
            || candidate
                .components()
                .any(|part| part == std::path::Component::ParentDir)
            || normalized != candidate
        {
            return Err(
                "--cache-census-state must be a canonical absolute path without '..'".to_string(),
            );
        }
        if crate::active_state::within_managed_trees(cfg, &candidate) {
            return Err(
                "audit cache census state must be outside the managed project tree".to_string(),
            );
        }
        let parent = candidate.parent().unwrap_or(Path::new("/"));
        let resolved = std::fs::canonicalize(parent).map_err(|error| {
            format!(
                "audit cache census state parent must already exist: {}: {error}",
                parent.display()
            )
        })?;
        if resolved != parent || crate::active_state::within_managed_trees(cfg, &resolved) {
            return Err(
                "audit cache census state parent must be symlink-free and outside the managed project tree".to_string(),
            );
        }
        return Ok(candidate);
    }
    Err("default census state path is resolved by the census driver".to_string())
}

fn normalize_absolute(path: &Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    for part in path.components() {
        match part {
            std::path::Component::RootDir => {}
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                parts.pop();
            }
            other => parts.push(other.as_os_str().to_string_lossy().into_owned()),
        }
    }
    format!("/{}", parts.join("/"))
}

/// The default project-keyed state path below XDG_CACHE_HOME or
/// ~/.cache, creating the symlink-free directory chain.
fn default_census_state_path(cfg: &Cfg) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let cache_home = match std::env::var_os("XDG_CACHE_HOME") {
        Some(value) => {
            let raw = PathBuf::from(value);
            if let Ok(rest) = raw.strip_prefix("~") {
                home.join(rest)
            } else {
                raw
            }
        }
        _ => home.join(".cache"),
    };
    if !cache_home.is_absolute() {
        return Err("XDG_CACHE_HOME must be absolute for audit cache state".to_string());
    }
    // Every existing component of the cache home itself must be a
    // real directory, like the oracle's nofollow chain.
    {
        let mut prefix = PathBuf::from("/");
        for part in cache_home.components() {
            prefix.push(part);
            match std::fs::symlink_metadata(&prefix) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() || !meta.is_dir() {
                        return Err(format!(
                            "audit cache home is unavailable: {}: not a symlink-free directory",
                            cache_home.display()
                        ));
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(error) => {
                    return Err(format!(
                        "audit cache home is unavailable: {}: {error}",
                        cache_home.display()
                    ))
                }
            }
        }
    }
    if crate::active_state::within_managed_trees(cfg, &cache_home) {
        return Err("audit cache home must be outside the managed project tree".to_string());
    }
    let mut parent = cache_home.clone();
    for component in ["wrkslots", "audit-cache"] {
        parent.push(component);
        match std::fs::create_dir(&parent) {
            Ok(()) => {
                let _ = std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(format!(
                    "audit cache home is unavailable: {}: {error}",
                    cache_home.display()
                ))
            }
        }
        let meta = std::fs::symlink_metadata(&parent)
            .map_err(|error| format!("cannot prepare audit cache state directory: {error}"))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(format!(
                "audit cache home is unavailable: {}: not a symlink-free directory",
                cache_home.display()
            ));
        }
    }
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(cfg.root.to_string_lossy().as_bytes());
    let project: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(parent.join(format!("{project}.json")))
}

/// Read or create the 32-byte owner-bound census key beside the
/// state file, publishing it without replacing a concurrent key.
fn establish_census_key(state_path: &Path) -> Result<Vec<u8>> {
    use std::io::Write as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
    let parent = state_path.parent().unwrap_or(Path::new("/"));
    let key_path = parent.join(format!(
        "{}.key",
        state_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    ));
    let euid = std::fs::metadata("/proc/self")
        .map(|meta| meta.uid())
        .unwrap_or(0);
    let read_key = |path: &Path| -> Result<Vec<u8>> {
        let meta = std::fs::symlink_metadata(path)
            .map_err(|error| format!("cannot read census key {}: {error}", path.display()))?;
        if !meta.is_file()
            || meta.file_type().is_symlink()
            || meta.uid() != euid
            || meta.nlink() != 1
            || meta.permissions().mode() & 0o7777 != 0o600
            || meta.len() != 32
        {
            return Err(
                "audit cache census key must be one owner-bound 0600 regular file of exactly 32 bytes"
                    .to_string(),
            );
        }
        let contents = std::fs::read(path)
            .map_err(|error| format!("cannot read census key {}: {error}", path.display()))?;
        if contents.len() != 32 {
            return Err("audit cache census key must contain exactly 32 bytes".to_string());
        }
        Ok(contents)
    };
    if key_path.exists() {
        return read_key(&key_path);
    }
    // A per-process candidate plus a no-replace hard-link publish
    // gives the same single-winner key without a shared lock file.
    let candidate = parent.join(format!(
        ".{}.key.pending-{}",
        state_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::process::id()
    ));
    let mut options = std::fs::OpenOptions::new();
    options
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    let mut file = options
        .open(&candidate)
        .map_err(|error| format!("cannot create census key candidate: {error}"))?;
    // A pre-existing candidate is validated before it is truncated.
    {
        let meta = file
            .metadata()
            .map_err(|error| format!("cannot read census key candidate: {error}"))?;
        if !meta.is_file()
            || meta.uid() != euid
            || meta.nlink() != 1
            || meta.permissions().mode() & 0o7777 != 0o600
            || meta.len() > 32
        {
            return Err(
                "audit cache census key candidate must be one owner-bound 0600 regular file of at most 32 bytes"
                    .to_string(),
            );
        }
    }
    if key_path.exists() {
        let _ = std::fs::remove_file(&candidate);
        return read_key(&key_path);
    }
    file.set_len(0)
        .map_err(|error| format!("cannot create census key candidate: {error}"))?;
    let mut generated = vec![0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut source| std::io::Read::read_exact(&mut source, &mut generated))
        .map_err(|error| format!("cannot generate census key: {error}"))?;
    file.write_all(&generated)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("cannot create census key candidate: {error}"))?;
    match std::fs::hard_link(&candidate, &key_path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(format!("cannot publish census key: {error}")),
    }
    let _ = std::fs::remove_file(&candidate);
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    read_key(&key_path)
}

/// The census state envelope's HMAC-SHA256 over the canonical
/// (sorted, compact, ASCII) encoding of the payload without the
/// `hmac_sha256` member: the Python `_audit_cache_state_mac`.
fn cache_state_mac(key: &[u8], payload: &Value) -> String {
    use sha2::Digest as _;
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&sha2::Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let text = crate::canonical::canonical_json(payload).unwrap_or_default();
    let inner: Vec<u8> = block
        .iter()
        .map(|byte| byte ^ 0x36)
        .chain(text.bytes())
        .collect();
    let inner_hash = sha2::Sha256::digest(&inner);
    let outer: Vec<u8> = block
        .iter()
        .map(|byte| byte ^ 0x5c)
        .chain(inner_hash.iter().copied())
        .collect();
    sha2::Sha256::digest(&outer)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

const CENSUS_STATE_LIMIT: usize = 64 * 1024 * 1024;

/// Read and authenticate persisted census state, exactly as
/// `_read_audit_cache_state`: anything malformed is simply
/// absent, never an audit failure.
fn read_census_state(state_path: &Path, key: &[u8], registry_revision: &str) -> Option<Value> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
    let file = options.open(state_path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > CENSUS_STATE_LIMIT as u64 {
        return None;
    }
    use std::io::Read as _;
    let mut contents = Vec::new();
    file.take((CENSUS_STATE_LIMIT + 1) as u64)
        .read_to_end(&mut contents)
        .ok()?;
    if contents.len() > CENSUS_STATE_LIMIT {
        return None;
    }
    let decoded: Value = serde_json::from_slice(&contents).ok()?;
    let mut envelope = decoded.as_object()?.clone();
    let mac = envelope.remove("hmac_sha256")?;
    let mac = mac.as_str()?;
    if mac.len() != 64
        || !mac
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return None;
    }
    let keys: BTreeSet<&str> = envelope.keys().map(String::as_str).collect();
    if keys != BTreeSet::from(["schema", "registry_revision", "roots", "next_subject"]) {
        return None;
    }
    if envelope.get("schema").and_then(Value::as_str) != Some("wrkslots-audit-cache-census/v6")
        || envelope.get("registry_revision").and_then(Value::as_str) != Some(registry_revision)
        || !envelope.get("roots").is_some_and(Value::is_object)
        || !(envelope
            .get("next_subject")
            .is_some_and(|value| value.is_null() || value.is_string()))
    {
        return None;
    }
    if cache_state_mac(key, &Value::Object(envelope.clone())) != mac {
        return None;
    }
    Some(Value::Object(envelope))
}

/// Persist the census state envelope and report failure exactly
/// as the oracle's census does.
fn write_census_state(state_path: &Path, key: &[u8], payload: &Value) -> Result<()> {
    use std::io::Write as _;
    fn depth(value: &Value) -> usize {
        match value {
            Value::Array(items) => 1 + items.iter().map(depth).max().unwrap_or(0),
            Value::Object(items) => 1 + items.values().map(depth).max().unwrap_or(0),
            _ => 0,
        }
    }
    if depth(payload) > 32 {
        return Err("audit cache census state exceeds its nesting bound".to_string());
    }
    let mut envelope = payload
        .as_object()
        .cloned()
        .ok_or_else(|| "audit cache census state cannot be safely encoded".to_string())?;
    envelope.insert(
        "hmac_sha256".to_string(),
        Value::String(cache_state_mac(key, payload)),
    );
    let encoded = crate::canonical::canonical_json(&Value::Object(envelope))
        .map_err(|_| "audit cache census state cannot be safely encoded".to_string())?;
    if encoded.len() > CENSUS_STATE_LIMIT {
        return Err(format!(
            "audit cache census state exceeds its {CENSUS_STATE_LIMIT}-byte safety bound"
        ));
    }
    let parent = state_path.parent().unwrap_or(Path::new("/"));
    let name = state_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temporary = parent.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| format!("{:032x}", duration.as_nanos()))
            .unwrap_or_default()
    ));
    let write = (|| -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
            options.custom_flags(libc::O_CLOEXEC);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(encoded.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, state_path)?;
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();
    if write.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    write.map_err(|error| error.to_string())
}

/// The mount identity of an open directory descriptor, from
/// /proc/self/fdinfo (`_fd_mount_id`).
pub(crate) fn fd_mount_id(fd: std::os::unix::io::RawFd) -> Option<i64> {
    let contents = std::fs::read_to_string(format!("/proc/self/fdinfo/{fd}")).ok()?;
    for line in contents.lines() {
        let (name, raw) = line.split_once(':')?;
        if name == "mnt_id" {
            return raw.trim().parse::<i64>().ok().filter(|value| *value > 0);
        }
    }
    None
}

/// Open one directory component without following a symlink
/// (`O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW`).
pub(crate) fn open_dir_component(
    parent: &std::fs::File,
    name: &std::ffi::OsStr,
) -> std::io::Result<std::fs::File> {
    use rustix::fs::{openat, OFlags};
    let fd = openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        rustix::fs::Mode::empty(),
    )?;
    Ok(std::fs::File::from(fd))
}

/// (device, inode, mount id, mtime ns, ctime ns) of an open
/// directory.
fn dir_file_identity(file: &std::fs::File) -> Result<(i64, i64, i64, i64, i64)> {
    use std::os::unix::fs::MetadataExt as _;
    use std::os::unix::io::AsRawFd as _;
    let meta = file
        .metadata()
        .map_err(|error| format!("cannot inspect cache directory: {error}"))?;
    let mount = fd_mount_id(file.as_raw_fd())
        .ok_or_else(|| "cannot determine mount identity for cache directory".to_string())?;
    Ok((
        meta.dev() as i64,
        meta.ino() as i64,
        mount,
        meta.mtime() * 1_000_000_000 + meta.mtime_nsec(),
        meta.ctime() * 1_000_000_000 + meta.ctime_nsec(),
    ))
}

/// Open an absolute directory through symlink-free components.
fn open_absolute_dir(path: &Path, label: &str) -> Result<std::fs::File> {
    use rustix::fs::{openat, OFlags, CWD};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let fd = openat(CWD, "/", flags, rustix::fs::Mode::empty())
        .map_err(|error| format!("cannot open {label}: {error}"))?;
    let mut current = std::fs::File::from(fd);
    for part in path.components() {
        if let std::path::Component::Normal(name) = part {
            current = open_dir_component(&current, name)
                .map_err(|error| format!("cannot open {label}: {error}"))?;
        }
    }
    Ok(current)
}

/// Clock ticks per second for /proc stat CPU fields.
fn clock_ticks_per_second() -> f64 {
    std::fs::read_to_string("/proc/self/stat")
        .map(|_| 100.0)
        .unwrap_or(100.0)
}

/// CPU ticks (utime + stime, plus children for self) from one stat text.
fn stat_cpu_ticks(text: &str, include_children: bool) -> Option<i64> {
    let fields: Vec<&str> = text.rsplit(')').next()?.split_whitespace().collect();
    let own: i64 = fields.get(11)?.parse::<i64>().ok()? + fields.get(12)?.parse::<i64>().ok()?;
    if !include_children {
        return Some(own);
    }
    let children: i64 =
        fields.get(13)?.parse::<i64>().ok()? + fields.get(14)?.parse::<i64>().ok()?;
    Some(own + children)
}

/// Own CPU plus reaped children (user + system) in seconds (#2219).
pub(crate) fn process_cpu_seconds() -> f64 {
    // Process CPU at nanosecond resolution; children from /proc ticks.
    let process = rustix::time::clock_gettime(rustix::time::ClockId::ProcessCPUTime);
    let own = process.tv_sec as f64 + process.tv_nsec as f64 / 1e9;
    let children = std::fs::read_to_string("/proc/self/stat")
        .ok()
        .and_then(|text| {
            let total = stat_cpu_ticks(&text, true)?;
            let own_ticks = stat_cpu_ticks(&text, false)?;
            Some((total - own_ticks) as f64 / clock_ticks_per_second())
        })
        .unwrap_or(0.0);
    own + children
}

/// Live CPU (user + system) of one running process, if readable.
fn live_pid_cpu_seconds(pid: u32) -> Option<f64> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let ticks = stat_cpu_ticks(&text, false)?;
    Some(ticks as f64 / clock_ticks_per_second())
}

fn wall_backstop_seconds(cpu_limit: f64) -> f64 {
    (10.0 * cpu_limit).max(300.0)
}

/// Cache-census CPU work budget plus wall hang backstop (#2219).
#[derive(Clone, Copy)]
struct CensusBudget {
    cpu_limit: f64,
    wall_limit: f64,
    cpu_started: f64,
    wall_started: std::time::Instant,
}

impl CensusBudget {
    fn start(cpu_seconds: f64) -> Self {
        Self {
            cpu_limit: cpu_seconds,
            wall_limit: wall_backstop_seconds(cpu_seconds),
            cpu_started: process_cpu_seconds(),
            wall_started: std::time::Instant::now(),
        }
    }

    fn cpu_elapsed(&self) -> f64 {
        (process_cpu_seconds() - self.cpu_started).max(0.0)
    }

    fn wall_elapsed(&self) -> f64 {
        self.wall_started.elapsed().as_secs_f64()
    }

    fn expired(&self) -> Option<&'static str> {
        if self.cpu_elapsed() >= self.cpu_limit {
            Some("cpu")
        } else if self.wall_elapsed() >= self.wall_limit {
            Some("wall")
        } else {
            None
        }
    }

    fn timeout_text(&self, operation: &str) -> String {
        if self.expired() == Some("wall") {
            format!(
                "cache census {operation} exceeded its wall-clock hang backstop of {} seconds (CPU {:.1} seconds, wall {:.1} seconds)",
                fmt_g(self.wall_limit),
                self.cpu_elapsed(),
                self.wall_elapsed()
            )
        } else {
            format!(
                "cache census {operation} exceeded its CPU work budget of {} seconds (CPU {:.1} seconds, wall {:.1} seconds)",
                fmt_g(self.cpu_limit),
                self.cpu_elapsed(),
                self.wall_elapsed()
            )
        }
    }
}

/// A census failure: refusal text, or the budget expired.
enum CensusFault {
    Refuse(String),
    Timeout(String),
}

fn check_deadline(deadline: CensusBudget) -> std::result::Result<(), CensusFault> {
    if deadline.expired().is_some() {
        return Err(CensusFault::Timeout(deadline.timeout_text("traversal")));
    }
    Ok(())
}

/// The shared census work budget, debited where work occurs.
struct WorkBudget {
    limit: i64,
    consumed: i64,
}

impl WorkBudget {
    fn remaining(&self) -> i64 {
        self.limit - self.consumed
    }
    fn debit(&mut self) -> std::result::Result<(), CensusFault> {
        if self.remaining() <= 0 {
            return Err(CensusFault::Refuse(
                "cache census attempted work after exhausting its budget".to_string(),
            ));
        }
        self.consumed += 1;
        Ok(())
    }
}

/// Open a cache-root-relative directory through the checkout and
/// cache-root identities, as `_open_audit_cache_relative` opens
/// it, and return its descriptor, metadata, and mount identity.
fn open_cache_relative(
    cache: &CacheRoot,
    root_identity: &[i64; 5],
    relative: &str,
    deadline: CensusBudget,
) -> std::result::Result<(std::fs::File, std::fs::Metadata, i64), CensusFault> {
    use std::os::unix::fs::MetadataExt as _;
    let relative_path = Path::new(relative);
    let cache_parts: Vec<std::ffi::OsString> = match cache.path.strip_prefix(&cache.checkout_root) {
        Ok(rest) => rest
            .components()
            .map(|part| part.as_os_str().to_os_string())
            .collect(),
        Err(_) => {
            return Err(CensusFault::Refuse(format!(
                "cache census root escapes its checkout: {}",
                cache.path.display()
            )))
        }
    };
    if cache_parts.is_empty() {
        return Err(CensusFault::Refuse(
            "cache census root must be below its checkout".to_string(),
        ));
    }
    let mut current =
        open_absolute_dir(&cache.checkout_root, "cache census checkout").map_err(|error| {
            CensusFault::Refuse(format!(
                "cannot bind cache census checkout {}: {error}",
                cache.checkout_root.display()
            ))
        })?;
    check_deadline(deadline)?;
    let checkout = dir_file_identity(&current).map_err(CensusFault::Refuse)?;
    if (checkout.0, checkout.1, checkout.2)
        != (
            cache.checkout_dev as i64,
            cache.checkout_ino as i64,
            cache.checkout_mount,
        )
    {
        return Err(CensusFault::Refuse(format!(
            "cache census checkout identity changed: {}",
            cache.checkout_root.display()
        )));
    }
    let mut current_path = cache.checkout_root.clone();
    let mut meta = current
        .metadata()
        .map_err(|error| CensusFault::Refuse(format!("cannot inspect cache entry: {error}")))?;
    let mut mount = checkout.2;
    let mut at_root = false;
    let parts: Vec<std::ffi::OsString> = cache_parts
        .iter()
        .cloned()
        .chain(
            relative_path
                .components()
                .map(|part| part.as_os_str().to_os_string()),
        )
        .collect();
    for (index, part) in parts.iter().enumerate() {
        current_path.push(part);
        check_deadline(deadline)?;
        let child = open_dir_component(&current, part).map_err(|error| {
            CensusFault::Refuse(if at_root {
                format!(
                    "cannot inspect cache entry {}: {error}",
                    current_path.display()
                )
            } else {
                error.to_string()
            })
        })?;
        let child_meta = child
            .metadata()
            .map_err(|error| CensusFault::Refuse(error.to_string()))?;
        let child_mount = fd_mount_id(child.as_raw_fd())
            .ok_or_else(|| CensusFault::Refuse("cannot determine mount identity".to_string()))?;
        if child_meta.dev() as i64 != cache.checkout_dev as i64
            || child_mount != cache.checkout_mount
        {
            return Err(CensusFault::Refuse(format!(
                "cache census crossed a filesystem boundary: {}",
                current_path.display()
            )));
        }
        current = child;
        meta = child_meta;
        mount = child_mount;
        if index + 1 == cache_parts.len() {
            let actual = (
                meta.dev() as i64,
                meta.ino() as i64,
                mount,
                meta.mtime() * 1_000_000_000 + meta.mtime_nsec(),
                meta.ctime() * 1_000_000_000 + meta.ctime_nsec(),
            );
            if [actual.0, actual.1, actual.2, actual.3, actual.4] != *root_identity {
                return Err(CensusFault::Refuse(format!(
                    "cache census root identity changed: {}",
                    cache.path.display()
                )));
            }
            at_root = true;
        }
    }
    let _ = meta.mode();
    Ok((current, meta, mount))
}

use std::os::unix::io::AsRawFd as _;

/// A seekable directory stream positioned at a telldir cookie,
/// as `_audit_directory_stream` provides.
struct DirStream {
    dir: rustix::fs::Dir,
    label: String,
}

impl DirStream {
    fn open(
        dir: &std::fs::File,
        cursor: i64,
        label: String,
    ) -> std::result::Result<Self, CensusFault> {
        // The stream needs its own duplicated descriptor, like
        // the oracle's os.dup before fdopendir.
        let duplicate = rustix::io::dup(dir).map_err(|error| {
            CensusFault::Refuse(format!(
                "cannot open cache census cursor for {label}: {error}"
            ))
        })?;
        let mut stream = rustix::fs::Dir::new(duplicate).map_err(|error| {
            CensusFault::Refuse(format!(
                "cannot open cache census cursor for {label}: {error}"
            ))
        })?;
        if cursor != 0 {
            // Python's seekdir has no error channel; rustix's seek
            // is likewise infallible for a live directory stream.
            let _ = stream.seek(cursor);
        }
        Ok(Self { dir: stream, label })
    }

    /// The next (name bytes, telldir cursor) pair, or None at the
    /// end of the directory. The cursor is the offset of the
    /// following entry, so seekdir resumes there exactly.
    fn next_entry(&mut self) -> std::result::Result<Option<(Vec<u8>, i64)>, CensusFault> {
        match self.dir.read() {
            None => Ok(None),
            Some(Err(error)) => Err(CensusFault::Refuse(format!(
                "cannot read cache census directory {}: {error}",
                self.label
            ))),
            Some(Ok(entry)) => Ok(Some((
                entry.file_name().to_bytes().to_vec(),
                entry.offset(),
            ))),
        }
    }
}

/// A stored root record field read as a non-negative integer
/// (in-memory records are always well-typed; persisted ones are
/// validated before use).
fn root_int(root: &serde_json::Map<String, Value>, field: &str) -> i64 {
    root.get(field).and_then(Value::as_i64).unwrap_or(0)
}

fn set_root_int(root: &mut serde_json::Map<String, Value>, field: &str, value: i64) {
    root.insert(field.to_string(), Value::from(value));
}

/// The fresh root record `_new_audit_cache_root` stores.
fn new_root_record(cache: &CacheRoot, identity: &[i64; 5]) -> serde_json::Map<String, Value> {
    let mut root = serde_json::Map::new();
    root.insert(
        "path".to_string(),
        Value::String(cache.path.to_string_lossy().into_owned()),
    );
    root.insert(
        "identity".to_string(),
        Value::Array(identity.iter().map(|value| Value::from(*value)).collect()),
    );
    root.insert("phase".to_string(), Value::String("measure".to_string()));
    root.insert("bytes".to_string(), Value::from(0));
    root.insert("verify_bytes".to_string(), Value::from(0));
    root.insert(
        "pending".to_string(),
        Value::Array(vec![Value::String(".".to_string())]),
    );
    root.insert("current".to_string(), Value::Null);
    root.insert("status".to_string(), Value::String("partial".to_string()));
    for field in [
        "entries_visited",
        "directories_visited",
        "entries_verified",
        "directories_verified",
        "finalize_index",
        "finalize_entry_index",
        "directories_finalized",
        "entries_finalized",
    ] {
        root.insert(field.to_string(), Value::from(0));
    }
    root.insert("verified_directories".to_string(), Value::Array(Vec::new()));
    root.insert("verified_entries".to_string(), Value::Array(Vec::new()));
    root
}

/// The root key `_audit_cache_root_key` derives: sha256 of the
/// canonical encoding of path, checkout root, identity, and the
/// nested-Git policy when it is not plain refusal.
fn root_key(cache: &CacheRoot, identity: &[i64; 5]) -> String {
    use sha2::Digest as _;
    let mut value = serde_json::Map::new();
    value.insert(
        "path".to_string(),
        Value::String(cache.path.to_string_lossy().into_owned()),
    );
    value.insert(
        "checkout_root".to_string(),
        Value::String(cache.checkout_root.to_string_lossy().into_owned()),
    );
    value.insert(
        "identity".to_string(),
        Value::Array(identity.iter().map(|item| Value::from(*item)).collect()),
    );
    if cache.validation_complete {
        value.insert(
            "nested_git".to_string(),
            Value::String("validation-complete".to_string()),
        );
    }
    let digest = sha2::Sha256::digest(
        crate::canonical::canonical_json(&Value::Object(value))
            .unwrap_or_default()
            .as_bytes(),
    );
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Whether a stored value is an integer (booleans are not).
fn is_int(value: &Value) -> bool {
    value.as_i64().is_some() || value.as_u64().is_some()
}

/// Whether a stored value is a non-negative integer.
fn is_nonneg_int(value: &Value) -> bool {
    value.as_i64().is_some_and(|n| n >= 0) || value.as_u64().is_some()
}

/// A canonical cache-relative path (`.` or a clean relative
/// path), as `_audit_cache_relative` accepts it.
fn audit_relative(value: &Value) -> Option<String> {
    let relative = value.as_str()?;
    if relative == "." {
        return Some(relative.to_string());
    }
    let path = Path::new(relative);
    if path.is_absolute() || relative.is_empty() {
        return None;
    }
    let mut rebuilt = String::new();
    for part in path.components() {
        match part {
            std::path::Component::Normal(name) => {
                if !rebuilt.is_empty() {
                    rebuilt.push('/');
                }
                rebuilt.push_str(&name.to_string_lossy());
            }
            _ => return None,
        }
    }
    if rebuilt != relative {
        return None;
    }
    Some(relative.to_string())
}

/// Why a stored root record cannot be reused: structurally
/// invalid (start fresh) or the validation allowance expired
/// (a subject error).
enum StoredRoot {
    Fresh,
    Refuse(String),
}

/// Validate one persisted root record as
/// `_validated_audit_cache_root` validates it.
fn validate_root_record(
    value: &serde_json::Map<String, Value>,
    cache: &CacheRoot,
    identity: &[i64; 5],
    deadline: CensusBudget,
) -> std::result::Result<serde_json::Map<String, Value>, StoredRoot> {
    let refuse_deadline = || -> std::result::Result<(), StoredRoot> {
        if deadline.expired().is_some() {
            return Err(StoredRoot::Refuse(deadline.timeout_text("root validation")));
        }
        Ok(())
    };
    refuse_deadline()?;
    let required: BTreeSet<&str> = [
        "path",
        "identity",
        "phase",
        "bytes",
        "verify_bytes",
        "pending",
        "current",
        "status",
        "entries_visited",
        "directories_visited",
        "entries_verified",
        "directories_verified",
        "verified_directories",
        "verified_entries",
        "finalize_index",
        "finalize_entry_index",
        "directories_finalized",
        "entries_finalized",
    ]
    .into_iter()
    .collect();
    let keys: BTreeSet<&str> = value.keys().map(String::as_str).collect();
    if keys != required {
        return Err(StoredRoot::Fresh);
    }
    if value.get("path").and_then(Value::as_str) != Some(cache.path.to_string_lossy().as_ref())
        || value
            .get("identity")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_i64).collect::<Vec<_>>())
            != Some(identity.to_vec())
    {
        return Err(StoredRoot::Fresh);
    }
    let phase = value.get("phase").and_then(Value::as_str).unwrap_or("");
    let status = value.get("status").and_then(Value::as_str).unwrap_or("");
    if !["measure", "verify", "finalize"].contains(&phase)
        || !["partial", "complete"].contains(&status)
    {
        return Err(StoredRoot::Fresh);
    }
    let int_fields = [
        "bytes",
        "verify_bytes",
        "entries_visited",
        "directories_visited",
        "entries_verified",
        "directories_verified",
        "finalize_index",
        "finalize_entry_index",
        "directories_finalized",
        "entries_finalized",
    ];
    for field in int_fields {
        match value.get(field) {
            Some(item)
                if is_int(item) && item.as_i64().is_none_or(|n| n >= 0)
                    || matches!(item, Value::Number(n) if n.as_u64().is_some()) => {}
            _ => return Err(StoredRoot::Fresh),
        }
        if let Some(item) = value.get(field) {
            if !is_int(item) {
                return Err(StoredRoot::Fresh);
            }
        }
    }
    let get = |field: &str| value.get(field).and_then(Value::as_i64).unwrap_or(0);
    let mut pending: Vec<Value> = Vec::new();
    let mut pending_seen: BTreeSet<String> = BTreeSet::new();
    let pending_raw = value
        .get("pending")
        .and_then(Value::as_array)
        .ok_or(StoredRoot::Fresh)?;
    for item in pending_raw {
        refuse_deadline()?;
        let relative = audit_relative(item).ok_or(StoredRoot::Fresh)?;
        if !pending_seen.insert(relative.clone()) {
            return Err(StoredRoot::Fresh);
        }
        pending.push(Value::String(relative));
    }
    let current: Value = match value.get("current") {
        Some(Value::Null) | None => Value::Null,
        Some(raw) => {
            let current = raw.as_object().ok_or(StoredRoot::Fresh)?;
            let keys: BTreeSet<&str> = current.keys().map(String::as_str).collect();
            if keys != BTreeSet::from(["path", "cursor", "identity"]) {
                return Err(StoredRoot::Fresh);
            }
            if audit_relative(current.get("path").unwrap_or(&Value::Null)).is_none() {
                return Err(StoredRoot::Fresh);
            }
            match current.get("cursor") {
                Some(item) if is_nonneg_int(item) => {}
                _ => return Err(StoredRoot::Fresh),
            }
            let items = current
                .get("identity")
                .and_then(Value::as_array)
                .ok_or(StoredRoot::Fresh)?;
            if items.len() != 4 || !items.iter().all(is_nonneg_int) {
                return Err(StoredRoot::Fresh);
            }
            Value::Object(current.clone())
        }
    };
    if phase == "measure"
        && (get("verify_bytes") != 0
            || get("entries_verified") != 0
            || get("directories_verified") != 0
            || value
                .get("verified_directories")
                .and_then(Value::as_array)
                .is_some_and(|items| !items.is_empty())
            || value
                .get("verified_entries")
                .and_then(Value::as_array)
                .is_some_and(|items| !items.is_empty())
            || get("finalize_index") != 0
            || get("finalize_entry_index") != 0
            || get("directories_finalized") != 0
            || get("entries_finalized") != 0)
    {
        return Err(StoredRoot::Fresh);
    }
    if phase == "verify" && get("directories_visited") < 1 {
        return Err(StoredRoot::Fresh);
    }
    let read_verified =
        |field: &str, identity_len: usize| -> std::result::Result<Vec<Value>, StoredRoot> {
            let mut entries = Vec::new();
            let mut seen: BTreeSet<String> = BTreeSet::new();
            for item in value
                .get(field)
                .and_then(Value::as_array)
                .ok_or(StoredRoot::Fresh)?
            {
                refuse_deadline()?;
                let entry = item.as_object().ok_or(StoredRoot::Fresh)?;
                let keys: BTreeSet<&str> = entry.keys().map(String::as_str).collect();
                if keys != BTreeSet::from(["path", "identity"]) {
                    return Err(StoredRoot::Fresh);
                }
                let relative = audit_relative(entry.get("path").unwrap_or(&Value::Null))
                    .ok_or(StoredRoot::Fresh)?;
                if !seen.insert(relative) {
                    return Err(StoredRoot::Fresh);
                }
                let items = entry
                    .get("identity")
                    .and_then(Value::as_array)
                    .ok_or(StoredRoot::Fresh)?;
                if items.len() != identity_len || !items.iter().all(is_int) {
                    return Err(StoredRoot::Fresh);
                }
                entries.push(item.clone());
            }
            Ok(entries)
        };
    let verified_directories = read_verified("verified_directories", 4)?;
    if verified_directories.len() as i64 != get("directories_verified") {
        return Err(StoredRoot::Fresh);
    }
    let verified_entries = read_verified("verified_entries", 7)?;
    if finalize_of(value, "finalize_index") > verified_directories.len() as i64
        || finalize_of(value, "finalize_entry_index") > verified_entries.len() as i64
    {
        return Err(StoredRoot::Fresh);
    }
    if phase != "finalize"
        && (get("finalize_index") != 0
            || get("finalize_entry_index") != 0
            || get("directories_finalized") != 0
            || get("entries_finalized") != 0)
    {
        return Err(StoredRoot::Fresh);
    }
    if phase == "finalize"
        && (!matches!(current, Value::Null)
            || !pending.is_empty()
            || value.get("bytes") != value.get("verify_bytes")
            || verified_directories.is_empty()
            || get("directories_finalized") != get("finalize_index")
            || get("entries_finalized") != get("finalize_entry_index"))
    {
        return Err(StoredRoot::Fresh);
    }
    if status == "complete"
        && (phase != "finalize"
            || !matches!(current, Value::Null)
            || !pending.is_empty()
            || value.get("bytes") != value.get("verify_bytes")
            || get("finalize_index") != verified_directories.len() as i64
            || get("directories_finalized") != verified_directories.len() as i64
            || get("finalize_entry_index") != verified_entries.len() as i64
            || get("entries_finalized") != verified_entries.len() as i64
            || verified_directories.is_empty())
    {
        return Err(StoredRoot::Fresh);
    }
    refuse_deadline()?;
    let mut root = value.clone();
    root.insert("pending".to_string(), Value::Array(pending));
    root.insert("current".to_string(), current);
    root.insert(
        "verified_directories".to_string(),
        Value::Array(verified_directories),
    );
    root.insert(
        "verified_entries".to_string(),
        Value::Array(verified_entries),
    );
    Ok(root)
}

fn join_relative(root: &Path, relative: &str) -> PathBuf {
    if relative == "." {
        root.to_path_buf()
    } else {
        root.join(relative)
    }
}

fn finalize_of(root: &serde_json::Map<String, Value>, field: &str) -> i64 {
    root.get(field).and_then(Value::as_i64).unwrap_or(0)
}

/// Judge a verified validation cache's nested repositories from
/// its verified paths, as `_judge_audited_nested_repositories`
/// judges them; Ok(None) when every one is disposable.
fn judge_verified_nested(
    cache: &CacheRoot,
    root: &serde_json::Map<String, Value>,
    deadline: CensusBudget,
) -> std::result::Result<Option<String>, CensusFault> {
    if !cache.validation_complete {
        return Ok(None);
    }
    let mut relatives: Vec<String> = Vec::new();
    for field in ["verified_directories", "verified_entries"] {
        if let Some(items) = root.get(field).and_then(Value::as_array) {
            for item in items {
                if let Some(path) = item
                    .get("path")
                    .and_then(Value::as_str)
                    .and_then(|path| audit_relative(&Value::String(path.to_string())))
                {
                    if path != "." && !relatives.contains(&path) {
                        relatives.push(path);
                    }
                }
            }
        }
    }
    match judge_audited_nested(&cache.path, &relatives, deadline) {
        NestedJudgment::Clean => Ok(None),
        NestedJudgment::Refused(error) => Ok(Some(error)),
        NestedJudgment::TimedOut => Err(CensusFault::Timeout(
            deadline.timeout_text("nested-Git judgment"),
        )),
    }
}

/// One bound root: its planned cache, exact identity, and the
/// working root record (which survives a persistence drop, as
/// the oracle's `root_items` entry does).
type BoundRoot = (CacheRoot, [i64; 5], serde_json::Map<String, Value>);

/// One bound census over every subject, resuming persisted
/// progress: the Rust `_audit_cache_census` (with its
/// `_audit_cache_census_bound` driver). Returns one measurement
/// per subject, in subject order.
fn census_bound(
    subjects: &[CensusSubject],
    request: &CensusRequest,
    registry_revision: &str,
    state_path: &Path,
    census_key: &[u8],
    mounts: &[(i64, PathBuf)],
) -> Vec<CacheMeasurement> {
    let stored = read_census_state(state_path, census_key, registry_revision);
    let stored_map = stored.as_ref().and_then(Value::as_object);
    let previous_roots: serde_json::Map<String, Value> = stored_map
        .and_then(|map| map.get("roots"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let planned_paths: BTreeSet<String> = subjects
        .iter()
        .flat_map(|subject| {
            subject
                .caches
                .iter()
                .map(|cache| cache.path.to_string_lossy().into_owned())
        })
        .collect();
    // Authenticated progress retained for subjects whose turn may
    // be deferred; retention is not validation evidence.
    let mut roots: serde_json::Map<String, Value> = serde_json::Map::new();
    let mut previous_keys_by_path: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (key, value) in &previous_roots {
        if let Some(path) = value.get("path").and_then(Value::as_str) {
            if planned_paths.contains(path) {
                roots.insert(key.clone(), value.clone());
                previous_keys_by_path
                    .entry(path.to_string())
                    .or_default()
                    .push(key.clone());
            }
        }
    }
    let deadline = CensusBudget::start(request.wall_seconds);
    let mut budget = WorkBudget {
        limit: request.work_limit,
        consumed: 0,
    };
    let binding_expired = |deadline: CensusBudget| -> String {
        format!(
            "{}; no cache total can be published within this allowance",
            deadline.timeout_text("root binding")
        )
    };
    let mut subject_errors: BTreeMap<String, String> = subjects
        .iter()
        .filter_map(|subject| {
            subject
                .error
                .clone()
                .map(|error| (subject.key.clone(), error))
        })
        .collect();
    // (subject key -> root keys), root records, and root results.
    let mut root_keys: BTreeMap<String, Vec<String>> = subjects
        .iter()
        .map(|subject| (subject.key.clone(), Vec::new()))
        .collect();
    let mut root_items: BTreeMap<String, BoundRoot> = BTreeMap::new();
    let mut root_results: BTreeMap<String, CacheMeasurement> = BTreeMap::new();
    let subject_caches: BTreeMap<String, Vec<CacheRoot>> = subjects
        .iter()
        .map(|subject| (subject.key.clone(), subject.caches.clone()))
        .collect();

    let bind_subject = |subject_key: &str,
                        roots: &mut serde_json::Map<String, Value>,
                        previous_keys_by_path: &mut BTreeMap<String, Vec<String>>,
                        root_keys: &mut BTreeMap<String, Vec<String>>,
                        root_items: &mut BTreeMap<String, BoundRoot>,
                        root_results: &mut BTreeMap<String, CacheMeasurement>,
                        subject_errors: &mut BTreeMap<String, String>| {
        let caches = subject_caches.get(subject_key).cloned().unwrap_or_default();
        let mut sorted = caches;
        sorted.sort_by(|a, b| a.path.to_string_lossy().cmp(&b.path.to_string_lossy()));
        let keys = root_keys.entry(subject_key.to_string()).or_default();
        for cache in &sorted {
            if deadline.expired().is_some() {
                subject_errors
                    .entry(subject_key.to_string())
                    .or_insert_with(|| binding_expired(deadline));
                break;
            }
            let identity = match bind_root_identity(cache, mounts, deadline) {
                Ok(identity) => identity,
                Err(CensusFault::Timeout(message)) => {
                    subject_errors
                        .entry(subject_key.to_string())
                        .or_insert(message);
                    break;
                }
                Err(CensusFault::Refuse(error)) => {
                    subject_errors
                        .entry(subject_key.to_string())
                        .or_insert(error);
                    continue;
                }
            };
            if deadline.expired().is_some() {
                subject_errors
                    .entry(subject_key.to_string())
                    .or_insert_with(|| binding_expired(deadline));
                break;
            }
            if let Some(obsolete) =
                previous_keys_by_path.remove(&cache.path.to_string_lossy().into_owned())
            {
                for key in obsolete {
                    roots.remove(&key);
                }
            }
            let Some(identity) = identity else { continue };
            let key = root_key(cache, &identity);
            if root_items.contains_key(&key) {
                keys.push(key);
                continue;
            }
            let raw = previous_roots.get(&key).and_then(Value::as_object);
            let record = match raw {
                Some(raw) => match validate_root_record(raw, cache, &identity, deadline) {
                    Ok(record) => record,
                    Err(StoredRoot::Fresh) => new_root_record(cache, &identity),
                    Err(StoredRoot::Refuse(error)) => {
                        subject_errors
                            .entry(subject_key.to_string())
                            .or_insert(error);
                        break;
                    }
                },
                None => new_root_record(cache, &identity),
            };
            if deadline.expired().is_some() {
                subject_errors
                    .entry(subject_key.to_string())
                    .or_insert_with(|| binding_expired(deadline));
                break;
            }
            keys.push(key.clone());
            let mut record = record;
            if record.get("phase").and_then(Value::as_str) == Some("finalize")
                && record.get("status").and_then(Value::as_str) != Some("complete")
            {
                // The final identity sweep must occur wholly in the
                // invocation that publishes completion.
                set_root_int(&mut record, "finalize_index", 0);
                set_root_int(&mut record, "finalize_entry_index", 0);
                set_root_int(&mut record, "directories_finalized", 0);
                set_root_int(&mut record, "entries_finalized", 0);
            }
            if record.get("status").and_then(Value::as_str) == Some("complete") {
                // Persisted completion never establishes current
                // deletion evidence by itself: re-verify first.
                record.insert("status".to_string(), Value::String("partial".to_string()));
                record.insert("phase".to_string(), Value::String("verify".to_string()));
                set_root_int(&mut record, "verify_bytes", 0);
                set_root_int(&mut record, "entries_verified", 0);
                set_root_int(&mut record, "directories_verified", 0);
                record.insert("verified_directories".to_string(), Value::Array(Vec::new()));
                record.insert("verified_entries".to_string(), Value::Array(Vec::new()));
                set_root_int(&mut record, "finalize_index", 0);
                set_root_int(&mut record, "finalize_entry_index", 0);
                set_root_int(&mut record, "directories_finalized", 0);
                set_root_int(&mut record, "entries_finalized", 0);
                record.insert(
                    "pending".to_string(),
                    Value::Array(vec![Value::String(".".to_string())]),
                );
                record.insert("current".to_string(), Value::Null);
            }
            roots.insert(key.clone(), Value::Object(record.clone()));
            root_results.insert(key.clone(), CacheMeasurement::partial());
            root_items.insert(key.clone(), (cache.clone(), identity, record));
        }
    };

    let advance = |key: &str,
                   finalize: bool,
                   budget: &mut WorkBudget,
                   roots: &mut serde_json::Map<String, Value>,
                   root_results: &mut BTreeMap<String, CacheMeasurement>,
                   root_items: &mut BTreeMap<String, BoundRoot>| {
        let (cache, identity, mut record) = root_items.get(key).cloned().expect("bound root");
        let outcome: std::result::Result<(), CensusFault> = (|| {
            let mut work = record.clone();
            if work.get("status").and_then(Value::as_str) != Some("complete") {
                resume_root(&cache, &identity, &mut work, budget, deadline, finalize)?;
            }
            if work.get("status").and_then(Value::as_str) == Some("complete") {
                if let Some(refusal) = judge_verified_nested(&cache, &work, deadline)? {
                    // The verified root stays staged; only its
                    // publication refuses.
                    root_results.insert(key.to_string(), CacheMeasurement::error(refusal));
                    record = work;
                    roots.insert(key.to_string(), Value::Object(record.clone()));
                    return Ok(());
                }
                root_results.insert(
                    key.to_string(),
                    CacheMeasurement::complete(root_int(&work, "bytes")),
                );
            } else {
                root_results.insert(key.to_string(), CacheMeasurement::partial());
            }
            record = work;
            roots.insert(key.to_string(), Value::Object(record.clone()));
            Ok(())
        })();
        if let Some(item) = root_items.get_mut(key) {
            item.2 = record.clone();
        }
        match outcome {
            Ok(()) => {}
            Err(CensusFault::Timeout(message)) => {
                if finalize {
                    record.insert("status".to_string(), Value::String("partial".to_string()));
                    if let Some(item) = root_items.get_mut(key) {
                        item.2 = record.clone();
                    }
                    roots.insert(key.to_string(), Value::Object(record));
                    root_results.insert(key.to_string(), CacheMeasurement::partial());
                } else {
                    roots.remove(key);
                    root_results.insert(
                        key.to_string(),
                        CacheMeasurement::error(format!(
                            "{message}; no cache total can be published within this allowance"
                        )),
                    );
                }
            }
            Err(CensusFault::Refuse(error)) => {
                roots.remove(key);
                root_results.insert(key.to_string(), CacheMeasurement::error(error));
            }
        }
    };

    // Subject scheduling: sorted order, rotated to the persisted
    // next subject, each staged before one final publication sweep.
    let mut ordered: Vec<String> = subjects.iter().map(|subject| subject.key.clone()).collect();
    ordered.sort();
    if let Some(next) = stored_map
        .and_then(|map| map.get("next_subject"))
        .and_then(Value::as_str)
    {
        if let Some(start) = ordered.iter().position(|key| key == next) {
            ordered.rotate_left(start);
        }
    }
    let mut next_subject: Option<String> = ordered.first().cloned();
    let mut attempted: BTreeSet<String> = BTreeSet::new();
    for (index, subject_key) in ordered.iter().enumerate() {
        if budget.remaining() <= 0 || deadline.expired().is_some() {
            break;
        }
        next_subject = Some(ordered[(index + 1) % ordered.len()].clone());
        if subject_errors.contains_key(subject_key)
            || subject_caches
                .get(subject_key)
                .is_some_and(|caches| caches.is_empty())
        {
            continue;
        }
        attempted.insert(subject_key.clone());
        bind_subject(
            subject_key,
            &mut roots,
            &mut previous_keys_by_path,
            &mut root_keys,
            &mut root_items,
            &mut root_results,
            &mut subject_errors,
        );
        let keys = root_keys.get(subject_key).cloned().unwrap_or_default();
        if subject_errors.contains_key(subject_key) || keys.is_empty() {
            continue;
        }
        for key in &keys {
            let phase = roots
                .get(key)
                .and_then(|root| root.get("phase"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if phase != "finalize" {
                advance(
                    key,
                    false,
                    &mut budget,
                    &mut roots,
                    &mut root_results,
                    &mut root_items,
                );
            }
            if root_results
                .get(key)
                .is_some_and(|result| result.error.is_some())
            {
                break;
            }
        }
        if keys.iter().any(|key| {
            root_results
                .get(key)
                .is_some_and(|result| result.error.is_some())
        }) {
            continue;
        }
        if keys.iter().any(|key| {
            root_items
                .get(key)
                .and_then(|item| item.2.get("phase"))
                .and_then(Value::as_str)
                != Some("finalize")
        }) {
            continue;
        }
        let required_work: i64 = keys
            .iter()
            .map(|key| {
                let root = root_items.get(key).map(|item| &item.2);
                let count = |field: &str| {
                    root.and_then(|root| root.get(field))
                        .and_then(Value::as_array)
                        .map(|items| items.len() as i64)
                        .unwrap_or(0)
                };
                count("verified_directories") + count("verified_entries")
            })
            .sum();
        if required_work > request.work_limit {
            subject_errors.insert(
                subject_key.clone(),
                format!(
                    "fresh cache finalization requires {required_work} work units for this subject, \
                     exceeding the fixed allowance of {}; no cache total can be published within this allowance",
                    request.work_limit
                ),
            );
            continue;
        }
        if required_work > budget.remaining() {
            // Reserve a full turn rather than retrying behind
            // other subjects.
            next_subject = Some(subject_key.clone());
            break;
        }
        let full_attempt = budget.consumed == 0;
        for key in &keys {
            advance(
                key,
                true,
                &mut budget,
                &mut roots,
                &mut root_results,
                &mut root_items,
            );
            if root_results
                .get(key)
                .is_some_and(|result| result.status != "complete")
            {
                break;
            }
        }
        let completed = keys.iter().all(|key| {
            root_results
                .get(key)
                .is_some_and(|result| result.status == "complete")
        }) && deadline.expired().is_none();
        if !completed {
            // Even roots which passed are only staged until this
            // subject's whole sweep passes together.
            for key in &keys {
                if let Some(item) = root_items.get_mut(key) {
                    item.2
                        .insert("status".to_string(), Value::String("partial".to_string()));
                }
                if let Some(root) = roots.get_mut(key).and_then(Value::as_object_mut) {
                    root.insert("status".to_string(), Value::String("partial".to_string()));
                }
                if root_results
                    .get(key)
                    .is_some_and(|result| result.error.is_none())
                {
                    root_results.insert(key.clone(), CacheMeasurement::partial());
                }
            }
            if keys.iter().any(|key| {
                root_results
                    .get(key)
                    .is_some_and(|result| result.error.is_some())
            }) {
                continue;
            }
            if full_attempt {
                subject_errors.insert(
                    subject_key.clone(),
                    format!(
                        "{}; no cache total can be published within this allowance",
                        deadline.timeout_text("fresh cache finalization")
                    ),
                );
            } else {
                next_subject = Some(subject_key.clone());
                break;
            }
        }
    }

    let payload = json!({
        "schema": "wrkslots-audit-cache-census/v6",
        "registry_revision": registry_revision,
        "roots": roots,
        "next_subject": next_subject,
    });
    if let Err(error) = write_census_state(state_path, census_key, &payload) {
        let error = if error.starts_with("cannot persist audit cache census:") {
            error
        } else {
            format!("cannot persist audit cache census: {error}")
        };
        for subject in subjects {
            if !subject.caches.is_empty() {
                subject_errors
                    .entry(subject.key.clone())
                    .or_insert_with(|| error.clone());
            }
        }
    }
    subjects
        .iter()
        .map(|subject| {
            if let Some(error) = subject_errors.get(&subject.key) {
                return CacheMeasurement::error(error.clone());
            }
            if !subject.caches.is_empty() && !attempted.contains(&subject.key) {
                return CacheMeasurement::partial();
            }
            let keys = root_keys.get(&subject.key).cloned().unwrap_or_default();
            let measurements: Vec<&CacheMeasurement> = keys
                .iter()
                .filter_map(|key| root_results.get(key))
                .collect();
            if let Some(item) = measurements.iter().find(|item| item.error.is_some()) {
                return CacheMeasurement::error(item.error.clone().unwrap_or_default());
            }
            if measurements.iter().any(|item| item.status != "complete") {
                return CacheMeasurement::partial();
            }
            CacheMeasurement::complete(
                measurements
                    .iter()
                    .map(|item| item.bytes.unwrap_or(0))
                    .sum(),
            )
        })
        .collect()
}

/// Run the census: establish the state store exactly as the
/// oracle establishes it (an unavailable store makes accounting
/// unavailable, never invented), then run the bound driver.
fn cache_census(
    cfg: &Cfg,
    subjects: &[CensusSubject],
    request: &CensusRequest,
    registry_revision: &str,
) -> Result<Vec<CacheMeasurement>> {
    if request.work_limit < 1 {
        return Err("--cache-work-limit must be positive".to_string());
    }
    if !request.wall_seconds.is_finite() || request.wall_seconds <= 0.0 {
        return Err("--cache-wall-seconds must be finite and positive".to_string());
    }
    let unavailable = |detail: String| -> Vec<CacheMeasurement> {
        subjects
            .iter()
            .map(|subject| {
                if let Some(error) = &subject.error {
                    CacheMeasurement::error(error.clone())
                } else if subject.caches.is_empty() {
                    CacheMeasurement::complete(0)
                } else {
                    CacheMeasurement::error(detail.clone())
                }
            })
            .collect()
    };
    if !subjects.iter().any(|subject| !subject.caches.is_empty()) {
        return Ok(subjects
            .iter()
            .map(|subject| match &subject.error {
                Some(error) => CacheMeasurement::error(error.clone()),
                None => CacheMeasurement::complete(0),
            })
            .collect());
    }
    let state_path = match &request.state {
        Some(raw) => census_state_path(cfg, Some(raw))?,
        None => match default_census_state_path(cfg) {
            Ok(path) => path,
            Err(error) => {
                return Ok(unavailable(format!(
                    "default audit cache storage is unavailable: {error}"
                )))
            }
        },
    };
    let parent = state_path.parent().unwrap_or(Path::new("/"));
    let parent_ok = std::fs::canonicalize(parent).is_ok_and(|resolved| {
        resolved == parent && !crate::active_state::within_managed_trees(cfg, &resolved)
    });
    if !parent_ok {
        return Ok(unavailable(
            "cannot establish authenticated audit cache census state: audit cache census state parent is unsafe"
                .to_string(),
        ));
    }
    let census_key = match establish_census_key(&state_path) {
        Ok(key) => key,
        Err(error) => {
            return Ok(unavailable(format!(
                "cannot establish authenticated audit cache census state: {error}"
            )))
        }
    };
    let mounts = match census_mounts() {
        Ok(mounts) => mounts,
        Err(error) => return Ok(unavailable(error)),
    };
    Ok(census_bound(
        subjects,
        request,
        registry_revision,
        &state_path,
        &census_key,
        &mounts,
    ))
}

fn bind_root_identity(
    cache: &CacheRoot,
    mounts: &[(i64, PathBuf)],
    deadline: CensusBudget,
) -> std::result::Result<Option<[i64; 5]>, CensusFault> {
    check_deadline(deadline)?;
    let (sender, receiver) = std::sync::mpsc::channel();
    let cache = cache.clone();
    let mounts = mounts.to_vec();
    std::thread::spawn(move || {
        let _ = sender.send(bind_root_identity_direct(&cache, &mounts));
    });
    loop {
        if deadline.expired().is_some() {
            return Err(CensusFault::Timeout(deadline.timeout_text("root binding")));
        }
        let remaining_wall = (deadline.wall_limit - deadline.wall_elapsed()).max(0.0);
        match receiver.recv_timeout(std::time::Duration::from_secs_f64(remaining_wall.min(0.05))) {
            Ok(Ok(identity)) => {
                check_deadline(deadline)?;
                return Ok(identity);
            }
            Ok(Err(error)) => return Err(CensusFault::Refuse(error)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(CensusFault::Refuse(
                    "cache census root-binding worker failed".to_string(),
                ))
            }
        }
    }
}

fn bind_root_identity_direct(
    cache: &CacheRoot,
    mounts: &[(i64, PathBuf)],
) -> std::result::Result<Option<[i64; 5]>, String> {
    // No symlink component below the checkout.
    if let Ok(relative) = cache.path.strip_prefix(&cache.checkout_root) {
        let mut current = cache.checkout_root.clone();
        for part in relative.components() {
            current.push(part.as_os_str());
            match std::fs::symlink_metadata(&current) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(format!(
                            "cache path crosses a symlink: {}",
                            current.display()
                        ));
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(format!(
                        "cannot inspect cache path path {}: {error}",
                        current.display()
                    ))
                }
            }
            if mounts.iter().any(|(_, point)| point == &current) {
                return Err(format!(
                    "cache path crosses a mount point: {}",
                    current.display()
                ));
            }
        }
        for (_, point) in mounts {
            if point != &cache.checkout_root
                && point.starts_with(&cache.checkout_root)
                && (cache.path.starts_with(point) || point.starts_with(&cache.path))
            {
                return Err(format!(
                    "cache path crosses or contains a mount point: {}",
                    point.display()
                ));
            }
        }
    }
    let checkout = open_absolute_dir(&cache.checkout_root, "managed root").map_err(|error| {
        format!(
            "cannot open managed root {}: {error}",
            cache.checkout_root.display()
        )
    })?;
    let checkout_id = dir_file_identity(&checkout).map_err(|error| {
        format!(
            "cannot open managed root {}: {error}",
            cache.checkout_root.display()
        )
    })?;
    if (checkout_id.0, checkout_id.1, checkout_id.2)
        != (
            cache.checkout_dev as i64,
            cache.checkout_ino as i64,
            cache.checkout_mount,
        )
    {
        return Err(format!(
            "cache path checkout identity changed before cleanup: {}",
            cache.checkout_root.display()
        ));
    }
    let relative = cache.path.strip_prefix(&cache.checkout_root).map_err(|_| {
        format!(
            "cache path escapes its managed root: {}",
            cache.path.display()
        )
    })?;
    let parts: Vec<std::ffi::OsString> = relative
        .components()
        .map(|part| part.as_os_str().to_os_string())
        .collect();
    if parts.is_empty() {
        return Err("cache path must not be the managed root".to_string());
    }
    let mut current = checkout;
    let mut current_path = cache.checkout_root.clone();
    for part in &parts[..parts.len() - 1] {
        current_path.push(part);
        let child = open_dir_component(&current, part).map_err(|error| {
            format!(
                "cannot safely open cache path parent for {}: {error}",
                cache.path.display()
            )
        })?;
        let child_mount = fd_mount_id(child.as_raw_fd())
            .ok_or_else(|| "cannot determine mount identity".to_string())?;
        if child_mount != checkout_id.2 {
            return Err(format!(
                "cache path crossed a mount point while opening {}",
                cache.path.display()
            ));
        }
        current = child;
    }
    let last = &parts[parts.len() - 1];
    let child = match open_dir_component(&current, last) {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "cannot safely open cache directory {}: {error}",
                cache.path.display()
            ))
        }
    };
    let child_mount = fd_mount_id(child.as_raw_fd())
        .ok_or_else(|| "cannot determine mount identity".to_string())?;
    if child_mount != checkout_id.2 {
        return Err(format!(
            "cache path crossed a mount point while opening {}",
            cache.path.display()
        ));
    }
    let identity = dir_file_identity(&child)?;
    Ok(Some([
        identity.0, identity.1, identity.2, identity.3, identity.4,
    ]))
}

/// fstatat without following a symlink.
fn stat_at(dir: &std::fs::File, name: &[u8]) -> std::io::Result<rustix::fs::Stat> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;
    rustix::fs::statat(
        dir,
        OsStr::from_bytes(name),
        rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
    )
    .map_err(std::io::Error::from)
}

/// Advance one root record through its phases, as
/// `_resume_audit_cache_root_unbounded` advances it; Ok(true)
/// when the root is complete.
fn resume_root(
    cache: &CacheRoot,
    identity: &[i64; 5],
    root: &mut serde_json::Map<String, Value>,
    budget: &mut WorkBudget,
    deadline: CensusBudget,
    finalize: bool,
) -> std::result::Result<bool, CensusFault> {
    use std::os::unix::ffi::OsStrExt as _;
    check_deadline(deadline)?;
    while budget.remaining() > 0 {
        if deadline.expired().is_some() {
            return Err(CensusFault::Timeout(deadline.timeout_text("traversal")));
        }
        let phase = root
            .get("phase")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        match phase.as_str() {
            "finalize" => {
                if !finalize {
                    return Ok(false);
                }
                let directories = root
                    .get("verified_directories")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let finalize_index = root_int(root, "finalize_index");
                if finalize_index < directories.len() as i64 {
                    let entry = &directories[finalize_index as usize];
                    let relative = audit_relative(entry.get("path").unwrap_or(&Value::Null))
                        .ok_or_else(|| {
                            CensusFault::Refuse(
                                "cache census verified directory path is not canonical".to_string(),
                            )
                        })?;
                    let expected: Vec<i64> = entry
                        .get("identity")
                        .and_then(Value::as_array)
                        .map(|items| items.iter().filter_map(Value::as_i64).collect())
                        .unwrap_or_default();
                    budget.debit()?;
                    let (dir, _meta, _mount) =
                        open_cache_relative(cache, identity, &relative, deadline)?;
                    let actual = dir_file_identity(&dir).map_err(CensusFault::Refuse)?;
                    if expected != vec![actual.0, actual.1, actual.3, actual.4] {
                        return Err(CensusFault::Refuse(format!(
                            "cache census directory changed before final publication: {}",
                            join_relative(&cache.path, &relative).display()
                        )));
                    }
                    set_root_int(root, "finalize_index", finalize_index + 1);
                    set_root_int(
                        root,
                        "directories_finalized",
                        root_int(root, "directories_finalized") + 1,
                    );
                    let entries_empty = root
                        .get("verified_entries")
                        .and_then(Value::as_array)
                        .is_some_and(|items| items.is_empty());
                    if finalize_index + 1 == directories.len() as i64 && entries_empty {
                        root.insert("status".to_string(), Value::String("complete".to_string()));
                        return Ok(true);
                    }
                    continue;
                }
                let entries = root
                    .get("verified_entries")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let entry_index = root_int(root, "finalize_entry_index");
                if entry_index >= entries.len() as i64 {
                    if directories.is_empty() {
                        return Err(CensusFault::Refuse(
                            "cache census finalization has no directories".to_string(),
                        ));
                    }
                    root.insert("status".to_string(), Value::String("complete".to_string()));
                    return Ok(true);
                }
                let entry = &entries[entry_index as usize];
                let relative = audit_relative(entry.get("path").unwrap_or(&Value::Null))
                    .ok_or_else(|| {
                        CensusFault::Refuse(
                            "cache census verified entry path is not canonical".to_string(),
                        )
                    })?;
                let candidate = join_relative(&cache.path, &relative);
                let relative_path = Path::new(&relative);
                let parent_relative = relative_path
                    .parent()
                    .map(|parent| {
                        if parent.as_os_str().is_empty() {
                            ".".to_string()
                        } else {
                            parent.to_string_lossy().into_owned()
                        }
                    })
                    .unwrap_or_else(|| ".".to_string());
                let name = relative_path
                    .file_name()
                    .map(|name| name.as_bytes().to_vec())
                    .unwrap_or_default();
                let expected: Vec<i64> = entry
                    .get("identity")
                    .and_then(Value::as_array)
                    .map(|items| items.iter().filter_map(Value::as_i64).collect())
                    .unwrap_or_default();
                budget.debit()?;
                let (parent_dir, _meta, _mount) =
                    open_cache_relative(cache, identity, &parent_relative, deadline)?;
                check_deadline(deadline)?;
                let stat = stat_at(&parent_dir, &name).map_err(|error| {
                    CensusFault::Refuse(format!(
                        "cache census entry changed before final publication: {}: {error}",
                        candidate.display()
                    ))
                })?;
                let actual = vec![
                    stat.st_dev as i64,
                    stat.st_ino as i64,
                    stat.st_mode as i64,
                    stat.st_size as i64,
                    stat.st_blocks as i64,
                    stat.st_mtime * 1_000_000_000 + stat.st_mtime_nsec as i64,
                    stat.st_ctime * 1_000_000_000 + stat.st_ctime_nsec as i64,
                ];
                if expected != actual {
                    return Err(CensusFault::Refuse(format!(
                        "cache census entry changed before final publication: {}",
                        candidate.display()
                    )));
                }
                set_root_int(root, "finalize_entry_index", entry_index + 1);
                set_root_int(
                    root,
                    "entries_finalized",
                    root_int(root, "entries_finalized") + 1,
                );
                if entry_index + 1 == entries.len() as i64 {
                    root.insert("status".to_string(), Value::String("complete".to_string()));
                    return Ok(true);
                }
            }
            "measure" | "verify" => {
                let verify = phase == "verify";
                let bytes_field = if verify { "verify_bytes" } else { "bytes" };
                let entries_field = if verify {
                    "entries_verified"
                } else {
                    "entries_visited"
                };
                let directories_field = if verify {
                    "directories_verified"
                } else {
                    "directories_visited"
                };
                if root.get("current").is_none_or(Value::is_null) {
                    let mut pending: Vec<String> = root
                        .get("pending")
                        .and_then(Value::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|item| item.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    if pending.is_empty() {
                        if !verify {
                            root.insert("phase".to_string(), Value::String("verify".to_string()));
                            set_root_int(root, "verify_bytes", 0);
                            set_root_int(root, "entries_verified", 0);
                            set_root_int(root, "directories_verified", 0);
                            root.insert(
                                "verified_directories".to_string(),
                                Value::Array(Vec::new()),
                            );
                            root.insert("verified_entries".to_string(), Value::Array(Vec::new()));
                            set_root_int(root, "finalize_index", 0);
                            set_root_int(root, "finalize_entry_index", 0);
                            set_root_int(root, "directories_finalized", 0);
                            set_root_int(root, "entries_finalized", 0);
                            root.insert(
                                "pending".to_string(),
                                Value::Array(vec![Value::String(".".to_string())]),
                            );
                            continue;
                        }
                        if root_int(root, "directories_verified") < 1 {
                            return Err(CensusFault::Refuse(
                                "cache census verification omitted its root directory".to_string(),
                            ));
                        }
                        let measured = root_int(root, "bytes");
                        let verified = root_int(root, "verify_bytes");
                        if measured != verified {
                            set_root_int(root, "bytes", verified);
                        }
                        root.insert("phase".to_string(), Value::String("finalize".to_string()));
                        set_root_int(root, "finalize_index", 0);
                        set_root_int(root, "finalize_entry_index", 0);
                        set_root_int(root, "directories_finalized", 0);
                        set_root_int(root, "entries_finalized", 0);
                        continue;
                    }
                    let relative = pending.pop().expect("pending checked non-empty");
                    root.insert(
                        "pending".to_string(),
                        Value::Array(
                            pending
                                .iter()
                                .map(|item| Value::String(item.clone()))
                                .collect(),
                        ),
                    );
                    let (dir, meta, _mount) =
                        open_cache_relative(cache, identity, &relative, deadline)?;
                    drop(dir);
                    use std::os::unix::fs::MetadataExt as _;
                    let current_bytes = root_int(root, bytes_field);
                    set_root_int(
                        root,
                        bytes_field,
                        current_bytes + (meta.blocks() * 512) as i64,
                    );
                    set_root_int(
                        root,
                        directories_field,
                        root_int(root, directories_field) + 1,
                    );
                    let dir_identity = [
                        meta.dev() as i64,
                        meta.ino() as i64,
                        meta.mtime() * 1_000_000_000 + meta.mtime_nsec(),
                        meta.ctime() * 1_000_000_000 + meta.ctime_nsec(),
                    ];
                    if verify {
                        let mut directories = root
                            .get("verified_directories")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        directories.push(json!({
                            "path": relative,
                            "identity": dir_identity,
                        }));
                        root.insert(
                            "verified_directories".to_string(),
                            Value::Array(directories),
                        );
                    }
                    root.insert(
                        "current".to_string(),
                        json!({
                            "path": relative,
                            "cursor": 0,
                            "identity": dir_identity,
                        }),
                    );
                }
                // Stream the current directory from its cursor.
                let current = root
                    .get("current")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                let relative = current
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or(".")
                    .to_string();
                let mut cursor = current.get("cursor").and_then(Value::as_i64).unwrap_or(0);
                if cursor < 0 {
                    return Err(CensusFault::Refuse(
                        "cache census current.cursor must be non-negative".to_string(),
                    ));
                }
                let expected: Vec<i64> = current
                    .get("identity")
                    .and_then(Value::as_array)
                    .map(|items| items.iter().filter_map(Value::as_i64).collect())
                    .unwrap_or_default();
                let (dir, _meta, _mount) =
                    open_cache_relative(cache, identity, &relative, deadline)?;
                let actual_dir = dir_file_identity(&dir).map_err(CensusFault::Refuse)?;
                if expected != vec![actual_dir.0, actual_dir.1, actual_dir.3, actual_dir.4] {
                    return Err(CensusFault::Refuse(format!(
                        "cache census directory changed while resuming: {}",
                        join_relative(&cache.path, &relative).display()
                    )));
                }
                let label = join_relative(&cache.path, &relative)
                    .to_string_lossy()
                    .into_owned();
                let mut stream = DirStream::open(&dir, cursor, label)?;
                let mut complete = false;
                while budget.remaining() > 0 {
                    if deadline.expired().is_some() {
                        return Err(CensusFault::Timeout(deadline.timeout_text("traversal")));
                    }
                    let Some((name, next_cursor)) = stream.next_entry()? else {
                        complete = true;
                        break;
                    };
                    cursor = next_cursor;
                    budget.debit()?;
                    if name == b"." || name == b".." {
                        continue;
                    }
                    let name_text = String::from_utf8_lossy(&name).into_owned();
                    if name_text == ".git" && !cache.validation_complete {
                        return Err(CensusFault::Refuse(format!(
                            "cache directory contains nested Git metadata: {}",
                            join_relative(&cache.path, &relative)
                                .join(&name_text)
                                .display()
                        )));
                    }
                    check_deadline(deadline)?;
                    let stat = match stat_at(&dir, &name) {
                        Ok(stat) => stat,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                        Err(error) => {
                            return Err(CensusFault::Refuse(format!(
                                "cannot inspect cache entry {}: {error}",
                                join_relative(&cache.path, &relative)
                                    .join(&name_text)
                                    .display()
                            )))
                        }
                    };
                    set_root_int(root, entries_field, root_int(root, entries_field) + 1);
                    let child_relative = if relative == "." {
                        name_text.clone()
                    } else {
                        format!("{relative}/{name_text}")
                    };
                    if stat.st_mode & libc::S_IFMT == libc::S_IFDIR {
                        let mut pending: Vec<Value> = root
                            .get("pending")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        pending.push(Value::String(child_relative));
                        root.insert("pending".to_string(), Value::Array(pending));
                    } else {
                        let current_bytes = root_int(root, bytes_field);
                        set_root_int(
                            root,
                            bytes_field,
                            current_bytes + stat.st_blocks as i64 * 512,
                        );
                        if verify {
                            let mut entries = root
                                .get("verified_entries")
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default();
                            entries.push(json!({
                                "path": child_relative,
                                "identity": [
                                    stat.st_dev as i64,
                                    stat.st_ino as i64,
                                    stat.st_mode as i64,
                                    stat.st_size as i64,
                                    stat.st_blocks as i64,
                                    stat.st_mtime * 1_000_000_000 + stat.st_mtime_nsec as i64,
                                    stat.st_ctime * 1_000_000_000 + stat.st_ctime_nsec as i64,
                                ],
                            }));
                            root.insert("verified_entries".to_string(), Value::Array(entries));
                        }
                    }
                }
                if !complete {
                    let mut current = current;
                    current.insert("cursor".to_string(), Value::from(cursor));
                    root.insert("current".to_string(), Value::Object(current));
                    return Ok(false);
                }
                root.insert("current".to_string(), Value::Null);
            }
            _ => {
                return Err(CensusFault::Refuse(format!(
                    "cache census has invalid phase {phase:?}"
                )))
            }
        }
    }
    Ok(false)
}
/// The record digest the oracle publishes: `_event_digest` of
/// `_record_to_obj` (the stored object, with `slot_type` defaulted).
fn record_digest(record: &Value) -> Result<String> {
    let mut obj = record.clone();
    if obj.get("slot_type").is_none() {
        obj.as_object_mut()
            .expect("record object")
            .insert("slot_type".to_string(), json!("agent"));
    }
    canonical_sha256(&obj).map_err(|error| error.to_string())
}

fn heartbeat_diagnosis(record: &Value) -> Result<(i64, bool)> {
    let stamp = record
        .get("heartbeat_at")
        .and_then(Value::as_str)
        .unwrap_or_default();
    parse_timestamp(stamp, "heartbeat_at")?;
    let parsed = chrono::DateTime::parse_from_rfc3339(stamp)
        .map_err(|error| format!("heartbeat timestamp is invalid: {error}"))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let age = now - parsed.timestamp();
    let ttl = record
        .get("heartbeat_ttl_seconds")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let age = age.max(0);
    Ok((age, age > ttl))
}

/// Doctor/status wording for one machine's validation-batch seal
/// (#1736), mirroring `_audit_validate_batch_seal_reason`.
fn audit_seal_reason(control: &Path, machine: &str) -> String {
    let path = control.join(format!("VALIDATE-BATCH-SEAL.{machine}.journal"));
    let root = control
        .parent()
        .map(|parent| parent.to_path_buf())
        .unwrap_or_default();
    let (state, pid, since, detail) = crate::ensure_states::seal_owner_liveness(&path, &root);
    match state.as_str() {
        "live" => format!(
            "validation-batch seal in progress (pid {}, since {}); the remove-validate-batch that owns it is still running",
            pid.unwrap_or_default(),
            since.unwrap_or_default()
        ),
        "dead" => "interrupted validation-batch seal requires wrkslots recover".to_string(),
        _ => format!(
            "validation-batch seal recorded; its owner cannot be proven dead here ({detail})"
        ),
    }
}

/// Journal and stray-registration overrides for one registered row,
/// in the oracle's order: an interrupted journal blocks the row,
/// then (for DELETABLE/BLOCKED rows with the directory present) stray
/// Git registrations block it too.
#[allow(clippy::too_many_arguments)]
fn apply_overrides(
    row: &mut Value,
    journals: &BTreeMap<String, ValidatedJournal>,
    strays: &BTreeMap<(String, String), Vec<String>>,
    slot: &str,
    slot_type: &str,
    slot_absent: bool,
    sealed_generation: Option<i64>,
    control: &Path,
    machine: &str,
) {
    if let Some(journal) = journals.get(slot) {
        let state_text = journal.state.replace('-', " ");
        let row_reasons = row
            .get_mut("reasons")
            .and_then(Value::as_array_mut)
            .expect("reasons list");
        row_reasons.insert(
            0,
            json!(format!(
                "interrupted {state_text} requires wrkslots recover"
            )),
        );
        row.as_object_mut()
            .expect("row object")
            .insert("verdict".to_string(), json!("BLOCKED"));
    }
    if let Some(sealed_generation) = sealed_generation {
        let active = row.get("generation").and_then(Value::as_i64).unwrap_or(0);
        let (reason, verdict) = if sealed_generation == active {
            (audit_seal_reason(control, machine), "BLOCKED")
        } else {
            (
                format!(
                    "validation-batch seal cannot be attributed to the active generation: sealed={sealed_generation} active={active}"
                ),
                "UNKNOWN",
            )
        };
        let row_reasons = row
            .get_mut("reasons")
            .and_then(Value::as_array_mut)
            .expect("reasons list");
        row_reasons.insert(0, json!(reason));
        row.as_object_mut()
            .expect("row object")
            .insert("verdict".to_string(), json!(verdict));
    }
    let verdict = row
        .get("verdict")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if matches!(verdict.as_str(), "DELETABLE" | "BLOCKED") && !slot_absent {
        if let Some(stray) = strays.get(&(slot_type.to_string(), slot.to_string())) {
            let row_reasons = row
                .get_mut("reasons")
                .and_then(Value::as_array_mut)
                .expect("reasons list");
            row_reasons.extend(stray.iter().map(|item| json!(item)));
            row.as_object_mut()
                .expect("row object")
                .insert("verdict".to_string(), json!("BLOCKED"));
        }
    }
}

/// The stable host identity (`/etc/machine-id`, then the D-Bus
/// machine id), like `_host_id`.
fn host_id() -> Result<String> {
    let mut failures: Vec<String> = Vec::new();
    for raw in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
        let path = Path::new(raw);
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let value = text.trim().to_string();
                if !value.is_empty() {
                    return Ok(value);
                }
                failures.push(format!("{raw}: empty"));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => failures.push(format!("{raw}: {error}")),
        }
    }
    let detail = if failures.is_empty() {
        String::new()
    } else {
        format!(" ({})", failures.join("; "))
    };
    Err(format!(
        "cannot establish the stable machine identity{detail}"
    ))
}

/// `_liveness_batch_diagnostic`: bound and flatten one diagnostic.
fn liveness_diagnostic(value: &str) -> String {
    let limit = 4096;
    let marker = " [truncated]";
    let excerpt: String = value.chars().take(limit).collect();
    let printable: String = excerpt
        .chars()
        .map(|c| {
            if c.is_control() || c == '\u{7f}' {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = printable.split_whitespace().collect::<Vec<_>>().join(" ");
    if value.chars().count() > limit || collapsed.len() > limit {
        let mut truncated: Vec<u8> = collapsed.as_bytes()[..limit - marker.len()].to_vec();
        while !std::str::from_utf8(&truncated).is_ok() {
            truncated.pop();
        }
        let text = String::from_utf8_lossy(&truncated).trim_end().to_string();
        return format!("{text}{marker}");
    }
    if collapsed.is_empty() {
        "no detail".to_string()
    } else {
        collapsed
    }
}

struct SystemdUnit {
    id: String,
    object_path: String,
    active_state: String,
    job_id: i64,
}

/// The user-manager unit listing, parsed from the same `busctl`
/// call the oracle makes.
fn systemd_units() -> Result<Vec<SystemdUnit>> {
    let output = std::process::Command::new("/usr/bin/busctl")
        .args([
            "--user",
            "--json=short",
            "call",
            "org.freedesktop.systemd1",
            "/org/freedesktop/systemd1",
            "org.freedesktop.systemd1.Manager",
            "ListUnitsByPatterns",
            "asas",
            "0",
            "2",
            "*.service",
            "*.scope",
        ])
        .output()
        .map_err(|error| format!("cannot execute busctl: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "busctl unit listing failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let document: Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("user-systemd unit listing is malformed: {error}"))?;
    if document.get("type").and_then(Value::as_str) != Some("a(ssssssouso)") {
        return Err("user-systemd unit listing has an unexpected signature".to_string());
    }
    let rows = document
        .pointer("/data/0")
        .and_then(Value::as_array)
        .ok_or_else(|| "user-systemd unit listing has an invalid shape".to_string())?;
    let mut units = Vec::new();
    for row in rows {
        let fields = row
            .as_array()
            .ok_or_else(|| "user-systemd unit listing row is not a tuple".to_string())?;
        if fields.len() != 10 {
            return Err("user-systemd unit listing row is not a tuple".to_string());
        }
        let text = |index: usize| -> Result<String> {
            fields[index]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| "user-systemd unit listing field is not a string".to_string())
        };
        units.push(SystemdUnit {
            id: text(0)?,
            active_state: text(3)?,
            object_path: text(6)?,
            job_id: fields[7].as_i64().unwrap_or(0),
        });
    }
    Ok(units)
}

/// Every string leaf of one unit's property replies, flattened:
/// the Unit interface properties plus the Service (or Scope)
/// properties, as the oracle's snapshot reads them.
fn property_text(unit: &SystemdUnit) -> Result<String> {
    fn collect(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::String(text) => out.push(text.clone()),
            Value::Array(items) => items.iter().for_each(|item| collect(item, out)),
            Value::Object(map) => map.values().for_each(|item| collect(item, out)),
            _ => {}
        }
    }
    fn read(unit: &SystemdUnit, interface: &str, properties: &[&str]) -> Result<Vec<String>> {
        let mut args: Vec<String> = vec![
            "--user".to_string(),
            "--json=short".to_string(),
            "get-property".to_string(),
            "org.freedesktop.systemd1".to_string(),
            unit.object_path.clone(),
            interface.to_string(),
        ];
        args.extend(properties.iter().map(|item| item.to_string()));
        let output = std::process::Command::new("/usr/bin/busctl")
            .args(&args)
            .output()
            .map_err(|error| format!("cannot execute busctl: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "busctl property read for {} failed: {}",
                unit.id,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let mut leaves: Vec<String> = Vec::new();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            if let Ok(document) = serde_json::from_str::<Value>(line) {
                collect(&document, &mut leaves);
            }
        }
        Ok(leaves)
    }
    let mut leaves = read(
        unit,
        "org.freedesktop.systemd1.Unit",
        &[
            "Id",
            "LoadState",
            "ActiveState",
            "SubState",
            "RequiresMountsFor",
        ],
    )?;
    if unit.id.ends_with(".service") {
        leaves.extend(read(
            unit,
            "org.freedesktop.systemd1.Service",
            &[
                "ControlGroup",
                "MainPID",
                "WorkingDirectory",
                "ExecStart",
                "ExecStartPre",
                "ExecStartPost",
                "ExecReload",
                "ExecStop",
                "ExecStopPost",
                "Environment",
                "EnvironmentFiles",
                "RootDirectory",
                "RootImage",
                "BindPaths",
                "BindReadOnlyPaths",
                "ReadWritePaths",
                "ReadOnlyPaths",
                "InaccessiblePaths",
                "StandardInput",
                "StandardOutput",
                "StandardError",
            ],
        )?);
    } else {
        leaves.extend(read(
            unit,
            "org.freedesktop.systemd1.Scope",
            &["ControlGroup"],
        )?);
    }
    Ok(leaves.join("\n"))
}

/// Whether one unit's property text names any row path: the path
/// spelling appears in the text, or a path word in it is the row
/// path or lies inside it.
fn unit_names_path(text: &str, paths: &[PathBuf]) -> Option<PathBuf> {
    let spellings: Vec<String> = paths
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    for (path, spelling) in paths.iter().zip(&spellings) {
        if text.contains(spelling.as_str()) {
            return Some(path.clone());
        }
    }
    for word in text.split(|c: char| c.is_whitespace() || c == '\0') {
        let word = word.trim_matches(|c| matches!(c, '"' | '\'' | ',' | ';'));
        let Some(start) = word.find('/') else {
            continue;
        };
        let candidate = PathBuf::from(&word[start..]);
        let resolved = std::fs::canonicalize(&candidate).unwrap_or(candidate);
        for path in paths {
            let root = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
            if resolved == root || resolved.starts_with(&root) {
                return Some(path.clone());
            }
        }
    }
    None
}

const RETAINED_HANDLE_BYTES_LIMIT: usize = 256 * 1024 * 1024;
const RETAINED_HANDLE_COUNT_LIMIT: usize = 65_536;
const RETAINED_HANDLE_STABLE_NS: i64 = 2_000_000_000;
const RETAINED_HANDLE_CLOCK_STEP_NS: i64 = 500_000_000;

type ProcessGeneration = (String, i64, i64);

#[derive(Clone)]
struct RetainedHandle {
    path: PathBuf,
    unit: String,
    pid: Option<i64>,
    start_ticks: Option<i64>,
    boot_id: Option<String>,
    file_generation: (u64, u64, u64, String, i64, i64),
    recent: bool,
    clock_offsets_ns: (i64, i64),
}

impl RetainedHandle {
    fn same_generation(&self, other: &Self) -> bool {
        self.path == other.path
            && self.unit == other.unit
            && self.pid == other.pid
            && self.start_ticks == other.start_ticks
            && self.boot_id == other.boot_id
            && self.file_generation == other.file_generation
    }

    fn generation(&self) -> Option<ProcessGeneration> {
        Some((self.boot_id.clone()?, self.pid?, self.start_ticks?))
    }
}

fn monotonic_ns() -> i64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_nanos() as i64
}

fn realtime_ns() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as i64)
        .unwrap_or(0)
}

fn retained_handle_clocks() -> (i64, i64, i64) {
    let before = monotonic_ns();
    let realtime = realtime_ns();
    let after = monotonic_ns();
    (realtime, realtime - after, realtime - before)
}

fn resolved_spelling(candidate: &Path) -> PathBuf {
    if let Ok(resolved) = std::fs::canonicalize(candidate) {
        return resolved;
    }
    let mut existing = candidate.to_path_buf();
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    while std::fs::symlink_metadata(&existing).is_err() {
        let Some(name) = existing.file_name().map(|name| name.to_os_string()) else {
            return candidate.to_path_buf();
        };
        suffix.push(name);
        if !existing.pop() {
            return candidate.to_path_buf();
        }
    }
    let mut resolved = std::fs::canonicalize(&existing).unwrap_or(existing);
    for part in suffix.iter().rev() {
        resolved.push(part);
    }
    resolved
}

fn retained_path_names(candidate: &Path, row_paths: &[PathBuf]) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    let resolved_candidate = resolved_spelling(candidate);
    for root in row_paths {
        if candidate == root || candidate.starts_with(root) {
            return true;
        }
        if let (Ok(candidate_file), Ok(root_file)) = (
            std::fs::symlink_metadata(candidate),
            std::fs::symlink_metadata(root),
        ) {
            if candidate_file.dev() == root_file.dev() && candidate_file.ino() == root_file.ino() {
                return true;
            }
        }
        // A bind-mounted spelling of the row directory has the
        // row's own file identity at the candidate or an ancestor.
        for ancestor in candidate.ancestors() {
            if let (Ok(candidate_file), Ok(root_file)) = (
                std::fs::symlink_metadata(ancestor),
                std::fs::symlink_metadata(root),
            ) {
                if candidate_file.dev() == root_file.dev()
                    && candidate_file.ino() == root_file.ino()
                {
                    return true;
                }
            }
        }
        let resolved_root = resolved_spelling(root);
        if resolved_candidate == resolved_root || resolved_candidate.starts_with(&resolved_root) {
            return true;
        }
    }
    false
}

fn retained_strict_object(contents: &[u8], path: &Path) -> Result<serde_json::Map<String, Value>> {
    let label = format!(
        "cannot prove retained validation handle is unrelated: {}",
        path.display()
    );
    strict_json_object(contents, &label).map_err(|error| {
        if let Some(start) = error.find("duplicate key \"") {
            let rest = &error[start + "duplicate key \"".len()..];
            if let Some(end) = rest.find('"') {
                return format!(
                    "{label} is malformed JSON: duplicate key '{}'",
                    &rest[..end]
                );
            }
        }
        error
    })
}

fn retained_handles(
    cfg: &Cfg,
    row_paths: &[PathBuf],
    validation_paths: &[PathBuf],
) -> Result<Vec<RetainedHandle>> {
    use std::os::unix::fs::MetadataExt as _;

    let started_at = std::time::Instant::now();
    let deadline = started_at + std::time::Duration::from_secs(30);
    let handles_dir = cfg.root.join("ignored").join("validate").join("runs");
    if handles_dir.is_symlink() || (handles_dir.exists() && !handles_dir.is_dir()) {
        return Err(format!(
            "retained validation handle directory is unsafe: {}",
            handles_dir.display()
        ));
    }
    let started = retained_handle_clocks();
    let mut handle_paths: Vec<PathBuf> = Vec::new();
    let mut declared_bytes: u64 = 0;
    if handles_dir.is_dir() {
        let entries = std::fs::read_dir(&handles_dir)
            .map_err(|error| format!("cannot enumerate retained validation handles: {error}"))?;
        for entry in entries {
            if std::time::Instant::now() >= deadline {
                return Err(
                    "retained validation handle enumeration exceeded its time bound".to_string(),
                );
            }
            let entry =
                entry.map_err(|error| format!("cannot enumerate retained handles: {error}"))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".json") {
                continue;
            }
            if handle_paths.len() >= RETAINED_HANDLE_COUNT_LIMIT {
                return Err(format!(
                    "retained validation handles exceed the file-count census bound of {RETAINED_HANDLE_COUNT_LIMIT} *.json files in {}",
                    handles_dir.display()
                ));
            }
            let path = entry.path();
            let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
                format!("cannot enumerate retained validation handles: {error}")
            })?;
            if !metadata.is_file() {
                return Err(format!(
                    "retained validation handle is unsafe: {}",
                    path.display()
                ));
            }
            declared_bytes += metadata.len();
            if declared_bytes > RETAINED_HANDLE_BYTES_LIMIT as u64 {
                return Err(format!(
                    "retained validation handles exceed the 256 MiB census bound in {}",
                    handles_dir.display()
                ));
            }
            handle_paths.push(path);
        }
    }
    handle_paths.sort();
    let mut found: Vec<RetainedHandle> = Vec::new();
    let mut total_bytes: usize = 0;
    for path in handle_paths {
        if std::time::Instant::now() >= deadline {
            return Err("retained validation handle census exceeded its time bound".to_string());
        }
        let (contents, read) = read_regular_file_identity(
            &path,
            "retained validation handle",
            RETAINED_HANDLE_BYTES_LIMIT,
        )?;
        let after = std::fs::symlink_metadata(&path).map_err(|error| {
            format!(
                "cannot read retained validation handle {}: {error}",
                path.display()
            )
        })?;
        if after.dev() != read.device || after.ino() != read.inode {
            return Err(format!(
                "retained validation handle was replaced while it was read: {}",
                path.display()
            ));
        }
        total_bytes += contents.len();
        if total_bytes > RETAINED_HANDLE_BYTES_LIMIT {
            return Err(format!(
                "retained validation handles exceed the 256 MiB census bound in {}",
                handles_dir.display()
            ));
        }
        let value = retained_strict_object(&contents, &path)?;
        let mut related = false;
        let mut related_any = false;
        for field in ["checkout", "source_checkout"] {
            let Some(raw) = value.get(field) else {
                continue;
            };
            if raw.is_null() {
                continue;
            }
            let Some(raw) = raw.as_str() else {
                return Err(format!(
                    "cannot prove retained validation handle is unrelated: {} has a non-string {field}",
                    path.display()
                ));
            };
            if raw.is_empty() {
                return Err(format!("{}.{field} is empty", path.display()));
            }
            let candidate = if Path::new(raw).is_absolute() {
                PathBuf::from(raw)
            } else {
                cfg.root.join(raw)
            };
            if retained_path_names(&candidate, row_paths) {
                related = true;
            }
            if retained_path_names(&candidate, validation_paths) {
                related_any = true;
            }
        }
        if std::time::Instant::now() >= deadline {
            return Err("retained validation handle census exceeded its time bound".to_string());
        }
        if !related_any {
            continue;
        }
        let unit = value
            .get("unit")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut unit_stem = unit.to_string();
        if let Some(stem) = unit_stem.strip_suffix(".service") {
            unit_stem = stem.to_string();
        }
        if let Some(stem) = unit_stem.strip_suffix(".scope") {
            unit_stem = stem.to_string();
        }
        let unit_stem = Some(unit_stem).filter(|stem| !stem.is_empty());
        let valid_unit = !unit.is_empty()
            && (unit.ends_with(".service") || unit.ends_with(".scope"))
            && unit
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '.' | '@' | '-'))
            && unit_stem
                .as_ref()
                .is_some_and(|stem| file_name == format!("{stem}.json"));
        if !valid_unit {
            return Err(format!(
                "retained validation handle {} has no matching exact unit identity",
                path.display()
            ));
        }
        let (mut pid, mut start_ticks, mut boot_id) = (None, None, None);
        if let Some(identity) = value.get("process_identity").filter(|item| !item.is_null()) {
            let label = format!("{}.process_identity", path.display());
            let raw = as_mapping(identity, &label)?;
            exact_keys(raw, &["pid", "start_ticks", "boot_id"], &[], &label)?;
            pid = Some(as_int(&raw["pid"], &format!("{label}.pid"), 1)?);
            start_ticks = Some(as_int(
                &raw["start_ticks"],
                &format!("{label}.start_ticks"),
                1,
            )?);
            let boot = as_str(&raw["boot_id"], &format!("{label}.boot_id"))?;
            if boot.is_empty() {
                return Err(format!(
                    "retained validation handle {} has an empty boot identity",
                    path.display()
                ));
            }
            boot_id = Some(boot.to_string());
        }
        // A sibling validation row's unit is part of the batched
        // census: an unreadable member census poisons every row.
        retained_unit_member_count(unit)?;
        if !related {
            continue;
        }
        found.push(RetainedHandle {
            path: path.clone(),
            unit: unit.to_string(),
            pid,
            start_ticks,
            boot_id,
            file_generation: (
                read.device,
                read.inode,
                read.size,
                read.sha256,
                after.mtime() * 1_000_000_000 + after.mtime_nsec(),
                after.ctime() * 1_000_000_000 + after.ctime_nsec(),
            ),
            recent: false,
            clock_offsets_ns: (0, 0),
        });
    }
    if std::time::Instant::now() >= deadline {
        return Err("retained validation handle census exceeded its time bound".to_string());
    }
    let finished = retained_handle_clocks();
    let stable_before_ns = started.0.min(finished.0) - RETAINED_HANDLE_STABLE_NS;
    let clock_offsets_ns = (started.1.min(finished.1), started.2.max(finished.2));
    for handle in &mut found {
        handle.recent = handle.file_generation.5 > stable_before_ns;
        handle.clock_offsets_ns = clock_offsets_ns;
    }
    Ok(found)
}

fn settle_retained_handles(handles: &[RetainedHandle]) -> bool {
    let changes: Vec<i64> = handles
        .iter()
        .filter(|handle| handle.recent)
        .map(|handle| handle.file_generation.5)
        .collect();
    if changes.is_empty() {
        return false;
    }
    let wait_ns = changes.iter().max().unwrap_or(&0) + RETAINED_HANDLE_STABLE_NS - realtime_ns();
    if wait_ns > 0 && wait_ns <= RETAINED_HANDLE_STABLE_NS + 250_000_000 {
        std::thread::sleep(
            std::time::Duration::from_nanos(wait_ns as u64) + std::time::Duration::from_millis(10),
        );
    }
    true
}

fn merge_retained_handles(groups: &[&[RetainedHandle]]) -> Vec<RetainedHandle> {
    let mut merged: Vec<RetainedHandle> = Vec::new();
    for group in groups {
        for handle in *group {
            if !merged.iter().any(|item| item.same_generation(handle)) {
                merged.push(handle.clone());
            }
        }
    }
    merged
}

fn realtime_clock_stepped_back(before: &RetainedHandle, after: &RetainedHandle) -> bool {
    before.clock_offsets_ns.1.max(after.clock_offsets_ns.1)
        - before.clock_offsets_ns.0.min(after.clock_offsets_ns.0)
        > RETAINED_HANDLE_CLOCK_STEP_NS
}

fn retained_handle_changes(
    before: &[RetainedHandle],
    after: &[RetainedHandle],
    window: bool,
    during: &str,
) -> Vec<(RetainedHandle, String)> {
    let mut changes: Vec<(RetainedHandle, String)> = Vec::new();
    for handle in after {
        match before.iter().find(|item| item.path == handle.path) {
            Some(previous) if previous.same_generation(handle) => {}
            Some(_) => changes.push((handle.clone(), format!("changed {during}"))),
            None => changes.push((handle.clone(), format!("appeared {during}"))),
        }
    }
    if window {
        for handle in after {
            if let Some(previous) = before.iter().find(|item| item.path == handle.path) {
                if previous.same_generation(handle) && (previous.recent || handle.recent) {
                    changes.push((
                        handle.clone(),
                        format!(
                            "may have been rewritten alike within one file timestamp tick {during}"
                        ),
                    ));
                }
            }
        }
    }
    for handle in after {
        if let Some(previous) = before.iter().find(|item| item.path == handle.path) {
            if previous.same_generation(handle) && realtime_clock_stepped_back(previous, handle) {
                changes.push((
                    handle.clone(),
                    format!(
                        "may have been rewritten alike while this host's realtime clock stepped back {during}"
                    ),
                ));
            }
        }
    }
    for handle in before {
        if !after.iter().any(|item| item.path == handle.path) {
            changes.push((
                handle.clone(),
                format!("disappeared or stopped naming the row {during}"),
            ));
        }
    }
    changes
}

fn recorded_generations(
    handles: &[RetainedHandle],
) -> (
    BTreeSet<ProcessGeneration>,
    BTreeMap<ProcessGeneration, String>,
) {
    let mut running: BTreeSet<ProcessGeneration> = BTreeSet::new();
    let mut unreadable: BTreeMap<ProcessGeneration, String> = BTreeMap::new();
    let mut current_boot: Option<std::result::Result<String, String>> = None;
    for handle in handles {
        let Some(generation) = handle.generation() else {
            continue;
        };
        if running.contains(&generation) || unreadable.contains_key(&generation) {
            continue;
        }
        if current_boot.is_none() {
            current_boot = Some(crate::status_state::boot_id());
        }
        match current_boot.as_ref().expect("boot read") {
            Ok(boot) if boot == &generation.0 => {}
            Ok(_) => continue,
            Err(error) => {
                unreadable.insert(generation, error.clone());
                continue;
            }
        }
        match crate::status_state::process_start_ticks(generation.1) {
            Ok(Some(ticks)) if ticks == generation.2 => {
                running.insert(generation);
            }
            Ok(_) => {}
            Err(error) => {
                unreadable.insert(generation, error);
            }
        }
    }
    (running, unreadable)
}

fn user_manager_cgroup() -> Result<PathBuf> {
    use std::os::unix::fs::MetadataExt as _;

    let root = PathBuf::from("/sys/fs/cgroup");
    let uid = std::fs::metadata("/proc/self")
        .map(|meta| meta.uid())
        .map_err(|error| format!("this process's control group is unreadable: {error}"))?;
    let manager = format!("user@{uid}.service");
    let text = std::fs::read_to_string("/proc/self/cgroup")
        .map_err(|error| format!("this process's control group is unreadable: {error}"))?;
    {
        for line in text.lines() {
            let mut fields = line.splitn(3, ':');
            if fields.next() != Some("0") {
                continue;
            }
            let _ = fields.next();
            let Some(path) = fields.next() else { continue };
            let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
            if let Some(index) = parts.iter().position(|part| *part == manager) {
                return Ok(root.join(parts[..=index].join("/")));
            }
        }
    }
    Ok(root
        .join("user.slice")
        .join(format!("user-{uid}.slice"))
        .join(manager))
}

fn retained_unit_member_count(unit: &str) -> Result<i64> {
    let root = PathBuf::from("/sys/fs/cgroup");
    if !root.join("cgroup.controllers").is_file() {
        return Err(format!(
            "no cgroup v2 hierarchy is mounted at {}",
            root.display()
        ));
    }
    let manager = user_manager_cgroup()?;
    if !manager.is_dir() {
        return Err(format!(
            "this user's service manager control group {} is not visible, so a retained run unit's control-group members cannot be read",
            manager.display()
        ));
    }
    let mut total = 0i64;
    let mut visited = 0usize;
    let mut pending = vec![manager.clone()];
    while let Some(directory) = pending.pop() {
        visited += 1;
        if visited > 65_536 {
            return Err("user-manager control groups exceed the census bound".to_string());
        }
        let relative = directory.strip_prefix(&manager).unwrap_or(Path::new(""));
        let named = relative
            .components()
            .any(|part| part.as_os_str().to_string_lossy() == unit);
        if named {
            match std::fs::read_to_string(directory.join("cgroup.procs")) {
                Ok(text) => {
                    total += text.lines().filter(|line| !line.trim().is_empty()).count() as i64
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(format!(
                        "control group {} member list is unreadable: {error}",
                        directory.display()
                    ))
                }
            }
        }
        match std::fs::read_dir(&directory) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        pending.push(path);
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("user-manager control group is unreadable: {error}")),
        }
    }
    Ok(total)
}

fn unit_control_group(unit: &SystemdUnit) -> Result<Option<String>> {
    let interface = if unit.id.ends_with(".service") {
        "org.freedesktop.systemd1.Service"
    } else {
        "org.freedesktop.systemd1.Scope"
    };
    let output = std::process::Command::new("/usr/bin/busctl")
        .args([
            "--user",
            "--json=short",
            "get-property",
            "org.freedesktop.systemd1",
            &unit.object_path,
            interface,
            "ControlGroup",
        ])
        .output()
        .map_err(|error| format!("cannot execute busctl: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "busctl property read for {} failed: {}",
            unit.id,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Ok(document) = serde_json::from_str::<Value>(line) {
            if let Some(value) = document.get("data").and_then(Value::as_str) {
                return Ok(Some(value.to_string()));
            }
        }
    }
    Err(format!(
        "busctl property read for {} has an unexpected ControlGroup shape",
        unit.id
    ))
}

struct AuditMountEntry {
    point: String,
    fstype: String,
    root: String,
    super_options: String,
}

fn audit_unescape_mount(value: &str) -> String {
    value
        .replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

fn audit_mount_entries() -> Result<Vec<AuditMountEntry>> {
    let text = std::fs::read_to_string("/proc/self/mountinfo")
        .map_err(|error| format!("cannot read /proc/self/mountinfo: {error}"))?;
    let mut entries = Vec::new();
    for line in text.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let left_fields: Vec<&str> = left.split_whitespace().collect();
        let right_fields: Vec<&str> = right.split_whitespace().collect();
        if left_fields.len() < 5 || right_fields.len() < 3 {
            continue;
        }
        entries.push(AuditMountEntry {
            root: audit_unescape_mount(left_fields[3]),
            point: audit_unescape_mount(left_fields[4]),
            fstype: right_fields[0].to_string(),
            super_options: right_fields[2].to_string(),
        });
    }
    Ok(entries)
}

/// The host process/cgroup view proof: retained-handle `dead`
/// judgements are only as good as the process table and the
/// whole cgroup hierarchy being visible from here.
pub(crate) fn assert_proc_consistent() -> Result<()> {
    let own = std::fs::read_link("/proc/self")
        .map_err(|error| format!("cannot resolve /proc/self: {error}"))?;
    if own.to_string_lossy() != std::process::id().to_string() {
        return Err(
            "/proc is not the process filesystem of this process's PID namespace".to_string(),
        );
    }
    let entries = audit_mount_entries()?;
    let proc_index = entries
        .iter()
        .rposition(|entry| entry.point == "/proc")
        .ok_or_else(|| "no process filesystem is mounted at /proc".to_string())?;
    if entries[proc_index].fstype != "proc" {
        return Err("no process filesystem is mounted at /proc".to_string());
    }
    let hidden: Vec<&str> = entries[proc_index]
        .super_options
        .split(',')
        .filter(|option| {
            option
                .strip_prefix("hidepid=")
                .is_some_and(|value| value != "0" && value != "off")
        })
        .collect();
    if let Some(option) = hidden.last() {
        return Err(format!(
            "/proc is mounted with {option}, so its process table need not show the recorded runs"
        ));
    }
    for entry in entries.iter().skip(proc_index + 1) {
        let mut parts = entry.point.split('/').filter(|part| !part.is_empty());
        if parts.next() == Some("proc")
            && parts
                .next()
                .is_some_and(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
        {
            return Err(format!(
                "a {} mount at {} masks that process's entries in /proc, so its process table need not show the recorded runs",
                entry.fstype, entry.point
            ));
        }
    }
    let _ = std::fs::metadata("/proc/self/ns/pid")
        .map_err(|error| format!("cannot read this process's pid namespace: {error}"))?;
    Ok(())
}

pub(crate) fn assert_host_namespaces() -> Result<()> {
    use std::os::unix::fs::MetadataExt as _;

    for (name, expected) in [("pid", 0xEFFF_FFFCu64), ("cgroup", 0xEFFF_FFFBu64)] {
        let metadata = std::fs::metadata(format!("/proc/self/ns/{name}"))
            .map_err(|error| format!("cannot read this process's {name} namespace: {error}"))?;
        if metadata.ino() != expected {
            return Err(format!(
                "this process is not in the host's initial {name} namespace (inode {}), so its process table need not show the recorded runs",
                metadata.ino()
            ));
        }
    }
    Ok(())
}

pub(crate) fn assert_host_process_view() -> Result<()> {
    assert_host_namespaces()?;
    assert_proc_consistent()?;
    let entries = audit_mount_entries()?;
    let cgroup_root = "/sys/fs/cgroup";
    let cgroup_index = entries
        .iter()
        .rposition(|entry| entry.point == cgroup_root)
        .ok_or_else(|| format!("no cgroup v2 hierarchy is mounted at {cgroup_root}"))?;
    if entries[cgroup_index].fstype != "cgroup2" {
        return Err(format!(
            "no cgroup v2 hierarchy is mounted at {cgroup_root}"
        ));
    }
    if entries[cgroup_index].root != "/" {
        return Err(format!(
            "the cgroup v2 mount at {cgroup_root} shows only {} of the hierarchy, so a retained run unit's control group can be outside it",
            entries[cgroup_index].root
        ));
    }
    for entry in entries.iter().skip(cgroup_index + 1) {
        if entry.point.starts_with(&format!("{cgroup_root}/")) {
            return Err(format!(
                "a {} mount at {} covers part of the cgroup v2 hierarchy, so a retained run unit's control-group members can read empty",
                entry.fstype, entry.point
            ));
        }
    }
    Ok(())
}

type ProcessObservation = (i64, i64, String);

fn process_observations() -> Result<Vec<ProcessObservation>> {
    let entries = std::fs::read_dir("/proc")
        .map_err(|error| format!("cannot enumerate processes in /proc: {error}"))?;
    let mut observations = Vec::new();
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("cannot enumerate processes in /proc: {error}"))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(pid) = name.parse::<i64>() else {
            continue;
        };
        let ticks = match crate::status_state::process_start_ticks(pid) {
            Ok(Some(ticks)) => ticks,
            Ok(None) => continue,
            Err(error) => return Err(error),
        };
        let Ok(text) = std::fs::read_to_string(entry.path().join("cgroup")) else {
            continue;
        };
        for line in text.lines() {
            let mut fields = line.splitn(3, ':');
            if fields.next() != Some("0") {
                continue;
            }
            let _ = fields.next();
            if let Some(path) = fields.next() {
                let trimmed = path.trim_end_matches('/');
                observations.push((
                    pid,
                    ticks,
                    if trimmed.is_empty() {
                        "/".to_string()
                    } else {
                        trimmed.to_string()
                    },
                ));
            }
        }
    }
    Ok(observations)
}

fn effective_cgroup_paths(
    before: &[ProcessObservation],
    after: &[ProcessObservation],
) -> Vec<String> {
    let mut paths: Vec<String> = after.iter().map(|item| item.2.clone()).collect();
    for item in before {
        if after
            .iter()
            .any(|other| other.0 == item.0 && other.1 == item.1)
            && !after.contains(item)
        {
            paths.push(item.2.clone());
        }
    }
    paths
}

fn cgroup_matches(recorded: &str, observed: &str) -> bool {
    let prefix = recorded.trim_end_matches('/');
    let prefix = if prefix.is_empty() { "/" } else { prefix };
    observed == prefix
        || (prefix != "/" && observed.starts_with(&format!("{prefix}/")))
        || (prefix == "/" && observed.starts_with('/'))
}

/// One row's paths, its slot directory first, then its checkouts
/// and any fences. The slot directory is not recoverable from a
/// checkout name in the current external-mount layout (#3076).
pub(crate) fn validation_row_paths(cfg: &Cfg, record: &Value) -> Vec<PathBuf> {
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let recorded = record
        .get("validate_root")
        .and_then(Value::as_str)
        .map(std::path::PathBuf::from);
    let Ok(slot_path) =
        crate::active_state::record_slot_directory(cfg, slot, "validate", recorded.as_deref())
    else {
        return Vec::new();
    };
    let mut paths = vec![slot_path.clone()];
    if let Some(checkouts) = record.get("checkouts").and_then(Value::as_array) {
        for checkout in checkouts {
            if let Some(raw) = checkout.get("path").and_then(Value::as_str) {
                if let Ok(path) = stored_path(cfg, raw, "checkout path") {
                    paths.push(path);
                }
            }
        }
    }
    if let Some(parent) = slot_path.parent() {
        let generation = record
            .get("generation")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let prefix = format!(".{slot}.fenced.{generation}.");
        if let Ok(entries) = std::fs::read_dir(parent) {
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy().starts_with(&prefix) {
                    paths.push(entry.path());
                }
            }
        }
    }
    paths
}

/// The exact Eden daemon unit of one row, or none (#3076), like
/// the oracle's `_own_eden_daemon_unit`. `row_paths` carries the
/// slot directory first, so the state directory is known in every
/// layout: the current slot and external mount are both
/// `validate/<slot>`, and only an all-Eden row has such a unit.
/// The escaping is the oracle's `eden.unit_name`.
fn own_eden_daemon_unit(record: &Value, row_paths: &[PathBuf]) -> Option<String> {
    let checkouts = record.get("checkouts")?.as_array()?;
    if checkouts.is_empty()
        || !checkouts
            .iter()
            .all(|checkout| checkout.get("vcs").and_then(Value::as_str) == Some("eden"))
    {
        return None;
    }
    let state = row_paths.first()?.join(".eden-state");
    let escaped = state
        .to_string_lossy()
        .trim_start_matches('/')
        .replace('-', "\\x2d")
        .replace('/', "-");
    Some(format!("edenfs@{escaped}.service"))
}

#[cfg(test)]
mod own_eden_daemon_tests {
    use super::{own_eden_daemon_unit, unit_names_path};
    use serde_json::json;
    use std::path::PathBuf;

    #[test]
    fn only_the_exact_slot_daemon_of_an_all_eden_row_is_own() {
        // #3076: neither current path is named `checkout`, and a
        // state directory under the mount is a different daemon.
        let slot = PathBuf::from("/project/worktrees/validate/eden-a");
        let mount = PathBuf::from("/eden-mounts/validate/eden-a");
        let paths = vec![slot.clone(), mount.clone()];
        let eden = json!({"checkouts": [{"vcs": "eden"}]});
        assert_eq!(
            own_eden_daemon_unit(&eden, &paths).as_deref(),
            Some("edenfs@project-worktrees-validate-eden\\x2da-.eden\\x2dstate.service")
        );
        // The unit it exempts really does name the row.
        assert_eq!(
            unit_names_path(
                &format!("edenfs --edenDir {}/.eden-state", slot.display()),
                &paths
            ),
            Some(slot)
        );
        assert_ne!(
            own_eden_daemon_unit(&eden, &paths),
            own_eden_daemon_unit(&eden, std::slice::from_ref(&mount))
        );
        for record in [
            json!({"checkouts": [{"vcs": "git"}]}),
            json!({"checkouts": [{"vcs": "eden"}, {"vcs": "git"}]}),
            json!({"checkouts": []}),
            json!({}),
        ] {
            assert_eq!(own_eden_daemon_unit(&record, &paths), None);
        }
        assert_eq!(own_eden_daemon_unit(&eden, &[]), None);
    }
}

/// Validation-row liveness from the run authority. Stable
/// retained run handles are judged with the oracle's process,
/// unit, control-group, and late-change evidence; unreadable
/// host evidence refuses by name in the no-handle case.
pub(crate) fn validation_liveness(
    cfg: &Cfg,
    config: &Value,
    record: &Value,
    validation_paths: &[PathBuf],
) -> Result<crate::remove_write::Liveness> {
    use crate::remove_write::Liveness;
    let machine = record
        .get("machine")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let selected = config
        .get("machine")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let current_host = match host_id() {
        Ok(value) => value,
        Err(error) => {
            return Ok(Liveness {
                bound_rc1: false,
                state: "unverifiable".to_string(),
                detail: liveness_diagnostic(&format!(
                    "validation-run evidence is unverifiable: {error}"
                )),
            })
        }
    };
    if machine != selected {
        return Ok(Liveness {
            bound_rc1: false,
            state: "unverifiable".to_string(),
            detail: format!(
                "validation row is registered on machine {machine}, and run, process and user-systemd evidence is local to {selected}"
            ),
        });
    }
    let mut recorded: BTreeSet<String> = BTreeSet::new();
    if let Some(lease_host) = record
        .get("coordinator_lease")
        .and_then(|lease| lease.get("host_id"))
        .and_then(Value::as_str)
    {
        recorded.insert(lease_host.to_string());
    } else {
        recorded.insert(String::new());
    }
    if let Some(owner) = record.get("owner").filter(|owner| !owner.is_null()) {
        recorded.insert(
            owner
                .get("host_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        );
    }
    let local_error = if recorded.contains("") || recorded.len() != 1 {
        Some(format!(
            "validation row {machine}/{slot} has missing or mixed stable host identities"
        ))
    } else {
        let expected = recorded.iter().next().expect("one host identity");
        if *expected != current_host
            && !crate::status_state::recorded_host_is_local(record, expected)
        {
            // Name the re-home command only for this host's own shard.
            let own_shard =
                crate::config_validate::short_hostname().is_ok_and(|hostname| hostname == machine);
            let remedy = if own_shard {
                format!("; remedy: if {expected} is a previous identity of this host, record it with 'wrkslots host-alias add --previous-host-id {expected} --coordinator-authorized --coordinator-pid <coordinator-pid>', then retry")
            } else {
                String::new()
            };
            Some(format!(
                "validation row {machine}/{slot} belongs to stable host {expected}, not current host {current_host}{remedy}"
            ))
        } else {
            None
        }
    };
    if let Some(error) = local_error {
        return Ok(Liveness {
            bound_rc1: false,
            state: "unverifiable".to_string(),
            detail: format!(
                "{error}, and run, process and user-systemd evidence is local to this host"
            ),
        });
    }
    let row_paths = validation_row_paths(cfg, record);
    let unverifiable = |error: String| -> Liveness {
        Liveness {
            bound_rc1: false,
            state: "unverifiable".to_string(),
            detail: liveness_diagnostic(&format!(
                "validation-run evidence is unverifiable: {error}"
            )),
        }
    };
    let alive = |message: String| -> Liveness {
        Liveness {
            bound_rc1: false,
            state: "alive".to_string(),
            detail: liveness_diagnostic(&format!(
                "validation run may still use the row: {message}"
            )),
        }
    };
    let first = match retained_handles(cfg, &row_paths, validation_paths) {
        Ok(handles) => handles,
        Err(error) => return Ok(unverifiable(error)),
    };
    let earlier = first.clone();
    let settled = settle_retained_handles(&first);
    let first = if settled {
        match retained_handles(cfg, &row_paths, validation_paths) {
            Ok(handles) => handles,
            Err(error) => return Ok(unverifiable(error)),
        }
    } else {
        first
    };
    let (running, unreadable) = recorded_generations(&first);
    if let Err(error) = assert_host_process_view() {
        return Ok(unverifiable(error));
    }
    let processes_before = match process_observations() {
        Ok(observations) => observations,
        Err(error) => return Ok(unverifiable(error)),
    };
    let units = match systemd_units() {
        Ok(units) => units,
        Err(error) if !first.is_empty() => return Ok(unverifiable(error)),
        Err(error) => {
            return Err(format!(
                "audit validation-run host evidence stays with the Python edition for now: {error}"
            ))
        }
    };
    let later = match retained_handles(cfg, &row_paths, validation_paths) {
        Ok(handles) => handles,
        Err(error) => return Ok(unverifiable(error)),
    };
    let processes_after = match process_observations() {
        Ok(observations) => observations,
        Err(error) => return Ok(unverifiable(error)),
    };
    let effective_cgroups = effective_cgroup_paths(&processes_before, &processes_after);
    let bindings = merge_retained_handles(&[&earlier, &first, &later]);
    let mut member_counts: BTreeMap<String, i64> = BTreeMap::new();
    for handle in &bindings {
        if member_counts.contains_key(&handle.unit) {
            continue;
        }
        match retained_unit_member_count(&handle.unit) {
            Ok(count) => {
                member_counts.insert(handle.unit.clone(), count);
            }
            Err(error) => return Ok(unverifiable(error)),
        }
    }
    // A recorded generation that was running before the host
    // evidence, or is running now, is a run that may use the row.
    for handle in &bindings {
        let Some(generation) = handle.generation() else {
            continue;
        };
        if running.contains(&generation) {
            let live = crate::status_state::process_start_ticks(generation.1)
                .is_ok_and(|ticks| ticks == Some(generation.2));
            return Ok(alive(format!(
                "retained validation handle {} {} for row {slot}",
                handle.path.display(),
                if live {
                    format!("has live exact process generation {}", generation.1)
                } else {
                    format!(
                        "records process generation {}, which ran just before the host evidence was read",
                        generation.1
                    )
                }
            )));
        }
    }
    if bindings.iter().any(|handle| handle.generation().is_some()) {
        let current_boot = match crate::status_state::boot_id() {
            Ok(boot) => boot,
            Err(error) => return Ok(unverifiable(error)),
        };
        for handle in &bindings {
            let Some(generation) = handle.generation() else {
                continue;
            };
            if let Some(error) = unreadable.get(&generation) {
                return Ok(unverifiable(error.clone()));
            }
            if generation.0 != current_boot {
                continue;
            }
            match crate::status_state::process_start_ticks(generation.1) {
                Ok(Some(ticks)) if ticks == generation.2 => {
                    return Ok(alive(format!(
                        "retained validation handle {} has live exact process generation {} for row {slot}",
                        handle.path.display(),
                        generation.1
                    )));
                }
                Ok(_) => {}
                Err(error) => return Ok(unverifiable(error)),
            }
        }
    }
    let cgroup_paths = effective_cgroups;
    for handle in &bindings {
        if cgroup_paths
            .iter()
            .any(|path| path.split('/').any(|part| part == handle.unit))
        {
            return Ok(alive(format!(
                "retained validation unit {} still has a live cgroup process for row {slot}",
                handle.unit
            )));
        }
        if member_counts.get(&handle.unit).copied().unwrap_or(0) != 0 {
            return Ok(alive(format!(
                "retained validation unit {} control group now holds {} process(es) for row {slot}",
                handle.unit,
                member_counts.get(&handle.unit).copied().unwrap_or(0)
            )));
        }
        for unit in units.iter().filter(|unit| unit.id == handle.unit) {
            let active = !matches!(unit.active_state.as_str(), "inactive" | "failed");
            if active || unit.job_id != 0 {
                return Ok(alive(format!(
                    "retained validation unit {} may still use row {slot}",
                    handle.unit
                )));
            }
            match unit_control_group(unit) {
                Ok(Some(control_group)) => {
                    let control_group = control_group.trim_end_matches('/');
                    if !control_group.is_empty()
                        && cgroup_paths
                            .iter()
                            .any(|path| cgroup_matches(control_group, path))
                    {
                        return Ok(alive(format!(
                            "retained validation unit {} still has a live process for row {slot}",
                            handle.unit
                        )));
                    }
                }
                Ok(None) => {}
                Err(error) if !bindings.is_empty() => return Ok(unverifiable(error)),
                Err(error) => {
                    return Err(format!("audit validation-run host evidence stays with the Python edition for now: {error}"))
                }
            }
        }
    }
    // A slot's own Eden daemon names its slot by design and is
    // stopped by the Eden remove sequence, never a validation run
    // (#1204, #3076). A retained handle bound to it was already
    // judged above; every other unit is read as before.
    let own_eden_unit = own_eden_daemon_unit(record, &row_paths);
    for unit in &units {
        if Some(unit.id.as_str()) == own_eden_unit.as_deref() {
            continue;
        }
        let active = !matches!(unit.active_state.as_str(), "inactive" | "failed");
        if !active && unit.job_id == 0 {
            continue;
        }
        let text = match property_text(unit) {
            Ok(text) => text,
            Err(error) if !bindings.is_empty() => return Ok(unverifiable(error)),
            Err(error) => {
                return Err(format!(
                "audit validation-run host evidence stays with the Python edition for now: {error}"
            ))
            }
        };
        if let Some(named) = unit_names_path(&text, &row_paths) {
            return Ok(alive(format!(
                "user-systemd unit {} names validation row {slot} path {}",
                unit.id,
                named.display()
            )));
        }
    }
    let mut changes =
        retained_handle_changes(&first, &later, true, "while the host evidence was read");
    if settled {
        changes.extend(retained_handle_changes(
            &earlier,
            &first,
            false,
            "while their timestamp window was waited out",
        ));
    }
    if let Some((handle, change)) = changes.into_iter().next() {
        return Ok(alive(format!(
            "retained validation handle {} for row {slot} {change}, so its unit {} may have been queued after the user-systemd enumerations",
            handle.path.display(),
            handle.unit
        )));
    }
    Ok(Liveness {
            bound_rc1: false,
        state: "dead".to_string(),
        detail: format!(
            "{} retained run handle(s) name this row, each with an inactive, unqueued unit with no live process and any recorded process generation dead since before the host evidence was read; no active or queued user-systemd unit names its paths",
            bindings.len()
        ),
    })
}

/// The Python audit's default pool width (`_AUDIT_DEFAULT_JOBS`).
const AUDIT_DEFAULT_JOBS: usize = 4;

/// The audit's pool width: `--jobs`, or the smaller of
/// AUDIT_DEFAULT_JOBS and the CPUs this process may run on.
fn audit_jobs(jobs: Option<i64>) -> Result<usize> {
    match jobs {
        Some(count) if count < 1 => Err("--jobs must be at least 1".to_string()),
        Some(count) => Ok(usize::try_from(count).unwrap_or(usize::MAX)),
        None => Ok(std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .min(AUDIT_DEFAULT_JOBS)),
    }
}

/// Run `judge` for every index below `count` on at most `jobs` threads,
/// returning the results in index order.
fn judge_in_pool<T: Send>(count: usize, jobs: usize, judge: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let workers = jobs.min(count);
    if workers <= 1 {
        return (0..count).map(&judge).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut results: Vec<(usize, T)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if index >= count {
                            return done;
                        }
                        done.push((index, judge(index)));
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().expect("audit worker panicked"))
            .collect()
    });
    results.sort_by_key(|(index, _)| *index);
    results.into_iter().map(|(_index, result)| result).collect()
}

/// One mountinfo row with the mount and parent ids the shared
/// parser drops (#3499). The ids are the whole point here: a stack
/// orders by its parent chain, and a listed mount only counts
/// when the descriptor a path lookup opens carries its id.
struct AuditMount {
    entry: crate::image_mounts::MountEntry,
    mount_id: Option<i64>,
    parent_id: Option<i64>,
}

fn parse_audit_mountinfo(text: &str) -> Vec<AuditMount> {
    text.lines()
        .filter_map(|line| {
            let entry = crate::image_mounts::parse_mountinfo(line)
                .into_iter()
                .next()?;
            let mut fields = line.split_whitespace();
            Some(AuditMount {
                entry,
                mount_id: fields.next().and_then(|field| field.parse().ok()),
                parent_id: fields.next().and_then(|field| field.parse().ok()),
            })
        })
        .collect()
}

/// Stacked layers bottom-first by their mount-id chain, or None,
/// mirroring Python `worktreesimage._ordered_stack`: missing or
/// duplicated ids, and any chain that isn't one line, refuse
/// rather than guess from table order.
fn ordered_audit_stack<'a>(layers: &[&'a AuditMount]) -> Option<Vec<&'a AuditMount>> {
    let mut by_id: BTreeMap<i64, &AuditMount> = BTreeMap::new();
    for layer in layers {
        if by_id.insert(layer.mount_id?, layer).is_some() {
            return None;
        }
    }
    let bottoms: Vec<&&AuditMount> = layers
        .iter()
        .filter(|layer| {
            layer
                .parent_id
                .is_none_or(|parent| !by_id.contains_key(&parent))
        })
        .collect();
    let [bottom] = bottoms.as_slice() else {
        return None;
    };
    let mut ordered = vec![**bottom];
    let mut seen: BTreeSet<i64> = bottom.mount_id.into_iter().collect();
    while ordered.len() < layers.len() {
        let top_id = ordered.last()?.mount_id;
        let next: Vec<&&AuditMount> = layers
            .iter()
            .filter(|layer| {
                layer.parent_id == top_id && layer.mount_id.is_some_and(|id| !seen.contains(&id))
            })
            .collect();
        let [next] = next.as_slice() else {
            return None;
        };
        seen.insert(next.mount_id?);
        ordered.push(**next);
    }
    Some(ordered)
}

/// The topmost mount at `point` by the mount-id chain, mirroring
/// Python `_topmost_mount_at`.
fn topmost_audit_mount<'a>(table: &'a [AuditMount], point: &Path) -> Option<&'a AuditMount> {
    let target = crate::image_mounts::normalize_absolute(point);
    let layers: Vec<&AuditMount> = table
        .iter()
        .filter(|mount| crate::image_mounts::normalize_absolute(&mount.entry.mount_point) == target)
        .collect();
    match layers.as_slice() {
        [] => None,
        [only] => Some(only),
        _ => ordered_audit_stack(&layers)?.pop(),
    }
}

/// The directory at `path`, opened without following a symlink,
/// when the lookup reaches exactly `layer` (Python
/// `_mount_visible_at`). The table still lists mounts a later
/// mount over a parent hides, so the descriptor's mount id, not
/// the listing, decides what a lookup reaches.
fn directory_on_mount(path: &Path, layer: &AuditMount) -> Option<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let mount_id = layer.mount_id?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    (fd_mount_id(file.as_raw_fd()) == Some(mount_id)).then_some(file)
}

/// Whether `path` is empty through exactly `layer`, mirroring
/// Python `_empty_directory_on_mount_refusal`: emptiness is read
/// through the descriptor whose mount id was checked, so a mount
/// covering the path between a table read and a separate listing
/// can't supply the empty directory.
fn empty_directory_on_mount(path: &Path, layer: &AuditMount) -> bool {
    let Some(file) = directory_on_mount(path, layer) else {
        return false;
    };
    let Ok(listing) = rustix::fs::Dir::read_from(&file) else {
        return false;
    };
    listing
        .into_iter()
        .all(|entry| entry.is_ok_and(|entry| matches!(entry.file_name().to_bytes(), b"." | b"..")))
}

/// Whether `source` is a whole loop device backed by
/// `image_file`, mirroring Python `loop_backing_mismatch`: the
/// path sysfs renders and the configured file must stat to the
/// same device and inode, so another project's image at the same
/// place proves nothing. That proves what the rendered path now
/// names, not the inode the kernel holds; Python carries the
/// same limit, and the audit shares it rather than diverging.
fn loop_backing_matches(source: &str, image_file: &Path, sys_block: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::MetadataExt as _;
    let Some(name) = source.strip_prefix("/dev/") else {
        return false;
    };
    let Some(digits) = name.strip_prefix("loop") else {
        return false;
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    let Ok(rendered) = std::fs::read(sys_block.join(name).join("loop/backing_file")) else {
        return false;
    };
    let backing = Path::new(std::ffi::OsStr::from_bytes(
        rendered.strip_suffix(b"\n").unwrap_or(&rendered),
    ));
    let identity = |path: &Path| {
        std::fs::metadata(path)
            .ok()
            .map(|meta| (meta.dev(), meta.ino()))
    };
    identity(backing).is_some_and(|held| Some(held) == identity(image_file))
}

/// The mount of this project's image at its configured mount
/// point, mirroring Python `_configured_image_mount`: the topmost
/// mount there must be btrfs from a loop device backed by the
/// configured image file, and a lookup must reach it.
fn configured_image_mount<'a>(
    cfg: &Cfg,
    settings: &crate::worktrees_image::WorktreesImageSettings,
    table: &'a [AuditMount],
    sys_block: &Path,
) -> Option<&'a AuditMount> {
    let point = settings.mount_point(&cfg.control, &cfg.worktrees);
    let top = topmost_audit_mount(table, &point)?;
    (top.entry.fstype == "btrfs"
        && loop_backing_matches(
            &top.entry.source,
            &settings.image_file(&cfg.root),
            sys_block,
        )
        && directory_on_mount(&point, top).is_some())
    .then_some(top)
}

/// Python `posixpath.normpath` for a mount root.
fn normpath_posix(path: &str) -> String {
    let absolute = path.starts_with('/');
    // Exactly two leading slashes survive, as in POSIX.
    let prefix = if path.starts_with("//") && !path.starts_with("///") {
        "//"
    } else if absolute {
        "/"
    } else {
        ""
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push(part);
                }
            }
            _ => parts.push(part),
        }
    }
    if parts.is_empty() {
        return if prefix.is_empty() {
            ".".to_string()
        } else {
            prefix.to_string()
        };
    }
    format!("{prefix}{}", parts.join("/"))
}

/// Python `posixpath.join(root, subvolume)` for a plain subvolume
/// name, which is never absolute by the time this runs.
fn join_mount_root(root: &str, subvolume: &str) -> String {
    if root.is_empty() || root.ends_with('/') {
        format!("{root}{subvolume}")
    } else {
        format!("{root}/{subvolume}")
    }
}

/// The slot whose recorded bind stands at `path`, mirroring
/// Python `_worktrees_bind_slot`: the canonical name, or its
/// fenced sibling `.<slot>.fenced.<generation>.<hash>`.
fn worktrees_bind_slot<'a>(
    records: &'a BTreeMap<String, crate::worktrees_image::BindRecord>,
    path: &Path,
) -> Option<&'a str> {
    let name = path.file_name()?.to_str()?;
    if let Some((slot, _record)) = records.get_key_value(name) {
        return Some(slot);
    }
    let rest = name.strip_prefix('.')?;
    let (slot, tail) = rest.rsplit_once(".fenced.")?;
    let (generation, hash) = tail.split_once('.')?;
    let generation_ok =
        !generation.is_empty() && generation.bytes().all(|byte| byte.is_ascii_digit());
    let hash_ok = hash.len() == 32
        && hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    (generation_ok && hash_ok)
        .then(|| {
            records
                .get_key_value(slot)
                .map(|(slot, _record)| slot.as_str())
        })
        .flatten()
}

/// Whether no per-slot image is recorded at `slot_path`, mirroring
/// Python `_slot_image_at`. An unreadable or malformed record
/// anywhere refuses, as `all_images` does there.
fn per_slot_image_absent(cfg: &Cfg, slot_path: &Path) -> bool {
    let images = crate::image_record::all_images(&cfg.control, |slot_type, slot| {
        crate::active_state::image_slot_candidates(cfg, slot_type, slot).unwrap_or_default()
    });
    let target = crate::image_mounts::normalize_absolute(slot_path);
    images.is_ok_and(|images| {
        images
            .iter()
            .all(|image| crate::image_mounts::normalize_absolute(&image.location) != target)
    })
}

/// The kind of this slot's own empty worktrees-image subvolume,
/// or None, mirroring Python `_empty_worktrees_image_storage_refusal`
/// as the audit reaches it (#3499). The bind layout must show
/// exactly one mount at the slot: this project's image, proven by
/// its loop backing, at this slot's subvolume, recorded or in the
/// mount-then-record crash window, with no other record targeting
/// the slot. The direct layout must show a subvolume root directly
/// under the slots directory, reached through that image. Either
/// way the slot is empty through the descriptor whose mount id
/// was checked, and a foreign or stacked mount, another project's
/// image, a per-slot image, and any content all refuse.
///
/// One table and one bind-record read serve the whole proof,
/// where Python re-reads both inside its helpers, so this judges
/// a single snapshot of each. `slot_inode` arrives as evidence
/// so a fixture can stand in for btrfs's fixed subvolume inode.
fn proven_empty_worktrees_image_kind(
    cfg: &Cfg,
    settings: &crate::worktrees_image::WorktreesImageSettings,
    slot: &str,
    slot_path: &Path,
    table: &[AuditMount],
    sys_block: &Path,
    slot_inode: Option<u64>,
) -> Option<&'static str> {
    if !per_slot_image_absent(cfg, slot_path) {
        return None;
    }
    if settings.direct() {
        let image = configured_image_mount(cfg, settings, table, sys_block)?;
        // An agent slot in the direct layout is a subvolume root
        // (inode 256) directly under the slots directory, which is
        // the image mount itself; the validate parents Python's
        // helper also allows never hold an agent row, whose paths
        // the caller has already asserted. The descriptor check
        // inside the emptiness read then keeps a foreign mount over
        // the slot from supplying the empty directory.
        let parent = slot_path
            .parent()
            .map(crate::image_mounts::normalize_absolute);
        if parent.as_deref()
            != Some(crate::image_mounts::normalize_absolute(&cfg.worktrees).as_path())
            || slot_inode != Some(256)
        {
            return None;
        }
        return empty_directory_on_mount(slot_path, image).then_some("direct");
    }
    let target = crate::image_mounts::normalize_absolute(slot_path);
    let layers: Vec<&AuditMount> = table
        .iter()
        .filter(|mount| crate::image_mounts::normalize_absolute(&mount.entry.mount_point) == target)
        .collect();
    let [top] = layers.as_slice() else {
        return None;
    };
    if top.entry.fstype != "btrfs" {
        return None;
    }
    // Absence is only a missing record file: the shared loader
    // reads a symlink, a directory, or another non-regular file as
    // no records, where Python refuses it, and the crash window
    // must not open on that.
    match std::fs::symlink_metadata(crate::worktrees_image::record_path(&cfg.control)) {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        _ => return None,
    }
    let records = crate::worktrees_image::load_bind_records(&cfg.control).ok()?;
    if let Some(record) = records.get(slot) {
        if record
            .target
            .as_deref()
            .is_some_and(|recorded| Path::new(recorded) != slot_path)
        {
            return None;
        }
    }
    if records.iter().any(|(other, record)| {
        other != slot
            && record
                .target
                .as_deref()
                .is_some_and(|recorded| Path::new(recorded) == slot_path)
    }) {
        return None;
    }
    // `_slot_storage_mismatch_for_slot` for the bind layout, the
    // per-slot image having refused above: the mount must be this
    // slot's own bind of the configured image, same device, at the
    // recorded subvolume or the slot's own name in the crash
    // window before the record landed.
    let image = configured_image_mount(cfg, settings, table, sys_block)?;
    let mut subvolume = slot.to_string();
    if let Some(bind) = worktrees_bind_slot(&records, slot_path) {
        subvolume = records.get(bind)?.subvolume.clone();
        if subvolume.is_empty()
            || matches!(subvolume.as_str(), "." | "..")
            || subvolume.contains('/')
        {
            return None;
        }
    }
    let wanted = join_mount_root(&image.entry.root, &subvolume);
    if top.entry.device != image.entry.device || normpath_posix(&top.entry.root) != wanted {
        return None;
    }
    empty_directory_on_mount(slot_path, top).then_some("bind")
}

/// One agent row's proven empty slot subvolume over injected host
/// evidence, mirroring what Python's `_absent_agent_storage`
/// asks of a row with no recovery journal (#3499): the record's
/// paths assert, every checkout path is absent (a flat checkout
/// is the slot itself), the slot proof above holds, and no fenced
/// sibling stands beside it. The unmounted leftover a crash
/// leaves never counts here, since only a journal that names the
/// planned subvolume can select it.
fn audit_empty_slot_subvolume_in(
    cfg: &Cfg,
    record: &Value,
    slot_path: &Path,
    settings: &crate::worktrees_image::WorktreesImageSettings,
    table: &[AuditMount],
    sys_block: &Path,
    slot_inode: Option<u64>,
) -> Option<&'static str> {
    use std::os::unix::ffi::OsStrExt as _;
    if record.get("slot_type").and_then(Value::as_str) != Some("agent") {
        return None;
    }
    let slot = record.get("slot").and_then(Value::as_str)?;
    assert_record_paths(cfg, record).ok()?;
    for checkout in record.get("checkouts").and_then(Value::as_array)? {
        let raw = checkout.get("path").and_then(Value::as_str)?;
        let path = stored_path(cfg, raw, "validation checkout path").ok()?;
        if path != slot_path && (path.exists() || path.is_symlink()) {
            return None;
        }
    }
    let kind = proven_empty_worktrees_image_kind(
        cfg, settings, slot, slot_path, table, sys_block, slot_inode,
    )?;
    let generation = record
        .get("generation")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let prefixes = [
        format!(".{slot}.fenced.{generation}."),
        format!(".{slot}.ownerless-agent."),
    ];
    if cfg.worktrees.is_dir() {
        for sibling in std::fs::read_dir(&cfg.worktrees).ok()? {
            let name = sibling.ok()?.file_name();
            if prefixes
                .iter()
                .any(|prefix| name.as_bytes().starts_with(prefix.as_bytes()))
            {
                return None;
            }
        }
    }
    Some(kind)
}

/// One agent row's proven empty slot subvolume, for audit
/// (#3499), mirroring Python `_audit_empty_slot_subvolume`. Only
/// an empty real directory on a worktrees-image project pays for
/// the proof, and anything it can't prove returns None so the
/// ordinary audit reasons decide.
fn audit_empty_slot_subvolume(cfg: &Cfg, record: &Value, slot_path: &Path) -> Option<&'static str> {
    use std::io::Read as _;
    use std::os::unix::fs::MetadataExt as _;
    if record.get("slot_type").and_then(Value::as_str) != Some("agent") {
        return None;
    }
    let mut section = cfg.worktrees_image.clone()?;
    // The validated config spells the Eden backing as name/suffix
    // pairs the settings parser doesn't re-read, and the proof
    // doesn't consult it.
    section.as_object_mut()?.remove("eden_backing_repo");
    let settings = crate::worktrees_image::settings_from_obj(&section).ok()?;
    let meta = std::fs::symlink_metadata(slot_path).ok()?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return None;
    }
    if std::fs::read_dir(slot_path).ok()?.next().is_some() {
        return None;
    }
    // This process's own table, as Python reads it: the descriptor
    // mount ids below only mean anything in the same namespace.
    // The bound matches `MOUNTINFO_BYTES_LIMIT`, one byte past it
    // included, so an oversized table refuses instead of arriving
    // short.
    const MOUNTINFO_BYTES_LIMIT: u64 = 64 * 1024 * 1024;
    let mut bytes = Vec::new();
    std::fs::File::open("/proc/self/mountinfo")
        .ok()?
        .take(MOUNTINFO_BYTES_LIMIT + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MOUNTINFO_BYTES_LIMIT {
        return None;
    }
    audit_empty_slot_subvolume_in(
        cfg,
        record,
        slot_path,
        &settings,
        &parse_audit_mountinfo(&String::from_utf8_lossy(&bytes)),
        Path::new("/sys/block"),
        Some(meta.ino()),
    )
}

/// Name the plan that retires a row standing as an empty
/// subvolume, with Python `_empty_slot_recovery_reason`'s exact
/// text.
fn empty_slot_recovery_reason(
    slot: &str,
    generation: i64,
    machine: &str,
    slot_path: &Path,
    row_digest: &str,
    kind: &str,
) -> String {
    let plan = format!("wrkslots recover-absent-agent-rows --row {slot}={generation}={row_digest}");
    format!(
        "slot directory stands only as its own empty worktrees-image subvolume ({kind} layout): {}; every checkout is gone, so this row is retired by recovery, not removal: on machine {machine}, run '{plan}' for the read-only plan, then repeat it with '--apply --coordinator-authorized --coordinator-pid <coordinator-pid>'; don't hand-unmount it",
        slot_path.display()
    )
}

#[cfg(test)]
mod empty_subvolume_tests {
    use super::*;

    /// A fixture whose directories carry a real mount id, so the
    /// descriptor checks run for real against a table and a loop
    /// backing file the test writes. Nothing mounts.
    struct Fixture {
        base: PathBuf,
        cfg: Cfg,
        slot_path: PathBuf,
        sys_block: PathBuf,
        mount_id: i64,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let base = std::env::temp_dir().join(format!(
                "wrkslots-audit-empty-{name}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&base);
            let slot_path = base.join("worktrees/s1");
            std::fs::create_dir_all(&slot_path).unwrap();
            std::fs::create_dir_all(base.join("worktrees/.slots-image")).unwrap();
            std::fs::create_dir_all(base.join("repo")).unwrap();
            std::fs::write(base.join("worktrees.img"), b"image").unwrap();
            std::fs::write(base.join("other.img"), b"other").unwrap();
            let sys_block = base.join("sys/block");
            std::fs::create_dir_all(sys_block.join("loop7/loop")).unwrap();
            std::fs::write(
                sys_block.join("loop7/loop/backing_file"),
                format!("{}\n", base.join("worktrees.img").display()),
            )
            .unwrap();
            let dir = std::fs::File::open(&slot_path).unwrap();
            let mount_id = fd_mount_id(dir.as_raw_fd()).expect("fixture mount id");
            Self {
                cfg: crate::active_state::test_cfg(base.clone()),
                base,
                slot_path,
                sys_block,
                mount_id,
            }
        }

        fn record(&self) -> Value {
            json!({
                "slot": "s1", "slot_type": "agent", "generation": 3,
                "machine": "node-a",
                "checkouts": [{
                    "name": "repo", "path": "worktrees/s1/repo",
                    "repository": "repo", "remote": "origin",
                    "landed_ref": "refs/remotes/origin/main", "vcs": "git",
                }],
            })
        }

        fn settings(&self, direct: bool) -> crate::worktrees_image::WorktreesImageSettings {
            crate::worktrees_image::settings_from_obj(&json!({
                "path": "worktrees.img", "size_bytes": 1073741824,
                "mount_at": if direct { "worktrees_dir" } else { "binds" },
            }))
            .unwrap()
        }

        fn line(&self, id: i64, device: &str, root: &str, point: &Path) -> String {
            format!(
                "{id} 1 {device} {root} {} rw shared:1 - btrfs /dev/loop7 rw\n",
                point.display()
            )
        }

        fn bind_table(&self, slot_root: &str) -> String {
            self.line(
                self.mount_id,
                "7:7",
                "/",
                &self.base.join("worktrees/.slots-image"),
            ) + &self.line(self.mount_id, "7:7", slot_root, &self.slot_path)
        }

        fn prove(&self, direct: bool, table: &str, inode: Option<u64>) -> Option<&'static str> {
            self.prove_record(&self.record(), direct, table, inode)
        }

        fn prove_record(
            &self,
            record: &Value,
            direct: bool,
            table: &str,
            inode: Option<u64>,
        ) -> Option<&'static str> {
            audit_empty_slot_subvolume_in(
                &self.cfg,
                record,
                &self.slot_path,
                &self.settings(direct),
                &parse_audit_mountinfo(table),
                &self.sys_block,
                inode,
            )
        }

        fn binds(&self, binds: Value) {
            std::fs::write(
                self.cfg.control.join(".worktrees-image.json"),
                json!({"binds": binds}).to_string(),
            )
            .unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    #[test]
    fn only_the_slots_own_empty_bind_proves() {
        let f = Fixture::new("bind");
        // The mount-then-record crash window, then the recorded form
        // under a subvolume name of the record's own.
        assert_eq!(f.prove(false, &f.bind_table("/s1"), None), Some("bind"));
        // A flat checkout is the slot itself, so it isn't standing
        // storage of its own.
        let mut flat = f.record();
        flat["layout"] = json!("flat");
        flat["checkouts"][0]["path"] = json!("worktrees/s1");
        assert_eq!(
            f.prove_record(&flat, false, &f.bind_table("/s1"), None),
            Some("bind")
        );
        f.binds(json!({"s1": {"subvolume": "renamed", "target": f.slot_path}}));
        assert_eq!(
            f.prove(false, &f.bind_table("/renamed"), None),
            Some("bind")
        );
        assert_eq!(f.prove(false, &f.bind_table("/s1"), None), None);
        let _ = std::fs::remove_file(f.cfg.control.join(".worktrees-image.json"));

        let good = f.bind_table("/s1");
        // A stacked mount at the slot, a foreign device, the slot's
        // mount hidden under another, and a foreign file system all
        // stay unproven, so the ordinary reasons keep them blocked.
        let stacked = good.clone() + &f.line(f.mount_id + 1, "7:7", "/s1", &f.slot_path);
        assert_eq!(f.prove(false, &stacked, None), None);
        assert_eq!(
            f.prove(false, &good.replacen("7:7 /s1", "7:9 /s1", 1), None),
            None
        );
        assert_eq!(
            f.prove(
                false,
                &good.replace(&format!("{} 1 7:7 /s1", f.mount_id), "999999 1 7:7 /s1"),
                None
            ),
            None
        );
        assert_eq!(
            f.prove(
                false,
                &good.replace("btrfs /dev/loop7 rw\n", "tmpfs tmpfs rw\n"),
                None
            ),
            None
        );
        // Another project's image at the configured point.
        std::fs::write(
            f.sys_block.join("loop7/loop/backing_file"),
            format!("{}\n", f.base.join("other.img").display()),
        )
        .unwrap();
        assert_eq!(f.prove(false, &good, None), None);
        std::fs::write(
            f.sys_block.join("loop7/loop/backing_file"),
            format!("{}\n", f.base.join("worktrees.img").display()),
        )
        .unwrap();
        // Another slot's record targeting this slot.
        f.binds(json!({"s2": {"subvolume": "s2", "target": f.slot_path}}));
        assert_eq!(f.prove(false, &good, None), None);
        let _ = std::fs::remove_file(f.cfg.control.join(".worktrees-image.json"));
        // A non-regular record file isn't the crash window.
        std::fs::create_dir(f.cfg.control.join(".worktrees-image.json")).unwrap();
        assert_eq!(f.prove(false, &good, None), None);
        std::fs::remove_dir(f.cfg.control.join(".worktrees-image.json")).unwrap();
        // Content, a standing checkout, a fenced sibling, and a
        // per-slot image record each refuse on their own.
        std::fs::write(f.slot_path.join("leftover"), b"x").unwrap();
        assert_eq!(f.prove(false, &good, None), None);
        std::fs::remove_file(f.slot_path.join("leftover")).unwrap();
        std::fs::create_dir(f.slot_path.join("repo")).unwrap();
        assert_eq!(f.prove(false, &good, None), None);
        std::fs::remove_dir(f.slot_path.join("repo")).unwrap();
        std::fs::create_dir(f.cfg.worktrees.join(".s1.fenced.3.abc")).unwrap();
        assert_eq!(f.prove(false, &good, None), None);
        std::fs::remove_dir(f.cfg.worktrees.join(".s1.fenced.3.abc")).unwrap();
        let image_dir = f.cfg.control.join("slot-images/agent/s1");
        std::fs::create_dir_all(&image_dir).unwrap();
        std::fs::write(
            image_dir.join("IMAGE.json"),
            json!({
                "schema": "wrkslots-slot-image/v1", "slot": "s1",
                "slot_type": "agent", "location": f.slot_path,
                "ceiling_bytes": 1, "state_ceiling_bytes": 1,
                "backend": "kernel", "created_at": "2026-11-07T00:00:00+00:00",
                "phase": "ready",
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(f.prove(false, &good, None), None);
    }

    #[test]
    fn a_direct_subvolume_root_proves_through_the_image() {
        let f = Fixture::new("direct");
        let table = f.line(f.mount_id, "7:7", "/", &f.cfg.worktrees);
        assert_eq!(f.prove(true, &table, Some(256)), Some("direct"));
        // A plain directory, a foreign mount over the slot (the
        // descriptor reaches another mount id), and a stacked image
        // point in no provable order all stay unproven.
        assert_eq!(f.prove(true, &table, Some(257)), None);
        assert_eq!(
            f.prove(
                true,
                &table.replace(&format!("{} 1", f.mount_id), "999999 1"),
                Some(256)
            ),
            None
        );
        let ambiguous = table.clone() + &f.line(f.mount_id, "7:7", "/", &f.cfg.worktrees);
        assert_eq!(f.prove(true, &ambiguous, Some(256)), None);
        // An ordered stack whose top is the image still proves, as
        // Python's topmost-mount rule allows.
        let ordered = f.line(999998, "0:50", "/", &f.cfg.worktrees)
            + &table.replace(
                &format!("{} 1", f.mount_id),
                &format!("{} 999998", f.mount_id),
            );
        assert_eq!(f.prove(true, &ordered, Some(256)), Some("direct"));
    }

    #[test]
    fn the_reason_and_the_handoff_exemption_match_python() {
        let f = Fixture::new("reason");
        assert_eq!(
            empty_slot_recovery_reason("s1", 3, "node-a", Path::new("/slots/s1"), "abc", "bind"),
            "slot directory stands only as its own empty worktrees-image subvolume (bind layout): /slots/s1; every checkout is gone, so this row is retired by recovery, not removal: on machine node-a, run 'wrkslots recover-absent-agent-rows --row s1=3=abc' for the read-only plan, then repeat it with '--apply --coordinator-authorized --coordinator-pid <coordinator-pid>'; don't hand-unmount it"
        );
        // A recorded read whose artifact went with the slot's
        // contents doesn't block a proven empty subvolume.
        let read = Some(Some(json!({"sha256": "x"})));
        assert!(
            handoff_read_reason(&f.cfg, &f.record(), &[], &f.slot_path, read.clone(), false)
                .is_some()
        );
        assert!(handoff_read_reason(&f.cfg, &f.record(), &[], &f.slot_path, read, true).is_none());
    }
}

#[allow(clippy::too_many_arguments)]
fn audit_record(
    _root: Option<&Path>,
    cfg: &Cfg,
    config: &Value,
    record: &Value,
    events: &[Value],
    journals: &BTreeMap<String, ValidatedJournal>,
    strays: &BTreeMap<(String, String), Vec<String>>,
    sealed_generation: Option<i64>,
    validation_paths: &[PathBuf],
    measurement: &CacheMeasurement,
    process_census: &std::sync::OnceLock<std::result::Result<ProcessSnapshot, String>>,
    census_targets: &[PathBuf],
    audit_hold: &Value,
    release_latest: Option<&Value>,
    precomputed_publication: Option<Option<(i64, Value, bool)>>,
    precomputed_read: Option<Option<Value>>,
) -> Result<(Value, bool)> {
    let slot = record
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let slot_type = record
        .get("slot_type")
        .and_then(Value::as_str)
        .unwrap_or("agent")
        .to_string();
    let machine = record
        .get("machine")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let generation = record
        .get("generation")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let owner_identity =
        crate::status_state::identity_from_value(record.get("owner").unwrap_or(&Value::Null));
    let (owner_state, owner_detail) = process_state(owner_identity.as_ref());
    let liveness = if slot_type == "validate" {
        validation_liveness(cfg, config, record, validation_paths)?
    } else {
        liveness_answer(cfg, config, record)?
    };
    let (heartbeat_age, heartbeat_expired) = heartbeat_diagnosis(record)?;
    let mut agent_running = !(liveness.state == "dead" && owner_state == "dead");
    let hold = audit_hold.clone();
    let (release, void_reason) =
        release_state_with_latest(cfg, record, events, release_latest, precomputed_publication)?;
    let release_honoured = release.is_some()
        && void_reason.is_none()
        && matches!(owner_state.as_str(), "live" | "dead")
        && record.get("owner").is_some_and(|owner| !owner.is_null());
    let release_fields = match &release {
        Some(release) => release_obj(release, void_reason.as_deref()),
        None => Value::Null,
    };
    let slot_path =
        crate::active_state::record_value_slot_directory(cfg, &slot, &slot_type, record)?;
    let slot_absent = !slot_path.exists() && !slot_path.is_symlink();
    // #3499: a row whose checkouts are gone can still stand as its
    // own empty worktrees-image subvolume, which recovery retires
    // and removal can't reach. A held row never pays for the proof,
    // as in Python, and keeps its measured cache.
    let slot_empty = if slot_absent || !hold.is_null() {
        None
    } else {
        audit_empty_slot_subvolume(cfg, record, &slot_path)
    };
    let recoverable_storage = slot_absent || slot_empty.is_some();
    // Every checkout is gone in either shape, so there are no cache
    // bytes in the slot and the census refusal isn't a blocker.
    let (cache_bytes_value, cache_status, cache_error) = if recoverable_storage {
        (json!(0), "complete", None)
    } else {
        match measurement.status {
            "complete" => (json!(measurement.bytes.unwrap_or(0)), "complete", None),
            "partial" => (Value::Null, "partial", None),
            _ => (Value::Null, "error", measurement.error.clone()),
        }
    };
    let record_sha256 = record_digest(record)?;
    let base = |verdict: &str, reasons: Vec<String>| -> Value {
        let mut row = json!({
            "slot": slot,
            "machine": machine,
            "agent": record.get("agent").cloned().unwrap_or(Value::Null),
            "slot_type": slot_type,
            "generation": generation,
            "record_sha256": record_sha256,
            "verdict": verdict,
            "reasons": reasons,
            "owner_state": owner_state,
            "liveness_state": liveness.state,
            "heartbeat_age_seconds": heartbeat_age,
            "heartbeat_expired": heartbeat_expired,
            "cache_bytes": cache_bytes_value.clone(),
            "cache_error": cache_error.clone(),
            "cache_status": cache_status,
        });
        if let Some(release) = &release {
            let _ = release;
            row.as_object_mut()
                .expect("row object")
                .insert("owner_release".to_string(), release_fields.clone());
        }
        row
    };
    if !hold.is_null() {
        let reason = hold
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut row = base("HELD", vec![reason]);
        apply_overrides(
            &mut row,
            journals,
            strays,
            &slot,
            &slot_type,
            slot_absent,
            sealed_generation,
            &cfg.control,
            &machine,
        );
        return Ok((row, agent_running));
    }
    let mut reasons: Vec<String> = Vec::new();
    let mut removal_only_reasons: Vec<String> = Vec::new();
    if !release_honoured {
        if !heartbeat_expired {
            let ttl = record
                .get("heartbeat_ttl_seconds")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            reasons.push(format!(
                "heartbeat age {heartbeat_age}s has not exceeded the {ttl}s time-to-live"
            ));
        }
        if liveness.state != "dead" {
            reasons.push(format!(
                "liveness is {}: {}",
                liveness.state, liveness.detail
            ));
        }
        if record.get("owner").is_none_or(|owner| owner.is_null()) {
            reasons
                .push("no owner process generation is recorded, so death is unknown".to_string());
            removal_only_reasons.push(reasons.last().expect("just pushed").clone());
        } else if owner_state != "dead" {
            reasons.push(format!("recorded owner is {owner_state}: {owner_detail}"));
        }
    }
    if slot_empty.is_some() {
        // The proof already asserted the record's paths and every
        // checkout's absence, so contents and checkout checks have
        // nothing to judge. Recovery refuses an unread handoff
        // exactly as removal does, though, so that check stays.
        if let Some(reason) = handoff_read_reason(
            cfg,
            record,
            events,
            &slot_path,
            precomputed_read.clone(),
            true,
        ) {
            reasons.push(reason);
        }
    } else if !slot_absent {
        if let Err(error) = crate::finish_write::assert_slot_contents(cfg, record) {
            reasons.push(error);
        } else {
            if let Some(reason) = handoff_read_reason(
                cfg,
                record,
                events,
                &slot_path,
                precomputed_read.clone(),
                false,
            ) {
                reasons.push(reason);
            }
            let checkouts = record
                .get("checkouts")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for checkout in &checkouts {
                let name = checkout
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let raw_path = checkout
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let raw_repo = checkout
                    .get("repository")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let outcome = (|| -> Result<()> {
                    let path = stored_path(cfg, raw_path, "checkout path")?;
                    let (_rel, repository) = stored_repository_path(cfg, raw_repo)?;
                    verify_existing_worktree(&repository, &path)?;
                    let branch = {
                        let output = std::process::Command::new("git")
                            .args([
                                "-C",
                                &path.to_string_lossy(),
                                "symbolic-ref",
                                "--quiet",
                                "--short",
                                "HEAD",
                            ])
                            .output()
                            .map_err(|error| format!("cannot execute Git: {error}"))?;
                        if !output.status.success() {
                            return Err(format!("checkout {name} branch changed"));
                        }
                        String::from_utf8_lossy(&output.stdout).trim().to_string()
                    };
                    if branch
                        != checkout
                            .get("branch")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                    {
                        return Err(format!("checkout {name} branch changed"));
                    }
                    let (authority, _url) = crate::finish_write::remote_authority(
                        &path,
                        checkout
                            .get("remote")
                            .and_then(Value::as_str)
                            .unwrap_or_default(),
                    )?;
                    if authority
                        != checkout
                            .get("remote_url_sha256")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                    {
                        return Err(format!("checkout {name} remote URL changed"));
                    }
                    Ok(())
                })();
                if let Err(error) = outcome {
                    reasons.push(error);
                }
            }
            // Private history in any recursive submodule blocks exactly
            // as remove refuses it (#1741); validate slots judge their
            // contents disposable and skip this scan.
            if slot_type == "agent" {
                for checkout in &checkouts {
                    let name = checkout
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let raw_path = checkout
                        .get("path")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let Ok(path) = stored_path(cfg, raw_path, "checkout path") else {
                        continue;
                    };
                    if let Some(reason) =
                        crate::remove_write::audit_private_history_reason(cfg, &slot, &name, &path)
                    {
                        reasons.push(reason);
                        break;
                    }
                }
            }
        }
    }
    if recoverable_storage {
        reasons.retain(|reason| !removal_only_reasons.contains(reason));
    }
    // An honoured release lets remove proceed past a live owner, but
    // the recover-absent commands bind the exact recorded owner
    // generation and refuse while it lives, so a live releasing
    // owner keeps either recovery shape blocked until it exits.
    if recoverable_storage && release_honoured && owner_state != "dead" {
        reasons.push(format!(
            "recorded owner is {owner_state}: {owner_detail}; the recover-absent commands require the recorded owner generation to be dead"
        ));
    }
    let mut process_census_unknown = false;
    if (release_honoured
        || (heartbeat_expired && liveness.state == "dead" && owner_state == "dead"))
        && reasons.is_empty()
        // The Rust audit has never censused an absent row, and a
        // proven empty subvolume follows that same policy here
        // (#3499); Python runs its slot-unused census for both, and
        // the recovery command re-proves and censuses before it acts.
        && !recoverable_storage
    {
        // One shared census for the whole audit, captured only when
        // a row can use it (single attempt, fail-closed like Python);
        // rows judged in parallel wait for the one capture.
        match process_census
            .get_or_init(|| capture_audit_snapshot(std::process::id() as i64, census_targets))
        {
            Err(error) => {
                reasons.push(format!("process/path census failed: {error}"));
                process_census_unknown = true;
            }
            Ok(snapshot) => {
                if let Err(error) = assert_slot_unused_snapshot(snapshot, &slot_path, false) {
                    if error.starts_with("process use is indeterminate") {
                        reasons.push(format!("process/path census failed: {error}"));
                        process_census_unknown = true;
                    } else {
                        reasons.push(error);
                        agent_running = true;
                    }
                }
            }
        }
    }
    if let Some(kind) = slot_empty {
        let row_digest = record_digest(record)?;
        reasons.push(empty_slot_recovery_reason(
            &slot,
            generation,
            &machine,
            &slot_path,
            &row_digest,
            kind,
        ));
    } else if slot_absent {
        let row_digest = record_digest(record)?;
        let plan = if slot_type == "validate" {
            format!(
                "wrkslots recover-absent-validate-rows --input FILE', where FILE holds '{{\"rows\": [{{\"generation\": {generation}, \"machine\": \"{machine}\", \"record_sha256\": \"{row_digest}\", \"slot\": \"{slot}\"}}], \"schema\": 1}}"
            )
        } else {
            format!("wrkslots recover-absent-agent-rows --row {slot}={generation}={row_digest}")
        };
        reasons.push(format!(
            "slot directory is absent: {}; nothing occupies the path, so this row is retired by recovery, not removal: on machine {machine}, run '{plan}' for the read-only plan, then repeat it with '--apply --coordinator-authorized --coordinator-pid <coordinator-pid>'",
            slot_path.display()
        ));
    }
    // A census that only ran out of its allowance (a partial one included)
    // leaves the size unknown and decides nothing (#1106); what it found
    // still blocks.
    if let Some(error) = &cache_error {
        if !recoverable_storage
            && cache_size_unknown_reason(Some(cache_status), Some(error)).is_none()
        {
            reasons.push(format!("cache inspection failed: {error}"));
        }
    }
    // RECOVERABLE is DELETABLE's counterpart for either recovery
    // shape: every proof audit makes passed except the directory's
    // ordinary existence, and the only reason is the recovery
    // command, which re-proves its own preconditions.
    let verdict = if process_census_unknown {
        "UNKNOWN"
    } else if recoverable_storage {
        if reasons.len() == 1 {
            "RECOVERABLE"
        } else {
            "BLOCKED"
        }
    } else if reasons.is_empty() {
        "DELETABLE"
    } else {
        "BLOCKED"
    };
    let mut row = base(verdict, reasons);
    // Absence alone, not recoverable storage, gates the stray
    // override, as in Python: a RECOVERABLE row isn't deletable or
    // blocked, while an empty subvolume blocked on other grounds
    // still names its stray registrations.
    apply_overrides(
        &mut row,
        journals,
        strays,
        &slot,
        &slot_type,
        slot_absent,
        sealed_generation,
        &cfg.control,
        &machine,
    );
    Ok((row, agent_running))
}

/// How every cache-census message that only an allowance ran out ends (#1106).
const CACHE_ALLOWANCE_SHORTFALL: &str = "no cache total can be published within this allowance";

/// Why an audit row's cache size is unknown when only an allowance ran out
/// (#1106), or None; see the Python edition's `_cache_size_unknown_reason`.
fn cache_size_unknown_reason(status: Option<&str>, error: Option<&str>) -> Option<String> {
    if let Some(error) = error {
        if !error.ends_with(CACHE_ALLOWANCE_SHORTFALL) {
            return None;
        }
        let option = if error.contains("directory listings") || error.contains("work units") {
            "--cache-work-limit"
        } else if error.contains("total planning") {
            "--cache-plan-total-seconds"
        } else {
            "--cache-wall-seconds"
        };
        return Some(format!(
            "{error}; rerun audit with a larger {option} for a complete total"
        ));
    }
    (status == Some("partial")).then(|| {
        "the bounded cache census is partial; rerun audit, which resumes it from its \
         --cache-census-state, or raise --cache-work-limit and --cache-wall-seconds, \
         for a complete total"
            .to_string()
    })
}

type SealTargets = Vec<(String, i64, PathBuf)>;
type SealErrors = Vec<(Option<String>, String, String)>;

struct SealTarget {
    machine: String,
    slot: String,
    generation: i64,
    path: PathBuf,
}

/// The machine a seal journal filename names, when it matches the
/// oracle's `VALIDATE-BATCH-SEAL.<machine>.journal` pattern.
fn seal_machine_from_name(name: &str) -> Option<String> {
    let middle = name
        .strip_prefix("VALIDATE-BATCH-SEAL.")?
        .strip_suffix(".journal")?;
    if middle.is_empty() || middle.len() > 64 {
        return None;
    }
    let mut chars = middle.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    if !middle
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return None;
    }
    Some(middle.to_string())
}

fn seal_actor(value: &Value, label: &str) -> Result<()> {
    if value.is_null() {
        return Err("validation-batch seal journal has no actor".to_string());
    }
    let raw = as_mapping(value, label)?;
    exact_keys(
        raw,
        &["pid", "start_ticks", "boot_id", "host_id", "cgroup_path"],
        &["namespace_pid", "pidns_inode"],
        label,
    )?;
    as_int(&raw["pid"], &format!("{label}.pid"), 1)?;
    as_int(&raw["start_ticks"], &format!("{label}.start_ticks"), 1)?;
    if let Some(value) = raw.get("namespace_pid") {
        as_int(value, &format!("{label}.namespace_pid"), 1)?;
    }
    if let Some(value) = raw.get("pidns_inode") {
        as_str(value, &format!("{label}.pidns_inode"))?;
    }
    let boot_id = as_str(&raw["boot_id"], &format!("{label}.boot_id"))?;
    let host_id = as_str(&raw["host_id"], &format!("{label}.host_id"))?;
    let cgroup_path = as_str(&raw["cgroup_path"], &format!("{label}.cgroup_path"))?;
    if boot_id.is_empty() || host_id.is_empty() || !cgroup_path.starts_with('/') {
        return Err(format!(
            "{label} has an invalid boot, machine, or cgroup identity"
        ));
    }
    Ok(())
}

fn cleanup_identity(value: &Value, label: &str) -> Result<()> {
    let values = as_list(value, label)?;
    if values.len() == 3 {
        for (index, item) in values.iter().enumerate() {
            if index < 2 {
                as_u64_int(item, &format!("{label}[{index}]"), 1)?;
            } else {
                as_int(item, &format!("{label}[{index}]"), 1)?;
            }
        }
        return Ok(());
    }
    if values.len() != 4 {
        return Err(format!(
            "{label} must contain dev, ino, file-handle type, and file-handle bytes"
        ));
    }
    for (index, item) in values.iter().enumerate().take(2) {
        as_u64_int(item, &format!("{label}[{index}]"), 1)?;
    }
    as_int(&values[2], &format!("{label}[2]"), 0)?;
    let handle = as_str(&values[3], &format!("{label}[3]"))?;
    if handle.is_empty()
        || handle.len() > 256
        || handle.len() % 2 != 0
        || !handle
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
    {
        return Err(format!(
            "{label}[3] must be bounded lowercase hexadecimal bytes"
        ));
    }
    Ok(())
}

fn cleanup_target(cfg: &Cfg, value: &Value, label: &str) -> Result<(String, i64, PathBuf)> {
    let raw = as_mapping(value, label)?;
    exact_keys(
        raw,
        &["slot", "generation", "path", "original_mode", "identity"],
        &["fs_id"],
        label,
    )?;
    if let Some(fs_id) = raw.get("fs_id") {
        // A filesystem id is an unsigned 64-bit value (#1869): it
        // routinely exceeds i64, which the writer's integers do not.
        if fs_id.as_u64().is_none() {
            return Err(format!("{label}.fs_id must be a non-negative integer"));
        }
    }
    let slot = validate_name(as_str(&raw["slot"], &format!("{label}.slot"))?, "slot")?;
    let generation = as_int(&raw["generation"], &format!("{label}.generation"), 1)?;
    // A scratch target is stored absolute (#2698), as in Python's
    // `_private_cleanup_target_from_obj`.
    let path = stored_path(
        cfg,
        as_str(&raw["path"], &format!("{label}.path"))?,
        &format!("{label}.path"),
    )?;
    let expected = slot_directory(cfg, &slot, "validate")?;
    let legacy = crate::storage_state::legacy_validate_slots_directory(cfg).join(&slot);
    if path != expected && path != legacy {
        return Err(format!(
            "{label}.path does not match validation slot {slot}"
        ));
    }
    let original_mode = as_int(&raw["original_mode"], &format!("{label}.original_mode"), 0)?;
    if original_mode > 0o7777 {
        return Err(format!("{label}.original_mode exceeds permission bits"));
    }
    cleanup_identity(&raw["identity"], &format!("{label}.identity"))?;
    Ok((slot, generation, path))
}

/// One seal journal, validated like `_validate_batch_seal_journal`.
pub(crate) fn seal_journal(cfg: &Cfg, path: &Path, value: &Value) -> Result<(String, SealTargets)> {
    let label = "validation-batch seal journal";
    let raw = as_mapping(value, label)?;
    journal_forward_compatible(raw, label)?;
    exact_keys(
        raw,
        &[
            "schema",
            "kind",
            "machine",
            "created_at",
            "actor",
            "targets",
        ],
        &JOURNAL_EXTENSION_KEYS,
        label,
    )?;
    if as_int(&raw["schema"], &format!("{label}.schema"), 0)? != 1 {
        return Err("unsupported validation-batch seal journal schema".to_string());
    }
    if raw["kind"] != Value::String("validate-batch-seal".to_string()) {
        return Err("validation-batch seal journal has the wrong operation kind".to_string());
    }
    let machine = validate_name(
        as_str(&raw["machine"], &format!("{label}.machine"))?,
        "machine",
    )?;
    let expected = cfg
        .control
        .join(format!("VALIDATE-BATCH-SEAL.{machine}.journal"));
    if path != expected {
        return Err(
            "validation-batch seal journal filename does not match its machine".to_string(),
        );
    }
    parse_timestamp(
        as_str(&raw["created_at"], &format!("{label}.created_at"))?,
        &format!("{label}.created_at"),
    )?;
    seal_actor(&raw["actor"], &format!("{label}.actor"))?;
    let items = as_list(&raw["targets"], &format!("{label}.targets"))?;
    let mut targets: Vec<(String, i64, PathBuf)> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        targets.push(cleanup_target(
            cfg,
            item,
            &format!("{label}.targets[{index}]"),
        )?);
    }
    if targets.len() > 8 {
        return Err("validation-batch seal journal exceeds the batch limit".to_string());
    }
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    if targets
        .iter()
        .any(|(slot, _generation, _path)| !seen.insert(slot.as_str()))
    {
        return Err("validation-batch seal journal repeats a slot".to_string());
    }
    Ok((machine, targets))
}

pub(crate) fn read_seal_json(path: &Path) -> Result<Value> {
    refuse_symlink(path, "validation-batch seal journal")?;
    let text = std::fs::read_to_string(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            format!("missing validation-batch seal journal: {}", path.display())
        } else {
            format!(
                "cannot read validation-batch seal journal {}: {error}",
                path.display()
            )
        }
    })?;
    serde_json::from_str(&text)
        .map_err(|error| format!("validation-batch seal journal is malformed JSON: {error}"))
}

/// Seal targets and per-journal errors, in the oracle's order: one
/// bad journal hides neither the other journals nor the rows.
fn seal_evidence(cfg: &Cfg) -> (Vec<SealTarget>, SealErrors) {
    let mut targets: Vec<SealTarget> = Vec::new();
    let mut errors: Vec<(Option<String>, String, String)> = Vec::new();
    for path in crate::heartbeat_write::seal_paths(cfg) {
        let name = path
            .file_name()
            .map(|item| item.to_string_lossy().into_owned())
            .unwrap_or_default();
        let machine = seal_machine_from_name(&name);
        let parsed = read_seal_json(&path).and_then(|value| seal_journal(cfg, &path, &value));
        match parsed {
            Ok((parsed_machine, parsed_targets)) => {
                targets.extend(parsed_targets.into_iter().map(
                    |(slot, generation, target_path)| SealTarget {
                        machine: parsed_machine.clone(),
                        slot,
                        generation,
                        path: target_path,
                    },
                ));
            }
            Err(error) => errors.push((machine, name, error)),
        }
    }
    (targets, errors)
}

/// The audit payload (`{"schema": 2, ...}`), minus the metrics phase
/// timings the oracle measures live.
pub(crate) fn harness_unpushed_state(cfg: &Cfg, record: &Value) -> Value {
    let mut checkouts: Vec<Value> = Vec::new();
    let mut any_unpushed = false;
    let mut any_unknown = false;
    if let Some(items) = record.get("checkouts").and_then(Value::as_array) {
        for checkout in items {
            let name = checkout
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let result: std::result::Result<(String, Vec<String>), String> = (|| {
                let raw_path = checkout
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let path =
                    stored_path(cfg, raw_path, "checkout path").map_err(|e| e.to_string())?;
                let raw_repo = checkout
                    .get("repository")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let (_rel, repo) =
                    stored_repository_path(cfg, raw_repo).map_err(|e| e.to_string())?;
                let head = verify_existing_worktree(&repo, &path).map_err(|e| e.to_string())?;
                let remote = checkout
                    .get("remote")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let out = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&path)
                    .args(["for-each-ref", "--format=%(refname)", "--contains", &head])
                    .arg(format!("refs/remotes/{remote}/"))
                    .output()
                    .map_err(|e| e.to_string())?;
                if !out.status.success() {
                    return Err(String::from_utf8_lossy(&out.stderr).into_owned());
                }
                let refs: Vec<String> = String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect();
                Ok((head, refs))
            })();
            match result {
                Ok((head, containing)) => {
                    let state = if containing.is_empty() {
                        "UNPUSHED-OR-STALE"
                    } else {
                        "PUBLISHED"
                    };
                    if containing.is_empty() {
                        any_unpushed = true;
                    }
                    checkouts.push(json!({"name": name, "head": head, "state": state, "containing_remote_refs": containing}));
                }
                Err(detail) => {
                    any_unknown = true;
                    checkouts.push(json!({"name": name, "head": Value::Null, "state": "UNKNOWN", "detail": detail, "containing_remote_refs": []}));
                }
            }
        }
    }
    json!({
        "slot": record.get("slot").cloned().unwrap_or(Value::Null),
        "harness_checkout_reason": record.get("harness_checkout_reason").cloned().unwrap_or(Value::Null),
        "has_unpushed_work": if any_unknown && !any_unpushed { Value::Null } else { json!(any_unpushed) },
        "checkouts": checkouts,
    })
}

/// One on-disk slot directory: (slot type, slot, full path), so
/// same-named validate directories in both roots stay distinct and
/// sort by (type, slot, path) (#2698).
type AuditDir = (String, String, PathBuf);
type AuditListing = (BTreeSet<AuditDir>, Vec<(String, PathBuf)>);

/// The slot directories audit considers, and the entries no slot can
/// be (#1113), across every census root (#2698). Absent/non-directory
/// roots are skipped; real directories only, symlink entries ignored.
fn audit_slot_root_listing(cfg: &Cfg) -> Result<AuditListing> {
    let mut on_disk: BTreeSet<AuditDir> = BTreeSet::new();
    let mut non_slot_entries: Vec<(String, PathBuf)> = Vec::new();
    for (slot_type, root_path) in crate::storage_state::slot_census_roots(cfg) {
        if !root_path.is_dir() {
            continue;
        }
        let listing = std::fs::read_dir(&root_path).map_err(|error| {
            format!(
                "cannot enumerate worktree slots in {}: {error}",
                root_path.display()
            )
        })?;
        for entry in listing {
            let entry =
                entry.map_err(|error| format!("cannot enumerate worktree slots: {error}"))?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("EVENTS.") {
                continue;
            }
            // Wrkslots storage/locks beside the slots in the nested
            // layout (Python's `_is_representation_directory`).
            if root_path == cfg.control
                && crate::storage_state::REPRESENTATION_DIRECTORIES.contains(&name.as_str())
            {
                continue;
            }
            // Validation storage itself is not an agent slot.
            if slot_type == "agent" && crate::storage_state::is_validate_storage_entry(cfg, &path) {
                continue;
            }
            if path.is_dir() && !path.is_symlink() {
                if crate::config_validate::validate_name(&name, "slot").is_err() {
                    non_slot_entries.push((slot_type.clone(), path));
                } else {
                    on_disk.insert((slot_type.clone(), name, path));
                }
            }
        }
    }
    non_slot_entries.sort_by(|a, b| {
        (&a.0, a.1.file_name(), a.1.to_string_lossy()).cmp(&(
            &b.0,
            b.1.file_name(),
            b.1.to_string_lossy(),
        ))
    });
    Ok((on_disk, non_slot_entries))
}

/// The directories records claim, each under its own root (#2698).
fn registered_audit_dirs(cfg: &Cfg, records: &[Value]) -> Result<BTreeSet<AuditDir>> {
    records
        .iter()
        .map(|record| {
            let slot_type = record
                .get("slot_type")
                .and_then(Value::as_str)
                .unwrap_or("agent")
                .to_string();
            let slot = record
                .get("slot")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let path =
                crate::active_state::record_value_slot_directory(cfg, &slot, &slot_type, record)?;
            Ok((slot_type, slot, path))
        })
        .collect()
}

/// (type, slot, path) with the path as a string, as Python sorts it:
/// `PathBuf` component order can disagree with string order.
fn sorted_audit_dirs<'a>(dirs: impl Iterator<Item = &'a AuditDir>) -> Vec<AuditDir> {
    let mut dirs: Vec<AuditDir> = dirs.cloned().collect();
    dirs.sort_by(|a, b| {
        (&a.0, &a.1, a.2.to_string_lossy()).cmp(&(&b.0, &b.1, b.2.to_string_lossy()))
    });
    dirs
}

/// The ACTIVE file's own record digests for the local shard. Audit's
/// record maps replay the event log where it derives the machine,
/// and a replayed record can differ from its file form without
/// anything changing, so the census publishes the file digest
/// Python's snapshot takes and revalidation compares the same form.
fn active_census_identities(
    root: Option<&Path>,
    machines: &[String],
) -> BTreeMap<(String, String, i64), String> {
    // Every machine the audit read, as Python's snapshot holds them:
    // an unclaimed mount follows the audit's any-identity rule, and
    // a foreign file change counts under --all-machines.
    let mut answer = BTreeMap::new();
    for machine in machines {
        let Ok((active, _order)) =
            crate::active_state::parse_state_ordered_unguarded(root, Some(machine))
        else {
            continue;
        };
        for record in active
            .get("slots")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            let key = (
                record
                    .get("machine")
                    .and_then(Value::as_str)
                    .unwrap_or(machine)
                    .to_string(),
                record
                    .get("slot")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                record
                    .get("generation")
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
            );
            if let Ok(digest) = record_digest(record) {
                answer.insert(key, digest);
            }
        }
    }
    answer
}

/// The report-only redirection-output census (#3487
/// antlir-output-routing), from the snapshot audit already took: the
/// local shard's records and the on-disk directories no local record
/// claims. A foreign record's slot directory is a local path it
/// doesn't own, so `--all-machines` neither widens the census nor
/// lets a foreign record hide a local directory. The host mount
/// table is read only when something could produce a row, under the
/// census wall, and the rows change no verdict. Rust audit has no
/// scan timeout or metrics phase, so nothing here clips the wall to
/// one; that's a pre-existing parity gap this slice doesn't widen.
fn redirection_output_rows(
    cfg: &Cfg,
    records: &[Value],
    on_disk: &BTreeSet<AuditDir>,
    active: &BTreeMap<(String, String, i64), String>,
) -> crate::redirection_census::CensusResult {
    use crate::redirection_census::{
        CensusInputs, CensusRecord, CensusResult, ProductionBtrfsReader,
    };
    // A slot box censuses nothing, before any table read, walk, or
    // command: its mounts are private to it.
    let kind = crate::image_dispatch::current_box_kind();
    if kind == crate::image_ops::BoxKind::Slot {
        return CensusResult::unavailable(crate::redirection_census::SLOT_BOX_GAP.to_string());
    }
    let local: Vec<&Value> = records
        .iter()
        .filter(|record| {
            record.get("machine").and_then(Value::as_str) == Some(cfg.machine.as_str())
        })
        .collect();
    let census_records: Vec<CensusRecord> = local
        .iter()
        .filter_map(|record| {
            let slot = record
                .get("slot")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let slot_type = record
                .get("slot_type")
                .and_then(Value::as_str)
                .unwrap_or("agent")
                .to_string();
            // `registered_audit_dirs` already refused by name any
            // record whose slot directory won't derive.
            let slot_path =
                crate::active_state::record_value_slot_directory(cfg, &slot, &slot_type, record)
                    .ok()?;
            // Every checkout whatever its VCS, through the helper
            // that doesn't inspect storage: a checkout behind a link
            // still claims its targets, and a stored path that won't
            // even spell drops that checkout while the slot row
            // refuses by name. Eden checkouts stay separate, and a
            // legacy in-slot Eden row adds `<slot>/checkout`.
            let mut known_checkouts: Vec<PathBuf> = Vec::new();
            let mut eden_checkouts: Vec<PathBuf> = Vec::new();
            for checkout in record
                .get("checkouts")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default()
            {
                let Ok(path) = crate::active_state::stored_path_reference(
                    cfg,
                    checkout
                        .get("path")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                    "checkout path",
                ) else {
                    continue;
                };
                if checkout.get("vcs").and_then(Value::as_str) == Some("eden") {
                    eden_checkouts.push(path.clone());
                }
                if !known_checkouts.contains(&path) {
                    known_checkouts.push(path);
                }
            }
            if record
                .get("checkouts")
                .and_then(Value::as_array)
                .is_some_and(|checkouts| {
                    checkouts
                        .iter()
                        .any(|checkout| checkout.get("vcs").and_then(Value::as_str) == Some("eden"))
                })
            {
                let legacy = slot_path.join("checkout");
                if !known_checkouts.contains(&legacy) {
                    known_checkouts.push(legacy);
                }
            }
            let generation = record
                .get("generation")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let record_key = (cfg.machine.clone(), slot.clone(), generation);
            // Removal derives the buck-out root from the slot
            // directory's name, so the census does too.
            let buck_out_root = slot_path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .and_then(|name| cfg.slot_buck_out_root(&name));
            Some(CensusRecord {
                buck_out_root,
                known_checkouts,
                eden_checkouts,
                generation: Some(generation),
                record_sha256: active.get(&record_key).cloned(),
                record_key,
                slot,
                machine: cfg.machine.clone(),
                slot_type,
                slot_path,
            })
        })
        .collect();
    // A census-only registered set: the audit-wide one holds every
    // shard under `--all-machines`, and a foreign record must not
    // hide the local directory its slot name derives.
    let local_owned: Vec<Value> = local.iter().map(|record| (*record).clone()).collect();
    let registered = registered_audit_dirs(cfg, &local_owned).unwrap_or_default();
    let unregistered = sorted_audit_dirs(on_disk.difference(&registered));
    let eden_mount_root = crate::active_state::eden_mount_root(cfg);
    // The wall starts before the table, so the table spends census
    // wall like the walk and the commands do.
    let started = std::time::Instant::now();
    let mounts = if crate::redirection_census::mounts_needed(
        &census_records,
        &unregistered,
        &eden_mount_root,
    ) {
        crate::redirection_census::read_host_mount_table(
            kind,
            crate::redirection_census::WALL_SECONDS - started.elapsed().as_secs_f64(),
        )
    } else {
        Ok(Vec::new())
    };
    let reader = ProductionBtrfsReader::new();
    let result = crate::redirection_census::census(&CensusInputs {
        records: &census_records,
        unregistered: &unregistered,
        eden_mount_root: &eden_mount_root,
        mounts: &mounts,
        reader: &reader,
        // A btrfs subvolume root is inode 256; the core asks only on
        // a btrfs pool.
        is_subvolume: &|_path, inode| inode == 256,
        by_uuid: Path::new("/dev/disk/by-uuid"),
        work_limit: crate::redirection_census::WORK_LIMIT,
        wall_seconds: crate::redirection_census::WALL_SECONDS,
        sysfs_root: Path::new("/sys/fs/btrfs"),
        // A coordinator box is never the host namespace; outside a
        // box the existing predicate has to prove it.
        host_namespace: kind == crate::image_ops::BoxKind::None
            && mounts.as_ref().is_ok_and(|mounts| !mounts.is_empty())
            && crate::image_dispatch::in_host_mount_namespace(),
        started: 0.0,
        clock: &move || started.elapsed().as_secs_f64(),
        utc_clock: &crate::ensure_states::utc_now,
    });
    result
}

/// The snapshot identities a census row is revalidated against: the
/// audit's own maps, plus the ACTIVE file's digests. Both sides of
/// the comparison build one, so the rule below is the audit's row
/// rule rather than a second one invented for redirections.
struct CensusIdentities<'a> {
    records: &'a BTreeMap<(String, String, i64), Value>,
    active: &'a BTreeMap<(String, String, i64), String>,
    journals: &'a BTreeMap<String, (String, String, Value)>,
    seals: &'a BTreeMap<(String, String, i64), PathBuf>,
    seal_by_slot: &'a BTreeMap<(String, String), (i64, PathBuf)>,
    seal_errors: &'a BTreeMap<(Option<String>, String), String>,
    on_disk: &'a BTreeSet<AuditDir>,
}

/// Mark census rows whose registry moved under the audit. A provable
/// or inferred row follows its record, journal, and seal, plus a
/// bounded reread of its redirection record; a directory row goes
/// stale when its directory left the on-disk set or its record
/// digest changed; an unclaimed mount row stays current only when
/// every snapshot identity still matches. The census describes the
/// original snapshot, so late-appearing slots gain no census rows.
fn revalidate_redirection_rows(
    rows: &mut [crate::redirection_census::CensusRow],
    snapshot: &CensusIdentities,
    current: &CensusIdentities,
) {
    let anything_changed = snapshot.records != current.records
        || snapshot.active != current.active
        || snapshot.journals != current.journals
        || snapshot.seals != current.seals
        || snapshot.seal_errors != current.seal_errors
        || snapshot.on_disk != current.on_disk;
    for row in rows {
        let provenance = &row.provenance;
        let digest_changed = provenance.redirection_record.as_ref().is_some_and(|path| {
            crate::redirection_census::redirection_record_sha256(path)
                != provenance.redirection_record_sha256
        });
        let stale = if let Some(key) = &provenance.record_key {
            snapshot.records.get(key) != current.records.get(key)
                || snapshot.active.get(key) != current.active.get(key)
                || snapshot.journals.get(&key.1) != current.journals.get(&key.1)
                || snapshot.seal_by_slot.get(&(key.0.clone(), key.1.clone()))
                    != current.seal_by_slot.get(&(key.0.clone(), key.1.clone()))
                || digest_changed
        } else if let Some(directory) = &provenance.origin_directory {
            !current.on_disk.contains(directory) || digest_changed
        } else {
            anything_changed
        };
        if stale {
            row.mark_stale();
        }
    }
}

#[cfg(test)]
mod redirection_revalidation_tests {
    use super::*;
    use crate::redirection_census::{CensusRow, Provenance};

    /// Owned maps one side of the comparison can borrow.
    #[derive(Default, Clone)]
    struct Maps {
        records: BTreeMap<(String, String, i64), Value>,
        active: BTreeMap<(String, String, i64), String>,
        journals: BTreeMap<String, (String, String, Value)>,
        seals: BTreeMap<(String, String, i64), PathBuf>,
        seal_by_slot: BTreeMap<(String, String), (i64, PathBuf)>,
        seal_errors: BTreeMap<(Option<String>, String), String>,
        on_disk: BTreeSet<AuditDir>,
    }

    impl Maps {
        fn identities(&self) -> CensusIdentities<'_> {
            CensusIdentities {
                records: &self.records,
                active: &self.active,
                journals: &self.journals,
                seals: &self.seals,
                seal_by_slot: &self.seal_by_slot,
                seal_errors: &self.seal_errors,
                on_disk: &self.on_disk,
            }
        }
    }

    fn row(provenance: Provenance) -> CensusRow {
        CensusRow {
            json: json!({
                "classification": "provable",
                "measured_at": "2026-12-28T12:00:00+00:00",
                "ordinary_allocated_bytes": 4096,
                "subvolumes": [{"path": "/x", "root_id": 256}],
                "subvolume_list_complete": true,
                "gaps": [],
            }),
            provenance,
        }
    }

    #[test]
    fn stale_rows_lose_bytes_and_unchanged_rows_keep_them() {
        let base = std::env::temp_dir().join(format!(
            "wrkslots-redirection-revalidation-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let record_file = base.join("wrkslots-redirections.json");
        std::fs::write(&record_file, "{\"schema\": 1, \"redirections\": {}}").unwrap();
        let digest = crate::redirection_census::redirection_record_sha256(&record_file);
        assert!(digest.is_some());
        let key = ("node-a".to_string(), "eden-a".to_string(), 7);
        let directory = (
            "agent".to_string(),
            "orphan".to_string(),
            base.join("orphan"),
        );
        let mut snapshot = Maps::default();
        snapshot
            .records
            .insert(key.clone(), json!({"slot": "eden-a"}));
        snapshot.active.insert(key.clone(), "digest-a".to_string());
        snapshot.on_disk.insert(directory.clone());
        let rows = || {
            vec![
                row(Provenance {
                    record_key: Some(key.clone()),
                    redirection_record: Some(record_file.clone()),
                    redirection_record_sha256: digest.clone(),
                    ..Provenance::default()
                }),
                row(Provenance {
                    origin_directory: Some(directory.clone()),
                    redirection_record: Some(record_file.clone()),
                    redirection_record_sha256: digest.clone(),
                    ..Provenance::default()
                }),
                // An unclaimed mount row claims no identity of its own.
                row(Provenance::default()),
            ]
        };
        let gap = "registry changed during audit; this row was measured against a stale snapshot";
        let check = |rows: &[CensusRow], stale: [bool; 3]| {
            for (row, stale) in rows.iter().zip(stale) {
                if stale {
                    assert_eq!(row.json["ordinary_allocated_bytes"], Value::Null);
                    assert_eq!(row.json["subvolumes"], json!([]));
                    assert_eq!(row.json["subvolume_list_complete"], Value::Null);
                    assert_eq!(row.json["gaps"], json!([gap]));
                    // Identity and the measurement's time stand.
                    assert_eq!(row.json["measured_at"], "2026-12-28T12:00:00+00:00");
                } else {
                    assert_eq!(row.json["ordinary_allocated_bytes"], 4096);
                    assert_eq!(row.json["gaps"], json!([]));
                }
            }
        };
        // Nothing moved: every row keeps its bytes.
        let mut kept = rows();
        revalidate_redirection_rows(&mut kept, &snapshot.identities(), &snapshot.identities());
        check(&kept, [false, false, false]);
        // The slot was removed: its rows go stale, the directory row
        // doesn't, and the unclaimed mount follows any identity.
        let mut current = snapshot.clone();
        current.records.clear();
        current.active.clear();
        let mut kept = rows();
        revalidate_redirection_rows(&mut kept, &snapshot.identities(), &current.identities());
        check(&kept, [true, false, true]);
        // A journal for another slot touches only the mount row.
        let mut current = snapshot.clone();
        current.journals.insert(
            "other".to_string(),
            ("node-a".to_string(), "create".to_string(), json!({})),
        );
        let mut kept = rows();
        revalidate_redirection_rows(&mut kept, &snapshot.identities(), &current.identities());
        check(&kept, [false, false, true]);
        // The directory left the on-disk set.
        let mut current = snapshot.clone();
        current.on_disk.clear();
        let mut kept = rows();
        revalidate_redirection_rows(&mut kept, &snapshot.identities(), &current.identities());
        check(&kept, [false, true, true]);
        // The redirection record itself changed under both rows that
        // read it, however still the registry stood.
        std::fs::write(
            &record_file,
            "{\"schema\": 1, \"redirections\": {\"x\": {}}}",
        )
        .unwrap();
        let mut kept = rows();
        revalidate_redirection_rows(&mut kept, &snapshot.identities(), &snapshot.identities());
        check(&kept, [true, true, false]);
        let _ = std::fs::remove_dir_all(&base);
    }
}

pub(crate) fn parse_audit(
    root: Option<&Path>,
    machine_override: Option<&str>,
    census: CensusRequest,
    all_machines: bool,
    jobs: Option<i64>,
) -> Result<Value> {
    let jobs = audit_jobs(jobs)?;
    if census.work_limit < 1 {
        return Err("--cache-work-limit must be positive".to_string());
    }
    if !census.wall_seconds.is_finite() || census.wall_seconds <= 0.0 {
        return Err("--cache-wall-seconds must be finite and positive".to_string());
    }
    let (cfg, selected) = load_cfg(root, machine_override)?;
    let config = load_config(root, machine_override)?;
    refuse_partial_state_allow_seals(&cfg.control)?;
    validate_global(root, &cfg)?;
    let machines = discover_machines(&cfg.control)?;
    // #873: verdicts cover the local machine's shard by default; a
    // foreign shard is noted, never allowed to skew a local verdict.
    // Global validation above still runs (a malformed shard refuses),
    // and event chains stay global because journal validation is a
    // control-plane gate, as in the Python reader.
    let _ = selected;
    let foreign_notes: Vec<Value> = if all_machines {
        Vec::new()
    } else {
        crate::global_state::foreign_shard_notes(&cfg.control, &cfg.machine)?
    };
    let read_machines: Vec<String> = if all_machines {
        machines.clone()
    } else if machines.contains(&cfg.machine) {
        vec![cfg.machine.clone()]
    } else {
        Vec::new()
    };
    let mut records: Vec<Value> = Vec::new();
    let mut all_records: Vec<Value> = Vec::new();
    let mut shard_revisions: Vec<(String, i64)> = Vec::new();
    let mut events_by_machine: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut documents: Vec<Value> = Vec::new();
    for machine in &machines {
        let document = active_document_unguarded(root, &cfg, machine)?;
        shard_revisions.push((
            machine.clone(),
            document
                .get("revision")
                .and_then(Value::as_i64)
                .unwrap_or(0),
        ));
        if let Some(slots) = document.get("slots").and_then(Value::as_array) {
            all_records.extend(slots.iter().cloned());
            if read_machines.contains(machine) {
                records.extend(slots.iter().cloned());
            }
        }
        let directory = cfg.control.join(format!("EVENTS.{machine}"));
        let events = if directory.is_dir() {
            load_event_chain_filtered(&directory, machine, AUDIT_RETAINED_EVENT_KINDS)?
        } else {
            Vec::new()
        };
        events_by_machine.insert(machine.clone(), events);
        documents.push(document);
    }
    // Derived finals too, once (#2698): validate_global judged the
    // snapshots in Python's order; a spliced row names no shard early.
    crate::active_state::assert_validate_root_config_matches_documents(&cfg, &documents)?;
    // Journal validation stays global (a control-plane gate, as in the
    // Python reader); only the row association below is machine-scoped.
    let journals = validated_journals(&cfg, &config, &events_by_machine, &all_records)?;
    let mut journal_checkouts: BTreeMap<String, Vec<JournalCheckout>> = BTreeMap::new();
    let mut journals_by_path: Vec<&ValidatedJournal> = journals.values().collect();
    journals_by_path.sort_by(|left, right| left.path.cmp(&right.path));
    for journal in journals_by_path {
        journal_checkouts.insert(
            journal.slot.clone(),
            journal_cache_checkouts(&cfg, journal)?,
        );
    }
    let (seal_targets, seal_errors) = seal_evidence(&cfg);
    let (seal_targets, seal_errors) = if all_machines {
        (seal_targets, seal_errors)
    } else {
        (
            seal_targets
                .into_iter()
                .filter(|target| target.machine == cfg.machine)
                .collect(),
            seal_errors
                .into_iter()
                .filter(|(machine, _name, _error)| machine.as_deref() == Some(cfg.machine.as_str()))
                .collect(),
        )
    };
    // Per-record snapshot identities for the stale-snapshot
    // revalidation below: a later change invalidates only the row
    // whose own identity changed, appeared, or disappeared.
    // The census's ACTIVE digests join the snapshot here, not at
    // census time: a file that moves between the records and the
    // census must not lend its newer digest to older records.
    let snapshot_active = active_census_identities(root, &read_machines);
    let snapshot_records: BTreeMap<(String, String, i64), Value> = records
        .iter()
        .map(|record| {
            (
                (
                    record
                        .get("machine")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    record
                        .get("slot")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    record
                        .get("generation")
                        .and_then(Value::as_i64)
                        .unwrap_or(0),
                ),
                record.clone(),
            )
        })
        .collect();
    let snapshot_by_slot: BTreeMap<(String, String), (i64, Value)> = records
        .iter()
        .map(|record| {
            (
                (
                    record
                        .get("machine")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    record
                        .get("slot")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                ),
                (
                    record
                        .get("generation")
                        .and_then(Value::as_i64)
                        .unwrap_or(0),
                    record.clone(),
                ),
            )
        })
        .collect();
    let snapshot_journals: BTreeMap<String, (String, String, Value)> = journals
        .iter()
        .map(|(slot, journal)| {
            (
                slot.clone(),
                (
                    journal.machine.clone(),
                    journal.state.clone(),
                    journal.raw.clone(),
                ),
            )
        })
        .collect();
    let snapshot_seals: BTreeMap<(String, String, i64), PathBuf> = seal_targets
        .iter()
        .map(|target| {
            (
                (
                    target.machine.clone(),
                    target.slot.clone(),
                    target.generation,
                ),
                target.path.clone(),
            )
        })
        .collect();
    let snapshot_seal_by_slot: BTreeMap<(String, String), (i64, PathBuf)> = seal_targets
        .iter()
        .map(|target| {
            (
                (target.machine.clone(), target.slot.clone()),
                (target.generation, target.path.clone()),
            )
        })
        .collect();
    let snapshot_seal_errors: BTreeMap<(Option<String>, String), String> = seal_errors
        .iter()
        .map(|(machine, name, error)| ((machine.clone(), name.clone()), error.clone()))
        .collect();
    let mut seal_by_slot: BTreeMap<(String, String), (i64, PathBuf)> = BTreeMap::new();
    for target in &seal_targets {
        seal_by_slot.insert(
            (target.machine.clone(), target.slot.clone()),
            (target.generation, target.path.clone()),
        );
    }
    let mut represented_seals: BTreeSet<(String, String, i64)> = BTreeSet::new();
    // Stray Git registrations inside the managed root.
    let mut strays: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    let git_doc = crate::git_storage_state::parse_storage_git(root)?;
    if let Some(findings) = git_doc.get("findings").and_then(Value::as_array) {
        for finding in findings {
            // Row scope only (#2698): a same-named directory under
            // the other validate root is already BLOCKED on its own
            // and must not attach its registration to the row.
            if finding.get("kind").and_then(Value::as_str) == Some("git-registration-without-row")
                && finding.get("scope").and_then(Value::as_str) == Some("row")
            {
                let key = (
                    finding
                        .get("slot_type")
                        .and_then(Value::as_str)
                        .unwrap_or("agent")
                        .to_string(),
                    finding
                        .get("slot")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                );
                strays.entry(key).or_default().push(
                    finding
                        .get("detail")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                );
            }
        }
    }
    // On-disk slot directories.
    let (on_disk, non_slot_entries) = audit_slot_root_listing(&cfg)?;
    let registered = registered_audit_dirs(&cfg, &records)?;
    // Row association is machine-scoped (#873): a foreign journal never
    // attaches to a local row or plans a local cache subject.  The
    // identity maps above keep every journal, as in the Python reader.
    let row_journals: BTreeMap<String, ValidatedJournal> = journals
        .iter()
        .filter(|(_slot, journal)| all_machines || journal.machine == cfg.machine)
        .map(|(slot, journal)| (slot.clone(), journal.clone()))
        .collect();
    let snapshot_on_disk: BTreeSet<AuditDir> = on_disk.clone();
    // The redirection census measures the snapshot this audit just
    // took, before cache planning, so a registry or on-disk change
    // during it is one the stale-snapshot revalidation below still
    // sees. It's report only either way, and the verdicts never read
    // its rows.
    let mut redirection_output =
        redirection_output_rows(&cfg, &records, &snapshot_on_disk, &snapshot_active);
    let validation_paths: Vec<PathBuf> = records
        .iter()
        .filter(|record| record.get("slot_type").and_then(Value::as_str) == Some("validate"))
        .flat_map(|record| validation_row_paths(&cfg, record))
        .collect();
    let plan_mounts = read_plan_mounts();
    // Planning targets in the oracle's order: every record, then
    // unregistered agent slots. Each target plans with a fair
    // share of what earlier targets left of the work and wall
    // allowances. An unregistered validation directory plans no
    // caches, but is still an (empty) census subject below.
    // Target positions follow the oracle: records first, then
    // unregistered agent slots in sorted order; a journal slot
    // plans from its journaled checkouts.
    enum TargetAction {
        Unregistered(String, String),
        Journal(String),
    }
    let mut target_actions: Vec<TargetAction> = Vec::new();
    for (slot_type, slot, _path) in on_disk.difference(&registered) {
        if slot_type != "agent" {
            continue;
        }
        if row_journals.contains_key(slot) {
            target_actions.push(TargetAction::Journal(slot.clone()));
        } else {
            target_actions.push(TargetAction::Unregistered(slot_type.clone(), slot.clone()));
        }
    }
    let target_count = records.len() + target_actions.len();
    let mut census_subjects: Vec<CensusSubject> = Vec::new();
    let mut unregistered_subjects: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut journal_subjects: BTreeMap<String, usize> = BTreeMap::new();
    if !census.plan_total_seconds.is_finite() || census.plan_total_seconds <= 0.0 {
        return Err("--cache-plan-total-seconds must be finite and positive".to_string());
    }
    let mut plan_work_consumed: i64 = 0;
    // Work divides what earlier subjects left; wall does not: each
    // subject gets the full allowance, so a slow-but-completing walk
    // is not starved by the number of subjects, but no subject gets
    // more than the audit's planning total has left (as the oracle).
    let mut plan_total_left = census.plan_total_seconds;
    let make_budget = |position: usize, consumed: i64, total_left: f64| PlanBudget {
        work_limit: (census.work_limit - consumed) / (target_count - position) as i64,
        work_consumed: 0,
        seconds: census.wall_seconds.min(total_left),
        plan_total: census.plan_total_seconds,
        wall_total: census.wall_seconds,
        spent: 0.0,
    };
    for (position, record) in records.iter().enumerate() {
        let mut budget = make_budget(position, plan_work_consumed, plan_total_left);
        let (roots, error) = cache_roots(&cfg, &config, record, &mut budget, &plan_mounts);
        plan_work_consumed += budget.work_consumed;
        plan_total_left = (plan_total_left - budget.spent).max(0.0);
        let machine = record
            .get("machine")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let slot = record
            .get("slot")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let generation = record
            .get("generation")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        census_subjects.push(CensusSubject {
            key: format!("record:{machine}:{slot}:{generation}"),
            caches: roots,
            error,
        });
    }
    for (offset, action) in target_actions.iter().enumerate() {
        let position = records.len() + offset;
        let mut budget = make_budget(position, plan_work_consumed, plan_total_left);
        match action {
            TargetAction::Unregistered(slot_type, slot) => {
                let subject_key = format!("unregistered:{slot_type}:{slot}");
                let subject = unregistered_cache_subject(
                    &cfg,
                    &config,
                    &subject_key,
                    slot,
                    &mut budget,
                    &plan_mounts,
                );
                plan_work_consumed += budget.work_consumed;
                plan_total_left = (plan_total_left - budget.spent).max(0.0);
                unregistered_subjects
                    .insert((slot_type.clone(), slot.clone()), census_subjects.len());
                census_subjects.push(subject);
            }
            TargetAction::Journal(slot) => {
                let checkouts = journal_checkouts.get(slot).cloned().unwrap_or_default();
                let subject_key = format!("unregistered:agent:{slot}");
                let subject = journal_cache_subject(
                    &cfg,
                    &config,
                    &subject_key,
                    &checkouts,
                    &mut budget,
                    &plan_mounts,
                );
                plan_work_consumed += budget.work_consumed;
                plan_total_left = (plan_total_left - budget.spent).max(0.0);
                journal_subjects.insert(slot.clone(), census_subjects.len());
                census_subjects.push(subject);
            }
        }
    }
    // Empty subjects, as Python's `cache_planned[subject] = ()`
    // (#2698): no planning share, but the census subject count and
    // the persisted `next_subject` rotation include them, keyed by
    // path because one validate name can sit in both roots.
    for (slot_type, _slot, path) in on_disk.difference(&registered) {
        if slot_type != "agent" {
            census_subjects.push(CensusSubject {
                key: format!("unregistered:{slot_type}:{}", path.display()),
                caches: Vec::new(),
                error: None,
            });
        }
    }
    let registry_revision = {
        use sha2::Digest as _;
        let mut shards = shard_revisions.clone();
        shards.sort();
        let identity: Vec<Value> = shards
            .iter()
            .map(|(machine, revision)| json!({"machine": machine, "revision": revision}))
            .collect();
        let digest = sha2::Sha256::digest(
            serde_json::to_string(&Value::Array(identity))
                .unwrap_or_default()
                .as_bytes(),
        );
        digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    let census_measurements = cache_census(&cfg, &census_subjects, &census, &registry_revision)?;
    let process_census: std::sync::OnceLock<std::result::Result<ProcessSnapshot, String>> =
        std::sync::OnceLock::new();
    // Every registered slot directory, as the Python audit passes them
    // all to its one shared census.
    let census_targets: Vec<PathBuf> = records
        .iter()
        .filter_map(|record| {
            let slot = record.get("slot").and_then(Value::as_str)?;
            let slot_type = record
                .get("slot_type")
                .and_then(Value::as_str)
                .unwrap_or("agent");
            crate::active_state::record_value_slot_directory(&cfg, slot, slot_type, record).ok()
        })
        .collect();
    // Registered rows are judged by a bounded pool (#1200
    // rust-status-consistency), as the Python audit does; rows keep
    // their registry order and the first refusal in that order wins.
    // Holds and owner releases are folds over a machine's whole event
    // log, replayed once per machine here and handed to every row.
    // Replaying them per row (reloading the chain for each) made
    // judging quadratic in the fleet (#1284).
    let mut audit_holds: BTreeMap<(String, String), Value> = BTreeMap::new();
    let mut audit_releases: BTreeMap<(String, String, i64), Value> = BTreeMap::new();
    {
        let mut machines_seen: BTreeSet<String> = BTreeSet::new();
        for record in &records {
            let machine = record
                .get("machine")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !machines_seen.insert(machine.to_string()) {
                continue;
            }
            let machine_events: &[Value] = match events_by_machine.get(machine) {
                Some(events) => events.as_slice(),
                None => &[],
            };
            for ((slot, generation), event) in latest_release_events(machine_events) {
                audit_releases.insert((machine.to_string(), slot, generation), event);
            }
            let directory = cfg.control.join(format!("EVENTS.{machine}"));
            match event_log_status(&directory) {
                EventLogStatus::Invalid(message) => return Err(message),
                EventLogStatus::Derived => {
                    let slots: BTreeSet<String> = records
                        .iter()
                        .filter(|item| item.get("machine").and_then(Value::as_str) == Some(machine))
                        .filter_map(|item| {
                            item.get("slot").and_then(Value::as_str).map(str::to_string)
                        })
                        .collect();
                    for (slot, hold) in holds_from_events(machine_events, machine, &slots) {
                        audit_holds.insert((machine.to_string(), slot), hold);
                    }
                }
                EventLogStatus::Snapshot => {
                    for item in records
                        .iter()
                        .filter(|item| item.get("machine").and_then(Value::as_str) == Some(machine))
                    {
                        let slot = item.get("slot").and_then(Value::as_str).unwrap_or_default();
                        audit_holds.insert(
                            (machine.to_string(), slot.to_string()),
                            crate::hold_state::parse_hold(root, Some(machine), slot)?,
                        );
                    }
                }
            }
        }
    }
    // Handoff publications and reads likewise: one pass per machine
    // for every generation, not one log rescan per row (#1794).
    let mut audit_publications: BTreeMap<(String, String, i64), (i64, Value, bool)> =
        BTreeMap::new();
    let mut audit_reads: BTreeMap<(String, String, i64), Value> = BTreeMap::new();
    for (machine, machine_events) in &events_by_machine {
        for ((slot, generation), publication) in handoff_publications(machine_events) {
            audit_publications.insert((machine.clone(), slot, generation), publication);
        }
        for ((slot, generation), read) in latest_handoff_reads(machine_events) {
            audit_reads.insert((machine.clone(), slot, generation), read);
        }
    }
    let judge = |index: usize| -> Result<(Value, bool)> {
        let record = &records[index];
        let machine = record
            .get("machine")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let slot = record
            .get("slot")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let generation = record
            .get("generation")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let sealed = seal_by_slot.get(&(machine.to_string(), slot.to_string()));
        let events: &[Value] = match events_by_machine.get(machine) {
            Some(events) => events.as_slice(),
            None => &[],
        };
        let hold = match audit_holds.get(&(machine.to_string(), slot.to_string())) {
            Some(hold) => hold.clone(),
            None => current_hold(root, &cfg, machine, slot)?,
        };
        let release_latest =
            audit_releases.get(&(machine.to_string(), slot.to_string(), generation));
        audit_record(
            root,
            &cfg,
            &config,
            record,
            events,
            &row_journals,
            &strays,
            sealed.map(|(generation, _path)| *generation),
            &validation_paths,
            &census_measurements[index],
            &process_census,
            &census_targets,
            &hold,
            release_latest,
            Some(
                audit_publications
                    .get(&(machine.to_string(), slot.to_string(), generation))
                    .cloned(),
            ),
            Some(
                audit_reads
                    .get(&(machine.to_string(), slot.to_string(), generation))
                    .cloned(),
            ),
        )
    };
    let judged = judge_in_pool(records.len(), jobs, judge);
    // Row identity rides along until revalidation finishes (#2698):
    // only an on-disk unregistered row carries its directory.
    let mut rows: Vec<(Value, Option<AuditDir>)> = Vec::new();
    let mut running_agent_count: i64 = 0;
    for (record, verdict) in records.iter().zip(judged) {
        let machine = record
            .get("machine")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let slot = record
            .get("slot")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let sealed = seal_by_slot.get(&(machine.to_string(), slot.to_string()));
        let (mut row, running) = verdict?;
        if crate::status_state::owner_unbound(record) {
            // #2645, output only (outside audit_record, as Python adds it
            // outside _audit_record): an unbound owner is unknown, never dead.
            if let Some(object) = row.as_object_mut() {
                object.insert("owner_binding".to_string(), json!("unbound"));
            }
        }
        running_agent_count += i64::from(running);
        if let Some((generation, _path)) = sealed {
            represented_seals.insert((machine.to_string(), slot.to_string(), *generation));
        }
        rows.push((row, None));
    }
    for dir in sorted_audit_dirs(on_disk.difference(&registered)) {
        let (slot_type, slot, path) = &dir;
        let journal = row_journals.get(slot);
        // Journals stay name-attributed; a seal names one canonical
        // directory, so only it is sealed (#2698), as Python.
        let sealed = seal_by_slot
            .get(&(selected.clone(), slot.clone()))
            .filter(|(_generation, sealed_path)| sealed_path == path);
        let (reason, owner_state) = if let Some(journal) = journal {
            (
                format!(
                    "interrupted {} requires wrkslots recover",
                    journal.state.replace('-', " ")
                ),
                journal.state.clone(),
            )
        } else if sealed.is_some() {
            (
                audit_seal_reason(&cfg.control, &selected),
                "validation-batch-seal".to_string(),
            )
        } else if slot_type == "validate" {
            (
                "validation directory has no active registry row; preserve and inspect it, and use import-existing only for a demonstrably live owner; destructive ownerless Git worktree recovery is disabled".to_string(),
                "unregistered".to_string(),
            )
        } else {
            (
                "directory has no active registry row; inspect or import it".to_string(),
                "unregistered".to_string(),
            )
        };
        // Python: the seal's generation rides along even beside a
        // journal, whose machine wins.
        let machine_value = if let Some(journal) = journal {
            json!(journal.machine)
        } else if sealed.is_some() {
            json!(selected)
        } else {
            Value::Null
        };
        let generation_value = sealed.map_or(Value::Null, |(generation, _)| json!(generation));
        // A validation directory's census subject is empty, so the
        // oracle's census reports it complete with no bytes. An
        // agent slot's caches were planned as a census subject,
        // from its directory or from its journal.
        let (cache_bytes, cache_error, cache_status) = if slot_type == "validate" {
            (json!(0), Value::Null, "complete")
        } else if let Some(measurement) = journal_subjects
            .get(slot)
            .or_else(|| unregistered_subjects.get(&(slot_type.clone(), slot.clone())))
            .map(|index| &census_measurements[*index])
        {
            match measurement.status {
                "complete" => (
                    json!(measurement.bytes.unwrap_or(0)),
                    Value::Null,
                    "complete",
                ),
                "partial" => (Value::Null, Value::Null, "partial"),
                _ => (
                    Value::Null,
                    measurement
                        .error
                        .clone()
                        .map_or(Value::Null, |error| json!(error)),
                    "error",
                ),
            }
        } else {
            (
                Value::Null,
                json!(format!(
                    "unregistered slot {slot} contains no Git checkouts"
                )),
                "error",
            )
        };
        rows.push((
            json!({
                "slot": slot,
                "slot_type": slot_type,
                "machine": machine_value,
                "agent": Value::Null,
                "generation": generation_value,
                "record_sha256": Value::Null,
                "verdict": "BLOCKED",
                "reasons": [reason],
                "owner_state": owner_state,
                "liveness_state": "unverifiable",
                "cache_bytes": cache_bytes,
                "cache_error": cache_error,
                "cache_status": cache_status,
            }),
            Some(dir.clone()),
        ));
        if let Some((generation, _path)) = sealed {
            represented_seals.insert((selected.clone(), slot.clone(), *generation));
        }
    }
    for journal in row_journals.values() {
        let known = registered.iter().any(|dir| dir.1 == journal.slot)
            || on_disk.iter().any(|dir| dir.1 == journal.slot);
        if known {
            continue;
        }
        rows.push((
            json!({
                "slot": journal.slot,
                "slot_type": Value::Null,
                "machine": journal.machine,
                "agent": Value::Null,
                "generation": Value::Null,
                "record_sha256": Value::Null,
                "verdict": "BLOCKED",
                "reasons": [format!(
                    "interrupted {} requires wrkslots recover",
                    journal.state.replace('-', " ")
                )],
                "owner_state": journal.state,
                "liveness_state": "unverifiable",
                "cache_bytes": 0,
                "cache_error": Value::Null,
                "cache_status": "complete",
            }),
            None,
        ));
    }
    for target in &seal_targets {
        if represented_seals.contains(&(
            target.machine.clone(),
            target.slot.clone(),
            target.generation,
        )) {
            continue;
        }
        rows.push((
            json!({
                "slot": target.slot,
                "slot_type": "validate",
                "machine": target.machine,
                "agent": Value::Null,
                "generation": target.generation,
                "record_sha256": Value::Null,
                "verdict": "BLOCKED",
                "reasons": [format!(
                    "{}; recorded path={}",
                    audit_seal_reason(&cfg.control, &target.machine),
                    target.path.display()
                )],
                "owner_state": "validation-batch-seal",
                "liveness_state": "unverifiable",
                "cache_bytes": 0,
                "cache_error": Value::Null,
                "cache_status": "complete",
            }),
            None,
        ));
    }
    for (machine, journal_name, error) in &seal_errors {
        rows.push((
            json!({
                "slot": journal_name,
                "slot_type": "validate",
                "machine": machine,
                "agent": Value::Null,
                "generation": Value::Null,
                "record_sha256": Value::Null,
                "verdict": "UNKNOWN",
                "reasons": [format!(
                    "validation-batch seal evidence is unreadable: {error}"
                )],
                "owner_state": "validation-batch-seal",
                "liveness_state": "unverifiable",
                "cache_bytes": 0,
                "cache_error": Value::Null,
                "cache_status": "complete",
            }),
            None,
        ));
    }
    rows.sort_by(|a, b| {
        a.0.get("slot")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .cmp(b.0.get("slot").and_then(Value::as_str).unwrap_or_default())
    });
    // Revalidate the snapshot before publishing (#797): planning and
    // census ran outside the state lock, so a registry change in
    // between must not be published as current. Invalidation is per
    // record: only a row whose own record, journal, or seal identity
    // changed, appeared, or disappeared becomes UNKNOWN.
    let stale_reason = "registry changed during audit; this row was measured \
         against a stale snapshot and is reported as unknown";
    let record_key = |record: &Value| -> (String, String, i64) {
        (
            record
                .get("machine")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            record
                .get("slot")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            record
                .get("generation")
                .and_then(Value::as_i64)
                .unwrap_or(0),
        )
    };
    let current_machines = discover_machines(&cfg.control)?;
    let mut current_records_list: Vec<Value> = Vec::new();
    let mut current_all_records: Vec<Value> = Vec::new();
    let mut current_documents: Vec<Value> = Vec::new();
    for machine in &current_machines {
        let document = active_document_unguarded(root, &cfg, machine)?;
        if let Some(slots) = document.get("slots").and_then(Value::as_array) {
            current_all_records.extend(slots.iter().cloned());
            if read_machines.contains(machine) {
                current_records_list.extend(slots.iter().cloned());
            }
        }
        current_documents.push(document);
    }
    crate::active_state::assert_validate_root_config_matches_documents(&cfg, &current_documents)?;
    let current_journals_map =
        validated_journals(&cfg, &config, &events_by_machine, &current_all_records)?;
    let (current_seal_targets, current_seal_errors) = seal_evidence(&cfg);
    let (current_seal_targets, current_seal_errors) = if all_machines {
        (current_seal_targets, current_seal_errors)
    } else {
        (
            current_seal_targets
                .into_iter()
                .filter(|target| target.machine == cfg.machine)
                .collect(),
            current_seal_errors
                .into_iter()
                .filter(|(machine, _name, _error)| machine.as_deref() == Some(cfg.machine.as_str()))
                .collect(),
        )
    };
    let current_records: BTreeMap<(String, String, i64), Value> = current_records_list
        .iter()
        .map(|record| (record_key(record), record.clone()))
        .collect();
    let current_journals: BTreeMap<String, (String, String, Value)> = current_journals_map
        .iter()
        .map(|(slot, journal)| {
            (
                slot.clone(),
                (
                    journal.machine.clone(),
                    journal.state.clone(),
                    journal.raw.clone(),
                ),
            )
        })
        .collect();
    let current_seals: BTreeMap<(String, String, i64), PathBuf> = current_seal_targets
        .iter()
        .map(|target| {
            (
                (
                    target.machine.clone(),
                    target.slot.clone(),
                    target.generation,
                ),
                target.path.clone(),
            )
        })
        .collect();
    let current_seal_by_slot: BTreeMap<(String, String), (i64, PathBuf)> = current_seal_targets
        .iter()
        .map(|target| {
            (
                (target.machine.clone(), target.slot.clone()),
                (target.generation, target.path.clone()),
            )
        })
        .collect();
    let current_seal_error_map: BTreeMap<(Option<String>, String), String> = current_seal_errors
        .iter()
        .map(|(machine, name, error)| ((machine.clone(), name.clone()), error.clone()))
        .collect();
    let (current_on_disk, _current_non_slot) = audit_slot_root_listing(&cfg)?;
    let current_registered = registered_audit_dirs(&cfg, &current_records_list)?;
    // The redirection census revalidates per row against the same
    // snapshot, so a slot removed during the audit doesn't keep its
    // bytes in the payload. Late-appearing slots gain no census rows
    // below: the census describes the original snapshot.
    {
        let current_active = active_census_identities(root, &read_machines);
        revalidate_redirection_rows(
            &mut redirection_output.rows,
            &CensusIdentities {
                records: &snapshot_records,
                active: &snapshot_active,
                journals: &snapshot_journals,
                seals: &snapshot_seals,
                seal_by_slot: &snapshot_seal_by_slot,
                seal_errors: &snapshot_seal_errors,
                on_disk: &snapshot_on_disk,
            },
            &CensusIdentities {
                records: &current_records,
                active: &current_active,
                journals: &current_journals,
                seals: &current_seals,
                seal_by_slot: &current_seal_by_slot,
                seal_errors: &current_seal_error_map,
                on_disk: &current_on_disk,
            },
        );
    }
    let mark_unknown = |row: &mut Value| {
        if let Some(object) = row.as_object_mut() {
            object.insert("verdict".to_string(), Value::String("UNKNOWN".to_string()));
            if let Some(reasons) = object.get_mut("reasons").and_then(Value::as_array_mut) {
                let reason = Value::String(stale_reason.to_string());
                if !reasons.contains(&reason) {
                    reasons.push(reason);
                }
            }
        }
    };
    let mut kept_rows: Vec<(Value, Option<AuditDir>)> = Vec::new();
    let mut kept_slots: BTreeSet<String> = BTreeSet::new();
    for (mut row, dir) in rows {
        let slot = row
            .get("slot")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let machine = row
            .get("machine")
            .and_then(Value::as_str)
            .map(str::to_string);
        let generation = row.get("generation").and_then(Value::as_i64);
        let is_registered_row = match (&machine, generation) {
            (Some(machine), Some(generation)) => {
                snapshot_records.contains_key(&(machine.clone(), slot.clone(), generation))
            }
            _ => false,
        };
        if is_registered_row {
            let machine = machine.clone().unwrap_or_default();
            let generation = generation.unwrap_or(0);
            let stale = current_records.get(&(machine.clone(), slot.clone(), generation))
                != snapshot_records.get(&(machine.clone(), slot.clone(), generation))
                || snapshot_journals.get(&slot) != current_journals.get(&slot)
                || snapshot_seal_by_slot.get(&(machine.clone(), slot.clone()))
                    != current_seal_by_slot.get(&(machine, slot.clone()));
            if stale {
                mark_unknown(&mut row);
            }
            kept_slots.insert(slot);
            kept_rows.push((row, dir));
            continue;
        }
        if row.get("owner_state").and_then(Value::as_str) == Some("validation-batch-seal")
            && generation.is_none()
        {
            let key = (machine.clone(), slot.clone());
            if snapshot_seal_errors.get(&key) != current_seal_error_map.get(&key) {
                mark_unknown(&mut row);
            }
            kept_slots.insert(slot);
            kept_rows.push((row, dir));
            continue;
        }
        if let Some(audit_dir) = &dir {
            if snapshot_on_disk.contains(audit_dir)
                && row.get("record_sha256").is_some_and(Value::is_null)
            {
                // Exactly this directory (#2698), not a namesake.
                if !current_on_disk.contains(audit_dir) {
                    continue;
                }
                let seal_stale = match &machine {
                    Some(machine) => {
                        snapshot_seal_by_slot.get(&(machine.clone(), slot.clone()))
                            != current_seal_by_slot.get(&(machine.clone(), slot.clone()))
                    }
                    None => false,
                };
                if snapshot_journals.get(&slot) != current_journals.get(&slot) || seal_stale {
                    mark_unknown(&mut row);
                }
                kept_slots.insert(slot);
                kept_rows.push((row, dir));
                continue;
            }
        }
        if snapshot_journals.contains_key(&slot)
            && row.get("record_sha256").is_some_and(Value::is_null)
        {
            if snapshot_journals.get(&slot) != current_journals.get(&slot) {
                mark_unknown(&mut row);
            }
            kept_slots.insert(slot);
            kept_rows.push((row, dir));
            continue;
        }
        if let (Some(machine), Some(generation)) = (&machine, generation) {
            let key = (machine.clone(), slot.clone(), generation);
            if snapshot_seals.contains_key(&key) {
                if current_seals.get(&key) != snapshot_seals.get(&key) {
                    mark_unknown(&mut row);
                }
                kept_slots.insert(slot);
                kept_rows.push((row, dir));
                continue;
            }
        }
        if current_records != snapshot_records
            || current_journals != snapshot_journals
            || current_seals != snapshot_seals
            || current_seal_error_map != snapshot_seal_errors
            || current_on_disk != snapshot_on_disk
        {
            mark_unknown(&mut row);
        }
        kept_slots.insert(slot);
        kept_rows.push((row, dir));
    }
    rows = kept_rows;
    let mut new_records: Vec<&Value> = current_records_list.iter().collect();
    new_records.sort_by_key(|record| record_key(record));
    for record in new_records {
        let (machine, slot, generation) = record_key(record);
        if snapshot_by_slot.contains_key(&(machine.clone(), slot.clone())) {
            continue;
        }
        let digest = record_digest(record)?;
        rows.push((json!({
            "slot": slot,
            "machine": machine,
            "agent": record.get("agent").cloned().unwrap_or(Value::Null),
            "slot_type": record.get("slot_type").cloned().unwrap_or(json!("agent")),
            "generation": generation,
            "record_sha256": digest,
            "verdict": "UNKNOWN",
            "reasons": ["slot appeared during audit and was not measured; this row is reported as unknown"],
            "owner_state": "unknown",
            "liveness_state": "unverifiable",
            "heartbeat_age_seconds": 0,
            "heartbeat_expired": false,
            "cache_bytes": 0,
            "cache_error": Value::Null,
            "cache_status": "complete",
        }), None));
        kept_slots.insert(slot);
    }
    // No kept-name skip (#2698): a late namesake under the other
    // root is a second directory, not the row already kept.
    for dir in sorted_audit_dirs(
        current_on_disk
            .difference(&snapshot_on_disk)
            .filter(|item| !current_registered.contains(item)),
    ) {
        let (slot_type, slot, path) = &dir;
        let journal = current_journals_map.get(slot);
        let sealed = current_seal_by_slot
            .get(&(selected.clone(), slot.clone()))
            .filter(|(_generation, sealed_path)| sealed_path == path);
        let (reason, owner_state, machine_value, generation_value) = if let Some(journal) = journal
        {
            (
                format!(
                    "interrupted {} requires wrkslots recover",
                    journal.state.replace('-', " ")
                ),
                journal.state.clone(),
                json!(journal.machine),
                Value::Null,
            )
        } else if let Some((generation, _path)) = sealed {
            (
                audit_seal_reason(&cfg.control, &selected),
                "validation-batch-seal".to_string(),
                json!(selected),
                json!(generation),
            )
        } else if slot_type == "validate" {
            (
                    "validation directory has no active registry row; preserve and inspect it, and use import-existing only for a demonstrably live owner; destructive ownerless Git worktree recovery is disabled".to_string(),
                    "unregistered".to_string(),
                    Value::Null,
                    Value::Null,
                )
        } else {
            (
                "directory has no active registry row; inspect or import it".to_string(),
                "unregistered".to_string(),
                Value::Null,
                Value::Null,
            )
        };
        rows.push((
            json!({
                "slot": slot,
                "slot_type": slot_type,
                "machine": machine_value,
                "agent": Value::Null,
                "generation": generation_value,
                "record_sha256": Value::Null,
                "verdict": "BLOCKED",
                "reasons": [reason],
                "owner_state": owner_state,
                "liveness_state": "unverifiable",
                "cache_bytes": 0,
                "cache_error": Value::Null,
                "cache_status": "complete",
            }),
            Some(dir.clone()),
        ));
        kept_slots.insert(slot.clone());
    }
    for journal in current_journals_map.values() {
        if !all_machines && journal.machine != cfg.machine {
            continue;
        }
        if snapshot_journals.contains_key(&journal.slot) || kept_slots.contains(&journal.slot) {
            continue;
        }
        rows.push((
            json!({
                "slot": journal.slot,
                "slot_type": Value::Null,
                "machine": journal.machine,
                "agent": Value::Null,
                "generation": Value::Null,
                "record_sha256": Value::Null,
                "verdict": "BLOCKED",
                "reasons": [format!(
                    "interrupted {} requires wrkslots recover",
                    journal.state.replace('-', " ")
                )],
                "owner_state": journal.state,
                "liveness_state": "unverifiable",
                "cache_bytes": 0,
                "cache_error": Value::Null,
                "cache_status": "complete",
            }),
            None,
        ));
        kept_slots.insert(journal.slot.clone());
    }
    for target in &current_seal_targets {
        let key = (
            target.machine.clone(),
            target.slot.clone(),
            target.generation,
        );
        if snapshot_seals.contains_key(&key) || kept_slots.contains(&target.slot) {
            continue;
        }
        rows.push((
            json!({
                "slot": target.slot,
                "slot_type": "validate",
                "machine": target.machine,
                "agent": Value::Null,
                "generation": target.generation,
                "record_sha256": Value::Null,
                "verdict": "BLOCKED",
                "reasons": [format!(
                    "{}; recorded path={}",
                    audit_seal_reason(&cfg.control, &target.machine),
                    target.path.display()
                )],
                "owner_state": "validation-batch-seal",
                "liveness_state": "unverifiable",
                "cache_bytes": 0,
                "cache_error": Value::Null,
                "cache_status": "complete",
            }),
            None,
        ));
        kept_slots.insert(target.slot.clone());
    }
    for (machine, journal_name, error) in &current_seal_errors {
        let key = (machine.clone(), journal_name.clone());
        if snapshot_seal_errors.contains_key(&key) || kept_slots.contains(journal_name) {
            continue;
        }
        rows.push((
            json!({
                "slot": journal_name,
                "slot_type": "validate",
                "machine": machine,
                "agent": Value::Null,
                "generation": Value::Null,
                "record_sha256": Value::Null,
                "verdict": "UNKNOWN",
                "reasons": [format!(
                    "validation-batch seal evidence is unreadable: {error}"
                )],
                "owner_state": "validation-batch-seal",
                "liveness_state": "unverifiable",
                "cache_bytes": 0,
                "cache_error": Value::Null,
                "cache_status": "complete",
            }),
            None,
        ));
        kept_slots.insert(journal_name.clone());
    }
    let mut rows: Vec<Value> = rows.into_iter().map(|(row, _dir)| row).collect();
    for row in &mut rows {
        // A null cache_bytes is unknown, never zero (#1106).
        let size_known = row.get("cache_bytes").is_some_and(|value| !value.is_null());
        let reason = cache_size_unknown_reason(
            row.get("cache_status").and_then(Value::as_str),
            row.get("cache_error").and_then(Value::as_str),
        );
        if let Some(object) = row.as_object_mut() {
            object.insert("size_known".to_string(), json!(size_known));
            object.insert("size_unknown_reason".to_string(), json!(reason));
        }
    }
    rows.sort_by(|a, b| {
        a.get("slot")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .cmp(b.get("slot").and_then(Value::as_str).unwrap_or_default())
    });
    let worktree_count = current_on_disk.len();
    let disk = disk_status(&cfg, &config);
    let attention: Vec<String> = first_seen_names(
        rows.iter()
            .filter(|row| {
                row.get("verdict").and_then(Value::as_str) == Some("DELETABLE")
                    || row.get("verdict").and_then(Value::as_str) == Some("RECOVERABLE")
                    || row.get("owner_state").and_then(Value::as_str) == Some("unregistered")
                    || row
                        .get("reasons")
                        .and_then(Value::as_array)
                        .is_some_and(|reasons| {
                            reasons.iter().any(|reason| {
                                reason
                                    .as_str()
                                    .is_some_and(|text| text.starts_with("interrupted "))
                            })
                        })
            })
            .map(|row| {
                row.get("slot")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            })
            .collect(),
    );
    let attention_set: BTreeSet<&String> = attention.iter().collect();
    // Whether a row's reclaim state is undetermined: the gate's unknown set.
    let indeterminate = |row: &Value| -> bool {
        let verdict = row
            .get("verdict")
            .and_then(Value::as_str)
            .unwrap_or_default();
        verdict == "UNKNOWN"
            || (verdict == "BLOCKED"
                && row.get("heartbeat_expired").and_then(Value::as_bool) == Some(true)
                && (
                    // Neither authority can say whether the lane
                    // is in use.
                    (!matches!(
                                row.get("owner_state").and_then(Value::as_str),
                                Some("live" | "dead")
                            ) && !matches!(
                                row.get("liveness_state").and_then(Value::as_str),
                                Some("alive" | "dead")
                            ))
                            // A failed cache census alone is
                            // indeterminacy; with a live lane proven it
                            // is only a sizing gap and stays BLOCKED.
                            || (!row.get("cache_error").is_some_and(|value| value.is_null())
                                && row
                                    .get("size_unknown_reason")
                                    .is_some_and(Value::is_null)
                                && row.get("liveness_state").and_then(Value::as_str)
                                    != Some("alive")
                                && row.get("owner_state").and_then(Value::as_str)
                                    != Some("live"))
                            || (row.get("cache_status").and_then(Value::as_str)
                                == Some("partial")
                                && row
                                    .get("size_unknown_reason")
                                    .is_some_and(Value::is_null)
                                && row.get("liveness_state").and_then(Value::as_str)
                                    != Some("alive")
                                && row.get("owner_state").and_then(Value::as_str)
                                    != Some("live"))
                            // A failed occupancy/process census is
                            // structural indeterminacy.
                            || row.get("reasons").and_then(Value::as_array).is_some_and(
                                |reasons| {
                                    reasons.iter().any(|reason| {
                                        reason.as_str().is_some_and(|text| {
                                            text.contains("occupancy scan failed")
                                                || text.contains("process census")
                                        })
                                    })
                                },
                            )
                ))
    };
    let unknown: Vec<String> = first_seen_names(
        rows.iter()
            .filter(|row| indeterminate(row))
            .map(|row| {
                row.get("slot")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            })
            .collect(),
    )
    .into_iter()
    .filter(|name| !attention_set.contains(name))
    .collect();
    // One verdict per row (#1107): a row the gate counts as unknown says
    // UNKNOWN in both formats, not BLOCKED.
    let unknown_set: BTreeSet<&String> = unknown.iter().collect();
    let relabel: Vec<bool> = rows
        .iter()
        .map(|row| {
            indeterminate(row)
                && row
                    .get("slot")
                    .and_then(Value::as_str)
                    .is_some_and(|slot| unknown_set.contains(&slot.to_string()))
        })
        .collect();
    for (row, relabel) in rows.iter_mut().zip(relabel) {
        if relabel {
            if let Some(object) = row.as_object_mut() {
                object.insert("verdict".to_string(), json!("UNKNOWN"));
            }
        }
    }
    let (gate_state, summary) = if !attention.is_empty() {
        (
            "actionable",
            format!(
                "{} worktree slot(s) need coordinator attention",
                attention.len()
            ),
        )
    } else if !unknown.is_empty() {
        (
            "unknown",
            format!(
                "could not determine reclaim state for {} worktree slot(s)",
                unknown.len()
            ),
        )
    } else {
        (
            "ok",
            "no worktree slot currently needs coordinator attention".to_string(),
        )
    };
    Ok(json!({
        "schema": 2,
        "harness_checkouts": if cfg.harness_repo.is_none() { Vec::new() } else {
            records.iter().filter(|r| {
                r.get("checkouts").and_then(Value::as_array).is_some_and(|cs| {
                    cs.iter().any(|c| c.get("name").and_then(Value::as_str) == cfg.harness_repo.as_deref())
                })
            }).map(|r| harness_unpushed_state(&cfg, r)).collect::<Vec<_>>()
        },
        "worktree_count": worktree_count,
        "running_agent_count": running_agent_count,
        "leak": worktree_count as i64 > running_agent_count,
        "attention_count": attention.len(),
        "attention_slots": attention,
        "unknown_count": unknown.len(),
        "unknown_slots": unknown,
        "state": gate_state,
        "summary": summary,
        "remote_refs_refreshed": false,
        "disk": disk,
        "slots": rows,
        "redirection_output": redirection_output.rows.iter().map(|row| row.json.clone()).collect::<Vec<_>>(),
        "redirection_output_gap": redirection_output.gap,
        "non_slot_entries": non_slot_entries
            .iter()
            .map(|(slot_type, path)| {
                json!({
                    "slot_type": slot_type,
                    "name": path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    "path": path.display().to_string(),
                    "bytes": non_slot_entry_bytes(path),
                })
            })
            .collect::<Vec<_>>(),
        "quarantined_journals": crate::quarantine_write::quarantined_rows(&cfg),
        "foreign_shards": foreign_notes,
    }))
}

/// How many entries audit counts under one non-slot entry before it reports
/// the entry's size as unknown (#1113).
const NON_SLOT_ENTRY_SIZE_ENTRIES: usize = 100_000;

/// Allocated bytes of a slots-root entry that is not a slot (#1113); see the
/// Python edition's `_non_slot_entry_bytes`.
fn non_slot_entry_bytes(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    let top = std::fs::symlink_metadata(path).ok()?;
    let mut total = top.blocks() * 512;
    let mut counted = 1usize;
    let mut pending: Vec<PathBuf> = if top.is_dir() {
        vec![path.to_path_buf()]
    } else {
        Vec::new()
    };
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).ok()? {
            let entry = entry.ok()?;
            counted += 1;
            if counted > NON_SLOT_ENTRY_SIZE_ENTRIES {
                return None;
            }
            let info = std::fs::symlink_metadata(entry.path()).ok()?;
            total += info.blocks() * 512;
            if info.is_dir() && info.dev() == top.dev() {
                pending.push(entry.path());
            }
        }
    }
    Some(total)
}

/// The Python `audit` command's output and exit code: the
/// [`parse_audit`] payload in JSON, or its human rendering (header,
/// one verdict line per slot, and the coordinator gate block with
/// `--gate`).  Exit code is 0 without `--gate`; with it, 1 when any
/// slot needs attention and 2 when any slot's state is unknown.
#[allow(clippy::too_many_arguments)]
pub(crate) fn audit_cli(
    root: Option<&Path>,
    machine_override: Option<&str>,
    census: CensusRequest,
    gate: bool,
    human: bool,
    all_machines: bool,
    jobs: Option<i64>,
) -> Result<(String, i32)> {
    let payload = parse_audit(root, machine_override, census, all_machines, jobs)?;
    let text = |key: &str| {
        payload
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let names = |key: &str| -> Vec<String> {
        payload
            .get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let attention = names("attention_slots");
    let unknown = names("unknown_slots");
    let code = if !gate {
        0
    } else if !attention.is_empty() {
        1
    } else if !unknown.is_empty() {
        2
    } else {
        0
    };
    if !human {
        return Ok((
            format!(
                "{}\n",
                serde_json::to_string_pretty(&payload)
                    .map_err(|error| format!("cannot encode audit: {error}"))?
            ),
            code,
        ));
    }
    let number = |key: &str| payload.get(key).and_then(Value::as_i64).unwrap_or(0);
    let disk = payload.get("disk").cloned().unwrap_or(Value::Null);
    let free = disk.get("free_bytes").and_then(Value::as_i64).unwrap_or(0);
    let mut out = format!(
        "worktrees={} running_agents={} leak={} disk={} free={:.1} GiB\n",
        number("worktree_count"),
        number("running_agent_count"),
        if payload
            .get("leak")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            "yes"
        } else {
            "no"
        },
        disk.get("state")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        free as f64 / 1_073_741_824.0,
    );
    if let Some(rows) = payload.get("slots").and_then(Value::as_array) {
        for row in rows {
            let field = |key: &str| row.get(key).and_then(Value::as_str).unwrap_or_default();
            let reasons: Vec<String> = row
                .get("reasons")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let mut detail = if reasons.is_empty() {
                "all removal proofs pass".to_string()
            } else {
                reasons.join("; ")
            };
            let mut label = field("verdict").to_string();
            if let Some(reason) = row.get("size_unknown_reason").and_then(Value::as_str) {
                label.push_str(&format!(" (size unknown: {reason})"));
            } else if let Some(error) = row.get("cache_error").and_then(Value::as_str) {
                detail.push_str(&format!("; cache inspection: {error}"));
            }
            if let Some(release) = row.get("owner_release").filter(|value| !value.is_null()) {
                detail.push_str(&format!(
                    "; {}",
                    release
                        .get("summary")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                ));
            }
            out.push_str(&format!("{label}: {}: {}\n", field("slot"), detail));
        }
    }
    if let Some(items) = payload
        .get("harness_checkouts")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
    {
        out.push_str(&format!(
            "harness-checkouts: {} slot(s) include harness repo (separate listing; verdicts above unchanged; unpushed uses stored remote refs, no fetch)\n",
            items.len()
        ));
        for item in items {
            let label = match item.get("has_unpushed_work") {
                Some(Value::Bool(true)) => "yes",
                Some(Value::Bool(false)) => "no",
                _ => "unknown",
            };
            out.push_str(&format!(
                "  HARNESS-CHECKOUT {}: reason={:?} has_unpushed_work={label} retire-clean-first: publish any unpushed work, wrkslots finish, normal remove, then recreate product-only\n",
                item.get("slot").and_then(Value::as_str).unwrap_or_default(),
                item.get("harness_checkout_reason").and_then(Value::as_str),
            ));
        }
    }
    if let Some(entries) = payload
        .get("non_slot_entries")
        .and_then(Value::as_array)
        .filter(|entries| !entries.is_empty())
    {
        out.push_str(
            "non-slot entries in the slots root (no slot can have these names; inspect or delete them):\n",
        );
        for entry in entries {
            let size = entry.get("bytes").and_then(Value::as_u64).map_or_else(
                || "size unknown".to_string(),
                |bytes| format!("{bytes} bytes"),
            );
            out.push_str(&format!(
                "  {} {}: {size}\n",
                entry
                    .get("slot_type")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                entry
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            ));
        }
    }
    if let Some(quarantined_rows) = payload
        .get("quarantined_journals")
        .and_then(Value::as_array)
    {
        for quarantined in quarantined_rows {
            let age = match quarantined.get("age_seconds").and_then(Value::as_u64) {
                Some(seconds) => format!("{seconds}s"),
                None => "unknown".to_string(),
            };
            out.push_str(&format!(
                "quarantined: {}: age={age} journal={}\n",
                quarantined
                    .get("slot")
                    .and_then(Value::as_str)
                    .unwrap_or("-"),
                quarantined
                    .get("journal")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            ));
        }
    }
    if let Some(notes) = payload.get("foreign_shards").and_then(Value::as_array) {
        out.push_str(&crate::global_state::foreign_shard_note_lines(notes));
    }
    // After the foreign-shard notes and before the gate state, so
    // the action line stays the last word in both editions.
    if let Some(rows) = payload.get("redirection_output").and_then(Value::as_array) {
        let gap = payload
            .get("redirection_output_gap")
            .and_then(Value::as_str);
        for line in crate::redirection_census::human_lines(rows, gap) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    if gate {
        out.push_str(&format!("state={}\n", text("state")));
        out.push_str(&format!("summary={}\n", text("summary")));
        if !attention.is_empty() {
            out.push_str(
                "ACTION: run 'wrkslots audit --format json' for exact evidence; use 'wrkslots recover' for interrupted operations, import live unregistered slots, run 'wrkslots remove' only for a slot reported DELETABLE, and retire a slot reported RECOVERABLE with the recover-absent command its reason names\n",
            );
        } else if !unknown.is_empty() {
            out.push_str(
                "ACTION: restore the unavailable liveness or process evidence and rerun 'wrkslots audit --gate'; do not remove an UNKNOWN slot\n",
            );
        }
    }
    Ok((out, code))
}

fn first_seen_names(names: Vec<String>) -> Vec<String> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut ordered: Vec<String> = Vec::new();
    for name in names {
        if seen.insert(name.clone()) {
            ordered.push(name);
        }
    }
    ordered
}

fn disk_status(cfg: &Cfg, config: &Value) -> Value {
    let free = free_bytes(&cfg.worktrees);
    let advisory = config.get("disk_advisory_bytes").and_then(Value::as_i64);
    let provisioning = config
        .get("disk_provisioning_floor_bytes")
        .and_then(Value::as_i64);
    let emergency = config.get("disk_emergency_bytes").and_then(Value::as_i64);
    let state = match (advisory, provisioning, emergency) {
        (Some(advisory), Some(provisioning), Some(emergency)) => {
            if free < emergency {
                "emergency"
            } else if free < provisioning {
                "provisioning-blocked"
            } else if free < advisory {
                "advisory"
            } else {
                "healthy"
            }
        }
        _ => "unconfigured",
    };
    json!({
        "free_bytes": free,
        "state": state,
        "advisory_bytes": advisory,
        "provisioning_floor_bytes": provisioning,
        "emergency_bytes": emergency,
    })
}

fn free_bytes(path: &Path) -> i64 {
    rustix::fs::statvfs(path)
        .map(|stat| (stat.f_bavail * stat.f_frsize) as i64)
        .unwrap_or(0)
}
