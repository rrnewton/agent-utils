//! `chat deregister` (#3085 chat-bridge-deregister): silently archive
//! one readable, stopped, discovered bridge on the same filesystem.
//!
//! Nothing is posted, no owner reply is stored, and no provider,
//! helper, plugin, terminal backend, service manager, or child
//! process is contacted. A dry run proves the whole plan and its
//! digest. Apply pins the canonical place, device and inode, and
//! that digest, quiesces the bridge with the runner lease, the
//! exclusive mutation gate, and the state lock, journals before any
//! queue write, tombstones only unprotected queue IDs, renames with
//! no replacement, and removes only the claims it recorded. Every
//! ambiguous queue refuses; there is no force flag and no undo.

use std::os::unix::fs::DirBuilderExt as _;

use super::retire::{derive_queue_rows, still_registered, tombstone_live, Evidence, Verdict};
use super::*;

pub(crate) const DEREGISTRATION_FILE: &str = "deregistration.json";
pub(crate) const DEREGISTER_SCHEMA: &str = "agentctl-chat-deregister/v1";
pub(crate) const DEREGISTRATION_SCHEMA: &str = "agentctl-chat-deregistration/v1";
const MUTATION_LOCK: &str = ".mutation.lock";
const MAX_JOURNAL_BYTES: usize = 8 * 1_024 * 1_024;
const STAGES: [&str; 5] = [
    "planned",
    "queues_done",
    "renamed",
    "claims_removed",
    "complete",
];

/// A standing deregistration journal, judged without trusting it.
#[derive(Clone, Debug)]
pub(crate) enum Deregistration {
    Absent,
    /// Corrupt, future, copied, or mismatched: unchecked evidence
    /// that fences mutations closed, never a valid deregistration,
    /// never absent, and never silence.
    Unreadable,
    Valid(Value),
}

impl Deregistration {
    pub(crate) fn code(&self) -> Option<&'static str> {
        match self {
            Self::Absent => None,
            Self::Unreadable => Some("deregistration_unreadable"),
            Self::Valid(journal) if journal["stage"] == "complete" => Some("deregistered"),
            Self::Valid(_) => Some("deregistration_incomplete"),
        }
    }

    pub(crate) fn stage(&self) -> Option<String> {
        match self {
            Self::Absent => None,
            Self::Unreadable => Some("unreadable".to_owned()),
            Self::Valid(journal) => journal["stage"].as_str().map(str::to_owned),
        }
    }

    pub(crate) fn destination(&self) -> Option<PathBuf> {
        match self {
            Self::Valid(journal) => journal["plan"]["destination"].as_str().map(PathBuf::from),
            _ => None,
        }
    }

    /// Identity after the journal stands (#3085): the random
    /// 128-bit id bound to device and inode. The old bridge id
    /// names a place, so a new bridge there carries it too.
    pub(crate) fn deregistration_id(&self) -> Option<String> {
        match self {
            Self::Valid(journal) => journal["deregistration_id"].as_str().map(str::to_owned),
            _ => None,
        }
    }
}

/// Whether any journal entry stands. Only a proved absence is
/// absent; another inspection error fences closed.
pub(crate) fn journal_present(state: &Path) -> bool {
    !matches!(
        fs::symlink_metadata(state.join(DEREGISTRATION_FILE)),
        Err(error) if error.kind() == io::ErrorKind::NotFound
    )
}

/// Refuse a mutation of journal-bearing state.
pub(crate) fn check_deregistration_fence(state: &Path) -> Result<()> {
    if journal_present(state) {
        Err(ChatRuntimeError::invalid(format!(
            "{} holds a deregistration journal; it is not a live bridge \
             (rerun the original `chat deregister` apply command if it is incomplete)",
            state.display()
        )))
    } else {
        Ok(())
    }
}

fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Compact JSON with sorted object keys, whatever map order the
/// workspace's serde_json features give.
fn sorted_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let rows: Vec<String> = keys
                .iter()
                .map(|key| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(key).unwrap_or_default(),
                        sorted_json(&map[*key])
                    )
                })
                .collect();
            format!("{{{}}}", rows.join(","))
        }
        Value::Array(rows) => format!(
            "[{}]",
            rows.iter().map(sorted_json).collect::<Vec<_>>().join(",")
        ),
        _ => serde_json::to_string(value).unwrap_or_default(),
    }
}

fn plan_digest(plan: &Value) -> String {
    bytes_sha256(sorted_json(plan).as_bytes())
}

fn valid_journal(state: &Path, journal: &Value) -> bool {
    let plan = &journal["plan"];
    fn text(value: &Value) -> &str {
        value.as_str().unwrap_or_default()
    }
    if journal["schema"] != DEREGISTRATION_SCHEMA
        || !STAGES.contains(&text(&journal["stage"]))
        || !hex(text(&journal["deregistration_id"]), 32)
        || !plan.is_object()
        || journal["plan_sha256"].as_str() != Some(plan_digest(plan).as_str())
        || !journal["reason"].is_string()
        || !journal["author"].is_string()
        || !journal["write_off_open_work"].is_boolean()
        || !journal["requires_write_off"].is_boolean()
        || !journal["queue_rows"].is_array()
        || !journal["claim_outcomes"].is_array()
        || !journal["started_at_millis"].is_u64()
        || !journal["updated_at_millis"].is_u64()
        || !(journal["completed_at_millis"].is_null() || journal["completed_at_millis"].is_u64())
        || !(journal["blocked_reason"].is_null() || journal["blocked_reason"].is_string())
        || !hex(text(&plan["bridge_id"]), 16)
        // The whole plan the command writes, not the fields this
        // check happens to read: a minimal forged journal with a
        // correct digest over almost nothing is unreadable, in
        // both editions. Unknown fields still stand.
        || !plan["registry"].is_string()
        || !plan["state"].is_string()
        || !plan["destination"].is_string()
        || !plan["target_agent"].is_string()
        || !hex(text(&plan["bridge_json_sha256"]), 64)
        || !plan["claims"].is_array()
        || !(plan["successor"].is_null() || plan["successor"].is_object())
        || !plan["open_work"].is_object()
        || !plan["inert_evidence"].is_object()
        || !plan["open_requests"].is_array()
        || !plan["discovery"].is_object()
        || !plan["restore_units"].is_object()
        || !plan["bridge_alerts_opt_out"].is_array()
        || !plan["unknown_state_entries"].is_u64()
        || !journal["queue_rows"]
            .as_array()
            .is_some_and(|rows| rows.iter().all(Value::is_object))
        || !journal["claim_outcomes"]
            .as_array()
            .is_some_and(|rows| rows.iter().all(Value::is_object))
        || (journal["stage"] == "complete" && !journal["completed_at_millis"].is_u64())
    {
        return false;
    }
    let (Ok(device), Ok(inode)) = (
        text(&plan["device"]).parse::<u64>(),
        text(&plan["inode"]).parse::<u64>(),
    ) else {
        return false;
    };
    let old = Path::new(text(&plan["state"]));
    let destination = Path::new(text(&plan["destination"]));
    if !old.is_absolute() || !destination.is_absolute() || old == destination {
        return false;
    }
    let Ok(canonical) = fs::canonicalize(state) else {
        return false;
    };
    (canonical == old || canonical == destination)
        && fs::metadata(&canonical)
            .is_ok_and(|metadata| (metadata.dev(), metadata.ino()) == (device, inode))
}

/// The journal at `state`, valid only where the inode matches and
/// the canonical place is the old place or the destination.
/// Unknown fields in a v1 journal stand in the returned value, so a
/// resume that rewrites it keeps them.
pub(crate) fn deregistration(state: &Path) -> Deregistration {
    let path = state.join(DEREGISTRATION_FILE);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Deregistration::Absent,
        Err(_) => return Deregistration::Unreadable,
        Ok(_) => {}
    }
    let Ok(bytes) = read_artifact_bytes(&path, MAX_JOURNAL_BYTES) else {
        return Deregistration::Unreadable;
    };
    let Ok(journal) = chat_subscription_plugin::decode_strict_json::<Value>(&bytes) else {
        return Deregistration::Unreadable;
    };
    if valid_journal(state, &journal) {
        Deregistration::Valid(journal)
    } else {
        Deregistration::Unreadable
    }
}

/// `chat status`'s deregistration object, or null.
pub(crate) fn deregistration_status(state: &Path) -> Value {
    match deregistration(state) {
        Deregistration::Absent => Value::Null,
        Deregistration::Unreadable => json!({
            "stage": "unreadable", "state": Value::Null, "bridge_id": Value::Null,
            "destination": Value::Null, "reason": Value::Null, "author": Value::Null,
            "deregistration_id": Value::Null,
        }),
        Deregistration::Valid(journal) => json!({
            "stage": journal["stage"],
            "state": journal["plan"]["state"],
            "bridge_id": journal["plan"]["bridge_id"],
            "destination": journal["plan"]["destination"],
            "reason": journal["reason"],
            "author": journal["author"],
            "deregistration_id": journal["deregistration_id"],
        }),
    }
}

/// The shared mutation gate, held for a whole operation, provider
/// and helper calls included. The exclusive `.state.lock` still
/// guards each write inside it.
#[derive(Debug)]
pub(crate) struct MutationGuard {
    _held: agent_queue::fsio::HeldLock,
}

/// Take the shared gate at `root`, waiting or not as `wait` says;
/// `None` only when a non-waiting try finds the exclusive holder.
/// The fence is checked before and after the flock, and the file
/// held must still be the file at that path: a writer that blocked
/// through a deregistration wakes holding the archived directory's
/// gate, where the old path is gone or is a new bridge, and neither
/// is the state it set out to mutate.
fn take_mutation_gate(root: &Path, wait: bool) -> Result<Option<MutationGuard>> {
    check_deregistration_fence(root)?;
    let file = agent::open_private_lock(&root.join(MUTATION_LOCK), "chat mutation lock")?;
    let held = file.metadata().map_err(ChatRuntimeError::Io)?;
    if wait {
        FileExt::lock_shared(&file).map_err(ChatRuntimeError::Io)?;
    } else {
        match FileExt::try_lock_shared(&file) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(error) => return Err(ChatRuntimeError::Io(error)),
        }
    }
    if let Err(error) = check_deregistration_fence(root) {
        let _ = FileExt::unlock(&file);
        return Err(error);
    }
    if !fs::symlink_metadata(root.join(MUTATION_LOCK))
        .is_ok_and(|metadata| (metadata.dev(), metadata.ino()) == (held.dev(), held.ino()))
    {
        let _ = FileExt::unlock(&file);
        return Err(ChatRuntimeError::invalid(format!(
            "{} moved while its mutation gate was taken; it is not a live bridge",
            root.display()
        )));
    }
    Ok(Some(MutationGuard {
        _held: agent_queue::fsio::HeldLock::unregistered(file),
    }))
}

/// The shared gate for state that may not inspect as a bridge:
/// `init --from`'s source, launch, and index registration.
pub(crate) fn begin_mutation_at(root: &Path) -> Result<MutationGuard> {
    match take_mutation_gate(root, true)? {
        Some(guard) => Ok(guard),
        None => unreachable!("a waiting mutation gate is held"),
    }
}

impl BridgeState {
    /// The cached gate, taking it first when none stands. The cache
    /// mutex is never held across the flock, so one worker waiting
    /// on the exclusive holder blocks no clone; workers that raced
    /// to the flock keep the first guard cached and drop their own
    /// shared descriptor.
    fn mutation_gate(&self, wait: bool) -> Result<Option<Arc<MutationGuard>>> {
        check_deregistration_fence(&self.root)?;
        if let Some(guard) = self
            .mutation_guard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            return Ok(Some(guard));
        }
        let Some(guard) = take_mutation_gate(&self.root, wait)? else {
            return Ok(None);
        };
        let mut cached = self
            .mutation_guard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = &*cached {
            return Ok(Some(existing.clone()));
        }
        let guard = Arc::new(guard);
        *cached = Some(guard.clone());
        Ok(Some(guard))
    }

    /// Take `.mutation.lock` shared and check the deregistration
    /// fence (#3085). Lock order is runner lease, mutation gate,
    /// state lock, then a queue lock inside a queue write; a drain
    /// never takes a bridge lock. The guard is cached on this state
    /// and its clones, so workers of one operation share it, and it
    /// stays cached after any one write's state lock is dropped, so
    /// a provider call between two state-lock sections is still
    /// inside the gate. A first mutation on old state creates the
    /// gate file; no read does.
    pub(crate) fn begin_mutation(&self) -> Result<Arc<MutationGuard>> {
        match self.mutation_gate(true)? {
            Some(guard) => Ok(guard),
            None => unreachable!("a waiting mutation gate is held"),
        }
    }

    /// [`Self::begin_mutation`] without waiting: `None` when the
    /// exclusive holder has the gate, for try-lock and best-effort
    /// paths whose contract is never to wait. A cached gate is a
    /// hit, and a journal still refuses.
    pub(crate) fn try_begin_mutation(&self) -> Result<Option<Arc<MutationGuard>>> {
        self.mutation_gate(false)
    }

    /// Open `.state.lock` for an exclusive mutation, taking the
    /// cached gate first. Every exclusive state-lock writer goes
    /// through here or [`Self::standing_state_lock_for_mutation`],
    /// so no caller has to remember the fence; the caller still
    /// flocks the file this returns.
    pub(crate) fn state_lock_for_mutation(&self) -> Result<File> {
        let _gate = self.begin_mutation()?;
        Ok(agent::open_private_lock(
            &self.root.join(".state.lock"),
            "chat state lock",
        )?)
    }

    /// As above, where the state lock must already stand. Opening
    /// the descriptor first keeps the old missing-lock error and
    /// creates no mutation lock for it; flock order is still gate,
    /// then state, because the descriptor is not locked here.
    pub(crate) fn standing_state_lock_for_mutation(&self) -> Result<File> {
        let file = open_existing_private_state_lock(&self.root.join(".state.lock"))?;
        let _gate = self.begin_mutation()?;
        Ok(file)
    }

    /// Drop a cached gate, as recovery does before a caller takes
    /// the runner lease in lock order. The cache must be the sole
    /// owner: a retained clone keeps the flock, so a caller holding
    /// one drops it first.
    pub(crate) fn release_mutation_gate(&self) {
        let guard = self
            .mutation_guard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        debug_assert!(
            guard
                .as_ref()
                .is_none_or(|guard| Arc::strong_count(guard) == 1),
            "release_mutation_gate cannot release a retained clone"
        );
    }
}

type Refusal = String;
type PlanResult<T> = std::result::Result<T, Refusal>;

fn refuse_consulted(name: &str) -> Refusal {
    format!("consulted bridge state {name} cannot be decoded; nothing was changed")
}

/// One evidence SHA-256 over sorted relative names and record
/// bytes hashes (or an absent or unreadable sentinel), so a
/// same-count change changes the plan without printing a record.
fn evidence_hash(mut rows: Vec<(String, String)>) -> String {
    rows.sort();
    let mut hasher = Sha256::new();
    for (name, digest) in rows {
        hasher.update(name.as_bytes());
        hasher.update(b"\0");
        hasher.update(digest.as_bytes());
        hasher.update(b"\n");
    }
    format!("{:x}", hasher.finalize())
}

fn bytes_evidence(name: &str, bytes: &Option<Vec<u8>>) -> (String, String) {
    (
        name.to_owned(),
        bytes
            .as_ref()
            .map_or_else(|| "absent".to_owned(), |bytes| bytes_sha256(bytes)),
    )
}

fn consulted(root: &Path, name: &str, cap: usize) -> PlanResult<Option<Vec<u8>>> {
    match fs::symlink_metadata(root.join(name)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(refuse_consulted(name)),
        Ok(_) => read_artifact_bytes(&root.join(name), cap)
            .map(Some)
            .map_err(|_| refuse_consulted(name)),
    }
}

/// One consulted directory's files, by name, with their bytes.
type DirectoryFiles = Vec<(String, Vec<u8>)>;

fn directory_files(root: &Path, name: &str, cap: usize) -> PlanResult<Option<DirectoryFiles>> {
    let directory = root.join(name);
    match fs::symlink_metadata(&directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(refuse_consulted(name)),
        Ok(_) => {}
    }
    agent::validate_private_directory(&directory, "chat state directory", false)
        .map_err(|_| refuse_consulted(name))?;
    let mut rows = Vec::new();
    let listing = fs::read_dir(&directory).map_err(|_| refuse_consulted(name))?;
    for entry in listing {
        let entry = entry.map_err(|_| refuse_consulted(name))?;
        if agent::is_atomic_json_temporary(&entry.path()).unwrap_or(false) {
            continue;
        }
        let file = entry
            .file_name()
            .into_string()
            .map_err(|_| refuse_consulted(name))?;
        let bytes = read_artifact_bytes(&entry.path(), cap).map_err(|_| refuse_consulted(name))?;
        rows.push((file, bytes));
    }
    rows.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(Some(rows))
}

fn directory_evidence(name: &str, files: &Option<Vec<(String, Vec<u8>)>>) -> String {
    match files {
        None => evidence_hash(vec![(name.to_owned(), "absent".to_owned())]),
        Some(files) if files.is_empty() => {
            evidence_hash(vec![(name.to_owned(), "empty".to_owned())])
        }
        Some(files) => evidence_hash(
            files
                .iter()
                .map(|(file, bytes)| (format!("{name}/{file}"), bytes_sha256(bytes)))
                .collect(),
        ),
    }
}

fn class(count: u64, sha256: String) -> Value {
    json!({"count": count, "evidence_sha256": sha256})
}

fn sent_reply_keys(replies: &[ReplyRecord]) -> BTreeSet<String> {
    replies
        .iter()
        .filter(|reply| reply.phase == ReplyPhase::Sent)
        .map(|reply| reply.request_key.clone())
        .collect()
}

/// The issue's open request: unsettled pending, submitting, or
/// delivery-uncertain, or delivered, not settled, not reply-closed,
/// and with no sent reply.
fn request_open(record: &RequestRecord, sent: &BTreeSet<String>) -> bool {
    record.settlement.is_none()
        && (record.phase != RequestPhase::Delivered
            || (!record.reply_closed && !sent.contains(&record.key)))
}

struct Inventory {
    requests: Vec<RequestRecord>,
    replies: Vec<ReplyRecord>,
    bridge_json_sha256: String,
    open_work: Value,
    inert_evidence: Value,
    other_open: bool,
    unknown_entries: u64,
}

/// The owner-alarm class: a present or unreadable episode gates,
/// its silence record consulted beside it. Corrupt alarm state is
/// unreadable work, never empty and never a whole-command refusal.
fn alarm_class(root: &Path) -> Value {
    let mut evidence = Vec::new();
    let mut unreadable = false;
    let mut present = 0_u64;
    for name in ["owner-alarm.json", "owner-alarm-silence.json"] {
        match consulted(root, name, 256 * 1_024) {
            Ok(None) => evidence.push((name.to_owned(), "absent".to_owned())),
            Ok(Some(bytes)) => {
                evidence.push((name.to_owned(), bytes_sha256(&bytes)));
                // The records decode as the alarm reads them, so a
                // junk episode is unreadable, never present work a
                // schema string alone vouched for. A silence record
                // written before its schema existed decodes with the
                // empty schema its type defaults to; that legacy
                // form is readable, not a spurious write-off.
                use crate::chat_service::owner_alarm;
                let readable = if name == "owner-alarm.json" {
                    match decode_document::<owner_alarm::Saved>(&bytes) {
                        Ok(saved) if saved.schema == owner_alarm::STATE_SCHEMA => {
                            present = u64::from(saved.episode.is_some())
                                + u64::from(saved.capacity.is_some());
                            true
                        }
                        _ => false,
                    }
                } else {
                    decode_document::<owner_alarm::Silence>(&bytes).is_ok_and(|silence| {
                        silence.schema.is_empty() || silence.schema == owner_alarm::SILENCE_SCHEMA
                    })
                };
                if !readable {
                    unreadable = true;
                }
            }
            Err(_) => {
                evidence.push((name.to_owned(), "unreadable".to_owned()));
                unreadable = true;
            }
        }
    }
    let mut row = class(
        if unreadable { present.max(1) } else { present },
        evidence_hash(evidence),
    );
    row["state"] = json!(if unreadable {
        "unreadable"
    } else if present > 0 {
        "present"
    } else {
        "absent"
    });
    row
}

/// `relay-failures.json` as its writer shapes it: the service has
/// no typed reader, so the inventory decodes the whole record
/// rather than counting whatever object stands under one key.
#[derive(Deserialize, Serialize)]
struct RelayFailures {
    failures: BTreeMap<String, RelayFailure>,
}

#[derive(Deserialize, Serialize)]
struct RelayFailure {
    count: u64,
    #[serde(default)]
    last_detail: String,
}

/// `relay-alarms.json`, likewise: every alarm the writer pushes
/// carries each of these.
#[derive(Deserialize, Serialize)]
struct RelayAlarms {
    alarms: Vec<RelayAlarm>,
}

#[derive(Deserialize, Serialize)]
struct RelayAlarm {
    message_id: String,
    channel_id: String,
    sender_id: String,
    detail: String,
    attempts: u64,
    at_millis: u64,
}

fn unknown_entries(root: &Path) -> PlanResult<u64> {
    const KNOWN: &[&str] = &[
        ".mutation.lock",
        ".run.lock",
        ".state.lock",
        ".reply-wake.sock",
        ".bridge.lock",
        ".submissions.lock",
        ".atomic.lock",
        ".wake.sock",
        "admission.json",
        "allowed-sender-refusals.json",
        "bang-posts",
        "bare-ref-warnings.json",
        "binding-health.json",
        "boundary-acceptances",
        "boundary-mismatch.json",
        "bridge.json",
        "bridge.log",
        "checkpoint.json",
        "commit-receipts",
        "composer-backups",
        "definition-requests",
        "delivery-alarm.json",
        "delivery-alarm-sources.json",
        "deregistration.json",
        "event-sinks",
        "event-sinks.json",
        "events.sock",
        "fence-feedback.json",
        "gap.json",
        "gap-reconcile.json",
        "gap-retries",
        "grants.json",
        "held-replies.json",
        "input.json",
        "latency",
        "latency-exports",
        "latency-jams.jsonl",
        "latency-records",
        "message-numbers.json",
        "output.json",
        "owner-alarm.json",
        "owner-alarm-silence.json",
        "owner-loop-alive",
        "pending-sent.json",
        "provider-alive",
        "provider-credentials.json",
        "provider-health.json",
        "publishes.json",
        "queue",
        "rebind.json",
        "receipt-reactions",
        "receipt-reactions-lost.json",
        "receipt-reactions-refused.json",
        "rejection-reactions.json",
        "relay-alarms.json",
        "relay-dispatched.json",
        "relay-failures.json",
        "replies",
        "reply-aliases.json",
        "reply-breaker.json",
        "reply-notices.json",
        "reply-path.json",
        "reply-receipts",
        "reply-reminders.json",
        "reply-source.json",
        "reply-window-closures.json",
        "request-capacity.json",
        "requests",
        "retirement-receipts",
        "retirements",
        "service-health.json",
        "short-refs.json",
        "submissions",
        "target.json",
        "thread-bindings.json",
        "tombstones",
        "trace",
        "trace-thread.json",
    ];
    let mut unknown = 0_u64;
    for entry in fs::read_dir(root).map_err(|_| refuse_consulted("state directory"))? {
        let entry = entry.map_err(|_| refuse_consulted("state directory"))?;
        let name = entry.file_name();
        let known = name.to_str().is_some_and(|name| KNOWN.contains(&name))
            || agent::is_atomic_json_temporary(&entry.path()).unwrap_or(false);
        if !known {
            // Counted, never read, and inert.
            unknown += 1;
        }
    }
    Ok(unknown)
}

/// Every class the issue names, read with no recovery write. A
/// consulted record that cannot be decoded refuses, the alarm and
/// inert health records excepted; health is never read at all.
fn inventory(bridge: &BridgeState, now_millis: u64) -> PlanResult<Inventory> {
    let root = &bridge.root;
    let cap = 8 * 1_024 * 1_024;
    let bridge_bytes =
        consulted(root, "bridge.json", 1 << 20)?.ok_or_else(|| refuse_consulted("bridge.json"))?;
    let requests: Vec<RequestRecord> = bridge
        .request_records()
        .map_err(|_| refuse_consulted("requests"))?
        .into_iter()
        .map(|(record, _)| record)
        .collect();
    let replies: Vec<ReplyRecord> = bridge
        .reply_records()
        .map_err(|_| refuse_consulted("replies"))?
        .into_iter()
        .map(|(record, _)| record)
        .collect();
    let request_files = directory_files(root, "requests", MAX_REQUEST_RECORD_BYTES)?;
    let reply_files = directory_files(root, "replies", MAX_REPLY_RECORD_BYTES)?;
    let mut work = Map::new();

    // Every consulted class below decodes through the reader the
    // service itself uses, beside the bytes hashed as evidence: an
    // ad-hoc look at one field read corrupt non-request state as
    // empty, which the design forbids.
    let held_bytes = consulted(root, "held-replies.json", 1_024 * 1_024)?;
    let mut held_keys: BTreeSet<(String, u64)> = BTreeSet::new();
    for held in bridge
        .read_held_locked()
        .map_err(|_| refuse_consulted("held-replies.json"))?
    {
        if !valid_key(&held.key) || held.ordinal == 0 {
            return Err(refuse_consulted("held-replies.json"));
        }
        held_keys.insert((held.key, u64::from(held.ordinal)));
    }
    let unsent: Vec<&ReplyRecord> = replies
        .iter()
        .filter(|reply| matches!(reply.phase, ReplyPhase::Pending | ReplyPhase::Sending))
        .collect();
    let held = unsent
        .iter()
        .filter(|reply| held_keys.contains(&(reply.request_key.clone(), u64::from(reply.ordinal))))
        .count() as u64;
    let sending = unsent
        .iter()
        .filter(|reply| reply.phase == ReplyPhase::Sending)
        .count() as u64;
    let mut reply_evidence = vec![bytes_evidence("held-replies.json", &held_bytes)];
    reply_evidence.push((
        "replies".to_owned(),
        directory_evidence("replies", &reply_files),
    ));
    let mut row = class(unsent.len() as u64, evidence_hash(reply_evidence));
    row["pending"] = json!(unsent.len() as u64 - sending);
    row["held"] = json!(held);
    row["sending"] = json!(sending);
    row["sending_may_have_been_posted"] = json!(sending > 0);
    work.insert("unsent_replies".to_owned(), row);

    let ack_pending = requests
        .iter()
        .filter(|record| record.ack_phase == AckPhase::Pending)
        .count() as u64;
    let ack_sending = requests
        .iter()
        .filter(|record| record.ack_phase == AckPhase::Sending)
        .count() as u64;
    let mut row = class(
        ack_pending + ack_sending,
        directory_evidence("requests", &request_files),
    );
    row["pending"] = json!(ack_pending);
    row["sending"] = json!(ack_sending);
    work.insert("acknowledgements".to_owned(), row);

    let bytes = consulted(root, "thread-bindings.json", cap)?;
    let mut count = 0_u64;
    for binding in bridge
        .thread_bindings()
        .map_err(|_| refuse_consulted("thread-bindings.json"))?
    {
        match binding.state.as_str() {
            "active" => count += 1,
            "ended" => {}
            _ => return Err(refuse_consulted("thread-bindings.json")),
        }
    }
    work.insert(
        "active_thread_bindings".to_owned(),
        class(
            count,
            evidence_hash(vec![bytes_evidence("thread-bindings.json", &bytes)]),
        ),
    );

    let bytes = consulted(root, "grants.json", cap)?;
    let count = bridge
        .read_grants_locked()
        .map_err(|_| refuse_consulted("grants.json"))?
        .iter()
        .filter(|grant| grant.expires_at_millis > now_millis)
        .count() as u64;
    work.insert(
        "unexpired_grants".to_owned(),
        class(
            count,
            evidence_hash(vec![bytes_evidence("grants.json", &bytes)]),
        ),
    );
    let files = directory_files(root, RECEIPT_REACTION_DIRECTORY, MAX_RECEIPT_REACTION_BYTES)?;
    let mut count = 0_u64;
    for (file, bytes) in files.iter().flatten() {
        let key = file
            .strip_suffix(".json")
            .filter(|key| valid_key(key))
            .ok_or_else(|| refuse_consulted(RECEIPT_REACTION_DIRECTORY))?;
        let record: ReceiptReactionRecord =
            decode_document(bytes).map_err(|_| refuse_consulted(RECEIPT_REACTION_DIRECTORY))?;
        record
            .validate(key)
            .map_err(|_| refuse_consulted(RECEIPT_REACTION_DIRECTORY))?;
        count += 1;
    }
    work.insert(
        "pending_receipt_reactions".to_owned(),
        class(
            count,
            directory_evidence(RECEIPT_REACTION_DIRECTORY, &files),
        ),
    );

    let bytes = consulted(root, "rejection-reactions.json", cap)?;
    let count = bridge
        .pending_rejection_reactions_locked()
        .map_err(|_| refuse_consulted("rejection-reactions.json"))?;
    work.insert(
        "pending_rejection_reactions".to_owned(),
        class(
            count,
            evidence_hash(vec![bytes_evidence("rejection-reactions.json", &bytes)]),
        ),
    );

    let files = directory_files(root, "bang-posts", cap)?;
    let mut count = 0_u64;
    for (file, bytes) in files.iter().flatten() {
        if !file.ends_with(".json") {
            return Err(refuse_consulted("bang-posts"));
        }
        let post: BangPost = decode_document(bytes).map_err(|_| refuse_consulted("bang-posts"))?;
        if file.strip_suffix(".json") != Some(post.operation_id.as_str())
            || post.channel_id.is_empty()
        {
            return Err(refuse_consulted("bang-posts"));
        }
        count += 1;
    }
    work.insert(
        "queued_bang_posts".to_owned(),
        class(count, directory_evidence("bang-posts", &files)),
    );

    let bytes = consulted(root, "reply-window-closures.json", cap)?;
    let (batches, dropped) = bridge
        .read_closure_outbox_unlocked()
        .map_err(|_| refuse_consulted("reply-window-closures.json"))?;
    let count = batches
        .iter()
        .filter(|batch| !(batch.logged && batch.agent_notified && batch.owner_notified))
        .count() as u64;
    let mut row = class(
        count,
        evidence_hash(vec![bytes_evidence("reply-window-closures.json", &bytes)]),
    );
    // A cumulative counter of batches already dropped untold, not
    // pending work: counting it demanded a write-off for closures
    // nothing will ever tell. It stands in the plan and its
    // evidence, outside the count.
    row["dropped_batches"] = json!(dropped);
    work.insert("pending_reply_window_closures".to_owned(), row);

    let bytes = consulted(root, "reply-notices.json", cap)?;
    let count = u64::from(
        bridge
            .read_reply_notices()
            .map_err(|_| refuse_consulted("reply-notices.json"))?
            .is_some_and(|record| record.pending.is_some()),
    );
    work.insert(
        "in_flight_reply_notices".to_owned(),
        class(
            count,
            evidence_hash(vec![bytes_evidence("reply-notices.json", &bytes)]),
        ),
    );
    let bytes = consulted(root, "reply-reminders.json", cap)?;
    let count = u64::from(
        bridge
            .read_reply_reminders()
            .map_err(|_| refuse_consulted("reply-reminders.json"))?
            .is_some_and(|record| record.pending.is_some()),
    );
    work.insert(
        "in_flight_reply_reminders".to_owned(),
        class(
            count,
            evidence_hash(vec![bytes_evidence("reply-reminders.json", &bytes)]),
        ),
    );
    work.insert("owner_alarm_episode".to_owned(), alarm_class(root));
    let checkpoint_bytes = consulted(root, "checkpoint.json", 1 << 20)?
        .ok_or_else(|| refuse_consulted("checkpoint.json"))?;
    let checkpoint: Checkpoint =
        decode_document(&checkpoint_bytes).map_err(|_| refuse_consulted("checkpoint.json"))?;
    validate_checkpoint(&checkpoint).map_err(|_| refuse_consulted("checkpoint.json"))?;

    let bytes = consulted(root, "gap.json", MAX_GAP_DIAGNOSTIC_BYTES)?;
    let mut count = 0_u64;
    if let Some(bytes) = &bytes {
        let gap: GapDiagnostic =
            decode_document(bytes).map_err(|_| refuse_consulted("gap.json"))?;
        gap.validate().map_err(|_| refuse_consulted("gap.json"))?;
        count = u64::from(gap.phase == GapPhase::Unresolved);
    }
    work.insert(
        "unresolved_gap".to_owned(),
        class(
            count,
            evidence_hash(vec![bytes_evidence("gap.json", &bytes)]),
        ),
    );

    let bytes = consulted(root, BOUNDARY_MISMATCH_FILE, MAX_BOUNDARY_MISMATCH_BYTES)?;
    let mut count = 0_u64;
    if let Some(bytes) = &bytes {
        let mismatch: BoundaryMismatch =
            decode_document(bytes).map_err(|_| refuse_consulted(BOUNDARY_MISMATCH_FILE))?;
        mismatch
            .validate()
            .map_err(|_| refuse_consulted(BOUNDARY_MISMATCH_FILE))?;
        count = u64::from(mismatch.names(&checkpoint));
    }
    work.insert(
        "boundary_mismatch".to_owned(),
        class(
            count,
            evidence_hash(vec![bytes_evidence(BOUNDARY_MISMATCH_FILE, &bytes)]),
        ),
    );

    let bytes = consulted(root, "admission.json", MAX_ADMISSION_INTENT_BYTES)?;
    if let Some(bytes) = &bytes {
        let intent: AdmissionIntent =
            decode_document(bytes).map_err(|_| refuse_consulted("admission.json"))?;
        intent
            .validate()
            .map_err(|_| refuse_consulted("admission.json"))?;
    }
    work.insert(
        "admission".to_owned(),
        class(
            u64::from(bytes.is_some()),
            evidence_hash(vec![bytes_evidence("admission.json", &bytes)]),
        ),
    );

    let bytes = consulted(root, "target.json", cap)?;
    let count = u64::from(
        bridge
            .pending_repoint_locked()
            .map_err(|_| refuse_consulted("target.json"))?,
    );
    work.insert(
        "pending_repoint".to_owned(),
        class(
            count,
            evidence_hash(vec![bytes_evidence("target.json", &bytes)]),
        ),
    );

    let bytes = consulted(root, "rebind.json", cap)?;
    let count = u64::from(
        bridge
            .pending_rebind_locked()
            .map_err(|_| refuse_consulted("rebind.json"))?,
    );
    work.insert(
        "pending_rebind".to_owned(),
        class(
            count,
            evidence_hash(vec![bytes_evidence("rebind.json", &bytes)]),
        ),
    );
    let files = directory_files(root, "commit-receipts", MAX_COMMIT_RECEIPT_BYTES)?;
    let mut count = 0_u64;
    for (file, bytes) in files.iter().flatten() {
        if !file.starts_with("slot-") || !file.ends_with(".json") {
            return Err(refuse_consulted("commit-receipts"));
        }
        let receipt: CommitReceipt =
            decode_document(bytes).map_err(|_| refuse_consulted("commit-receipts"))?;
        receipt
            .validate()
            .map_err(|_| refuse_consulted("commit-receipts"))?;
        if receipt.phase == CommitReceiptPhase::Prepared {
            count += 1;
        }
    }
    work.insert(
        "unconfirmed_commit_receipts".to_owned(),
        class(count, directory_evidence("commit-receipts", &files)),
    );

    let files = directory_files(root, "retirements", MAX_RETIREMENT_RECORD_BYTES)?;
    let mut count = 0_u64;
    for (file, bytes) in files.iter().flatten() {
        if !file.starts_with("slot-") || !file.ends_with(".json") {
            return Err(refuse_consulted("retirements"));
        }
        let document: RetirementDocument =
            decode_document(bytes).map_err(|_| refuse_consulted("retirements"))?;
        let incomplete = match document {
            RetirementDocument::Current(mut record) => {
                if record.version == STATE_VERSION {
                    // A chunked v1 header recovery would upgrade;
                    // deregister makes no recovery write.
                    record.version = RETIREMENT_RECORD_VERSION;
                }
                record
                    .validate()
                    .map_err(|_| refuse_consulted("retirements"))?;
                record.phase != RetirementPhase::Retired
            }
            RetirementDocument::LegacyV1(record) => {
                record
                    .validate()
                    .map_err(|_| refuse_consulted("retirements"))?;
                record.phase == LegacyRetirementPhaseV1::Prepared
            }
        };
        if incomplete {
            count += 1;
        }
    }
    work.insert(
        "incomplete_retirements".to_owned(),
        class(count, directory_evidence("retirements", &files)),
    );

    let bytes = consulted(root, "relay-failures.json", cap)?;
    let mut count = 0_u64;
    if let Some(bytes) = &bytes {
        let record: RelayFailures =
            decode_document(bytes).map_err(|_| refuse_consulted("relay-failures.json"))?;
        if record
            .failures
            .iter()
            .any(|(id, failure)| id.is_empty() || failure.count == 0)
        {
            return Err(refuse_consulted("relay-failures.json"));
        }
        count = record.failures.len() as u64;
    }
    work.insert(
        "relay_failures".to_owned(),
        class(
            count,
            evidence_hash(vec![bytes_evidence("relay-failures.json", &bytes)]),
        ),
    );
    let bytes = consulted(root, "relay-alarms.json", cap)?;
    let mut count = 0_u64;
    if let Some(bytes) = &bytes {
        let record: RelayAlarms =
            decode_document(bytes).map_err(|_| refuse_consulted("relay-alarms.json"))?;
        if record
            .alarms
            .iter()
            .any(|alarm| alarm.message_id.is_empty() || alarm.attempts == 0)
        {
            return Err(refuse_consulted("relay-alarms.json"));
        }
        count = record.alarms.len() as u64;
    }
    work.insert(
        "relay_alarms".to_owned(),
        class(
            count,
            evidence_hash(vec![bytes_evidence("relay-alarms.json", &bytes)]),
        ),
    );

    // No publish reservation stands: accepted posts and posted
    // references are inert, and the mutation gate proves no publish
    // is in flight at apply. Both are hashed, as is the checkpoint,
    // so a run or publish since the dry run changes the digest.
    let publishes = consulted(root, PUBLISH_LEDGER_FILE, MAX_PUBLISH_LEDGER_BYTES)?;
    if let Some(bytes) = &publishes {
        let _: PublishLedger =
            decode_document(bytes).map_err(|_| refuse_consulted(PUBLISH_LEDGER_FILE))?;
    }
    let pending_sent = consulted(root, PENDING_SENT_FILE, MAX_PENDING_SENT_BYTES)?;
    if let Some(bytes) = &pending_sent {
        let _: PendingSentRefs =
            decode_document(bytes).map_err(|_| refuse_consulted(PENDING_SENT_FILE))?;
    }
    let other_open = work
        .values()
        .any(|row| row["count"].as_u64().is_some_and(|count| count > 0));
    Ok(Inventory {
        requests,
        replies,
        bridge_json_sha256: bytes_sha256(&bridge_bytes),
        open_work: Value::Object(work),
        inert_evidence: json!({
            "checkpoint_sha256": evidence_hash(vec![(
                "checkpoint.json".to_owned(), bytes_sha256(&checkpoint_bytes)
            )]),
            "publishes_sha256": evidence_hash(vec![
                bytes_evidence(PUBLISH_LEDGER_FILE, &publishes),
                bytes_evidence(PENDING_SENT_FILE, &pending_sent),
            ]),
        }),
        other_open,
        unknown_entries: unknown_entries(root)?,
    })
}

fn path_text(path: &Path) -> PlanResult<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| "a path in the deregister plan is not UTF-8; nothing was changed".to_owned())
}

fn identity(path: &Path) -> Option<(u64, u64)> {
    fs::symlink_metadata(path)
        .ok()
        .map(|metadata| (metadata.dev(), metadata.ino()))
}

fn existing_lock(path: &Path) -> PlanResult<Option<File>> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(format!("cannot inspect lock {}", path.display())),
        Ok(_) => {}
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| format!("cannot open lock {}", path.display()))?;
    let metadata = file
        .metadata()
        .map_err(|_| format!("cannot inspect lock {}", path.display()))?;
    if !metadata.file_type().is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.nlink() != 1
        || metadata.permissions().mode() & 0o077 != 0
    {
        return Err(format!(
            "lock {} is not a private owner-only regular file",
            path.display()
        ));
    }
    Ok(Some(file))
}

struct DeregisterLocks {
    _runner: Option<agent_queue::fsio::HeldLock>,
    _gate: Option<agent_queue::fsio::HeldLock>,
    _state: Option<agent_queue::fsio::HeldLock>,
}

/// Runner lease, mutation gate exclusive, and state lock exclusive,
/// in that order and without waiting. A dry run takes only locks
/// that stand and creates nothing; apply creates the locks it
/// needs after its inode pin is checked.
fn take_locks(state: &Path, create: bool) -> PlanResult<DeregisterLocks> {
    let mut held = Vec::new();
    for (name, label) in [
        (
            ".run.lock",
            "the bridge is running (its runner lease is held)",
        ),
        (
            MUTATION_LOCK,
            "a bridge mutation is in flight (its mutation gate is held)",
        ),
        (".state.lock", "the bridge state lock is held"),
    ] {
        let path = state.join(name);
        let file = if create {
            Some(
                agent::open_private_lock(&path, "chat deregister lock")
                    .map_err(|error| error.to_string())?,
            )
        } else {
            existing_lock(&path)?
        };
        match file {
            None => held.push(None),
            Some(file) => {
                FileExt::try_lock_exclusive(&file)
                    .map_err(|_| format!("{label}; nothing was changed"))?;
                held.push(Some(agent_queue::fsio::HeldLock::unregistered(file)));
            }
        }
    }
    let mut held = held.into_iter();
    Ok(DeregisterLocks {
        _runner: held.next().unwrap_or_default(),
        _gate: held.next().unwrap_or_default(),
        _state: held.next().unwrap_or_default(),
    })
}

fn lexical_absolute(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::RootDir => out = PathBuf::from("/"),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::Normal(word) => out.push(word),
            std::path::Component::Prefix(_) => {}
        }
    }
    out
}

fn nearest_standing(path: &Path) -> Option<(PathBuf, fs::Metadata)> {
    path.ancestors().find_map(|ancestor| {
        fs::symlink_metadata(ancestor)
            .ok()
            .map(|m| (ancestor.to_path_buf(), m))
    })
}

fn normalized(path: &Path) -> PathBuf {
    let lexical = lexical_absolute(path);
    if let Some((ancestor, _)) = nearest_standing(&lexical) {
        if let Ok(canonical) = fs::canonicalize(&ancestor) {
            if let Ok(rest) = lexical.strip_prefix(&ancestor) {
                // `join("")` leaves a trailing slash, and resume
                // compares this spelling with the plan's: a path
                // that stood absent at plan time would never match
                // itself once it stands.
                return if rest.as_os_str().is_empty() {
                    canonical
                } else {
                    canonical.join(rest)
                };
            }
        }
    }
    lexical
}

fn private_real_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| {
        metadata.file_type().is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.permissions().mode() & 0o077 == 0
    })
}

fn default_destination(registry: &Path, bridge_id: &str) -> PathBuf {
    registry.join("archive").join("bridges").join(bridge_id)
}

/// Prove the final archive directory: absent, same filesystem, a
/// private standing parent, and no linked ancestor under the
/// registry. Only an absent default `archive/bridges` may be made.
fn prove_destination(
    given: &Path,
    registry: &Path,
    source: &Path,
    bridge_id: &str,
    index: Option<&Path>,
) -> PlanResult<PathBuf> {
    let lexical = lexical_absolute(given);
    // A linked ancestor at or under the registry refuses before
    // any canonical spelling can hide it (#3085). Each standing
    // prefix is judged by where it sits, which is its parent
    // canonicalised beside its own name, never by where the link
    // points: `REGISTRY/archive` pointing at another private
    // directory sits under the registry however the destination
    // is spelled, through an alias of a parent included. A link
    // whose target lands at or under the registry refuses too,
    // so an external alias cannot carry the destination in
    // either. A link wholly above the registry, pointing at an
    // ancestor of it, is the operator's own tree and stays
    // allowed. A prefix whose parent cannot be canonicalised
    // cannot be placed, so it refuses rather than guessing.
    {
        let mut place = PathBuf::new();
        for component in lexical.components() {
            place.push(component);
            if place == lexical {
                break;
            }
            if !fs::symlink_metadata(&place).is_ok_and(|metadata| metadata.file_type().is_symlink())
            {
                continue;
            }
            let sits = match (place.parent(), place.file_name()) {
                (Some(parent), Some(name)) => fs::canonicalize(parent).map(|p| p.join(name)).ok(),
                _ => None,
            };
            if sits
                .as_deref()
                .is_none_or(|sits| sits.starts_with(registry))
                || fs::canonicalize(&place).is_ok_and(|target| target.starts_with(registry))
            {
                return Err(format!(
                    "{} is a link; an archive ancestor under the registry may not be",
                    place.display()
                ));
            }
        }
    }
    let destination = normalized(given);
    let is_default = destination == default_destination(registry, bridge_id);
    match fs::symlink_metadata(&destination) {
        Ok(_) => {
            return Err(format!(
                "archive destination {} already exists; nothing was changed",
                destination.display()
            ))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => {
            return Err(format!(
                "cannot prove archive destination {} absent; nothing was changed",
                destination.display()
            ))
        }
    }
    if destination.starts_with(source)
        || destination.starts_with(registry.join(crate::chat_lookup::BRIDGES))
        || index.is_some_and(|index| destination.starts_with(normalized(index)))
    {
        return Err(
            "the archive destination may not be the source, inside it, under \
             REGISTRY/bridges, or under the bridge index; nothing was changed"
                .to_owned(),
        );
    }
    let parent = destination
        .parent()
        .ok_or_else(|| "the archive destination has no parent".to_owned())?;
    match fs::symlink_metadata(parent) {
        Ok(_) => {
            if !private_real_directory(parent) {
                return Err(format!(
                    "archive parent {} is not a real private directory of this user",
                    parent.display()
                ));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound && is_default => {
            let archive = registry.join("archive");
            if fs::symlink_metadata(&archive).is_ok() && !private_real_directory(&archive) {
                return Err(format!(
                    "archive parent {} is not a real private directory of this user",
                    archive.display()
                ));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(format!(
                "archive parent {} does not stand; an explicit parent must already stand",
                parent.display()
            ))
        }
        Err(_) => {
            return Err(format!(
                "cannot inspect archive parent {}",
                parent.display()
            ))
        }
    }
    let source_dev = fs::metadata(source)
        .map(|metadata| metadata.dev())
        .map_err(|_| "cannot inspect the bridge state".to_owned())?;
    let ancestor = nearest_standing(&destination)
        .ok_or_else(|| "the archive destination has no standing ancestor".to_owned())?;
    let ancestor_dev = fs::metadata(&ancestor.0)
        .map(|metadata| metadata.dev())
        .unwrap_or_else(|_| ancestor.1.dev());
    if ancestor_dev != source_dev {
        return Err(format!(
            "{} and {} are on different filesystems; deregister is same-filesystem only. \
             Stop the bridge, copy the directory with its permissions (cp -a), and check it \
             with `agentctl chat status --bridge-state NEW`; a manual copy makes no journal \
             and removes no claim",
            source.display(),
            destination.display()
        ));
    }
    Ok(destination)
}

struct OtherState {
    identity: (u64, u64),
    requests: Vec<RequestRecord>,
    replies: Vec<ReplyRecord>,
}

/// Another bridge, read one at a time under a shared state lock
/// tried without waiting where the file stands, so two
/// deregistrations cannot deadlock.
fn read_other(
    canonical: &Path,
) -> std::result::Result<(Vec<RequestRecord>, Vec<ReplyRecord>), &'static str> {
    let _lock = match existing_lock(&canonical.join(".state.lock")) {
        Ok(None) => None,
        Ok(Some(file)) => {
            FileExt::try_lock_shared(&file).map_err(|_| "state_contended")?;
            Some(agent_queue::fsio::HeldLock::unregistered(file))
        }
        Err(_) => return Err("requests_unreadable"),
    };
    let bridge = BridgeState::inspect(canonical).map_err(|_| "requests_unreadable")?;
    let requests = bridge
        .request_records()
        .map_err(|_| "requests_unreadable")?
        .into_iter()
        .map(|(record, _)| record)
        .collect();
    let replies = bridge
        .reply_records()
        .map_err(|_| "requests_unreadable")?
        .into_iter()
        .map(|(record, _)| record)
        .collect();
    Ok((requests, replies))
}

fn in_scope(group: &crate::chat_lookup::DiscoveryGroup, registry: &Path) -> bool {
    group
        .registries
        .iter()
        .any(|known| crate::chat_lookup::same_registry(known, registry))
}

struct PlanBuilt {
    plan: Value,
    refusal: Option<String>,
    damaged: bool,
    tombstones: bool,
    queue_rows: Vec<Value>,
    requires_write_off: bool,
}

fn queue_plan_row(row: &Evidence, target: &str) -> Value {
    let generation = row.generation.as_ref();
    let agent = generation
        .map(|g| g.name.clone())
        .unwrap_or_else(|| target.to_owned());
    let token_hash = generation
        .map(|g| bytes_sha256(g.token.as_bytes())[..12].to_owned())
        .unwrap_or_default();
    let entry_hash = generation
        .and_then(|g| g.queue.as_ref())
        .map(|queue| bytes_sha256(queue.as_os_str().as_encoded_bytes()))
        .unwrap_or_default();
    json!({
        "queue": format!("{agent} ({})", row.kind),
        "kind": row.kind,
        "agent": agent,
        "generation": format!("sha256:{token_hash}"),
        "entry_sha256": entry_hash,
        "state": row.state_code,
        "verdict": row.verdict.code(),
        "warnings": if row.kind == "live" && row.state_code != "processed" {
            json!([
                "a drain race may still type the prompt",
                "a failed copy may already have reached the agent",
                "a later reply is fenced",
            ])
        } else {
            json!([])
        },
    })
}

fn build_plan(
    registry: &Path,
    source: &Path,
    bridge: &BridgeState,
    successor_given: Option<&Path>,
    archive_to: Option<&Path>,
    now_millis: u64,
    index: Option<&Path>,
) -> PlanResult<PlanBuilt> {
    let source_identity =
        identity(source).ok_or_else(|| "cannot inspect the bridge state".to_owned())?;
    let bridge_id = crate::chat_lookup::bridge_id(source);
    let scan = crate::chat_lookup::discovery_scan(registry, index);
    let destination = prove_destination(
        &archive_to
            .map(Path::to_path_buf)
            .unwrap_or_else(|| default_destination(registry, &bridge_id)),
        registry,
        source,
        &bridge_id,
        scan.index.as_deref(),
    )?;
    let subject = scan
        .groups
        .iter()
        .find(|group| {
            group
                .canonical
                .as_deref()
                .and_then(identity)
                .is_some_and(|found| found == source_identity)
        })
        .ok_or_else(|| {
            "the bridge has no proved claim in this registry scope; nothing was changed".to_owned()
        })?;
    if subject.registries.len() > 1 {
        return Err(
            "the bridge is claimed for another registry too; nothing was changed".to_owned(),
        );
    }
    if !in_scope(subject, registry) || subject.candidate.is_none() {
        return Err(
            "the bridge has no proved readable claim in this registry scope; \
             nothing was changed"
                .to_owned(),
        );
    }
    let mut claims = Vec::new();
    let mut entry_names = Vec::new();
    for claim in &subject.claims {
        let (device, inode) = claim
            .identity
            .ok_or_else(|| "a discovery claim vanished while it was read".to_owned())?;
        let kind = if claim.source == "index" {
            "index"
        } else if claim.link_target.is_some() {
            "registry_link"
        } else {
            if claim.claim_path != source {
                return Err("a real registry claim is not the canonical state place; \
                     nothing was changed"
                    .to_owned());
            }
            "registry_directory"
        };
        if let Some(name) = &claim.entry_name {
            entry_names.push(name.clone());
        }
        claims.push(json!({
            "kind": kind,
            "path": path_text(&claim.claim_path)?,
            "device": device.to_string(),
            "inode": inode.to_string(),
            "entry_name": claim.entry_name,
            "link_target": claim.link_target.as_deref().map(path_text).transpose()?,
            "index_bytes_sha256": claim.index_bytes_sha256,
            "claimed_state": path_text(&claim.state)?,
            "claimed_registry": path_text(&normalized(&claim.registry))?,
        }));
    }
    claims.sort_by(|left, right| {
        (left["kind"].as_str(), left["path"].as_str())
            .cmp(&(right["kind"].as_str(), right["path"].as_str()))
    });

    let successor = match successor_given {
        None => None,
        Some(path) => {
            let canonical = fs::canonicalize(path)
                .map_err(|_| "the successor state cannot be read".to_owned())?;
            let found = identity(&canonical)
                .ok_or_else(|| "the successor state cannot be read".to_owned())?;
            if found == source_identity {
                return Err("the successor is the bridge itself".to_owned());
            }
            Some((canonical, found))
        }
    };
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut damaged = false;
    for item in &scan.unchecked {
        *counts.entry(item.code.to_owned()).or_default() += 1;
        damaged = true;
    }
    let mut others: Vec<OtherState> = Vec::new();
    let mut successor_seen = successor.is_none();
    for group in &scan.groups {
        let group_identity = group.canonical.as_deref().and_then(identity);
        if group_identity == Some(source_identity) || !in_scope(group, registry) {
            continue;
        }
        if group.gone {
            *counts.entry("gone".to_owned()).or_default() += 1;
            continue;
        }
        let code = group.unchecked.as_ref().map(|item| item.code);
        if let Some(code) = code {
            *counts.entry(code.to_owned()).or_default() += 1;
        }
        let is_successor = successor
            .as_ref()
            .is_some_and(|(_, found)| group_identity == Some(*found));
        if is_successor {
            successor_seen = group.candidate.is_some();
            if !successor_seen {
                return Err(
                    "the successor is not a discovered journal-free candidate in scope".to_owned(),
                );
            }
        }
        if code == Some("deregistered") {
            continue;
        }
        let readable = group.candidate.is_some()
            || matches!(
                code,
                Some("deregistration_incomplete" | "deregistration_unreadable")
            );
        if !readable {
            damaged = true;
            continue;
        }
        let (Some(canonical), Some(found)) = (&group.canonical, group_identity) else {
            damaged = true;
            continue;
        };
        match read_other(canonical) {
            Ok((requests, replies)) => others.push(OtherState {
                identity: found,
                requests,
                replies,
            }),
            Err(code) => {
                if is_successor {
                    return Err(format!(
                        "the successor cannot be read ({code}); nothing was changed"
                    ));
                }
                *counts.entry(code.to_owned()).or_default() += 1;
                damaged = true;
            }
        }
    }
    if !successor_seen {
        return Err("the successor is not a discovered candidate in scope".to_owned());
    }
    let registry_snapshot = crate::chat_stranded::Registry::read(registry);
    if registry_snapshot.missing_root {
        return Err("the registry does not exist".to_owned());
    }
    if !registry_snapshot.problems.is_empty() {
        *counts.entry("registry_unreadable".to_owned()).or_default() +=
            registry_snapshot.problems.len() as u64;
        // Not discovery damage: the queue derivation judges each
        // problem against the request it could hide, as an unknown
        // row that refuses with or without a tombstone. Folding
        // them in here both let an unreadable target archive (no
        // tombstone, no refusal) and refused an unrelated problem
        // beside a proved queue.
    }
    let inventory = inventory(bridge, now_millis)?;
    let sent = sent_reply_keys(&inventory.replies);
    let successor_state = successor
        .as_ref()
        .and_then(|(_, found)| others.iter().find(|other| other.identity == *found));
    let mut open_rows = Vec::new();
    let mut journal_rows = Vec::new();
    let mut refusal: Option<String> = None;
    let mut tombstones = false;
    let mut uncovered = false;
    for record in inventory
        .requests
        .iter()
        .filter(|record| request_open(record, &sent))
    {
        let covered = successor_state.is_some_and(|other| {
            let other_sent = sent_reply_keys(&other.replies);
            other.requests.iter().any(|found| {
                found.key == record.key
                    && (other_sent.contains(&found.key) || request_open(found, &other_sent))
            })
        });
        let protected = others
            .iter()
            .any(|other| other.requests.iter().any(|found| found.key == record.key));
        if !covered {
            uncovered = true;
        }
        let agent = record.agent_for(&bridge.config.agent_name);
        let resolution = crate::chat_stranded::classify(
            &agent,
            record.target_token.as_deref(),
            &registry_snapshot,
            now_millis as f64 / 1_000.0,
        );
        let mut queues = Vec::new();
        if !protected {
            if matches!(
                resolution,
                crate::chat_stranded::Resolution::JournalWait { .. }
            ) {
                refusal.get_or_insert_with(|| {
                    "a request target is in a rename or revive journal; wait for it to \
                     finish, then run a new dry run"
                        .to_owned()
                });
            } else {
                for row in derive_queue_rows(
                    &registry_snapshot,
                    &resolution,
                    &agent,
                    record.target_token.as_deref(),
                    &record.delivery_message_id,
                    now_millis as f64 / 1_000.0,
                    None,
                ) {
                    match row.verdict {
                        Verdict::TombstoneOnly | Verdict::Unknown => {
                            refusal.get_or_insert_with(|| {
                                "an ambiguous queue refuses: wait for the drain, revive, \
                                 or rename, repair the queue, or settle the request first"
                                    .to_owned()
                            });
                        }
                        Verdict::Typed if record.phase != RequestPhase::Delivered => {
                            refusal.get_or_insert_with(|| {
                                "an undelivered request was typed; nothing was changed".to_owned()
                            });
                        }
                        _ => {}
                    }
                    let plan_row = queue_plan_row(&row, &agent);
                    queues.push(plan_row.clone());
                    let final_row = row.kind == "archived" || row.state_code == "processed";
                    if row.kind == "live" && row.state_code != "processed" {
                        tombstones = true;
                    }
                    journal_rows.push(json!({
                        "key": record.key,
                        "message_id": record.delivery_message_id,
                        "queue": plan_row["queue"],
                        "kind": row.kind,
                        "agent": plan_row["agent"],
                        "generation": plan_row["generation"],
                        "entry_sha256": plan_row["entry_sha256"],
                        "planned_state": row.state_code,
                        "planned_verdict": row.verdict.code(),
                        "final_state": final_row.then(|| row.state_code.clone()),
                        "final_verdict": final_row.then(|| row.verdict.code()),
                        "queue_path": row.generation.as_ref()
                            .filter(|_| row.kind == "live")
                            .and_then(|g| g.queue.as_ref())
                            .map(|path| path.display().to_string()),
                        "generation_token": row.generation.as_ref()
                            .filter(|_| row.kind == "live")
                            .map(|g| g.token.clone()),
                        // Private journal only, for the recheck before
                        // each tombstone: a rename or revive starting
                        // after the re-proof, or the same token under
                        // another adapter, must block rather than
                        // tombstone a queue that is no longer proved.
                        "adapter": row.generation.as_ref()
                            .filter(|_| row.kind == "live")
                            .map(|g| g.adapter.clone()),
                        "target_agent": agent,
                        "target_token": record.target_token,
                        "protected": false,
                    }));
                }
            }
        }
        open_rows.push(json!({
            "key": record.key,
            "phase": request_phase_name(&record.phase),
            "target_agent": agent,
            "resolution": resolution.class(),
            "successor_covered": covered,
            "queue_id_protected": protected,
            "queues": queues,
        }));
    }
    let restore = crate::restore::RestoreConfig::load_quiet(registry)
        .map_err(|_| "restore settings cannot be read; nothing was changed".to_owned())?;
    let mut opt_out = Vec::new();
    for key in ["bridge_alerts", "bridge_alerts_opt_out"] {
        match crate::profiles::setting_value(registry, key) {
            crate::profiles::SettingValue::Absent => {}
            crate::profiles::SettingValue::Problem(_) => {
                return Err("alert settings cannot be read; nothing was changed".to_owned())
            }
            crate::profiles::SettingValue::Value(value) => {
                if key == "bridge_alerts" {
                    if !value.is_boolean() {
                        return Err("alert settings cannot be read; nothing was changed".to_owned());
                    }
                } else {
                    let words = value.as_array().ok_or_else(|| {
                        "alert settings cannot be read; nothing was changed".to_owned()
                    })?;
                    for word in words {
                        let word = word.as_str().ok_or_else(|| {
                            "alert settings cannot be read; nothing was changed".to_owned()
                        })?;
                        if word == bridge_id || entry_names.iter().any(|name| name == word) {
                            opt_out.push(word.to_owned());
                        }
                    }
                }
            }
        }
    }
    let plan = json!({
        "registry": path_text(registry)?,
        "state": path_text(source)?,
        "device": source_identity.0.to_string(),
        "inode": source_identity.1.to_string(),
        "bridge_id": bridge_id,
        "target_agent": bridge.config.agent_name,
        "bridge_json_sha256": inventory.bridge_json_sha256,
        "claims": claims,
        "successor": successor.as_ref().map(|(path, found)| json!({
            "state": path.display().to_string(),
            "device": found.0.to_string(),
            "inode": found.1.to_string(),
        })),
        "destination": path_text(&destination)?,
        "open_work": inventory.open_work,
        "inert_evidence": inventory.inert_evidence,
        "open_requests": open_rows,
        "discovery": {
            "index_on": scan.index.is_some(),
            "counts": counts,
            "limit": "with the index off, or for a state registered only in another \
                      registry or nowhere, a same-key owner is not seen and its queue ID \
                      can be tombstoned",
        },
        "restore_units": {
            "early": restore.early_units,
            "late": restore.units,
        },
        "bridge_alerts_opt_out": opt_out,
        "unknown_state_entries": inventory.unknown_entries,
    });
    Ok(PlanBuilt {
        plan,
        refusal,
        damaged,
        tombstones,
        queue_rows: journal_rows,
        requires_write_off: inventory.other_open || uncovered,
    })
}

/// One `chat deregister` command, as the CLI parsed it.
#[derive(Clone, Debug)]
pub(crate) struct DeregisterOptions {
    pub(crate) registry: PathBuf,
    pub(crate) bridge: Option<String>,
    pub(crate) bridge_state: Option<PathBuf>,
    pub(crate) successor_state: Option<PathBuf>,
    pub(crate) archive_to: Option<PathBuf>,
    pub(crate) apply: bool,
    pub(crate) expected_bridge_id: Option<String>,
    pub(crate) expected_state: Option<String>,
    pub(crate) expected_plan_sha256: Option<String>,
    pub(crate) reason: Option<String>,
    pub(crate) by: Option<String>,
    pub(crate) default_author: String,
    pub(crate) write_off_open_work: bool,
    pub(crate) now_millis: u64,
    pub(crate) index: Option<PathBuf>,
}

fn blank_report(state: Option<&Path>, destination: Option<&Path>) -> Value {
    json!({
        "schema": DEREGISTER_SCHEMA,
        "applied": false,
        "stage": Value::Null,
        "state": state.map(|path| path.display().to_string()),
        "destination": destination.map(|path| path.display().to_string()),
        "bridge_id": state.map(crate::chat_lookup::bridge_id),
        "archive_bridge_id": destination.map(crate::chat_lookup::bridge_id),
        "deregistration_id": Value::Null,
        "plan": Value::Null,
        "plan_sha256": Value::Null,
        "requires_write_off": Value::Null,
        "reason": Value::Null,
        "author": Value::Null,
        "refused": Value::Null,
        "partial": Value::Null,
        "next": Value::Null,
    })
}

fn refused_report(
    state: Option<&Path>,
    destination: Option<&Path>,
    reason: String,
    code: i32,
) -> (Value, i32) {
    let mut report = blank_report(state, destination);
    report["refused"] = json!(reason);
    report["next"] = json!("repair the refusal, then run a new dry run");
    (report, code)
}

fn journal_report(journal: &Value, standing: &Path, code: i32) -> (Value, i32) {
    let plan = &journal["plan"];
    let complete = journal["stage"] == "complete";
    let mut report = blank_report(
        plan["state"].as_str().map(Path::new),
        plan["destination"].as_str().map(Path::new),
    );
    // Only a complete outcome this command owns is applied. A
    // complete journal that appeared during a fresh apply, or one
    // a differing apply meets, stops at 75 and applies nothing.
    report["applied"] = json!(complete && code == 0);
    report["stage"] = journal["stage"].clone();
    report["bridge_id"] = plan["bridge_id"].clone();
    report["deregistration_id"] = journal["deregistration_id"].clone();
    report["plan"] = plan.clone();
    report["plan_sha256"] = journal["plan_sha256"].clone();
    report["requires_write_off"] = journal["requires_write_off"].clone();
    // The reason stands in the private journal and this report,
    // never in a tombstone, provider call, or watcher notice.
    report["reason"] = journal["reason"].clone();
    report["author"] = journal["author"].clone();
    if !complete {
        report["partial"] = json!(format!(
            "deregistration is {} and the state stands at {}{}",
            journal["stage"].as_str().unwrap_or("incomplete"),
            standing.display(),
            journal["blocked_reason"]
                .as_str()
                .map(|reason| format!(": {reason}"))
                .unwrap_or_default()
        ));
        report["next"] = json!(
            "rerun the original apply command; once the claims are gone, \
             `chat status --bridge-state DESTINATION` is how it is seen"
        );
    } else {
        report["next"] = json!("the archive is complete; there is no undo");
    }
    (report, code)
}

fn checked_text(
    value: &str,
    label: &str,
    maximum: usize,
    one_line: bool,
) -> std::result::Result<(), String> {
    if value.trim().is_empty()
        || value.chars().count() > maximum
        || value.contains('\0')
        || (one_line && value.contains(['\n', '\r']))
        || value.chars().any(invalid_rendered_character)
    {
        return Err(format!(
            "{label} must be {} of at most {maximum} characters",
            if one_line {
                "one nonempty line"
            } else {
                "nonempty"
            }
        ));
    }
    Ok(())
}

/// One journal write: a private temporary synced, renamed over
/// the journal (no-replace for the first), and the state directory
/// synced, so a power loss cannot lose a fence a report claimed.
fn write_journal(state: &Path, journal: &mut Value, first: bool) -> PlanResult<()> {
    journal["updated_at_millis"] = json!(unix_millis());
    let mut bytes =
        serde_json::to_vec_pretty(journal).map_err(|_| "cannot encode the journal".to_owned())?;
    bytes.push(b'\n');
    let random = random_bytes().map_err(|_| "cannot draw a journal temporary name".to_owned())?;
    let temporary = state.join(format!(
        ".deregistration.json.{}.{:02x}{:02x}.tmp",
        std::process::id(),
        random[0],
        random[1]
    ));
    let write = (|| -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        if first {
            crate::chat_lookup::rename_no_replace(&temporary, &state.join(DEREGISTRATION_FILE))
        } else {
            fs::rename(&temporary, state.join(DEREGISTRATION_FILE))
        }
    })();
    if let Err(error) = write {
        let _ = fs::remove_file(&temporary);
        return Err(format!("cannot write the deregistration journal: {error}"));
    }
    crate::chat_lookup::sync_directory(state)
        .map_err(|error| format!("cannot sync the deregistration journal: {error}"))
}

fn own_tombstone(queue: &Path, message_id: &str, reason: &str) -> bool {
    let file = format!("{message_id}.json");
    for (path, key) in [
        (queue.join("cancel").join(&file), "reason"),
        (queue.join("cancelled").join(&file), "cancel_detail"),
    ] {
        if fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .is_some_and(|value| value[key] == reason)
        {
            return true;
        }
    }
    false
}

/// Same-key ownership scanned again immediately before the first
/// tombstone of a run. The window between this scan and a queue
/// write is a named limit.
fn rescan_owners(
    registry: &Path,
    source_identity: (u64, u64),
    index: Option<&Path>,
) -> PlanResult<BTreeSet<String>> {
    let scan = crate::chat_lookup::discovery_scan(registry, index);
    if !scan.unchecked.is_empty() {
        return Err("discovery is damaged beside a tombstone".to_owned());
    }
    let mut keys = BTreeSet::new();
    for group in &scan.groups {
        let found = group.canonical.as_deref().and_then(identity);
        if found == Some(source_identity) || !in_scope(group, registry) || group.gone {
            continue;
        }
        let code = group.unchecked.as_ref().map(|item| item.code);
        if code == Some("deregistered") {
            continue;
        }
        if group.candidate.is_none()
            && !matches!(
                code,
                Some("deregistration_incomplete" | "deregistration_unreadable")
            )
        {
            return Err("discovery is damaged beside a tombstone".to_owned());
        }
        let Some(canonical) = &group.canonical else {
            return Err("discovery is damaged beside a tombstone".to_owned());
        };
        let (requests, _) = read_other(canonical)
            .map_err(|_| "discovery is damaged beside a tombstone".to_owned())?;
        keys.extend(requests.into_iter().map(|record| record.key));
    }
    Ok(keys)
}

fn create_default_parents(registry: &Path, destination: &Path, bridge_id: &str) -> PlanResult<()> {
    if destination != default_destination(registry, bridge_id) {
        return Ok(());
    }
    for place in [registry.join("archive"), registry.join("archive/bridges")] {
        match fs::DirBuilder::new().mode(0o700).create(&place) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(format!("cannot create {}: {error}", place.display())),
        }
        if !private_real_directory(&place) {
            return Err(format!(
                "archive parent {} is not a real private directory of this user",
                place.display()
            ));
        }
        if let Some(parent) = place.parent() {
            crate::chat_lookup::sync_directory(parent)
                .map_err(|error| format!("cannot sync {}: {error}", parent.display()))?;
        }
    }
    Ok(())
}

/// Remove one recorded link or index claim, rechecked immediately
/// before its unlink. An absent claim is done, one that no longer
/// claims the subject is superseded and untouched, and one that
/// still claims it in an altered form blocks.
fn remove_one_claim(claim: &Value, plan: &Value) -> PlanResult<String> {
    if claim["kind"] == "registry_directory" {
        return Ok("removed_by_rename".to_owned());
    }
    let path = Path::new(claim["path"].as_str().unwrap_or_default());
    let subject = (
        plan["device"]
            .as_str()
            .unwrap_or_default()
            .parse()
            .unwrap_or(0),
        plan["inode"]
            .as_str()
            .unwrap_or_default()
            .parse()
            .unwrap_or(0),
    );
    let recorded = (
        claim["device"]
            .as_str()
            .unwrap_or_default()
            .parse()
            .unwrap_or(0),
        claim["inode"]
            .as_str()
            .unwrap_or_default()
            .parse()
            .unwrap_or(0),
    );
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok("absent".to_owned()),
        Err(_) => return Err(format!("cannot inspect claim {}", path.display())),
        Ok(_) => {}
    }
    let old = Path::new(plan["state"].as_str().unwrap_or_default());
    let destination = Path::new(plan["destination"].as_str().unwrap_or_default());
    let exact;
    let claims_subject;
    if claim["kind"] == "registry_link" {
        let resolved = fs::metadata(path).map(|m| (m.dev(), m.ino())).ok();
        if resolved.is_some_and(|found| found != subject) {
            return Ok("superseded".to_owned());
        }
        let target = fs::read_link(path).ok();
        exact = identity(path) == Some(recorded)
            && target.as_deref().and_then(|t| t.to_str()) == claim["link_target"].as_str();
        let aimed = target.as_ref().map(|target| {
            if target.is_absolute() {
                normalized(target)
            } else {
                normalized(&path.parent().unwrap_or(Path::new("/")).join(target))
            }
        });
        claims_subject = resolved == Some(subject)
            || aimed.as_deref() == Some(old)
            || aimed.as_deref() == Some(destination);
    } else {
        let bytes = fs::read(path).unwrap_or_default();
        let entry: Option<Value> = serde_json::from_slice(&bytes).ok();
        let state = entry
            .as_ref()
            .and_then(|entry| entry["state"].as_str())
            .map(PathBuf::from);
        let resolved = state
            .as_deref()
            .and_then(|state| fs::metadata(state).ok())
            .map(|m| (m.dev(), m.ino()));
        if resolved.is_some_and(|found| found != subject) {
            return Ok("superseded".to_owned());
        }
        exact = identity(path) == Some(recorded)
            && claim["index_bytes_sha256"].as_str() == Some(bytes_sha256(&bytes).as_str());
        claims_subject = entry.is_none()
            || resolved == Some(subject)
            || state.as_deref().map(normalized).as_deref() == Some(old)
            || state.as_deref().map(normalized).as_deref() == Some(destination);
    }
    if !exact {
        return if claims_subject {
            Err(format!(
                "claim {} still claims the bridge in an altered form",
                path.display()
            ))
        } else {
            Ok("superseded".to_owned())
        };
    }
    fs::remove_file(path)
        .map_err(|error| format!("cannot remove claim {}: {error}", path.display()))?;
    if let Some(parent) = path.parent() {
        crate::chat_lookup::sync_directory(parent)
            .map_err(|error| format!("cannot sync {}: {error}", parent.display()))?;
    }
    Ok("removed".to_owned())
}

fn blocked(journal: &mut Value, standing: &Path, reason: String) -> (Value, i32) {
    journal["blocked_reason"] = json!(reason.clone());
    if let Err(error) = write_journal(standing, journal, false) {
        // The report must not claim a stage or a durable blocked
        // reason the journal does not hold, so a failed write
        // rereads the disk: an in-memory stage advance that never
        // landed is not where the state stands.
        if let Deregistration::Valid(disk) = deregistration(standing) {
            *journal = disk;
        }
        journal["blocked_reason"] = json!(format!(
            "{reason}; the journal write also failed ({error}), so the journal on disk may \
             not show this stop"
        ));
    }
    journal_report(journal, standing, 75)
}

/// Advance the journal stage, never backward: a resume at the
/// destination whose claims are already gone must not rewrite
/// `claims_removed` as `renamed` on its way through.
fn advance_stage(journal: &mut Value, stage: &str) {
    let rank = |name: Option<&str>| {
        STAGES
            .iter()
            .position(|known| Some(*known) == name)
            .unwrap_or(0)
    };
    if rank(Some(stage)) > rank(journal["stage"].as_str()) {
        journal["stage"] = json!(stage);
    }
}

/// Why one tombstone in the plan may no longer go in, judged on a
/// registry read fresh immediately before it: a rename or revive
/// that started after the re-proof is a `JournalWait` again, and
/// a journal the snapshot cannot read could be hiding one. The
/// token and adapter recheck is `still_registered`, beside this.
fn queue_wait(registry: &Path, row: &Value) -> Option<String> {
    let snapshot = crate::chat_stranded::Registry::read(registry);
    if snapshot.missing_root
        || snapshot.problems.iter().any(|problem| {
            problem.contains("journal cannot be read")
                || problem.contains("journals cannot be listed")
        })
    {
        return Some(
            "the registry cannot be read beside a tombstone; repair it, then rerun the \
             original apply command"
                .to_owned(),
        );
    }
    let now = unix_millis() as f64 / 1_000.0;
    let target = row["target_agent"]
        .as_str()
        .unwrap_or_else(|| row["agent"].as_str().unwrap_or_default());
    for (name, token) in [
        (target, row["target_token"].as_str()),
        (
            row["agent"].as_str().unwrap_or_default(),
            row["generation_token"].as_str(),
        ),
    ] {
        if matches!(
            crate::chat_stranded::classify(name, token, &snapshot, now),
            crate::chat_stranded::Resolution::JournalWait { .. }
        ) {
            return Some(
                "a request target entered a rename or revive journal; wait for it to \
                 finish, then rerun the original apply command"
                    .to_owned(),
            );
        }
    }
    None
}

/// Queues, rename, claims, and completion from the journal and
/// where the inode stands, so a crash at any boundary resumes
/// with the same command. A race after the journal does not undo
/// a write-off the plan warned about; an unknown race blocks.
fn finish_apply(
    journal: &mut Value,
    standing: &Path,
    registry: &Path,
    index: Option<&Path>,
) -> (Value, i32) {
    let mut standing = standing.to_path_buf();
    let plan = journal["plan"].clone();
    let old = PathBuf::from(plan["state"].as_str().unwrap_or_default());
    let destination = PathBuf::from(plan["destination"].as_str().unwrap_or_default());
    let subject = (
        plan["device"]
            .as_str()
            .unwrap_or_default()
            .parse()
            .unwrap_or(0),
        plan["inode"]
            .as_str()
            .unwrap_or_default()
            .parse()
            .unwrap_or(0),
    );
    if journal["stage"] == "complete" {
        return journal_report(journal, &standing, 0);
    }
    journal["blocked_reason"] = Value::Null;
    let open_rows = journal["queue_rows"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|row| row["final_state"].is_null()));
    if open_rows {
        let owners = match rescan_owners(registry, subject, index) {
            Ok(owners) => owners,
            Err(reason) => return blocked(journal, &standing, reason),
        };
        let reason = format!(
            "chat deregister {}",
            journal["deregistration_id"].as_str().unwrap_or_default()
        );
        let total = journal["queue_rows"].as_array().map_or(0, Vec::len);
        for index in 0..total {
            if !journal["queue_rows"][index]["final_state"].is_null() {
                continue;
            }
            let row = journal["queue_rows"][index].clone();
            if owners.contains(row["key"].as_str().unwrap_or_default()) {
                journal["queue_rows"][index]["protected"] = json!(true);
                journal["queue_rows"][index]["final_state"] = json!("protected");
                journal["queue_rows"][index]["final_verdict"] = json!("protected");
                if let Err(error) = write_journal(&standing, journal, false) {
                    return blocked(journal, &standing, error);
                }
                continue;
            }
            let (Some(queue), Some(token), Some(message_id)) = (
                row["queue_path"].as_str().map(PathBuf::from),
                row["generation_token"].as_str(),
                row["message_id"].as_str(),
            ) else {
                return blocked(
                    journal,
                    &standing,
                    "a journal queue row is incomplete".to_owned(),
                );
            };
            let (state_code, verdict) = if own_tombstone(&queue, message_id, &reason) {
                // A crash between the tombstone and its journal sync:
                // never a reconstructed not_typed.
                match agent_queue::queue::message_state(&queue, message_id) {
                    Ok(Some(agent_queue::queue::MessageState::Processed)) => {
                        ("processed".to_owned(), "typed")
                    }
                    Ok(_) => ("own_tombstone".to_owned(), "may_have_been_typed"),
                    Err(_) => {
                        return blocked(journal, &standing, "a queue race is unknown".to_owned())
                    }
                }
            } else {
                if let Some(wait) = queue_wait(registry, &row) {
                    return blocked(journal, &standing, wait);
                }
                let generation = crate::chat_stranded::Generation {
                    name: row["agent"].as_str().unwrap_or_default().to_owned(),
                    token: token.to_owned(),
                    lifecycle: String::new(),
                    adapter: row["adapter"].as_str().unwrap_or_default().to_owned(),
                    revived_from: None,
                    former_tokens: Vec::new(),
                    queue: Some(queue.clone()),
                    archive_entry: None,
                };
                if !still_registered(&generation) {
                    return blocked(
                        journal,
                        &standing,
                        "a queue generation changed in the registry".to_owned(),
                    );
                }
                let (_, code, verdict) = tombstone_live(&queue, message_id, &reason);
                if code == "unreadable"
                    || code == "tombstone_not_written"
                    || verdict == Verdict::Unknown
                {
                    return blocked(journal, &standing, "a queue race is unknown".to_owned());
                }
                (code, verdict.code())
            };
            journal["queue_rows"][index]["final_state"] = json!(state_code);
            journal["queue_rows"][index]["final_verdict"] = json!(verdict);
            if let Err(error) = write_journal(&standing, journal, false) {
                return blocked(journal, &standing, error);
            }
        }
    }
    if standing == old {
        advance_stage(journal, "queues_done");
        if let Err(error) = write_journal(&standing, journal, false) {
            return blocked(journal, &standing, error);
        }
        if let Err(error) = create_default_parents(
            registry,
            &destination,
            plan["bridge_id"].as_str().unwrap_or_default(),
        ) {
            return blocked(journal, &standing, error);
        }
        if identity(&old) != Some(subject) {
            return blocked(
                journal,
                &standing,
                "the state inode changed before the rename".to_owned(),
            );
        }
        if let Err(error) = crate::chat_lookup::rename_no_replace(&old, &destination) {
            return blocked(
                journal,
                &standing,
                format!("the archive rename failed: {error}"),
            );
        }
        standing = destination.clone();
        for parent in [old.parent(), destination.parent()].into_iter().flatten() {
            if let Err(error) = crate::chat_lookup::sync_directory(parent) {
                return blocked(
                    journal,
                    &standing,
                    format!("cannot sync {}: {error}", parent.display()),
                );
            }
        }
    }
    advance_stage(journal, "renamed");
    if let Err(error) = write_journal(&standing, journal, false) {
        return blocked(journal, &standing, error);
    }
    let claims = plan["claims"].as_array().cloned().unwrap_or_default();
    if journal["claim_outcomes"]
        .as_array()
        .is_none_or(|rows| rows.len() != claims.len())
    {
        journal["claim_outcomes"] = json!(claims
            .iter()
            .map(|claim| json!({"path": claim["path"], "outcome": Value::Null}))
            .collect::<Vec<_>>());
    }
    for (index, claim) in claims.iter().enumerate() {
        if !journal["claim_outcomes"][index]["outcome"].is_null() {
            continue;
        }
        match remove_one_claim(claim, &plan) {
            Ok(outcome) => {
                journal["claim_outcomes"][index]["outcome"] = json!(outcome);
                if let Err(error) = write_journal(&standing, journal, false) {
                    return blocked(journal, &standing, error);
                }
            }
            Err(reason) => return blocked(journal, &standing, reason),
        }
    }
    advance_stage(journal, "claims_removed");
    if let Err(error) = write_journal(&standing, journal, false) {
        return blocked(journal, &standing, error);
    }
    advance_stage(journal, "complete");
    journal["completed_at_millis"] = json!(unix_millis());
    journal["blocked_reason"] = Value::Null;
    if let Err(error) = write_journal(&standing, journal, false) {
        journal["stage"] = json!("claims_removed");
        journal["completed_at_millis"] = Value::Null;
        return blocked(journal, &standing, error);
    }
    journal_report(journal, &standing, 0)
}

fn plan_report(built: &PlanBuilt, refusal: Option<String>) -> Value {
    let mut report = blank_report(
        built.plan["state"].as_str().map(Path::new),
        built.plan["destination"].as_str().map(Path::new),
    );
    report["bridge_id"] = built.plan["bridge_id"].clone();
    report["plan"] = built.plan.clone();
    report["plan_sha256"] = json!(plan_digest(&built.plan));
    report["requires_write_off"] = json!(built.requires_write_off);
    report["refused"] = json!(refusal);
    report["next"] = json!(
        "stop and remove the bridge's unit first, then apply with the printed \
         canonical state, destination, bridge ID, device:inode, plan digest, and a reason"
    );
    report
}

fn validate_options(options: &DeregisterOptions) -> std::result::Result<(), String> {
    if !options.apply {
        if options.bridge.is_some() == options.bridge_state.is_some() {
            return Err(
                "chat deregister needs exactly one of --bridge or --bridge-state".to_owned(),
            );
        }
        if options.expected_bridge_id.is_some()
            || options.expected_state.is_some()
            || options.expected_plan_sha256.is_some()
            || options.reason.is_some()
            || options.by.is_some()
            || options.write_off_open_work
        {
            return Err(
                "the expected pins, --reason, --by, and --write-off-open-work are apply-only"
                    .to_owned(),
            );
        }
        return Ok(());
    }
    if options.bridge.is_some()
        || options.bridge_state.is_none()
        || options.archive_to.is_none()
        || options.expected_bridge_id.is_none()
        || options.expected_state.is_none()
        || options.expected_plan_sha256.is_none()
        || options.reason.is_none()
    {
        return Err(
            "chat deregister --apply needs --bridge-state (never --bridge), --archive-to, \
             --expected-bridge-id, --expected-state, --expected-plan-sha256, and --reason"
                .to_owned(),
        );
    }
    if !hex(
        options.expected_bridge_id.as_deref().unwrap_or_default(),
        16,
    ) || !hex(
        options.expected_plan_sha256.as_deref().unwrap_or_default(),
        64,
    ) {
        return Err("the expected bridge ID is 16 hex and the plan digest 64 hex".to_owned());
    }
    let state = options.expected_state.as_deref().unwrap_or_default();
    let parsed = state.split_once(':').and_then(|(device, inode)| {
        Some((device.parse::<u64>().ok()?, inode.parse::<u64>().ok()?))
    });
    if parsed.is_none() {
        return Err("--expected-state is DEVICE:INODE".to_owned());
    }
    checked_text(
        options.reason.as_deref().unwrap_or_default(),
        "deregister reason",
        2_000,
        false,
    )?;
    checked_text(
        options.by.as_deref().unwrap_or(&options.default_author),
        "deregister author",
        200,
        true,
    )
}

fn unreadable_report(state: &Path, destination: Option<&Path>, code: i32) -> (Value, i32) {
    let mut report = blank_report(Some(state), destination);
    report["stage"] = json!("unreadable");
    report["refused"] = json!(format!(
        "the deregistration journal at {} is unreadable; it fences mutations closed",
        state.join(DEREGISTRATION_FILE).display()
    ));
    report["next"] = json!("inspect the journal by hand; no command guesses past it");
    (report, code)
}

/// The whole command. A usage error is `Err` (exit 2, no JSON);
/// every other outcome is one report and its exit code.
pub(crate) fn deregister(options: &DeregisterOptions) -> std::result::Result<(Value, i32), String> {
    validate_options(options)?;
    let Ok(registry) = fs::canonicalize(&options.registry) else {
        return Ok(refused_report(
            options.bridge_state.as_deref(),
            options.archive_to.as_deref(),
            "the registry does not exist".to_owned(),
            1,
        ));
    };
    if !options.apply {
        let given = options
            .bridge
            .as_ref()
            .map(|name| registry.join(crate::chat_lookup::BRIDGES).join(name))
            .or_else(|| options.bridge_state.clone())
            .unwrap_or_default();
        let Ok(source) = fs::canonicalize(&given) else {
            return Ok(refused_report(
                Some(&given),
                options.archive_to.as_deref(),
                "the bridge state does not exist or cannot be read".to_owned(),
                1,
            ));
        };
        match deregistration(&source) {
            Deregistration::Valid(journal) => {
                let code = if journal["stage"] == "complete" {
                    0
                } else {
                    75
                };
                return Ok(journal_report(&journal, &source, code));
            }
            Deregistration::Unreadable => {
                return Ok(unreadable_report(&source, options.archive_to.as_deref(), 1))
            }
            Deregistration::Absent => {}
        }
        let _locks = match take_locks(&source, false) {
            Ok(locks) => locks,
            Err(reason) => {
                return Ok(refused_report(
                    Some(&source),
                    options.archive_to.as_deref(),
                    reason,
                    1,
                ))
            }
        };
        // A journal that appeared before the standing locks were
        // taken is the report, never a new plan over it.
        match deregistration(&source) {
            Deregistration::Valid(journal) => {
                let code = if journal["stage"] == "complete" {
                    0
                } else {
                    75
                };
                return Ok(journal_report(&journal, &source, code));
            }
            Deregistration::Unreadable => {
                return Ok(unreadable_report(&source, options.archive_to.as_deref(), 1))
            }
            Deregistration::Absent => {}
        }
        let bridge = match BridgeState::inspect(&source) {
            Ok(bridge) => bridge,
            Err(_) => {
                return Ok(refused_report(
                    Some(&source),
                    options.archive_to.as_deref(),
                    "the bridge state cannot be inspected; a corrupt bridge is not archived"
                        .to_owned(),
                    1,
                ))
            }
        };
        return Ok(
            match build_plan(
                &registry,
                &source,
                &bridge,
                options.successor_state.as_deref(),
                options.archive_to.as_deref(),
                options.now_millis,
                options.index.as_deref(),
            ) {
                Ok(built) => {
                    let refusal = built.refusal.clone().or_else(|| {
                        (built.damaged && built.tombstones).then(|| {
                            "discovery is damaged beside a tombstone; repair it, then run \
                             a new dry run"
                                .to_owned()
                        })
                    });
                    let code = if refusal.is_some() { 1 } else { 0 };
                    (plan_report(&built, refusal), code)
                }
                Err(reason) => {
                    refused_report(Some(&source), options.archive_to.as_deref(), reason, 1)
                }
            },
        );
    }
    let old_given = options.bridge_state.clone().unwrap_or_default();
    let old = normalized(&old_given);
    let destination = normalized(options.archive_to.as_deref().unwrap_or(Path::new("/")));
    let author = options
        .by
        .clone()
        .unwrap_or_else(|| options.default_author.clone());
    let reason = options.reason.clone().unwrap_or_default();
    let successor = options
        .successor_state
        .as_deref()
        .map(|path| normalized(path).display().to_string());
    let matches = |journal: &Value| {
        let plan = &journal["plan"];
        plan["registry"].as_str() == registry.to_str()
            && plan["state"].as_str() == old.to_str()
            && plan["destination"].as_str() == destination.to_str()
            && plan["bridge_id"].as_str() == options.expected_bridge_id.as_deref()
            && options.expected_state.as_deref()
                == Some(
                    format!(
                        "{}:{}",
                        plan["device"].as_str().unwrap_or_default(),
                        plan["inode"].as_str().unwrap_or_default()
                    )
                    .as_str(),
                )
            && journal["plan_sha256"].as_str() == options.expected_plan_sha256.as_deref()
            && plan["successor"]["state"].as_str() == successor.as_deref()
            && journal["reason"].as_str() == Some(reason.as_str())
            && journal["author"].as_str() == Some(author.as_str())
            && journal["write_off_open_work"].as_bool() == Some(options.write_off_open_work)
    };
    // The journal at the destination first, then at the old place,
    // so the same command resumes a crash at any boundary.
    for standing in [&destination, &old] {
        if !journal_present(standing) {
            continue;
        }
        let mut journal = match deregistration(standing) {
            Deregistration::Valid(journal) => journal,
            Deregistration::Unreadable => {
                return Ok(unreadable_report(standing, Some(&destination), 75))
            }
            Deregistration::Absent => continue,
        };
        if !matches(&journal) {
            let (mut report, _) = journal_report(&journal, standing, 75);
            report["refused"] =
                json!("this apply differs from the journal; rerun the original apply command");
            return Ok((report, 75));
        }
        let _locks = match take_locks(standing, true) {
            Ok(locks) => locks,
            Err(error) => {
                let (mut report, _) = journal_report(&journal, standing, 1);
                report["refused"] = json!(error);
                return Ok((report, 1));
            }
        };
        // The journal is judged again under the locks, in full: one
        // deleted, corrupted, or replaced in the window before them
        // must stop at 75 with nothing changed, never tombstone or
        // rename by a stale in-memory copy or by a journal this
        // command does not match.
        match deregistration(standing) {
            Deregistration::Valid(fresh)
                if matches(&fresh)
                    && fresh["deregistration_id"] == journal["deregistration_id"] =>
            {
                journal = fresh;
            }
            Deregistration::Valid(fresh) => {
                let (mut report, _) = journal_report(&fresh, standing, 75);
                report["refused"] =
                    json!("the journal changed while its locks were taken; nothing was changed");
                return Ok((report, 75));
            }
            Deregistration::Unreadable => {
                return Ok(unreadable_report(standing, Some(&destination), 75))
            }
            Deregistration::Absent => {
                let (mut report, _) = journal_report(&journal, standing, 75);
                report["refused"] =
                    json!("the journal vanished while its locks were taken; nothing was changed");
                return Ok((report, 75));
            }
        }
        return Ok(finish_apply(
            &mut journal,
            standing,
            &registry,
            options.index.as_deref(),
        ));
    }
    let Ok(source) = fs::canonicalize(&old) else {
        return Ok(refused_report(
            Some(&old),
            Some(&destination),
            "the bridge state does not exist or cannot be read".to_owned(),
            1,
        ));
    };
    // The inode pin, by lstat, before any lock file is created.
    let expected = options
        .expected_state
        .as_deref()
        .and_then(|state| state.split_once(':'))
        .and_then(|(device, inode)| Some((device.parse().ok()?, inode.parse().ok()?)));
    if identity(&source) != expected
        || Some(crate::chat_lookup::bridge_id(&source).as_str())
            != options.expected_bridge_id.as_deref()
    {
        return Ok(refused_report(
            Some(&source),
            Some(&destination),
            "the bridge state is not the pinned bridge; run a new dry run".to_owned(),
            1,
        ));
    }
    let _locks = match take_locks(&source, true) {
        Ok(locks) => locks,
        Err(error) => return Ok(refused_report(Some(&source), Some(&destination), error, 1)),
    };
    if journal_present(&source) {
        // A journal stands, so this is the 75 incomplete world,
        // whatever else changed; rerunning judges that journal.
        return Ok(match deregistration(&source) {
            Deregistration::Valid(journal) => journal_report(&journal, &source, 75),
            _ => unreadable_report(&source, Some(&destination), 75),
        });
    }
    if identity(&source) != expected {
        return Ok(refused_report(
            Some(&source),
            Some(&destination),
            "the bridge changed while its locks were taken; run a new dry run".to_owned(),
            1,
        ));
    }
    let bridge = match BridgeState::inspect(&source) {
        Ok(bridge) => bridge,
        Err(_) => {
            return Ok(refused_report(
                Some(&source),
                Some(&destination),
                "the bridge state cannot be inspected".to_owned(),
                1,
            ))
        }
    };
    let built = match build_plan(
        &registry,
        &source,
        &bridge,
        options.successor_state.as_deref(),
        options.archive_to.as_deref(),
        options.now_millis,
        options.index.as_deref(),
    ) {
        Ok(built) => built,
        Err(error) => return Ok(refused_report(Some(&source), Some(&destination), error, 1)),
    };
    let digest = plan_digest(&built.plan);
    if Some(digest.as_str()) != options.expected_plan_sha256.as_deref() {
        return Ok((
            plan_report(
                &built,
                Some("the plan changed since the dry run; review this plan".to_owned()),
            ),
            1,
        ));
    }
    if let Some(refusal) = &built.refusal {
        return Ok((plan_report(&built, Some(refusal.clone())), 1));
    }
    if built.damaged && built.tombstones {
        return Ok((
            plan_report(
                &built,
                Some(
                    "discovery is damaged beside a tombstone; repair it, then run a new dry run"
                        .to_owned(),
                ),
            ),
            1,
        ));
    }
    if built.requires_write_off && !options.write_off_open_work {
        return Ok((
            plan_report(
                &built,
                Some("open work needs --write-off-open-work".to_owned()),
            ),
            1,
        ));
    }
    // The identity first, before any directory is made: a failed
    // draw refuses, because a predictable ID would let one
    // deregistration claim another's tombstone as its own.
    let random = match random_bytes() {
        Ok(random) if random.len() >= 16 => random,
        _ => {
            return Ok((
                plan_report(
                    &built,
                    Some("cannot draw a random deregistration ID; nothing was changed".to_owned()),
                ),
                1,
            ))
        }
    };
    let id: String = random
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if let Err(error) = create_default_parents(
        &registry,
        &destination,
        built.plan["bridge_id"].as_str().unwrap_or_default(),
    ) {
        return Ok((plan_report(&built, Some(error)), 1));
    }
    let claims = built.plan["claims"].as_array().cloned().unwrap_or_default();
    let mut journal = json!({
        "schema": DEREGISTRATION_SCHEMA,
        "deregistration_id": id,
        "stage": "planned",
        "plan": built.plan,
        "plan_sha256": digest,
        "reason": reason,
        "author": author,
        "write_off_open_work": options.write_off_open_work,
        "requires_write_off": built.requires_write_off,
        "queue_rows": built.queue_rows,
        "claim_outcomes": claims.iter()
            .map(|claim| json!({"path": claim["path"], "outcome": Value::Null}))
            .collect::<Vec<_>>(),
        "started_at_millis": options.now_millis,
        "updated_at_millis": options.now_millis,
        "completed_at_millis": Value::Null,
        "blocked_reason": Value::Null,
    });
    if let Err(error) = write_journal(&source, &mut journal, true) {
        return Ok(refused_report(Some(&source), Some(&destination), error, 1));
    }
    Ok(finish_apply(
        &mut journal,
        &source,
        &registry,
        options.index.as_deref(),
    ))
}
