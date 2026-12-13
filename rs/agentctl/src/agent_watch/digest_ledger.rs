//! A best-effort ledger of digest sends (#3019 agentctl-digest-ledger),
//! so the delay #3014 agentctl-notice-digest trades for fewer prompts can
//! be measured: `due_at` and the notice keys are deleted from watcher
//! state when a digest is queued, and the queue item keeps neither, so
//! without this record due-to-delivered, urgent latency, and key-level
//! duplicates are unmeasurable, and a notice withdrawn before its digest
//! reaches no queue at all.
//!
//! `digest-ledger/<UTC day>.jsonl` in the watch state directory, a
//! directory of its own beside the state no older watcher opens, as
//! `delivery-notices.json` is, in per-day files pruned after
//! [`RETENTION_DAYS`] as the chat latency archive is. Rows carry keys,
//! due times, and flags, never a detail, verdict, heading, or body. The
//! ledger never blocks a digest: a digest row is appended only once the
//! send has returned an outcome (`cancelled` included; see
//! [`record_digest`]), and a failure is logged and kept in state instead.
//!
//! The contract is best-effort, not at-least-once, because the state and
//! the ledger are two files. At-least-once holds only for the
//! append-to-save window: once an append has synced, a crash before the
//! end-of-pass state save leaves that row, and the replay may add another
//! rather than lose it. A measurement therefore keeps the earliest row
//! per `message_id`, not just a distinct-ID count, because a replay after
//! some notices were withdrawn can add a later row under the same ID
//! listing fewer notices, with a later `queued_at` and an
//! `already-queued`, `already-delivered`, or `cancelled` outcome, beside
//! withdrawn rows for keys the queue item actually carries. The holes
//! outside that window: a crash after the queue accepts a batch but
//! before or during its append leaves no row if every notice is withdrawn
//! before the replay flush (episode end, unregistering, a closed request)
//! — the empty batch is dropped and withdrawn rows stand instead, lost
//! and misclassified — and only a remainder row if some are; a failed
//! append loses its row for good, because state still clears the notices;
//! a `--check-only` run while the watcher is stopped withdraws pending
//! notices and pages in memory, appends nothing, and saves that state
//! unconditionally, so it consumes those withdrawals unrecorded; and a
//! manager batch whose send errors after reaching the manager's queue is
//! redirected, with only the coordinator copy ledgered. Withdrawn rows
//! have no ID, so a crash replay may repeat one with a different
//! `withdrawn_at` or `reason`, or not at all (the agent re-registered, the
//! request reopened): a key can appear withdrawn twice, or withdrawn and
//! in a digest, and key-level dedupe is no clean fix, because a status key
//! can legitimately recur after the status pages are cleared on
//! unconfigure. Withdrawn counts are approximate across a crash.

use std::io::{Seek, SeekFrom};

use super::*;

/// The ledger's directory in the watch state directory.
const DIGEST_LEDGER_DIR: &str = "digest-ledger";
/// Schema of every ledger row.
const DIGEST_LEDGER_SCHEMA: &str = "agentctl-digest-ledger/v1";
/// Days of ledger kept, as the chat latency archive keeps its rows: a day
/// file older than this is removed on the next append.
const RETENTION_DAYS: i64 = 90;

/// One notice as a ledger row names it: its dedupe key, when it became
/// due (`null` for a notice an older watcher owed, which recorded no due
/// time and must not be given an invented one), and whether it is urgent
/// by the #3014 classification, a blocked agent held by its
/// once-per-window bound included.
fn notice_entry(notice: &PendingNotice, options: &WatchAgentsOptions) -> Value {
    json!({
        "key": notice.key(),
        "due_at": notice.due_at,
        "urgent": notice_urgent(notice, options),
    })
}

/// One status page as a ledger row names it. Its key is the agent, the
/// request's heading hash, and how many pages came before, so no heading
/// or page text is kept; a status page is routine by design.
fn page_entry(page: &PendingStatusPage) -> Value {
    json!({"key": page.key(), "due_at": page.due_at, "urgent": false})
}

/// Record a digest send that returned an outcome (#3019): its recipient,
/// the batch's `message_id`, the queue `outcome`, `queued_at`, the
/// interval in force, and every notice and status page still in the batch.
/// `outcome` does not name the queue attempt: a copy requeued past a
/// failed one says only `requeued-after-failed:<outcome>`, and
/// `already-queued`, `already-delivered`, and `cancelled` name no attempt
/// either, so a reader joins the queue item by probing `message_id` and
/// that ID with `-r1`, `-r2`, and `-r3`. `queued_at` is the watcher clock
/// of the pass that recorded the outcome, the same clock as `due_at` and
/// `last_notice_at`: the queueing pass for a fresh queueing, but the
/// replay pass for `already-queued`, `already-delivered`, or `cancelled`
/// (an expired or cancelled copy), not the original queueing — and a
/// `cancelled` row is not a queueing in that pass at all. The queue item's
/// own stamps are the wall queueing and delivery. Returns the failure, if
/// any, for the digest's report row; the send's outcome stands either way.
pub(super) fn record_digest(
    state: &mut WatchState,
    batch: &InflightBatch,
    outcome: &str,
    notices: &[PendingNotice],
    pages: &[PendingStatusPage],
    now: f64,
    options: &WatchAgentsOptions,
) -> Option<String> {
    let row = json!({
        "schema": DIGEST_LEDGER_SCHEMA,
        "kind": "digest",
        "recipient": batch.recipient.as_deref().unwrap_or(&options.coordinator),
        "message_id": batch.message_id,
        "outcome": outcome,
        "queued_at": now,
        "min_notice_interval_seconds": options.min_notice_interval.as_secs_f64(),
        "notices": notices
            .iter()
            .map(|notice| notice_entry(notice, options))
            .chain(pages.iter().map(page_entry))
            .collect::<Vec<_>>(),
    });
    append(state, &[row], now, options)
}

/// Withdraw every pending notice `withdraw` names, recording one
/// `withdrawn` row each, best-effort as the module contract says (#3019),
/// so the notices a digest never carried are counted beside the ones it
/// did.
pub(super) fn withdraw_notices(
    state: &mut WatchState,
    reason: &str,
    now: f64,
    options: &WatchAgentsOptions,
    withdraw: impl Fn(&PendingNotice) -> bool,
) {
    let mut removed = Vec::new();
    state.pending.retain(|notice| {
        if withdraw(notice) {
            removed.push(notice.clone());
            false
        } else {
            true
        }
    });
    let rows: Vec<Value> = removed
        .iter()
        .map(|notice| {
            withdrawn_row(
                notice.recipient.as_deref(),
                reason,
                notice_entry(notice, options),
                now,
                options,
            )
        })
        .collect();
    let _ = append(state, &rows, now, options);
}

/// Withdraw every pending status page `withdraw` names, as
/// [`withdraw_notices`] does for an episode notice.
pub(super) fn withdraw_pages(
    state: &mut WatchState,
    reason: &str,
    now: f64,
    options: &WatchAgentsOptions,
    withdraw: impl Fn(&PendingStatusPage) -> bool,
) {
    let mut removed = Vec::new();
    state.pending_status.retain(|page| {
        if withdraw(page) {
            removed.push(page.clone());
            false
        } else {
            true
        }
    });
    let rows: Vec<Value> = removed
        .iter()
        .map(|page| {
            withdrawn_row(
                page.recipient.as_deref(),
                reason,
                page_entry(page),
                now,
                options,
            )
        })
        .collect();
    let _ = append(state, &rows, now, options);
}

/// One `withdrawn` row: the recipient the notice was last routed to, why
/// it went unsent, and the same notice entry a digest row would have
/// carried, under the interval in force.
fn withdrawn_row(
    recipient: Option<&str>,
    reason: &str,
    entry: Value,
    now: f64,
    options: &WatchAgentsOptions,
) -> Value {
    json!({
        "schema": DIGEST_LEDGER_SCHEMA,
        "kind": "withdrawn",
        "recipient": recipient.unwrap_or(&options.coordinator),
        "reason": reason,
        "withdrawn_at": now,
        "min_notice_interval_seconds": options.min_notice_interval.as_secs_f64(),
        "notices": [entry],
    })
}

/// Append `rows` to their day's ledger, or nothing when there are none,
/// the pass is check-only, or the watcher has no state directory. A
/// failure never blocks the digest or withdrawal it records: it is
/// logged, kept in state as `digest_ledger_error` until an append
/// succeeds, and returned for a report row.
fn append(
    state: &mut WatchState,
    rows: &[Value],
    now: f64,
    options: &WatchAgentsOptions,
) -> Option<String> {
    if rows.is_empty() || options.check_only {
        return None;
    }
    let path = state.state_path.clone()?;
    match append_rows(&path, rows, now) {
        Ok(()) => {
            state.digest_ledger_error = None;
            None
        }
        Err(error) => {
            log(format_args!(
                "digest ledger: {error}; the digest or withdrawal it records still stands"
            ));
            state.digest_ledger_error = Some(error.clone());
            Some(error)
        }
    }
}

/// Append `rows` to the ledger beside the state at `state_path`, in one
/// write under the watcher's state lock, synced with its directory. A
/// last line a crash tore is closed off first, so it cannot swallow the
/// next row; a reader skips a line that does not parse. Day files older
/// than [`RETENTION_DAYS`] are then removed, best effort as the latency
/// archive prunes, and an unrecognised file is left alone.
fn append_rows(state_path: &Path, rows: &[Value], now: f64) -> std::result::Result<(), String> {
    let directory = state_path
        .parent()
        .ok_or_else(|| "state path has no directory".to_owned())?
        .join(DIGEST_LEDGER_DIR);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)
        .map_err(|error| format!("cannot create {}: {error}", directory.display()))?;
    let day = now.div_euclid(86_400.0) as i64;
    let path = directory.join(format!("{}.jsonl", crate::chat_latency::day_string(day)));
    let failed = |error: std::io::Error| format!("cannot append {}: {error}", path.display());
    let mut file = OpenOptions::new()
        .read(true)
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&path)
        .map_err(failed)?;
    let mut text = String::new();
    if file.metadata().map_err(failed)?.len() > 0 {
        file.seek(SeekFrom::End(-1)).map_err(failed)?;
        let mut last = [0_u8; 1];
        file.read_exact(&mut last).map_err(failed)?;
        if last[0] != b'\n' {
            text.push('\n');
        }
    }
    for row in rows {
        text.push_str(&serde_json::to_string(row).map_err(|error| error.to_string())?);
        text.push('\n');
    }
    // One write at the end of the file, whatever the read above left the
    // position at: the file was opened for append.
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(failed)?;
    crate::agent::sync_directory(&directory).map_err(|error| error.to_string())?;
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
    Ok(())
}
