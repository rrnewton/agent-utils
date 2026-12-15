//! Moving one existing thread to another agent safely (#3058 chat-rebind-thread).
//!
//! `chat rebind-thread` records one durable operation in `rebind.json` and wakes the
//! running service, as a whole-bridge repoint does. Only the service between owner-loop
//! passes, a tick or startup holding the runner lease, or the command itself holding
//! that lease applies it, so no prompt is being typed while the binding flips. The
//! applier rechecks every fact, journals the exact retained requests of the thread in
//! the same state-lock hold that ends the old row and appends the new one, and then
//! settles only those journaled requests by queue evidence. A crash after the flip
//! leaves the journal prepared; every typing pass is held until that journal finishes,
//! so a journaled prompt is never typed into its old queue by this bridge meanwhile.

use super::*;
use crate::subagents::{binding_registry, BindingRegistryAgent, RegistryCompleteness};

const REBIND_DOCUMENT: &str = "rebind.json";
const MAX_REBIND_HISTORY: usize = 8;
const MAX_REBIND_DOCUMENT_BYTES: usize = 8 << 20;
const MAX_REBIND_DETAIL_BYTES: usize = 512;
/// Request entries one reported class lists; the count beside it is always true.
pub(crate) const MAX_REBIND_LISTED: usize = 256;

/// A checked rebind fact, or the definite reason it is refused. Corrupt or unreadable
/// durable state is a [`ChatRuntimeError`] instead, never a refusal.
pub(crate) type RebindChecked<T> = std::result::Result<T, String>;

/// What `chat rebind-thread` was asked for, before any bridge evidence is read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RebindArgs {
    pub(crate) thread_id: String,
    pub(crate) channel_id: Option<String>,
    pub(crate) root_message_id: Option<String>,
    pub(crate) agent_name: String,
}

/// The caller proof the command gathered: only a proved owner terminal is unrestricted,
/// exactly as for `chat open-thread`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RebindCaller {
    pub(crate) unrestricted: bool,
    pub(crate) label: String,
}

/// One retained request's settled or predicted class.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct RebindRequestOutcome {
    pub(crate) key: String,
    pub(crate) from_agent: String,
    pub(crate) outcome: String,
    pub(crate) code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) detail: Option<String>,
}

/// One rebind plan or recorded outcome. It names no generation token, message text,
/// or sender.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct RebindOutcome {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) operation_id: Option<String>,
    pub(crate) channel_id: String,
    pub(crate) thread_id: String,
    pub(crate) root_message_id: String,
    pub(crate) agent_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) old_stored_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) old_current_agent: Option<String>,
    pub(crate) old_resolution: String,
    pub(crate) requested_by: String,
    pub(crate) requested_at_millis: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) applied_at_millis: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) applied_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) refused: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) new_opened_at_millis: Option<u64>,
    #[serde(default)]
    pub(crate) replaced_threads: Vec<String>,
    #[serde(default)]
    pub(crate) requests: Vec<RebindRequestOutcome>,
}

/// What one application attempt did. One stands at a time, so the
/// outcome rides unboxed.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RebindApply {
    /// No operation is pending.
    None,
    /// A transient fact (a busy lock, a rename journal, an incomplete registry)
    /// leaves the operation pending for a later pass.
    Deferred(String),
    /// The operation applied or was refused, and its outcome is durable.
    Done(RebindOutcome),
}

/// The exact row a rebind expects, apart from notice state a flush may change.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct ExpectedRow {
    root_message_id: String,
    opened_at_millis: u64,
    agent_name: String,
    agent_token: String,
    state: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct OldRow {
    expected: ExpectedRow,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    current_agent: Option<String>,
    resolution: String,
}

/// One exact binding tuple in the journal.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct RowTuple {
    channel_id: String,
    thread_id: String,
    root_message_id: String,
    opened_at_millis: u64,
}

impl RowTuple {
    fn of(binding: &bang::ThreadBinding) -> Self {
        Self {
            channel_id: binding.channel_id.clone(),
            thread_id: binding.thread_id.clone(),
            root_message_id: binding.root_message_id.clone(),
            opened_at_millis: binding.opened_at_millis,
        }
    }

    fn matches(&self, binding: &bang::ThreadBinding) -> bool {
        self.channel_id == binding.channel_id
            && self.thread_id == binding.thread_id
            && self.root_message_id == binding.root_message_id
            && self.opened_at_millis == binding.opened_at_millis
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct SettledEntry {
    outcome: String,
    code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

/// One retained request as the flip saw it, and its outcome once settled.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct JournalRequest {
    key: String,
    /// The queue the record named at the flip: its stored target, else the bridge
    /// target captured then.
    from_agent: String,
    started: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settled: Option<SettledEntry>,
    /// Whether raw and `/goal` finishing owes nothing more for this key.
    #[serde(default)]
    finished: bool,
}

/// The journaled flip: written under the state lock just before the bindings save in
/// the same hold, so admission can add no old-target request between the snapshot
/// and the new row. Prepared with the new row present means the flip landed;
/// prepared without it is decided fresh, because the save is one atomic replace.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Prepared {
    new_opened_at_millis: u64,
    old: Option<OldRow>,
    replaced: Vec<RowTuple>,
    requests: Vec<JournalRequest>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct RebindOperation {
    operation_id: String,
    requested_at_millis: u64,
    requested_by: String,
    unrestricted: bool,
    channel_id: String,
    thread_id: String,
    root_message_id: String,
    agent_name: String,
    /// The generation the caller saw, in private bridge state only. A same-name
    /// replacement before the flip refuses instead of binding an unseen generation.
    agent_token: String,
    bridge_target: String,
    old: Option<OldRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prepared: Option<Prepared>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
struct RebindDocument {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<RebindOperation>,
    #[serde(default)]
    applied: Vec<RebindOutcome>,
}

/// Every bridge fact one resolution judges, read under one state lock.
struct RebindSnapshot {
    config: BridgeConfiguration,
    bindings: Vec<bang::ThreadBinding>,
    records: Vec<RequestRecord>,
}

#[derive(Debug)]
struct Resolved {
    channel_id: String,
    root_message_id: String,
    agent: BindingRegistryAgent,
    old: Option<OldRow>,
    other_active: Vec<bang::ThreadBinding>,
    bridge_target: String,
    requests: Vec<JournalRequest>,
}

fn settled(outcome: &str, code: &str, detail: Option<String>) -> SettledEntry {
    SettledEntry {
        outcome: outcome.to_owned(),
        code: code.to_owned(),
        detail: detail.map(|text| bounded_detail(&text, MAX_REBIND_DETAIL_BYTES)),
    }
}

fn validate_args(args: &RebindArgs) -> RebindChecked<()> {
    let check = |result: Result<()>| result.map_err(|error| error.to_string());
    check(validate_single_line(&args.thread_id, "thread ID", 2_048))?;
    if let Some(channel) = &args.channel_id {
        check(validate_single_line(channel, "channel ID", 2_048))?;
    }
    if let Some(root) = &args.root_message_id {
        check(validate_single_line(root, "root message ID", 2_048))?;
    }
    check(validate_slug(
        &args.agent_name,
        "agent name",
        MAX_AGENT_NAME_BYTES,
    ))
}

/// The root a canonical `<channel>/threads/<id>` thread names. A form alone is never
/// proof that the thread exists; a row or a retained request must also name it.
fn canonical_root(channel_id: &str, thread_id: &str) -> Option<String> {
    let id = thread_id
        .strip_prefix(channel_id)?
        .strip_prefix("/threads/")?;
    (!id.is_empty()).then(|| format!("{channel_id}/messages/{id}"))
}

fn old_resolution(
    binding: &bang::ThreadBinding,
    agents: &[BindingRegistryAgent],
) -> (Option<String>, String) {
    if binding.agent_token.is_empty() {
        return (
            agents
                .iter()
                .find(|agent| agent.name == binding.agent_name)
                .map(|agent| agent.name.clone()),
            "name_only".to_owned(),
        );
    }
    match agents.iter().find(|agent| {
        agent.token == binding.agent_token || agent.former_tokens.contains(&binding.agent_token)
    }) {
        Some(agent) => (
            Some(agent.name.clone()),
            if agent.token == binding.agent_token {
                "resolved_current_token".to_owned()
            } else {
                "resolved_former_token".to_owned()
            },
        ),
        None => (None, "missing".to_owned()),
    }
}

/// The class a retained record already has at a flip, when queue evidence cannot
/// change it. Waiting permanent-owner work is the only work settlement probes:
/// granted-sender work stays with the coordinator, settled work is an operator's
/// decision, answered or closed work is done, and work already uncertain keeps the
/// bridge's existing thirty-minute resolver.
fn flip_class(record: &RequestRecord) -> Option<SettledEntry> {
    if record.sender_grant.is_some() {
        return Some(settled("left_granted_or_settled", "granted_sender", None));
    }
    if record.settlement.is_some() {
        return Some(settled("left_granted_or_settled", "settled", None));
    }
    match record.phase {
        RequestPhase::Pending | RequestPhase::Submitting => None,
        RequestPhase::DeliveryUncertain => Some(settled(
            "uncertain",
            "already_uncertain",
            record.delivery_error.clone(),
        )),
        RequestPhase::Delivered if record.reply_count == 0 && !record.reply_closed => Some(
            settled("awaiting_reply_from_previous", "delivered_no_reply", None),
        ),
        RequestPhase::Delivered => Some(settled("answered_or_closed", "answered_or_closed", None)),
    }
}

/// Judge one rebind against one snapshot and one complete registry read. The same
/// judgment serves the dry plan, the recorded expectation, and the applier, so a
/// dry plan is never authority and every guard is rechecked at the flip.
fn resolve(
    snapshot: &RebindSnapshot,
    agents: &[BindingRegistryAgent],
    args: &RebindArgs,
    unrestricted: bool,
) -> RebindChecked<Resolved> {
    let config = &snapshot.config;
    if !config.outbound_enabled {
        return Err(
            "chat rebind-thread requires outbound_enabled=true; a binding \
                    routes owner messages in no other case"
                .to_owned(),
        );
    }
    let channel_id = match &args.channel_id {
        Some(channel) => channel.clone(),
        None => {
            let mut candidates = BTreeSet::new();
            for binding in &snapshot.bindings {
                if binding.thread_id == args.thread_id {
                    candidates.insert(binding.channel_id.clone());
                }
            }
            for record in &snapshot.records {
                if record.message.thread_id == args.thread_id {
                    candidates.insert(record.message.channel_id.clone());
                }
            }
            for channel in &config.channel_ids {
                if canonical_root(channel, &args.thread_id).is_some() {
                    candidates.insert(channel.clone());
                }
            }
            match candidates.len() {
                1 => candidates.into_iter().next().unwrap_or_default(),
                0 => {
                    return Err(format!(
                        "no binding row, retained request, or configured channel names \
                         thread {}; pass --channel-id with bridge evidence for it",
                        args.thread_id
                    ))
                }
                _ => {
                    return Err(format!(
                        "thread {} is named in more than one channel ({}); pass \
                         --channel-id",
                        args.thread_id,
                        candidates.into_iter().collect::<Vec<_>>().join(", ")
                    ))
                }
            }
        }
    };
    if !config.channel_ids.contains(&channel_id) {
        return Err(format!(
            "channel {channel_id} is outside the configured channel_ids authority"
        ));
    }
    if config.is_relay_channel(&channel_id) {
        return Err(format!(
            "channel {channel_id} is a relay channel; a binding routes no owner \
             message there"
        ));
    }
    let Some(agent) = agents.iter().find(|agent| agent.name == args.agent_name) else {
        return Err(format!(
            "no agent named {:?} is registered here",
            args.agent_name
        ));
    };
    let agent = agent.clone();
    // Open-thread lifecycle rules: the record, not a pane probe. A record-running
    // agent whose pane is dead can be bound, and say so in help.
    if !matches!(agent.lifecycle.as_str(), "running" | "starting") {
        return Err(format!(
            "{} is {} and cannot be bound; start or revive it, then try again",
            agent.name, agent.lifecycle
        ));
    }
    let rows: Vec<&bang::ThreadBinding> = snapshot
        .bindings
        .iter()
        .filter(|binding| binding.channel_id == channel_id && binding.thread_id == args.thread_id)
        .collect();
    let retained: Vec<&RequestRecord> = snapshot
        .records
        .iter()
        .filter(|record| {
            record.message.channel_id == channel_id && record.message.thread_id == args.thread_id
        })
        .collect();
    let (old, root_message_id) = if rows.is_empty() {
        // No row: retained bridge evidence must prove the thread. An operator may
        // not assert an unproved canonical thread into existence.
        if retained.is_empty() {
            return Err(format!(
                "thread {} has no binding row and no retained request in {channel_id}; \
                 there is no bridge evidence to rebind",
                args.thread_id
            ));
        }
        let canonical = canonical_root(&channel_id, &args.thread_id);
        let root = match &args.root_message_id {
            Some(root)
                if canonical.as_deref() == Some(root.as_str())
                    || retained
                        .iter()
                        .any(|record| &record.message.message_id == root) =>
            {
                root.clone()
            }
            Some(root) => {
                return Err(format!(
                    "root {root} is neither the canonical root of thread {} nor a \
                     retained message in it",
                    args.thread_id
                ))
            }
            None => match canonical {
                Some(root) => root,
                None => {
                    return Err(format!(
                        "thread {} names no canonical root; pass --root-message-id \
                         naming a retained message in it",
                        args.thread_id
                    ))
                }
            },
        };
        (None, root)
    } else {
        if let Some(row) = rows
            .iter()
            .find(|row| !matches!(row.state.as_str(), "active" | "ended"))
        {
            return Err(format!(
                "thread {} has a binding row in unknown state {:?}; repair the \
                 bindings file first",
                args.thread_id, row.state
            ));
        }
        if rows.iter().filter(|row| row.is_active()).count() > 1 {
            return Err(format!(
                "thread {} has duplicate active binding rows; repair the bindings \
                 file first",
                args.thread_id
            ));
        }
        let mut tuples = BTreeSet::new();
        if rows
            .iter()
            .any(|row| !tuples.insert((row.root_message_id.clone(), row.opened_at_millis)))
        {
            return Err(format!(
                "thread {} has a duplicated binding tuple; repair the bindings \
                 file first",
                args.thread_id
            ));
        }
        let current = rows
            .iter()
            .find(|row| row.is_active())
            .or_else(|| rows.last())
            .copied()
            .ok_or_else(|| "the thread's rows vanished".to_owned())?;
        if let Some(root) = &args.root_message_id {
            if root != &current.root_message_id {
                return Err(format!(
                    "root {root} is not the current row's root {}",
                    current.root_message_id
                ));
            }
        }
        let (current_agent, resolution) = old_resolution(current, agents);
        (
            Some(OldRow {
                expected: ExpectedRow {
                    root_message_id: current.root_message_id.clone(),
                    opened_at_millis: current.opened_at_millis,
                    agent_name: current.agent_name.clone(),
                    agent_token: current.agent_token.clone(),
                    state: current.state.clone(),
                },
                current_agent,
                resolution,
            }),
            current.root_message_id.clone(),
        )
    };
    // One live direct thread per agent in this bridge, mirroring open-thread: this
    // thread's own row never blocks, a restricted caller refuses beside another
    // active row, and a proved owner terminal replaces the other rows.
    let mut tokens = vec![agent.token.clone()];
    tokens.extend(agent.former_tokens.iter().cloned());
    tokens.retain(|token| !token.is_empty());
    let other_active: Vec<bang::ThreadBinding> = snapshot
        .bindings
        .iter()
        .filter(|binding| {
            binding.is_active()
                && !(binding.channel_id == channel_id && binding.thread_id == args.thread_id)
                && binding_matches(binding, &agent.name, &tokens)
        })
        .cloned()
        .collect();
    if !unrestricted && !other_active.is_empty() {
        let threads: Vec<&str> = other_active
            .iter()
            .take(8)
            .map(|binding| binding.thread_id.as_str())
            .collect();
        return Err(format!(
            "chat rebind-thread refused: agent '{}' already has {} active chat \
             binding(s) in this bridge ({}). Binding this thread would move its chat \
             conversation off them. End a binding only if the user has asked you to \
             end it, then run this rebind-thread command again.",
            agent.name,
            other_active.len(),
            threads.join(", ")
        ));
    }
    let requests = retained
        .iter()
        .map(|record| {
            let class = flip_class(record);
            JournalRequest {
                key: record.key.clone(),
                from_agent: record.agent_for(&config.agent_name),
                started: record.delivery_started_at_millis.is_some(),
                finished: class.is_some(),
                settled: class,
            }
        })
        .collect();
    Ok(Resolved {
        channel_id,
        root_message_id,
        agent,
        old,
        other_active,
        bridge_target: config.agent_name.clone(),
        requests,
    })
}

/// Queue evidence for one waiting request, by the repoint rules. With `withdraw`
/// false a dry plan probes only: a queued prompt is one an apply would try to take
/// back, never a moved one. Raw and `/goal` work follows the same table; nothing
/// typed or uncertain is typed again by a rebind.
fn probe_waiting(
    entry: &JournalRequest,
    new_agent: &str,
    delivery: &dyn CoordinatorDelivery,
    withdraw: bool,
) -> SettledEntry {
    let from = &entry.from_agent;
    if from == new_agent {
        return settled("adopted", "already_new_queue", None);
    }
    if !entry.started {
        return settled("moved", "never_started", None);
    }
    let message_id = format!("chat-{}", entry.key);
    let uncertain = |code: &str, detail: String| settled("uncertain", code, Some(detail));
    match delivery.message_state(from, &message_id) {
        Ok(None) => settled("moved", "queue_absent", None),
        Ok(Some(QueueMessageState::Cancelled)) => settled("moved", "queue_cancelled", None),
        Ok(Some(QueueMessageState::Processed)) => settled("delivered_to_previous", "typed", None),
        Ok(Some(QueueMessageState::Pending)) if !withdraw => {
            settled("would_try_to_move", "queued", None)
        }
        Ok(Some(QueueMessageState::Pending)) => match delivery.withdraw(from, &message_id) {
            Ok(true) => settled("moved", "withdrawn", None),
            withdrawn => match delivery.message_state(from, &message_id) {
                Ok(Some(QueueMessageState::Processed)) => {
                    settled("delivered_to_previous", "typed", None)
                }
                Ok(None) => settled("moved", "queue_absent", None),
                Ok(Some(QueueMessageState::Cancelled)) => settled("moved", "queue_cancelled", None),
                state => uncertain(
                    "take_back_unproved",
                    format!(
                        "rebound from {from} to {new_agent} while its prompt was queued \
                         for {from}, and it could not be taken back ({}; queue now {}); \
                         it may reach {from}, so it is not typed into {new_agent}",
                        match withdrawn {
                            Ok(_) => "the queue had begun to type it".to_owned(),
                            Err(error) => error,
                        },
                        match state {
                            Ok(None) => "absent".to_owned(),
                            Ok(Some(QueueMessageState::Pending)) => "pending".to_owned(),
                            Ok(Some(QueueMessageState::Inflight)) => "inflight".to_owned(),
                            Ok(Some(QueueMessageState::Processed)) => "processed".to_owned(),
                            Ok(Some(QueueMessageState::Failed)) => "failed".to_owned(),
                            Ok(Some(QueueMessageState::Cancelled)) => "cancelled".to_owned(),
                            Err(error) => format!("unreadable: {error}"),
                        }
                    ),
                ),
            },
        },
        Ok(Some(QueueMessageState::Inflight)) => uncertain(
            "inflight",
            format!(
                "rebound from {from} to {new_agent} while {from}'s queue was typing \
                 its prompt; it may have reached {from}, so it is not typed into \
                 {new_agent}"
            ),
        ),
        Ok(Some(QueueMessageState::Failed)) => uncertain(
            "failed",
            format!(
                "rebound from {from} to {new_agent} after {from}'s queue failed its \
                 prompt; it may have reached {from}, so it is not typed into {new_agent}"
            ),
        ),
        Err(error) => uncertain(
            "queue_unreadable",
            format!(
                "rebound from {from} to {new_agent}, but {from}'s queue could not be \
                 read ({error}); its prompt may be queued there, so it is not typed \
                 into {new_agent}"
            ),
        ),
    }
}

fn request_outcomes(requests: &[JournalRequest]) -> Vec<RebindRequestOutcome> {
    requests
        .iter()
        .filter_map(|entry| {
            entry.settled.as_ref().map(|class| RebindRequestOutcome {
                key: entry.key.clone(),
                from_agent: entry.from_agent.clone(),
                outcome: class.outcome.clone(),
                code: class.code.clone(),
                detail: class.detail.clone(),
            })
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn outcome_base(
    operation_id: Option<String>,
    channel_id: &str,
    thread_id: &str,
    root_message_id: &str,
    agent_name: &str,
    old: &Option<OldRow>,
    requested_by: &str,
    requested_at_millis: u64,
) -> RebindOutcome {
    RebindOutcome {
        operation_id,
        channel_id: channel_id.to_owned(),
        thread_id: thread_id.to_owned(),
        root_message_id: root_message_id.to_owned(),
        agent_name: agent_name.to_owned(),
        old_stored_agent: old.as_ref().map(|row| row.expected.agent_name.clone()),
        old_current_agent: old.as_ref().and_then(|row| row.current_agent.clone()),
        old_resolution: old
            .as_ref()
            .map_or_else(|| "absent".to_owned(), |row| row.resolution.clone()),
        requested_by: requested_by.to_owned(),
        requested_at_millis,
        applied_at_millis: None,
        applied_by: None,
        refused: None,
        new_opened_at_millis: None,
        replaced_threads: Vec::new(),
        requests: Vec::new(),
    }
}

impl BridgeState {
    fn rebind_path(&self) -> PathBuf {
        self.root.join(REBIND_DOCUMENT)
    }

    /// Caller holds the shared or exclusive state lock. Absent, no rebind was ever
    /// requested; an older service ignores the document, and a newer startup
    /// rechecks queue evidence before it moves anything.
    fn read_rebind_locked(&self) -> Result<RebindDocument> {
        match read_document::<RebindDocument>(&self.rebind_path(), MAX_REBIND_DOCUMENT_BYTES) {
            Ok(document) if document.version == STATE_VERSION => Ok(document),
            Ok(document) => Err(ChatRuntimeError::invalid(format!(
                "{REBIND_DOCUMENT} has unsupported version {}",
                document.version
            ))),
            Err(ChatRuntimeError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                Ok(RebindDocument {
                    version: STATE_VERSION,
                    ..RebindDocument::default()
                })
            }
            Err(error) => Err(error),
        }
    }

    fn write_rebind_locked(&self, document: &mut RebindDocument) -> Result<()> {
        let excess = document.applied.len().saturating_sub(MAX_REBIND_HISTORY);
        document.applied.drain(..excess);
        // History yields before a pending journal ever does: its keys are the
        // settlement itself, and truncating them would lose owner work.
        while encoded_document_bytes(document)? > MAX_REBIND_DOCUMENT_BYTES
            && !document.applied.is_empty()
        {
            document.applied.remove(0);
        }
        if encoded_document_bytes(document)? > MAX_REBIND_DOCUMENT_BYTES {
            return Err(ChatRuntimeError::invalid(format!(
                "{REBIND_DOCUMENT} would exceed {MAX_REBIND_DOCUMENT_BYTES} bytes"
            )));
        }
        write_document(&self.rebind_path(), document)
    }

    /// Whether one rebind is pending. Caller holds the state lock; a whole-bridge
    /// repoint recording refuses beside it, so precedence is never loop order.
    pub(super) fn pending_rebind_locked(&self) -> Result<bool> {
        Ok(self.read_rebind_locked()?.pending.is_some())
    }

    /// The pending rebind's operation ID, if any.
    pub(crate) fn pending_rebind(&self) -> Result<Option<String>> {
        if fs::symlink_metadata(self.rebind_path()).is_err() {
            return Ok(None);
        }
        let _snapshot = self.lock_state_snapshot()?;
        Ok(self
            .read_rebind_locked()?
            .pending
            .map(|operation| operation.operation_id))
    }

    /// Whether a prepared rebind still stands. A typing pass is held while it does:
    /// a drain is agent-wide, so no per-key fence could prove a journaled prompt
    /// stays untyped, and the journal normally finishes in the attempt just made.
    pub(crate) fn rebind_pass_blocked(&self) -> Result<bool> {
        if fs::symlink_metadata(self.rebind_path()).is_err() {
            return Ok(false);
        }
        let _snapshot = self.lock_state_snapshot()?;
        Ok(self
            .read_rebind_locked()?
            .pending
            .is_some_and(|operation| operation.prepared.is_some()))
    }

    /// The durable outcome of one operation, once it applied or was refused.
    pub(crate) fn rebind_outcome(&self, operation_id: &str) -> Result<Option<RebindOutcome>> {
        let _snapshot = self.lock_state_snapshot()?;
        Ok(self
            .read_rebind_locked()?
            .applied
            .into_iter()
            .find(|outcome| outcome.operation_id.as_deref() == Some(operation_id)))
    }

    fn rebind_snapshot_locked(&self) -> Result<RebindSnapshot> {
        Ok(RebindSnapshot {
            config: self.read_grant_configuration_locked()?.config,
            bindings: self.thread_bindings()?,
            records: self
                .request_records()?
                .into_iter()
                .map(|(record, _)| record)
                .collect(),
        })
    }

    /// A complete registry read, or why a rebind cannot be judged from it.
    fn complete_registry(registry: &Path) -> RebindChecked<Vec<BindingRegistryAgent>> {
        // The registered records alone: no configured target, so no alias.
        let read = binding_registry(registry, None);
        match read.completeness {
            RegistryCompleteness::Ok => Ok(read.agents),
            RegistryCompleteness::Partial => {
                Err("the registry read is partial; a binding is never judged from it".to_owned())
            }
            RegistryCompleteness::Unavailable => {
                Err("the registry is unavailable; a binding is never judged from it".to_owned())
            }
        }
    }

    fn rename_journal_refusal(registry: &Path) -> Result<Option<String>> {
        Ok(crate::subagents::pending_renames(registry)?
            .first()
            .map(|journal| {
                format!(
                    "rename of '{}' to '{}' is incomplete; rerun `agentctl rename {} {}` \
                 before changing chat bindings",
                    journal.old, journal.new, journal.old, journal.new
                )
            }))
    }

    /// The dry plan: every guard judged from one snapshot and queue probes that
    /// withdraw nothing. It takes no chat-binding lock (that helper can create the
    /// registry and its lock), writes no logical bridge or queue state, wakes
    /// nothing, and posts nothing. Its request classes are predictions at the
    /// moment read, so an apply decides them again.
    pub(crate) fn plan_rebind(
        &self,
        registry: &Path,
        args: &RebindArgs,
        caller: &RebindCaller,
        delivery: &dyn CoordinatorDelivery,
    ) -> Result<RebindChecked<RebindOutcome>> {
        if let Err(reason) = validate_args(args) {
            return Ok(Err(reason));
        }
        if let Some(reason) = Self::rename_journal_refusal(registry)? {
            return Ok(Err(reason));
        }
        let agents = match Self::complete_registry(registry) {
            Ok(agents) => agents,
            Err(reason) => return Ok(Err(reason)),
        };
        let snapshot = {
            let _lock = self.lock_state_snapshot()?;
            if self.binding_health_repoint_locked()?.0 {
                return Ok(Err(
                    "a whole-bridge repoint is pending; let it apply first".to_owned()
                ));
            }
            if self.pending_rebind_locked()? {
                return Ok(Err(
                    "a thread rebind is already pending; rerun its apply to join it".to_owned(),
                ));
            }
            self.rebind_snapshot_locked()?
        };
        let mut resolved = match resolve(&snapshot, &agents, args, caller.unrestricted) {
            Ok(resolved) => resolved,
            Err(reason) => return Ok(Err(reason)),
        };
        for entry in &mut resolved.requests {
            if entry.settled.is_none() {
                entry.settled = Some(probe_waiting(entry, &args.agent_name, delivery, false));
            }
        }
        let mut outcome = outcome_base(
            None,
            &resolved.channel_id,
            &args.thread_id,
            &resolved.root_message_id,
            &args.agent_name,
            &resolved.old,
            &caller.label,
            unix_millis(),
        );
        outcome.replaced_threads = resolved
            .other_active
            .iter()
            .map(|binding| binding.thread_id.clone())
            .collect();
        outcome.requests = request_outcomes(&resolved.requests);
        Ok(Ok(outcome))
    }

    /// Record one pending rebind, or join the standing one when the arguments name
    /// it. At most one rebind is pending per bridge and never beside a pending
    /// repoint; conflicting arguments refuse rather than supersede another thread.
    pub(crate) fn request_rebind(
        &self,
        registry: &Path,
        args: &RebindArgs,
        caller: &RebindCaller,
    ) -> Result<RebindChecked<String>> {
        if let Err(reason) = validate_args(args) {
            return Ok(Err(reason));
        }
        validate_single_line(&caller.label, "rebind requester", 256)?;
        let _lock = self.lock_state()?;
        let mut document = self.read_rebind_locked()?;
        if let Some(pending) = &document.pending {
            let joins = pending.thread_id == args.thread_id
                && pending.agent_name == args.agent_name
                && args
                    .channel_id
                    .as_ref()
                    .is_none_or(|channel| channel == &pending.channel_id)
                && args
                    .root_message_id
                    .as_ref()
                    .is_none_or(|root| root == &pending.root_message_id);
            return Ok(if joins {
                Ok(pending.operation_id.clone())
            } else {
                Err(format!(
                    "a rebind of thread {} to {} is already pending; let it apply \
                     before recording another",
                    pending.thread_id, pending.agent_name
                ))
            });
        }
        if self.binding_health_repoint_locked()?.0 {
            return Ok(Err(
                "a whole-bridge repoint is pending; let it apply first".to_owned()
            ));
        }
        if let Some(reason) = Self::rename_journal_refusal(registry)? {
            return Ok(Err(reason));
        }
        let agents = match Self::complete_registry(registry) {
            Ok(agents) => agents,
            Err(reason) => return Ok(Err(reason)),
        };
        let snapshot = self.rebind_snapshot_locked()?;
        let resolved = match resolve(&snapshot, &agents, args, caller.unrestricted) {
            Ok(resolved) => resolved,
            Err(reason) => return Ok(Err(reason)),
        };
        let operation = RebindOperation {
            operation_id: random_operation_uuid()?,
            requested_at_millis: unix_millis(),
            requested_by: caller.label.clone(),
            unrestricted: caller.unrestricted,
            channel_id: resolved.channel_id,
            thread_id: args.thread_id.clone(),
            root_message_id: resolved.root_message_id,
            agent_name: resolved.agent.name.clone(),
            agent_token: resolved.agent.token.clone(),
            bridge_target: resolved.bridge_target,
            old: resolved.old,
            prepared: None,
        };
        let operation_id = operation.operation_id.clone();
        document.pending = Some(operation);
        self.write_rebind_locked(&mut document)?;
        Ok(Ok(operation_id))
    }

    fn refuse_rebind_locked(
        &self,
        document: &mut RebindDocument,
        operation: &RebindOperation,
        reason: String,
        applied_by: &str,
    ) -> Result<RebindOutcome> {
        let mut outcome = outcome_base(
            Some(operation.operation_id.clone()),
            &operation.channel_id,
            &operation.thread_id,
            &operation.root_message_id,
            &operation.agent_name,
            &operation.old,
            &operation.requested_by,
            operation.requested_at_millis,
        );
        outcome.applied_at_millis = Some(unix_millis());
        outcome.applied_by = Some(applied_by.to_owned());
        outcome.refused = Some(bounded_detail(&reason, 1_000));
        document.pending = None;
        document.applied.push(outcome.clone());
        self.write_rebind_locked(document)?;
        Ok(outcome)
    }

    /// Apply the pending rebind, if any. Only one applier may run: the service's
    /// owner loop between passes, or a startup, tick, or command holding the runner
    /// lease. A service attempt tries the binding locks and defers a busy one, so a
    /// batch or rename in another bridge never stalls this loop; a lease-holding
    /// command waits. Transient pre-flip facts defer, definite ones record a
    /// refusal, and after the flip only resume can finish the journal.
    pub(crate) fn apply_pending_rebind(
        &self,
        registry: &Path,
        delivery: &dyn CoordinatorDelivery,
        applied_by: &str,
        try_locks: bool,
    ) -> Result<RebindApply> {
        if fs::symlink_metadata(self.rebind_path()).is_err() {
            return Ok(RebindApply::None);
        }
        let (pending, bindings) = {
            let _lock = self.lock_state_snapshot()?;
            (self.read_rebind_locked()?.pending, self.thread_bindings()?)
        };
        let Some(operation) = pending else {
            return Ok(RebindApply::None);
        };
        let flipped = |operation: &RebindOperation, bindings: &[bang::ThreadBinding]| {
            operation.prepared.as_ref().is_some_and(|prepared| {
                bindings.iter().any(|binding| {
                    binding.channel_id == operation.channel_id
                        && binding.thread_id == operation.thread_id
                        && binding.root_message_id == operation.root_message_id
                        && binding.opened_at_millis == prepared.new_opened_at_millis
                })
            })
        };
        if flipped(&operation, &bindings) {
            return Ok(RebindApply::Done(
                self.settle_rebind(operation, delivery, applied_by)?,
            ));
        }
        let binding_lock = if try_locks {
            match crate::subagents::try_chat_binding_lock(registry)? {
                Some(lock) => lock,
                None => {
                    return Ok(RebindApply::Deferred(
                        "the registry chat-binding lock is busy".to_owned(),
                    ))
                }
            }
        } else {
            crate::subagents::chat_binding_lock(registry)?
        };
        if let Some(reason) = Self::rename_journal_refusal(registry)? {
            return Ok(RebindApply::Deferred(reason));
        }
        let agents = match Self::complete_registry(registry) {
            Ok(agents) => agents,
            Err(reason) => return Ok(RebindApply::Deferred(reason)),
        };
        let state_lock = if try_locks {
            match self.try_lock_state()? {
                Some(lock) => lock,
                None => {
                    return Ok(RebindApply::Deferred(
                        "this bridge's state lock is busy".to_owned(),
                    ))
                }
            }
        } else {
            self.lock_state()?
        };
        let mut document = self.read_rebind_locked()?;
        let Some(mut operation) = document.pending.clone() else {
            return Ok(RebindApply::None);
        };
        if flipped(&operation, &self.thread_bindings()?) {
            drop(state_lock);
            drop(binding_lock);
            return Ok(RebindApply::Done(
                self.settle_rebind(operation, delivery, applied_by)?,
            ));
        }
        // A prepared journal whose flip never landed is decided fresh below.
        operation.prepared = None;
        if self.binding_health_repoint_locked()?.0 {
            let outcome = self.refuse_rebind_locked(
                &mut document,
                &operation,
                "a whole-bridge repoint is pending; let it apply, then run \
                 rebind-thread again"
                    .to_owned(),
                applied_by,
            )?;
            return Ok(RebindApply::Done(outcome));
        }
        let snapshot = self.rebind_snapshot_locked()?;
        let args = RebindArgs {
            thread_id: operation.thread_id.clone(),
            channel_id: Some(operation.channel_id.clone()),
            root_message_id: Some(operation.root_message_id.clone()),
            agent_name: operation.agent_name.clone(),
        };
        let resolved = match resolve(&snapshot, &agents, &args, operation.unrestricted) {
            Ok(resolved) => resolved,
            Err(reason) => {
                let outcome =
                    self.refuse_rebind_locked(&mut document, &operation, reason, applied_by)?;
                return Ok(RebindApply::Done(outcome));
            }
        };
        if resolved.agent.token != operation.agent_token
            || resolved.bridge_target != operation.bridge_target
            || resolved.old.as_ref().map(|row| &row.expected)
                != operation.old.as_ref().map(|row| &row.expected)
        {
            let outcome = self.refuse_rebind_locked(
                &mut document,
                &operation,
                "the binding row, the agent generation, or the bridge target changed \
                 since the rebind was recorded; run rebind-thread again"
                    .to_owned(),
                applied_by,
            )?;
            return Ok(RebindApply::Done(outcome));
        }
        let mut bindings = snapshot.bindings;
        let mut opened = unix_millis();
        while bindings.iter().any(|binding| {
            binding.channel_id == operation.channel_id
                && binding.thread_id == operation.thread_id
                && binding.root_message_id == operation.root_message_id
                && binding.opened_at_millis == opened
        }) {
            opened = opened.checked_add(1).ok_or_else(|| {
                ChatRuntimeError::invalid("no distinct binding opening time remains")
            })?;
        }
        operation.prepared = Some(Prepared {
            new_opened_at_millis: opened,
            old: resolved.old.clone(),
            replaced: resolved.other_active.iter().map(RowTuple::of).collect(),
            requests: resolved.requests,
        });
        document.pending = Some(operation.clone());
        self.write_rebind_locked(&mut document)?;
        // The flip, in the same state-lock hold as the journal snapshot. The old
        // row is ended, never mutated into the new agent, and keeps any notice it
        // still owes; the new row carries this operation's notice and one parent
        // notice of its own.
        let now = unix_millis();
        if let Some(old) = resolved
            .old
            .as_ref()
            .filter(|old| old.expected.state == "active")
        {
            if let Some(row) = bindings.iter_mut().find(|binding| {
                binding.channel_id == operation.channel_id
                    && binding.thread_id == operation.thread_id
                    && binding.root_message_id == old.expected.root_message_id
                    && binding.opened_at_millis == old.expected.opened_at_millis
                    && binding.is_active()
            }) {
                row.mark_ended("rebound", now);
            }
        }
        let link = self
            .closure_thread_link(&operation.channel_id, &operation.thread_id)
            .unwrap_or_else(|| operation.thread_id.clone());
        let mut notices = Vec::new();
        if let Some(prepared) = &operation.prepared {
            for tuple in &prepared.replaced {
                if let Some(row) = bindings
                    .iter_mut()
                    .find(|binding| tuple.matches(binding) && binding.is_active())
                {
                    let notice = replaced_thread_notice(row, &link);
                    row.mark_ended("replaced", now);
                    row.replaced_by = Some(operation.thread_id.clone());
                    row.superseded_by_thread_id = Some(operation.thread_id.clone());
                    row.replaced_notice_body = Some(notice.body.clone());
                    notices.push(notice);
                }
            }
        }
        let body = format!(
            "[agentctl] This thread was rebound to {}. Messages in this thread now \
             go to {}.",
            operation.agent_name, operation.agent_name
        );
        let parent_digest = Sha256::digest(operation.operation_id.as_bytes());
        let parent_hex: String = parent_digest
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let mut row = bang::ThreadBinding {
            channel_id: operation.channel_id.clone(),
            thread_id: operation.thread_id.clone(),
            agent_name: operation.agent_name.clone(),
            agent_token: operation.agent_token.clone(),
            root_message_id: operation.root_message_id.clone(),
            opened_at_millis: opened,
            state: "active".to_owned(),
            ended_reason: None,
            parent_notice_id: format!("chat-rebind-{parent_hex}"),
            parent_notified: false,
            replaced_by: None,
            replaced_notice_body: None,
            opened_by: Some(operation.requested_by.clone()),
            pending_notice: None,
            ended_at_millis: None,
            superseded_by_thread_id: None,
        };
        // Built from the new row in hand (#3060); replies the
        // rebind moves keep their stored stamps and gain no row id.
        let notice = BangPost::new(
            operation_id_from_parts(
                b"agentctl-chat-rebind-notice\0",
                &[
                    &operation.channel_id,
                    &operation.thread_id,
                    &operation.root_message_id,
                    &operation.operation_id,
                    &body,
                ],
            ),
            operation.channel_id.clone(),
            operation.thread_id.clone(),
            body,
            &binding_notice_context(Some(&row)),
        );
        Self::set_pending_notice(
            &mut row,
            &format!("rebind:{}", operation.operation_id),
            &notice,
        );
        bindings.push(row);
        self.save_thread_bindings(&bindings)?;
        notices.push(notice);
        for notice in &notices {
            // Best effort: each durable row source regenerates its exact post.
            let _ = self.queue_bang_post(notice);
        }
        drop(state_lock);
        drop(binding_lock);
        Ok(RebindApply::Done(
            self.settle_rebind(operation, delivery, applied_by)?,
        ))
    }

    /// Save the standing operation. Caller holds the state lock.
    fn store_rebind_locked(&self, operation: &RebindOperation) -> Result<()> {
        let mut document = self.read_rebind_locked()?;
        if document
            .pending
            .as_ref()
            .is_none_or(|pending| pending.operation_id != operation.operation_id)
        {
            return Err(ChatRuntimeError::invalid(
                "the pending rebind changed while it was being applied",
            ));
        }
        document.pending = Some(operation.clone());
        self.write_rebind_locked(&mut document)
    }

    /// Settle a flipped journal and record its outcome. Each key's request write and
    /// journal outcome share one state-lock hold; a crash between the two files is
    /// read back from the record's phase and target, so a prompt is never probed
    /// into a second typing and a withdrawn prompt still moves.
    fn settle_rebind(
        &self,
        mut operation: RebindOperation,
        delivery: &dyn CoordinatorDelivery,
        applied_by: &str,
    ) -> Result<RebindOutcome> {
        let count = operation
            .prepared
            .as_ref()
            .ok_or_else(|| ChatRuntimeError::invalid("a rebind settled before its flip"))?
            .requests
            .len();
        for index in 0..count {
            let entry = operation
                .prepared
                .as_ref()
                .map(|prepared| prepared.requests[index].clone())
                .ok_or_else(|| ChatRuntimeError::invalid("the rebind journal vanished"))?;
            if entry.settled.is_none() {
                self.settle_rebind_request(&mut operation, index, &entry, delivery)?;
            }
            let entry = operation
                .prepared
                .as_ref()
                .map(|prepared| prepared.requests[index].clone())
                .ok_or_else(|| ChatRuntimeError::invalid("the rebind journal vanished"))?;
            if !entry.finished {
                // Typed or newly uncertain raw and `/goal` work finishes as a
                // delivery pass finishes it. Closed replies mean a crashed
                // attempt already did, so nothing is answered twice.
                match (&entry.settled, self.read_request(&entry.key)) {
                    (Some(class), Ok(record)) if !record.reply_closed => {
                        let owes =
                            record.raw_text.is_some() || self.goal_command(&record).is_some();
                        match class.outcome.as_str() {
                            "delivered_to_previous" => {
                                reply_to_goal_command(self, delivery, &record, None);
                                finish_raw_delivery(self, &record);
                            }
                            "uncertain" => {
                                reply_to_goal_command(
                                    self,
                                    delivery,
                                    &record,
                                    class.detail.as_deref(),
                                );
                                finish_raw_delivery(self, &record);
                            }
                            _ => {}
                        }
                        if owes
                            && matches!(
                                class.outcome.as_str(),
                                "delivered_to_previous" | "uncertain"
                            )
                            && self
                                .read_request(&entry.key)
                                .is_ok_and(|record| !record.reply_closed)
                        {
                            return Err(ChatRuntimeError::invalid(format!(
                                "request {} raw or goal finishing did not close its replies",
                                entry.key
                            )));
                        }
                    }
                    _ => {}
                }
                if let Some(prepared) = &mut operation.prepared {
                    prepared.requests[index].finished = true;
                }
                let _lock = self.lock_state()?;
                self.store_rebind_locked(&operation)?;
            }
        }
        let prepared = operation
            .prepared
            .clone()
            .ok_or_else(|| ChatRuntimeError::invalid("the rebind journal vanished"))?;
        let mut outcome = outcome_base(
            Some(operation.operation_id.clone()),
            &operation.channel_id,
            &operation.thread_id,
            &operation.root_message_id,
            &operation.agent_name,
            &prepared.old,
            &operation.requested_by,
            operation.requested_at_millis,
        );
        outcome.applied_at_millis = Some(unix_millis());
        outcome.applied_by = Some(applied_by.to_owned());
        outcome.new_opened_at_millis = Some(prepared.new_opened_at_millis);
        outcome.replaced_threads = prepared
            .replaced
            .iter()
            .map(|tuple| tuple.thread_id.clone())
            .collect();
        outcome.requests = request_outcomes(&prepared.requests);
        {
            let _lock = self.lock_state()?;
            let mut document = self.read_rebind_locked()?;
            if document
                .pending
                .as_ref()
                .is_none_or(|pending| pending.operation_id != operation.operation_id)
            {
                return Err(ChatRuntimeError::invalid(
                    "the pending rebind changed while it was being applied",
                ));
            }
            document.pending = None;
            document.applied.push(outcome.clone());
            self.write_rebind_locked(&mut document)?;
        }
        // Best effort, helper or not: a posting failure leaves the durable pending
        // notice on its row and never undoes the rebind.
        let _ = self.flush_bang_posts();
        Ok(outcome)
    }

    fn settle_rebind_request(
        &self,
        operation: &mut RebindOperation,
        index: usize,
        entry: &JournalRequest,
        delivery: &dyn CoordinatorDelivery,
    ) -> Result<()> {
        let new_agent = operation.agent_name.clone();
        let new_token = operation.agent_token.clone();
        let from_agent = entry.from_agent.clone();
        let resumed = move |record: &RequestRecord| -> Option<SettledEntry> {
            if record.target_agent.as_deref() == Some(new_agent.as_str())
                && record.target_token.as_deref() == Some(new_token.as_str())
                && matches!(
                    record.phase,
                    RequestPhase::Pending | RequestPhase::Submitting
                )
            {
                return Some(if from_agent == new_agent {
                    settled("adopted", "already_new_queue", None)
                } else {
                    settled("moved", "resumed", None)
                });
            }
            match record.phase {
                RequestPhase::Delivered => Some(settled("delivered_to_previous", "typed", None)),
                RequestPhase::DeliveryUncertain => Some(settled(
                    "uncertain",
                    "resumed",
                    record.delivery_error.clone(),
                )),
                RequestPhase::Pending | RequestPhase::Submitting => None,
            }
        };
        let record = match self.read_request(&entry.key) {
            Ok(record) => record,
            Err(ChatRuntimeError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return self.record_rebind_class(
                    operation,
                    index,
                    settled(
                        "uncertain",
                        "retired",
                        Some("the request was retired while the rebind was settling".to_owned()),
                    ),
                );
            }
            Err(error) => return Err(error),
        };
        let mut class = match resumed(&record) {
            Some(class) => class,
            None => probe_waiting(entry, &operation.agent_name, delivery, true),
        };
        if class.outcome == "delivered_to_previous" {
            // The receipt wrapper saves the proof, as a pass does.
            self.note_processed(delivery, &entry.from_agent, &record.delivery_message_id);
        }
        let _lock = self.lock_state()?;
        match self.read_request(&entry.key) {
            Ok(current) => {
                if let Some(already) = resumed(&current) {
                    class = already;
                } else {
                    let mut current = current;
                    match class.outcome.as_str() {
                        "moved" => {
                            current.target_agent = Some(operation.agent_name.clone());
                            current.target_token = Some(operation.agent_token.clone());
                            let detail = format!(
                                "moved from {} to {} by a thread rebind",
                                entry.from_agent, operation.agent_name
                            );
                            self.set_delivery_phase_locked(
                                current,
                                RequestPhase::Pending,
                                Some(&detail),
                            )?;
                        }
                        "adopted" => {
                            // The queue does not change, so phase, start, reply mode,
                            // and error stay; only the explicit target is stamped,
                            // which also holds a bridge-target record against a
                            // later whole-bridge repoint.
                            current.target_agent = Some(operation.agent_name.clone());
                            current.target_token = Some(operation.agent_token.clone());
                            let mut checkpoint = self.read_checkpoint()?;
                            self.write_request_accounted(&current, &mut checkpoint)?;
                            self.persist_checkpoint(&mut checkpoint)?;
                        }
                        "delivered_to_previous" => {
                            self.set_delivery_phase_locked(current, RequestPhase::Delivered, None)?;
                        }
                        _ => {
                            self.set_delivery_phase_locked(
                                current,
                                RequestPhase::DeliveryUncertain,
                                class.detail.as_deref(),
                            )?;
                        }
                    }
                }
            }
            Err(ChatRuntimeError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                class = settled(
                    "uncertain",
                    "retired",
                    Some("the request was retired while the rebind was settling".to_owned()),
                );
            }
            Err(error) => return Err(error),
        }
        if let Some(prepared) = &mut operation.prepared {
            prepared.requests[index].finished =
                matches!(class.outcome.as_str(), "moved" | "adopted");
            prepared.requests[index].settled = Some(class);
        }
        self.store_rebind_locked(operation)
    }

    fn record_rebind_class(
        &self,
        operation: &mut RebindOperation,
        index: usize,
        class: SettledEntry,
    ) -> Result<()> {
        if let Some(prepared) = &mut operation.prepared {
            prepared.requests[index].finished = true;
            prepared.requests[index].settled = Some(class);
        }
        let _lock = self.lock_state()?;
        self.store_rebind_locked(operation)
    }

    /// The thread and parent notice states of one outcome's exact new row:
    /// `pending` while its durable source stands, `posted` or `queued` once the
    /// flush or the parent queue took it, `unavailable` when no row answers.
    pub(crate) fn rebind_notice_states(&self, outcome: &RebindOutcome) -> (String, String) {
        let row = self.thread_bindings().ok().and_then(|bindings| {
            bindings.into_iter().find(|binding| {
                binding.channel_id == outcome.channel_id
                    && binding.thread_id == outcome.thread_id
                    && binding.root_message_id == outcome.root_message_id
                    && Some(binding.opened_at_millis) == outcome.new_opened_at_millis
            })
        });
        match row {
            Some(row) => (
                if row.pending_notice.as_ref().is_some_and(|notice| {
                    outcome
                        .operation_id
                        .as_ref()
                        .is_some_and(|id| notice.key == format!("rebind:{id}"))
                }) {
                    "pending".to_owned()
                } else {
                    "posted".to_owned()
                },
                if row.parent_notified {
                    "queued".to_owned()
                } else {
                    "pending".to_owned()
                },
            ),
            None => ("unavailable".to_owned(), "unavailable".to_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use chat_subscription::{EventSequence, InboundMessage, MessageId, ThreadId};

    use super::*;
    use crate::chat_runtime::tests::{
        assert_sink_authorship, config, install_observed_sink, observed_sink_records,
        observed_transport, temporary,
    };

    #[derive(Default)]
    struct Queues {
        states: Mutex<BTreeMap<(String, String), QueueMessageState>>,
        unreadable: Mutex<BTreeSet<String>>,
        stuck: Mutex<BTreeSet<String>>,
        withdrawn: Mutex<Vec<String>>,
    }

    impl Queues {
        fn set(&self, agent: &str, key: &str, state: QueueMessageState) {
            self.states
                .lock()
                .expect("queue lock")
                .insert((agent.to_owned(), format!("chat-{key}")), state);
        }
    }

    impl CoordinatorDelivery for Queues {
        fn message_state(
            &self,
            agent_name: &str,
            message_id: &str,
        ) -> std::result::Result<Option<QueueMessageState>, String> {
            if self.unreadable.lock().expect("lock").contains(message_id) {
                return Err("queue artifact cannot be read".to_owned());
            }
            Ok(self
                .states
                .lock()
                .expect("queue lock")
                .get(&(agent_name.to_owned(), message_id.to_owned()))
                .copied())
        }

        fn submit(
            &self,
            _agent_name: &str,
            _prompt: &str,
            _message_id: &str,
            _options: DrainOptions,
        ) -> std::result::Result<(), String> {
            panic!("a rebind never types a prompt");
        }

        fn drain(
            &self,
            _agent_name: &str,
            _options: DrainOptions,
        ) -> std::result::Result<(), String> {
            panic!("a rebind never drains a queue");
        }

        fn screen(&self, _agent_name: &str) -> std::result::Result<String, String> {
            Err("no pane in this fixture".to_owned())
        }

        fn withdraw(
            &self,
            agent_name: &str,
            message_id: &str,
        ) -> std::result::Result<bool, String> {
            self.withdrawn
                .lock()
                .expect("lock")
                .push(message_id.to_owned());
            if self.stuck.lock().expect("lock").contains(message_id) {
                return Ok(false);
            }
            let mut states = self.states.lock().expect("queue lock");
            match states.get_mut(&(agent_name.to_owned(), message_id.to_owned())) {
                Some(state) if *state == QueueMessageState::Pending => {
                    *state = QueueMessageState::Cancelled;
                    Ok(true)
                }
                _ => Ok(false),
            }
        }
    }

    struct Fixture {
        root: PathBuf,
        state: BridgeState,
        registry: PathBuf,
        sequence: u64,
    }

    fn write_agent(registry: &Path, name: &str, token: &str, lifecycle: &str) {
        let dir = registry.join("agents").join(name);
        fs::create_dir_all(&dir).expect("agent dir");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("private dir");
        let path = dir.join("agent.json");
        fs::write(
            &path,
            json!({"schema": 1, "name": name, "token": token, "harness": "claude",
                   "cwd": "/tmp", "created_at": 0, "lifecycle": lifecycle, "arguments": []})
            .to_string(),
        )
        .expect("record");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("private record");
    }

    fn fixture(name: &str) -> Fixture {
        let root = temporary(&format!("rebind-{name}"));
        let state = BridgeState::initialize(&root, config()).expect("initialize");
        let registry = temporary(&format!("rebind-{name}-registry"));
        fs::create_dir_all(registry.join("agents")).expect("agents");
        write_agent(&registry, "coordinator", "t-coord", "running");
        write_agent(&registry, "worker", "t-worker", "running");
        Fixture {
            root,
            state,
            registry,
            sequence: 0,
        }
    }

    impl Fixture {
        fn admit(&mut self, thread: &str, message: u64) -> String {
            self.admit_text(thread, message, &format!("request {message}"))
        }

        fn admit_text(&mut self, thread: &str, message: u64, text: &str) -> String {
            self.sequence += 1;
            let inbound = InboundMessage::new(
                ChannelId::new("spaces/example").expect("channel"),
                MessageId::new(format!("spaces/example/messages/{message}")).expect("message"),
                ThreadId::new(format!("spaces/example/threads/{thread}")).expect("thread"),
                SenderId::new("users/owner").expect("sender"),
                text.to_owned(),
                "2026-12-14T12:00:00Z",
                false,
            )
            .expect("inbound");
            let batch = DeliveryBatch::new(
                EventSequence::new(self.sequence).expect("sequence"),
                ProviderCursor::new(format!("cursor-{}", self.sequence)).expect("cursor"),
                DeliveryId::new(format!("delivery-{}", self.sequence)).expect("delivery"),
                vec![CommittableEvent::message_created(inbound)],
            )
            .expect("batch");
            self.state
                .admit_batch(&batch)
                .expect("admit")
                .new_request_keys
                .remove(0)
        }

        fn mutate(&self, key: &str, change: impl FnOnce(&mut RequestRecord)) {
            let mut record = self.state.read_request(key).expect("request");
            change(&mut record);
            let mut checkpoint = self.state.read_checkpoint().expect("checkpoint");
            self.state
                .write_request_accounted(&record, &mut checkpoint)
                .expect("rewrite");
            self.state
                .persist_checkpoint(&mut checkpoint)
                .expect("checkpoint");
        }

        fn run(&self, args: &RebindArgs, unrestricted: bool, queues: &Queues) -> RebindOutcome {
            self.state
                .request_rebind(&self.registry, args, &caller(unrestricted))
                .expect("record")
                .expect("accepted");
            match self
                .state
                .apply_pending_rebind(&self.registry, queues, "command", false)
                .expect("apply")
            {
                RebindApply::Done(outcome) => outcome,
                _ => panic!("the rebind did not finish"),
            }
        }
    }

    fn caller(unrestricted: bool) -> RebindCaller {
        RebindCaller {
            unrestricted,
            label: if unrestricted {
                "owner-terminal".to_owned()
            } else {
                "unproved-caller".to_owned()
            },
        }
    }

    fn args(thread: &str, agent: &str) -> RebindArgs {
        RebindArgs {
            thread_id: format!("spaces/example/threads/{thread}"),
            channel_id: None,
            root_message_id: None,
            agent_name: agent.to_owned(),
        }
    }

    fn row(thread: &str, name: &str, token: &str) -> bang::ThreadBinding {
        bang::ThreadBinding {
            channel_id: "spaces/example".to_owned(),
            thread_id: format!("spaces/example/threads/{thread}"),
            agent_name: name.to_owned(),
            agent_token: token.to_owned(),
            root_message_id: format!("spaces/example/messages/{thread}"),
            opened_at_millis: 1_000,
            state: "active".to_owned(),
            ended_reason: None,
            parent_notice_id: bang::parent_notice_id(thread),
            parent_notified: true,
            replaced_by: None,
            replaced_notice_body: None,
            opened_by: None,
            pending_notice: None,
            ended_at_millis: None,
            superseded_by_thread_id: None,
        }
    }

    fn class<'a>(outcome: &'a RebindOutcome, key: &str) -> &'a RebindRequestOutcome {
        outcome
            .requests
            .iter()
            .find(|entry| entry.key == key)
            .unwrap_or_else(|| panic!("no outcome for {key}"))
    }

    #[test]
    fn a_missing_rows_thread_settles_each_request_by_queue_evidence() {
        let mut fixture = fixture("table");
        let keys: Vec<String> = (1..=13).map(|index| fixture.admit("one", index)).collect();
        let other = fixture.admit("two", 99);
        let queues = Queues::default();
        for (index, key) in keys.iter().enumerate() {
            fixture.mutate(key, |record| {
                record.target_agent = Some("gone".to_owned());
                record.target_token = Some("t-gone".to_owned());
                if index > 0 {
                    record.delivery_started_at_millis = Some(record.admitted_at_millis);
                    record.phase = RequestPhase::Submitting;
                }
            });
        }
        queues.set("gone", &keys[2], QueueMessageState::Cancelled);
        queues.set("gone", &keys[3], QueueMessageState::Pending);
        queues.set("gone", &keys[4], QueueMessageState::Processed);
        queues.set("gone", &keys[5], QueueMessageState::Inflight);
        queues
            .unreadable
            .lock()
            .expect("lock")
            .insert(format!("chat-{}", keys[6]));
        queues.set("gone", &keys[7], QueueMessageState::Pending);
        queues
            .stuck
            .lock()
            .expect("lock")
            .insert(format!("chat-{}", keys[7]));
        // Already in the new queue, a bridge fallback, granted, awaiting,
        // answered, and already uncertain.
        fixture.mutate(&keys[8], |record| {
            record.target_agent = Some("worker".to_owned());
            record.target_token = None;
        });
        fixture.mutate(&keys[9], |record| {
            record.target_agent = None;
            record.target_token = None;
            record.delivery_started_at_millis = None;
            record.phase = RequestPhase::Pending;
        });
        fixture.mutate(&keys[10], |record| {
            record.sender_grant = Some(SenderGrant {
                sender_id: record.message.sender_id.clone(),
                created_at_millis: record.admitted_at_millis,
                expires_at_millis: record.admitted_at_millis + 60_000,
                note: None,
                expired_logged_at_millis: None,
            });
        });
        fixture.mutate(&keys[11], |record| {
            record.phase = RequestPhase::Delivered;
            record.delivered_at_millis = Some(record.admitted_at_millis);
        });
        fixture.mutate(&keys[12], |record| {
            record.phase = RequestPhase::DeliveryUncertain;
            record.delivery_error = Some("earlier doubt".to_owned());
        });
        fixture.mutate(&other, |record| {
            record.target_agent = Some("gone".to_owned());
        });
        fixture
            .state
            .save_thread_bindings(&[row("one", "gone", "t-gone")])
            .expect("bindings");

        let plan = fixture
            .state
            .plan_rebind(
                &fixture.registry,
                &args("one", "worker"),
                &caller(false),
                &queues,
            )
            .expect("plan")
            .expect("valid");
        assert_eq!(class(&plan, &keys[3]).outcome, "would_try_to_move");
        assert!(!fixture.root.join("rebind.json").exists());
        assert!(!fixture.registry.join(".chat_binding.lock").exists());
        assert!(queues.withdrawn.lock().expect("lock").is_empty());

        let outcome = fixture.run(&args("one", "worker"), false, &queues);
        assert_eq!(outcome.old_resolution, "missing");
        assert_eq!(outcome.old_stored_agent.as_deref(), Some("gone"));
        let expected = [
            (0, "moved", "never_started"),
            (1, "moved", "queue_absent"),
            (2, "moved", "queue_cancelled"),
            (3, "moved", "withdrawn"),
            (4, "delivered_to_previous", "typed"),
            (5, "uncertain", "inflight"),
            (6, "uncertain", "queue_unreadable"),
            (7, "uncertain", "take_back_unproved"),
            (8, "adopted", "already_new_queue"),
            (9, "moved", "never_started"),
            (10, "left_granted_or_settled", "granted_sender"),
            (11, "awaiting_reply_from_previous", "delivered_no_reply"),
            (12, "uncertain", "already_uncertain"),
        ];
        for (index, name, code) in expected {
            assert_eq!(class(&outcome, &keys[index]).outcome, name, "key {index}");
            assert_eq!(class(&outcome, &keys[index]).code, code, "key {index}");
        }
        for index in [0, 1, 2, 3, 8, 9] {
            let record = fixture.state.read_request(&keys[index]).expect("request");
            assert_eq!(
                record.target_agent.as_deref(),
                Some("worker"),
                "key {index}"
            );
            assert_eq!(
                record.target_token.as_deref(),
                Some("t-worker"),
                "key {index}"
            );
        }
        let typed = fixture.state.read_request(&keys[4]).expect("typed");
        assert_eq!(typed.phase, RequestPhase::Delivered);
        assert_eq!(typed.target_agent.as_deref(), Some("gone"));
        for index in [5, 6, 7, 12] {
            let record = fixture.state.read_request(&keys[index]).expect("uncertain");
            assert_eq!(record.phase, RequestPhase::DeliveryUncertain, "key {index}");
            assert_eq!(record.target_agent.as_deref(), Some("gone"), "key {index}");
        }
        assert_eq!(
            fixture
                .state
                .read_request(&other)
                .expect("other")
                .target_agent
                .as_deref(),
            Some("gone"),
            "another thread never changes"
        );
        let bindings = fixture.state.thread_bindings().expect("bindings");
        assert_eq!(bindings.len(), 2);
        assert_eq!(bindings[0].state, "ended");
        assert_eq!(bindings[0].ended_reason.as_deref(), Some("rebound"));
        assert!(bindings[0].ended_at_millis.is_some());
        assert_eq!(bindings[1].agent_name, "worker");
        assert!(bindings[1].is_active());
        assert!(!bindings[1].parent_notified);
        assert!(bindings[1].parent_notice_id.starts_with("chat-rebind-"));
        assert_eq!(
            fixture.state.rebind_notice_states(&outcome),
            ("pending".to_owned(), "pending".to_owned()),
            "no helper is required; both notices stay durable"
        );
        let health = fixture
            .state
            .binding_health_document(&fixture.registry, None)
            .expect("health");
        let current = health["bindings"]
            .as_array()
            .expect("rows")
            .iter()
            .find(|row| row["thread_id"] == "spaces/example/threads/one")
            .expect("current");
        assert_eq!(current["stored_agent_name"], "worker");
        assert_eq!(current["admission_route"]["kind"], "bound_agent");
        assert_eq!(current["admission_route"]["agent_name"], "worker");
        assert!(fixture.state.pending_rebind().expect("pending").is_none());
    }

    fn agent(name: &str, token: &str, lifecycle: &str) -> BindingRegistryAgent {
        BindingRegistryAgent {
            name: name.to_owned(),
            token: token.to_owned(),
            former_tokens: Vec::new(),
            lifecycle: lifecycle.to_owned(),
            adapter: "herdr".to_owned(),
            harness: "codex".to_owned(),
            paused: false,
            pane_id: None,
        }
    }

    fn snapshot(bindings: Vec<bang::ThreadBinding>) -> RebindSnapshot {
        RebindSnapshot {
            config: config(),
            bindings,
            records: Vec::new(),
        }
    }

    #[test]
    fn row_variants_guards_and_damage_are_judged_fresh() {
        let mut renamed = agent("new-name", "t-new", "running");
        renamed.former_tokens = vec!["t-old".to_owned()];
        let agents = vec![
            agent("coordinator", "t-coord", "running"),
            agent("worker", "t-worker", "starting"),
            agent("stopped", "t-stopped", "stopped"),
            renamed,
        ];
        let judge = |bindings, unrestricted| {
            resolve(
                &snapshot(bindings),
                &agents,
                &args("one", "worker"),
                unrestricted,
            )
        };
        let stopped = judge(vec![row("one", "stopped", "t-stopped")], false).expect("stopped");
        assert_eq!(
            stopped.old.expect("old").resolution,
            "resolved_current_token"
        );
        let former = judge(vec![row("one", "old-name", "t-old")], false).expect("renamed");
        let old = former.old.expect("old");
        assert_eq!(old.resolution, "resolved_former_token");
        assert_eq!(old.current_agent.as_deref(), Some("new-name"));
        let name_only = judge(vec![row("one", "worker", "")], false).expect("name only");
        assert_eq!(name_only.old.expect("old").resolution, "name_only");
        let mut ended = row("one", "gone", "t-gone");
        ended.state = "ended".to_owned();
        ended.root_message_id = "spaces/example/messages/opener".to_owned();
        let ended = judge(vec![ended], false).expect("ended");
        assert_eq!(ended.root_message_id, "spaces/example/messages/opener");
        // The same agent's own row never blocks a restricted caller.
        judge(vec![row("one", "worker", "t-worker")], false).expect("same agent");
        // Another active row refuses a restricted caller and is replaced
        // for a proved owner terminal, mirroring open-thread.
        let both = vec![
            row("one", "gone", "t-gone"),
            row("two", "worker", "t-worker"),
        ];
        assert!(judge(both.clone(), false)
            .expect_err("restricted")
            .contains("already has 1 active"));
        assert_eq!(judge(both, true).expect("owner").other_active.len(), 1);
        // Damage and wrong channels refuse by name.
        let mut duplicate = row("one", "gone", "t-gone");
        duplicate.opened_at_millis = 2_000;
        assert!(judge(vec![row("one", "gone", "t-gone"), duplicate], true)
            .expect_err("duplicate")
            .contains("duplicate active"));
        let mut unknown = row("one", "gone", "t-gone");
        unknown.state = "mystery".to_owned();
        assert!(judge(vec![unknown], true)
            .expect_err("unknown")
            .contains("unknown state"));
        let mut wrong = args("one", "worker");
        wrong.channel_id = Some("spaces/other".to_owned());
        assert!(resolve(
            &snapshot(vec![row("one", "gone", "t-gone")]),
            &agents,
            &wrong,
            true
        )
        .expect_err("wrong channel")
        .contains("outside the configured"));
        assert!(resolve(
            &snapshot(vec![row("one", "gone", "t-gone")]),
            &agents,
            &args("one", "stopped"),
            true
        )
        .expect_err("not running")
        .contains("cannot be bound"));
        // No row and no retained evidence: a canonical form proves nothing.
        assert!(judge(Vec::new(), true)
            .expect_err("unproved")
            .contains("no bridge evidence"));
    }

    #[test]
    fn an_absent_row_needs_retained_evidence_and_a_checked_root() {
        let mut fixture = fixture("absent");
        let key = fixture.admit("one", 7);
        let record = fixture.state.read_request(&key).expect("request");
        let agents = vec![
            agent("coordinator", "t-coord", "running"),
            agent("worker", "t-worker", "running"),
        ];
        let mut state = snapshot(Vec::new());
        state.records = vec![record];
        let resolved = resolve(&state, &agents, &args("one", "worker"), false).expect("canonical");
        assert_eq!(resolved.root_message_id, "spaces/example/messages/one");
        let mut explicit = args("one", "worker");
        explicit.root_message_id = Some("spaces/example/messages/7".to_owned());
        assert_eq!(
            resolve(&state, &agents, &explicit, false)
                .expect("retained opener")
                .root_message_id,
            "spaces/example/messages/7"
        );
        explicit.root_message_id = Some("spaces/example/messages/elsewhere".to_owned());
        assert!(resolve(&state, &agents, &explicit, false)
            .expect_err("unproved root")
            .contains("neither the canonical root"));
    }

    #[test]
    fn owner_replacement_answered_raw_and_goal_work_follow_the_table() {
        let mut fixture = fixture("owner");
        let answered = fixture.admit("one", 1);
        let raw = fixture.admit("one", 2);
        let goal = fixture.admit_text("one", 3, "/goal finish the slice");
        fixture.mutate(&answered, |record| {
            record.target_agent = Some("gone".to_owned());
            record.phase = RequestPhase::Delivered;
            record.delivery_started_at_millis = Some(record.admitted_at_millis);
            record.delivered_at_millis = Some(record.admitted_at_millis);
            record.reply_count = 1;
            record.next_reply_ordinal = 2;
        });
        fixture.mutate(&raw, |record| {
            record.target_agent = Some("gone".to_owned());
            record.raw_text = Some("bare keys".to_owned());
            record.delivery_started_at_millis = Some(record.admitted_at_millis);
            record.phase = RequestPhase::Submitting;
        });
        fixture.mutate(&goal, |record| {
            record.target_agent = Some("gone".to_owned());
        });
        let queues = Queues::default();
        queues.set("gone", &raw, QueueMessageState::Processed);
        fixture
            .state
            .save_thread_bindings(&[
                row("one", "gone", "t-gone"),
                row("two", "worker", "t-worker"),
            ])
            .expect("bindings");
        let outcome = fixture.run(&args("one", "worker"), true, &queues);
        assert_eq!(outcome.replaced_threads, ["spaces/example/threads/two"]);
        assert_eq!(class(&outcome, &answered).outcome, "answered_or_closed");
        assert_eq!(class(&outcome, &raw).outcome, "delivered_to_previous");
        assert!(
            fixture.state.read_request(&raw).expect("raw").reply_closed,
            "typed raw work finishes as a pass finishes it"
        );
        assert_eq!(class(&outcome, &goal).outcome, "moved");
        let bindings = fixture.state.thread_bindings().expect("bindings");
        let replaced = bindings
            .iter()
            .find(|binding| binding.thread_id.ends_with("/two"))
            .expect("replaced");
        assert_eq!(replaced.ended_reason.as_deref(), Some("replaced"));
        assert!(replaced.replaced_notice_body.is_some());
        // One parent notice per binding: marking the new row exact
        // leaves every other row's notice state alone.
        let new = bindings.last().expect("new").clone();
        fixture
            .state
            .mark_parent_notified_exact(&new)
            .expect("mark");
        assert_eq!(fixture.state.rebind_notice_states(&outcome).1, "queued");
    }

    #[test]
    fn pending_operations_exclude_each_other_and_a_changed_row_refuses() {
        let fixture = fixture("pending");
        fixture
            .state
            .save_thread_bindings(&[row("one", "gone", "t-gone")])
            .expect("bindings");
        let first = fixture
            .state
            .request_rebind(&fixture.registry, &args("one", "worker"), &caller(false))
            .expect("record")
            .expect("accepted");
        let joined = fixture
            .state
            .request_rebind(&fixture.registry, &args("one", "worker"), &caller(true))
            .expect("join")
            .expect("standing");
        assert_eq!(first, joined, "the same arguments join the operation");
        assert!(fixture
            .state
            .request_rebind(
                &fixture.registry,
                &args("one", "coordinator"),
                &caller(true)
            )
            .expect("conflict")
            .expect_err("conflicting")
            .contains("already pending"));
        assert!(fixture
            .state
            .request_repoint("worker", None, "test")
            .expect_err("repoint beside a rebind")
            .to_string()
            .contains("thread rebind is pending"));
        // The row ends between record and apply: a dry plan was never
        // authority, and the definite change records a refusal.
        let mut bindings = fixture.state.thread_bindings().expect("bindings");
        bindings[0].mark_ended("cli-end", 2_000);
        fixture.state.save_thread_bindings(&bindings).expect("end");
        let queues = Queues::default();
        let RebindApply::Done(outcome) = fixture
            .state
            .apply_pending_rebind(&fixture.registry, &queues, "service", false)
            .expect("apply")
        else {
            panic!("a changed row decides");
        };
        assert!(outcome
            .refused
            .as_deref()
            .is_some_and(|reason| reason.contains("changed since")));
        // And a pending repoint refuses a rebind recording in return.
        fixture
            .state
            .request_repoint("worker", None, "test")
            .expect("repoint");
        assert!(fixture
            .state
            .request_rebind(&fixture.registry, &args("one", "worker"), &caller(true))
            .expect("record")
            .expect_err("repoint pending")
            .contains("repoint is pending"));
    }

    #[test]
    fn a_crash_after_the_flip_resumes_the_journal_and_posts_no_second_notice() {
        let mut fixture = fixture("crash");
        let waiting = fixture.admit("one", 1);
        let written = fixture.admit("one", 2);
        for key in [&waiting, &written] {
            fixture.mutate(key, |record| {
                record.target_agent = Some("gone".to_owned());
                record.target_token = Some("t-gone".to_owned());
            });
        }
        // The second request write landed before the crash; its journal
        // outcome did not. Resume reads it back, never probes it again.
        fixture.mutate(&written, |record| {
            record.target_agent = Some("worker".to_owned());
            record.target_token = Some("t-worker".to_owned());
        });
        let mut old = row("one", "gone", "t-gone");
        old.mark_ended("rebound", 2_000);
        let mut new = row("one", "worker", "t-worker");
        new.opened_at_millis = 2_000;
        new.parent_notified = false;
        new.parent_notice_id = "chat-rebind-fixture".to_owned();
        new.pending_notice = Some(bang::PendingBindingNotice {
            key: "rebind:operation-fixture".to_owned(),
            operation_id: "00000000-0000-4000-8000-000000000001".to_owned(),
            body: "[agentctl] This thread was rebound to worker.".to_owned(),
        });
        fixture
            .state
            .save_thread_bindings(&[old, new])
            .expect("flipped bindings");
        let journal = |key: &str| JournalRequest {
            key: key.to_owned(),
            from_agent: "gone".to_owned(),
            started: false,
            settled: None,
            finished: false,
        };
        let mut document = RebindDocument {
            version: STATE_VERSION,
            pending: Some(RebindOperation {
                operation_id: "operation-fixture".to_owned(),
                requested_at_millis: 2_000,
                requested_by: "owner-terminal".to_owned(),
                unrestricted: true,
                channel_id: "spaces/example".to_owned(),
                thread_id: "spaces/example/threads/one".to_owned(),
                root_message_id: "spaces/example/messages/one".to_owned(),
                agent_name: "worker".to_owned(),
                agent_token: "t-worker".to_owned(),
                bridge_target: "coordinator".to_owned(),
                old: None,
                prepared: Some(Prepared {
                    new_opened_at_millis: 2_000,
                    old: None,
                    replaced: Vec::new(),
                    requests: vec![journal(&waiting), journal(&written)],
                }),
            }),
            applied: Vec::new(),
        };
        {
            let _lock = fixture.state.lock_state().expect("lock");
            fixture
                .state
                .write_rebind_locked(&mut document)
                .expect("journal");
        }
        assert!(fixture.state.rebind_pass_blocked().expect("blocked"));
        let queues = Queues::default();
        let RebindApply::Done(outcome) = fixture
            .state
            .apply_pending_rebind(&fixture.registry, &queues, "service", true)
            .expect("resume")
        else {
            panic!("the journal finishes");
        };
        assert_eq!(class(&outcome, &waiting).outcome, "moved");
        assert_eq!(class(&outcome, &written).code, "resumed");
        let bindings = fixture.state.thread_bindings().expect("bindings");
        assert_eq!(bindings.len(), 2, "no second row");
        assert_eq!(
            bindings[1]
                .pending_notice
                .as_ref()
                .map(|notice| notice.key.as_str()),
            Some("rebind:operation-fixture"),
            "the same durable notice, not a second one"
        );
        assert!(!fixture.state.rebind_pass_blocked().expect("clear"));
    }
    #[test]
    fn a_rebind_and_its_replaced_notice_carry_their_exact_rows_to_a_sink() {
        // #3060 observed sink bytes: the new row and the replaced row.
        let fixture = fixture("authorship");
        install_observed_sink(&fixture.root);
        let old = row("one", "gone", "t-gone");
        let replaced = row("two", "worker", "t-worker");
        let old_id = crate::chat_runtime::binding_health::binding_id(&old);
        let replaced_id = crate::chat_runtime::binding_health::binding_id(&replaced);
        fixture
            .state
            .save_thread_bindings(&[old, replaced])
            .expect("bindings");
        let outcome = fixture.run(&args("one", "worker"), true, &Queues::default());
        assert_eq!(outcome.replaced_threads, ["spaces/example/threads/two"]);
        let bindings = fixture.state.thread_bindings().expect("bindings");
        let new = bindings.last().expect("the new row");
        assert_eq!(new.agent_name, "worker");
        assert_eq!(new.thread_id, "spaces/example/threads/one");
        let new_id = crate::chat_runtime::binding_health::binding_id(new);
        assert_ne!(new_id, old_id, "the new row, never the ended row");
        let helper_root = temporary("rebind-authorship-helper");
        let mut transport = observed_transport(
            &fixture.root,
            &helper_root,
            "spaces/example/messages/notice",
        );
        assert_eq!(
            fixture
                .state
                .send_pending_bang_posts(&mut transport)
                .expect("flush"),
            2
        );
        let records = observed_sink_records(&fixture.root);
        assert_eq!(records.len(), 2, "{records:?}");
        let author = json!({"kind": "bridge", "origin": "binding_notice",
                            "agent": null, "generation": null});
        let by_thread = |thread: &str| {
            records
                .iter()
                .find(|record| record["thread_id"].as_str() == Some(thread))
                .unwrap_or_else(|| panic!("no sink record for {thread}"))
        };
        let rebound = by_thread("spaces/example/threads/one");
        assert!(
            rebound["text"]
                .as_str()
                .expect("text")
                .contains("was rebound to worker"),
            "{rebound}"
        );
        assert_sink_authorship(rebound, author.clone(), Some(&new_id), None, None);
        let ended = by_thread("spaces/example/threads/two");
        assert!(
            ended["text"]
                .as_str()
                .expect("text")
                .contains("ended because a new thread was started"),
            "{ended}"
        );
        assert_sink_authorship(ended, author, Some(&replaced_id), None, None);
        fs::remove_dir_all(&fixture.root).expect("cleanup");
        fs::remove_dir_all(&fixture.registry).expect("cleanup");
        fs::remove_dir_all(helper_root).expect("cleanup");
    }
}
