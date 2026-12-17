//! Pacing telemetry day files and the reader that joins them to
//! delivery receipts (#3131 message-pacing).
//!
//! Watcher drains append one body-free row per judgement to
//! `pacing-telemetry/<UTC day>.jsonl` in the watch state directory,
//! in a directory of its own and pruned after [`RETENTION_DAYS`], as
//! the digest ledger is. The reader also reads the single
//! `pacing-telemetry.jsonl` earlier stack builds wrote beside it.
//!
//! The measurements are named for what they are. One held message is
//! judged again on every drain, so the reader groups rows by
//! registered recipient and message id before it counts anything,
//! and a row without that identity is unjoinable rather than guessed
//! at. Confirmed minus queued is the total queue delay, watcher
//! cadence and a busy pane included, so the report never calls it
//! pacing delay. Burst size is a rolling sixty seconds, because a
//! clock minute would split a real burst at an arbitrary boundary.
//! The rows carry no coalescing, refusal, or held-by reason, and the
//! reader invents none of them: only watcher-judged messages appear,
//! so this isn't total recipient traffic.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{Read as _, Seek, SeekFrom, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use agent_queue::queue::{load_message, validate_message_id, MessageState, QueueDirectories};
use serde_json::{json, Value};

/// The telemetry directory in the watch state directory.
const TELEMETRY_DIR: &str = "pacing-telemetry";
/// The single file earlier stack builds wrote, still read.
const LEGACY_FILE: &str = "pacing-telemetry.jsonl";
/// Days of telemetry kept, as the digest ledger keeps its rows.
const RETENTION_DAYS: i64 = 90;
/// The most one telemetry file may hold and still be read whole.
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Append one body-free telemetry row to its UTC day's file and prune
/// day files older than [`RETENTION_DAYS`]. Best effort by design,
/// as the reminder writer is: pacing bookkeeping must never hold a
/// prompt the drain already judged, so a directory that cannot be
/// made or written loses the row and nothing else. A last line a
/// crash tore is closed off first, and the row goes out in one
/// append write, since both watchers share this file. Nothing syncs,
/// unlike the digest ledger, because drains judge far more often
/// than digests send; a crash may lose the last rows, which the
/// reader's coverage counts can't see.
pub(crate) fn append_telemetry(directory: &Path, row: &Value, now: f64) {
    let directory = directory.join(TELEMETRY_DIR);
    if fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)
        .is_err()
    {
        return;
    }
    let day = now.div_euclid(86_400.0) as i64;
    let path = directory.join(format!("{}.jsonl", crate::chat_latency::day_string(day)));
    let Ok(mut file) = OpenOptions::new()
        .read(true)
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(&path)
    else {
        return;
    };
    let mut text = String::new();
    if file.metadata().is_ok_and(|metadata| metadata.len() > 0) {
        let mut last = [0_u8; 1];
        if file.seek(SeekFrom::End(-1)).is_ok()
            && file.read_exact(&mut last).is_ok()
            && last[0] != b'\n'
        {
            text.push('\n');
        }
    }
    text.push_str(&row.to_string());
    text.push('\n');
    // One write at the end of the file, whatever the read above left
    // the position at: the file was opened for append.
    if file.write_all(text.as_bytes()).is_err() {
        return;
    }
    drop(file);
    if let Ok(files) = fs::read_dir(&directory) {
        for file in files.flatten() {
            let old = file
                .file_name()
                .to_string_lossy()
                .strip_suffix(".jsonl")
                .and_then(crate::chat_latency::day_number)
                .is_some_and(|file_day| file_day < day - RETENTION_DAYS);
            if old {
                let _ = fs::remove_file(file.path());
            }
        }
    }
}

/// One judged message, folded from every row that judged it.
struct Message {
    sender: Option<String>,
    recipient: String,
    tier: String,
    queued_at: Option<f64>,
    judgements: u64,
    delayed_judgements: u64,
    first_held: Option<f64>,
    outcome: Option<&'static str>,
    confirmed_at: Option<f64>,
    gate: Option<String>,
}

/// What the reader couldn't use, counted rather than dropped.
#[derive(Default)]
struct Coverage {
    rows_read: u64,
    malformed_rows: u64,
    out_of_window_rows: u64,
    unjoinable_rows: u64,
    conflicting_messages: u64,
    conflicting_rows: u64,
    queue_problems: BTreeSet<String>,
    skipped_files: Vec<String>,
    day_files_outside_window: Vec<String>,
    unreadable_recipient_queues: BTreeSet<String>,
    files_read: Vec<String>,
}

fn finite(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|n| n.is_finite())
}

/// Read one private telemetry file whole, refusing a link, another
/// owner's file, a file anyone else can read, or an unbounded one.
/// A refusal names the file: a partial report would read as a quiet
/// team.
fn read_telemetry(path: &Path) -> Result<String, String> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?;
    // SAFETY: getuid takes no arguments and cannot fail.
    let uid = unsafe { libc::getuid() };
    if !metadata.is_file() || metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
        return Err(format!("unsafe pacing telemetry: {}", path.display()));
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(format!(
            "pacing telemetry {} is {} bytes, past the {MAX_FILE_BYTES}-byte read bound",
            path.display(),
            metadata.len()
        ));
    }
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    Ok(text)
}

/// Fold one telemetry file's rows into judged messages. Identity is
/// the registered recipient plus the message id; sender, tier, or a
/// stated queued time that disagrees across one identity's rows
/// marks the whole message conflicting, which excludes it from the
/// aggregates at the end.
fn fold(
    text: &str,
    from: f64,
    to: f64,
    messages: &mut BTreeMap<(String, String), Message>,
    conflicting: &mut BTreeSet<(String, String)>,
    coverage: &mut Coverage,
) {
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        coverage.rows_read += 1;
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            coverage.malformed_rows += 1;
            continue;
        };
        let Some(row) = row.as_object() else {
            coverage.malformed_rows += 1;
            continue;
        };
        let tier = row.get("tier").and_then(Value::as_str);
        let sender = match row.get("sender") {
            None | Some(Value::Null) => Some(None),
            // Real writers stamp an agent name, human@host or owner;
            // anything longer or carrying whitespace or controls is
            // a malformed row, not a sender to publish unbounded.
            Some(Value::String(name))
                if !name.is_empty()
                    && name.len() <= 128
                    && !name.chars().any(|c| c.is_whitespace() || c.is_control()) =>
            {
                Some(Some(name.clone()))
            }
            _ => None,
        };
        let queued_at = match row.get("queued_at") {
            None | Some(Value::Null) => Some(None),
            value => finite(value).map(Some),
        };
        let due = row.get("due").and_then(Value::as_bool);
        let delayed = row.get("delayed").and_then(Value::as_bool);
        let (Some(at), Some(tier), Some(sender), Some(queued_at), Some(due), Some(delayed)) = (
            finite(row.get("at")),
            tier.filter(|t| ["status", "update", "blocker", "owner"].contains(t)),
            sender,
            queued_at,
            due,
            delayed,
        ) else {
            coverage.malformed_rows += 1;
            continue;
        };
        if due == delayed {
            coverage.malformed_rows += 1;
            continue;
        }
        if !(from..=to).contains(&at) {
            coverage.out_of_window_rows += 1;
            continue;
        }
        let recipient = row
            .get("recipient")
            .and_then(Value::as_str)
            .filter(|name| agent_queue::registry::is_agent_name(name));
        let message_id = row
            .get("message_id")
            .and_then(Value::as_str)
            .filter(|id| validate_message_id(id).is_ok());
        let (Some(recipient), Some(message_id)) = (recipient, message_id) else {
            // Older rows carry no identity, and a path isn't one
            // either. Guessing would join a held
            // judgement to somebody else's receipt.
            coverage.unjoinable_rows += 1;
            continue;
        };
        let key = (recipient.to_owned(), message_id.to_owned());
        match messages.get_mut(&key) {
            None => {
                messages.insert(
                    key,
                    Message {
                        sender,
                        recipient: recipient.to_owned(),
                        tier: tier.to_owned(),
                        queued_at,
                        judgements: 1,
                        delayed_judgements: u64::from(delayed),
                        first_held: delayed.then_some(at),
                        outcome: None,
                        confirmed_at: None,
                        gate: row
                            .get("gate")
                            .and_then(Value::as_str)
                            .filter(|g| ["quiet", "cap"].contains(g))
                            .map(str::to_owned),
                    },
                );
            }
            Some(message) => {
                if message.sender != sender
                    || message.tier != tier
                    || matches!((message.queued_at, queued_at), (Some(a), Some(b)) if a != b)
                {
                    conflicting.insert(key);
                }
                message.queued_at = message.queued_at.or(queued_at);
                if let Some(gate) = row
                    .get("gate")
                    .and_then(Value::as_str)
                    .filter(|g| ["quiet", "cap"].contains(g))
                {
                    message.gate = Some(gate.to_owned());
                }
                message.judgements += 1;
                message.delayed_judgements += u64::from(delayed);
                if delayed {
                    message.first_held = Some(message.first_held.map_or(at, |first| first.min(at)));
                }
            }
        }
    }
}

fn state_name(state: MessageState) -> &'static str {
    match state {
        MessageState::Pending => "pending",
        MessageState::Inflight => "inflight",
        MessageState::Processed => "delivered",
        MessageState::Failed => "failed",
        MessageState::Cancelled => "cancelled",
    }
}

/// One directory's entry names, sorted. Only an absent directory is
/// empty: a link, a file, an unlistable directory or a failed entry
/// is an error naming the path, never a shorter listing.
fn list_directory(path: &Path) -> Result<Vec<String>, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Ok(_) => return Err(format!("{} is not a plain directory", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("cannot inspect {}: {error}", path.display())),
    }
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("cannot list {}: {error}", path.display())),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry
            .map_err(|error| format!("cannot list an entry of {}: {error}", path.display()))?;
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

/// Whether `path` stands there. Only `NotFound` is absence; an
/// unsearchable directory says so instead of reading as empty.
fn present(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("cannot inspect {}: {error}", path.display())),
    }
}

/// Every copy of `message_id` in one queue: the six item lanes, plus
/// the dated `failed-archive-*/` directories `failed ack` moves
/// acknowledged failures into, as `agentctl receipt` searches them.
/// The reader looks in all of them whatever it already found, since
/// a second copy is exactly what makes an id ambiguous. Any
/// validation, listing or inspection error comes back as a problem
/// beside whatever was found, so the caller can refuse a definite
/// outcome from a partial search.
fn search_queue(queue: &Path, message_id: &str) -> (Vec<(MessageState, PathBuf)>, Vec<String>) {
    let mut found = Vec::new();
    let mut problems = Vec::new();
    if let Err(error) = agent_queue::queue::validate_existing_queue(queue) {
        problems.push(error.to_string());
        return (found, problems);
    }
    let filename = format!("{message_id}.json");
    let mut lanes: Vec<(PathBuf, MessageState)> = QueueDirectories::new(queue)
        .states()
        .into_iter()
        .map(|(directory, state)| (directory.to_path_buf(), state))
        .collect();
    match list_directory(queue) {
        Ok(names) => {
            for name in names.iter().filter(|n| n.starts_with("failed-archive-")) {
                let directory = queue.join(name);
                match fs::symlink_metadata(&directory) {
                    Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {
                        lanes.push((directory, MessageState::Failed));
                    }
                    Ok(_) => {
                        problems.push(format!("{} is not a plain directory", directory.display()))
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        problems.push(format!("cannot inspect {}: {error}", directory.display()));
                    }
                }
            }
        }
        Err(problem) => problems.push(problem),
    }
    for (directory, state) in lanes {
        let path = directory.join(&filename);
        match present(&path) {
            Ok(true) => found.push((state, path)),
            Ok(false) => {}
            Err(problem) => problems.push(problem),
        }
    }
    (found, problems)
}

/// The queued time a queue document proves for this message, when
/// the document is this message at all: it must load, name the id,
/// name this recipient when it carries `recipient_agent`, and agree
/// on a stated queued time. Every state faces the same bar, so a
/// corrupt pending copy isn't a clean pending.
fn proved_queued(
    message: &Message,
    message_id: &str,
    path: &Path,
) -> Option<(serde_json::Map<String, Value>, Option<f64>)> {
    let document = load_message(path).ok()?;
    if document.get("id").and_then(Value::as_str) != Some(message_id) {
        return None;
    }
    match document.get("recipient_agent") {
        None | Some(Value::Null) => {}
        Some(value) if value.as_str() == Some(message.recipient.as_str()) => {}
        _ => return None,
    }
    let queued = match document.get("queued_at") {
        None | Some(Value::Null) => None,
        value => Some(finite(value)?),
    };
    if matches!((message.queued_at, queued), (Some(a), Some(b)) if a != b) {
        return None;
    }
    Some((document, queued))
}

/// Join one held message to its receipt. The live queue and every
/// archived generation of the same name are candidates, and a
/// message id found in more than one place — a caller-chosen id
/// reused after a stop, say — reads as ambiguous rather than
/// picking the copy that flatters the delay. A search that couldn't
/// see everything, whether the archive census had problems, the
/// live queue couldn't be located, or a queue couldn't be searched
/// whole, reads as uncertain unless two copies already prove
/// ambiguity: a sole archived copy mustn't read as delivered while
/// a live duplicate might exist. A processed copy also confirms no
/// earlier than the first held judgement in the window, and only
/// identity and time fields are ever read out of a queue document,
/// never its text.
fn join(
    registry: &Path,
    archives: &BTreeMap<String, Vec<PathBuf>>,
    archive_problems: &[String],
    message_id: &str,
    message: &mut Message,
    coverage: &mut Coverage,
) {
    let mut queues = Vec::new();
    let mut incomplete = !archive_problems.is_empty();
    match agent_queue::registry::directory(registry, &message.recipient) {
        Ok(directory) => queues.push(directory.join("queue")),
        Err(_) => {
            incomplete = true;
            coverage
                .unreadable_recipient_queues
                .insert(message.recipient.clone());
        }
    }
    if let Some(archived) = archives.get(&message.recipient) {
        queues.extend(archived.iter().cloned());
    }
    let mut found: Vec<(MessageState, PathBuf)> = Vec::new();
    for queue in &queues {
        let (copies, problems) = search_queue(queue, message_id);
        found.extend(copies);
        if !problems.is_empty() {
            incomplete = true;
            coverage.queue_problems.extend(problems);
        }
    }
    let outcome = if found.len() > 1 {
        "ambiguous"
    } else if incomplete {
        "uncertain"
    } else {
        match found.as_slice() {
            [] => "missing",
            [(state, path)] => match proved_queued(message, message_id, path) {
                None => "invalid_receipt",
                Some((_, queued)) if *state != MessageState::Processed => {
                    message.queued_at = message.queued_at.or(queued);
                    state_name(*state)
                }
                Some((document, queued)) => {
                    let confirmed = {
                        finite(document.get("confirmed_at")).filter(|confirmed| {
                            !message.first_held.is_some_and(|held| *confirmed < held)
                                && !message
                                    .queued_at
                                    .or(queued)
                                    .is_some_and(|queued| *confirmed < queued)
                        })
                    };
                    match confirmed {
                        Some(confirmed) => {
                            message.confirmed_at = Some(confirmed);
                            message.queued_at = message.queued_at.or(queued);
                            "delivered"
                        }
                        None => "invalid_receipt",
                    }
                }
            },
            _ => unreachable!("two copies are ambiguous above"),
        }
    };
    message.outcome = Some(outcome);
}

/// Count, mean, median, p95 and max of `values`, by nearest rank.
fn stats(mut values: Vec<f64>) -> Value {
    if values.is_empty() {
        return json!({"count": 0, "mean": null, "median": null, "p95": null, "max": null});
    }
    values.sort_by(f64::total_cmp);
    let rank = |p: f64| values[((p * values.len() as f64).ceil() as usize).saturating_sub(1)];
    json!({
        "count": values.len(),
        "mean": values.iter().sum::<f64>() / values.len() as f64,
        "median": rank(0.5),
        "p95": rank(0.95),
        "max": values[values.len() - 1],
    })
}

/// The most times falling in any rolling sixty seconds, `[t, t+60)`.
fn burst_60s(mut times: Vec<f64>) -> usize {
    times.sort_by(f64::total_cmp);
    let mut best = 0;
    let mut end = 0;
    for start in 0..times.len() {
        end = end.max(start);
        while end < times.len() && times[end] < times[start] + 60.0 {
            end += 1;
        }
        best = best.max(end - start);
    }
    best
}

/// One aggregate row over `messages`: distinct messages first, the
/// judgement counts beside them, and delays only over held messages
/// a valid receipt actually joined.
fn aggregate(messages: &[&Message]) -> Value {
    let held: Vec<&&Message> = messages
        .iter()
        .filter(|message| message.first_held.is_some())
        .collect();
    let mut outcomes = BTreeMap::new();
    for name in [
        "delivered",
        "pending",
        "inflight",
        "failed",
        "cancelled",
        "missing",
        "ambiguous",
        "invalid_receipt",
        "uncertain",
    ] {
        outcomes.insert(name, 0_u64);
    }
    for message in &held {
        if let Some(outcome) = message.outcome {
            *outcomes.get_mut(outcome).expect("a named outcome") += 1;
        }
    }
    let delivered: Vec<&&Message> = held
        .iter()
        .filter(|message| message.confirmed_at.is_some())
        .copied()
        .collect();
    json!({
        "judged_messages": messages.len(),
        "held_messages": held.len(),
        "judgements": messages.iter().map(|m| m.judgements).sum::<u64>(),
        "delayed_judgements": messages.iter().map(|m| m.delayed_judgements).sum::<u64>(),
        "delivered_held_messages": delivered.len(),
        "held_outcomes": outcomes,
        // Total queue delay: watcher cadence, a busy pane and pacing
        // together, which these rows can't separate.
        "queue_delay_seconds": stats(delivered.iter().filter_map(|m| {
            Some(m.confirmed_at? - m.queued_at?)
        }).collect()),
        "first_held_in_window_to_confirmed_seconds": stats(delivered.iter().filter_map(|m| {
            Some(m.confirmed_at? - m.first_held?)
        }).collect()),
        "judged_queued_burst_60s_max": burst_60s(
            messages.iter().filter_map(|m| m.queued_at).collect()),
        "delivered_held_burst_60s_max": burst_60s(
            delivered.iter().filter_map(|m| m.confirmed_at).collect()),
    })
}

fn with_identity(mut row: Value, fields: Value) -> Value {
    if let (Some(row), Some(fields)) = (row.as_object_mut(), fields.as_object()) {
        for (key, value) in fields {
            row.insert(key.clone(), value.clone());
        }
    }
    row
}

/// The pacing report for `registry` over the last `days` days of
/// judgements in `state_dir`, as of `now` (schema
/// `agentctl-pacing/v1`). Read-only: no file is created, pruned, or
/// locked, so a drain appending meanwhile shows on the next read. A
/// state directory with no telemetry yet reports empty rather than
/// failing, and a telemetry file that can't be read whole is an
/// error naming it.
///
/// # Errors
///
/// `registry` isn't a directory, the telemetry directory can't be
/// listed whole, or a telemetry file in the window can't be read
/// safely and whole. Only absence is empty.
pub fn report(registry: &Path, state_dir: &Path, days: u64, now: f64) -> Result<Value, String> {
    if !registry.is_dir() {
        return Err(format!(
            "pacing needs a registry directory, and {} isn't one",
            registry.display()
        ));
    }
    let from = now - days as f64 * 86_400.0;
    let mut coverage = Coverage::default();
    let mut messages = BTreeMap::new();
    let mut conflicting = BTreeSet::new();
    // Day files that can hold a row in the window, then the legacy
    // single file, whose rows the window filter judges one by one.
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let directory = state_dir.join(TELEMETRY_DIR);
    // Only an absent directory is empty. An unlistable one fails the
    // report naming it, because a partial report would read as a
    // quiet team, and a name that isn't a real day file is listed as
    // skipped rather than vanishing.
    for name in list_directory(&directory)? {
        let shown = format!("{TELEMETRY_DIR}/{name}");
        match name
            .strip_suffix(".jsonl")
            .and_then(crate::chat_latency::day_number)
        {
            Some(day)
                if day >= from.div_euclid(86_400.0) as i64
                    && day <= now.div_euclid(86_400.0) as i64 =>
            {
                files.push((shown, directory.join(&name)));
            }
            Some(_) => coverage.day_files_outside_window.push(shown),
            None => coverage.skipped_files.push(shown),
        }
    }
    let legacy = state_dir.join(LEGACY_FILE);
    if present(&legacy)? {
        files.push((LEGACY_FILE.to_owned(), legacy));
    }
    for (shown, path) in files {
        fold(
            &read_telemetry(&path)?,
            from,
            now,
            &mut messages,
            &mut conflicting,
            &mut coverage,
        );
        coverage.files_read.push(shown);
    }
    coverage.conflicting_messages = conflicting.len() as u64;
    for key in &conflicting {
        if let Some(message) = messages.remove(key) {
            coverage.conflicting_rows += message.judgements;
        }
    }
    let (archives, archive_problems) = crate::lineage::archived_queues(registry);
    for ((_, message_id), message) in &mut messages {
        if message.first_held.is_some() {
            join(
                registry,
                &archives,
                &archive_problems,
                message_id,
                message,
                &mut coverage,
            );
        }
    }
    let all: Vec<&Message> = messages.values().collect();
    let mut groups: BTreeMap<(Option<String>, String, String), Vec<&Message>> = BTreeMap::new();
    let mut recipients: BTreeMap<String, Vec<&Message>> = BTreeMap::new();
    for message in &all {
        groups
            .entry((
                message.sender.clone(),
                message.recipient.clone(),
                message.tier.clone(),
            ))
            .or_default()
            .push(message);
        recipients
            .entry(message.recipient.clone())
            .or_default()
            .push(message);
    }
    Ok(json!({
        "schema": "agentctl-pacing/v1",
        "registry": registry,
        "state_dir": state_dir,
        "window": {"days": days, "from": from, "to": now},
        "coverage": {
            "files_read": coverage.files_read,
            "rows_read": coverage.rows_read,
            "malformed_rows": coverage.malformed_rows,
            "out_of_window_rows": coverage.out_of_window_rows,
            "unjoinable_rows": coverage.unjoinable_rows,
            "conflicting_messages": coverage.conflicting_messages,
            "conflicting_rows": coverage.conflicting_rows,
            "skipped_files": coverage.skipped_files,
            "day_files_outside_window": coverage.day_files_outside_window,
            "archive_problems": archive_problems,
            "tier0_gates": {"quiet": all.iter().filter(|m| m.gate.as_deref() == Some("quiet")).count(),
                            "cap": all.iter().filter(|m| m.gate.as_deref() == Some("cap")).count()},
            "queue_problems": coverage.queue_problems,
            "delivered_held_without_queued_time": all.iter().filter(|m| m.confirmed_at.is_some() && m.queued_at.is_none()).count(),
            "unreadable_recipient_queues": coverage.unreadable_recipient_queues,
            "judged_messages": all.len(),
            "held_messages": all.iter().filter(|m| m.first_held.is_some()).count(),
            "delivered_held_messages": all.iter().filter(|m| m.confirmed_at.is_some()).count(),
        },
        "groups": groups.iter().map(|((sender, recipient, tier), messages)| {
            with_identity(aggregate(messages), json!({
                "sender": sender, "recipient": recipient, "tier": tier,
            }))
        }).collect::<Vec<_>>(),
        "recipients": recipients.iter().map(|(recipient, messages)| {
            with_identity(aggregate(messages), json!({"recipient": recipient}))
        }).collect::<Vec<_>>(),
        "notes": [
            "only watcher-judged messages appear, so this isn't total recipient traffic: synchronous sends, manual drains, stranded recovery and the failed-message digest write no row",
            "queue_delay_seconds is total queue delay, watcher cadence and a busy pane included; these rows can't separate the part pacing caused, and first_held_in_window_to_confirmed_seconds has the same limit after a prompt comes due",
            "a delayed row doesn't say whether recipient spacing or sender cooldown held it, and the rows carry no coalescing or refusal, so the report claims none of them",
            "rows without a valid recipient and message id count as unjoinable; a row from an early stack build that named a harness joins only a lane actually registered under that name, and otherwise reads as missing",
            "the window filters judgements before folding, so a message held before the window and judged due inside it doesn't count as held, and first_held_in_window_to_confirmed_seconds starts at the first held judgement the window saw; out_of_window_rows covers only the files read, while day files outside the window are listed unread in coverage",
            "a held outcome is uncertain when the archive census or a queue search couldn't see everything, and ambiguous only when two copies prove it; the reader takes no lock, so a message moving between lanes during the scan can still read as transiently ambiguous or missing, as agentctl receipt can",
            "rename aliases aren't resolved, so rows judged under a lane's old name read as missing after a rename; percentiles take the nearest rank, so the median of 1 through 20 is 10",
        ],
    }))
}

/// Every telemetry row under `state_dir`'s day files, for tests.
#[cfg(test)]
pub(crate) fn telemetry_rows(state_dir: &Path) -> Vec<Value> {
    let mut rows = Vec::new();
    if let Ok(entries) = fs::read_dir(state_dir.join(TELEMETRY_DIR)) {
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            rows.extend(
                fs::read_to_string(path)
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap()),
            );
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "agentctl-pacing-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&root).unwrap();
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
            Self { root }
        }
        fn registry(&self) -> PathBuf {
            let registry = self.root.join("registry");
            fs::create_dir_all(&registry).unwrap();
            registry
        }
        fn state(&self) -> PathBuf {
            self.root.join("agent-watch")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn write_private(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        // Queue validation wants private directories, as production
        // makes them.
        let mut parent = path.parent();
        while let Some(directory) = parent.filter(|d| *d != std::env::temp_dir()) {
            let _ = fs::set_permissions(directory, fs::Permissions::from_mode(0o700));
            parent = directory.parent();
        }
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn row(
        id: &str,
        sender: &str,
        recipient: &str,
        tier: &str,
        queued: f64,
        at: f64,
        delayed: bool,
    ) -> String {
        json!({"message_id": id, "queued_at": queued, "sender": sender,
               "recipient": recipient, "tier": tier, "due": !delayed,
               "delayed": delayed, "at": at})
        .to_string()
    }

    fn queue_doc(queue: &Path, lane: &str, id: &str, document: Value) {
        write_private(
            &queue.join(lane).join(format!("{id}.json")),
            &document.to_string(),
        );
    }

    fn find<'a>(rows: &'a Value, key: &str, value: &str) -> &'a Value {
        rows.as_array()
            .unwrap()
            .iter()
            .find(|row| row[key] == value)
            .unwrap_or_else(|| panic!("no {value} in {rows}"))
    }

    #[test]
    fn the_reader_joins_held_messages_once_and_names_what_it_cant_use() {
        let fixture = Fixture::new();
        let registry = fixture.registry();
        let state = fixture.state();
        let now = 1_797_500_000.0;
        let mut rows = vec![
            // One held message judged three times, plus two queued
            // inside the same rolling minute from another sender.
            row(
                "m1",
                "lane",
                "worker",
                "update",
                now - 300.0,
                now - 240.0,
                true,
            ),
            row(
                "m1",
                "lane",
                "worker",
                "update",
                now - 300.0,
                now - 180.0,
                true,
            ),
            row(
                "m1",
                "lane",
                "worker",
                "update",
                now - 300.0,
                now - 120.0,
                false,
            ),
            row(
                "m2",
                "lane",
                "worker",
                "update",
                now - 270.0,
                now - 240.0,
                false,
            ),
            row(
                "m3",
                "other",
                "worker",
                "update",
                now - 245.0,
                now - 240.0,
                false,
            ),
            row(
                "p1",
                "lane",
                "worker",
                "update",
                now - 5000.0,
                now - 4900.0,
                true,
            ),
            row(
                "x1",
                "lane",
                "worker",
                "update",
                now - 4000.0,
                now - 3900.0,
                true,
            ),
            row(
                "a1",
                "lane",
                "worker",
                "update",
                now - 3000.0,
                now - 2900.0,
                true,
            ),
            row(
                "i1",
                "lane",
                "worker",
                "update",
                now - 2000.0,
                now - 1900.0,
                true,
            ),
            row(
                "old1",
                "lane",
                "old-lane",
                "blocker",
                now - 1000.0,
                now - 900.0,
                true,
            ),
            // The same identity can't have two senders.
            row(
                "c1",
                "lane",
                "worker",
                "update",
                now - 8000.0,
                now - 7900.0,
                true,
            ),
            row(
                "c1",
                "other",
                "worker",
                "update",
                now - 8000.0,
                now - 7800.0,
                true,
            ),
            // An older row without identity, a path for a recipient,
            // a torn line, and a row outside the window.
            json!({"sender": "lane", "recipient": "worker", "tier": "update",
                   "due": false, "delayed": true, "at": now - 100.0})
            .to_string(),
            row(
                "z1",
                "lane",
                "../worker",
                "update",
                now - 100.0,
                now - 90.0,
                true,
            ),
            "{\"message_id\":".to_owned(),
            row(
                "w1",
                "lane",
                "worker",
                "update",
                now - 900_000.0,
                now - 900_000.0,
                true,
            ),
        ];
        rows.push(String::new());
        let day = crate::chat_latency::day_string(now.div_euclid(86_400.0) as i64);
        write_private(
            &state.join(TELEMETRY_DIR).join(format!("{day}.jsonl")),
            &rows.join("\n"),
        );
        // The legacy single file still reads.
        write_private(
            &state.join(LEGACY_FILE),
            &format!(
                "{}\n",
                row(
                    "leg1",
                    "lane",
                    "worker",
                    "blocker",
                    now - 6000.0,
                    now - 5900.0,
                    false
                )
            ),
        );
        let worker = registry.join("agents/worker/queue");
        queue_doc(
            &worker,
            "processed",
            "m1",
            json!({"id": "m1", "text": "SECRET-BODY",
            "queued_at": now - 300.0, "confirmed_at": now - 60.0}),
        );
        queue_doc(&worker, "inbox", "p1", json!({"id": "p1", "text": "x"}));
        queue_doc(
            &worker,
            "processed",
            "a1",
            json!({"id": "a1", "text": "x",
            "confirmed_at": now - 2800.0}),
        );
        // Confirmed before the drain held it: not this message's receipt.
        queue_doc(
            &worker,
            "processed",
            "i1",
            json!({"id": "i1", "text": "x",
            "confirmed_at": now - 1950.0}),
        );
        for (archive, name) in [("worker-old", "worker"), ("old-lane-1", "old-lane")] {
            write_private(
                &registry.join("archive").join(archive).join("agent.json"),
                &json!({"name": name, "token": "t1"}).to_string(),
            );
        }
        queue_doc(
            &registry.join("archive/worker-old/queue"),
            "processed",
            "a1",
            json!({"id": "a1", "text": "x", "confirmed_at": now - 2800.0}),
        );
        queue_doc(
            &registry.join("archive/old-lane-1/queue"),
            "processed",
            "old1",
            json!({"id": "old1", "text": "x", "queued_at": now - 1000.0,
                   "confirmed_at": now - 800.0}),
        );

        let report = report(&registry, &state, 7, now).unwrap();

        assert!(!report.to_string().contains("SECRET-BODY"), "{report}");
        let coverage = &report["coverage"];
        assert_eq!(coverage["malformed_rows"], 1, "{report}");
        assert_eq!(coverage["unjoinable_rows"], 2, "{report}");
        assert_eq!(coverage["conflicting_messages"], 1, "{report}");
        assert_eq!(coverage["conflicting_rows"], 2, "{report}");
        assert_eq!(coverage["out_of_window_rows"], 1, "{report}");
        assert_eq!(coverage["files_read"].as_array().unwrap().len(), 2);
        let worker_row = find(&report["recipients"], "recipient", "worker");
        assert_eq!(worker_row["held_messages"], 5, "{worker_row}");
        assert_eq!(worker_row["delayed_judgements"], 6, "{worker_row}");
        assert_eq!(worker_row["held_outcomes"]["delivered"], 1);
        assert_eq!(worker_row["held_outcomes"]["pending"], 1);
        assert_eq!(worker_row["held_outcomes"]["missing"], 1);
        assert_eq!(worker_row["held_outcomes"]["ambiguous"], 1);
        assert_eq!(worker_row["held_outcomes"]["invalid_receipt"], 1);
        assert_eq!(worker_row["queue_delay_seconds"]["median"], 240.0);
        assert_eq!(
            worker_row["first_held_in_window_to_confirmed_seconds"]["median"],
            180.0
        );
        // Three judged messages queued inside one rolling minute
        // across senders; the lane group alone sees two.
        assert_eq!(worker_row["judged_queued_burst_60s_max"], 3, "{worker_row}");
        let lane = report["groups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["sender"] == "lane" && g["recipient"] == "worker" && g["tier"] == "update")
            .unwrap();
        assert_eq!(lane["judged_queued_burst_60s_max"], 2, "{lane}");
        assert_eq!(lane["judged_messages"], 6, "{lane}");
        let old = find(&report["recipients"], "recipient", "old-lane");
        assert_eq!(old["delivered_held_messages"], 1, "{old}");
        assert_eq!(old["queue_delay_seconds"]["max"], 200.0);
    }

    #[test]
    fn day_files_close_a_torn_line_and_prune_past_retention() {
        let fixture = Fixture::new();
        let state = fixture.state();
        let now: f64 = 1_797_500_000.0;
        let day = now.div_euclid(86_400.0) as i64;
        let name = |day: i64| format!("{}.jsonl", crate::chat_latency::day_string(day));
        write_private(&state.join(TELEMETRY_DIR).join(name(day)), "{\"torn\":");
        write_private(&state.join(TELEMETRY_DIR).join(name(day - 91)), "{}\n");
        write_private(&state.join(TELEMETRY_DIR).join(name(day - 90)), "{}\n");
        write_private(&state.join(TELEMETRY_DIR).join("notes.txt"), "keep\n");

        append_telemetry(&state, &json!({"message_id": "m1", "at": now}), now);

        let text = fs::read_to_string(state.join(TELEMETRY_DIR).join(name(day))).unwrap();
        assert_eq!(text.lines().count(), 2, "{text}");
        assert!(serde_json::from_str::<Value>(text.lines().nth(1).unwrap()).is_ok());
        assert!(!state.join(TELEMETRY_DIR).join(name(day - 91)).exists());
        assert!(state.join(TELEMETRY_DIR).join(name(day - 90)).exists());
        assert!(state.join(TELEMETRY_DIR).join("notes.txt").exists());
    }

    #[test]
    fn an_empty_state_reports_empty_and_a_missing_registry_refuses() {
        let fixture = Fixture::new();
        let report = report(&fixture.registry(), &fixture.state(), 7, 1_797_500_000.0).unwrap();
        assert_eq!(report["coverage"]["judged_messages"], 0);
        assert_eq!(report["groups"].as_array().unwrap().len(), 0);
        assert!(super::report(&fixture.root.join("nope"), &fixture.state(), 7, 0.0).is_err());
    }

    #[test]
    fn bursts_roll_and_percentiles_take_the_nearest_rank() {
        // 59 and 61 share no clock minute with 0, but the rolling
        // window starting at 59 holds both of them and 100.
        assert_eq!(burst_60s(vec![0.0, 59.0, 61.0, 100.0]), 3);
        assert_eq!(burst_60s(vec![0.0, 60.0]), 1);
        let stats = stats((1..=20).map(|n| n as f64).collect());
        assert_eq!(stats["median"], 10.0);
        assert_eq!(stats["p95"], 19.0);
        assert_eq!(stats["max"], 20.0);
    }

    #[test]
    fn archives_acknowledged_failures_and_corrupt_copies_read_honestly() {
        let fixture = Fixture::new();
        let registry = fixture.registry();
        let state = fixture.state();
        let now: f64 = 1_797_500_000.0;
        let rows = [
            row(
                "m1",
                "lane",
                "worker",
                "update",
                now - 300.0,
                now - 240.0,
                true,
            ),
            row(
                "f1",
                "lane",
                "worker",
                "update",
                now - 2000.0,
                now - 1900.0,
                true,
            ),
            row(
                "bad1",
                "lane",
                "worker",
                "update",
                now - 3000.0,
                now - 2900.0,
                true,
            ),
            row(
                "v2",
                "lane",
                "worker",
                "update",
                now - 4000.0,
                now - 3900.0,
                true,
            ),
            row(
                "s1",
                "lane",
                "worker",
                "update",
                now - 5000.0,
                now - 4900.0,
                true,
            ),
        ];
        let day = crate::chat_latency::day_string(now.div_euclid(86_400.0) as i64);
        write_private(
            &state.join(TELEMETRY_DIR).join(format!("{day}.jsonl")),
            &rows.join("\n"),
        );
        write_private(&state.join(TELEMETRY_DIR).join("2026-02-31.jsonl"), "{}\n");
        let worker = registry.join("agents/worker/queue");
        queue_doc(
            &worker,
            "processed",
            "m1",
            json!({"id": "m1", "text": "x",
            "queued_at": now - 300.0, "confirmed_at": now - 60.0}),
        );
        // failed ack moved this one into a dated archive, as routine.
        queue_doc(
            &worker,
            "failed-archive-2026-12-16",
            "f1",
            json!({"id": "f1", "text": "x", "queued_at": now - 2000.0}),
        );
        write_private(&worker.join("inbox/bad1.json"), "{\"id\":");
        queue_doc(&worker, "inbox.v2", "v2", json!({"id": "v2", "text": "x"}));
        // A stray copy stamped for another recipient proves nothing.
        queue_doc(
            &worker,
            "inbox",
            "s1",
            json!({"id": "s1", "text": "x", "recipient_agent": "other"}),
        );
        // None of these is a generation: no record, a diagnostic
        // suffix, and a diagnostic lifecycle. Their copies of m1
        // must not manufacture ambiguity or coverage problems.
        fs::create_dir_all(registry.join("archive/recordless/queue")).unwrap();
        for (archive, record) in [
            (
                "worker-x-adopt-failed",
                json!({"name": "worker", "token": "t"}),
            ),
            (
                "worker-y",
                json!({"name": "worker", "token": "t", "lifecycle": "adopt_failed"}),
            ),
        ] {
            write_private(
                &registry.join("archive").join(archive).join("agent.json"),
                &record.to_string(),
            );
            queue_doc(
                &registry.join("archive").join(archive).join("queue"),
                "processed",
                "m1",
                json!({"id": "m1", "text": "x", "confirmed_at": now - 60.0}),
            );
        }

        let report = report(&registry, &state, 7, now).unwrap();

        assert_eq!(
            report["coverage"]["archive_problems"]
                .as_array()
                .unwrap()
                .len(),
            0,
            "{report}"
        );
        assert_eq!(
            report["coverage"]["skipped_files"],
            json!(["pacing-telemetry/2026-02-31.jsonl"])
        );
        let worker_row = find(&report["recipients"], "recipient", "worker");
        assert_eq!(worker_row["held_outcomes"]["delivered"], 1, "{worker_row}");
        assert_eq!(worker_row["held_outcomes"]["failed"], 1, "{worker_row}");
        assert_eq!(worker_row["held_outcomes"]["pending"], 1, "{worker_row}");
        assert_eq!(
            worker_row["held_outcomes"]["invalid_receipt"], 2,
            "{worker_row}"
        );
    }

    #[test]
    fn incomplete_evidence_is_neither_empty_nor_definite() {
        let fixture = Fixture::new();
        let registry = fixture.registry();
        let state = fixture.state();
        let now: f64 = 1_797_500_000.0;
        let day = crate::chat_latency::day_string(now.div_euclid(86_400.0) as i64);
        write_private(
            &state.join(TELEMETRY_DIR).join(format!("{day}.jsonl")),
            &row(
                "m1",
                "lane",
                "worker",
                "update",
                now - 300.0,
                now - 240.0,
                true,
            ),
        );
        queue_doc(
            &registry.join("agents/worker/queue"),
            "processed",
            "m1",
            json!({"id": "m1", "text": "x", "confirmed_at": now - 60.0}),
        );
        // A corrupt archive record makes the census partial, so the
        // sole live copy can't read as delivered.
        write_private(&registry.join("archive/worker-z/agent.json"), "{\"name\":");
        let report = report(&registry, &state, 7, now).unwrap();
        assert!(!report["coverage"]["archive_problems"]
            .as_array()
            .unwrap()
            .is_empty());
        let worker_row = find(&report["recipients"], "recipient", "worker");
        assert_eq!(worker_row["held_outcomes"]["uncertain"], 1, "{worker_row}");
        assert_eq!(worker_row["held_outcomes"]["delivered"], 0, "{worker_row}");

        // An unlistable telemetry directory fails by name, not empty.
        fs::set_permissions(state.join(TELEMETRY_DIR), fs::Permissions::from_mode(0o000)).unwrap();
        let refused = super::report(&registry, &state, 7, now);
        fs::set_permissions(state.join(TELEMETRY_DIR), fs::Permissions::from_mode(0o700)).unwrap();
        assert!(refused.unwrap_err().contains("pacing-telemetry"));
    }
}
