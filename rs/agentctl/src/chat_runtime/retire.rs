//! `chat retire` (#2809 chat-bridge-rename-strands-requests, retire v1): write off one request
//! whose prompt still waits, with a durable note, and tell the owner, never typing it.
//!
//! A request can wait for ever when its agent cannot be reached under the name it was admitted
//! for, as after a rename or a revive. `chat settle` decides only uncertain deliveries; this
//! command decides a waiting one. It runs only while the bridge is stopped: it takes the
//! bridge's runner lease and holds it throughout, so no delivery pass can run between its checks
//! and its write. The bridge's owner stops the bridge, retires, and starts it again; messages
//! that arrive meanwhile are admitted when it starts.
//!
//! The queues it looks at are every registered queue that could still type the prompt: the
//! agent the request resolves to by its generation token (through a rename or a revive, or every
//! candidate when that is ambiguous), and the agent the bridge would deliver to today by the
//! recorded name, or by a live alias of it. The archived queues of the recorded generation and
//! its revive chain are read too.
//!
//! It reads all of them before it writes anything, and refuses with nothing changed when a
//! prompt was typed, or when only a queue tombstone could keep a copy from being typed (a copy in
//! flight, an archived copy a revive may still carry, a queue it cannot read, or an agent whose
//! input it does not read) unless `--force`. The owner's notice is checked the same way first.
//! Only then does it write a tombstone, which every drain checks before it types, in each
//! readable queue; the oldest drainer that honours tombstones is [`OLDEST_TOMBSTONE_DRAINER`].
//! A drain that takes a queue between the read and the tombstone makes the retirement go ahead
//! as "may have been delivered". A refusal after that point (the registry or the request
//! changing) says that what was written to the queues stays, and marks the request uncertain at
//! once with the bridge's report to the owner stored, so the owner hears without waiting for the
//! uncertain bound.
//!
//! The record it writes is a pair every bridge release already accepts: phase
//! `delivery_uncertain` with an `abandoned` settlement (who, when, why), the evidence in the
//! delivery error, and the uncertain-report time, so a release without the settled check still
//! never resolves it again. The owner is told in the request's thread, once.

use super::*;

/// The oldest agentctl commit whose drains check queue tombstones before typing.
pub const OLDEST_TOMBSTONE_DRAINER: &str = "53bcc1a5e";

/// How a retirement's delivery error opens when no copy of the prompt could have been typed. A
/// later run recognises its own write, and its verdict, by this fixed opening.
const RETIRED_NOT_TYPED: &str = "retired, not typed, by ";

/// How a retirement's delivery error opens when a copy may have been typed.
const RETIRED_MAY_HAVE_BEEN_TYPED: &str = "retired, may have been typed, by ";

/// How the owner's reply opens when no copy of the prompt could have been typed.
const NOT_DELIVERED: &str = "Not delivered: this message was retired by ";

/// How the owner's reply opens when a copy may have been typed.
const MAY_HAVE_BEEN_DELIVERED: &str = "May have been delivered: this message was retired by ";

/// Whether a stored reply body reads as a retirement's owner notice, in
/// the tagged wording (#2817, italic first line or plain where italics
/// cannot survive) or the pre-#2817 `[agentctl] ` one. Text alone judges
/// only a record stored before the durable origin field; a record with
/// the field is judged by it, so an agent copy of this opening stays the
/// agent's.
pub(crate) fn is_retire_notice(body: &str) -> bool {
    let rest = body.strip_prefix("[agentctl] ").or_else(|| {
        body.strip_prefix(BRIDGE_TAG)
            .and_then(|rest| rest.strip_prefix("WARNING: "))
            .map(|rest| rest.strip_prefix('_').unwrap_or(rest))
    });
    rest.is_some_and(|rest| {
        rest.starts_with(NOT_DELIVERED) || rest.starts_with(MAY_HAVE_BEEN_DELIVERED)
    })
}

/// One retirement as the operator asks for it.
#[derive(Clone, Copy, Debug)]
pub struct RetireRequest<'a> {
    /// The request key, or its reply ID as the request prompt printed it.
    pub identifier: &'a str,
    /// Why, kept on the request and told to the owner.
    pub reason: &'a str,
    /// Who retires it.
    pub by: &'a str,
    /// Retire even where only a tombstone keeps the prompt from being typed.
    pub force: bool,
    /// The agent registry the bridge delivers into.
    pub registry: &'a Path,
    /// The time of the retirement, Unix milliseconds.
    pub now_millis: u64,
}

/// What a retirement did, as `chat retire` prints it.
#[derive(Clone, Debug)]
pub struct RetireOutcome {
    /// Whether the request is retired, now or by an earlier run.
    pub retired: bool,
    /// Whether it is retired while outbound chat is on but the owner's notice could not be
    /// stored; running the same command again stores it.
    pub owner_not_told: bool,
    /// The whole outcome as one JSON document.
    pub document: Value,
}

/// What one queue says about whether the prompt was or could still be typed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Verdict {
    /// No copy was typed, and none can be.
    NotTyped,
    /// A copy may have been typed.
    MayHaveBeenTyped,
    /// Only a tombstone keeps, or could keep, a copy from being typed.
    TombstoneOnly,
    /// The queue could not be read, and no tombstone is written there.
    Unknown,
    /// A copy was typed.
    Typed,
}

impl Verdict {
    fn name(self) -> &'static str {
        match self {
            Self::NotTyped => "not typed",
            Self::MayHaveBeenTyped => "may have been typed",
            Self::TombstoneOnly => "kept from typing only by a tombstone",
            Self::Unknown => "not known: not read, and no tombstone written",
            Self::Typed => "typed",
        }
    }

    /// Whether, without `--force`, it stops the retirement.
    fn needs_force(self) -> bool {
        matches!(self, Self::TombstoneOnly | Self::Unknown)
    }

    /// The closed code deregister journals. Retire keeps its words above.
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::NotTyped => "not_typed",
            Self::MayHaveBeenTyped => "may_have_been_typed",
            Self::TombstoneOnly => "tombstone_only",
            Self::Unknown => "unknown",
            Self::Typed => "typed",
        }
    }
}

/// One queue's evidence, shared by retire and deregister (#3085).
/// `state` is retire's human wording and may hold a raw error; only
/// `state_code` and [`Verdict::code`] may stand in a deregister plan.
#[derive(Clone, Debug)]
pub(super) struct Evidence {
    pub(super) queue: String,
    pub(super) state: String,
    pub(super) state_code: String,
    pub(super) kind: &'static str,
    pub(super) generation: Option<crate::chat_stranded::Generation>,
    pub(super) verdict: Verdict,
}

impl Evidence {
    fn document(&self) -> Value {
        json!({"queue": self.queue, "state": self.state, "verdict": self.verdict.name()})
    }
}

fn message_state_name(state: Option<agent_queue::queue::MessageState>) -> &'static str {
    match state {
        None => "absent",
        Some(agent_queue::queue::MessageState::Pending) => "pending",
        Some(agent_queue::queue::MessageState::Inflight) => "inflight",
        Some(agent_queue::queue::MessageState::Processed) => "processed",
        Some(agent_queue::queue::MessageState::Failed) => "failed",
        Some(agent_queue::queue::MessageState::Cancelled) => "cancelled",
    }
}

/// Retire words, a closed state code, and the verdict for one queue.
pub(super) type QueueObservation = (String, String, Verdict);

/// What the live queue `queue` says about `message_id` before anything is written to it.
fn read_live(queue: &Path, message_id: &str) -> QueueObservation {
    use agent_queue::queue::MessageState;
    match agent_queue::queue::message_state(queue, message_id) {
        Ok(Some(MessageState::Processed)) => (
            "processed".to_owned(),
            "processed".to_owned(),
            Verdict::Typed,
        ),
        Ok(Some(MessageState::Inflight)) => (
            "in flight".to_owned(),
            "inflight".to_owned(),
            Verdict::TombstoneOnly,
        ),
        Ok(Some(MessageState::Failed)) => (
            "failed (possibly submitted)".to_owned(),
            "failed".to_owned(),
            Verdict::MayHaveBeenTyped,
        ),
        Ok(state @ (None | Some(MessageState::Pending | MessageState::Cancelled))) => (
            message_state_name(state).to_owned(),
            message_state_name(state).to_owned(),
            Verdict::NotTyped,
        ),
        Err(error) => (
            format!("unreadable: {error}"),
            "unreadable".to_owned(),
            Verdict::Unknown,
        ),
    }
}

/// Tombstone `message_id` in the live queue `queue`, then say what the queue knows.
pub(super) fn tombstone_live(queue: &Path, message_id: &str, reason: &str) -> QueueObservation {
    use agent_queue::queue::{CancelOutcome, MessageState};
    let after = || agent_queue::queue::message_state(queue, message_id);
    match agent_queue::queue::cancel(queue, message_id, reason) {
        Ok(CancelOutcome::SetAside) => (
            "set aside untyped".to_owned(),
            "set_aside_untyped".to_owned(),
            Verdict::NotTyped,
        ),
        Ok(CancelOutcome::Unknown) => (
            "absent; tombstone written".to_owned(),
            "absent_tombstone_written".to_owned(),
            Verdict::NotTyped,
        ),
        Ok(CancelOutcome::AlreadyCancelled) => match after() {
            Ok(Some(MessageState::Processed)) => (
                "processed".to_owned(),
                "processed".to_owned(),
                Verdict::Typed,
            ),
            Ok(state) => (
                format!("already set aside ({})", message_state_name(state)),
                "already_set_aside".to_owned(),
                Verdict::NotTyped,
            ),
            Err(error) => (
                format!("unreadable: {error}"),
                "unreadable".to_owned(),
                Verdict::Unknown,
            ),
        },
        // A drain took the queue after it was read: the copy may be typed before the drain
        // checks the tombstone, so the retirement goes ahead as "may have been delivered".
        Ok(CancelOutcome::Pending) => (
            "pending while a drain holds the queue; tombstone written".to_owned(),
            "pending_tombstone_written".to_owned(),
            Verdict::MayHaveBeenTyped,
        ),
        Ok(CancelOutcome::Inflight) => (
            "in flight; tombstone written".to_owned(),
            "inflight_tombstone_written".to_owned(),
            Verdict::MayHaveBeenTyped,
        ),
        Ok(CancelOutcome::TooLate) => match after() {
            Ok(Some(MessageState::Processed)) => (
                "processed".to_owned(),
                "processed".to_owned(),
                Verdict::Typed,
            ),
            Ok(state) => (
                format!("{} (possibly submitted)", message_state_name(state)),
                if state == Some(MessageState::Failed) {
                    "failed".to_owned()
                } else {
                    "possibly_submitted".to_owned()
                },
                Verdict::MayHaveBeenTyped,
            ),
            Err(error) => (
                format!("unreadable: {error}"),
                "unreadable".to_owned(),
                Verdict::MayHaveBeenTyped,
            ),
        },
        Err(error) => (
            format!("tombstone not written: {error}"),
            "tombstone_not_written".to_owned(),
            Verdict::Unknown,
        ),
    }
}

/// What an archived queue, which nothing drains again, says about `message_id`.
fn read_archived(queue: &Path, message_id: &str) -> QueueObservation {
    use agent_queue::queue::MessageState;
    match agent_queue::queue::message_state(queue, message_id) {
        Ok(state @ (None | Some(MessageState::Cancelled))) => (
            message_state_name(state).to_owned(),
            message_state_name(state).to_owned(),
            Verdict::NotTyped,
        ),
        Ok(Some(MessageState::Processed)) => (
            "processed".to_owned(),
            "processed".to_owned(),
            Verdict::Typed,
        ),
        Ok(state @ Some(MessageState::Inflight | MessageState::Failed)) => (
            message_state_name(state).to_owned(),
            message_state_name(state).to_owned(),
            Verdict::MayHaveBeenTyped,
        ),
        // A revive may still be carrying this copy into its successor's queue.
        Ok(Some(MessageState::Pending)) => (
            "pending (a revive may still carry it into its successor's queue)".to_owned(),
            "pending".to_owned(),
            Verdict::TombstoneOnly,
        ),
        Err(error) => (
            format!("unreadable: {error}"),
            "unreadable".to_owned(),
            Verdict::Unknown,
        ),
    }
}

/// Every generation token reachable from `token` through a rename's
/// exact record, a revive edge, or a live record's former tokens.
/// Classification names the outcome; this keeps every ambiguous or
/// dead-chain candidate whose queue could still hold the prompt,
/// which a display resolution alone loses (#3085).
fn reachable_tokens(
    registry: &crate::chat_stranded::Registry,
    token: Option<&str>,
) -> BTreeSet<String> {
    let mut reached: BTreeSet<String> = token.iter().map(|token| (*token).to_owned()).collect();
    for _ in 0..16 {
        let mut added = Vec::new();
        for generation in registry.live.iter().chain(&registry.archived) {
            let successor = generation
                .revived_from
                .as_ref()
                .is_some_and(|from| reached.contains(from))
                || generation
                    .former_tokens
                    .iter()
                    .any(|former| reached.contains(former));
            if successor && !reached.contains(&generation.token) {
                added.push(generation.token.clone());
            }
        }
        if added.is_empty() {
            break;
        }
        reached.extend(added);
    }
    reached
}

/// The one queue derivation retire and deregister share (#3085):
/// generation resolution through a rename or revive, every ambiguous
/// candidate, the recorded name and its live alias, archived queues
/// of the generation and revive chain, and adapters with no queue
/// this command reads. `unproved_registry` is retire's synthetic
/// unknown row where no queue answers and the state's home registry
/// is not proved; deregister passes `None`, because its discovery
/// claim proves the registry. A `JournalWait` derives no queue.
/// Callers keep their phase gates and outcomes.
pub(super) fn derive_queue_rows(
    registry: &crate::chat_stranded::Registry,
    resolution: &crate::chat_stranded::Resolution,
    agent: &str,
    token: Option<&str>,
    message_id: &str,
    now_seconds: f64,
    unproved_registry: Option<&Path>,
) -> Vec<Evidence> {
    if matches!(
        resolution,
        crate::chat_stranded::Resolution::JournalWait { .. }
    ) {
        return Vec::new();
    }
    let reached = reachable_tokens(registry, token);
    let mut names: Vec<String> = match resolution {
        crate::chat_stranded::Resolution::Ambiguous { candidates, .. } => candidates
            .iter()
            .filter(|name| registry.live_named(name).is_some())
            .cloned()
            .collect(),
        other => other.live_target().map(str::to_owned).into_iter().collect(),
    };
    names.push(agent.to_owned());
    if let Some(alias) = registry.alias_of(agent, now_seconds) {
        names.push(alias.new.clone());
    }
    for generation in &registry.live {
        if reached.contains(&generation.token) {
            names.push(generation.name.clone());
        }
    }
    let mut live: Vec<&crate::chat_stranded::Generation> = Vec::new();
    for name in &names {
        if let Some(generation) = registry.live_named(name) {
            if !live.iter().any(|known| known.name == generation.name) {
                live.push(generation);
            }
        }
    }
    let mut evidence = Vec::new();
    for generation in live {
        let (state, state_code, verdict) = match (&generation.queue, generation.queue_backed()) {
            (Some(queue), true) => read_live(queue, message_id),
            _ => (
                format!(
                    "not read ({} keeps no queue this command reads)",
                    generation.adapter
                ),
                if generation.adapter == crate::headless::ADAPTER {
                    "not_read_headless".to_owned()
                } else if generation.adapter == "agentcloud" {
                    "not_read_cloud".to_owned()
                } else {
                    "not_read".to_owned()
                },
                Verdict::Unknown,
            ),
        };
        evidence.push(Evidence {
            queue: generation.place(),
            state,
            state_code,
            kind: "live",
            generation: Some(generation.clone()),
            verdict,
        });
    }
    for generation in registry
        .archived
        .iter()
        .filter(|generation| reached.contains(&generation.token))
    {
        // The same adapter judgment a live row gets: a headless or
        // cloud archived prompt, and a single-file record with no
        // queue at all, are unknown, never absent.
        let (state, state_code, verdict) = match (&generation.queue, generation.queue_backed()) {
            (Some(queue), true) => read_archived(queue, message_id),
            _ => (
                format!(
                    "not read ({} keeps no queue this command reads)",
                    generation.adapter
                ),
                if generation.adapter == crate::headless::ADAPTER {
                    "not_read_headless".to_owned()
                } else if generation.adapter == "agentcloud" {
                    "not_read_cloud".to_owned()
                } else {
                    "not_read".to_owned()
                },
                Verdict::Unknown,
            ),
        };
        evidence.push(Evidence {
            queue: generation.place(),
            state,
            state_code,
            kind: "archived",
            generation: Some(generation.clone()),
            verdict,
        });
    }
    // What the registry snapshot could not read is unknown queue
    // evidence, not an absent generation: an unreadable target
    // derived no rows at all, so a pending prompt archived as
    // though no queue answered. Any named agent's damage stays
    // unknown even beside a found target (#3085), because
    // `reachable_tokens` exists to reach generations beyond that
    // resolution and a corrupt successor may name the target in
    // `former_tokens`; a record that cannot be read cannot prove
    // it does not join the chain. A listing, archive, alias, or
    // journal problem can hide a queue or a journal wait the same
    // way. Two notes are not queue damage: the empty registry is
    // information, and abandoned attempts are read for token
    // masking alone, so their listing can hide no queue and must
    // not make retire demand `--force`.
    let unreadable: Vec<&String> = registry
        .problems
        .iter()
        .filter(|problem| {
            !problem.starts_with("the registry holds no agents")
                && !problem.starts_with("the registry's abandoned ")
        })
        .collect();
    if !unreadable.is_empty() {
        evidence.push(Evidence {
            queue: format!("{agent} (registry)"),
            state: format!(
                "unreadable: {}",
                unreadable
                    .iter()
                    .map(|problem| problem.as_str())
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
            state_code: "registry_unreadable".to_owned(),
            kind: "registry",
            generation: None,
            verdict: Verdict::Unknown,
        });
    }
    if evidence.is_empty() {
        if let Some(path) = unproved_registry {
            evidence.push(Evidence {
                queue: format!("--registry {}", path.display()),
                state: format!(
                    "no queue answers for {agent} there, and this bridge state does not live \
                     under that registry, so it is not known to be the one the bridge delivers into"
                ),
                state_code: "unproved_registry".to_owned(),
                kind: "unproved_registry",
                generation: None,
                verdict: Verdict::Unknown,
            });
        }
    }
    evidence
}

/// What the retirement left in `queue` for `message_id`: the item set aside for good, or a
/// tombstone in place. `None` when it changed nothing there.
fn queue_change(queue: &Path, message_id: &str, state: &str) -> Option<&'static str> {
    if state == "set aside untyped" {
        return Some("set aside untyped");
    }
    let tombstone = queue.join("cancel").join(format!("{message_id}.json"));
    std::fs::symlink_metadata(tombstone)
        .is_ok()
        .then_some("tombstone in place")
}

/// Whether `generation`'s registry entry still holds it, just before a tombstone goes into its
/// queue: its record is in place with the same token and adapter, so the tombstone cannot
/// recreate a directory that a rename has just moved away, and a generation that became
/// headless or cloud since it was judged is not tombstoned in a queue it no longer drains.
pub(super) fn still_registered(generation: &crate::chat_stranded::Generation) -> bool {
    let Some(directory) = generation.queue.as_deref().and_then(Path::parent) else {
        return false;
    };
    std::fs::read(directory.join("agent.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .is_some_and(|value| {
            value.get("token").and_then(Value::as_str) == Some(generation.token.as_str())
                && value
                    .get("adapter")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    == generation.adapter
                && generation.queue_backed()
        })
}

/// What a refusal says once something was written to a queue.
fn written_stays() -> String {
    format!(
        "what was written to the queues stays (a drainer at agentctl {OLDEST_TOMBSTONE_DRAINER} or \
         newer sets the prompt aside instead of typing it)"
    )
}

/// The owner's notice: who retired the request, when and why, and whether its prompt may have
/// reached `agent`.
fn owner_notice(may_have: bool, by: &str, reason: &str, at_millis: u64, agent: &str) -> String {
    let at = crate::chat_trace::et_stamp(at_millis as f64 / 1_000.0);
    let body = if may_have {
        format!(
            "{MAY_HAVE_BEEN_DELIVERED}{by} at {at}: {reason}\nIts prompt may have \
             reached {agent}; check there before sending it again."
        )
    } else {
        format!(
            "{NOT_DELIVERED}{by} at {at}: {reason}\nIt was not typed into {agent}; \
             send it again if it still needs an answer."
        )
    };
    bridge_post_text(BridgeLevel::Warning, &body)
}

impl BridgeState {
    /// Retire one waiting request: see the module documentation. The caller holds the runner
    /// lease. Gives the outcome; a refusal is an outcome with `retired: false` and the reason.
    pub fn retire_request(&self, request: &RetireRequest<'_>) -> Result<RetireOutcome> {
        validate_single_line(request.by, "retirement author", 200)?;
        if request.reason.trim().is_empty() {
            return Err(ChatRuntimeError::invalid("a retirement needs a reason"));
        }
        validate_optional_single_line_or_multiline(request.reason, "retirement reason", 2_000)?;
        let _gate = self.begin_mutation()?;
        let key = if valid_key(request.identifier) {
            request.identifier.to_owned()
        } else {
            self.request_for_reply_id(request.identifier)?
                .ok_or_else(|| {
                    ChatRuntimeError::invalid(format!(
                        "no retained request is named by {:?}: expected a request key or a reply ID",
                        request.identifier
                    ))
                })?
        };
        let record = self.read_request(&key)?;
        let refuse =
            |reason: String, evidence: &[Evidence], changed: &[Value]| -> Result<RetireOutcome> {
                let mut document = json!({
                    "request_key": key,
                    "retired": false,
                    "refused": reason,
                    "changed": changed,
                });
                if !evidence.is_empty() {
                    document["evidence"] = evidence.iter().map(Evidence::document).collect();
                }
                Ok(RetireOutcome {
                    retired: false,
                    owner_not_told: false,
                    document,
                })
            };
        let agent = record.agent_for(&self.config.agent_name);
        // A run that wrote the retirement and stopped before telling the owner is finished here.
        let retired_as = record
            .delivery_error
            .as_deref()
            .filter(|_| {
                record.phase == RequestPhase::DeliveryUncertain
                    && record
                        .settlement
                        .as_ref()
                        .is_some_and(|settlement| settlement.kind == SettlementKind::Abandoned)
            })
            .and_then(|error| {
                if error.starts_with(RETIRED_MAY_HAVE_BEEN_TYPED) {
                    Some(true)
                } else if error.starts_with(RETIRED_NOT_TYPED) {
                    Some(false)
                } else {
                    None
                }
            });
        if let Some(may_have) = retired_as {
            let told = self.tell_owner(&record, may_have, request)?;
            return Ok(RetireOutcome {
                retired: true,
                owner_not_told: self.config.outbound_enabled && told["told"] != true,
                document: json!({
                    "request_key": key,
                    "retired": true,
                    "already_retired": true,
                    "settlement": record.settlement,
                    "owner_told": told,
                }),
            });
        }
        if record.settlement.is_some() {
            return refuse(
                format!("request {key} is already settled; a settlement is final"),
                &[],
                &[],
            );
        }
        match record.phase {
            RequestPhase::Pending | RequestPhase::Submitting => {}
            RequestPhase::DeliveryUncertain => {
                return refuse(
                    format!(
                        "request {key} is delivery_uncertain: decide it with `agentctl chat settle`"
                    ),
                    &[],
                    &[],
                )
            }
            RequestPhase::Delivered => {
                return refuse(format!("request {key} was delivered"), &[], &[])
            }
        }
        // The owner's notice is checked as storing it would check it, before anything changes.
        if self.config.outbound_enabled {
            if record.reply_closed {
                return refuse(
                    format!(
                        "request {key}'s replies are closed, so the owner could not be told; \
                         nothing was changed"
                    ),
                    &[],
                    &[],
                );
            }
            for may_have in [false, true] {
                let notice = owner_notice(
                    may_have,
                    request.by,
                    request.reason,
                    request.now_millis,
                    &agent,
                );
                if let Err(error) = check_submitted_reply_text(&notice) {
                    return refuse(
                        format!(
                            "the owner could not be told ({error}); nothing was changed: reword \
                             --reason or --by"
                        ),
                        &[],
                        &[],
                    );
                }
            }
        }
        // The registry the bridge delivers into, read only.
        let home = crate::chat_stranded::registry_of_state(&self.root);
        if let Some(home) = &home {
            if !crate::chat_stranded::same_directory(home, request.registry) {
                return refuse(
                    format!(
                        "this bridge state lives under the registry {}, but {} was given: pass \
                         --registry {}",
                        home.display(),
                        request.registry.display(),
                        home.display()
                    ),
                    &[],
                    &[],
                );
            }
        }
        let registry = crate::chat_stranded::Registry::read(request.registry);
        if registry.missing_root {
            return refuse(
                format!(
                    "the registry {} does not exist: pass the registry the bridge delivers into",
                    request.registry.display()
                ),
                &[],
                &[],
            );
        }
        let now_seconds = request.now_millis as f64 / 1_000.0;
        let resolution = crate::chat_stranded::classify(
            &agent,
            record.target_token.as_deref(),
            &registry,
            now_seconds,
        );
        if let crate::chat_stranded::Resolution::JournalWait { detail, .. } = &resolution {
            return refuse(
                format!(
                    "{detail}: finish it first, then retire (a queue in the middle of a rename or \
                     revive is not touched)"
                ),
                &[],
                &[],
            );
        }
        let message_id = record.delivery_message_id.clone();
        // Read every queue before anything is written to one. With no
        // queue to read, a registry the state does not live under is
        // not known to be the one its bridge delivers into.
        let mut evidence = derive_queue_rows(
            &registry,
            &resolution,
            &agent,
            record.target_token.as_deref(),
            &message_id,
            now_seconds,
            home.is_none().then_some(request.registry),
        );
        let live: Vec<crate::chat_stranded::Generation> = evidence
            .iter()
            .filter(|row| row.kind == "live")
            .filter_map(|row| row.generation.clone())
            .collect();
        if let Some(found) = evidence
            .iter()
            .find(|found| found.verdict == Verdict::Typed)
        {
            return refuse(
                format!(
                    "its prompt was typed into {}; the bridge records it delivered when it starts; \
                     nothing was changed",
                    found.queue
                ),
                &evidence,
                &[],
            );
        }
        let summary = |evidence: &[Evidence]| {
            evidence
                .iter()
                .map(|found| format!("{}: {}", found.queue, found.state))
                .collect::<Vec<_>>()
                .join("; ")
        };
        if !request.force && evidence.iter().any(|found| found.verdict.needs_force()) {
            return refuse(
                format!(
                    "only a queue tombstone could keep its prompt from being typed, or a queue \
                     cannot be read ({}); nothing was changed. A tombstone holds only where every \
                     drainer is agentctl {OLDEST_TOMBSTONE_DRAINER} or newer. Run it again once \
                     the drain or revive has finished, or pass --force (the owner is then told it \
                     may have been delivered)",
                    summary(&evidence)
                ),
                &evidence,
                &[],
            );
        }
        // The registry may have changed while it was read: read it again before writing.
        if let crate::chat_stranded::Resolution::JournalWait { detail, .. } =
            crate::chat_stranded::classify(
                &agent,
                record.target_token.as_deref(),
                &crate::chat_stranded::Registry::read(request.registry),
                now_seconds,
            )
        {
            return refuse(
                format!("{detail}: finish it first, then retire; nothing was changed"),
                &evidence,
                &[],
            );
        }
        let tombstone_reason = format!(
            "retired by {} at {}: {}",
            request.by,
            crate::chat_trace::et_stamp(now_seconds),
            request.reason.lines().next().unwrap_or_default()
        );
        #[cfg(test)]
        hooks::run(&hooks::BEFORE_TOMBSTONES);
        let mut changed: Vec<Value> = Vec::new();
        for (index, generation) in live.iter().enumerate() {
            let Some(queue) = generation
                .queue
                .as_deref()
                .filter(|_| generation.queue_backed())
            else {
                continue;
            };
            if !still_registered(generation) {
                return self.race_refusal(
                    &key,
                    &agent,
                    format!(
                        "{} changed in the registry while the request was being retired",
                        generation.place()
                    ),
                    &evidence,
                    &changed,
                );
            }
            let (state, state_code, verdict) =
                tombstone_live(queue, &message_id, &tombstone_reason);
            if let Some(change) = queue_change(queue, &message_id, &state) {
                changed.push(json!({"queue": generation.place(), "change": change}));
            }
            evidence[index].state = state;
            evidence[index].state_code = state_code;
            evidence[index].verdict = verdict;
        }
        if let Some(found) = evidence
            .iter()
            .find(|found| found.verdict == Verdict::Typed)
        {
            return refuse(
                format!(
                    "its prompt was typed into {} while the request was being retired, so it is \
                     not retired: the bridge records it delivered when it starts, and the owner \
                     gets the agent's answer as for any delivered message. A rerun refuses the \
                     same way, and --force does not change that. The tombstones written to the \
                     other queues stay; they only keep a second copy from being typed",
                    found.queue
                ),
                &evidence,
                &changed,
            );
        }
        if !request.force && evidence.iter().any(|found| found.verdict.needs_force()) {
            return self.race_refusal(
                &key,
                &agent,
                format!(
                    "a queue could not be written while the request was being retired ({})",
                    summary(&evidence)
                ),
                &evidence,
                &changed,
            );
        }
        let may_have = evidence
            .iter()
            .any(|found| found.verdict != Verdict::NotTyped);
        let opening = if may_have {
            RETIRED_MAY_HAVE_BEEN_TYPED
        } else {
            RETIRED_NOT_TYPED
        };
        let summary = if evidence.is_empty() {
            "no queue of the recorded generation exists".to_owned()
        } else {
            summary(&evidence)
        };
        #[cfg(test)]
        hooks::run(&hooks::BEFORE_WRITE);
        // The write, under the state lock, only if the request still waits as it was read.
        let written = {
            let state_lock = self.state_lock_for_mutation()?;
            state_lock.lock_exclusive().map_err(ChatRuntimeError::Io)?;
            let _state_lock = agent_queue::fsio::HeldLock::new(state_lock);
            let mut current = self.read_request(&key)?;
            if current.phase != record.phase
                || current.settlement.is_some()
                || current.target_agent != record.target_agent
                || current.target_token != record.target_token
            {
                None
            } else {
                let previous = request_phase_name(&current.phase).to_owned();
                current.phase = RequestPhase::DeliveryUncertain;
                current.delivery_error = Some(bounded_detail(
                    &format!("{opening}{} while {previous} ({summary})", request.by),
                    2_000,
                ));
                current.uncertain_reported_at_millis = Some(request.now_millis);
                current.settlement = Some(RequestSettlement {
                    unknown: Default::default(),
                    kind: SettlementKind::Abandoned,
                    by: request.by.to_owned(),
                    at_millis: request.now_millis,
                    reason: Some(request.reason.to_owned()),
                });
                let mut checkpoint = self.read_checkpoint()?;
                self.write_request_accounted(&current, &mut checkpoint)?;
                self.persist_checkpoint(&mut checkpoint)?;
                Some((current, previous))
            }
        };
        // The state lock is released here: marking the request uncertain takes it again.
        let Some((current, previous)) = written else {
            return self.race_refusal(
                &key,
                &agent,
                format!("request {key} changed while it was being retired"),
                &evidence,
                &changed,
            );
        };
        #[cfg(test)]
        hooks::run(&hooks::AFTER_WRITE);
        let told = self.tell_owner(&current, may_have, request)?;
        let told_as = if may_have {
            "may have been delivered"
        } else {
            "not delivered"
        };
        Ok(RetireOutcome {
            retired: true,
            owner_not_told: self.config.outbound_enabled && told["told"] != true,
            document: json!({
                "request_key": key,
                "retired": true,
                "previous_phase": previous,
                "agent": agent,
                "token": record.target_token,
                "resolution": resolution.class(),
                "evidence": evidence.iter().map(Evidence::document).collect::<Vec<_>>(),
                "changed": changed,
                "told_as": told_as,
                "settlement": current.settlement,
                "owner_told": told,
            }),
        })
    }

    /// The refusal of a retirement stopped after its checks by a race (the registry or the
    /// request changing). When queues were already changed, the request is marked uncertain at
    /// once with the bridge's report to the owner stored, so the owner hears without waiting
    /// for the uncertain bound; when nothing was changed, nothing is.
    fn race_refusal(
        &self,
        key: &str,
        agent: &str,
        what: String,
        evidence: &[Evidence],
        changed: &[Value],
    ) -> Result<RetireOutcome> {
        let mut document = json!({
            "request_key": key,
            "retired": false,
            "changed": changed,
            "evidence": evidence.iter().map(Evidence::document).collect::<Vec<_>>(),
        });
        let refused = if changed.is_empty() {
            format!("{what}; nothing was changed: run it again")
        } else {
            let marked = self.mark_uncertain_now(key, &what, agent)?;
            let after = if marked["marked"] != true {
                format!(
                    "the request was not marked uncertain: {}",
                    marked["why"].as_str().unwrap_or_default()
                )
            } else if marked["owner_told"]["told"] == true || !self.config.outbound_enabled {
                "the request is now delivery_uncertain, and the bridge's report to the owner is \
                 stored, so the owner is told when the bridge starts; decide it later with \
                 `agentctl chat settle`"
                    .to_owned()
            } else {
                format!(
                    "the request is now delivery_uncertain, but the bridge's report could not be \
                     stored ({}), so the bridge reports it after the uncertain bound; decide it \
                     later with `agentctl chat settle`",
                    marked["owner_told"]["why"].as_str().unwrap_or_default()
                )
            };
            document["marked_uncertain"] = marked;
            format!("{what}; {}; {after}", written_stays())
        };
        document["refused"] = Value::String(refused);
        Ok(RetireOutcome {
            retired: false,
            owner_not_told: false,
            document,
        })
    }

    /// Mark `key` uncertain now, if it still waits unsettled, and store the bridge's report for
    /// the owner, as the bridge itself does past the uncertain bound: no delivery pass types it
    /// again, and the report goes out when the bridge starts. The report keeps the bridge's own
    /// opening, so a run stopped between storing and recording it is recognised later as the
    /// bridge's report, never as the agent's answer. Gives what happened.
    fn mark_uncertain_now(&self, key: &str, why: &str, agent: &str) -> Result<Value> {
        let detail = bounded_detail(
            &format!("a retirement stopped partway ({why}); the bridge does not type it again"),
            2_000,
        );
        {
            let state_lock = self.state_lock_for_mutation()?;
            state_lock.lock_exclusive().map_err(ChatRuntimeError::Io)?;
            let _state_lock = agent_queue::fsio::HeldLock::new(state_lock);
            let mut current = self.read_request(key)?;
            if current.settlement.is_some()
                || !matches!(
                    current.phase,
                    RequestPhase::Pending | RequestPhase::Submitting
                )
            {
                return Ok(json!({
                    "marked": false,
                    "why": format!(
                        "it is {}{} now, so it was left as it is",
                        request_phase_name(&current.phase),
                        if current.settlement.is_some() { " and settled" } else { "" }
                    ),
                }));
            }
            current.phase = RequestPhase::DeliveryUncertain;
            current.delivery_error = Some(detail.clone());
            let mut checkpoint = self.read_checkpoint()?;
            self.write_request_accounted(&current, &mut checkpoint)?;
            self.persist_checkpoint(&mut checkpoint)?;
        }
        let told = if self.config.outbound_enabled {
            let record = self.read_request(key)?;
            let body = format!(
                "{UNCERTAIN_REPORT_PREFIX} {agent}: a retirement of it was stopped partway. It \
                 may or may not have reached the agent, and the bridge will not type it again. \
                 Please send the request again if it still needs an answer."
            );
            let identifier = format!(
                "{}_{}",
                record.reply_nonce,
                record.next_reply_ordinal.max(1)
            );
            match self.submit_reply_with_origin(
                key,
                &identifier,
                &body,
                ReplyOrigin::BridgeUncertainReport,
            ) {
                Ok(ReplyStoreOutcome::Stored(stored)) => {
                    let _ = self.close_replies(key);
                    json!({"told": true, "ordinal": stored.ordinal})
                }
                Ok(ReplyStoreOutcome::TryAgain(why)) => json!({"told": false, "why": why}),
                Err(error) => json!({"told": false, "why": error.to_string()}),
            }
        } else {
            json!({"told": false, "why": "outbound chat is off for this bridge"})
        };
        // Recorded as reported only once the report is stored, or when there is no channel;
        // otherwise the bridge reports it itself after the uncertain bound.
        if told["told"] == true || !self.config.outbound_enabled {
            self.note_uncertain_reported(key, &detail)?;
        }
        Ok(json!({"marked": true, "owner_told": told}))
    }

    /// Tell the owner in the request's thread that it was retired, once: a retirement
    /// notice the request already holds is not stored again, while an agent reply that
    /// copies its opening is not that notice. Gives what happened.
    fn tell_owner(
        &self,
        record: &RequestRecord,
        may_have: bool,
        request: &RetireRequest<'_>,
    ) -> Result<Value> {
        if !self.config.outbound_enabled {
            return Ok(json!({"told": false, "why": "outbound chat is off for this bridge"}));
        }
        for ordinal in 1..=record.reply_count {
            if let Ok(reply) = self.read_reply(&record.key, ordinal) {
                if self.reply_bridge_origin(record, &reply) == Some(ReplyOrigin::BridgeRetire) {
                    return Ok(json!({"told": true, "ordinal": ordinal, "already_stored": true}));
                }
            }
        }
        if record.reply_closed {
            return Ok(json!({"told": false, "why": "the request's replies are closed"}));
        }
        let (by, reason) = match &record.settlement {
            Some(settlement) => (
                settlement.by.clone(),
                settlement.reason.clone().unwrap_or_default(),
            ),
            None => (request.by.to_owned(), request.reason.to_owned()),
        };
        let at = record
            .settlement
            .as_ref()
            .map_or(request.now_millis, |settlement| settlement.at_millis);
        let agent = record.agent_for(&self.config.agent_name);
        let body = owner_notice(may_have, &by, &reason, at, &agent);
        let identifier = format!(
            "{}_{}",
            record.reply_nonce,
            record.next_reply_ordinal.max(1)
        );
        // A reply that cannot be stored leaves the retirement in place; running the command
        // again stores it.
        match self.submit_reply_with_origin(
            &record.key,
            &identifier,
            &body,
            ReplyOrigin::BridgeRetire,
        ) {
            Err(error) => Ok(json!({"told": false, "why": error.to_string()})),
            Ok(ReplyStoreOutcome::Stored(stored)) => {
                let closed = self
                    .close_replies(&record.key)
                    .err()
                    .map(|error| error.to_string());
                Ok(json!({
                    "told": true,
                    "ordinal": stored.ordinal,
                    "already_stored": stored.already_stored,
                    "replies_closed_error": closed,
                }))
            }
            Ok(ReplyStoreOutcome::TryAgain(why)) => Ok(json!({"told": false, "why": why})),
        }
    }
}

/// Test hooks: code a test runs at a fixed point of a retirement on its own thread.
#[cfg(test)]
pub(super) mod hooks {
    use std::cell::RefCell;

    type Hook = Option<Box<dyn FnOnce()>>;

    thread_local! {
        /// Runs after every read, just before the first tombstone is written.
        pub(crate) static BEFORE_TOMBSTONES: RefCell<Hook> = const { RefCell::new(None) };
        /// Runs after every check, just before the state lock is taken for the write.
        pub(crate) static BEFORE_WRITE: RefCell<Hook> = const { RefCell::new(None) };
        /// Runs after the write, before the owner is told.
        pub(crate) static AFTER_WRITE: RefCell<Hook> = const { RefCell::new(None) };
    }

    pub(crate) fn run(hook: &'static std::thread::LocalKey<RefCell<Hook>>) {
        if let Some(code) = hook.with(|cell| cell.borrow_mut().take()) {
            code();
        }
    }
}
