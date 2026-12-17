//! Worker lifecycle filesystem: inbox, events, migration markers, locks.
//!
//! The per-worker files a runner and its callers coordinate through —
//! queued turns, the transcript and last-answer files, stop and migration
//! markers, staged-runner identities, the central event log, and the
//! per-worker harness lock — plus runner liveness and termination through
//! exact process handles. Registry records themselves live in
//! [`super::registry`]; process evidence and cleanup in
//! [`super::ownership`].

use std::collections::HashSet;
use std::io::Write as _;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::ownership::{
    current_boot_id_at, read_stat_at, stop_process_at, ForeignOwnershipError, ProcessIdentity,
};
use super::procstat::ProcessStat;
use super::registry::{
    agent_dir_at, failed_dir_at, inbox_dir_at, inflight_dir_at, load_backend_config_at,
    owned_by_record, processed_dir_at, read_active_harness_at, state_dir,
    terminate_active_harness_at, with_registry_lock_at, write_durable_json, AgentRecord, Message,
};

/// How long migration waits for a runner identity step (`$SUBAGENTS_MIGRATION_READY_TIMEOUT`).
pub fn migration_ready_timeout() -> Duration {
    std::env::var("SUBAGENTS_MIGRATION_READY_TIMEOUT")
        .ok()
        .and_then(|value| value.parse::<f64>().ok())
        .and_then(|seconds| Duration::try_from_secs_f64(seconds.max(0.0)).ok())
        .unwrap_or(Duration::from_secs(10))
}

/// The current local time as a second-precision ISO timestamp (registry and transcript records).
pub fn now_iso() -> String {
    chrono::Local::now()
        .format("%Y-%m-%dT%H:%M:%S%:z")
        .to_string()
}

fn io_error(context: &str, path: &Path, error: &std::io::Error) -> ForeignOwnershipError {
    ForeignOwnershipError {
        code: "registry_io",
        message: format!("cannot {context} {}: {error}", path.display()),
    }
}

/// The worker transcript used for headless turn reads.
pub fn transcript_path_at(base: &Path, name: &str) -> Result<PathBuf, ForeignOwnershipError> {
    Ok(agent_dir_at(base, name)?.join("transcript.log"))
}

/// The most recent captured headless answer.
pub fn last_message_path_at(base: &Path, name: &str) -> Result<PathBuf, ForeignOwnershipError> {
    Ok(agent_dir_at(base, name)?.join("last-message.txt"))
}

/// The runner process-identity file.
pub fn runner_pid_path_at(base: &Path, name: &str) -> Result<PathBuf, ForeignOwnershipError> {
    Ok(agent_dir_at(base, name)?.join("runner.pid"))
}

/// The runner diagnostic log.
pub fn runner_stderr_path_at(base: &Path, name: &str) -> Result<PathBuf, ForeignOwnershipError> {
    Ok(agent_dir_at(base, name)?.join("runner.stderr.log"))
}

/// The stop marker checked between worker turns.
pub fn stop_path_at(base: &Path, name: &str) -> Result<PathBuf, ForeignOwnershipError> {
    Ok(agent_dir_at(base, name)?.join("STOP"))
}

/// The marker requesting that the source runner pause intake.
pub fn migration_pause_path_at(base: &Path, name: &str) -> Result<PathBuf, ForeignOwnershipError> {
    Ok(agent_dir_at(base, name)?.join("MIGRATION_PAUSE"))
}

/// The source-runner acknowledgement for a migration pause.
pub fn migration_pause_ack_path_at(
    base: &Path,
    name: &str,
) -> Result<PathBuf, ForeignOwnershipError> {
    Ok(agent_dir_at(base, name)?.join("MIGRATION_PAUSE_ACK"))
}

/// The token-specific identity file for a replacement runner.
pub fn staged_runner_path_at(
    base: &Path,
    name: &str,
    token: &str,
) -> Result<PathBuf, ForeignOwnershipError> {
    Ok(agent_dir_at(base, name)?.join(format!("MIGRATION_STAGED_{token}.json")))
}

/// The marker permitting a staged runner to begin intake.
pub fn staged_runner_activate_path_at(
    base: &Path,
    name: &str,
    token: &str,
) -> Result<PathBuf, ForeignOwnershipError> {
    Ok(agent_dir_at(base, name)?.join(format!("MIGRATION_ACTIVATE_{token}")))
}

/// The acknowledgement proving a staged runner took over intake.
pub fn staged_runner_activated_path_at(
    base: &Path,
    name: &str,
    token: &str,
) -> Result<PathBuf, ForeignOwnershipError> {
    Ok(agent_dir_at(base, name)?.join(format!("MIGRATION_ACTIVATED_{token}")))
}

/// The central lifecycle event log (`STATE/events.jsonl`).
pub fn event_log_path(base: &Path) -> PathBuf {
    state_dir(base).join("events.jsonl")
}

/// The event log's lock file.
pub fn event_lock_path(base: &Path) -> PathBuf {
    state_dir(base).join(".events.lock")
}

/// Create the pending, inflight, processed, and failed request directories.
pub fn ensure_agent_dirs_at(base: &Path, name: &str) -> Result<(), ForeignOwnershipError> {
    for dir in [
        inbox_dir_at(base, name)?,
        inflight_dir_at(base, name)?,
        processed_dir_at(base, name)?,
        failed_dir_at(base, name)?,
    ] {
        std::fs::create_dir_all(&dir).map_err(|error| io_error("create", &dir, &error))?;
    }
    Ok(())
}

/// A bounded, single-line preview of the latest captured answer.
pub fn last_message_preview_at(
    base: &Path,
    name: &str,
    limit: usize,
) -> Result<String, ForeignOwnershipError> {
    let path = last_message_path_at(base, name)?;
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(error) => return Err(io_error("read", &path, &error)),
    };
    let text: Vec<String> = String::from_utf8_lossy(&bytes)
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let text = text.join(" ");
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= limit {
        return Ok(text);
    }
    let take = limit.saturating_sub(3);
    Ok(format!("{}...", chars[..take].iter().collect::<String>()))
}

/// Append a lifecycle event for watchers, under the event log lock.
///
/// The central log lives outside per-agent dirs so archival cannot move a
/// just-written event away from its watcher.
pub fn write_event_at(
    base: &Path,
    event_type: &str,
    name: &str,
    seq: Option<i64>,
    rc: Option<&str>,
    preview: Option<&str>,
) -> Result<(), ForeignOwnershipError> {
    std::fs::create_dir_all(state_dir(base))
        .map_err(|error| io_error("create", &state_dir(base), &error))?;
    let mut event = serde_json::Map::new();
    event.insert(
        "id".into(),
        Value::String(format!(
            "{}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos()),
            std::process::id()
        )),
    );
    event.insert("type".into(), Value::String(event_type.to_owned()));
    event.insert("name".into(), Value::String(name.to_owned()));
    event.insert("ts".into(), Value::String(now_iso()));
    if let Some(seq) = seq {
        event.insert("seq".into(), seq.into());
    }
    if let Some(rc) = rc {
        event.insert("rc".into(), Value::String(rc.to_owned()));
    }
    if let Some(preview) = preview {
        event.insert("preview".into(), Value::String(preview.to_owned()));
    }
    let lock_path = event_lock_path(base);
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o644)
        .open(&lock_path)
        .map_err(|error| io_error("open event lock", &lock_path, &error))?;
    flock(&lock, true).map_err(|error| io_error("lock event log", &lock_path, &error))?;
    let log_path = event_log_path(base);
    let result = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .and_then(|mut file| {
            file.write_all(
                format!(
                    "{}\n",
                    serde_json::to_string(&Value::Object(event)).unwrap_or_default()
                )
                .as_bytes(),
            )
        })
        .map_err(|error| io_error("append event", &log_path, &error));
    let _ = flock(&lock, false);
    result
}

fn flock(file: &std::fs::File, exclusive: bool) -> std::io::Result<()> {
    let operation = if exclusive {
        libc::LOCK_EX
    } else {
        libc::LOCK_UN
    };
    loop {
        // SAFETY: flock takes the descriptor of the open lock file.
        if unsafe { libc::flock(file.as_raw_fd(), operation) } == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// One held per-worker lock file (harness and intake locks share the shape).
pub struct HarnessLock {
    _file: std::fs::File,
}

/// The turn-intake lock file (one consumer claims turns at a time).
pub fn intake_lock_at(base: &Path, name: &str) -> Result<HarnessLock, ForeignOwnershipError> {
    let path = agent_dir_at(base, name)?.join(".headless-turn.lock");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|error| io_error("open intake lock", &path, &error))?;
    flock(&file, true).map_err(|error| io_error("lock intake", &path, &error))?;
    Ok(HarnessLock { _file: file })
}

/// The per-worker harness lock file (`BASE/.harness-<name>.lock`).
pub fn harness_lock_path(base: &Path, name: &str) -> Result<PathBuf, ForeignOwnershipError> {
    let name = super::registry::require_valid_name(name)?;
    Ok(base.join(format!(".harness-{name}.lock")))
}

/// Take the per-worker harness lock; dropping the guard releases it.
pub fn harness_lock_at(base: &Path, name: &str) -> Result<HarnessLock, ForeignOwnershipError> {
    std::fs::create_dir_all(base).map_err(|error| io_error("create", base, &error))?;
    let path = harness_lock_path(base, name)?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|error| io_error("open harness lock", &path, &error))?;
    flock(&file, true).map_err(|error| io_error("lock harness", &path, &error))?;
    Ok(HarnessLock { _file: file })
}

/// The inbox filename for one sequence number.
pub fn msg_filename(seq: i64) -> String {
    format!("{seq:012}.json")
}

/// Allocate the next sequence number under the registry lock and drop the
/// message file atomically. The sequence is allocated (and the registry
/// saved) before the file is written, exactly as the established contract.
pub fn enqueue_message_at(
    base: &Path,
    name: &str,
    text: &str,
    model: Option<&str>,
) -> Result<i64, ForeignOwnershipError> {
    let seq = with_registry_lock_at(base, |agents| {
        if !agents.contains_key(name) {
            return Err(ForeignOwnershipError {
                code: "unknown_agent",
                message: format!(
                    "unknown agent '{}'; run agent_up first or check agent_status",
                    name
                ),
            });
        }
        if migration_pause_path_at(base, name).is_ok_and(|path| path.exists()) {
            return Err(ForeignOwnershipError {
                code: "agent_migrating",
                message: format!(
                    "agent '{name}' is migrating; wait for migration to finish before sending a turn"
                ),
            });
        }
        let record = agents.get_mut(name).expect("presence checked");
        if record.harness == "muse" && record.mode == "headless" {
            if let Some(message) =
                crate::profiles::turn_runner_bypass_refusal(name, &record.harness_args)
            {
                return Err(ForeignOwnershipError {
                    code: "permission_bypass_required",
                    message,
                });
            }
        }
        let seq = record.next_seq;
        record.next_seq += 1;
        Ok(seq)
    })?;
    ensure_agent_dirs_at(base, name)?;
    let payload = Message {
        seq,
        text: text.to_owned(),
        model: model.map(str::to_owned),
        queued_at: now_iso(),
        effort: std::env::var("SUBAGENT_EFFORT").ok(),
    }
    .to_dict();
    let dest = inbox_dir_at(base, name)?.join(msg_filename(seq));
    write_durable_json(&dest, &payload)
        .map_err(|error| io_error("write message", &dest, &error))?;
    Ok(seq)
}

/// The first sequence-ordered pending message path, or `None` when idle.
pub fn next_pending_message_at(
    base: &Path,
    name: &str,
) -> Result<Option<PathBuf>, ForeignOwnershipError> {
    let box_dir = inbox_dir_at(base, name)?;
    let entries = match std::fs::read_dir(&box_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error("list inbox", &box_dir, &error)),
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    files.sort();
    Ok(files.into_iter().next())
}

/// The `.json` entries of one queue directory, whatever their type:
/// a missing queue is empty, and a queue or entry that cannot be
/// listed is an error by name rather than a shorter count (#3038).
fn json_count_at(dir: &Path, context: &str) -> Result<usize, ForeignOwnershipError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(io_error(context, dir, &error)),
    };
    let mut count = 0;
    for entry in entries {
        let entry = entry.map_err(|error| io_error(context, dir, &error))?;
        if entry.path().extension().is_some_and(|ext| ext == "json") {
            count += 1;
        }
    }
    Ok(count)
}

/// Count message files still awaiting consumption.
pub fn pending_count_at(base: &Path, name: &str) -> Result<usize, ForeignOwnershipError> {
    json_count_at(&inbox_dir_at(base, name)?, "list inbox")
}

/// Count requests a runner has claimed.
fn inflight_count_at(base: &Path, name: &str) -> Result<usize, ForeignOwnershipError> {
    json_count_at(&inflight_dir_at(base, name)?, "list inflight")
}

fn write_marker_json(path: &Path, value: &Value) -> Result<(), ForeignOwnershipError> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    std::fs::write(
        &temporary,
        format!("{}\n", serde_json::to_string(value).unwrap_or_default()),
    )
    .map_err(|error| io_error("write marker", &temporary, &error))?;
    std::fs::rename(&temporary, path).map_err(|error| io_error("publish marker", path, &error))
}

/// Whether a marker's pid and start name this exact process.
///
/// A missing, unreadable or malformed marker names nobody, so a pause
/// still being written is simply retried on the runner's next poll.
fn marker_names(path: &Path, identity: &ProcessIdentity) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let Ok(raw) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    raw.get("pid").and_then(Value::as_i64) == Some(identity.pid)
        && raw.get("started_at").and_then(Value::as_str) == identity.started_at.as_deref()
}

/// Record the source identity whose intake must pause before migration.
///
/// Callers hold the registry lock. An acknowledgement left by an earlier
/// migration is removed before the pause is visible, so the only
/// acknowledgement that can confirm this pause is one written in
/// response to it.
pub fn write_migration_pause_at(
    base: &Path,
    name: &str,
    old: &ProcessIdentity,
) -> Result<(), ForeignOwnershipError> {
    let ack = migration_pause_ack_path_at(base, name)?;
    match std::fs::remove_file(&ack) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(io_error("remove stale pause acknowledgement", &ack, &error)),
    }
    let path = migration_pause_path_at(base, name)?;
    write_marker_json(
        &path,
        &serde_json::json!({
            "pid": old.pid,
            "started_at": old.started_at,
            "created_at": now_iso(),
        }),
    )
}

/// Record that this runner has stopped consuming pending messages.
///
/// Only when the pause names this runner: intake stays paused whenever
/// the marker exists, but a destination activated while the pause still
/// names its source must not acknowledge it, or both runners write the
/// same acknowledgement through the same temporary name.
pub fn acknowledge_migration_pause_at(
    base: &Path,
    name: &str,
    identity: &ProcessIdentity,
) -> Result<(), ForeignOwnershipError> {
    if !marker_names(&migration_pause_path_at(base, name)?, identity) {
        return Ok(());
    }
    let path = migration_pause_ack_path_at(base, name)?;
    write_marker_json(
        &path,
        &serde_json::json!({
            "pid": identity.pid,
            "started_at": identity.started_at,
            "acknowledged_at": now_iso(),
        }),
    )
}

/// Check that the pause acknowledgement belongs to the expected source process.
pub fn pause_acknowledged_at(
    base: &Path,
    name: &str,
    old: &ProcessIdentity,
) -> Result<bool, ForeignOwnershipError> {
    Ok(marker_names(&migration_pause_ack_path_at(base, name)?, old))
}

/// Publish the identity of a replacement runner awaiting activation.
pub fn write_staged_runner_at(
    base: &Path,
    name: &str,
    token: &str,
    identity: &ProcessIdentity,
) -> Result<(), ForeignOwnershipError> {
    let path = staged_runner_path_at(base, name, token)?;
    write_marker_json(
        &path,
        &serde_json::json!({
            "pid": identity.pid,
            "started_at": identity.started_at,
            "boot_id": identity.boot_id,
            "recorded_at": now_iso(),
        }),
    )
}

/// Read a replacement-runner identity, or `None` when no valid record exists.
pub fn read_staged_runner_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
    token: &str,
) -> Result<Option<ProcessIdentity>, ForeignOwnershipError> {
    let path = staged_runner_path_at(base, name, token)?;
    let Ok(bytes) = std::fs::read(&path) else {
        return Ok(None);
    };
    let Ok(raw) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(None);
    };
    let Some(pid) = raw.get("pid").and_then(Value::as_i64) else {
        return Ok(None);
    };
    let started_at = raw
        .get("started_at")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if raw
        .get("started_at")
        .is_some_and(|value| !value.is_null() && started_at.is_none())
    {
        return Ok(None);
    }
    let boot_id = raw
        .get("boot_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if raw
        .get("boot_id")
        .is_some_and(|value| !value.is_null() && boot_id.is_none())
    {
        return Ok(None);
    }
    if let Some(boot) = &boot_id {
        let current = current_boot_id_at(proc_root);
        if !super::ownership::valid_boot_id(boot) || current.as_deref() != Ok(boot.as_str()) {
            return Ok(None);
        }
    }
    let current_start = pid_start_time_at(proc_root, pid)?;
    let Some(current_start) = current_start else {
        return Ok(None);
    };
    if started_at
        .as_deref()
        .is_some_and(|started| started != current_start)
    {
        return Ok(None);
    }
    Ok(Some(ProcessIdentity::new(pid, started_at, boot_id)))
}

/// Remove pause and staged-activation markers for a finished migration.
pub fn clear_migration_markers_at(
    base: &Path,
    name: &str,
    token: &str,
) -> Result<(), ForeignOwnershipError> {
    for path in [
        migration_pause_path_at(base, name)?,
        migration_pause_ack_path_at(base, name)?,
        staged_runner_path_at(base, name, token)?,
        staged_runner_activate_path_at(base, name, token)?,
        staged_runner_activated_path_at(base, name, token)?,
    ] {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error("remove marker", &path, &error)),
        }
    }
    Ok(())
}

/// Record that the staged runner accepted its activation marker.
pub fn acknowledge_staged_runner_activation_at(
    base: &Path,
    name: &str,
    token: &str,
) -> Result<(), ForeignOwnershipError> {
    let path = staged_runner_activated_path_at(base, name, token)?;
    std::fs::write(&path, format!("{}\n", now_iso()))
        .map_err(|error| io_error("write activation ack", &path, &error))
}

/// Wait within the migration bound for replacement-runner acknowledgement.
pub fn wait_for_staged_runner_activation_at(
    base: &Path,
    name: &str,
    token: &str,
) -> Result<bool, ForeignOwnershipError> {
    let path = staged_runner_activated_path_at(base, name, token)?;
    let deadline = Instant::now() + migration_ready_timeout();
    while Instant::now() < deadline {
        if path.exists() {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(path.exists())
}

/// Linux start ticks, or `None` only for positive disappearance.
pub fn pid_start_time_at(
    proc_root: &Path,
    pid: i64,
) -> Result<Option<String>, ForeignOwnershipError> {
    Ok(read_stat_at(proc_root, pid)?.map(|stat| stat.starttime.to_string()))
}

/// Whether a process id currently exists, from procfs alone.
/// Unreadable evidence counts as present: it is not a death certificate.
pub fn pid_alive_at(proc_root: &Path, pid: Option<i64>) -> bool {
    let Some(pid) = pid else {
        return false;
    };
    match pid_start_time_at(proc_root, pid) {
        Ok(start) => start.is_some(),
        Err(_) => true,
    }
}

/// True only when the registry's runner pid still names the same process.
pub fn runner_identity_alive_at(
    proc_root: &Path,
    record: &AgentRecord,
) -> Result<bool, ForeignOwnershipError> {
    let Some(runner_pid) = record.runner_pid else {
        return Ok(false);
    };
    if record
        .runner_boot_id
        .as_deref()
        .is_some_and(|boot| current_boot_id_at(proc_root).map_or(true, |current| current != boot))
    {
        return Ok(false);
    }
    let Some(current) = pid_start_time_at(proc_root, runner_pid)? else {
        return Ok(false);
    };
    // Rows created before runner start ticks existed keep the old answer.
    Ok(record
        .runner_started_at
        .as_deref()
        .is_none_or(|started| started == current))
}

/// Wait within the migration deadline for the source to acknowledge paused intake.
pub fn wait_for_pause_ack_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
    old: &ProcessIdentity,
) -> Result<bool, ForeignOwnershipError> {
    let deadline = Instant::now() + migration_ready_timeout();
    while Instant::now() < deadline {
        if !pid_alive_at(proc_root, Some(old.pid)) {
            return Ok(false);
        }
        if pause_acknowledged_at(base, name, old)? {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(pause_acknowledged_at(base, name, old)? && pid_alive_at(proc_root, Some(old.pid)))
}

/// Wait within the migration deadline for a live replacement-runner identity.
pub fn wait_for_staged_runner_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
    token: &str,
) -> Result<Option<ProcessIdentity>, ForeignOwnershipError> {
    let deadline = Instant::now() + migration_ready_timeout();
    while Instant::now() < deadline {
        if let Some(identity) = read_staged_runner_at(base, proc_root, name, token)? {
            return Ok(Some(identity));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    read_staged_runner_at(base, proc_root, name, token)
}

fn runner_cmdline_proof<'a>(
    proc_root: &'a Path,
    name: Option<&'a str>,
) -> Option<impl Fn(i64, &ProcessStat) -> bool + 'a> {
    let name = name?;
    Some(move |pid: i64, _stat: &ProcessStat| {
        let Ok(raw) = std::fs::read(proc_root.join(pid.to_string()).join("cmdline")) else {
            return false;
        };
        let argv: Vec<String> = raw
            .split(|byte| *byte == 0)
            .filter(|item| !item.is_empty())
            .map(|item| String::from_utf8_lossy(item).into_owned())
            .collect();
        argv.len() >= 2
            && argv.last().map(String::as_str) == Some(name)
            && argv[..argv.len() - 1].iter().any(|item| {
                let base = Path::new(item)
                    .file_name()
                    .and_then(|part| part.to_str())
                    .unwrap_or(item);
                base == "agent_runner.py" || base == "herdr-subagents"
            })
    })
}

/// Stop one recorded runner through a pidfd: SIGTERM, then SIGKILL after grace.
///
/// Returns false when it was already gone. An identity that cannot be
/// pinned raises without a signal.
pub fn terminate_runner_identity_at(
    proc_root: &Path,
    identity: &ProcessIdentity,
    grace: Duration,
    name: Option<&str>,
) -> Result<bool, ForeignOwnershipError> {
    let proof = runner_cmdline_proof(proc_root, name);
    stop_process_at(
        proc_root,
        identity,
        grace,
        proof
            .as_ref()
            .map(|proof| proof as &dyn Fn(i64, &ProcessStat) -> bool),
        None,
        &format!("runner pid {}", identity.pid),
    )
}

/// Stop a worker's harness tree and then its runner, through exact handles.
pub fn terminate_runner_at(
    base: &Path,
    proc_root: &Path,
    record: &AgentRecord,
    grace: Duration,
) -> Result<bool, ForeignOwnershipError> {
    // Spawn and identity publication use this same lock, so even a
    // zero-grace stop observes the detached child before killing its runner.
    let _lock = harness_lock_at(base, &record.name)?;
    let identity = record.runner_identity();
    let runner_alive = identity.is_some() && runner_identity_alive_at(proc_root, record)?;
    let harness = read_active_harness_at(base, &record.name)?;
    // A pre-boot-identity runner's own watchdog owns its harness group:
    // stop that runner first and only then apply the record policy.
    let defer = harness.as_ref().is_some_and(|harness| {
        harness.legacy() && runner_alive && owned_by_record(record, harness)
    });
    let harness_stopped = if defer {
        false
    } else {
        terminate_active_harness_at(base, proc_root, record)?
    };
    let Some(identity) = identity.filter(|_| runner_alive) else {
        return Ok(harness_stopped);
    };
    let stopped = terminate_runner_identity_at(proc_root, &identity, grace, Some(&record.name))?;
    if defer {
        let path = super::registry::active_harness_path_at(base, &record.name)?;
        let deadline = Instant::now() + super::ownership::default_kill_wait();
        while path.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        terminate_active_harness_at(base, proc_root, record)?;
    }
    Ok(stopped || harness_stopped)
}

/// Whether the recorded tmux window exists (missing binary means no window).
fn tmux_target_exists(target: &str) -> bool {
    let Some((session, name)) = target.split_once(':') else {
        return false;
    };
    if session.is_empty() || name.is_empty() {
        return false;
    }
    let output = std::process::Command::new("tmux")
        .args([
            "list-windows",
            "-t",
            &format!("={session}"),
            "-F",
            "#{window_name}",
        ])
        .output();
    match output {
        Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(|line| line == name),
        _ => false,
    }
}

/// Whether the recorded presentation exists (#3044).
///
/// A TUI answers from its pane probe and tmux from its window list,
/// as before. Any other backend with a recorded target gets a
/// bounded Herdr tab proof: only canonical not-found text is absent,
/// while an empty or invalid read, an API error and a timeout stay
/// errors. An empty non-tmux target is absent without a call.
pub fn window_exists(
    proc_root: &Path,
    record: &AgentRecord,
) -> Result<bool, ForeignOwnershipError> {
    if record.mode == "tui" {
        return Ok(record
            .presentation_pane
            .as_ref()
            .is_some_and(|pane| herdr_tui_probe_at(proc_root, pane).pane_alive));
    }
    if record.backend == "tmux" {
        return Ok(tmux_target_exists(&record.tmux_target));
    }
    if record.tmux_target.is_empty() {
        return Ok(false);
    }
    herdr_tab_exists(&record.tmux_target)
}

/// True if the agent was created so recently its runner may not have recorded
/// its pid yet — do not reap it as dead in that window.
pub fn within_startup_grace(record: &AgentRecord) -> bool {
    if record.runner_pid.is_some() {
        return false;
    }
    let Ok(created) = chrono::DateTime::parse_from_rfc3339(&record.created_at) else {
        return false;
    };
    let age = chrono::Local::now().signed_duration_since(created.with_timezone(&chrono::Local));
    age.num_seconds() < 20
}

/// Require a registered agent whose runner still names the same process.
pub fn require_live_agent_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
) -> Result<AgentRecord, ForeignOwnershipError> {
    let name = super::registry::require_valid_name(name)?;
    let registry = super::registry::read_registry_at(base)?;
    let Some(record) = registry.get(name).cloned() else {
        return Err(ForeignOwnershipError {
            code: "unknown_agent",
            message: format!("unknown agent '{name}'; run subagent_status to list live agents"),
        });
    };
    if record.mode == "tui" {
        let Some(pane) = record.presentation_pane.clone() else {
            return Err(ForeignOwnershipError {
                code: "tui_pane_missing",
                message: format!("TUI agent '{name}' has no recorded Herdr pane"),
            });
        };
        let probe = herdr_tui_probe_at(proc_root, &pane);
        if let Some(error) = &probe.error {
            return Err(ForeignOwnershipError {
                code: "tui_probe_failed",
                message: format!(
                    "could not confirm TUI agent '{name}' within {}s: {error}",
                    herdr_api_timeout()
                        .min(Duration::from_secs(1))
                        .as_secs_f64()
                ),
            });
        }
        if !probe.codex_alive {
            return Err(ForeignOwnershipError {
                code: "dead_tui",
                message: format!("TUI agent '{name}' has no live Codex process in pane {pane}"),
            });
        }
        return Ok(record);
    }
    if runner_identity_alive_at(proc_root, &record)? {
        return Ok(record);
    }
    if record.runner_pid.is_none()
        && within_startup_grace(&record)
        && window_exists(proc_root, &record)?
    {
        return Ok(record);
    }
    if record.runner_pid.is_none() {
        return Err(ForeignOwnershipError {
            code: "dead_runner",
            message: format!("agent '{name}' has no runner pid after startup grace"),
        });
    }
    Err(ForeignOwnershipError {
        code: "dead_runner",
        message: format!(
            "agent '{name}' runner pid {} is not alive or was reused",
            record.runner_pid.unwrap_or_default()
        ),
    })
}

/// Queued turn identity and transcript location returned by a send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendResult {
    /// Agent name.
    pub name: String,
    /// Allocated sequence number.
    pub seq: i64,
    /// Per-turn model override.
    pub model: Option<String>,
    /// Transcript location (display string).
    pub transcript: String,
    /// Worker mode.
    pub mode: String,
    /// Herdr pane owning an interactive TUI.
    pub presentation_pane: Option<String>,
    /// Earlier sequences quarantined during TUI delivery.
    pub quarantined: Vec<i64>,
}

/// Queue a prompt for a live headless worker (its next turn).
pub fn send_message_to_agent_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
    text: &str,
    model: Option<&str>,
) -> Result<SendResult, ForeignOwnershipError> {
    if text.is_empty() {
        return Err(ForeignOwnershipError {
            code: "empty_message",
            message: "message must not be empty".to_string(),
        });
    }
    let record = require_live_agent_at(base, proc_root, name)?;
    if record.mode == "tui" && model.is_some() {
        return Err(ForeignOwnershipError {
            code: "tui_model_override_unsupported",
            message:
                "per-message --model is not supported for an interactive TUI; use /model in its tab"
                    .to_string(),
        });
    }
    let seq = enqueue_message_at(base, name, text, model)?;
    let quarantined = if record.mode == "tui" {
        deliver_tui_messages_at(base, &record)?
    } else {
        Vec::new()
    };
    Ok(SendResult {
        name: record.name.clone(),
        seq,
        model: model.map(str::to_owned),
        transcript: transcript_path_at(base, name)?.display().to_string(),
        mode: record.mode.clone(),
        presentation_pane: record.presentation_pane.clone(),
        quarantined,
    })
}

/// Result of clearing a live agent's harness conversation context.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResetResult {
    /// Agent name.
    pub name: String,
    /// Session id before the reset.
    pub previous_session_id: Option<String>,
    /// Transcript location (display string).
    pub transcript: String,
}

fn new_uuid4() -> String {
    let mut bytes = [0_u8; 16];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut bytes))
        .is_ok();
    if !filled {
        let ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = ((ns >> ((index % 8) * 8)) & 0xff) as u8;
        }
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

/// Append the reset marker through a checked descriptor (#3038).
/// `O_NOFOLLOW` refuses a link, so its target is never marked as
/// this worker's transcript, and
/// `O_NONBLOCK` means a pipe is refused at the open or by the type
/// check instead of holding the registry lock. Mode and owner are
/// not judged: a runner's transcript carries no such policy, and
/// fixtures and restores write ordinary modes.
fn append_reset_marker(transcript: &Path) -> Result<(), ForeignOwnershipError> {
    if let Some(parent) = transcript.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| io_error("create transcript dir", parent, &error))?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(transcript)
        .map_err(|error| io_error("append reset marker", transcript, &error))?;
    let metadata = file
        .metadata()
        .map_err(|error| io_error("append reset marker", transcript, &error))?;
    if !metadata.file_type().is_file() {
        return Err(io_error(
            "append reset marker",
            transcript,
            &std::io::Error::new(std::io::ErrorKind::InvalidData, "not a regular file"),
        ));
    }
    file.write_all(b"=== CONTEXT RESET ===\n")
        .map_err(|error| io_error("append reset marker", transcript, &error))
}

/// Clear one idle headless agent's harness session without disturbing its warm slot.
///
/// A busy row, a queued turn and a claimed one all refuse: a runner
/// claims by renaming its inbox entry to inflight before it loads the
/// record or marks it busy, so the inbox is listed first and inflight
/// second under the registry lock, where a claim is in one or the
/// other. The intake lock is not taken, because a runner holds it for
/// the whole turn and a reset would block instead of refusing.
pub fn reset_agent_context_at(
    base: &Path,
    name: &str,
) -> Result<ResetResult, ForeignOwnershipError> {
    let name = super::registry::require_valid_name(name)?.to_string();
    let transcript_file = transcript_path_at(base, &name)?;
    let previous = with_registry_lock_at(base, |agents| {
        let Some(record) = agents.get_mut(&name) else {
            return Err(ForeignOwnershipError {
                code: "unknown_agent",
                message: format!("unknown agent '{name}'"),
            });
        };
        if record.mode == "tui" {
            return Err(ForeignOwnershipError {
                code: "tui_reset_unsupported",
                message: "interactive TUI context is owned by its visible Codex process; use /new or /resume in that tab".to_string(),
            });
        }
        if record.status == "busy"
            || pending_count_at(base, &name)? > 0
            || inflight_count_at(base, &name)? > 0
        {
            return Err(ForeignOwnershipError {
                code: "agent_busy",
                message: format!(
                    "agent '{name}' has an active or queued turn; reset it at an idle task boundary"
                ),
            });
        }
        let previous = record.session_id.clone();
        record.session_id = if record.harness == "muse" {
            Some(new_uuid4())
        } else {
            None
        };
        append_reset_marker(&transcript_file)?;
        Ok(previous)
    })?;
    Ok(ResetResult {
        name,
        previous_session_id: previous,
        transcript: transcript_file.display().to_string(),
    })
}

/// Worker output with its requested read mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadResult {
    /// Agent name.
    pub name: String,
    /// Requested read mode.
    pub mode: String,
    /// Output text.
    pub text: String,
}

/// Read durable headless turn output, rejecting unsupported boundaries.
/// TUI scrollback arrives with its presentation slice and refuses by name.
pub fn read_agent_output_at(
    base: &Path,
    name: &str,
    mode: &str,
    since_turn: Option<i64>,
    tail: Option<i64>,
) -> Result<ReadResult, ForeignOwnershipError> {
    let bad = |message: &str| ForeignOwnershipError {
        code: "bad_read_mode",
        message: message.to_string(),
    };
    if !matches!(mode, "all" | "last" | "since_turn" | "tail") {
        return Err(bad("mode must be one of: all, last, since_turn, tail"));
    }
    if mode == "since_turn" && since_turn.is_none() {
        return Err(bad("since_turn mode requires since_turn"));
    }
    if mode == "tail" && tail.is_none() {
        return Err(bad("tail mode requires tail"));
    }
    let name = super::registry::require_valid_name(name)?;
    let registry = super::registry::read_registry_at(base)?;
    if let Some(record) = registry.get(name) {
        if record.mode == "tui" {
            if record.presentation_pane.is_none() {
                return Err(ForeignOwnershipError {
                    code: "tui_pane_missing",
                    message: format!("TUI agent '{name}' has no recorded Herdr pane"),
                });
            }
            if since_turn.is_some() {
                return Err(ForeignOwnershipError {
                    code: "tui_since_turn_unsupported",
                    message: format!(
                        "TUI agent '{name}' has no durable turn-boundary capture; since_turn cannot be honored for an interactive TUI backend. Use mode=\"tail\" (optionally with an explicit `tail` line count) instead."
                    ),
                });
            }
            if mode == "last" {
                return Err(ForeignOwnershipError {
                    code: "tui_last_unsupported",
                    message: format!(
                        "TUI agent '{name}' cannot identify \"the last answer\" distinctly from scrollback; mode=\"last\" is not supported for an interactive TUI backend. Use mode=\"tail\" (optionally with an explicit `tail` line count) instead."
                    ),
                });
            }
            let pane = record.presentation_pane.clone().unwrap_or_default();
            let scrollback = read_tui_recent_scrollback(&pane)?;
            let text = if mode == "all" {
                scrollback
            } else {
                let lines: Vec<&str> = scrollback.lines().collect();
                let tail = tail.unwrap_or(500);
                let selected: &[&str] = if tail <= 0 {
                    &[]
                } else {
                    &lines[lines.len().saturating_sub(tail as usize)..]
                };
                let mut text = selected.join("\n");
                if !selected.is_empty() {
                    text.push('\n');
                }
                text
            };
            return Ok(ReadResult {
                name: name.to_string(),
                mode: mode.to_string(),
                text,
            });
        }
    }
    let transcript_file = transcript_path_at(base, name)?;
    if !registry.contains_key(name) && !transcript_file.exists() {
        return Err(ForeignOwnershipError {
            code: "unknown_agent",
            message: format!("unknown agent '{name}' and no archived transcript"),
        });
    }
    let no_transcript = |code: &'static str| ForeignOwnershipError {
        code,
        message: format!("no transcript yet for '{name}'"),
    };
    let text = match mode {
        "last" => {
            let path = last_message_path_at(base, name)?;
            if !path.exists() {
                return Err(ForeignOwnershipError {
                    code: "no_completed_turn",
                    message: format!("no completed turn yet for '{name}' (no last-message.txt)"),
                });
            }
            std::fs::read_to_string(&path).map_err(|e| io_error("read last message", &path, &e))?
        }
        "since_turn" => {
            let since = since_turn.unwrap_or_default();
            if !transcript_file.exists() {
                return Err(no_transcript("no_transcript"));
            }
            let content = std::fs::read_to_string(&transcript_file)
                .map_err(|e| io_error("read transcript", &transcript_file, &e))?;
            let marker = format!("===TURN {since} START");
            let lines: Vec<&str> = content.lines().collect();
            match lines.iter().position(|line| line.starts_with(&marker)) {
                Some(index) => format!("{}\n", lines[index..].join("\n")),
                None => {
                    return Err(ForeignOwnershipError {
                        code: "turn_not_found",
                        message: format!("turn {since} not found in '{name}' transcript"),
                    })
                }
            }
        }
        "tail" => {
            let tail = tail.unwrap_or_default();
            if tail < 0 {
                return Err(bad("tail must be non-negative"));
            }
            if !transcript_file.exists() {
                return Err(no_transcript("no_transcript"));
            }
            let content = std::fs::read_to_string(&transcript_file)
                .map_err(|e| io_error("read transcript", &transcript_file, &e))?;
            let lines: Vec<&str> = content.lines().collect();
            let selected: &[&str] = if tail == 0 {
                &[]
            } else {
                &lines[lines.len().saturating_sub(tail as usize)..]
            };
            format!("{}\n", selected.join("\n"))
        }
        _ => {
            if !transcript_file.exists() {
                return Err(no_transcript("no_transcript"));
            }
            std::fs::read_to_string(&transcript_file)
                .map_err(|e| io_error("read transcript", &transcript_file, &e))?
        }
    };
    Ok(ReadResult {
        name: name.to_string(),
        mode: mode.to_string(),
        text,
    })
}

fn herdr_bin() -> String {
    std::env::var("HERDR_BIN").unwrap_or_else(|_| "herdr".to_string())
}

fn herdr_api_timeout() -> Duration {
    std::env::var("SUBAGENTS_HERDR_TIMEOUT")
        .ok()
        .and_then(|value| value.parse::<f64>().ok())
        .and_then(|seconds| Duration::try_from_secs_f64(seconds.max(0.0)).ok())
        .unwrap_or(Duration::from_secs(2))
}

fn run_bounded(argv: &[String], timeout: Duration) -> Option<std::process::Output> {
    let mut child = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().ok(),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// One bounded Herdr request, returning its `result` object (or wait-event envelope).
///
/// Only commands that answer JSON belong here (reads, creates, tab
/// rename, agent wait), so empty stdout stays `herdr_api_invalid`:
/// an empty read must never prove existence. Commands that answer
/// only by exit status go through `herdr_action`.
pub fn herdr_call(
    args: &[&str],
    timeout: Option<Duration>,
) -> Result<Value, ForeignOwnershipError> {
    let timeout = timeout.unwrap_or_else(herdr_api_timeout);
    let mut argv = vec![herdr_bin()];
    argv.extend(args.iter().map(|arg| arg.to_string()));
    let joined = args.join(" ");
    let output = run_bounded(&argv, timeout).ok_or_else(|| ForeignOwnershipError {
        code: "herdr_unavailable",
        message: format!(
            "Herdr probe {joined} failed within {}s",
            timeout.as_secs_f64()
        ),
    })?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = if !stderr.trim().is_empty() {
            stderr.trim().to_string()
        } else if !stdout.trim().is_empty() {
            stdout.trim().to_string()
        } else {
            format!("exit {}", output.status.code().unwrap_or_default())
        };
        return Err(ForeignOwnershipError {
            code: "herdr_api_failed",
            message: format!("herdr {joined} failed: {detail}"),
        });
    }
    let raw: Value = serde_json::from_str(&stdout).map_err(|_| ForeignOwnershipError {
        code: "herdr_api_invalid",
        message: format!(
            "herdr {joined} returned invalid API JSON: {}",
            stdout.trim()
        ),
    })?;
    let Some(obj) = raw.as_object() else {
        return Err(ForeignOwnershipError {
            code: "herdr_api_invalid",
            message: format!(
                "herdr {joined} returned invalid API JSON: {}",
                stdout.trim()
            ),
        });
    };
    if let Some(payload) = obj.get("result") {
        if payload.is_object() {
            return Ok(payload.clone());
        }
        return Err(ForeignOwnershipError {
            code: "herdr_api_invalid",
            message: format!("herdr {joined} returned no object"),
        });
    }
    if obj.get("event").is_some_and(Value::is_string)
        && obj.get("data").is_some_and(Value::is_object)
    {
        return Ok(raw);
    }
    Err(ForeignOwnershipError {
        code: "herdr_api_invalid",
        message: format!(
            "herdr {joined} returned invalid API JSON: {}",
            stdout.trim()
        ),
    })
}

fn herdr_not_found(error: &ForeignOwnershipError) -> bool {
    let message = error.message.to_lowercase();
    message.contains("not_found") || message.contains("not found")
}

/// Bounded health/state snapshot for one interactive Herdr-hosted TUI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TuiProbe {
    /// Whether the pane has foreground processes.
    pub pane_alive: bool,
    /// Whether the Codex process is alive in the pane.
    pub codex_alive: bool,
    /// Herdr agent status string.
    pub status: String,
    /// Codex pid when found.
    pub pid: Option<i64>,
    /// Probe error, when the probe itself failed.
    pub error: Option<String>,
}

/// Inspect a TUI pane without allowing status/gc to block indefinitely.
pub fn herdr_tui_probe_at(proc_root: &Path, pane_id: &str) -> TuiProbe {
    let timeout = Some(herdr_api_timeout().min(Duration::from_secs(1)));
    let outcome = (|| -> Result<TuiProbe, ForeignOwnershipError> {
        let info = herdr_call(&["pane", "process-info", "--pane", pane_id], timeout)?;
        let process_info = info.get("process_info").cloned().unwrap_or(Value::Null);
        let Some(process_info) = process_info.as_object() else {
            return Err(ForeignOwnershipError {
                code: "herdr_api_invalid",
                message: "Herdr did not return pane process information".to_string(),
            });
        };
        let processes: Vec<&serde_json::Map<String, Value>> = process_info
            .get("foreground_processes")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_object).collect())
            .filter(|items: &Vec<_>| {
                process_info
                    .get("foreground_processes")
                    .and_then(Value::as_array)
                    .is_some_and(|all| all.len() == items.len())
            })
            .unwrap_or_default();
        let pane_alive = !processes.is_empty();
        let codex_name = Path::new(&super::runner::codex_bin())
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "codex".to_string());
        let codex_process = processes.iter().find(|process| {
            process.get("name").and_then(Value::as_str) == Some(codex_name.as_str())
                || process
                    .get("argv")
                    .and_then(Value::as_array)
                    .and_then(|argv| argv.first())
                    .and_then(Value::as_str)
                    == Some(super::runner::codex_bin().as_str())
        });
        let pid = codex_process
            .and_then(|process| process.get("pid"))
            .and_then(Value::as_i64);
        let agent = herdr_call(&["agent", "get", pane_id], timeout)?;
        let status = agent
            .get("agent")
            .and_then(|agent| agent.get("agent_status"))
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        Ok(TuiProbe {
            pane_alive,
            codex_alive: pid.is_some_and(|pid| pid_alive_at(proc_root, Some(pid))),
            status,
            pid,
            error: None,
        })
    })();
    outcome.unwrap_or_else(|error| TuiProbe {
        pane_alive: false,
        codex_alive: false,
        status: "probe_error".to_string(),
        pid: None,
        error: Some(error.message),
    })
}

/// Move the agent's state dir under `state/_archive/` (transcripts kept).
pub fn archive_state_at(base: &Path, name: &str) -> Result<Option<PathBuf>, ForeignOwnershipError> {
    let src = agent_dir_at(base, name)?;
    if !src.exists() {
        return Ok(None);
    }
    let archive = state_dir(base).join("_archive");
    std::fs::create_dir_all(&archive).map_err(|e| io_error("create archive", &archive, &e))?;
    let stamp = chrono::Local::now().format("%Y%m%dT%H%M%S").to_string();
    let mut dest = archive.join(format!("{name}-{stamp}"));
    let mut n = 1;
    while dest.exists() {
        dest = archive.join(format!("{name}-{stamp}-{n}"));
        n += 1;
    }
    std::fs::rename(&src, &dest).map_err(|e| io_error("archive state", &src, &e))?;
    Ok(Some(dest))
}

fn recorded_identity_at(path: &Path) -> Result<ProcessIdentity, ForeignOwnershipError> {
    let unknown = |message: String| ForeignOwnershipError {
        code: "runner_identity_unknown",
        message,
    };
    let bytes = std::fs::read(path).map_err(|e| {
        unknown(format!(
            "{} is unreadable or malformed: {e}",
            path.display()
        ))
    })?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|e| {
        unknown(format!(
            "{} is unreadable or malformed: {e}",
            path.display()
        ))
    })?;
    let Some(obj) = value.as_object() else {
        return Err(unknown(format!("{} is not an object", path.display())));
    };
    let pid = obj.get("pid").and_then(Value::as_i64);
    if !matches!(pid, Some(pid) if (2..=(1_i64 << 31) - 1).contains(&pid)) {
        return Err(unknown(format!("{} has no valid pid", path.display())));
    }
    let started_at = obj.get("started_at");
    if started_at.is_some_and(|value| !value.is_null() && !value.is_string()) {
        return Err(unknown(format!(
            "{} has an invalid started_at",
            path.display()
        )));
    }
    let boot_id = obj.get("boot_id");
    if boot_id.is_some_and(|value| {
        !value.is_null() && !value.as_str().is_some_and(super::ownership::valid_boot_id)
    }) {
        return Err(unknown(format!(
            "{} has an invalid boot_id",
            path.display()
        )));
    }
    Ok(ProcessIdentity::new(
        pid.unwrap_or_default(),
        started_at.and_then(Value::as_str).map(str::to_owned),
        boot_id.and_then(Value::as_str).map(str::to_owned),
    ))
}

/// Whether every process recorded for one worker is provably gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Liveness {
    /// Every recorded process has exited or its pid was reused.
    Dead,
    /// At least one recorded process may still run.
    Alive,
    /// Evidence cannot prove death.
    Inconclusive,
}

/// Whether every process recorded for one worker is provably gone.
///
/// Records are checked in order: the registry row's runner (bound to its
/// boot by the sidecar), a different pid in runner.pid, the recorded
/// harness leader and its tree, and staged replacement runners.
pub fn recorded_liveness_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
    starting_grace: bool,
) -> (Liveness, String) {
    let inconclusive = |detail: String| (Liveness::Inconclusive, detail);
    let registry_path = super::registry::registry_path(base);
    let state = state_dir(base).join(name);
    let rows: Value = if registry_path.exists() {
        match std::fs::read(&registry_path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|e| e.to_string()))
        {
            Ok(rows) => rows,
            Err(error) => {
                return inconclusive(format!("the runtime records are malformed: {error}"));
            }
        }
    } else {
        Value::Array(Vec::new())
    };
    let Some(rows) = rows.as_array() else {
        return inconclusive(format!(
            "{} is not a JSON array of objects",
            registry_path.display()
        ));
    };
    if !rows.iter().all(Value::is_object) {
        return inconclusive(format!(
            "{} is not a JSON array of objects",
            registry_path.display()
        ));
    }
    let matching: Vec<&serde_json::Map<String, Value>> = rows
        .iter()
        .filter_map(Value::as_object)
        .filter(|row| row.get("name").and_then(Value::as_str) == Some(name))
        .collect();
    if matching.len() > 1 {
        return inconclusive(format!(
            "{} has more than one row for '{name}'",
            registry_path.display()
        ));
    }
    let row = matching.first().copied();
    let mut processes: Vec<(&str, ProcessIdentity)> = Vec::new();
    let mut row_pid: Option<i64> = None;
    if let Some(row) = row {
        match row.get("mode").and_then(Value::as_str) {
            Some("tui") => {
                return inconclusive(
                    "the row is an interactive TUI, whose liveness this proof does not cover"
                        .to_string(),
                );
            }
            None if super::registry::presentation_identity_path_at(base, name)
                .is_ok_and(|path| path.exists()) =>
            {
                return inconclusive(
                    "the row has no mode and a presentation sidecar marks it as a possible TUI"
                        .to_string(),
                );
            }
            Some(mode) if mode != "headless" => {
                return inconclusive(format!("the row has an unsupported mode '{mode}'"));
            }
            _ => {}
        }
        let raw_started = row.get("runner_started_at");
        if raw_started.is_some_and(|value| !value.is_null() && !value.is_string()) {
            return inconclusive("the row has an invalid runner_started_at".to_string());
        }
        if let Some(raw_pid) = row.get("runner_pid").filter(|value| !value.is_null()) {
            let Some(pid) = raw_pid
                .as_i64()
                .filter(|pid| (1..=(1_i64 << 31) - 1).contains(pid))
            else {
                return inconclusive("the row has an invalid runner_pid".to_string());
            };
            row_pid = Some(pid);
            // Join the boot sidecar directly (never the registry reader:
            // gc calls this under the registry lock, and flock is per
            // open-file-description, so re-entering it would self-deadlock).
            let boot_id = super::registry::runner_identity_path_at(base, name)
                .ok()
                .and_then(|path| std::fs::read(path).ok())
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .filter(|sidecar| {
                    sidecar.get("schema").and_then(Value::as_str)
                        == Some(super::ownership::RUNNER_SCHEMA)
                        && sidecar.get("name").and_then(Value::as_str) == Some(name)
                        && sidecar.get("runner_pid").and_then(Value::as_i64) == Some(pid)
                })
                .and_then(|sidecar| {
                    sidecar
                        .get("runner_boot_id")
                        .and_then(Value::as_str)
                        .filter(|boot| super::ownership::valid_boot_id(boot))
                        .map(str::to_owned)
                });
            processes.push((
                "its runner",
                ProcessIdentity::new(
                    pid,
                    raw_started.and_then(Value::as_str).map(str::to_owned),
                    boot_id,
                ),
            ));
        }
    }
    if let Ok(pid_path) = runner_pid_path_at(base, name) {
        if pid_path.exists() {
            let text = std::fs::read_to_string(&pid_path)
                .unwrap_or_default()
                .trim()
                .to_string();
            let parsed = text
                .parse::<i64>()
                .ok()
                .filter(|pid| (1..=(1_i64 << 31) - 1).contains(pid));
            let Some(pid) = parsed.filter(|_| text.bytes().all(|b| b.is_ascii_digit())) else {
                return inconclusive(format!("{} is malformed", pid_path.display()));
            };
            if Some(pid) != row_pid {
                processes.push((
                    "the runner named in runner.pid",
                    ProcessIdentity::new(pid, None, None),
                ));
            }
        }
    }
    let mut harness = None;
    let harness_path = state.join("active-harness.json");
    if harness_path.exists() {
        match recorded_identity_at(&harness_path) {
            Ok(identity) => processes.push(("its harness", identity)),
            Err(error) => return inconclusive(error.message),
        }
        match read_active_harness_at(base, name) {
            Ok(record) => harness = record,
            Err(error) => return inconclusive(error.message),
        }
    }
    if state.is_dir() {
        if let Ok(entries) = std::fs::read_dir(&state) {
            let mut staged: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .and_then(|file| file.to_str())
                        .is_some_and(|file| {
                            file.starts_with("MIGRATION_STAGED_") && file.ends_with(".json")
                        })
                })
                .collect();
            staged.sort();
            for path in staged {
                match recorded_identity_at(&path) {
                    Ok(identity) => processes.push(("a staged replacement runner", identity)),
                    Err(error) => return inconclusive(error.message),
                }
            }
        }
    }
    let mut gone: Vec<String> = Vec::new();
    for (label, identity) in &processes {
        match super::ownership::recorded_process_alive_at(proc_root, label, identity) {
            Ok(Some(alive)) => return (Liveness::Alive, alive),
            Ok(None) => {}
            Err(error) => return inconclusive(error.message),
        }
        gone.push(format!("{label} (pid {})", identity.pid));
        if *label == "its harness" {
            if let Some(harness) = &harness {
                match super::ownership::tree_alive_at(proc_root, harness) {
                    Ok(Some(member)) => return (Liveness::Alive, member),
                    Ok(None) => {}
                    Err(error) => return inconclusive(error.message),
                }
            }
        }
    }
    if starting_grace {
        if let Some(row) = row {
            if row_pid.is_none() {
                let created = row
                    .get("created_at")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let Ok(instant) = chrono::DateTime::parse_from_rfc3339(created) else {
                    return inconclusive(format!(
                        "the row records no runner process and its created_at '{created}' cannot be read"
                    ));
                };
                let age =
                    chrono::Utc::now().signed_duration_since(instant.with_timezone(&chrono::Utc));
                if age.num_seconds() < 20 {
                    return inconclusive(
                        "the row records no runner process yet; its runner may still be starting"
                            .to_string(),
                    );
                }
            }
        }
    }
    let detail = if gone.is_empty() {
        "no recorded process".to_string()
    } else {
        format!(
            "every recorded process has exited or its PID now names a newer process: {}",
            gone.join(", ")
        )
    };
    (Liveness::Dead, detail)
}

fn stop_recorded_staged_runners_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
) -> Result<(), ForeignOwnershipError> {
    let state = state_dir(base).join(name);
    if !state.is_dir() {
        return Ok(());
    }
    let mut staged: Vec<PathBuf> = std::fs::read_dir(&state)
        .map_err(|e| io_error("list staged runners", &state, &e))?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|file| file.to_str())
                .is_some_and(|file| {
                    file.starts_with("MIGRATION_STAGED_") && file.ends_with(".json")
                })
        })
        .collect();
    staged.sort();
    for path in staged {
        let identity = recorded_identity_at(&path)?;
        if super::ownership::recorded_process_alive_at(
            proc_root,
            "a staged replacement runner",
            &identity,
        )?
        .is_some()
        {
            terminate_runner_identity_at(proc_root, &identity, Duration::from_secs(2), Some(name))?;
        }
    }
    Ok(())
}

/// The exact tmux target for a recorded `session:name` window.
pub fn exact_tmux_target(target: &str) -> Result<String, ForeignOwnershipError> {
    let Some((session, name)) = target.split_once(':') else {
        return Err(ForeignOwnershipError {
            code: "invalid_tmux_target",
            message: format!("invalid recorded tmux window target '{target}'"),
        });
    };
    if session.is_empty() || name.is_empty() {
        return Err(ForeignOwnershipError {
            code: "invalid_tmux_target",
            message: format!("invalid recorded tmux window target '{target}'"),
        });
    }
    Ok(format!("={session}:={name}"))
}

/// The tmux session subagents live in (`$SUBAGENTS_TMUX_SESSION`).
pub fn tmux_session() -> String {
    std::env::var("SUBAGENTS_TMUX_SESSION").unwrap_or_else(|_| "subagents".to_string())
}

/// Whether a named tmux window exists in the subagents session.
pub fn tmux_window_exists(name: &str) -> bool {
    tmux_target_exists(&format!("{}:{name}", tmux_session()))
}

/// Close the presentation belonging to this record without closing its workspace.
pub fn kill_window(record: &AgentRecord) {
    if record.backend == "tmux" {
        if let Ok(target) = exact_tmux_target(&record.tmux_target) {
            let _ = std::process::Command::new("tmux")
                .args(["kill-window", "-t", &target])
                .output();
        }
    } else if let Some(tab) = record
        .tmux_target
        .split(':')
        .nth(1)
        .filter(|tab| !tab.is_empty())
    {
        // Herdr: close just the agent's tab. The short-id fallback
        // runs only on a real failure, never on an empty success.
        let _ = herdr_action(&["tab", "close", &record.tmux_target])
            .or_else(|_| herdr_action(&["tab", "close", tab]));
    }
}

fn herdr_workspace_from_tab(tab_id: &str) -> Option<String> {
    let (workspace_id, separator, _tab) = match tab_id.split_once(':') {
        Some((a, b)) => (a, ":", b),
        None => return None,
    };
    let _ = separator;
    if workspace_id.is_empty() {
        None
    } else {
        Some(workspace_id.to_string())
    }
}

/// False only for a confirmed missing workspace; unknown preserves state.
fn herdr_workspace_exists(workspace_id: &str) -> Option<bool> {
    match herdr_call(
        &["workspace", "get", workspace_id],
        Some(herdr_api_timeout().min(Duration::from_secs(1))),
    ) {
        Ok(_) => Some(true),
        Err(error) if herdr_not_found(&error) => Some(false),
        Err(_) => None,
    }
}

fn write_workspace_loss_snapshot_at(
    base: &Path,
    record: &AgentRecord,
    workspace_id: &str,
) -> Result<PathBuf, ForeignOwnershipError> {
    ensure_agent_dirs_at(base, &record.name)?;
    let path = agent_dir_at(base, &record.name)?.join("WORKSPACE_LOST.json");
    let payload = serde_json::json!({
        "detected_at": now_iso(),
        "workspace_id": workspace_id,
        "agent": record.to_dict(),
        "recovery": "The Herdr workspace disappeared. Read transcript.log and this saved registry row before starting a replacement agent. A TUI's visible-only scrollback may be unavailable after a hard workspace death.",
    });
    write_durable_json(&path, &payload)
        .map_err(|e| io_error("write workspace loss snapshot", &path, &e))?;
    Ok(path)
}

fn reap_workspace_loss_at(
    base: &Path,
    proc_root: &Path,
    record: &AgentRecord,
    workspace_id: &str,
) -> Result<String, ForeignOwnershipError> {
    let snapshot = write_workspace_loss_snapshot_at(base, record, workspace_id)?;
    if record.mode == "headless" {
        terminate_active_harness_at(base, proc_root, record)?;
    }
    let dest = archive_state_at(base, &record.name)?;
    let saved_snapshot = match &dest {
        Some(dest) => dest.join("WORKSPACE_LOST.json"),
        None => snapshot,
    };
    let tail = dest
        .as_ref()
        .map(|dest| format!("; state archived to {}", dest.display()))
        .unwrap_or_default();
    write_event_at(
        base,
        "herdr_workspace_lost",
        &record.name,
        None,
        None,
        Some(&last_message_preview_at(base, &record.name, 240)?),
    )?;
    Ok(format!(
        "reaped {} (Herdr workspace {workspace_id} is gone; hard workspace death may have interrupted a turn; recovery snapshot {}{tail})",
        record.name,
        saved_snapshot.display()
    ))
}

/// Reap registry entries whose runner process is truly gone.
///
/// Returns human-readable notes (one per reaped agent) so callers can print
/// a visible record — silent reaping would hide lost work.
pub fn gc_at(base: &Path, proc_root: &Path) -> Result<Vec<String>, ForeignOwnershipError> {
    let mut notes: Vec<String> = Vec::new();
    let mut workspace_state: std::collections::HashMap<String, Option<bool>> = Default::default();
    with_registry_lock_at(base, |agents| {
        for name in agents.keys().cloned().collect::<Vec<_>>() {
            let rec = agents[&name].clone();
            if within_startup_grace(&rec) {
                continue;
            }
            if rec.backend == "herdr" {
                if let Some(workspace_id) = herdr_workspace_from_tab(&rec.tmux_target) {
                    let exists = *workspace_state
                        .entry(workspace_id.clone())
                        .or_insert_with(|| herdr_workspace_exists(&workspace_id));
                    match exists {
                        None => {
                            notes.push(format!(
                                "{name} Herdr workspace {workspace_id} probe failed; preserving state instead of assuming a workspace death"
                            ));
                            continue;
                        }
                        Some(false) => {
                            let process_alive = rec.mode == "headless"
                                && runner_identity_alive_at(proc_root, &rec)?;
                            if process_alive {
                                notes.push(format!(
                                    "{name} degraded: Herdr workspace {workspace_id} is gone but runner pid {} remains alive; recover its presentation before sending work",
                                    rec.runner_pid.unwrap_or_default()
                                ));
                                write_event_at(
                                    base,
                                    "herdr_workspace_lost",
                                    &name,
                                    None,
                                    None,
                                    Some(&last_message_preview_at(base, &name, 240)?),
                                )?;
                                continue;
                            }
                            match reap_workspace_loss_at(base, proc_root, &rec, &workspace_id) {
                                Ok(note) => notes.push(note),
                                Err(error) => {
                                    notes.push(format!(
                                        "{name} degraded: Herdr workspace {workspace_id} is gone but its harness could not be cleaned ({}); preserving state",
                                        error.message
                                    ));
                                    continue;
                                }
                            }
                            agents.remove(&name);
                            continue;
                        }
                        Some(true) => {}
                    }
                }
            }
            if rec.mode == "tui" {
                let Some(pane) = rec.presentation_pane.clone() else {
                    notes.push(format!(
                        "{name} degraded: TUI registry row has no pane id; preserving state"
                    ));
                    continue;
                };
                let probe = herdr_tui_probe_at(proc_root, &pane);
                if let Some(error) = &probe.error {
                    notes.push(format!(
                        "{name} TUI probe failed; preserving state: {error}"
                    ));
                    continue;
                }
                if probe.pane_alive {
                    if !probe.codex_alive {
                        notes.push(format!(
                            "{name} degraded: Herdr TUI pane {pane} is alive but Codex is not its foreground process; preserving it for inspection"
                        ));
                    }
                    continue;
                }
                let tab = match herdr_tab_exists(&rec.tmux_target) {
                    Ok(tab) => tab,
                    Err(error) => {
                        notes.push(format!(
                            "{name} Herdr tab probe failed; preserving state: {}",
                            error.message
                        ));
                        continue;
                    }
                };
                if tab {
                    notes.push(format!(
                        "{name} degraded: Herdr tab {} remains but its TUI pane is gone; preserving state for inspection",
                        rec.tmux_target
                    ));
                    continue;
                }
                let dest = archive_state_at(base, &name)?;
                agents.remove(&name);
                let tail = dest
                    .as_ref()
                    .map(|dest| format!("; state archived to {}", dest.display()))
                    .unwrap_or_default();
                notes.push(format!("reaped {name} (Herdr TUI pane is gone){tail}"));
                continue;
            }
            let win = match window_exists(proc_root, &rec) {
                Ok(win) => win,
                Err(error) => {
                    notes.push(format!(
                        "{name} Herdr tab probe failed; preserving state: {}",
                        error.message
                    ));
                    continue;
                }
            };
            let runner_alive = runner_identity_alive_at(proc_root, &rec)?;
            if runner_alive {
                if !win {
                    notes.push(format!(
                        "{name} degraded: runner pid {} is alive but {} presentation {} is missing; recreate presentation",
                        rec.runner_pid.unwrap_or_default(),
                        rec.backend,
                        if rec.tmux_target.is_empty() { &rec.name } else { &rec.tmux_target }
                    ));
                }
                continue;
            }
            let reason = match rec.runner_pid {
                None => "runner pid missing after startup grace".to_string(),
                Some(pid) => format!("runner pid {pid} not alive or reused"),
            };
            if let Err(error) = terminate_active_harness_at(base, proc_root, &rec) {
                notes.push(format!(
                    "{name} degraded: {reason}, but its harness could not be cleaned ({}); preserving state",
                    error.message
                ));
                continue;
            }
            let (verdict, detail) = recorded_liveness_at(base, proc_root, &name, true);
            if verdict != Liveness::Dead {
                let verdict_name = match verdict {
                    Liveness::Alive => "alive",
                    Liveness::Inconclusive => "inconclusive",
                    Liveness::Dead => "dead",
                };
                notes.push(format!(
                    "{name} degraded: {reason}, but a recorded process is {verdict_name} ({detail}); preserving state"
                ));
                continue;
            }
            if win {
                kill_window(&rec);
            }
            let dest = archive_state_at(base, &name)?;
            agents.remove(&name);
            let tail = dest
                .as_ref()
                .map(|dest| format!("; state archived to {}", dest.display()))
                .unwrap_or_default();
            notes.push(format!("reaped {name} ({reason}){tail}"));
        }
        Ok(())
    })?;
    Ok(notes)
}

/// A bounded Herdr tab proof: only canonical not-found text is
/// absent (#3044). An empty or invalid read, an API error and a
/// timeout are errors, never existence or absence.
fn herdr_tab_exists(tab_id: &str) -> Result<bool, ForeignOwnershipError> {
    match herdr_call(&["tab", "get", tab_id], None) {
        Ok(_) => Ok(true),
        Err(error) if herdr_not_found(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

/// A worker snapshot combining registry identity, process health, and queue counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentStatus {
    /// Agent name.
    pub name: String,
    /// Harness identifier.
    pub harness: String,
    /// Presentation backend.
    pub backend: String,
    /// Tmux target or Herdr tab id.
    pub tmux_target: String,
    /// Working directory.
    pub cwd: String,
    /// Model override.
    pub model: Option<String>,
    /// Harness session id.
    pub session_id: Option<String>,
    /// Display status.
    pub status: String,
    /// Runner pid.
    pub runner_pid: Option<i64>,
    /// Runner kernel start ticks.
    pub runner_started_at: Option<String>,
    /// Next message sequence number.
    pub next_seq: i64,
    /// Creation timestamp.
    pub created_at: String,
    /// Last turn timestamp.
    pub last_turn_at: Option<String>,
    /// Whether the presentation window/tab is alive.
    pub window_alive: bool,
    /// Whether the runner process is alive.
    pub runner_alive: bool,
    /// Whether a live runner has lost its presentation.
    pub presentation_degraded: bool,
    /// Pending message count.
    pub pending: usize,
    /// Transcript path (display string).
    pub transcript: String,
    /// Bounded preview of the latest answer.
    pub last_message_preview: String,
    /// Worker mode.
    pub mode: String,
    /// Herdr pane owning an interactive TUI.
    pub presentation_pane: Option<String>,
    /// Whether automation is paused for this worker.
    pub automation_paused: bool,
}

/// Worker status snapshots plus garbage-collection notes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusResult {
    /// Snapshots by sorted agent name.
    pub agents: Vec<AgentStatus>,
    /// Garbage-collection notes from the pre-pass.
    pub gc_notes: Vec<String>,
}

fn agent_status_at(
    base: &Path,
    proc_root: &Path,
    record: &AgentRecord,
) -> Result<AgentStatus, ForeignOwnershipError> {
    if record.mode == "tui" {
        let probe = match &record.presentation_pane {
            None => TuiProbe {
                pane_alive: false,
                codex_alive: false,
                status: "probe_error".to_string(),
                pid: None,
                error: Some("registry row has no TUI pane id".to_string()),
            },
            Some(pane) => herdr_tui_probe_at(proc_root, pane),
        };
        let status = if let Some(error) = &probe.error {
            format!("probe_error: {error}")
        } else {
            match probe.status.as_str() {
                "working" => "busy".to_string(),
                "idle" | "done" => "idle".to_string(),
                "blocked" => "blocked".to_string(),
                _ => "unknown".to_string(),
            }
        };
        return Ok(AgentStatus {
            name: record.name.clone(),
            harness: record.harness.clone(),
            backend: record.backend.clone(),
            tmux_target: record.tmux_target.clone(),
            cwd: record.cwd.clone(),
            model: record.model.clone(),
            session_id: record.session_id.clone(),
            status,
            runner_pid: probe.pid,
            runner_started_at: match probe.pid {
                Some(pid) => pid_start_time_at(proc_root, pid).unwrap_or(None),
                None => None,
            },
            next_seq: record.next_seq,
            created_at: record.created_at.clone(),
            last_turn_at: record.last_turn_at.clone(),
            window_alive: probe.pane_alive,
            runner_alive: probe.codex_alive,
            presentation_degraded: probe.pane_alive && !probe.codex_alive,
            pending: pending_count_at(base, &record.name)?,
            transcript: format!(
                "herdr pane {}",
                record.presentation_pane.as_deref().unwrap_or("<missing>")
            ),
            last_message_preview: String::new(),
            mode: record.mode.clone(),
            presentation_pane: record.presentation_pane.clone(),
            automation_paused: agent_dir_at(base, &record.name)
                .is_ok_and(|dir| dir.join("automation-paused").exists()),
        });
    }
    let runner_alive = runner_identity_alive_at(proc_root, record)?;
    let win = window_exists(proc_root, record)?;
    Ok(AgentStatus {
        name: record.name.clone(),
        harness: record.harness.clone(),
        backend: record.backend.clone(),
        tmux_target: record.tmux_target.clone(),
        cwd: record.cwd.clone(),
        model: record.model.clone(),
        session_id: record.session_id.clone(),
        status: record.status.clone(),
        runner_pid: record.runner_pid,
        runner_started_at: record.runner_started_at.clone(),
        next_seq: record.next_seq,
        created_at: record.created_at.clone(),
        last_turn_at: record.last_turn_at.clone(),
        window_alive: win,
        runner_alive,
        presentation_degraded: runner_alive && !win,
        pending: pending_count_at(base, &record.name)?,
        transcript: transcript_path_at(base, &record.name)?
            .display()
            .to_string(),
        last_message_preview: last_message_preview_at(base, &record.name, 240)?,
        mode: record.mode.clone(),
        presentation_pane: record.presentation_pane.clone(),
        automation_paused: agent_dir_at(base, &record.name)
            .is_ok_and(|dir| dir.join("automation-paused").exists()),
    })
}

/// One or all worker statuses, optionally collecting confirmed dead workers first.
pub fn status_snapshot_at(
    base: &Path,
    proc_root: &Path,
    name: Option<&str>,
    run_gc: bool,
) -> Result<StatusResult, ForeignOwnershipError> {
    let notes = if run_gc {
        gc_at(base, proc_root)?
    } else {
        Vec::new()
    };
    let registry = super::registry::read_registry_at(base)?;
    let records: Vec<AgentRecord> = match name {
        Some(name) => {
            let name = super::registry::require_valid_name(name)?;
            let Some(record) = registry.get(name) else {
                return Err(ForeignOwnershipError {
                    code: "unknown_agent",
                    message: format!("unknown agent '{name}'"),
                });
            };
            vec![record.clone()]
        }
        None => registry.values().cloned().collect(),
    };
    let mut agents = Vec::new();
    for record in &records {
        agents.push(agent_status_at(base, proc_root, record)?);
    }
    Ok(StatusResult {
        agents,
        gc_notes: notes,
    })
}

/// Worker retirement outcome, including presentation cleanup and archive location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownResult {
    /// Agent name.
    pub name: String,
    /// Whether the presentation window/tab was killed.
    pub killed_window: bool,
    /// Archive destination (display string), when state was archived.
    pub archived_to: Option<String>,
    /// Kept state path when not archiving.
    pub state_path: Option<String>,
    /// Whether a registry row existed.
    pub was_registered: bool,
    /// Whether retirement was forced without backend probing.
    pub forced: bool,
    /// Presentation that force mode did not verify.
    pub unverified_presentation: Option<String>,
}

/// Remove a headless worker's tmux guard window, when it keeps one.
fn remove_legacy_tmux_guard(record: &AgentRecord) {
    if record.backend != "herdr" {
        return;
    }
    // The guard is a plain tmux window named after the worker in the
    // subagents session; closing it cannot touch the Herdr presentation.
    if tmux_window_exists(&record.name) {
        let target = format!("{}:{}", tmux_session(), record.name);
        if let Ok(exact) = exact_tmux_target(&target) {
            let _ = std::process::Command::new("tmux")
                .args(["kill-window", "-t", &exact])
                .output();
        }
    }
}

/// Retire an agent: stop its runner, close its presentation, archive state.
///
/// Force mode remains narrow: it can stop a local headless runner, but
/// never contacts or claims to close the presentation backend.
pub fn bring_down_agent_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
    grace: Duration,
    archive: bool,
    force: bool,
) -> Result<DownResult, ForeignOwnershipError> {
    let valid_name = super::registry::require_valid_name(name)?.to_string();
    let record = super::registry::read_registry_at(base)?
        .get(&valid_name)
        .cloned();
    let was_registered = record.is_some();
    if let Some(record) = &record {
        if record.mode == "headless" {
            let stop = stop_path_at(base, &valid_name)?;
            std::fs::write(&stop, format!("{}\n", now_iso()))
                .map_err(|error| io_error("write stop marker", &stop, &error))?;
            let deadline = Instant::now() + grace;
            while Instant::now() < deadline {
                let current = super::registry::read_registry_at(base)?
                    .get(&valid_name)
                    .cloned();
                match current {
                    None => break,
                    Some(current) if !runner_identity_alive_at(proc_root, &current)? => break,
                    _ => std::thread::sleep(Duration::from_millis(200)),
                }
            }
            if let Some(current) = super::registry::read_registry_at(base)?
                .get(&valid_name)
                .cloned()
            {
                terminate_runner_at(base, proc_root, &current, grace)?;
            }
            stop_recorded_staged_runners_at(base, proc_root, &valid_name)?;
            let (verdict, detail) = recorded_liveness_at(base, proc_root, &valid_name, false);
            if verdict == Liveness::Alive || (verdict == Liveness::Inconclusive && !force) {
                let verdict_name = match verdict {
                    Liveness::Alive => "alive",
                    Liveness::Inconclusive => "inconclusive",
                    Liveness::Dead => "dead",
                };
                return Err(ForeignOwnershipError {
                    code: "worker_processes_remain",
                    message: format!(
                        "refusing to retire '{valid_name}': a recorded process is {verdict_name} ({detail}); its state and registry row are unchanged"
                    ),
                });
            }
        }
    }
    let mut unverified_presentation: Option<String> = None;
    let mut killed_window = false;
    if force {
        if let Some(record) = &record {
            let presentation = if record.mode == "tui" {
                record
                    .presentation_pane
                    .clone()
                    .unwrap_or_else(|| record.name.clone())
            } else {
                record.tmux_target.clone()
            };
            unverified_presentation =
                Some(format!("{} presentation {presentation}", record.backend));
        }
    } else if let Some(record) = &record {
        killed_window = if record.mode == "tui" {
            herdr_tab_exists(&record.tmux_target)?
        } else {
            window_exists(proc_root, record)?
        };
        if killed_window {
            if record.mode == "tui" {
                // Closing the Herdr tab closes the presentation.
                kill_window(record);
            } else {
                kill_window(record);
            }
        }
    }
    if let Some(record) = &record {
        if record.backend == "herdr"
            && (record.mode == "headless"
                || agent_dir_at(base, &record.name)
                    .is_ok_and(|dir| dir.join("legacy-tmux-guard").exists()))
        {
            remove_legacy_tmux_guard(record);
        }
    }
    let preview = last_message_preview_at(base, &valid_name, 240)?;
    let (mut archived_to, mut state_path) = (None::<String>, None::<String>);
    if archive {
        archived_to = archive_state_at(base, &valid_name)?.map(|path| path.display().to_string());
    } else {
        let dir = agent_dir_at(base, &valid_name)?;
        if dir.exists() {
            state_path = Some(dir.display().to_string());
        }
    }
    with_registry_lock_at(base, |agents| {
        agents.remove(&valid_name);
        Ok(())
    })?;
    if was_registered || killed_window || archived_to.is_some() || state_path.is_some() {
        write_event_at(
            base,
            if force {
                "agent_down_forced"
            } else {
                "agent_down"
            },
            &valid_name,
            None,
            None,
            Some(&preview),
        )?;
    }
    Ok(DownResult {
        name: valid_name,
        killed_window,
        archived_to,
        state_path,
        was_registered,
        forced: force,
        unverified_presentation,
    })
}

/// Queued and quarantined message sequence numbers for one worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TuiInboxResult {
    /// Agent name.
    pub name: String,
    /// Pending sequence numbers in order.
    pub pending: Vec<i64>,
    /// Quarantined sequence numbers in order.
    pub quarantined: Vec<i64>,
    /// Failed-messages directory (display string).
    pub failed_dir: String,
}

fn message_seqs(dir: &Path) -> Result<Vec<i64>, ForeignOwnershipError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(io_error("list messages", dir, &error)),
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    paths
        .iter()
        .map(|path| Message::from_path(path).map(|message| message.seq))
        .collect()
}

fn shared_tui_client() -> Result<crate::client::HerdrClient, ForeignOwnershipError> {
    crate::client::HerdrClient::with_executable("direct", Path::new(&herdr_bin())).map_err(
        |error| ForeignOwnershipError {
            code: "tui_delivery_failed",
            message: error.to_string(),
        },
    )
}

fn shared_tui_target(record: &AgentRecord) -> crate::agent::Target {
    crate::agent::Target {
        pane_id: record.presentation_pane.clone(),
        session_agent: record.session_id.as_ref().map(|_| record.harness.clone()),
        session_value: record.session_id.clone(),
        expected_agent: Some(record.harness.clone()),
        expected_workspace: Some(herdr_workspace_label()),
        expected_cwd: Some(PathBuf::from(&record.cwd)),
    }
}

fn env_f64(key: &str, default: f64) -> f64 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(default)
}

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(default)
}

fn record_tui_delivery_failure(
    path: &Path,
    error: &ForeignOwnershipError,
) -> Result<i64, ForeignOwnershipError> {
    let bytes = std::fs::read(path).map_err(|e| io_error("read TUI message", path, &e))?;
    let mut raw: Value = serde_json::from_slice(&bytes).map_err(|e| ForeignOwnershipError {
        code: "tui_inbox_corrupt",
        message: format!("cannot parse TUI message {}: {e}", path.display()),
    })?;
    let Some(obj) = raw.as_object_mut() else {
        return Err(ForeignOwnershipError {
            code: "tui_inbox_corrupt",
            message: format!(
                "TUI inbox message {} has an invalid delivery-attempt count",
                path.display()
            ),
        });
    };
    let attempts = obj
        .get("tui_delivery_attempts")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if attempts < 0 {
        return Err(ForeignOwnershipError {
            code: "tui_inbox_corrupt",
            message: format!(
                "TUI inbox message {} has an invalid delivery-attempt count",
                path.display()
            ),
        });
    }
    let attempts = attempts + 1;
    obj.insert("tui_delivery_attempts".into(), attempts.into());
    obj.insert(
        "tui_delivery_error".into(),
        Value::String(error.message.clone()),
    );
    obj.insert("tui_delivery_failed_at".into(), Value::String(now_iso()));
    let tmp = path.with_extension("json.tmp");
    std::fs::write(
        &tmp,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&raw).unwrap_or_default()
        ),
    )
    .map_err(|e| io_error("record TUI delivery failure", &tmp, &e))?;
    std::fs::rename(&tmp, path).map_err(|e| io_error("publish TUI delivery failure", path, &e))?;
    Ok(attempts)
}

fn quarantine_tui_message(
    base: &Path,
    name: &str,
    path: &Path,
    error: &ForeignOwnershipError,
    attempts: Option<i64>,
) -> Result<i64, ForeignOwnershipError> {
    let recorded = match attempts {
        Some(attempts) => attempts,
        None => record_tui_delivery_failure(path, error)?,
    };
    let message = Message::from_path(path)?;
    let dest = failed_dir_at(base, name)?.join(
        path.file_name()
            .map(|file| file.to_string_lossy().into_owned())
            .unwrap_or_default(),
    );
    std::fs::rename(path, &dest).map_err(|e| io_error("quarantine TUI message", path, &e))?;
    let preview = format!(
        "attempts={recorded}; moved to {}; delivery error: {}",
        dest.display(),
        error
            .message
            .chars()
            .rev()
            .take(400)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<String>()
    );
    write_event_at(
        base,
        "tui_message_quarantined",
        name,
        Some(message.seq),
        None,
        Some(&preview),
    )?;
    Ok(message.seq)
}

/// Deliver queued prompts to a live TUI through the shared transport.
/// Returns quarantined sequence numbers.
pub fn deliver_tui_messages_at(
    base: &Path,
    record: &AgentRecord,
) -> Result<Vec<i64>, ForeignOwnershipError> {
    let mut quarantined: Vec<i64> = Vec::new();
    loop {
        let Some(pending) = next_pending_message_at(base, &record.name)? else {
            return Ok(quarantined);
        };
        let message = Message::from_path(&pending)?;
        if message.model.is_none() {
            break;
        }
        let error = ForeignOwnershipError {
            code: "tui_model_override_unsupported",
            message:
                "per-message --model is not supported for an interactive TUI; use /model in its tab"
                    .to_string(),
        };
        quarantined.push(quarantine_tui_message(
            base,
            &record.name,
            &pending,
            &error,
            None,
        )?);
    }
    let client = shared_tui_client()?;
    let options = crate::agent::DrainOptions {
        ready_timeout: Duration::try_from_secs_f64(
            env_f64("SUBAGENTS_TUI_DELIVERY_WAIT", 900.0).max(0.0),
        )
        .unwrap_or_default(),
        working_timeout: Duration::from_millis(env_u64(
            "SUBAGENTS_TUI_SUBMIT_WORKING_TIMEOUT_MS",
            5000,
        )),
        max_attempts: env_u64("SUBAGENTS_TUI_DELIVERY_MAX_ATTEMPTS", 2),
        ..crate::agent::DrainOptions::default()
    };
    let root = agent_dir_at(base, &record.name)?;
    let result = crate::agent::drain(&client, &shared_tui_target(record), &root, options).map_err(
        |error| ForeignOwnershipError {
            code: "tui_delivery_failed",
            message: error.to_string(),
        },
    )?;
    for identifier in &result.delivered {
        let seq: i64 = identifier.parse().unwrap_or(-1);
        with_registry_lock_at(base, |agents| {
            if let Some(current) = agents.get_mut(&record.name) {
                current.status = "busy".to_string();
                current.last_turn_at = Some(now_iso());
            }
            Ok(())
        })?;
        write_event_at(
            base,
            "tui_turn_submitted",
            &record.name,
            Some(seq),
            None,
            None,
        )?;
    }
    for identifier in &result.quarantined {
        let seq: i64 = identifier.parse().unwrap_or(-1);
        quarantined.push(seq);
        write_event_at(
            base,
            "tui_message_quarantined",
            &record.name,
            Some(seq),
            None,
            Some("shared delivery marked the prompt possibly submitted; inspect failed artifact"),
        )?;
    }
    if let Some(blocked) = &result.blocked {
        return Err(ForeignOwnershipError {
            code: "tui_not_idle",
            message: format!(
                "TUI agent '{}' delivery remains queued without consuming a retry: {blocked}",
                record.name
            ),
        });
    }
    Ok(quarantined)
}

fn clear_tui_composer(record: &AgentRecord) -> Result<(), ForeignOwnershipError> {
    // Herdr exposes no input-state API; never destroys a draft it cannot
    // prove is empty.
    Err(ForeignOwnershipError {
        code: "tui_composer_clear_unsupported",
        message: format!(
            "cannot safely clear TUI agent '{}'s visible composer; Herdr has no draft-state API. Ask the human to clear or submit their draft, then retry the inbox.",
            record.name
        ),
    })
}

/// Retry a TUI inbox after optionally (refusing to unsafely) clear its composer.
pub fn drain_tui_inbox_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
    clear_composer: bool,
) -> Result<TuiInboxResult, ForeignOwnershipError> {
    let record = require_live_agent_at(base, proc_root, name)?;
    if record.mode != "tui" {
        return Err(ForeignOwnershipError {
            code: "not_tui_agent",
            message: format!("agent '{name}' is not an interactive TUI"),
        });
    }
    if clear_composer {
        clear_tui_composer(&record)?;
    }
    deliver_tui_messages_at(base, &record)?;
    tui_inbox_snapshot_at(base, &record.name)
}

fn read_tui_recent_scrollback(pane_id: &str) -> Result<String, ForeignOwnershipError> {
    // `agent read` answers with the scrollback text itself, not a
    // JSON envelope (herdr 0.9.5 observed live); read it verbatim.
    herdr_stdout(
        &[
            "agent",
            "read",
            pane_id,
            "--source",
            "recent",
            "--lines",
            &tui_read_lines(),
            "--format",
            "text",
        ],
        herdr_api_timeout(),
    )
}

/// Inspect queued and quarantined message sequence numbers without delivery.
pub fn tui_inbox_snapshot_at(
    base: &Path,
    name: &str,
) -> Result<TuiInboxResult, ForeignOwnershipError> {
    let name = super::registry::require_valid_name(name)?;
    Ok(TuiInboxResult {
        name: name.to_string(),
        pending: message_seqs(&inbox_dir_at(base, name)?)?,
        quarantined: message_seqs(&failed_dir_at(base, name)?)?,
        failed_dir: failed_dir_at(base, name)?.display().to_string(),
    })
}

/// Whether tmux is installed and can report its version.
pub fn tmux_available() -> bool {
    std::process::Command::new("tmux")
        .arg("-V")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Probe the selected presentation backend for startup availability.
pub fn backend_available(backend: &str) -> bool {
    if backend == "tmux" {
        tmux_available()
    } else {
        super::registry::herdr_available()
    }
}

fn configured_codex_bypass_permissions() -> Result<bool, ForeignOwnershipError> {
    match std::env::var("SUBAGENTS_CODEX_BYPASS_PERMISSIONS").as_deref() {
        Err(_) | Ok("0") => Ok(false),
        Ok("1") => Ok(true),
        Ok(_) => Err(ForeignOwnershipError {
            code: "invalid_permission_policy",
            message: "SUBAGENTS_CODEX_BYPASS_PERMISSIONS must be exactly 0 (native permissions) or 1 (bypass approvals and sandbox)".to_string(),
        }),
    }
}

fn require_antigravity_preflight(cwd: &Path) -> Result<(), ForeignOwnershipError> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let settings_path = home.join(".gemini/antigravity-cli/settings.json");
    let instruction = format!(
        "Fix: edit {} so toolPermission is exactly \"always-proceed\" and trustedWorkspaces contains \"{}\". Do not use --dangerously-skip-permissions for agy subagent turns.",
        settings_path.display(),
        cwd.display()
    );
    let fail = |message: String| ForeignOwnershipError {
        code: "agy_preflight_failed",
        message,
    };
    if !settings_path.is_file() {
        return Err(fail(format!(
            "Antigravity settings file not found at {}. {instruction}",
            settings_path.display()
        )));
    }
    let raw: Value = std::fs::read(&settings_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or_else(|| {
            fail(format!(
                "Antigravity settings file is not valid JSON. {instruction}"
            ))
        })?;
    let Some(raw) = raw.as_object() else {
        return Err(fail(format!(
            "Antigravity settings file must contain a JSON object. {instruction}"
        )));
    };
    if raw.get("toolPermission").and_then(Value::as_str) != Some("always-proceed") {
        return Err(fail(format!(
            "Antigravity toolPermission is not \"always-proceed\". {instruction}"
        )));
    }
    let workspaces: Vec<String> = match raw.get("trustedWorkspaces").and_then(Value::as_array) {
        Some(items) if items.iter().all(Value::is_string) => items
            .iter()
            .map(|item| {
                let item = item.as_str().unwrap_or_default();
                let expanded = if let Some(rest) = item.strip_prefix("~/") {
                    home.join(rest)
                } else {
                    PathBuf::from(item)
                };
                expanded
                    .canonicalize()
                    .unwrap_or(expanded)
                    .to_string_lossy()
                    .into_owned()
            })
            .collect(),
        _ => {
            return Err(fail(format!(
                "Antigravity trustedWorkspaces must be a list of strings. {instruction}"
            )));
        }
    };
    if !workspaces.iter().any(|item| item == &cwd.to_string_lossy()) {
        return Err(fail(format!(
            "Antigravity cwd is not trusted. {instruction}"
        )));
    }
    Ok(())
}

/// Shell-quote one value the way POSIX shlex does.
pub fn shlex_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"@%_+=:,./-".contains(&byte))
    {
        return value.to_string();
    }
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn child_environment_prefix(base: &Path) -> String {
    let mut environment: Vec<(String, String)> = vec![
        (
            "HERDR_SUBAGENTS_HOME".to_string(),
            base.display().to_string(),
        ),
        (
            "HERDR_SUBAGENTS_PROJECT_DEFAULTS".to_string(),
            super::registry::project_defaults_path(base)
                .display()
                .to_string(),
        ),
        (
            "SUBAGENTS_CODEX_BYPASS_PERMISSIONS".to_string(),
            if configured_codex_bypass_permissions().unwrap_or(false) {
                "1".to_string()
            } else {
                "0".to_string()
            },
        ),
    ];
    if let Ok(policy) = std::env::var("HERDR_SUBAGENTS_POLICY") {
        if !policy.is_empty() {
            let resolved = PathBuf::from(&policy);
            let resolved = resolved.canonicalize().unwrap_or(resolved);
            environment.push((
                "HERDR_SUBAGENTS_POLICY".to_string(),
                resolved.display().to_string(),
            ));
        }
    }
    for key in [
        "CODEX_BIN",
        "AGY_BIN",
        "MUSE_BIN",
        "HERDR_BIN",
        "CODEX_HOME",
        "SUBAGENT_EFFORT",
        "SUBAGENTS_TMUX_SESSION",
        "SUBAGENTS_HERDR_WORKSPACE",
        "SUBAGENTS_TURN_TIMEOUT",
    ] {
        if let Ok(value) = std::env::var(key) {
            environment.push((key.to_string(), value));
        }
    }
    environment
        .iter()
        .map(|(key, value)| format!("{key}={}", shlex_quote(value)))
        .collect::<Vec<_>>()
        .join(" ")
}

fn self_executable() -> String {
    std::env::current_exe()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "herdr-subagents".to_string())
}

fn child_runner_command(base: &Path, name: &str) -> String {
    format!(
        "env {} {} __runner {}",
        child_environment_prefix(base),
        shlex_quote(&self_executable()),
        shlex_quote(name)
    )
}

/// Shell command for the keeper's status loop, carrying this runtime's
/// state and policy into the presentation-server child.
fn child_status_command(base: &Path) -> String {
    format!(
        "env {} {} status",
        child_environment_prefix(base),
        shlex_quote(&self_executable())
    )
}

/// Shell command used by every backend to host a runner visibly.
pub fn runner_wrapper_at(
    base: &Path,
    name: &str,
    stage_token: Option<&str>,
) -> Result<String, ForeignOwnershipError> {
    let mut inner = child_runner_command(base, name);
    if let Some(token) = stage_token {
        inner = format!("SUBAGENTS_MIGRATION_STAGE={} {inner}", shlex_quote(token));
    }
    let stderr = shlex_quote(&runner_stderr_path_at(base, name)?.display().to_string());
    Ok(format!(
        "{inner} 2>>{stderr}; ec=$?; echo '[subagents] runner exited rc='$ec >>{stderr}; echo; \
         echo '[subagents] runner for {name} exited rc='$ec' - presentation kept for \
         inspection; run agent_down.py {name} to reap'; exec sleep infinity"
    ))
}

fn tmux_run(args: &[&str], check: bool) -> Result<std::process::Output, ForeignOwnershipError> {
    let output = std::process::Command::new("tmux").args(args).output();
    match output {
        Ok(output) => {
            if check && !output.status.success() {
                return Err(ForeignOwnershipError {
                    code: "tmux_failed",
                    message: format!(
                        "tmux {} failed: {}",
                        args.join(" "),
                        String::from_utf8_lossy(&output.stderr).trim()
                    ),
                });
            }
            Ok(output)
        }
        Err(_error) if !check => Ok(std::process::Output {
            status: std::process::ExitStatus::from_raw(127 << 8),
            stdout: Vec::new(),
            stderr: b"tmux: not found".to_vec(),
        }),
        Err(error) => Err(ForeignOwnershipError {
            code: "tmux_failed",
            message: format!("cannot run tmux {}: {error}", args.join(" ")),
        }),
    }
}

fn launch_tmux_window(
    name: &str,
    cwd: &str,
    wrapper_cmd: &str,
    session: Option<&str>,
) -> Result<String, ForeignOwnershipError> {
    let session = session.map(str::to_owned).unwrap_or_else(tmux_session);
    let exists = tmux_run(&["has-session", "-t", &format!("={session}")], false)
        .is_ok_and(|output| output.status.success());
    if !exists {
        tmux_run(
            &[
                "new-session",
                "-d",
                "-s",
                &session,
                "-n",
                name,
                "-c",
                cwd,
                "bash",
                "-lc",
                wrapper_cmd,
            ],
            true,
        )?;
    } else {
        tmux_run(
            &[
                "new-window",
                "-t",
                &format!("={session}:"),
                "-n",
                name,
                "-c",
                cwd,
                "bash",
                "-lc",
                wrapper_cmd,
            ],
            true,
        )?;
    }
    Ok(format!("{session}:{name}"))
}

/// Run one bounded Herdr request and return successful stdout
/// verbatim, for the calls whose answer is plain text (pane/agent
/// reads) or only an exit status, not a JSON envelope.
fn herdr_stdout(args: &[&str], timeout: Duration) -> Result<String, ForeignOwnershipError> {
    let joined = args.join(" ");
    let argv: Vec<String> = std::iter::once(herdr_bin())
        .chain(args.iter().map(|arg| arg.to_string()))
        .collect();
    let output = run_bounded(&argv, timeout).ok_or_else(|| ForeignOwnershipError {
        code: "herdr_unavailable",
        message: format!(
            "Herdr probe {joined} failed within {}s",
            timeout.as_secs_f64()
        ),
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = if !stderr.trim().is_empty() {
            stderr.trim().to_string()
        } else if !stdout.trim().is_empty() {
            stdout.trim().to_string()
        } else {
            format!("exit {}", output.status.code().unwrap_or_default())
        };
        return Err(ForeignOwnershipError {
            code: "herdr_api_failed",
            message: format!("herdr {joined} failed: {detail}"),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Run a Herdr command that answers only by exit status. Pane run,
/// pane send-text, pane send-keys and tab close take this route in
/// the main client, and some print nothing on success, so exit 0 is
/// the whole answer and stdout is not validated. Errors keep
/// `herdr_stdout`'s shape, as in the other edition: stderr else
/// stdout else the exit code, and a timeout that names its bound.
fn herdr_action(args: &[&str]) -> Result<(), ForeignOwnershipError> {
    herdr_stdout(args, herdr_api_timeout()).map(|_| ())
}

fn herdr_orphan_window_exists(base: &Path, name: &str) -> Result<bool, ForeignOwnershipError> {
    let Some(workspace_id) = configured_herdr_workspace(base)? else {
        return Ok(false);
    };
    match herdr_call(&["tab", "list", "--workspace", &workspace_id], None) {
        Ok(listed) => {
            let tabs = listed
                .get("tabs")
                .and_then(Value::as_array)
                .ok_or_else(|| ForeignOwnershipError {
                    code: "herdr_api_invalid",
                    message: "herdr response lacks a tabs list".to_string(),
                })?;
            Ok(tabs
                .iter()
                .any(|tab| tab.get("label").and_then(Value::as_str) == Some(name)))
        }
        Err(error) if herdr_not_found(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

fn herdr_workspace_label() -> String {
    std::env::var("SUBAGENTS_HERDR_WORKSPACE").unwrap_or_else(|_| "subagents".to_string())
}

/// The configured Herdr workspace, from the canonical backend
/// config loader (#3044): a corrupt or non-object `backend.json`
/// refuses rather than reading as empty, and a non-string or empty
/// id reads as none.
fn configured_herdr_workspace(base: &Path) -> Result<Option<String>, ForeignOwnershipError> {
    Ok(load_backend_config_at(base)?
        .get("herdr_workspace_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned))
}

/// Remember a Herdr workspace beside the other backend keys. The
/// reload refuses a damaged config unchanged, and a write error is
/// reported, never swallowed.
fn remember_herdr_workspace(base: &Path, workspace_id: &str) -> Result<(), ForeignOwnershipError> {
    let mut config = load_backend_config_at(base)?;
    config.insert(
        "herdr_workspace_id".into(),
        Value::String(workspace_id.to_string()),
    );
    std::fs::create_dir_all(base).map_err(|error| io_error("create", base, &error))?;
    let path = super::registry::backend_config_path(base);
    write_durable_json(&path, &Value::Object(config))
        .map_err(|error| io_error("write backend config", &path, &error))
}

fn herdr_workspace_id(base: &Path, cwd: &str) -> Result<String, ForeignOwnershipError> {
    let label = herdr_workspace_label();
    if let Some(configured) = configured_herdr_workspace(base)? {
        match herdr_call(&["workspace", "get", &configured], None) {
            Ok(found)
                if found
                    .get("workspace")
                    .and_then(|w| w.get("label"))
                    .and_then(Value::as_str)
                    == Some(label.as_str()) =>
            {
                return Ok(configured);
            }
            Ok(_) => {}
            Err(error) if !herdr_not_found(&error) => return Err(error),
            Err(_) => {}
        }
    }
    let listed = herdr_call(&["workspace", "list"], None)?;
    let workspaces = listed
        .get("workspaces")
        .and_then(Value::as_array)
        .ok_or_else(|| ForeignOwnershipError {
            code: "herdr_api_invalid",
            message: "herdr response lacks a workspaces list".to_string(),
        })?;
    for workspace in workspaces {
        if workspace.get("label").and_then(Value::as_str) == Some(label.as_str()) {
            if let Some(id) = workspace.get("workspace_id").and_then(Value::as_str) {
                remember_herdr_workspace(base, id)?;
                return Ok(id.to_string());
            }
        }
    }
    let created = herdr_call(
        &[
            "workspace",
            "create",
            "--cwd",
            cwd,
            "--label",
            &label,
            "--no-focus",
        ],
        None,
    )?;
    let id = created
        .get("workspace")
        .and_then(|w| w.get("workspace_id"))
        .and_then(Value::as_str)
        .ok_or_else(|| ForeignOwnershipError {
            code: "herdr_api_invalid",
            message: "Herdr did not return its new workspace id".to_string(),
        })?
        .to_string();
    remember_herdr_workspace(base, &id)?;
    Ok(id)
}

/// Label of the keeper tab that keeps the subagents workspace
/// closeable: Herdr refuses to close the last tab in a workspace.
pub const KEEPER_LABEL: &str = "subagents-status";

/// Default keeper status-print interval in seconds.
pub const KEEPER_DEFAULT_INTERVAL_SECONDS: i64 = 300;

/// Find the id of the entry carrying `label` in a Herdr list
/// response; a non-string id reads as absent, as upstream.
fn find_labelled_id(listed: &Value, list_key: &str, label: &str, id_key: &str) -> Option<String> {
    listed
        .get(list_key)?
        .as_array()?
        .iter()
        .find(|entry| entry.get("label").and_then(Value::as_str) == Some(label))
        .and_then(|entry| entry.get(id_key))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// Resolve the subagents workspace WITHOUT creating one: if no
/// workspace exists there is nothing to keep alive.
fn keeper_workspace_id() -> Option<String> {
    let listed = herdr_call(&["workspace", "list"], None).ok()?;
    find_labelled_id(
        &listed,
        "workspaces",
        &herdr_workspace_label(),
        "workspace_id",
    )
}

fn keeper_tab_id(workspace_id: &str) -> Option<String> {
    let listed = herdr_call(&["tab", "list", "--workspace", workspace_id], None).ok()?;
    find_labelled_id(&listed, "tabs", KEEPER_LABEL, "tab_id")
}

fn keeper_agent_count_at(base: &Path) -> usize {
    super::registry::read_registry_at(base)
        .map(|agents| agents.len())
        .unwrap_or(0)
}

/// Outcome of a keeper operation: an exit code plus the lines the CLI
/// prints, so partial failures stay loud instead of aborting early.
pub struct KeeperOutcome {
    /// Process exit code for the keeper action.
    pub code: i32,
    /// Lines for the CLI to print, in order.
    pub lines: Vec<String>,
}

/// Create the keeper tab if the workspace exists and lacks one.
pub fn keeper_ensure_at(base: &Path, interval: i64) -> KeeperOutcome {
    let Some(workspace_id) = keeper_workspace_id() else {
        return KeeperOutcome {
            code: 0,
            lines: vec!["[keeper] no subagents workspace yet — nothing to keep alive".to_string()],
        };
    };
    if keeper_tab_id(&workspace_id).is_some() {
        return KeeperOutcome {
            code: 0,
            lines: vec!["[keeper] already present".to_string()],
        };
    }
    // `|| true` keeps the loop alive when the status call fails; a
    // keeper that dies on a transient error is worse than useless.
    let status_loop = format!(
        "while true; do {} || true; sleep {interval}; done",
        child_status_command(base)
    );
    let created = herdr_call(
        &[
            "tab",
            "create",
            "--workspace",
            &workspace_id,
            "--label",
            KEEPER_LABEL,
            "--no-focus",
        ],
        None,
    );
    let created = match created {
        Ok(created) => created,
        Err(error) => {
            return KeeperOutcome {
                code: 1,
                lines: vec![error.message],
            };
        }
    };
    let Some(tab_id) = keeper_tab_id(&workspace_id) else {
        return KeeperOutcome {
            code: 1,
            lines: vec![
                "[keeper] WARNING: created a tab but could not find it by label".to_string(),
            ],
        };
    };
    // Text goes to a PANE, not a tab. Prefer the pane id the create
    // call reported; fall back to the tab's first pane (`pane list`
    // filters by workspace, so select panes of the keeper tab).
    let mut pane_id = created.get("tab").and_then(|tab| {
        tab.get("active_pane_id")
            .or_else(|| tab.get("pane_id"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    if pane_id.is_none() {
        if let Ok(listed) = herdr_call(&["pane", "list", "--workspace", &workspace_id], None) {
            pane_id = listed
                .get("panes")
                .and_then(Value::as_array)
                .and_then(|panes| {
                    panes.iter().find_map(|pane| {
                        if pane.get("tab_id").and_then(Value::as_str) == Some(tab_id.as_str()) {
                            pane.get("pane_id")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                        } else {
                            None
                        }
                    })
                });
        }
    }
    let Some(pane_id) = pane_id else {
        return KeeperOutcome {
            code: 1,
            lines: vec![format!(
                "[keeper] WARNING: created {tab_id} but found no pane to drive"
            )],
        };
    };
    // The tab EXISTING is what makes the last-tab refusal
    // unreachable; the status loop is a convenience, so failing to
    // start it degrades the view, never the fix.
    match herdr_action(&["pane", "send-text", &pane_id, &format!("{status_loop}\n")]) {
        Ok(()) => KeeperOutcome {
            code: 0,
            lines: vec![format!(
                "[keeper] created {tab_id} pane={pane_id} (status every {interval}s)"
            )],
        },
        Err(error) => KeeperOutcome {
            code: 0,
            lines: vec![
                format!(
                    "[keeper] created {tab_id} pane={pane_id}, but could NOT start the status loop: {}",
                    error.message
                ),
                "[keeper] the keeper still protects tab-close; the loop is cosmetic".to_string(),
            ],
        },
    }
}

/// Remove the keeper once no agents remain (unless forced).
pub fn keeper_retire_at(base: &Path, force: bool) -> KeeperOutcome {
    let count = keeper_agent_count_at(base);
    if count > 0 && !force {
        return KeeperOutcome {
            code: 0,
            lines: vec![format!(
                "[keeper] {count} agent(s) still registered — keeping it"
            )],
        };
    }
    let Some(workspace_id) = keeper_workspace_id() else {
        return KeeperOutcome {
            code: 0,
            lines: Vec::new(),
        };
    };
    let Some(tab_id) = keeper_tab_id(&workspace_id) else {
        return KeeperOutcome {
            code: 0,
            lines: vec!["[keeper] none present".to_string()],
        };
    };
    match herdr_action(&["tab", "close", &tab_id]) {
        Ok(()) => KeeperOutcome {
            code: 0,
            lines: vec![format!("[keeper] closed {tab_id}")],
        },
        Err(error) => KeeperOutcome {
            code: 1,
            lines: vec![format!(
                "[keeper] WARNING: could not close {tab_id}: {}",
                error.message
            )],
        },
    }
}

/// One-line keeper status for the CLI.
pub fn keeper_status_line_at(base: &Path) -> String {
    let workspace_id = keeper_workspace_id();
    let tab_id = workspace_id.as_deref().and_then(keeper_tab_id);
    format!(
        "workspace={} keeper={} agents={}",
        workspace_id.as_deref().unwrap_or("-"),
        tab_id.as_deref().unwrap_or("-"),
        keeper_agent_count_at(base)
    )
}

fn herdr_tab_for_new_agent(
    workspace_id: &str,
    cwd: &str,
) -> Result<(String, String), ForeignOwnershipError> {
    let created = herdr_call(
        &[
            "tab",
            "create",
            "--workspace",
            workspace_id,
            "--cwd",
            cwd,
            "--label",
            "subagent",
            "--no-focus",
        ],
        None,
    )?;
    let tab = created.get("tab");
    let root = created.get("root_pane");
    let (Some(tab), Some(root)) = (
        tab.and_then(Value::as_object),
        root.and_then(Value::as_object),
    ) else {
        return Err(ForeignOwnershipError {
            code: "herdr_api_invalid",
            message: "Herdr did not return a tab and root pane".to_string(),
        });
    };
    let (Some(tab_id), Some(root_pane_id)) = (
        tab.get("tab_id").and_then(Value::as_str),
        root.get("pane_id").and_then(Value::as_str),
    ) else {
        return Err(ForeignOwnershipError {
            code: "herdr_api_invalid",
            message: "Herdr did not return a tab and root pane".to_string(),
        });
    };
    Ok((tab_id.to_string(), root_pane_id.to_string()))
}

fn launch_herdr_window(
    base: &Path,
    name: &str,
    cwd: &str,
    wrapper_cmd: &str,
) -> Result<String, ForeignOwnershipError> {
    let workspace_id = herdr_workspace_id(base, cwd)?;
    let (tab_id, root_pane_id) = herdr_tab_for_new_agent(&workspace_id, cwd)?;
    let (tab_id, root_pane_id) = (tab_id.as_str(), root_pane_id.as_str());
    let launched = herdr_action(&[
        "pane",
        "run",
        root_pane_id,
        &format!("/bin/bash -lc {}", shlex_quote(wrapper_cmd)),
    ])
    .and_then(|()| herdr_call(&["tab", "rename", tab_id, name], None).map(|_| ()));
    if let Err(error) = launched {
        if herdr_call(&["tab", "get", tab_id], None).is_ok() {
            if let Err(cleanup) = herdr_action(&["tab", "close", tab_id]) {
                return Err(ForeignOwnershipError {
                    code: "herdr_cleanup_failed",
                    message: format!(
                        "failed to launch Herdr tab {tab_id} ({}); cleanup also failed: {}",
                        error.message, cleanup.message
                    ),
                });
            }
        }
        return Err(error);
    }
    Ok(tab_id.to_string())
}

fn codex_sessions_root() -> PathBuf {
    let home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join(".codex"))
                .unwrap_or_else(|| PathBuf::from(".codex"))
        });
    home.join("sessions")
}

fn find_session_files(dir: &Path, suffix: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            find_session_files(&path, suffix, out);
        } else if path.to_string_lossy().ends_with(suffix) {
            out.push(path);
        }
    }
}

/// The model a persisted Codex session last recorded, when it recorded one.
pub fn session_recorded_model(session_id: &str) -> Option<String> {
    let mut paths = Vec::new();
    find_session_files(
        &codex_sessions_root(),
        &format!("-{session_id}.jsonl"),
        &mut paths,
    );
    paths.sort();
    let path = paths.first()?;
    let text = std::fs::read_to_string(path).ok()?;
    let mut model: Option<String> = None;
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value.get("type").and_then(Value::as_str) != Some("turn_context") {
            continue;
        }
        if let Some(found) = value
            .get("payload")
            .and_then(|payload| payload.get("model"))
            .and_then(Value::as_str)
            .filter(|found| !found.is_empty())
        {
            model = Some(found.to_string());
        }
    }
    model
}

/// The exact visible Codex command shown in a TUI pane.
pub fn codex_tui_argv(
    model: Option<&str>,
    session_id: Option<&str>,
    bypass_permissions: Option<bool>,
) -> Result<Vec<String>, ForeignOwnershipError> {
    let mut argv = vec![super::runner::codex_bin()];
    if let Some(session_id) = session_id {
        argv.push("resume".to_string());
        argv.push(session_id.to_string());
    }
    let launch_model = match session_id {
        Some(session_id) => session_recorded_model(session_id),
        None => model.map(str::to_owned),
    };
    argv.push("--no-alt-screen".to_string());
    let bypass = bypass_permissions.map_or_else(configured_codex_bypass_permissions, Ok)?;
    if bypass {
        argv.push("--dangerously-bypass-approvals-and-sandbox".to_string());
    }
    if let Some(model) = launch_model {
        argv.push("-m".to_string());
        argv.push(model);
    }
    Ok(argv)
}

/// Launch one visible Codex TUI in its own Herdr tab and prove its pane.
pub fn launch_herdr_tui_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
    cwd: &str,
    model: Option<&str>,
    session_id: Option<&str>,
    bypass_permissions: Option<bool>,
) -> Result<(String, String, TuiProbe), ForeignOwnershipError> {
    let workspace_id = herdr_workspace_id(base, cwd)?;
    let (tab_id, root_pane_id) = herdr_tab_for_new_agent(&workspace_id, cwd)?;
    let attempt = (|| -> Result<(String, String, TuiProbe), ForeignOwnershipError> {
        let argv = codex_tui_argv(model, session_id, bypass_permissions)?;
        let command = argv
            .iter()
            .map(|item| shlex_quote(item))
            .collect::<Vec<_>>()
            .join(" ");
        herdr_action(&["pane", "run", &root_pane_id, &command])?;
        herdr_call(&["tab", "rename", &tab_id, name], None)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut probe = herdr_tui_probe_at(proc_root, &root_pane_id);
        while !probe.codex_alive && Instant::now() < deadline {
            // agent_not_found is the normal transient state until
            // Herdr classifies the just-launched pane (measured
            // ~0.5 s); only it (or no error) may retry to the
            // deadline. Any other probe error is terminal.
            let retryable = probe.error.as_deref().is_none_or(|error| {
                let error = error.to_lowercase();
                error.contains("agent_not_found") || error.contains("not found")
            });
            if !retryable {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
            probe = herdr_tui_probe_at(proc_root, &root_pane_id);
        }
        if !probe.codex_alive {
            let detail = probe
                .error
                .clone()
                .unwrap_or_else(|| "Codex was not the foreground TUI process".to_string());
            return Err(ForeignOwnershipError {
                code: "tui_launch_unconfirmed",
                message: format!("Herdr TUI pane {root_pane_id} was not live: {detail}"),
            });
        }
        Ok((tab_id.clone(), root_pane_id.clone(), probe))
    })();
    match attempt {
        Ok(result) => Ok(result),
        Err(error) => {
            if herdr_call(&["tab", "get", &tab_id], None).is_ok() {
                if let Err(cleanup) = herdr_action(&["tab", "close", &tab_id]) {
                    return Err(ForeignOwnershipError {
                        code: "herdr_cleanup_failed",
                        message: format!(
                            "failed to launch Herdr TUI tab {tab_id} ({}); cleanup also failed: {}",
                            error.message, cleanup.message
                        ),
                    });
                }
            }
            Err(error)
        }
    }
}

fn pid_is_descendant(proc_root: &Path, pid: i64, ancestor: i64) -> bool {
    let mut cur = pid;
    let mut seen = HashSet::new();
    while cur > 1 && !seen.contains(&cur) {
        if cur == ancestor {
            return true;
        }
        seen.insert(cur);
        let Ok(bytes) = std::fs::read(proc_root.join(cur.to_string()).join("stat")) else {
            return false;
        };
        let Some(parsed) = super::procstat::parse_process_stat(&bytes) else {
            return false;
        };
        if parsed.pid != cur {
            return false;
        }
        cur = parsed.ppid;
    }
    false
}

/// Locate the tmux pane containing the recorded live runner process.
pub fn find_runner_pane_at(proc_root: &Path, record: &AgentRecord) -> Option<String> {
    let runner_pid = record.runner_pid?;
    let output = tmux_run(
        &["list-panes", "-a", "-F", "#{pane_id}\t#{pane_pid}"],
        false,
    )
    .ok()?;
    if !output.status.success() {
        return None;
    }
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut parts = line.split('\t');
        let (Some(pane_id), Some(raw_pid)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Ok(pane_pid) = raw_pid.parse::<i64>() else {
            continue;
        };
        if pid_is_descendant(proc_root, runner_pid, pane_pid) {
            return Some(pane_id.to_string());
        }
    }
    None
}

/// Recover a displaced tmux runner pane into its own named window.
pub fn break_runner_pane_to_window_at(
    proc_root: &Path,
    record: &AgentRecord,
) -> Result<Option<String>, ForeignOwnershipError> {
    let Some(pane_id) = find_runner_pane_at(proc_root, record) else {
        return Ok(None);
    };
    let session = record.tmux_target.split(':').next().unwrap_or_default();
    exact_tmux_target(&record.tmux_target)?;
    let output = tmux_run(
        &[
            "break-pane",
            "-d",
            "-s",
            &pane_id,
            "-t",
            &format!("={session}:"),
            "-n",
            &record.name,
        ],
        false,
    )?;
    if !output.status.success() {
        return Err(ForeignOwnershipError {
            code: "presentation_recreate_failed",
            message: format!(
                "failed to break pane {pane_id} into window '{}': {}",
                record.name,
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        });
    }
    Ok(Some(pane_id))
}

/// A recreated presentation: how it was restored and where it lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecreateWindowResult {
    /// Agent name.
    pub name: String,
    /// Repair mode: `already_present`, `break_pane` or `transcript_view`.
    pub mode: String,
    /// Presentation backend.
    pub backend: String,
    /// Recorded presentation target (display id).
    pub tmux_target: String,
    /// The broken-out tmux pane; only `break_pane` answers one.
    pub pane_id: Option<String>,
    /// The final presentation proof.
    pub window_alive: bool,
}

/// Restore a worker presentation while retaining the conversation
/// and queued prompts (#3044), in the other edition's order.
///
/// A TUI and a dead or reused runner refuse before any backend
/// call, a proved presentation answers `already_present` with no
/// pane, launch, save or event, and a displaced tmux runner pane
/// is broken into its own window before a transcript view is
/// launched. Only transcript launch errors, an invalid recorded
/// tmux target included, wrap as `presentation_recreate_failed`;
/// break-pane errors stay outside that wrap. A transcript view
/// changes only the current row's target under the registry lock,
/// the locked `presentation_restored` event follows, and the final
/// window is probed again.
pub fn recreate_window_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
) -> Result<RecreateWindowResult, ForeignOwnershipError> {
    let valid_name = super::registry::require_valid_name(name)?.to_string();
    let Some(mut record) = super::registry::read_registry_at(base)?
        .get(&valid_name)
        .cloned()
    else {
        return Err(ForeignOwnershipError {
            code: "unknown_agent",
            message: format!("unknown agent '{valid_name}'"),
        });
    };
    if record.mode == "tui" {
        return Err(ForeignOwnershipError {
            code: "tui_recreate_unsupported",
            message: "recreating an interactive TUI would lose its visible conversation; inspect or restore its Herdr tab manually".to_string(),
        });
    }
    let runner_pid = record
        .runner_pid
        .map(|pid| pid.to_string())
        .unwrap_or_else(|| "None".to_string());
    if !runner_identity_alive_at(proc_root, &record)? {
        return Err(ForeignOwnershipError {
            code: "dead_runner",
            message: format!(
                "agent '{valid_name}' runner pid {runner_pid} is not alive or was reused"
            ),
        });
    }
    if window_exists(proc_root, &record)? {
        return Ok(RecreateWindowResult {
            name: valid_name,
            mode: "already_present".to_string(),
            backend: record.backend,
            tmux_target: record.tmux_target,
            pane_id: None,
            window_alive: true,
        });
    }
    let pane_id = if record.backend == "tmux" {
        break_runner_pane_to_window_at(proc_root, &record)?
    } else {
        None
    };
    let mode = if pane_id.is_some() {
        "break_pane"
    } else {
        "transcript_view"
    };
    if pane_id.is_none() {
        let transcript = shlex_quote(&transcript_path_at(base, &valid_name)?.display().to_string());
        let cmd = format!(
            "echo '[subagents] presentation view for live runner pid {runner_pid}'; echo '[subagents] input still goes through inbox/MCP, not this pane'; touch {transcript}; tail -n +1 -F {transcript}"
        );
        let target = (|| -> Result<String, ForeignOwnershipError> {
            if record.backend == "tmux" {
                exact_tmux_target(&record.tmux_target)?;
                let session = record.tmux_target.split(':').next().unwrap_or_default();
                launch_tmux_window(&valid_name, &record.cwd, &cmd, Some(session))
            } else {
                launch_window_at(base, &record.backend, &valid_name, &record.cwd, &cmd)
            }
        })()
        .map_err(|error| ForeignOwnershipError {
            code: "presentation_recreate_failed",
            message: format!(
                "failed to create transcript-view window for '{valid_name}': {}",
                error.message
            ),
        })?;
        record = with_registry_lock_at(base, |agents| {
            let Some(current) = agents.get_mut(&valid_name) else {
                return Err(ForeignOwnershipError {
                    code: "unknown_agent",
                    message: format!("unknown agent '{valid_name}'"),
                });
            };
            current.tmux_target = target;
            Ok(current.clone())
        })?;
    }
    let preview = last_message_preview_at(base, &valid_name, 240)?;
    write_event_at(
        base,
        "presentation_restored",
        &valid_name,
        None,
        None,
        Some(&preview),
    )?;
    let window_alive = window_exists(proc_root, &record)?;
    Ok(RecreateWindowResult {
        name: valid_name,
        mode: mode.to_string(),
        backend: record.backend.clone(),
        tmux_target: record.tmux_target.clone(),
        pane_id,
        window_alive,
    })
}

/// What a turn-runner permission-bypass repair changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepairBypassResult {
    /// Worker name.
    pub name: String,
    /// Whether anything was written.
    pub repaired: bool,
    /// Recorded harness arguments before the repair.
    pub previous: Vec<String>,
    /// Recorded harness arguments now.
    pub arguments: Vec<String>,
}

/// The plain Muse bypass a creation surface with no argv of its own
/// records explicitly (MCP in both editions, and Python's `up` and
/// auto-creating `turn`). It isn't a runner default: the row carries it,
/// status can show it, and an operator who wants `--yolo` uses a surface
/// that takes harness arguments.
pub fn plain_muse_harness_args(harness: &str) -> Vec<String> {
    if harness == "muse" {
        vec!["--approval-mode=never".to_string()]
    } else {
        Vec::new()
    }
}

/// Repair one headless Muse turn-runner row onto an effective bypass
/// (#3176 headless-muse-bypass), under the runtime's own registry lock. A
/// bypass the operator chose stays as chosen, and a second repair writes
/// nothing. Codex and agy refuse by name, because their runners own the
/// permission story and their rows carry no harness arguments.
pub fn repair_permission_bypass_at(
    base: &Path,
    name: &str,
) -> Result<RepairBypassResult, ForeignOwnershipError> {
    let valid_name = super::registry::require_valid_name(name)?.to_string();
    with_registry_lock_at(base, |agents| {
        let Some(record) = agents.get_mut(&valid_name) else {
            return Err(ForeignOwnershipError {
                code: "unknown_agent",
                message: format!("unknown agent '{valid_name}'"),
            });
        };
        if record.harness != "muse" || record.mode != "headless" {
            return Err(ForeignOwnershipError {
                code: "unsupported_harness",
                message: format!(
                    "repair-permission-bypass applies to headless Muse turn-runner workers; '{valid_name}' is {} in {} mode, and its runner owns the permission story",
                    record.harness, record.mode
                ),
            });
        }
        let previous = record.harness_args.clone();
        if crate::profiles::permission_bypass_flag("muse", &previous).is_none() {
            return Ok(RepairBypassResult {
                name: valid_name.clone(),
                repaired: false,
                previous: previous.clone(),
                arguments: previous,
            });
        }
        let arguments = crate::profiles::repaired_permission_bypass("muse", &previous)
            .expect("Muse has a repair form");
        record.harness_args = arguments.clone();
        Ok(RepairBypassResult {
            name: valid_name.clone(),
            repaired: true,
            previous,
            arguments,
        })
    })
}

/// New worker status, the optional first-turn sequence, and cleanup notes.
#[derive(Clone, Debug, PartialEq)]
pub struct UpResult {
    /// The new worker's status snapshot.
    pub agent: AgentStatus,
    /// First queued turn sequence, when a brief was given.
    pub queued_turn: Option<i64>,
    /// Garbage-collection notes from the pre-launch pass.
    pub gc_notes: Vec<String>,
}

/// Validate policy and launch a named headless worker, optionally enqueueing its first task.
#[allow(clippy::too_many_arguments)]
pub fn bring_up_agent_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
    cwd: &str,
    brief: Option<&str>,
    model: Option<&str>,
    harness: &str,
    backend: Option<&str>,
    mode: Option<&str>,
    harness_args: &[String],
) -> Result<UpResult, ForeignOwnershipError> {
    let harness = super::registry::require_supported_harness(harness)?;
    if harness_args
        .iter()
        .any(|item| item.is_empty() || item.contains('\0'))
    {
        return Err(ForeignOwnershipError {
            code: "invalid_harness_arguments",
            message: "harness arguments must be nonempty NUL-free strings".to_string(),
        });
    }
    if harness != "muse" && !harness_args.is_empty() {
        return Err(ForeignOwnershipError {
            code: "unsupported_harness_arguments",
            message: "headless harness arguments currently apply only to Muse".to_string(),
        });
    }
    // No headless Muse lane starts into on-request by omission, whatever
    // mechanism starts it (#3176 headless-muse-bypass). Surfaces with no argv
    // of their own record the plain bypass explicitly before they get
    // here, so this check never synthesizes one in runner argv alone.
    if harness == "muse" {
        if let Some(flag) = crate::profiles::permission_bypass_flag("muse", harness_args) {
            return Err(ForeignOwnershipError {
                code: "permission_bypass_required",
                message: format!(
                    "headless Muse worker {name:?} has no effective permission-bypass flag: pass {flag} in its harness arguments (every agent runs on bypass permissions; without it Muse asks before tool calls and nobody answers)"
                ),
            });
        }
    }
    // Consumer policy modules remain a dynamic-language hook this edition
    // refuses rather than silently skipping a launch check.
    if std::env::var("HERDR_SUBAGENTS_POLICY").is_ok_and(|value| !value.is_empty()) {
        return Err(ForeignOwnershipError {
            code: "policy_invalid",
            message: "cannot load subagent policy: dynamic policy modules are not supported by this edition".to_string(),
        });
    }
    let bypass_permissions = configured_codex_bypass_permissions()?;
    let backend = super::registry::selected_backend_at(base, backend)?;
    let (mode, warning) = super::registry::selected_mode_at(base, harness, mode, Some(&backend))?;
    if let Some(warning) = warning {
        eprintln!("{warning}");
    }
    if mode == "tui" && backend != "herdr" {
        return Err(ForeignOwnershipError {
            code: "tui_requires_herdr",
            message: "--mode tui requires the herdr backend".to_string(),
        });
    }
    if mode == "tui" && harness != "codex" {
        return Err(ForeignOwnershipError {
            code: "tui_harness_unsupported",
            message: "TUI mode currently supports Codex only until other interactive harnesses prove reliable coexistence".to_string(),
        });
    }
    if !backend_available(&backend) {
        return Err(ForeignOwnershipError {
            code: if backend == "tmux" {
                "tmux_missing"
            } else {
                "herdr_missing"
            },
            message: format!(
                "{backend} is selected but is not available; check its binary and running server"
            ),
        });
    }
    let valid_name = super::registry::require_valid_name(name)?.to_string();
    let root = {
        let path = PathBuf::from(cwd);
        let expanded = if let Some(rest) = cwd.strip_prefix("~/") {
            std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join(rest))
                .unwrap_or(path)
        } else {
            path
        };
        expanded.canonicalize().unwrap_or(expanded)
    };
    if !root.is_dir() {
        return Err(ForeignOwnershipError {
            code: "bad_cwd",
            message: format!("cwd is not a directory: {}", root.display()),
        });
    }
    if harness == "agy" {
        require_antigravity_preflight(&root)?;
    }
    let notes = gc_at(base, proc_root)?;
    with_registry_lock_at(base, |agents| {
        if agents.contains_key(&valid_name) {
            return Err(ForeignOwnershipError {
                code: "agent_exists",
                message: format!("agent '{valid_name}' already active; subagent_down it first"),
            });
        }
        let orphan = if backend == "tmux" {
            tmux_window_exists(&valid_name)
        } else {
            herdr_orphan_window_exists(base, &valid_name)?
        };
        if orphan {
            return Err(ForeignOwnershipError {
                code: "orphan_window",
                message: format!(
                    "{backend} presentation for '{valid_name}' already exists with no registry row"
                ),
            });
        }
        agents.insert(
            valid_name.clone(),
            AgentRecord {
                name: valid_name.clone(),
                harness: harness.to_string(),
                backend: backend.clone(),
                tmux_target: format!("{}:{}", tmux_session(), valid_name),
                cwd: root.to_string_lossy().into_owned(),
                model: model.map(str::to_owned),
                session_id: if harness == "muse" {
                    Some(new_uuid4())
                } else {
                    None
                },
                status: "starting".to_string(),
                runner_pid: None,
                runner_started_at: None,
                next_seq: 0,
                created_at: now_iso(),
                last_turn_at: None,
                mode: mode.clone(),
                codex_bypass_permissions: bypass_permissions,
                harness_args: harness_args.to_vec(),
                ..AgentRecord::default()
            },
        );
        Ok(())
    })?;
    ensure_agent_dirs_at(base, &valid_name)?;
    let launched = (|| -> Result<(String, Option<(String, TuiProbe)>), ForeignOwnershipError> {
        if mode == "tui" {
            let record = super::registry::read_registry_at(base)?
                .get(&valid_name)
                .cloned()
                .ok_or_else(|| ForeignOwnershipError {
                    code: "unknown_agent",
                    message: format!("agent '{valid_name}' is not registered"),
                })?;
            let (tab, pane, probe) = launch_herdr_tui_at(
                base,
                proc_root,
                &valid_name,
                &root.to_string_lossy(),
                model,
                record.session_id.as_deref(),
                Some(bypass_permissions),
            )?;
            return Ok((tab, Some((pane, probe))));
        }
        let wrapper = runner_wrapper_at(base, &valid_name, None)?;
        let target = if backend == "tmux" {
            launch_tmux_window(&valid_name, &root.to_string_lossy(), &wrapper, None)?
        } else {
            launch_herdr_window(base, &valid_name, &root.to_string_lossy(), &wrapper)?
        };
        Ok((target, None))
    })();
    let (target, tui_launch) = match launched {
        Ok(pair) => pair,
        Err(error) => {
            let _ = with_registry_lock_at(base, |agents| {
                agents.remove(&valid_name);
                Ok(())
            });
            return Err(ForeignOwnershipError {
                code: if backend == "tmux" {
                    "tmux_launch_failed"
                } else {
                    "herdr_launch_failed"
                },
                message: format!(
                    "failed to launch {backend} presentation for '{valid_name}': {}",
                    error.message
                ),
            });
        }
    };
    with_registry_lock_at(base, |agents| {
        if let Some(record) = agents.get_mut(&valid_name) {
            record.tmux_target = target.clone();
            if let Some((pane, probe)) = &tui_launch {
                record.presentation_pane = Some(pane.clone());
                record.runner_pid = probe.pid;
                record.runner_started_at = match probe.pid {
                    Some(pid) => pid_start_time_at(proc_root, pid).unwrap_or(None),
                    None => None,
                };
                record.runner_boot_id = Some(super::ownership::current_boot_id_at(proc_root)?);
                record.status = if probe.status == "working" {
                    "busy".to_string()
                } else {
                    "idle".to_string()
                };
            }
        }
        Ok(())
    })?;
    let mut queued_turn: Option<i64> = None;
    if mode != "tui" {
        if let Some(brief) = brief {
            queued_turn = Some(enqueue_message_at(base, &valid_name, brief, None)?);
        }
    }
    write_event_at(
        base,
        "agent_up",
        &valid_name,
        None,
        None,
        Some(&last_message_preview_at(base, &valid_name, 240)?),
    )?;
    let record = super::registry::read_registry_at(base)?
        .get(&valid_name)
        .cloned()
        .ok_or_else(|| ForeignOwnershipError {
            code: "unknown_agent",
            message: format!("unknown agent '{valid_name}'"),
        })?;
    Ok(UpResult {
        agent: agent_status_at(base, proc_root, &record)?,
        queued_turn,
        gc_notes: notes,
    })
}

/// The outcome of moving one worker between backends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationResult {
    /// Agent name.
    pub name: String,
    /// Source backend.
    pub from_backend: String,
    /// Destination backend.
    pub to_backend: String,
    /// Source mode.
    pub from_mode: String,
    /// Destination mode.
    pub to_mode: String,
    /// Recorded presentation target after migration.
    pub tmux_target: String,
    /// Preserved harness session id.
    pub session_id: Option<String>,
    /// Transcript location (display string).
    pub transcript: String,
}

fn random_token_hex() -> String {
    let mut bytes = [0_u8; 16];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut bytes))
        .is_err()
    {
        let ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = ((ns >> ((index % 8) * 8)) & 0xff) as u8;
        }
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn launch_window_at(
    base: &Path,
    backend: &str,
    name: &str,
    cwd: &str,
    wrapper_cmd: &str,
) -> Result<String, ForeignOwnershipError> {
    if backend == "tmux" {
        launch_tmux_window(name, cwd, wrapper_cmd, None)
    } else {
        launch_herdr_window(base, name, cwd, wrapper_cmd)
    }
}

fn rollback_step(
    errors: &mut Vec<String>,
    label: &str,
    step: Result<(), ForeignOwnershipError>,
) -> bool {
    match step {
        Ok(()) => true,
        Err(error) => {
            errors.push(format!("{label} failed: {}", error.message));
            false
        }
    }
}

fn runner_state_at(proc_root: &Path, record: &AgentRecord) -> String {
    match runner_identity_alive_at(proc_root, record) {
        Ok(true) => "alive".to_string(),
        Ok(false) => "not alive".to_string(),
        Err(error) => format!("of unknown state ({})", error.message),
    }
}

fn stop_staged_runner_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
    identity: &ProcessIdentity,
) -> Result<bool, ForeignOwnershipError> {
    let _lock = harness_lock_at(base, name)?;
    let mut stopped = false;
    if let Some(record) = read_active_harness_at(base, name)? {
        if !record.legacy()
            && (record.runner.pid, &record.runner.started_at)
                == (identity.pid, &identity.started_at)
        {
            let report = super::ownership::kill_harness_tree_at(
                proc_root, &record, None, false, false, None,
            )?;
            if !report.complete() {
                return Err(ForeignOwnershipError {
                    code: "harness_cleanup_incomplete",
                    message: format!(
                        "staged runner pid {}'s harness: {}",
                        identity.pid,
                        report.describe()
                    ),
                });
            }
            super::registry::remove_active_harness_at(base, name, &record)?;
            stopped = report.killed > 0;
        }
    }
    Ok(
        terminate_runner_identity_at(proc_root, identity, Duration::from_millis(0), Some(name))?
            || stopped,
    )
}

fn restore_migration_record_at(
    base: &Path,
    name: &str,
    old: &AgentRecord,
    destination: Option<&ProcessIdentity>,
    backend: &str,
    target: Option<&str>,
) -> Result<bool, ForeignOwnershipError> {
    with_registry_lock_at(base, |agents| {
        let Some(current) = agents.get_mut(name) else {
            return Err(ForeignOwnershipError {
                code: "migration_source_changed",
                message: "worker disappeared during migration rollback".to_string(),
            });
        };
        let actual = (
            current.backend.clone(),
            current.tmux_target.clone(),
            current.runner_pid,
            current.runner_started_at.clone(),
        );
        let source = (
            old.backend.clone(),
            old.tmux_target.clone(),
            old.runner_pid,
            old.runner_started_at.clone(),
        );
        if actual == source {
            return Ok(false);
        }
        let expected = destination.map(|dest| {
            (
                backend.to_string(),
                target.unwrap_or_default().to_string(),
                Some(dest.pid),
                dest.started_at.clone(),
            )
        });
        if Some(actual) != expected {
            return Err(ForeignOwnershipError {
                code: "migration_source_changed",
                message: "registry identity changed during migration rollback".to_string(),
            });
        }
        current.backend.clone_from(&old.backend);
        current.tmux_target.clone_from(&old.tmux_target);
        current.runner_pid = old.runner_pid;
        current.runner_started_at.clone_from(&old.runner_started_at);
        current.runner_boot_id.clone_from(&old.runner_boot_id);
        Ok(true)
    })
}

fn restore_headless_runner_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
    old: &AgentRecord,
) -> Result<ProcessIdentity, ForeignOwnershipError> {
    if window_exists(proc_root, old)? {
        kill_window(old);
    }
    let wrapper = runner_wrapper_at(base, name, None)?;
    let target = launch_window_at(base, &old.backend, name, &old.cwd, &wrapper)?;
    let previous = ProcessIdentity::new(
        old.runner_pid.unwrap_or(-1),
        old.runner_started_at.clone(),
        old.runner_boot_id.clone(),
    );
    wait_for_restarted_runner_at(base, proc_root, name, &previous)?.ok_or_else(|| {
        ForeignOwnershipError {
            code: "migration_source_restore_unconfirmed",
            message: format!(
                "{} presentation {target} was created but its replacement runner did not publish a live identity within {}s",
                old.backend,
                migration_ready_timeout().as_secs()
            ),
        }
    })
}

fn wait_for_restarted_runner_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
    previous: &ProcessIdentity,
) -> Result<Option<ProcessIdentity>, ForeignOwnershipError> {
    let replaced = |base: &Path| -> Result<Option<ProcessIdentity>, ForeignOwnershipError> {
        let Some(record) = super::registry::read_registry_at(base)?.get(name).cloned() else {
            return Ok(None);
        };
        let Some(identity) = record.runner_identity() else {
            return Ok(None);
        };
        if (identity.pid, &identity.started_at) == (previous.pid, &previous.started_at) {
            return Ok(None);
        }
        Ok(runner_identity_alive_at(proc_root, &record)?.then_some(identity))
    };
    let deadline = Instant::now() + migration_ready_timeout();
    loop {
        if let Some(identity) = replaced(base)? {
            return Ok(Some(identity));
        }
        if Instant::now() >= deadline {
            return replaced(base);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn restore_legacy_tmux_runner_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
    old: &AgentRecord,
) -> Result<ProcessIdentity, ForeignOwnershipError> {
    if old.backend != "tmux" {
        return Err(ForeignOwnershipError {
            code: "legacy_restore_unsupported",
            message: format!(
                "legacy rollback only supports tmux sources, not {}",
                old.backend
            ),
        });
    }
    if window_exists(proc_root, old)? {
        kill_window(old);
    }
    let wrapper = runner_wrapper_at(base, name, None)?;
    let target = launch_tmux_window(name, &old.cwd, &wrapper, None)?;
    let previous = ProcessIdentity::new(
        old.runner_pid.unwrap_or(-1),
        old.runner_started_at.clone(),
        old.runner_boot_id.clone(),
    );
    wait_for_restarted_runner_at(base, proc_root, name, &previous)?.ok_or_else(|| {
        ForeignOwnershipError {
            code: "legacy_restore_unconfirmed",
            message: format!(
                "tmux presentation {target} was created but its replacement runner did not publish a live identity within {}s",
                migration_ready_timeout().as_secs_f64()
            ),
        }
    })
}

/// Create the tmux guard window that reserves a migrating worker name.
pub fn create_legacy_tmux_guard_at(
    base: &Path,
    name: &str,
    cwd: &str,
    target: Option<&str>,
) -> Result<(), ForeignOwnershipError> {
    let target = target
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{}:{name}", tmux_session()));
    exact_tmux_target(&target)?;
    if !tmux_target_exists(&target) {
        let (session, window) = target.split_once(':').expect("validated target");
        launch_tmux_window(window, cwd, "exec sleep infinity", Some(session))?;
    }
    let marker = agent_dir_at(base, name)?.join("legacy-tmux-guard");
    std::fs::write(&marker, format!("{target}\n"))
        .map_err(|error| io_error("write tmux guard marker", &marker, &error))
}

#[allow(dead_code)]
fn resume_source_intake_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
    old: &AgentRecord,
) -> Result<(), ForeignOwnershipError> {
    clear_migration_markers_at(base, name, "")?;
    let markers = [
        migration_pause_path_at(base, name)?,
        migration_pause_ack_path_at(base, name)?,
    ];
    let remaining: Vec<String> = markers
        .iter()
        .filter(|path| path.exists())
        .map(|path| path.display().to_string())
        .collect();
    if !remaining.is_empty() {
        return Err(ForeignOwnershipError {
            code: "migration_intake_resume_failed",
            message: format!(
                "source {} runner intake could not be resumed; pause marker(s) remain: {}",
                old.backend,
                remaining.join(", ")
            ),
        });
    }
    if !runner_identity_alive_at(proc_root, old)? {
        return Err(ForeignOwnershipError {
            code: "migration_intake_resume_failed",
            message: format!(
                "source {} runner pid {} is not live after rollback; cannot prove intake resumed",
                old.backend,
                old.runner_pid.unwrap_or_default()
            ),
        });
    }
    Ok(())
}

fn migrate_legacy_tmux_source_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
    old: &AgentRecord,
    to_backend: &str,
) -> Result<MigrationResult, ForeignOwnershipError> {
    let old_identity = ProcessIdentity::new(
        old.runner_pid
            .expect("live legacy runner checked by caller"),
        old.runner_started_at.clone(),
        old.runner_boot_id.clone(),
    );
    with_registry_lock_at(base, |agents| {
        let Some(current) = agents.get(name).cloned() else {
            return Err(ForeignOwnershipError {
                code: "dead_runner",
                message: format!("legacy source runner for '{name}' is no longer alive"),
            });
        };
        if !runner_identity_alive_at(proc_root, &current)? {
            return Err(ForeignOwnershipError {
                code: "dead_runner",
                message: format!("legacy source runner for '{name}' is no longer alive"),
            });
        }
        if current.status != "idle" || pending_count_at(base, name)? > 0 {
            return Err(ForeignOwnershipError {
                code: "agent_busy",
                message: format!(
                    "legacy source '{name}' is no longer idle with an empty inbox; refusing to stop it"
                ),
            });
        }
        if current.backend != old.backend
            || current.tmux_target != old.tmux_target
            || current.runner_pid != Some(old_identity.pid)
            || current.runner_started_at != old_identity.started_at
        {
            return Err(ForeignOwnershipError {
                code: "migration_source_changed",
                message: format!("legacy source '{name}' changed before it could be stopped"),
            });
        }
        Ok(())
    })?;
    if !terminate_runner_at(base, proc_root, old, Duration::from_secs(10))? {
        return Err(ForeignOwnershipError {
            code: "legacy_source_stop_failed",
            message: format!(
                "legacy source tmux runner pid {} did not stop; no destination was started",
                old_identity.pid
            ),
        });
    }
    let token = random_token_hex();
    let mut new_target: Option<String> = None;
    let mut staged_identity: Option<ProcessIdentity> = None;
    let mut session_id: Option<String> = None;
    let attempt = (|| -> Result<(), ForeignOwnershipError> {
        let wrapper = runner_wrapper_at(base, name, Some(&token))?;
        new_target = Some(launch_window_at(
            base, to_backend, name, &old.cwd, &wrapper,
        )?);
        staged_identity = wait_for_staged_runner_at(base, proc_root, name, &token)?;
        let Some(staged) = &staged_identity else {
            return Err(ForeignOwnershipError {
                code: "migration_destination_unconfirmed",
                message: format!(
                    "{to_backend} presentation {} was created, but no live staged runner identity was recorded within {}s",
                    new_target.as_deref().unwrap_or_default(),
                    migration_ready_timeout().as_secs_f64()
                ),
            });
        };
        with_registry_lock_at(base, |agents| {
            let Some(current) = agents.get_mut(name) else {
                return Err(ForeignOwnershipError {
                    code: "unknown_agent",
                    message: format!("agent '{name}' disappeared during migration"),
                });
            };
            if pending_count_at(base, name)? > 0 {
                return Err(ForeignOwnershipError {
                    code: "migration_message_queued",
                    message: "a message was queued after the legacy source stopped; destination was not committed".to_string(),
                });
            }
            if current.backend != old.backend
                || current.tmux_target != old.tmux_target
                || current.runner_pid != Some(old_identity.pid)
                || current.runner_started_at != old_identity.started_at
            {
                return Err(ForeignOwnershipError {
                    code: "migration_source_changed",
                    message: "legacy source registry changed before destination commit; refusing the migration".to_string(),
                });
            }
            current.backend = to_backend.to_string();
            current.tmux_target = new_target.clone().unwrap_or_default();
            current.runner_pid = Some(staged.pid);
            current.runner_started_at = staged.started_at.clone();
            current.runner_boot_id = staged.boot_id.clone();
            session_id = current.session_id.clone();
            let activate = staged_runner_activate_path_at(base, name, &token)?;
            std::fs::write(&activate, format!("{}\n", now_iso()))
                .map_err(|error| io_error("write activation marker", &activate, &error))?;
            Ok(())
        })?;
        if !wait_for_staged_runner_activation_at(base, name, &token)? {
            return Err(ForeignOwnershipError {
                code: "migration_activation_unconfirmed",
                message: "staged destination did not acknowledge activation before marker cleanup"
                    .to_string(),
            });
        }
        Ok(())
    })();
    if let Err(error) = attempt {
        let mut cleanup_errors: Vec<String> = Vec::new();
        if let Some(staged) = &staged_identity {
            let step = stop_staged_runner_at(base, proc_root, name, staged).map(|_| ());
            rollback_step(
                &mut cleanup_errors,
                &format!("stopping staged runner pid {}", staged.pid),
                step,
            );
        }
        if let Some(target) = &new_target {
            let dest = AgentRecord {
                backend: to_backend.to_string(),
                tmux_target: target.clone(),
                ..old.clone()
            };
            kill_window(&dest);
        }
        if let Err(restore_error) = restore_migration_record_at(
            base,
            name,
            old,
            staged_identity.as_ref(),
            to_backend,
            new_target.as_deref(),
        ) {
            return Err(ForeignOwnershipError {
                code: "legacy_migration_rollback_failed",
                message: format!(
                    "destination failed ({}); source registry restoration failed: {}; markers were kept and the tmux runner was not restarted{}",
                    error.message,
                    restore_error.message,
                    cleanup_errors
                        .iter()
                        .map(|item| format!("; {item}"))
                        .collect::<String>()
                ),
            });
        }
        rollback_step(
            &mut cleanup_errors,
            "clearing migration markers",
            clear_migration_markers_at(base, name, &token),
        );
        let restored = restore_legacy_tmux_runner_at(base, proc_root, name, old);
        if let Err(restore_error) = &restored {
            cleanup_errors.push(format!(
                "tmux restoration failed: {}",
                restore_error.message
            ));
        }
        if !cleanup_errors.is_empty() {
            return Err(ForeignOwnershipError {
                code: "legacy_migration_rollback_failed",
                message: format!(
                    "legacy source was stopped and destination failed ({}); {}",
                    error.message,
                    cleanup_errors.join("; ")
                ),
            });
        }
        let restored = restored.expect("restoration checked");
        return Err(ForeignOwnershipError {
            code: "legacy_migration_destination_failed",
            message: format!(
                "legacy source was stopped, destination was rolled back ({}), and tmux runner pid {} was restored",
                error.message, restored.pid
            ),
        });
    }
    kill_window(old);
    if to_backend == "herdr" {
        create_legacy_tmux_guard_at(base, name, &old.cwd, Some(&old.tmux_target))?;
    }
    clear_migration_markers_at(base, name, &token)?;
    write_event_at(
        base,
        "agent_migrated",
        name,
        None,
        None,
        Some(&last_message_preview_at(base, name, 240)?),
    )?;
    Ok(MigrationResult {
        name: name.to_string(),
        from_backend: old.backend.clone(),
        to_backend: to_backend.to_string(),
        from_mode: old.mode.clone(),
        to_mode: old.mode.clone(),
        tmux_target: new_target.unwrap_or_default(),
        session_id,
        transcript: transcript_path_at(base, name)?.display().to_string(),
    })
}

/// Atomically move one idle headless runner between backends without losing
/// its durable session, or convert it to its destination TUI.
pub fn migrate_agent_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
    to_backend: &str,
    to_mode: Option<&str>,
) -> Result<MigrationResult, ForeignOwnershipError> {
    let valid_name = super::registry::require_valid_name(name)?.to_string();
    let to_backend = super::registry::require_supported_backend(to_backend)?.to_string();
    let record = require_live_agent_at(base, proc_root, &valid_name)?;
    let destination_mode = match to_mode {
        Some(mode) => super::registry::require_supported_mode(mode)?.to_string(),
        None => record.mode.clone(),
    };
    if record.mode == "tui" {
        return Err(ForeignOwnershipError {
            code: "tui_migration_unsupported",
            message: "interactive TUI sessions cannot be migrated yet; keep their Herdr tab open or start a new TUI".to_string(),
        });
    }
    if destination_mode == "tui" {
        if to_backend != "herdr" {
            return Err(ForeignOwnershipError {
                code: "tui_requires_herdr",
                message: "--mode tui requires --to herdr".to_string(),
            });
        }
        if !backend_available("herdr") {
            return Err(ForeignOwnershipError {
                code: "herdr_missing",
                message:
                    "herdr is selected but is not available; check its binary and running server"
                        .to_string(),
            });
        }
        let record = require_live_agent_at(base, proc_root, &valid_name)?;
        return convert_headless_to_tui_at(base, proc_root, &valid_name, &record);
    }
    if record.backend == to_backend {
        return Err(ForeignOwnershipError {
            code: "already_on_backend",
            message: format!("agent '{valid_name}' already uses the {to_backend} backend"),
        });
    }
    if record.status != "idle" || pending_count_at(base, &valid_name)? > 0 {
        return Err(ForeignOwnershipError {
            code: "agent_busy",
            message: format!(
                "agent '{valid_name}' is busy or has queued work; migrate only at an idle boundary"
            ),
        });
    }
    if !backend_available(&to_backend) {
        return Err(ForeignOwnershipError {
            code: if to_backend == "tmux" {
                "tmux_missing"
            } else {
                "herdr_missing"
            },
            message: format!(
                "{to_backend} is selected but is not available; check its binary and running server"
            ),
        });
    }
    let old = record;
    let old_identity = ProcessIdentity::new(
        old.runner_pid.expect("live runner checked"),
        old.runner_started_at.clone(),
        old.runner_boot_id.clone(),
    );
    let token = random_token_hex();
    with_registry_lock_at(base, |agents| {
        let Some(current) = agents.get(&valid_name).cloned() else {
            return Err(ForeignOwnershipError {
                code: "dead_runner",
                message: format!(
                    "agent '{valid_name}' runner stopped before migration could begin"
                ),
            });
        };
        if !runner_identity_alive_at(proc_root, &current)? {
            return Err(ForeignOwnershipError {
                code: "dead_runner",
                message: format!(
                    "agent '{valid_name}' runner stopped before migration could begin"
                ),
            });
        }
        if current.status != "idle" || pending_count_at(base, &valid_name)? > 0 {
            return Err(ForeignOwnershipError {
                code: "agent_busy",
                message: format!(
                    "agent '{valid_name}' became busy before migration could pause intake"
                ),
            });
        }
        write_migration_pause_at(base, &valid_name, &old_identity)
    })?;
    if !wait_for_pause_ack_at(base, proc_root, &valid_name, &old_identity)? {
        if old.backend == "tmux" {
            return migrate_legacy_tmux_source_at(base, proc_root, &valid_name, &old, &to_backend);
        }
        clear_migration_markers_at(base, &valid_name, &token)?;
        return Err(ForeignOwnershipError {
            code: "migration_pause_unconfirmed",
            message: format!(
                "could not confirm that source {} runner pid {} paused intake; no destination was started and the registry remains unchanged",
                old.backend, old_identity.pid
            ),
        });
    }
    let mut new_target: Option<String> = None;
    let mut staged_identity: Option<ProcessIdentity> = None;
    let mut session_id: Option<String> = None;
    let attempt = (|| -> Result<(), ForeignOwnershipError> {
        let wrapper = runner_wrapper_at(base, &valid_name, Some(&token))?;
        new_target = Some(launch_window_at(
            base,
            &to_backend,
            &valid_name,
            &old.cwd,
            &wrapper,
        )?);
        staged_identity = wait_for_staged_runner_at(base, proc_root, &valid_name, &token)?;
        let Some(staged) = &staged_identity else {
            return Err(ForeignOwnershipError {
                code: "migration_destination_unconfirmed",
                message: format!(
                    "{to_backend} presentation {} was created, but no live staged runner identity was recorded within {}s",
                    new_target.as_deref().unwrap_or_default(),
                    migration_ready_timeout().as_secs_f64()
                ),
            });
        };
        if staged.pid == old_identity.pid {
            return Err(ForeignOwnershipError {
                code: "migration_destination_unconfirmed",
                message: format!(
                    "destination runner reused source pid {}; refusing to replace the source",
                    old_identity.pid
                ),
            });
        }
        with_registry_lock_at(base, |agents| {
            let Some(current) = agents.get_mut(&valid_name) else {
                return Err(ForeignOwnershipError {
                    code: "migration_source_lost",
                    message: "source runner stopped before the destination could be committed"
                        .to_string(),
                });
            };
            if !runner_identity_alive_at(proc_root, current)? {
                return Err(ForeignOwnershipError {
                    code: "migration_source_lost",
                    message: "source runner stopped before the destination could be committed"
                        .to_string(),
                });
            }
            if current.backend != old.backend
                || current.tmux_target != old.tmux_target
                || current.runner_pid != Some(old_identity.pid)
                || current.runner_started_at != old_identity.started_at
            {
                return Err(ForeignOwnershipError {
                    code: "migration_source_changed",
                    message: "source registry identity changed before destination commit; refusing the migration".to_string(),
                });
            }
            if pending_count_at(base, &valid_name)? > 0 {
                return Err(ForeignOwnershipError {
                    code: "migration_message_queued",
                    message: "a message was queued during migration; destination was not committed and source remains paused".to_string(),
                });
            }
            current.backend = to_backend.clone();
            current.tmux_target = new_target.clone().unwrap_or_default();
            current.runner_pid = Some(staged.pid);
            current.runner_started_at = staged.started_at.clone();
            current.runner_boot_id = staged.boot_id.clone();
            session_id = current.session_id.clone();
            let activate = staged_runner_activate_path_at(base, &valid_name, &token)?;
            std::fs::write(&activate, format!("{}\n", now_iso()))
                .map_err(|error| io_error("write activation marker", &activate, &error))?;
            Ok(())
        })?;
        if !wait_for_staged_runner_activation_at(base, &valid_name, &token)? {
            return Err(ForeignOwnershipError {
                code: "migration_activation_unconfirmed",
                message: "staged destination did not acknowledge activation before marker cleanup"
                    .to_string(),
            });
        }
        Ok(())
    })();
    if let Err(error) = attempt {
        let mut rollback_errors: Vec<String> = Vec::new();
        if let Some(staged) = &staged_identity {
            let step = stop_staged_runner_at(base, proc_root, &valid_name, staged).map(|_| ());
            rollback_step(
                &mut rollback_errors,
                &format!("stopping staged runner pid {}", staged.pid),
                step,
            );
        }
        if let Some(target) = &new_target {
            kill_window(&AgentRecord {
                backend: to_backend.clone(),
                tmux_target: target.clone(),
                ..old.clone()
            });
        }
        let restored = match restore_migration_record_at(
            base,
            &valid_name,
            &old,
            staged_identity.as_ref(),
            &to_backend,
            new_target.as_deref(),
        ) {
            Ok(restored) => restored,
            Err(restore_error) => {
                return Err(ForeignOwnershipError {
                code: "migration_rollback_failed",
                message: format!(
                    "destination failed ({}); source registry restoration failed: {}; intake remains paused{}",
                    error.message,
                    restore_error.message,
                    rollback_errors
                        .iter()
                        .map(|item| format!("; {item}"))
                        .collect::<String>()
                ),
            });
            }
        };
        rollback_step(
            &mut rollback_errors,
            "clearing migration markers",
            clear_migration_markers_at(base, &valid_name, &token),
        );
        let source_state = runner_state_at(proc_root, &old);
        if !rollback_errors.is_empty() {
            return Err(ForeignOwnershipError {
                code: "migration_rollback_failed",
                message: format!(
                    "destination failed ({}); source registry restored; {} runner is {source_state}; {}",
                    error.message,
                    old.backend,
                    rollback_errors.join("; ")
                ),
            });
        }
        return Err(ForeignOwnershipError {
            code: if restored {
                "migration_activation_rolled_back"
            } else {
                "migration_failed_before_commit"
            },
            message: format!(
                "destination failed: {}; source {} runner pid {} is {source_state}, its window is retained and its registry identity is restored",
                error.message, old.backend, old_identity.pid
            ),
        });
    }
    let source_stopped = terminate_runner_at(base, proc_root, &old, Duration::from_secs(10));
    match source_stopped {
        Ok(true) => {}
        Ok(false) => {
            return Err(ForeignOwnershipError {
                code: "migration_source_cleanup_failed",
                message: format!(
                    "destination runner pid {} was committed, but source runner pid {} did not stop; intake remains paused on the source",
                    staged_identity.as_ref().map(|s| s.pid).unwrap_or_default(),
                    old_identity.pid
                ),
            });
        }
        Err(error) => {
            return Err(ForeignOwnershipError {
                code: "migration_source_cleanup_failed",
                message: format!(
                    "destination runner pid {} was committed, but source runner pid {} could not be stopped ({}); intake remains paused on the source",
                    staged_identity.as_ref().map(|s| s.pid).unwrap_or_default(),
                    old_identity.pid,
                    error.message
                ),
            });
        }
    }
    kill_window(&old);
    if to_backend == "herdr" {
        create_legacy_tmux_guard_at(base, &valid_name, &old.cwd, Some(&old.tmux_target))?;
    }
    clear_migration_markers_at(base, &valid_name, &token)?;
    write_event_at(
        base,
        "agent_migrated",
        &valid_name,
        None,
        None,
        Some(&last_message_preview_at(base, &valid_name, 240)?),
    )?;
    Ok(MigrationResult {
        name: valid_name.clone(),
        from_backend: old.backend.clone(),
        to_backend: to_backend.clone(),
        from_mode: old.mode.clone(),
        to_mode: old.mode.clone(),
        tmux_target: new_target.unwrap_or_default(),
        session_id,
        transcript: transcript_path_at(base, &valid_name)?.display().to_string(),
    })
}

const TUI_RESUME_DIRECTORY_PROMPT: &str = "Choose working directory to resume this session";
const TUI_RESUME_MODEL_PROMPT: &str = "This session was recorded with model ";

fn tui_env_seconds(key: &str, default: f64) -> Duration {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse::<f64>().ok())
        .and_then(|seconds| Duration::try_from_secs_f64(seconds.max(0.0)).ok())
        .unwrap_or_else(|| Duration::from_secs_f64(default))
}

fn tui_read_lines() -> String {
    std::env::var("SUBAGENTS_TUI_READ_LINES").unwrap_or_else(|_| "500".to_string())
}

fn tui_scrollback_tail(text: &str) -> String {
    let compact = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if compact.is_empty() {
        return "<empty scrollback>".to_string();
    }
    let chars: Vec<char> = compact.chars().collect();
    chars[chars.len().saturating_sub(480)..].iter().collect()
}

fn accept_tui_resume_startup_prompt(
    pane_id: &str,
    accepted_directory: bool,
    accepted_model: bool,
) -> Result<Option<&'static str>, ForeignOwnershipError> {
    let text = read_tui_recent_scrollback(pane_id)?;
    if !accepted_directory && text.contains(TUI_RESUME_DIRECTORY_PROMPT) {
        herdr_action(&["pane", "send-keys", pane_id, "enter"])?;
        return Ok(Some("directory"));
    }
    if !accepted_model && text.contains(TUI_RESUME_MODEL_PROMPT) {
        herdr_action(&["pane", "send-keys", pane_id, "enter"])?;
        return Ok(Some("model"));
    }
    Ok(None)
}

/// Wait, in bounded Herdr slices, until the interactive composer is safe to submit.
pub fn wait_for_tui_prompt_at(
    base: &Path,
    proc_root: &Path,
    record: &AgentRecord,
    timeout: Duration,
    handle_resume_startup: bool,
) -> Result<(), ForeignOwnershipError> {
    let pane_id = record.presentation_pane.as_deref().unwrap_or_default();
    let started = Instant::now();
    let deadline = started + timeout;
    let mut next_progress = started;
    let progress_interval = tui_env_seconds("SUBAGENTS_TUI_MIGRATION_PROGRESS_INTERVAL", 15.0);
    let mut resume_directory_accepted = false;
    let mut resume_model_accepted = false;
    loop {
        let probe = herdr_tui_probe_at(proc_root, pane_id);
        if let Some(error) = &probe.error {
            return Err(ForeignOwnershipError {
                code: "tui_probe_failed",
                message: error.clone(),
            });
        }
        if !probe.codex_alive {
            return Err(ForeignOwnershipError {
                code: "dead_tui",
                message: format!(
                    "TUI agent '{}' no longer has a live Codex process",
                    record.name
                ),
            });
        }
        let startup_prompt = if handle_resume_startup {
            accept_tui_resume_startup_prompt(
                pane_id,
                resume_directory_accepted,
                resume_model_accepted,
            )?
        } else {
            None
        };
        if let Some(kind) = startup_prompt {
            if kind == "directory" {
                resume_directory_accepted = true;
                write_event_at(
                    base,
                    "tui_resume_directory_accepted",
                    &record.name,
                    None,
                    None,
                    None,
                )?;
            } else {
                resume_model_accepted = true;
                write_event_at(
                    base,
                    "tui_resume_model_warning_accepted",
                    &record.name,
                    None,
                    None,
                    None,
                )?;
            }
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let now = Instant::now();
        if handle_resume_startup && now >= next_progress {
            let tail = read_tui_recent_scrollback(pane_id)
                .map(|text| tui_scrollback_tail(&text))
                .unwrap_or_else(|error| format!("<scrollback unavailable: {}>", error.message));
            write_event_at(
                base,
                "tui_resume_wait_progress",
                &record.name,
                None,
                None,
                Some(&format!(
                    "elapsed={:.1}s status={}; scrollback={tail}",
                    (now - started).as_secs_f64(),
                    probe.status
                )),
            )?;
            next_progress = now + progress_interval;
        }
        if matches!(probe.status.as_str(), "idle" | "done") {
            return Ok(());
        }
        if probe.status == "blocked" {
            let tail = read_tui_recent_scrollback(pane_id)
                .map(|text| tui_scrollback_tail(&text))
                .unwrap_or_else(|error| format!("<scrollback unavailable: {}>", error.message));
            let hint = crate::harness_tui::harness_tui(Some("codex"))
                .map(|adapter| crate::harness_tui::blocked_hint(&adapter.classify(&tail)))
                .unwrap_or_default();
            return Err(ForeignOwnershipError {
                code: "tui_blocked",
                message: format!(
                    "TUI agent '{}' is blocked; resolve its visible prompt before coordinator delivery; {hint} scrollback tail: {tail}",
                    record.name
                ),
            });
        }
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            let tail = read_tui_recent_scrollback(pane_id)
                .map(|text| tui_scrollback_tail(&text))
                .unwrap_or_else(|error| format!("<scrollback unavailable: {}>", error.message));
            write_event_at(
                base,
                "tui_resume_readiness_timeout",
                &record.name,
                None,
                None,
                Some(&format!(
                    "elapsed={:.1}s status={}; scrollback={tail}",
                    (now - started).as_secs_f64(),
                    probe.status
                )),
            )?;
            return Err(ForeignOwnershipError {
                code: "tui_not_idle",
                message: format!(
                    "TUI agent '{}' did not become idle within {}s; the message remains queued for this bounded delivery attempt; last Herdr status={}; scrollback tail: {tail}",
                    record.name,
                    timeout.as_secs(),
                    probe.status
                ),
            });
        }
        let wait_ms = remaining.as_millis().min(1000) as u64;
        let _ = herdr_call(
            &[
                "agent",
                "wait",
                pane_id,
                "--until",
                "idle",
                "--timeout",
                &wait_ms.to_string(),
            ],
            Some(Duration::from_millis(wait_ms) + herdr_api_timeout().min(Duration::from_secs(1))),
        );
    }
}

fn submit_tui_text_at(
    base: &Path,
    proc_root: &Path,
    record: &AgentRecord,
    text: &str,
    ready_timeout: Duration,
    working_timeout_ms: u64,
    handle_resume_startup: bool,
) -> Result<(), ForeignOwnershipError> {
    if handle_resume_startup {
        wait_for_tui_prompt_at(base, proc_root, record, ready_timeout, true)?;
    }
    let client = shared_tui_client()?;
    let root = agent_dir_at(base, &record.name)?;
    crate::agent::send(
        &client,
        &shared_tui_target(record),
        &root,
        text,
        crate::agent::DrainOptions {
            ready_timeout,
            working_timeout: Duration::from_millis(working_timeout_ms),
            max_attempts: env_u64("SUBAGENTS_TUI_DELIVERY_MAX_ATTEMPTS", 2),
            ..crate::agent::DrainOptions::default()
        },
    )
    .map_err(|error| ForeignOwnershipError {
        code: "tui_delivery_failed",
        message: error.to_string(),
    })?;
    Ok(())
}

fn confirm_resumed_tui_at(
    base: &Path,
    proc_root: &Path,
    record: &AgentRecord,
) -> Result<(), ForeignOwnershipError> {
    let token = random_token_hex()[..24].to_string();
    let expected: String = token.chars().rev().collect();
    let prompt =
        format!("Migration health check. Reply with only the reverse of this token: {token}");
    let ready = tui_env_seconds("SUBAGENTS_TUI_MIGRATION_READY_TIMEOUT", 300.0);
    submit_tui_text_at(
        base,
        proc_root,
        record,
        &prompt,
        ready,
        (ready.as_secs_f64() * 1000.0) as u64,
        true,
    )?;
    let pane_id = record.presentation_pane.as_deref().unwrap_or_default();
    let deadline =
        Instant::now() + tui_env_seconds("SUBAGENTS_TUI_MIGRATION_CONFIRM_TIMEOUT", 300.0);
    while Instant::now() < deadline {
        let probe = herdr_tui_probe_at(proc_root, pane_id);
        if let Some(error) = &probe.error {
            return Err(ForeignOwnershipError {
                code: "tui_migration_probe_failed",
                message: error.clone(),
            });
        }
        if !probe.codex_alive {
            return Err(ForeignOwnershipError {
                code: "tui_migration_destination_died",
                message: "resumed Codex TUI died before it answered the migration health check"
                    .to_string(),
            });
        }
        if read_tui_recent_scrollback(pane_id).is_ok_and(|text| text.contains(&expected)) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(ForeignOwnershipError {
        code: "tui_migration_response_unconfirmed",
        message: format!(
            "resumed Codex TUI stayed live but did not answer its health check within {}s",
            tui_env_seconds("SUBAGENTS_TUI_MIGRATION_CONFIRM_TIMEOUT", 300.0).as_secs()
        ),
    })
}

fn tui_conversion_result(old: &AgentRecord, current: &AgentRecord, base: &Path) -> MigrationResult {
    MigrationResult {
        name: current.name.clone(),
        from_backend: old.backend.clone(),
        to_backend: current.backend.clone(),
        from_mode: old.mode.clone(),
        to_mode: current.mode.clone(),
        tmux_target: current.tmux_target.clone(),
        session_id: current.session_id.clone(),
        transcript: transcript_path_at(base, &current.name)
            .map(|path| path.display().to_string())
            .unwrap_or_default(),
    }
}

fn commit_headless_to_tui_at(
    base: &Path,
    name: &str,
    old: &AgentRecord,
    destination: &AgentRecord,
) -> Result<AgentRecord, ForeignOwnershipError> {
    with_registry_lock_at(base, |agents| {
        let Some(current) = agents.get(name).cloned() else {
            return Err(ForeignOwnershipError {
                code: "unknown_agent",
                message: format!("agent '{name}' disappeared during TUI conversion"),
            });
        };
        if pending_count_at(base, name)? > 0 {
            return Err(ForeignOwnershipError {
                code: "migration_message_queued",
                message:
                    "a message was queued during TUI conversion; destination was not committed"
                        .to_string(),
            });
        }
        if current.backend != old.backend
            || current.mode != "headless"
            || current.tmux_target != old.tmux_target
            || current.runner_pid != old.runner_pid
            || current.runner_started_at != old.runner_started_at
        {
            return Err(ForeignOwnershipError {
                code: "migration_source_changed",
                message: "source registry changed before TUI conversion could be committed"
                    .to_string(),
            });
        }
        agents.insert(name.to_string(), destination.clone());
        Ok(destination.clone())
    })
}

fn convert_headless_to_tui_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
    old: &AgentRecord,
) -> Result<MigrationResult, ForeignOwnershipError> {
    if old.harness != "codex" {
        return Err(ForeignOwnershipError {
            code: "tui_harness_unsupported",
            message: "headless-to-TUI conversion currently supports codex only".to_string(),
        });
    }
    let Some(session_id) = old.session_id.clone() else {
        return Err(ForeignOwnershipError {
            code: "tui_session_unavailable",
            message: "cannot convert a headless agent before it has recorded a Codex session id"
                .to_string(),
        });
    };
    let old_identity = ProcessIdentity::new(
        old.runner_pid.expect("live runner checked by caller"),
        old.runner_started_at.clone(),
        old.runner_boot_id.clone(),
    );
    with_registry_lock_at(base, |agents| {
        let Some(current) = agents.get(name).cloned() else {
            return Err(ForeignOwnershipError {
                code: "dead_runner",
                message: format!("agent '{name}' runner stopped before conversion"),
            });
        };
        if !runner_identity_alive_at(proc_root, &current)? {
            return Err(ForeignOwnershipError {
                code: "dead_runner",
                message: format!("agent '{name}' runner stopped before conversion"),
            });
        }
        if current.status != "idle" || pending_count_at(base, name)? > 0 {
            return Err(ForeignOwnershipError {
                code: "agent_busy",
                message: format!("agent '{name}' is busy or has queued work"),
            });
        }
        write_migration_pause_at(base, name, &old_identity)
    })?;
    if !wait_for_pause_ack_at(base, proc_root, name, &old_identity)? {
        if old.backend == "tmux" {
            return convert_legacy_tmux_headless_to_tui_at(base, proc_root, name, old);
        }
        clear_migration_markers_at(base, name, "")?;
        return Err(ForeignOwnershipError {
            code: "migration_pause_unconfirmed",
            message: format!(
                "could not confirm that source {} runner pid {} paused intake; no TUI destination was started and the registry remains unchanged",
                old.backend, old_identity.pid
            ),
        });
    }
    let mut destination: Option<AgentRecord> = None;
    let mut source_retired = false;
    let attempt = (|| -> Result<AgentRecord, ForeignOwnershipError> {
        let (target, pane_id, probe) = launch_herdr_tui_at(
            base,
            proc_root,
            name,
            &old.cwd,
            old.model.as_deref(),
            Some(&session_id),
            Some(old.codex_bypass_permissions),
        )?;
        let dest = AgentRecord {
            backend: "herdr".to_string(),
            tmux_target: target,
            mode: "tui".to_string(),
            presentation_pane: Some(pane_id),
            runner_pid: probe.pid,
            runner_started_at: match probe.pid {
                Some(pid) => pid_start_time_at(proc_root, pid).unwrap_or(None),
                None => None,
            },
            runner_boot_id: None,
            status: "idle".to_string(),
            ..old.clone()
        };
        destination = Some(dest.clone());
        confirm_resumed_tui_at(base, proc_root, &dest)?;
        if !terminate_runner_at(base, proc_root, old, Duration::from_secs(10))? {
            return Err(ForeignOwnershipError {
                code: "migration_source_cleanup_failed",
                message: format!(
                    "resumed TUI was confirmed, but source runner pid {} did not stop",
                    old_identity.pid
                ),
            });
        }
        source_retired = true;
        commit_headless_to_tui_at(base, name, old, &dest)
    })();
    let committed = match attempt {
        Ok(committed) => committed,
        Err(error) => {
            let mut rollback_errors: Vec<String> = Vec::new();
            if let Some(dest) = &destination {
                kill_window(dest);
            }
            let (code, detail) = if source_retired {
                match restore_headless_runner_at(base, proc_root, name, old) {
                    Ok(restored) => {
                        rollback_errors
                            .push(format!("headless source restored as pid {}", restored.pid));
                        let resumed_record = super::registry::read_registry_at(base)
                            .ok()
                            .and_then(|agents| agents.get(name).cloned())
                            .unwrap_or_else(|| old.clone());
                        match resume_source_intake_at(base, proc_root, name, &resumed_record) {
                            Ok(()) => rollback_errors.push(format!(
                                "source intake resumed for pid {}",
                                resumed_record.runner_pid.unwrap_or_default()
                            )),
                            Err(resume_error) => rollback_errors.push(format!(
                                "intake resume proof failed: {}",
                                resume_error.message
                            )),
                        }
                        (
                            "tui_conversion_rollback",
                            format!("TUI destination was not committed ({})", error.message),
                        )
                    }
                    Err(restore_error) => {
                        rollback_errors.push(format!(
                            "headless source restoration failed: {}",
                            restore_error.message
                        ));
                        (
                            "tui_conversion_rollback",
                            format!("TUI destination was not committed ({})", error.message),
                        )
                    }
                }
            } else {
                match resume_source_intake_at(base, proc_root, name, old) {
                    Ok(()) => rollback_errors.push(format!(
                        "source intake resumed for pid {}",
                        old_identity.pid
                    )),
                    Err(resume_error) => rollback_errors.push(format!(
                        "intake resume proof failed: {}",
                        resume_error.message
                    )),
                }
                (
                    "tui_conversion_failed_before_retiring_source",
                    format!(
                        "TUI destination was not committed ({}); source {} runner pid {} has its pause marker removed and registry unchanged",
                        error.message, old.backend, old_identity.pid
                    ),
                )
            };
            let suffix = if rollback_errors.is_empty() {
                String::new()
            } else {
                format!("; {}", rollback_errors.join("; "))
            };
            return Err(ForeignOwnershipError {
                code,
                message: format!("{detail}{suffix}"),
            });
        }
    };
    if old.backend == "tmux" {
        kill_window(old);
        create_legacy_tmux_guard_at(base, name, &old.cwd, Some(&old.tmux_target))?;
    }
    clear_migration_markers_at(base, name, "")?;
    write_event_at(
        base,
        "agent_converted_to_tui",
        name,
        None,
        None,
        Some(&last_message_preview_at(base, name, 240)?),
    )?;
    Ok(tui_conversion_result(old, &committed, base))
}

fn convert_legacy_tmux_headless_to_tui_at(
    base: &Path,
    proc_root: &Path,
    name: &str,
    old: &AgentRecord,
) -> Result<MigrationResult, ForeignOwnershipError> {
    with_registry_lock_at(base, |agents| {
        let Some(current) = agents.get(name).cloned() else {
            return Err(ForeignOwnershipError {
                code: "dead_runner",
                message: format!("legacy source runner for '{name}' is no longer alive"),
            });
        };
        if !runner_identity_alive_at(proc_root, &current)? {
            return Err(ForeignOwnershipError {
                code: "dead_runner",
                message: format!("legacy source runner for '{name}' is no longer alive"),
            });
        }
        if current.status != "idle" || pending_count_at(base, name)? > 0 {
            return Err(ForeignOwnershipError {
                code: "agent_busy",
                message: format!("legacy source '{name}' is no longer idle with an empty inbox"),
            });
        }
        Ok(())
    })?;
    if !terminate_runner_at(base, proc_root, old, Duration::from_secs(10))? {
        return Err(ForeignOwnershipError {
            code: "legacy_source_stop_failed",
            message: format!(
                "legacy source tmux runner pid {} did not stop; no TUI destination was started",
                old.runner_pid.unwrap_or_default()
            ),
        });
    }
    let mut destination: Option<AgentRecord> = None;
    let attempt = (|| -> Result<AgentRecord, ForeignOwnershipError> {
        let (target, pane_id, probe) = launch_herdr_tui_at(
            base,
            proc_root,
            name,
            &old.cwd,
            old.model.as_deref(),
            old.session_id.as_deref(),
            Some(old.codex_bypass_permissions),
        )?;
        let dest = AgentRecord {
            backend: "herdr".to_string(),
            tmux_target: target,
            mode: "tui".to_string(),
            presentation_pane: Some(pane_id),
            runner_pid: probe.pid,
            runner_started_at: match probe.pid {
                Some(pid) => pid_start_time_at(proc_root, pid).unwrap_or(None),
                None => None,
            },
            runner_boot_id: None,
            status: "idle".to_string(),
            ..old.clone()
        };
        destination = Some(dest.clone());
        confirm_resumed_tui_at(base, proc_root, &dest)?;
        commit_headless_to_tui_at(base, name, old, &dest)
    })();
    let committed = match attempt {
        Ok(committed) => committed,
        Err(error) => {
            let mut cleanup_errors: Vec<String> = Vec::new();
            if let Some(dest) = &destination {
                kill_window(dest);
            }
            let resume_source = match restore_headless_runner_at(base, proc_root, name, old) {
                Ok(restored) => {
                    cleanup_errors.push(format!("tmux source restored as pid {}", restored.pid));
                    super::registry::read_registry_at(base)
                        .ok()
                        .and_then(|agents| agents.get(name).cloned())
                        .unwrap_or_else(|| old.clone())
                }
                Err(restore_error) => {
                    cleanup_errors.push(format!(
                        "tmux source restoration failed: {}",
                        restore_error.message
                    ));
                    old.clone()
                }
            };
            match resume_source_intake_at(base, proc_root, name, &resume_source) {
                Ok(()) => cleanup_errors.push(format!(
                    "source intake resumed for pid {}",
                    resume_source.runner_pid.unwrap_or_default()
                )),
                Err(resume_error) => cleanup_errors.push(format!(
                    "intake resume proof failed: {}",
                    resume_error.message
                )),
            }
            return Err(ForeignOwnershipError {
                code: "legacy_tui_conversion_rolled_back",
                message: format!(
                    "legacy source was stopped and TUI destination was not committed ({}); {}",
                    error.message,
                    cleanup_errors.join("; ")
                ),
            });
        }
    };
    kill_window(old);
    create_legacy_tmux_guard_at(base, name, &old.cwd, Some(&old.tmux_target))?;
    clear_migration_markers_at(base, name, "")?;
    write_event_at(
        base,
        "agent_converted_to_tui",
        name,
        None,
        None,
        Some(&last_message_preview_at(base, name, 240)?),
    )?;
    Ok(tui_conversion_result(old, &committed, base))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::foreign::registry::{read_registry_at, with_registry_lock_at};

    fn fake_base(test: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("agentctl-b3-7-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn headless_muse_creation_turns_and_repair_require_a_bypass() {
        let base = fake_base("muse-bypass");
        for args in [
            Vec::new(),
            vec![
                "--yolo".to_string(),
                "--approval-mode=on-request".to_string(),
            ],
        ] {
            let error = bring_up_agent_at(
                &base,
                Path::new("/proc"),
                "lane",
                "/nonexistent",
                None,
                None,
                "muse",
                None,
                None,
                &args,
            )
            .unwrap_err();
            assert_eq!(error.code, "permission_bypass_required", "{error:?}");
        }
        assert_eq!(plain_muse_harness_args("muse"), ["--approval-mode=never"]);
        assert!(plain_muse_harness_args("codex").is_empty());
        with_registry_lock_at(&base, |agents| {
            agents.insert(
                "lane".to_string(),
                AgentRecord {
                    name: "lane".to_string(),
                    harness: "muse".to_string(),
                    status: "idle".to_string(),
                    created_at: "2026-11-07T00:00:00Z".to_string(),
                    harness_args: vec![
                        "--yolo".to_string(),
                        "--approval-mode=on-request".to_string(),
                    ],
                    ..AgentRecord::default()
                },
            );
            Ok(())
        })
        .unwrap();
        let error = enqueue_message_at(&base, "lane", "x", None).unwrap_err();
        assert_eq!(error.code, "permission_bypass_required");
        assert!(error.message.contains("repair-permission-bypass lane"));
        assert_eq!(read_registry_at(&base).unwrap()["lane"].next_seq, 0);
        let repaired = repair_permission_bypass_at(&base, "lane").unwrap();
        assert!(repaired.repaired);
        assert_eq!(repaired.arguments, ["--yolo"], "the chosen bypass stays");
        assert!(!repair_permission_bypass_at(&base, "lane").unwrap().repaired);
        enqueue_message_at(&base, "lane", "x", None).unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }

    fn seed_record(base: &Path, name: &str) {
        with_registry_lock_at(base, |agents| {
            agents.insert(
                name.to_string(),
                AgentRecord {
                    name: name.to_string(),
                    status: "idle".to_string(),
                    next_seq: 5,
                    created_at: "2026-11-07T00:00:00Z".to_string(),
                    ..AgentRecord::default()
                },
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn enqueue_allocates_and_publishes_in_order() {
        let base = fake_base("enqueue");
        seed_record(&base, "worker-1");
        std::env::remove_var("SUBAGENT_EFFORT");
        let seq = enqueue_message_at(&base, "worker-1", "hello", Some("m1")).unwrap();
        assert_eq!(seq, 5);
        let next = next_pending_message_at(&base, "worker-1").unwrap().unwrap();
        assert!(next.ends_with("000000000005.json"), "{}", next.display());
        let msg = Message::from_path(&next).unwrap();
        assert_eq!((msg.seq, msg.text.as_str()), (5, "hello"));
        assert_eq!(pending_count_at(&base, "worker-1").unwrap(), 1);
        assert_eq!(read_registry_at(&base).unwrap()["worker-1"].next_seq, 6);
        let err = enqueue_message_at(&base, "ghost", "x", None).unwrap_err();
        assert_eq!(err.code, "unknown_agent");
        // A pause marker refuses before a sequence is burned.
        std::fs::write(migration_pause_path_at(&base, "worker-1").unwrap(), "{}\n").unwrap();
        let err = enqueue_message_at(&base, "worker-1", "x", None).unwrap_err();
        assert_eq!(err.code, "agent_migrating");
        assert_eq!(read_registry_at(&base).unwrap()["worker-1"].next_seq, 6);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn events_and_migration_markers_round_trip() {
        let base = fake_base("markers");
        ensure_agent_dirs_at(&base, "worker-1").unwrap();
        write_event_at(
            &base,
            "turn_done",
            "worker-1",
            Some(5),
            Some("0"),
            Some("done"),
        )
        .unwrap();
        let log = std::fs::read_to_string(event_log_path(&base)).unwrap();
        let event: Value = serde_json::from_str(log.trim()).unwrap();
        assert_eq!(event["type"], "turn_done");
        assert_eq!(event["seq"], 5);

        let own = std::process::id() as i64;
        let identity = ProcessIdentity::new(
            own,
            pid_start_time_at(Path::new("/proc"), own).unwrap(),
            Some(current_boot_id_at(Path::new("/proc")).unwrap()),
        );
        write_migration_pause_at(&base, "worker-1", &identity).unwrap();
        acknowledge_migration_pause_at(&base, "worker-1", &identity).unwrap();
        assert!(pause_acknowledged_at(&base, "worker-1", &identity).unwrap());
        write_staged_runner_at(&base, "worker-1", "tok1", &identity).unwrap();
        assert_eq!(
            read_staged_runner_at(&base, Path::new("/proc"), "worker-1", "tok1")
                .unwrap()
                .as_ref()
                .map(|item| item.pid),
            Some(own)
        );
        acknowledge_staged_runner_activation_at(&base, "worker-1", "tok1").unwrap();
        assert!(wait_for_staged_runner_activation_at(&base, "worker-1", "tok1").unwrap());
        clear_migration_markers_at(&base, "worker-1", "tok1").unwrap();
        assert!(!migration_pause_path_at(&base, "worker-1").unwrap().exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn migration_pause_is_acknowledged_only_by_the_runner_it_names() {
        let base = fake_base("pause-ack");
        ensure_agent_dirs_at(&base, "worker-1").unwrap();
        let source = ProcessIdentity::new(4242, Some("100".to_string()), None);
        let ack = migration_pause_ack_path_at(&base, "worker-1").unwrap();
        // An acknowledgement naming the source, left by an earlier
        // migration, does not survive the next pause.
        std::fs::write(
            &ack,
            format!(
                "{}\n",
                serde_json::json!({"pid": 4242, "started_at": "100"})
            ),
        )
        .unwrap();
        write_migration_pause_at(&base, "worker-1", &source).unwrap();
        assert!(!ack.exists());
        assert!(!pause_acknowledged_at(&base, "worker-1", &source).unwrap());
        // Neither the destination nor a reused pid acknowledges a pause
        // that names the source.
        for other in [
            ProcessIdentity::new(4243, Some("200".to_string()), None),
            ProcessIdentity::new(4242, Some("101".to_string()), None),
        ] {
            acknowledge_migration_pause_at(&base, "worker-1", &other).unwrap();
            assert!(!ack.exists());
        }
        acknowledge_migration_pause_at(&base, "worker-1", &source).unwrap();
        assert!(pause_acknowledged_at(&base, "worker-1", &source).unwrap());
        // A malformed pause names nobody.
        for malformed in [&b"[]\n"[..], &b"\xff\n"[..]] {
            clear_migration_markers_at(&base, "worker-1", "").unwrap();
            std::fs::write(
                migration_pause_path_at(&base, "worker-1").unwrap(),
                malformed,
            )
            .unwrap();
            acknowledge_migration_pause_at(&base, "worker-1", &source).unwrap();
            assert!(!ack.exists());
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn gc_reaps_a_dead_headless_worker_and_status_lists_live_ones() {
        let base = fake_base("gc-status");
        with_registry_lock_at(&base, |agents| {
            for (name, pid) in [("dead-1", Some(2_147_483_646)), ("live-1", None)] {
                agents.insert(
                    name.to_string(),
                    AgentRecord {
                        name: name.to_string(),
                        harness: "codex".to_string(),
                        backend: "tmux".to_string(),
                        tmux_target: "subagents:gone".to_string(),
                        status: "idle".to_string(),
                        runner_pid: pid,
                        created_at: "2026-11-01T00:00:00Z".to_string(),
                        ..AgentRecord::default()
                    },
                );
            }
            Ok(())
        })
        .unwrap();
        ensure_agent_dirs_at(&base, "dead-1").unwrap();
        // live-1 has no runner pid but is far past startup grace; gc would
        // reap it too, so give it this process as its live runner.
        with_registry_lock_at(&base, |agents| {
            let record = agents.get_mut("live-1").unwrap();
            record.runner_pid = Some(std::process::id() as i64);
            record.runner_started_at =
                pid_start_time_at(Path::new("/proc"), std::process::id() as i64).unwrap();
            record.runner_boot_id = Some(current_boot_id_at(Path::new("/proc")).unwrap());
            Ok(())
        })
        .unwrap();
        let notes = gc_at(&base, Path::new("/proc")).unwrap();
        assert!(
            notes.iter().any(|note| note.starts_with("reaped dead-1")),
            "{notes:?}"
        );
        let registry = read_registry_at(&base).unwrap();
        assert!(!registry.contains_key("dead-1"));
        assert!(registry.contains_key("live-1"));
        let status = status_snapshot_at(&base, Path::new("/proc"), Some("live-1"), false).unwrap();
        assert_eq!(status.agents.len(), 1);
        assert!(status.agents[0].runner_alive);
        // Down on the live stand-in refuses while its runner (this test
        // process) is alive and not the recorded daemon: terminate_runner
        // would signal it, so only check the unknown-agent path here.
        let gone = bring_down_agent_at(
            &base,
            Path::new("/proc"),
            "never-registered",
            Duration::ZERO,
            true,
            false,
        )
        .unwrap();
        assert!(!gone.was_registered);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn runner_identity_liveness_and_termination() {
        use std::os::unix::process::ExitStatusExt as _;
        let mut child = std::process::Command::new("sleep")
            .arg("10")
            .spawn()
            .expect("spawn runner stand-in");
        let pid = child.id() as i64;
        let started = pid_start_time_at(Path::new("/proc"), pid).unwrap().unwrap();
        let mut record = AgentRecord {
            runner_pid: Some(pid),
            runner_started_at: Some(started.clone()),
            runner_boot_id: Some(current_boot_id_at(Path::new("/proc")).unwrap()),
            ..AgentRecord::default()
        };
        assert!(runner_identity_alive_at(Path::new("/proc"), &record).unwrap());
        record.runner_started_at = Some(format!("{}9", started));
        assert!(!runner_identity_alive_at(Path::new("/proc"), &record).unwrap());
        record.runner_started_at = Some(started);
        let identity = record.runner_identity().unwrap();
        assert!(terminate_runner_identity_at(
            Path::new("/proc"),
            &identity,
            Duration::from_secs(2),
            None
        )
        .unwrap());
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
    }

    #[test]
    fn keeper_label_lookup_and_retire_guard() {
        let listed = serde_json::json!({"tabs": [
            {"label": "worker-1", "tab_id": "t-1"},
            {"label": KEEPER_LABEL, "tab_id": "t-keep"},
        ]});
        assert_eq!(
            find_labelled_id(&listed, "tabs", KEEPER_LABEL, "tab_id").as_deref(),
            Some("t-keep")
        );
        // The first labelled entry wins; a non-string id reads as absent.
        let non_string = serde_json::json!({"tabs": [
            {"label": KEEPER_LABEL, "tab_id": 7},
            {"label": KEEPER_LABEL, "tab_id": "t-keep"},
        ]});
        assert_eq!(
            find_labelled_id(&non_string, "tabs", KEEPER_LABEL, "tab_id"),
            None
        );
        assert_eq!(
            find_labelled_id(&listed, "missing", KEEPER_LABEL, "tab_id"),
            None
        );
        // Retire refuses to touch Herdr while an agent is registered.
        let base = fake_base("keeper");
        seed_record(&base, "worker-1");
        let outcome = keeper_retire_at(&base, false);
        assert_eq!(outcome.code, 0);
        assert_eq!(
            outcome.lines,
            ["[keeper] 1 agent(s) still registered — keeping it"]
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    const RESET_CREATED: &str = "2026-01-01T00:00:00Z";

    fn reset_row(name: &str) -> Value {
        serde_json::json!({
            "name": name, "harness": "codex", "backend": "tmux",
            "tmux_target": "s:1", "cwd": "/work", "model": null,
            "session_id": format!("{name}-session"), "status": "idle",
            "runner_pid": 12, "runner_started_at": null, "next_seq": 1,
            "created_at": RESET_CREATED, "last_turn_at": null,
            "mode": "headless", "presentation_pane": null,
            "codex_bypass_permissions": false, "harness_args": [],
        })
    }

    /// A row an old writer left: no backend, mode, pane, permission
    /// policy, harness arguments or runner start.
    fn old_reset_row(name: &str, target: &str) -> Value {
        let mut row = reset_row(name);
        row["tmux_target"] = serde_json::json!(target);
        for field in [
            "backend",
            "mode",
            "presentation_pane",
            "codex_bypass_permissions",
            "harness_args",
            "runner_started_at",
        ] {
            row.as_object_mut().unwrap().remove(field);
        }
        row
    }

    fn write_reset_registry(base: &Path, rows: &[Value]) {
        std::fs::write(
            base.join("registry.json"),
            serde_json::to_string(rows).unwrap(),
        )
        .unwrap();
    }

    fn reset_rows(base: &Path) -> Vec<Value> {
        serde_json::from_slice(&std::fs::read(base.join("registry.json")).unwrap()).unwrap()
    }

    fn reset_row_named<'a>(rows: &'a [Value], name: &str) -> &'a Value {
        rows.iter()
            .find(|row| row["name"] == name)
            .unwrap_or_else(|| panic!("no row for {name}: {rows:?}"))
    }

    fn plant_presentation(base: &Path, name: &str, target: &str, pane: &str) {
        let dir = base.join("state").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("presentation.json"),
            serde_json::to_string(&serde_json::json!({
                "name": name, "created_at": RESET_CREATED, "backend": "herdr",
                "tmux_target": target, "mode": "tui", "presentation_pane": pane,
            }))
            .unwrap(),
        )
        .unwrap();
    }

    fn reset_fifo(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: `name` is a valid NUL-terminated path; mkfifo only
        // creates the node.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");
    }

    /// On a thread, so a pipe regression fails a test in five seconds
    /// instead of hanging the suite under the registry lock.
    fn reset_without_hanging<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(work());
        });
        receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("reset must not wait on a pipe")
    }

    #[test]
    fn reset_keeps_the_canonical_rows_and_sidecars() {
        // #3038 worker-reset-registry-parity: the canonical reader's
        // rows, not a second reader's defaults. A genuinely old row
        // keeps the historical permission policy and the backend its
        // tab id proves, the tab shapes that prove nothing stay tmux,
        // an empty backend or mode falls back, and an unrelated old
        // row is not rewritten into a new policy either.
        let base = fake_base("reset-canonical");
        let mut empty = old_reset_row("empty", "wC:t3");
        empty["backend"] = serde_json::json!("");
        empty["mode"] = serde_json::json!("");
        write_reset_registry(
            &base,
            &[
                old_reset_row("worker", "wA:t1"),
                old_reset_row("other", "wB:t2"),
                old_reset_row("tx", "w1:tx"),
                old_reset_row("bare", "w1:t"),
                old_reset_row("extra", "w1:t1:x"),
                empty,
            ],
        );
        std::fs::create_dir_all(base.join("state/worker")).unwrap();
        std::fs::write(base.join("state/worker/transcript.log"), "before\n").unwrap();
        let result = reset_agent_context_at(&base, "worker").unwrap();
        assert_eq!(result.name, "worker");
        assert_eq!(
            result.previous_session_id.as_deref(),
            Some("worker-session")
        );
        assert_eq!(
            std::fs::read_to_string(base.join("state/worker/transcript.log")).unwrap(),
            "before\n=== CONTEXT RESET ===\n"
        );
        let rows = reset_rows(&base);
        let worker = reset_row_named(&rows, "worker");
        assert_eq!(worker["backend"], "herdr");
        assert_eq!(worker["mode"], "headless");
        assert_eq!(worker["codex_bypass_permissions"], true);
        assert_eq!(worker["session_id"], Value::Null);
        let other = reset_row_named(&rows, "other");
        assert_eq!(other["backend"], "herdr");
        assert_eq!(other["codex_bypass_permissions"], true);
        assert_eq!(other["session_id"], "other-session");
        for name in ["tx", "bare", "extra"] {
            assert_eq!(reset_row_named(&rows, name)["backend"], "tmux", "{name}");
        }
        let empty = reset_row_named(&rows, "empty");
        assert_eq!(empty["backend"], "herdr");
        assert_eq!(empty["mode"], "headless");
        for name in ["worker", "other"] {
            let saved: Value = serde_json::from_slice(
                &std::fs::read(base.join("state").join(name).join("permissions.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(saved["codex_bypass_permissions"], true, "{name}");
        }
        assert!(!base.join("state/worker/presentation.json").exists());
        let _ = std::fs::remove_dir_all(&base);

        // Sidecars a later legacy writer could resurrect do not survive
        // the save: a stale permission policy is rewritten from the
        // explicit row and a TUI presentation beside an explicit
        // headless row is removed.
        let base = fake_base("reset-stale-sidecars");
        let mut row = reset_row("worker");
        row["codex_bypass_permissions"] = serde_json::json!(true);
        write_reset_registry(&base, &[row]);
        plant_presentation(&base, "worker", "s:1", "wA:p1");
        std::fs::write(
            base.join("state/worker/permissions.json"),
            serde_json::to_string(&serde_json::json!({
                "name": "worker", "created_at": RESET_CREATED,
                "codex_bypass_permissions": false,
            }))
            .unwrap(),
        )
        .unwrap();
        reset_agent_context_at(&base, "worker").unwrap();
        let rows = reset_rows(&base);
        assert_eq!(rows[0]["backend"], "tmux");
        assert_eq!(rows[0]["mode"], "headless");
        assert_eq!(rows[0]["presentation_pane"], Value::Null);
        let saved: Value = serde_json::from_slice(
            &std::fs::read(base.join("state/worker/permissions.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(saved["codex_bypass_permissions"], true);
        assert!(!base.join("state/worker/presentation.json").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn reset_refuses_a_stripped_tui_and_preserves_an_unrelated_one() {
        // #3038: presentation.json exists because old writers drop the
        // backend, mode and pane. The stripped TUI the sidecar proves
        // is refused unchanged as the target, and resetting a good
        // worker publishes it whole again instead of an explicit
        // headless row no later load can recover the pane from.
        let base = fake_base("reset-stripped-tui");
        write_reset_registry(&base, &[old_reset_row("worker", "wT:t9")]);
        plant_presentation(&base, "worker", "wT:t9", "wA:p1");
        let before = std::fs::read(base.join("registry.json")).unwrap();
        let error = reset_agent_context_at(&base, "worker").unwrap_err();
        assert_eq!(error.code, "tui_reset_unsupported", "{error}");
        assert_eq!(std::fs::read(base.join("registry.json")).unwrap(), before);
        assert!(!base.join("state/worker/transcript.log").exists());
        let _ = std::fs::remove_dir_all(&base);

        let base = fake_base("reset-unrelated-tui");
        write_reset_registry(
            &base,
            &[reset_row("worker"), old_reset_row("other", "wT:t9")],
        );
        plant_presentation(&base, "other", "wT:t9", "wA:p1");
        reset_agent_context_at(&base, "worker").unwrap();
        let rows = reset_rows(&base);
        let other = reset_row_named(&rows, "other");
        assert_eq!(other["backend"], "herdr");
        assert_eq!(other["mode"], "tui");
        assert_eq!(other["presentation_pane"], "wA:p1");
        assert_eq!(other["session_id"], "other-session");
        assert!(base.join("state/other/presentation.json").is_file());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn reset_refuses_the_rows_the_canonical_reader_refuses() {
        // #3038: no marker and no save for a row, the target's or
        // another worker's, that the canonical reader cannot load, or
        // for a corrupt permission sidecar beside a row that omits it.
        for label in [
            "interactive",
            "args-string",
            "other-missing",
            "bypass-string",
            "next-seq-float",
            "status-null",
            "corrupt-permissions",
        ] {
            let base = fake_base(&format!("reset-invalid-{label}"));
            let mut row = reset_row("worker");
            match label {
                "interactive" => row["mode"] = serde_json::json!("interactive"),
                "args-string" => row["harness_args"] = serde_json::json!("--x"),
                "bypass-string" => {
                    row["codex_bypass_permissions"] = serde_json::json!("yes");
                }
                "next-seq-float" => row["next_seq"] = serde_json::json!(3.5),
                "status-null" => row["status"] = Value::Null,
                "corrupt-permissions" => {
                    row.as_object_mut()
                        .unwrap()
                        .remove("codex_bypass_permissions");
                    std::fs::create_dir_all(base.join("state/worker")).unwrap();
                    std::fs::write(base.join("state/worker/permissions.json"), "{corrupt").unwrap();
                }
                _ => {}
            }
            let rows = if label == "other-missing" {
                vec![row, serde_json::json!({"name": "other"})]
            } else {
                vec![row]
            };
            write_reset_registry(&base, &rows);
            let before = std::fs::read(base.join("registry.json")).unwrap();
            reset_agent_context_at(&base, "worker").unwrap_err();
            assert_eq!(
                std::fs::read(base.join("registry.json")).unwrap(),
                before,
                "{label}"
            );
            assert!(
                !base.join("state/worker/transcript.log").exists(),
                "{label}"
            );
            let _ = std::fs::remove_dir_all(&base);
        }
        let base = fake_base("reset-unknown");
        write_reset_registry(&base, &[reset_row("worker")]);
        let error = reset_agent_context_at(&base, "x").unwrap_err();
        assert_eq!(error.code, "unknown_agent");
        assert_eq!(error.message, "unknown agent 'x'");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn reset_coerces_scalars_deduplicates_and_rotates_muse() {
        // #3038: the canonical scalar rules, the last duplicate row as
        // the effective one, the sidecar-only boot identity, and a
        // fresh Muse session where Codex takes none.
        let base = fake_base("reset-scalars");
        let mut row = reset_row("worker");
        row["runner_started_at"] = serde_json::json!(555);
        row["next_seq"] = serde_json::json!("3");
        row["runner_pid"] = serde_json::json!("12");
        write_reset_registry(&base, &[row]);
        reset_agent_context_at(&base, "worker").unwrap();
        let rows = reset_rows(&base);
        assert_eq!(rows[0]["runner_started_at"], "555");
        assert_eq!(rows[0]["next_seq"], 3);
        assert_eq!(rows[0]["runner_pid"], 12);
        let _ = std::fs::remove_dir_all(&base);

        let base = fake_base("reset-duplicate-busy");
        let mut last = reset_row("worker");
        last["session_id"] = serde_json::json!("busy-session");
        last["status"] = serde_json::json!("busy");
        write_reset_registry(&base, &[reset_row("worker"), last]);
        let before = std::fs::read(base.join("registry.json")).unwrap();
        let error = reset_agent_context_at(&base, "worker").unwrap_err();
        assert_eq!(error.code, "agent_busy", "{error}");
        assert_eq!(std::fs::read(base.join("registry.json")).unwrap(), before);
        assert!(!base.join("state/worker/transcript.log").exists());
        let _ = std::fs::remove_dir_all(&base);

        let base = fake_base("reset-duplicate-idle");
        let mut first = reset_row("worker");
        first["status"] = serde_json::json!("busy");
        let mut last = reset_row("worker");
        last["session_id"] = serde_json::json!("last-session");
        write_reset_registry(&base, &[first, last]);
        let result = reset_agent_context_at(&base, "worker").unwrap();
        assert_eq!(result.previous_session_id.as_deref(), Some("last-session"));
        let rows = reset_rows(&base);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["session_id"], Value::Null);
        let _ = std::fs::remove_dir_all(&base);

        let base = fake_base("reset-boot-muse");
        let boot = "123e4567-e89b-42d3-a456-426614174000";
        let mut row = reset_row("worker");
        row["harness"] = serde_json::json!("muse");
        row["runner_started_at"] = serde_json::json!("555");
        write_reset_registry(&base, &[row]);
        std::fs::create_dir_all(base.join("state/worker")).unwrap();
        std::fs::write(
            base.join("state/worker/runner-identity.json"),
            serde_json::to_string(&serde_json::json!({
                "schema": "agentctl-headless-runner/v1", "name": "worker",
                "created_at": RESET_CREATED, "runner_pid": 12,
                "runner_started_at": "555", "runner_boot_id": boot,
            }))
            .unwrap(),
        )
        .unwrap();
        let result = reset_agent_context_at(&base, "worker").unwrap();
        assert_eq!(
            result.previous_session_id.as_deref(),
            Some("worker-session")
        );
        let record = read_registry_at(&base).unwrap()["worker"].clone();
        assert_eq!(record.runner_boot_id.as_deref(), Some(boot));
        let session = record.session_id.unwrap();
        assert_ne!(session, "worker-session");
        assert_eq!(session.len(), 36, "{session}");
        assert_eq!(session.as_bytes()[14], b'4', "{session}");
        assert!(
            matches!(session.as_bytes()[19], b'8' | b'9' | b'a' | b'b'),
            "{session}"
        );
        let text = std::fs::read_to_string(base.join("registry.json")).unwrap();
        assert!(
            !text.contains("runner_boot_id") && !text.contains(boot),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn reset_sees_a_claimed_turn_and_refuses_unreadable_queues() {
        // #3038: a daemon claims by renaming inbox to inflight before
        // it loads the record or marks it busy, so an idle row with a
        // claimed turn is busy here. Any .json entry counts in either
        // queue, a queue that cannot be listed is an error by name
        // rather than an empty one, and only a missing queue is empty.
        use std::os::unix::fs::PermissionsExt as _;
        for (label, queue, directory) in [
            ("inbox-json", "inbox", false),
            ("inflight-json", "inflight", false),
            ("inbox-dir", "inbox", true),
            ("inflight-dir", "inflight", true),
        ] {
            let base = fake_base(&format!("reset-{label}"));
            write_reset_registry(&base, &[reset_row("worker")]);
            let entry = base
                .join("state/worker")
                .join(queue)
                .join("000000000003.json");
            std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
            if directory {
                std::fs::create_dir_all(&entry).unwrap();
            } else {
                std::fs::write(&entry, "{}\n").unwrap();
            }
            let before = std::fs::read(base.join("registry.json")).unwrap();
            let error = reset_agent_context_at(&base, "worker").unwrap_err();
            assert_eq!(error.code, "agent_busy", "{label}: {error}");
            assert_eq!(
                std::fs::read(base.join("registry.json")).unwrap(),
                before,
                "{label}"
            );
            assert!(
                !base.join("state/worker/transcript.log").exists(),
                "{label}"
            );
            let _ = std::fs::remove_dir_all(&base);
        }
        for label in ["inbox-000", "inflight-000", "inbox-file", "inflight-file"] {
            let base = fake_base(&format!("reset-{label}"));
            write_reset_registry(&base, &[reset_row("worker")]);
            let queue = if label.starts_with("inbox") {
                "inbox"
            } else {
                "inflight"
            };
            let path = base.join("state/worker").join(queue);
            if label.ends_with("-000") {
                std::fs::create_dir_all(&path).unwrap();
                std::fs::write(path.join("000000000003.json"), "{}\n").unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
            } else {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, "not a queue\n").unwrap();
            }
            let before = std::fs::read(base.join("registry.json")).unwrap();
            let outcome = reset_agent_context_at(&base, "worker");
            if label.ends_with("-000") {
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let error = outcome.unwrap_err();
            assert_eq!(error.code, "registry_io", "{label}: {error}");
            assert!(
                error.message.contains(&path.display().to_string()),
                "{label}: {error}"
            );
            assert_eq!(
                std::fs::read(base.join("registry.json")).unwrap(),
                before,
                "{label}"
            );
            assert!(
                !base.join("state/worker/transcript.log").exists(),
                "{label}"
            );
            let _ = std::fs::remove_dir_all(&base);
        }
        // The busy-only status rule stays: every other recorded
        // status, an unknown one included, resets when both queues
        // are missing, and names no writer mints are no turn.
        for status in [
            "starting",
            "error",
            "quota_exhausted",
            "auth_error",
            "running",
        ] {
            let base = fake_base(&format!("reset-status-{status}"));
            let mut row = reset_row("worker");
            row["status"] = serde_json::json!(status);
            write_reset_registry(&base, &[row]);
            reset_agent_context_at(&base, "worker").unwrap();
            assert_eq!(reset_rows(&base)[0]["session_id"], Value::Null, "{status}");
            let _ = std::fs::remove_dir_all(&base);
        }
        let base = fake_base("reset-non-json");
        write_reset_registry(&base, &[reset_row("worker")]);
        for queue in ["inbox", "inflight"] {
            let dir = base.join("state/worker").join(queue);
            std::fs::create_dir_all(&dir).unwrap();
            for name in ["README", ".json", "000000000003.json.tmp"] {
                std::fs::write(dir.join(name), "{}\n").unwrap();
            }
        }
        reset_agent_context_at(&base, "worker").unwrap();
        assert_eq!(reset_rows(&base)[0]["session_id"], Value::Null);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn reset_appends_only_to_a_regular_transcript() {
        // #3038: the marker goes through a checked descriptor under
        // the registry lock. A pipe with a reader is refused by its
        // type rather than written into, a link's target is never
        // marked, a directory errors by name, and no refusal saves
        // the cleared session. The fixed registry temporary the old
        // top-level reset wrote is no longer a name anything takes.
        let base = fake_base("reset-transcript-fifo");
        write_reset_registry(&base, &[reset_row("worker")]);
        let transcript = base.join("state/worker/transcript.log");
        reset_fifo(&transcript);
        let _reader = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&transcript)
            .unwrap();
        let before = std::fs::read(base.join("registry.json")).unwrap();
        let held = base.clone();
        let error =
            reset_without_hanging(move || reset_agent_context_at(&held, "worker")).unwrap_err();
        assert_eq!(error.code, "registry_io", "{error}");
        assert!(
            error.message.contains(&transcript.display().to_string())
                && error.message.contains("not a regular file"),
            "{error}"
        );
        assert_eq!(std::fs::read(base.join("registry.json")).unwrap(), before);
        let _ = std::fs::remove_dir_all(&base);

        for label in ["link", "directory"] {
            let base = fake_base(&format!("reset-transcript-{label}"));
            write_reset_registry(&base, &[reset_row("worker")]);
            let transcript = base.join("state/worker/transcript.log");
            std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
            let outside = base.join("outside.log");
            std::fs::write(&outside, "outside\n").unwrap();
            if label == "link" {
                std::os::unix::fs::symlink(&outside, &transcript).unwrap();
            } else {
                std::fs::create_dir_all(&transcript).unwrap();
            }
            let before = std::fs::read(base.join("registry.json")).unwrap();
            let error = reset_agent_context_at(&base, "worker").unwrap_err();
            assert_eq!(error.code, "registry_io", "{label}: {error}");
            assert!(
                error.message.contains(&transcript.display().to_string()),
                "{label}: {error}"
            );
            assert_eq!(std::fs::read_to_string(&outside).unwrap(), "outside\n");
            assert_eq!(
                std::fs::read(base.join("registry.json")).unwrap(),
                before,
                "{label}"
            );
            let _ = std::fs::remove_dir_all(&base);
        }
        for label in ["link", "fifo"] {
            let base = fake_base(&format!("reset-tmp-{label}"));
            write_reset_registry(&base, &[reset_row("worker")]);
            let outside = base.join("outside.json");
            std::fs::write(&outside, "outside\n").unwrap();
            if label == "link" {
                std::os::unix::fs::symlink(&outside, base.join("registry.json.tmp")).unwrap();
            } else {
                reset_fifo(&base.join("registry.json.tmp"));
            }
            let held = base.clone();
            reset_without_hanging(move || reset_agent_context_at(&held, "worker")).unwrap();
            assert_eq!(std::fs::read_to_string(&outside).unwrap(), "outside\n");
            assert!(
                std::fs::symlink_metadata(base.join("registry.json"))
                    .unwrap()
                    .file_type()
                    .is_file(),
                "{label}"
            );
            assert_eq!(reset_rows(&base)[0]["session_id"], Value::Null, "{label}");
            let _ = std::fs::remove_dir_all(&base);
        }
    }
}
