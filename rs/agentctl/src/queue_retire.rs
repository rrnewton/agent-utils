//! Retire pending queue entries by hand (`agentctl queue retire`).
//!
//! When a prompt was delivered outside the queue (typed into the pane
//! directly while delivery was broken), its queued copy must never be
//! typed later as a duplicate. Retiring moves a pending item to
//! `cancelled/` with the operator's reason recorded, through the same
//! tombstone primitive as `agentctl cancel`, so no drainer of any
//! version types it afterwards. Retiring an entry
//! that is already cancelled is a no-op, so the command is idempotent.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::Path;

use agent_queue::queue::{self, MessageState};
use serde::Serialize;

/// One pending queue item, as a dry-run listing names it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PendingEntry {
    /// Message identifier (file name without `.json`).
    pub id: String,
    /// When the item was queued (Unix seconds), when its record says.
    pub queued_at: Option<i64>,
}

/// What retiring one entry did, or would do under `--dry-run`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RetireEntry {
    /// Message identifier.
    pub id: String,
    /// `retired`, `already_cancelled`, `tombstoned`, `inflight`,
    /// `too_late`, `unknown`, or `would_retire` (dry run only).
    pub outcome: &'static str,
}

/// Whether `path` is present, requiring a present path to be a real
/// directory. A link is not one: `symlink_metadata` judges the link
/// itself, so no lane or queue root is ever taken from elsewhere.
/// Mode and owner are not judged here. On a write the queue
/// primitive repairs a public directory or, for a lane others can
/// write to, refuses it, and a private-directory refusal in a
/// listing would refuse queues the primitive accepts rather than
/// say anything about the items in it.
fn directory_present(path: &Path, purpose: &str) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() => Ok(true),
        Ok(_) => Err(format!(
            "unsafe {purpose}: {} is not a directory",
            path.display()
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!(
            "cannot inspect {purpose} {}: {error}",
            path.display()
        )),
    }
}

/// Pending entries in `root`'s `inbox/` and `inbox.v2/`, in the
/// queue order a drain takes them: untimed items first, then the
/// exact numeric `queued_at`, then file name, then lane (#3032
/// queue-retire-state-failures). One identifier in both lanes is
/// listed once, as its first copy in that order. The reported
/// `queued_at` stays whole seconds; only the order is exact, so two
/// prompts queued in one second keep their order.
///
/// A missing root or lane is empty. An item that cannot be read or
/// parsed through the queue's checked reader — a pipe, a link, a
/// directory, a corrupt record — is an untimed entry, exactly as
/// the drain treats it before quarantining it, so it is visible
/// and never hangs the listing. An identifier outside the
/// identifier rules stays listed, because the drain quarantines
/// it; a name that is not UTF-8 is skipped, as the drain skips it.
/// No item is size-capped: no queue writer bounds an item, and the
/// canonical reader has no cap either.
///
/// # Errors
///
/// The root or a lane is present but is a link or not a directory,
/// or a lane cannot be listed. Incomplete evidence is never an
/// empty or shorter listing.
pub fn pending_entries(root: &Path) -> Result<Vec<PendingEntry>, String> {
    if !directory_present(root, "queue directory")? {
        return Ok(Vec::new());
    }
    let mut entries: Vec<(Option<f64>, String, usize, PendingEntry)> = Vec::new();
    for (lane, name) in [queue::INBOX, queue::INBOX_V2].into_iter().enumerate() {
        let directory = root.join(name);
        if !directory_present(&directory, "queue state directory")? {
            continue;
        }
        for path in queue::json_paths(&directory).map_err(|error| error.to_string())? {
            let id = queue::message_id_from_path(&path).map_err(|error| error.to_string())?;
            let file_name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_owned();
            let queued_at = agent_queue::fsio::read_json(&path)
                .ok()
                .and_then(|document| {
                    document
                        .get("queued_at")
                        .and_then(serde_json::Value::as_f64)
                })
                // `total_cmp` puts -0.0 before 0.0; make them one time,
                // as the drain's own order does.
                .map(|seconds| if seconds == 0.0 { 0.0 } else { seconds });
            entries.push((
                queued_at,
                file_name,
                lane,
                PendingEntry {
                    id,
                    queued_at: queued_at.map(|seconds| seconds as i64),
                },
            ));
        }
    }
    entries.sort_by(
        |(left_at, left, left_lane, _), (right_at, right, right_lane, _)| {
            match (left_at, right_at) {
                (Some(left_time), Some(right_time)) => left_time.total_cmp(right_time),
                _ => left_at.is_some().cmp(&right_at.is_some()),
            }
            .then_with(|| left.cmp(right))
            .then_with(|| left_lane.cmp(right_lane))
        },
    );
    let mut seen = HashSet::new();
    Ok(entries
        .into_iter()
        .map(|(_, _, _, entry)| entry)
        .filter(|entry| seen.insert(entry.id.clone()))
        .collect())
}

/// Whether `outcome` means the entry will never be typed from the queue.
fn settled(outcome: &str) -> bool {
    matches!(outcome, "retired" | "already_cancelled" | "tombstoned")
}

/// Load the artifact at `path` the strict way the queue primitive
/// does, and require the identifier it stores to be the one its
/// file name says. A pipe, a link, a directory and a corrupt or
/// mismatched record are all errors by name, and none can hang.
fn load_artifact(path: &Path, id: &str) -> Result<(), String> {
    let document = queue::load_message(path).map_err(|error| error.to_string())?;
    if document.get("id").and_then(serde_json::Value::as_str) != Some(id) {
        return Err(format!(
            "queue artifact {} contains a different message id",
            path.display()
        ));
    }
    Ok(())
}

/// What retiring the validated `id` would do, judged from that
/// identifier's own artifacts alone: the one inspection behind a
/// dry run and a real run's preflight, so the two cannot invent
/// different phase rules. Nothing else in the queue is scanned, so
/// an unrelated pipe or corrupt item can neither hang nor block a
/// named retire.
///
/// The root, the six phase directories and `cancel/` are checked
/// for type when present, and presence is taken by
/// `symlink_metadata`, propagating every error but not-found: a
/// phase directory that cannot be searched errors, because the
/// item cannot be proved absent there. Every pending copy is
/// loaded strictly, so one corrupt lane cannot be found only after
/// the other lane has moved. A cancelled copy that would be the
/// sole survivor of setting the pending copies aside is loaded
/// too, because the primitive reads it again at the end;
/// without that, a corrupt one removed the pending copy and then errored. With no pending
/// copy a sole artifact is loaded the same way, and several are
/// judged by presence, as `cancel` resolves them without loading
/// them; this identifier's failed barrier copies are the one
/// exception, since a cancel still releases a barrier filing. A
/// tombstone in `cancel/` is no artifact: it holds no
/// text, and the primitive keeps or consumes it as it finds it.
///
/// A dry run still cannot predict a held delivery lock, a
/// `raw_slash` quarantine or a race, so `would_retire` may really
/// be `tombstoned`, `inflight` or `too_late` if the item moves
/// first.
fn inspected_outcome(root: &Path, id: &str) -> Result<&'static str, String> {
    if !directory_present(root, "queue directory")? {
        return Ok("unknown");
    }
    let directories = queue::QueueDirectories::new(root);
    for (directory, _) in directories.states() {
        directory_present(directory, "queue state directory")?;
    }
    directory_present(&directories.cancel, "queue state directory")?;
    let filename = format!("{id}.json");
    let mut present = Vec::new();
    for (directory, state) in directories.states() {
        let path = directory.join(&filename);
        match fs::symlink_metadata(&path) {
            Ok(_) => present.push((path, state)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "cannot inspect queue message {}: {error}",
                    path.display()
                ));
            }
        }
    }
    let in_state = |wanted: MessageState| present.iter().any(|(_, state)| *state == wanted);
    if in_state(MessageState::Pending) {
        for (path, state) in &present {
            if *state == MessageState::Pending {
                load_artifact(path, id)?;
            }
        }
        if present
            .iter()
            .all(|(_, state)| matches!(state, MessageState::Pending | MessageState::Cancelled))
        {
            for (path, state) in &present {
                if *state == MessageState::Cancelled {
                    load_artifact(path, id)?;
                }
            }
        }
        return Ok("would_retire");
    }
    // A failed barrier is the filing a cancel still reaches, in
    // `failed/` or a dated archive and even beside a processed copy,
    // so the dry run mustn't call it too late. An inflight copy beside
    // it may already have typed, and a released filing beside a
    // processed copy holds nothing.
    let copies = queue::failed_barrier_copies_for(&directories, id);
    if !copies.is_empty() && !in_state(MessageState::Cancelled) {
        if let [(path, _)] = present.as_slice() {
            load_artifact(path, id)?;
        }
        if in_state(MessageState::Inflight) {
            return Ok("inflight");
        }
        let unreleased = copies.iter().any(|barrier| {
            !barrier
                .document
                .get(queue::DELIVERY_ORDER_RELEASED_AT)
                .is_some_and(serde_json::Value::is_number)
        });
        if unreleased || !in_state(MessageState::Processed) {
            return Ok("would_retire");
        }
    }
    Ok(match present.as_slice() {
        [] => "unknown",
        [(path, state)] => {
            load_artifact(path, id)?;
            match state {
                MessageState::Pending => "would_retire",
                MessageState::Inflight => "inflight",
                MessageState::Processed | MessageState::Failed => "too_late",
                MessageState::Cancelled => "already_cancelled",
            }
        }
        _ if in_state(MessageState::Cancelled) => "already_cancelled",
        _ if in_state(MessageState::Processed) || in_state(MessageState::Failed) => "too_late",
        _ => "inflight",
    })
}

/// Retire the pending entries named by `ids`, or every pending entry
/// when `all_pending`. With `dry_run`, nothing moves and pending
/// entries report `would_retire`. The returned entries are in target
/// order; check [`RetireEntry::outcome`] (or [`all_settled`]) per entry.
/// A named identifier may repeat, and repeats as a row; only the
/// two lanes are deduplicated, by [`pending_entries`]. An empty
/// `all_pending` is an empty answer, real and dry, because
/// `--all-pending` was named; empty named input is still an error.
///
/// Every target is validated and inspected before the first move,
/// so a target the inspection refuses changes nothing at all. A
/// failure the inspection could not see — a race, a directory that
/// will not take a write — names the outcomes already completed,
/// so no completed mutation is left unreported.
///
/// # Errors
///
/// An identifier is malformed, no named target was selected, the
/// queue or an artifact it names cannot be read as the primitive
/// reads it, or the queue refused a move.
pub fn retire(
    root: &Path,
    ids: &[String],
    all_pending: bool,
    reason: &str,
    dry_run: bool,
) -> Result<Vec<RetireEntry>, String> {
    let targets: Vec<String> = if all_pending {
        pending_entries(root)?
            .into_iter()
            .map(|entry| entry.id)
            .collect()
    } else if ids.is_empty() {
        return Err("nothing to retire: name at least one --entry or --all-pending".to_owned());
    } else {
        ids.to_vec()
    };
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    for id in &targets {
        queue::validate_message_id(id)
            .map_err(|error| format!("invalid message id {id:?}: {error}"))?;
    }
    let inspected: Vec<&'static str> = targets
        .iter()
        .map(|id| {
            inspected_outcome(root, id).map_err(|error| format!("cannot retire {id}: {error}"))
        })
        .collect::<Result<_, _>>()?;
    if dry_run {
        return Ok(targets
            .into_iter()
            .zip(inspected)
            .map(|(id, outcome)| RetireEntry { id, outcome })
            .collect());
    }
    let mut entries: Vec<RetireEntry> = Vec::new();
    for id in &targets {
        let outcome = match queue::cancel(root, id, reason) {
            Ok(outcome) => match outcome {
                queue::CancelOutcome::SetAside => "retired",
                queue::CancelOutcome::AlreadyCancelled => "already_cancelled",
                queue::CancelOutcome::Pending => "tombstoned",
                queue::CancelOutcome::Inflight => "inflight",
                queue::CancelOutcome::TooLate => "too_late",
                queue::CancelOutcome::Unknown => "unknown",
            },
            Err(error) if entries.is_empty() => {
                return Err(format!("cannot retire {id}: {error}"));
            }
            Err(error) => {
                let completed = entries
                    .iter()
                    .map(|entry| format!("{} {}", entry.id, entry.outcome))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(format!(
                    "cannot retire {id}: {error}; already completed: {completed}"
                ));
            }
        };
        entries.push(RetireEntry {
            id: id.clone(),
            outcome,
        });
    }
    Ok(entries)
}

/// Whether every entry in `entries` is settled (never to be typed),
/// counting a dry run's `would_retire` as settled for listing purposes.
#[must_use]
pub fn all_settled(entries: &[RetireEntry]) -> bool {
    entries
        .iter()
        .all(|entry| settled(entry.outcome) || entry.outcome == "would_retire")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static NEXT: AtomicU32 = AtomicU32::new(0);

    fn temp_queue() -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "agentctl-queue-retire-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        root
    }

    fn write_pending(root: &Path, lane: &str, id: &str, queued_at: i64) {
        let dir = root.join(lane);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(format!("{id}.json")),
            serde_json::json!({"id": id, "text": "hi", "queued_at": queued_at}).to_string(),
        )
        .unwrap();
    }

    fn write_body(root: &Path, phase: &str, id: &str, body: &str) {
        let dir = root.join(phase);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("{id}.json")), body).unwrap();
    }

    fn named(root: &Path, id: &str, dry_run: bool) -> Result<Vec<RetireEntry>, String> {
        retire(root, &[id.to_owned()], false, "delivered by hand", dry_run)
    }

    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn make_fifo(path: &Path) {
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).expect("path");
        // SAFETY: `name` is a valid NUL-terminated path; mkfifo only
        // creates the node.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");
    }

    /// `work` on a thread, so a reader that waits on a pipe is a red
    /// test in five seconds instead of a hung suite.
    fn without_hanging<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(work());
        });
        receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the reader did not wait")
    }

    #[test]
    fn retire_moves_a_pending_entry_to_cancelled_with_the_reason() {
        let root = temp_queue();
        write_pending(&root, "inbox", "msg-1", 10);
        write_pending(&root, "inbox.v2", "msg-2", 20);
        let entries = retire(
            &root,
            &["msg-1".to_owned()],
            false,
            "delivered by hand",
            false,
        )
        .unwrap();
        assert_eq!(entries[0].outcome, "retired");
        assert!(all_settled(&entries));
        let moved = fs::read_to_string(root.join("cancelled/msg-1.json")).unwrap();
        assert!(moved.contains("delivered by hand"), "{moved}");
        assert!(!root.join("inbox/msg-1.json").exists());
        // The other pending entry is untouched.
        assert!(root.join("inbox.v2/msg-2.json").exists());
        // Idempotent: retiring it again is already_cancelled, still settled.
        let again = retire(&root, &["msg-1".to_owned()], false, "again", false).unwrap();
        assert_eq!(again[0].outcome, "already_cancelled");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn dry_run_lists_without_moving_and_all_pending_takes_every_lane() {
        let root = temp_queue();
        write_pending(&root, "inbox", "msg-1", 10);
        write_pending(&root, "inbox.v2", "msg-2", 5);
        let listed = pending_entries(&root).unwrap();
        assert_eq!(
            listed.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            ["msg-2", "msg-1"]
        );
        let dry = retire(&root, &[], true, "", true).unwrap();
        assert_eq!(dry.len(), 2);
        assert!(dry.iter().all(|e| e.outcome == "would_retire"));
        assert!(root.join("inbox/msg-1.json").exists());
        let all = retire(&root, &[], true, "delivered by hand", false).unwrap();
        // #2487: name every entry's outcome, so a red names its cause.
        assert!(all.iter().all(|e| e.outcome == "retired"), "{all:#?}");
        assert!(pending_entries(&root).unwrap().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn an_unknown_entry_is_reported_not_retired() {
        let root = temp_queue();
        fs::create_dir_all(root.join("inbox")).unwrap();
        let entries = retire(&root, &["nope-1".to_owned()], false, "x", false).unwrap();
        assert_eq!(entries[0].outcome, "unknown");
        assert!(!all_settled(&entries));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_listing_is_in_exact_queue_order_with_one_row_per_id() {
        let root = temp_queue();
        assert_eq!(pending_entries(&root).unwrap(), []);
        fs::create_dir_all(&root).unwrap();
        assert_eq!(pending_entries(&root).unwrap(), [], "no lanes yet");
        write_body(
            &root,
            "inbox",
            "m-untimed",
            r#"{"id":"m-untimed","text":"hi"}"#,
        );
        write_body(
            &root,
            "inbox.v2",
            "b-string",
            r#"{"id":"b-string","text":"hi","queued_at":"10"}"#,
        );
        write_body(
            &root,
            "inbox",
            "z-zero",
            r#"{"id":"z-zero","text":"hi","queued_at":-0.0}"#,
        );
        write_body(
            &root,
            "inbox.v2",
            "a-zero",
            r#"{"id":"a-zero","text":"hi","queued_at":0.0}"#,
        );
        // One id in both lanes: its first copy in queue order, once.
        write_pending(&root, "inbox.v2", "dup", 5);
        write_pending(&root, "inbox", "dup", 50);
        write_body(
            &root,
            "inbox",
            "z-early",
            r#"{"id":"z-early","text":"hi","queued_at":10.1}"#,
        );
        write_body(
            &root,
            "inbox.v2",
            "a-late",
            r#"{"id":"a-late","text":"hi","queued_at":10.9}"#,
        );
        // One time by file name, not by id: `d-.json` precedes `d.json`.
        write_pending(&root, "inbox", "d", 30);
        write_pending(&root, "inbox.v2", "d-", 30);
        write_pending(&root, "inbox", "bad id", 60);
        {
            use std::os::unix::ffi::OsStrExt;
            fs::write(
                root.join("inbox")
                    .join(std::ffi::OsStr::from_bytes(b"bad\xff.json")),
                r#"{"id":"x","text":"hi","queued_at":1}"#,
            )
            .unwrap();
        }
        let listed = pending_entries(&root).unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|entry| (entry.id.as_str(), entry.queued_at))
                .collect::<Vec<_>>(),
            [
                ("b-string", None),
                ("m-untimed", None),
                ("a-zero", Some(0)),
                ("z-zero", Some(0)),
                ("dup", Some(5)),
                ("z-early", Some(10)),
                ("a-late", Some(10)),
                ("d-", Some(30)),
                ("d", Some(30)),
                ("bad id", Some(60)),
            ],
            "untimed first by name, exact times, no non-UTF-8 name"
        );
        // The invalid id is listed, and it blocks all-pending whole.
        for dry_run in [true, false] {
            let error = retire(&root, &[], true, "by hand", dry_run).unwrap_err();
            assert!(error.contains("bad id"), "{error}");
            assert!(root.join("inbox.v2/dup.json").exists(), "{error}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_damaged_pending_item_lists_untimed_and_never_hangs_or_blocks_another() {
        let root = temp_queue();
        fs::create_dir_all(root.join("inbox")).unwrap();
        make_fifo(&root.join("inbox/a-pipe.json"));
        fs::create_dir_all(root.join("inbox/b-dir.json")).unwrap();
        let victim = root.join("victim.json");
        fs::write(&victim, r#"{"id":"c-link","text":"hi","queued_at":1}"#).unwrap();
        std::os::unix::fs::symlink(&victim, root.join("inbox/c-link.json")).unwrap();
        write_body(&root, "inbox", "d-corrupt", "not json");
        write_pending(&root, "inbox", "good", 10);
        let listed = without_hanging({
            let root = root.clone();
            move || pending_entries(&root).unwrap()
        });
        assert_eq!(
            listed
                .iter()
                .map(|entry| (entry.id.as_str(), entry.queued_at))
                .collect::<Vec<_>>(),
            [
                ("a-pipe", None),
                ("b-dir", None),
                ("c-link", None),
                ("d-corrupt", None),
                ("good", Some(10)),
            ],
            "no outside time is taken from the link"
        );
        for id in ["a-pipe", "b-dir", "c-link", "d-corrupt"] {
            for dry_run in [true, false] {
                let error = without_hanging({
                    let root = root.clone();
                    move || named(&root, id, dry_run).unwrap_err()
                });
                assert!(error.contains(id), "{id} dry={dry_run}: {error}");
            }
        }
        // The cleanup tool itself: an unrelated pipe cannot hang or
        // block retiring the good named item beside it.
        let retired = without_hanging({
            let root = root.clone();
            move || named(&root, "good", false).unwrap()
        });
        assert_eq!(retired[0].outcome, "retired");
        assert!(root.join("cancelled/good.json").exists());
        assert!(victim.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn incomplete_enumeration_is_an_error_by_name_never_a_shorter_listing() {
        // A lane that cannot be listed or searched hides an item.
        let root = temp_queue();
        write_pending(&root, "inbox", "good", 1);
        write_pending(&root, "inbox.v2", "hidden", 2);
        set_mode(&root.join("inbox.v2"), 0o000);
        let listed = pending_entries(&root);
        let dry_all = retire(&root, &[], true, "", true);
        let dry_named = named(&root, "good", true);
        set_mode(&root.join("inbox.v2"), 0o700);
        for error in [
            listed.unwrap_err(),
            dry_all.unwrap_err(),
            dry_named.unwrap_err(),
        ] {
            assert!(error.contains("inbox.v2"), "{error}");
        }
        assert!(root.join("inbox/good.json").exists());
        let _ = fs::remove_dir_all(&root);

        // A lane that is a file, and one that is a link to elsewhere.
        let root = temp_queue();
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("inbox.v2"), "x").unwrap();
        write_pending(&root, "inbox", "good", 1);
        assert!(pending_entries(&root).unwrap_err().contains("inbox.v2"));
        assert!(named(&root, "good", true).unwrap_err().contains("inbox.v2"));
        let _ = fs::remove_dir_all(&root);
        let root = temp_queue();
        let outside = temp_queue();
        write_pending(&outside, "inbox", "alien", 1);
        fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(outside.join("inbox"), root.join("inbox")).unwrap();
        assert!(pending_entries(&root).unwrap_err().contains("inbox"));
        assert!(retire(&root, &[], true, "", true).is_err());
        assert!(outside.join("inbox/alien.json").exists());
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);

        // A root that is a file or a link lists nothing falsely.
        let root = temp_queue();
        fs::create_dir_all(&root).unwrap();
        let file = root.join("queue");
        fs::write(&file, "x").unwrap();
        assert!(pending_entries(&file).unwrap_err().contains("queue"));
        assert!(named(&file, "one", true).is_err());
        let real = root.join("real");
        write_pending(&real, "inbox", "one", 1);
        let link = root.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(pending_entries(&link).is_err());
        assert!(named(&link, "one", true).is_err());
        let _ = fs::remove_dir_all(&root);

        // Every phase and `cancel/` are typed for a named item, even
        // though a pending listing does not read them.
        let root = temp_queue();
        write_pending(&root, "inbox", "good", 1);
        fs::write(root.join("processed"), "x").unwrap();
        assert_eq!(pending_entries(&root).unwrap().len(), 1);
        assert!(named(&root, "good", true)
            .unwrap_err()
            .contains("processed"));
        fs::remove_file(root.join("processed")).unwrap();
        fs::write(root.join("cancel"), "x").unwrap();
        assert!(named(&root, "good", true).unwrap_err().contains("cancel"));
        assert!(root.join("inbox/good.json").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_dry_run_judges_the_phases_and_refusals_of_the_primitive() {
        // Inflight is inflight, and a dry run writes no tombstone.
        let root = temp_queue();
        write_pending(&root, "inflight", "fly", 1);
        assert_eq!(named(&root, "fly", true).unwrap()[0].outcome, "inflight");
        assert!(!root.join("cancel").exists());
        let _ = fs::remove_dir_all(&root);

        // A sole corrupt artifact in any settled or taken phase is
        // an error dry and real, never a settled answer.
        for phase in ["cancelled", "inflight", "processed", "failed"] {
            let root = temp_queue();
            write_body(&root, phase, "x1", "not json");
            for dry_run in [true, false] {
                let error = named(&root, "x1", dry_run).unwrap_err();
                assert!(error.contains("x1"), "{phase} dry={dry_run}: {error}");
            }
            assert!(!root.join("cancel").exists(), "{phase}");
            let _ = fs::remove_dir_all(&root);
        }
        let root = temp_queue();
        fs::create_dir_all(root.join("cancelled")).unwrap();
        let victim = root.join("victim.json");
        fs::write(&victim, r#"{"id":"gone","text":"hi","queued_at":1}"#).unwrap();
        std::os::unix::fs::symlink(&victim, root.join("cancelled/gone.json")).unwrap();
        fs::create_dir_all(root.join("processed/done.json")).unwrap();
        for id in ["gone", "done"] {
            for dry_run in [true, false] {
                assert!(named(&root, id, dry_run).is_err(), "{id} dry={dry_run}");
            }
        }
        let _ = fs::remove_dir_all(&root);

        // A pending record that stores another id, or none.
        for body in [
            r#"{"id":"other","text":"hi","queued_at":1}"#,
            r#"{"text":"hi","queued_at":1}"#,
        ] {
            let root = temp_queue();
            write_body(&root, "inbox", "named", body);
            for dry_run in [true, false] {
                let error = named(&root, "named", dry_run).unwrap_err();
                assert!(error.contains("different message id"), "{error}");
            }
            assert!(root.join("inbox/named.json").exists());
            let _ = fs::remove_dir_all(&root);
        }

        // A tombstone alone is no artifact, so it stays unknown.
        let root = temp_queue();
        write_body(
            &root,
            "cancel",
            "one",
            r#"{"id":"one","reason":"by hand","cancelled_at":1}"#,
        );
        assert_eq!(named(&root, "one", true).unwrap()[0].outcome, "unknown");
        assert_eq!(named(&root, "one", false).unwrap()[0].outcome, "unknown");
        assert!(root.join("cancel/one.json").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn every_target_is_inspected_before_the_first_move() {
        // The probed all-pending pair, and a damaged item the queue
        // order puts after a good one, so order alone proves nothing.
        let root = temp_queue();
        write_pending(&root, "inbox", "good", 1);
        write_body(&root, "inbox", "bad", "not json");
        assert!(retire(&root, &[], true, "by hand", false).is_err());
        assert!(root.join("inbox/good.json").exists());
        assert!(!root.join("cancelled").exists());
        let _ = fs::remove_dir_all(&root);
        let root = temp_queue();
        write_pending(&root, "inbox", "good", 1);
        write_body(
            &root,
            "inbox",
            "late",
            r#"{"id":"other","text":"hi","queued_at":20}"#,
        );
        let error = retire(&root, &[], true, "by hand", false).unwrap_err();
        assert!(error.contains("late"), "{error}");
        assert!(root.join("inbox/good.json").exists(), "{error}");
        // Named targets are preflighted whole too, in named order.
        let error = retire(
            &root,
            &["good".to_owned(), "late".to_owned()],
            false,
            "by hand",
            false,
        )
        .unwrap_err();
        assert!(error.contains("late"), "{error}");
        assert!(root.join("inbox/good.json").exists(), "{error}");
        assert!(!root.join("cancel").exists(), "{error}");
        let _ = fs::remove_dir_all(&root);

        // Both lanes of one id, and a cancelled copy that would be
        // left alone: neither is found after a copy has moved.
        let root = temp_queue();
        write_pending(&root, "inbox", "same", 1);
        write_body(&root, "inbox.v2", "same", "not json");
        assert!(named(&root, "same", false).is_err());
        assert!(root.join("inbox/same.json").exists());
        assert!(!root.join("cancelled").exists());
        let _ = fs::remove_dir_all(&root);
        let root = temp_queue();
        write_pending(&root, "inbox", "same", 1);
        write_body(&root, "cancelled", "same", "not json");
        for dry_run in [true, false] {
            assert!(named(&root, "same", dry_run).is_err(), "dry={dry_run}");
            assert!(root.join("inbox/same.json").exists(), "dry={dry_run}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_failure_after_preflight_names_what_already_completed() {
        let root = temp_queue();
        write_pending(&root, "inbox", "good", 1);
        write_pending(&root, "inbox.v2", "stuck", 2);
        // Listable and readable, but the lane will take no write, so
        // setting `stuck` aside fails where inspection could not see.
        set_mode(&root.join("inbox.v2"), 0o500);
        let error = retire(&root, &[], true, "by hand", false).unwrap_err();
        set_mode(&root.join("inbox.v2"), 0o700);
        assert!(error.contains("stuck"), "{error}");
        assert!(error.contains("already completed: good retired"), "{error}");
        assert!(root.join("cancelled/good.json").exists(), "{error}");
        assert!(root.join("inbox.v2/stuck.json").exists(), "{error}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn empty_all_pending_is_empty_and_a_named_id_may_repeat() {
        let root = temp_queue();
        for dry_run in [true, false] {
            assert_eq!(retire(&root, &[], true, "by hand", dry_run).unwrap(), []);
        }
        assert!(!root.exists(), "an empty answer creates no queue");
        fs::create_dir_all(root.join("inbox")).unwrap();
        for dry_run in [true, false] {
            assert_eq!(retire(&root, &[], true, "by hand", dry_run).unwrap(), []);
            let error = retire(&root, &[], false, "by hand", dry_run).unwrap_err();
            assert!(error.contains("nothing to retire"), "{error}");
        }
        write_pending(&root, "inbox", "one", 1);
        let twice = ["one".to_owned(), "one".to_owned()];
        let dry = retire(&root, &twice, false, "", true).unwrap();
        assert_eq!(
            dry.iter().map(|entry| entry.outcome).collect::<Vec<_>>(),
            ["would_retire", "would_retire"]
        );
        let real = retire(&root, &twice, false, "by hand", false).unwrap();
        assert_eq!(
            real.iter().map(|entry| entry.outcome).collect::<Vec<_>>(),
            ["retired", "already_cancelled"]
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn several_phases_resolve_as_the_primitive_resolves_them() {
        for phase in ["inflight", "processed", "failed", "cancelled"] {
            let root = temp_queue();
            write_pending(&root, "inbox", "x1", 1);
            write_pending(&root, phase, "x1", 1);
            assert_eq!(
                named(&root, "x1", true).unwrap()[0].outcome,
                "would_retire",
                "pending with {phase}"
            );
            let _ = fs::remove_dir_all(&root);
        }
        for (phases, outcome) in [
            (["inflight", "cancelled"], "already_cancelled"),
            (["cancelled", "processed"], "already_cancelled"),
            (["inflight", "processed"], "too_late"),
            (["inflight", "failed"], "too_late"),
            (["processed", "failed"], "too_late"),
        ] {
            let root = temp_queue();
            for phase in phases {
                write_pending(&root, phase, "x1", 1);
            }
            assert_eq!(
                named(&root, "x1", true).unwrap()[0].outcome,
                outcome,
                "{phases:?}"
            );
            let _ = fs::remove_dir_all(&root);
        }
        // A pending copy beside a cancelled one is set aside for
        // real, and the cancelled record is the answer.
        let root = temp_queue();
        write_pending(&root, "inbox", "x1", 1);
        write_pending(&root, "cancelled", "x1", 1);
        assert_eq!(
            named(&root, "x1", false).unwrap()[0].outcome,
            "already_cancelled"
        );
        assert!(!root.join("inbox/x1.json").exists());
        assert!(root.join("cancelled/x1.json").exists());
        let _ = fs::remove_dir_all(&root);
        // Both lanes, one real row.
        let root = temp_queue();
        write_pending(&root, "inbox", "same", 1);
        write_pending(&root, "inbox.v2", "same", 1);
        let all = retire(&root, &[], true, "by hand", false).unwrap();
        assert_eq!(all.len(), 1, "{all:#?}");
        assert_eq!(all[0].outcome, "retired");
        assert!(pending_entries(&root).unwrap().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_dry_run_calls_a_failed_barrier_would_retire_as_the_real_run_does() {
        let barrier = r#"{"id":"teach","text":"teaching","queued_at":1,"delivery_order":{"kind":"barrier","sequence":0},"possibly_submitted":true}"#;
        for (phases, dry, real) in [
            (vec!["failed"], "would_retire", "retired"),
            (vec!["failed-archive-2026-12-16"], "would_retire", "retired"),
            (
                vec!["processed", "failed-archive-2026-12-16"],
                "would_retire",
                "retired",
            ),
            (vec!["inflight", "failed"], "inflight", "inflight"),
        ] {
            let root = temp_queue();
            for phase in &phases {
                write_body(&root, phase, "teach", barrier);
            }
            assert_eq!(
                named(&root, "teach", true).unwrap()[0].outcome,
                dry,
                "{phases:?}"
            );
            assert_eq!(
                named(&root, "teach", false).unwrap()[0].outcome,
                real,
                "{phases:?}"
            );
            let _ = fs::remove_dir_all(&root);
        }
        // A released filing beside a processed copy holds nothing.
        let root = temp_queue();
        write_body(
            &root,
            "failed",
            "teach",
            r#"{"id":"teach","text":"teaching","queued_at":1,"delivery_order":{"kind":"barrier","sequence":0},"delivery_order_released_at":1.0}"#,
        );
        write_body(&root, "processed", "teach", barrier);
        assert_eq!(named(&root, "teach", true).unwrap()[0].outcome, "too_late");
        let _ = fs::remove_dir_all(&root);
    }
}
