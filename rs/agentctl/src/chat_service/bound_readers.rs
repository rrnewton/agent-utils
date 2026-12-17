//! Reply harvesting for bound threads (#3073 bound-thread-reply-reader).
//!
//! A thread bound to another agent used to be the one unforced case where a
//! prompt commanded `chat reply --file`, because the bridge read only its
//! own target. This module keeps one reader for each bound agent that has
//! open requests, and each reader uses the target's architecture: the same
//! transcript, headless event-log, session-history and screen sources, the
//! same scoped capture with its content dedup and prompt gate, the same
//! routing notices, and the same capture-miss watch with its delayed
//! recheck. The scope is each request's exact binding, so no agent's output can
//! answer another agent's request.
//!
//! Readers follow the registry by generation token. A rename moves the
//! reader to the current name, a revive through a former token starts a
//! fresh reader, and a stopped agent keeps its transcript or log while no
//! screen is read. Missing, unreadable, ambiguous and over-limit agents get
//! no guessed reader, and an incomplete registry proves no token or pane
//! claim unique, so it starts none at all; `bound-reply-sources.json` and
//! `chat status` say why. Two records claiming one pane lose that screen,
//! and two readers claiming one transcript lose that transcript, because
//! either guess could post one agent's words as another's. A prompt gives
//! marker lines only where the last sync proved a reader and a readable
//! source. Everywhere else it gives the explicit reply command, so the
//! marker prompt never ships ahead of the reader.
//!
//! Identity is checked where the work happens, not only at sync. The scope
//! carries the binding each request held then, capture judges it again
//! under the state lock, a transcript read is bracketed by the agent's
//! record, and the manager refuses the agent's name unless it still holds
//! the resolved token under its lifecycle lock. A replacement or a rebind
//! during a poll therefore captures and types nothing for the wrong agent.
//!
//! The work is bounded by count and by one deadline a reader. At most
//! [`MAX_BOUND_READERS`] readers exist; a sync discovers at most
//! [`DISCOVERY_SLICE`] new transcripts, a poll or a tick captures at most
//! [`POLL_SLICE`] readers, and a capture-miss step walks at most
//! [`WATCH_SLICE`], each in round-robin order that survives a restart.
//! [`READER_DEADLINE`] ends that reader's lifecycle and queue lock waits,
//! its screen and cloud history reads, its prompt gate, and the waits
//! before a feedback or request prompt is typed, so a sender holding one
//! bound agent's locks cannot stall the bridge. It is not a wall clock on
//! the whole pass: a prompt already typing finishes under the delivery's
//! timeouts, a cloud send and headless control calls keep their own, publishing
//! keeps the provider's, and the local registry, request and transcript
//! scans are bounded by their populations. `chat late-blocks` is the one
//! explicit all-reader read, and it reads no screen and types nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::agent::DrainOptions;
use crate::chat_runtime::{
    self, BoundReplyMode, BoundReplyRequest, BoundRequestIdentity, BridgeState,
    CoordinatorDeliveryResult, ReplyScope, SNAPSHOT_LINES,
};
use crate::chat_transcript::{
    CoordinatorTranscript, ReplySource, SharedReplySource, SharedTurnMarks,
    HEADLESS_NO_LOG_EVIDENCE,
};
use crate::subagents::{
    binding_registry_agent, binding_registry_snapshot, BindingRegistry, BindingRegistryAgent,
    ManagedAgents, ManagedApi, RegistryCompleteness,
};

use super::reply_source::{ReplySourceWatch, TranscriptView};
use super::{
    bounded_snapshot, deliver_feedback_scoped, log_late_deliveries, outbound, process_keys_until,
    report_receipt_errors, service_log, CancellableDelivery, ChatServiceError, CycleReport,
    PassControl, RouteCache, StopRuntime, StopState, TypingNotes,
};

/// Most bound readers one bridge keeps. Requests beyond it are named in
/// `bound-reply-sources.json`, never silently harvested by another reader.
pub(crate) const MAX_BOUND_READERS: usize = 64;
/// Most bound agents one poll or tick captures, in round-robin order.
const POLL_SLICE: usize = 8;
/// Most new transcripts one sync discovers, in round-robin order.
const DISCOVERY_SLICE: usize = 8;
/// Most bound readers one capture-miss step walks, in round-robin order.
const WATCH_SLICE: usize = 8;
/// How often bound readers poll, as the target's pane is read while it works.
const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// One bound reader's deadline for its agent operations: lock waits,
/// screen and history reads, queue reads, and the waits before typing.
/// Typing itself finishes under the delivery's timeouts.
const READER_DEADLINE: Duration = Duration::from_secs(10);
/// Reply IDs one recorded reader or problem names before it only counts.
const MAX_LISTED_IDS: usize = 32;
/// Capture misses one recorded reader names.
const MAX_LISTED_MISSES: usize = 32;

/// What kind of agent a reader follows, from its registry record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    Pane,
    Unknown,
    Headless,
    Cloud,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Pane => "pane",
            Self::Unknown => "unknown-harness",
            Self::Headless => "headless",
            Self::Cloud => "agentcloud",
        }
    }
}

fn kind_of(record: &BindingRegistryAgent) -> Kind {
    if record.adapter == crate::headless::ADAPTER {
        Kind::Headless
    } else if record.adapter == "agentcloud" {
        Kind::Cloud
    } else if crate::unknown_harness::is_unknown(&record.harness) {
        Kind::Unknown
    } else {
        Kind::Pane
    }
}

fn running(record: &BindingRegistryAgent) -> bool {
    matches!(record.lifecycle.as_str(), "running" | "starting")
}

/// Whether anything may be typed to this agent now. A stopped or paused
/// agent of any kind takes no notice, cloud included; its transcript or
/// history is still read and the owner is still warned.
fn reachable(record: &BindingRegistryAgent) -> bool {
    running(record) && !record.paused
}

/// The facts that decide whether a reader has a source it can read.
#[derive(Clone, Copy)]
struct SourceFacts {
    kind: Kind,
    running: bool,
    pane: bool,
    pane_conflict: bool,
    transcript_conflict: bool,
    has_transcript: bool,
    transcript_path: bool,
}

/// Whether some source stands that this reader may capture from. A
/// headless log that has not appeared counts, because the reader follows
/// it when it does; a stopped pane with no transcript, a conflicting
/// log, and a pane whose screen and transcript are both refused do not.
fn source_available(facts: SourceFacts) -> bool {
    match facts.kind {
        Kind::Cloud => true,
        Kind::Headless => facts.has_transcript && !facts.transcript_conflict,
        Kind::Pane | Kind::Unknown => {
            (facts.transcript_path && !facts.transcript_conflict)
                || (facts.running && facts.pane && !facts.pane_conflict)
        }
    }
}

/// `ids` in reader-ID order, starting after `cursor` and wrapping. The
/// cursor is a reader ID, never a raw token, so a tick and a restart can
/// take it from `bound-reply-sources.json` and still rotate.
fn rotated(mut ids: Vec<String>, cursor: Option<&str>) -> Vec<String> {
    ids.sort_by_key(|id| reader_id(id));
    let start = cursor
        .and_then(|cursor| ids.iter().position(|id| reader_id(id).as_str() > cursor))
        .unwrap_or(0);
    ids.rotate_left(start);
    ids
}

/// `delivery` with its lock and drain deadlines capped at `deadline`, so
/// a drain starts no further prompt once the reader's time is spent.
fn bounded_delivery(mut delivery: DrainOptions, deadline: Instant) -> DrainOptions {
    let left = deadline.saturating_duration_since(Instant::now());
    delivery.deadline = Some(delivery.deadline.map_or(left, |held| held.min(left)));
    delivery.lock_timeout = Some(delivery.lock_timeout.map_or(left, |held| held.min(left)));
    delivery
}

/// One group of requests no reader could be proved for.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Problem {
    stored_agent: String,
    problem: &'static str,
    detail: String,
    reply_ids: Vec<String>,
    requests: BTreeMap<String, BoundRequestIdentity>,
}

/// The requests resolved to one current registry record.
#[derive(Clone, Debug)]
struct Group {
    record: BindingRegistryAgent,
    stored_names: BTreeSet<String>,
    requests: BTreeMap<String, BoundRequestIdentity>,
    reply_ids: Vec<String>,
}

/// Resolve bound requests against one registry snapshot. A token decides
/// whenever the request has one: the current record holding it, or the one
/// record holding it as a former token. A name is used only for an older
/// request with no token, and then through the live rename alias. Nothing
/// is guessed from a familiar name after a replacement where a token
/// stands; a pre-token request has only its name, so a replacement under
/// that name is indistinguishable and the guide says so. An incomplete
/// registry resolves nothing: a token or pane an unreadable record also
/// claims would otherwise look unclaimed.
fn resolve(
    requests: Vec<BoundReplyRequest>,
    registry: &BindingRegistry,
    registry_path: &std::path::Path,
    now_millis: u64,
) -> (BTreeMap<String, Group>, Vec<Problem>) {
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    let mut problems: BTreeMap<(String, &'static str), Problem> = BTreeMap::new();
    let complete = registry.completeness == RegistryCompleteness::Ok;
    let mut problem = |request: &BoundReplyRequest, kind: &'static str, detail: String| {
        let entry = problems
            .entry((request.stored_agent.clone(), kind))
            .or_insert_with(|| Problem {
                stored_agent: request.stored_agent.clone(),
                problem: kind,
                detail,
                reply_ids: Vec::new(),
                requests: BTreeMap::new(),
            });
        entry
            .requests
            .insert(request.key.clone(), request.identity());
        if entry.reply_ids.len() < MAX_LISTED_IDS {
            entry.reply_ids.push(request.reply_id.clone());
        }
    };
    if !complete {
        for request in &requests {
            let unreadable = registry
                .names
                .iter()
                .any(|name| name == &request.stored_agent)
                && !registry
                    .agents
                    .iter()
                    .any(|agent| agent.name == request.stored_agent);
            if unreadable {
                problem(
                    request,
                    "unreadable",
                    "the agent is registered, but its record cannot be read".to_owned(),
                );
            } else {
                problem(
                    request,
                    "unknown",
                    "the registry did not read completely, so no generation token or \
                     pane claim can be proved unique and no bound reader is started"
                        .to_owned(),
                );
            }
        }
        return (groups, problems.into_values().collect());
    }
    for request in requests {
        let record = match &request.token {
            Some(token) if !token.is_empty() => {
                let matches: Vec<&BindingRegistryAgent> = registry
                    .agents
                    .iter()
                    .filter(|agent| {
                        agent.token == *token || agent.former_tokens.iter().any(|old| old == token)
                    })
                    .collect();
                match matches.as_slice() {
                    [only] => Some((*only).clone()),
                    [] => {
                        problem(
                            &request,
                            "missing",
                            "no registered agent holds this request's generation token; \
                             the agent was replaced or removed, so nothing is read for it"
                                .to_owned(),
                        );
                        None
                    }
                    many => {
                        problem(
                            &request,
                            "ambiguous",
                            format!(
                                "{} registered agents hold this request's generation token, \
                                 so no reader is guessed",
                                many.len()
                            ),
                        );
                        None
                    }
                }
            }
            _ => match registry.record(registry_path, &request.stored_agent, now_millis) {
                Some(record) => Some(record),
                None if registry
                    .names
                    .iter()
                    .any(|name| name == &request.stored_agent) =>
                {
                    problem(
                        &request,
                        "unreadable",
                        "the agent is registered, but its record cannot be read".to_owned(),
                    );
                    None
                }
                None => {
                    problem(
                        &request,
                        "missing",
                        "no agent is registered under this name and no live rename alias \
                         reaches one"
                            .to_owned(),
                    );
                    None
                }
            },
        };
        let Some(record) = record else { continue };
        let group = groups.entry(record.token.clone()).or_insert_with(|| Group {
            record,
            stored_names: BTreeSet::new(),
            requests: BTreeMap::new(),
            reply_ids: Vec::new(),
        });
        group.stored_names.insert(request.stored_agent.clone());
        group
            .requests
            .insert(request.key.clone(), request.identity());
        group.reply_ids.push(request.reply_id);
    }
    (groups, problems.into_values().collect::<Vec<_>>())
}

fn reader_id(id: &str) -> String {
    format!("{:x}", Sha256::digest(id.as_bytes()))[..16].to_owned()
}

/// Transcript blocks bracketed by the agent's exact record (#3073).
fn checked_blocks(
    registry: &std::path::Path,
    name: &str,
    token: &str,
    transcript: Option<&Arc<Mutex<CoordinatorTranscript>>>,
) -> Option<Vec<chat_runtime::TranscriptBlock>> {
    use chat_runtime::TranscriptReplies as _;
    let holds =
        || binding_registry_agent(registry, name).is_some_and(|record| record.token == token);
    if !holds() {
        return None;
    }
    let blocks = transcript.map_or_else(Vec::new, |reader| {
        reader
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .blocks()
    });
    holds().then_some(blocks)
}

/// One bound agent's reader and capture-miss watch.
struct BoundReader {
    /// Current generation token. Never published raw.
    id: String,
    record: BindingRegistryAgent,
    registry: PathBuf,
    stored_names: BTreeSet<String>,
    requests: BTreeMap<String, BoundRequestIdentity>,
    reply_ids: Vec<String>,
    scope: Arc<Mutex<ReplyScope>>,
    transcript: Option<Arc<Mutex<CoordinatorTranscript>>>,
    source: SharedReplySource,
    marks: SharedTurnMarks,
    watch: ReplySourceWatch,
    pane_conflict: bool,
    transcript_conflict: bool,
    screen_problem: Option<String>,
    /// Screen, transcript and keys at the last capture, so an unchanged
    /// reader costs no state scan. A scan still forces a capture, which is
    /// what gives a held screen table its later fallback.
    last_seen: Option<(
        String,
        Vec<chat_runtime::TranscriptBlock>,
        BTreeMap<String, BoundRequestIdentity>,
    )>,
}

impl BoundReader {
    fn reader_id(&self) -> String {
        reader_id(&self.id)
    }

    fn scope(&self) -> ReplyScope {
        ReplyScope::Bound {
            agent: self.record.name.clone(),
            id: self.id.clone(),
            requests: self.requests.clone(),
        }
    }

    fn source(&self) -> Option<ReplySource> {
        self.source
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// This reader's transcript blocks, or `None` where its record no
    /// longer holds the resolved token. The transcript reader reads by
    /// name and caches what it finds, so the record brackets every read:
    /// a replacement or a rename during one discards the whole reader,
    /// cache included, rather than capturing another agent's words.
    fn blocks(&self) -> Option<Vec<chat_runtime::TranscriptBlock>> {
        checked_blocks(
            &self.registry,
            &self.record.name,
            &self.id,
            self.transcript.as_ref(),
        )
    }

    /// The current name and every stored one, for the token guard.
    fn names(&self) -> Vec<String> {
        let mut names = vec![self.record.name.clone()];
        names.extend(self.stored_names.iter().cloned());
        names
    }

    fn facts(&self) -> SourceFacts {
        SourceFacts {
            kind: kind_of(&self.record),
            running: running(&self.record),
            pane: self
                .record
                .pane_id
                .as_ref()
                .is_some_and(|pane| !pane.is_empty()),
            pane_conflict: self.pane_conflict,
            transcript_conflict: self.transcript_conflict,
            has_transcript: self.transcript.is_some(),
            transcript_path: self.source().is_some_and(|source| source.path.is_some()),
        }
    }

    fn following(&self) -> bool {
        use chat_runtime::TranscriptReplies as _;
        self.transcript.as_ref().is_some_and(|reader| {
            reader
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .following()
        })
    }

    /// What this reader reads, or why its prompts command the explicit
    /// reply instead. A conflict never borrows the other source's words:
    /// a headless agent in log conflict has no screen to fall back to, and
    /// the reason says so.
    fn reason(&self) -> String {
        let agent = &self.record.name;
        let facts = self.facts();
        let stopped = if facts.running {
            String::new()
        } else if facts.kind == Kind::Cloud {
            format!(" ({agent} is {})", self.record.lifecycle)
        } else {
            format!(" ({agent} is {}; no screen is read)", self.record.lifecycle)
        };
        if !source_available(facts) {
            let mut causes = Vec::new();
            if facts.transcript_conflict {
                causes.push(match facts.kind {
                    Kind::Headless => "another reader claims the same event log",
                    _ => "another reader claims the same transcript",
                });
            } else if facts.kind != Kind::Headless && !facts.transcript_path {
                causes.push(if self.transcript.is_none() {
                    "the screen setting follows no transcript"
                } else if self.source().is_none() {
                    "its transcript has not been looked for yet"
                } else {
                    "no transcript was found"
                });
            }
            if facts.kind == Kind::Headless {
                causes.push("a headless agent has no screen");
            } else if facts.pane_conflict {
                causes.push("two registered agents claim its pane");
            } else if !facts.running {
                causes.push("no screen is read while it is not running");
            } else if !facts.pane {
                causes.push("its record names no pane");
            }
            return format!(
                "replies are commanded only: no source of bound agent {agent} can be \
                 read ({}), so nothing printed is captured for it now{stopped}",
                causes.join("; ")
            );
        }
        if facts.transcript_conflict {
            return format!(
                "replies are read from the screen of bound agent {agent} (another reader \
                 claims the same transcript, so that transcript is not trusted){stopped}"
            );
        }
        if facts.pane_conflict && facts.transcript_path {
            return format!(
                "replies are read from the transcript of bound agent {agent} (two \
                 registered agents claim its pane, so that screen is not read){stopped}"
            );
        }
        match facts.kind {
            Kind::Headless => {
                if self
                    .source()
                    .is_some_and(|source| source.evidence == HEADLESS_NO_LOG_EVIDENCE)
                    || self.source().is_none()
                {
                    format!(
                        "replies are read from the headless event log of bound agent {agent} \
                         when it appears{stopped}"
                    )
                } else {
                    format!(
                        "replies are read from the headless event log of bound agent {agent}{stopped}"
                    )
                }
            }
            Kind::Cloud => {
                format!("replies are read from the session history of bound agent {agent}{stopped}")
            }
            Kind::Unknown => format!(
                "replies are read from the screen of bound agent {agent} (unknown harness: \
                 no transcript is followed){stopped}"
            ),
            Kind::Pane if self.transcript.is_none() => {
                format!("replies are read from the screen of bound agent {agent}{stopped}")
            }
            Kind::Pane => {
                if facts.transcript_path {
                    format!("replies are read from the transcript of bound agent {agent}{stopped}")
                } else if self.source().is_none() {
                    format!(
                        "replies are read from the screen of bound agent {agent} (its \
                         transcript has not been looked for yet){stopped}"
                    )
                } else {
                    format!(
                        "replies are read from the screen of bound agent {agent} (no \
                         transcript found){stopped}"
                    )
                }
            }
        }
    }
}

/// Every bound reader of one owner-loop pass. A repoint ends the pass, so a
/// reader never carries a stale bridge target into the next one.
pub(crate) struct BoundReplyReaders {
    readers: BTreeMap<String, BoundReader>,
    problems: Vec<Problem>,
    screen_setting: bool,
    next_poll: Option<Instant>,
    poll_cursor: Option<String>,
    start_cursor: Option<String>,
    watch_cursor: Option<String>,
    seeds: BTreeMap<String, Vec<(String, String, u64)>>,
    written: Option<Value>,
    /// Pane claims at the last sync, pane to registered names.
    pane_claims: BTreeMap<String, BTreeSet<String>>,
    /// A read-only command neither logs nor rewrites the sources document.
    quiet: bool,
}

impl BoundReplyReaders {
    pub(crate) fn new(state: &BridgeState) -> Self {
        Self::with_setting(
            state,
            std::env::var("AGENTCTL_CHAT_REPLY_TEXT").ok().as_deref(),
        )
    }

    fn with_setting(state: &BridgeState, setting: Option<&str>) -> Self {
        let mut seeds: BTreeMap<String, Vec<(String, String, u64)>> = BTreeMap::new();
        let mut cursors = (None, None, None);
        if let Some(previous) = state.bound_reply_sources() {
            // Reader IDs only, so rotation survives a tick or a restart
            // without publishing a generation token.
            let cursor = |name: &str| previous["cursors"][name].as_str().map(str::to_owned);
            cursors = (cursor("poll"), cursor("start"), cursor("watch"));
            for reader in previous["readers"].as_array().into_iter().flatten() {
                let Some(id) = reader["reader_id"].as_str() else {
                    continue;
                };
                let entries = reader["capture_misses"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|entry| entry["kind"] == "late-continuation")
                    .filter_map(|entry| {
                        Some((
                            entry["key"].as_str()?.to_owned(),
                            entry["reply_id"].as_str()?.to_owned(),
                            entry["block_at_millis"].as_u64()?,
                        ))
                    })
                    .collect::<Vec<_>>();
                if !entries.is_empty() {
                    seeds.insert(id.to_owned(), entries);
                }
            }
        }
        Self {
            readers: BTreeMap::new(),
            problems: Vec::new(),
            screen_setting: setting == Some("screen"),
            next_poll: None,
            poll_cursor: cursors.0,
            start_cursor: cursors.1,
            watch_cursor: cursors.2,
            seeds,
            written: None,
            pane_claims: BTreeMap::new(),
            quiet: false,
        }
    }

    /// When the loop should wake for bound readers, if any may exist. A
    /// reader can appear with a new bound request, so this is due at once
    /// until the first sync proves there are none.
    pub(crate) fn next_due(&self) -> Option<Instant> {
        // No reader, no wake: a bridge with no bound request keeps its old
        // cadence, and its ordinary rounds notice a new bound request.
        if self.readers.is_empty()
            && !self
                .problems
                .iter()
                .any(|problem| problem.problem == "reader-starting")
        {
            None
        } else {
            self.next_poll
        }
    }

    fn make_reader(
        &self,
        state: &BridgeState,
        registry: PathBuf,
        id: String,
        group: Group,
    ) -> BoundReader {
        let scope = Arc::new(Mutex::new(ReplyScope::Bound {
            agent: group.record.name.clone(),
            id: id.clone(),
            requests: group.requests.clone(),
        }));
        let source = SharedReplySource::default();
        let marks = SharedTurnMarks::default();
        let headless = kind_of(&group.record) == Kind::Headless;
        let transcript = (!self.screen_setting || headless).then(|| {
            let records = state.clone();
            let expected_scope = Arc::clone(&scope);
            let agent = group.record.name.clone();
            let quiet = self.quiet;
            Arc::new(Mutex::new(
                CoordinatorTranscript::for_agent(
                    registry.clone(),
                    Some(agent.clone()),
                    Box::new(move |line: String| {
                        if quiet {
                            return;
                        }
                        service_log(format!(
                            "agentctl: bound reader for {agent}: {}",
                            line.strip_prefix("agentctl: ").unwrap_or(&line)
                        ));
                    }),
                    Box::new(move || {
                        let scope = expected_scope
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clone();
                        records
                            .reply_reminder_candidates_scoped(&scope)
                            .map(|found| {
                                found
                                    .candidates
                                    .into_iter()
                                    .map(|candidate| candidate.reply_id)
                                    .collect()
                            })
                            .unwrap_or_default()
                    }),
                    source.clone(),
                )
                .with_turn_marks(marks.clone()),
            ))
        });
        let seed = self.seeds.get(&reader_id(&id)).cloned().unwrap_or_default();
        BoundReader {
            id,
            record: group.record,
            registry,
            stored_names: group.stored_names,
            requests: group.requests,
            reply_ids: group.reply_ids,
            scope,
            transcript,
            source,
            marks,
            watch: ReplySourceWatch::seeded(seed),
            pane_conflict: false,
            transcript_conflict: false,
            screen_problem: None,
            last_seen: None,
        }
    }
}

impl BoundReplyReaders {
    /// Sync before a pass that may compose prompts, so each prompt
    /// follows a reader this process has just proved or refused.
    pub(crate) fn prepare_prompts(&mut self, state: &BridgeState, registry: &std::path::Path) {
        self.sync(state, registry, false);
    }

    /// Bring readers in line with the open bound requests and the registry.
    /// Existing readers keep their places under the limit, so a busy bridge
    /// does not churn transcript tails. A sync discovers at most
    /// [`DISCOVERY_SLICE`] new transcripts; the rest are recorded as
    /// starting and their prompts command the explicit reply until a later
    /// sync starts them. `all` is `chat late-blocks` alone.
    fn sync(&mut self, state: &BridgeState, registry: &std::path::Path, all: bool) {
        let requests = match state.bound_reply_requests() {
            Ok(requests) => requests,
            Err(error) => {
                // Unreadable state proves no request, so no reader runs
                // this pass and no older document stands in for it.
                self.readers.clear();
                self.problems = vec![Problem {
                    stored_agent: "(all bound agents)".to_owned(),
                    problem: "requests-unreadable",
                    detail: format!(
                        "the request records cannot be read, so no bound reader runs \
                         this pass: {error}"
                    ),
                    reply_ids: Vec::new(),
                    requests: BTreeMap::new(),
                }];
                state.set_bound_reply_modes(BTreeMap::new());
                self.record(state);
                if !self.quiet {
                    service_log(format_args!(
                        "agentctl: bound reply readers stopped this pass: the request \
                         records are unreadable: {error}"
                    ));
                }
                return;
            }
        };
        if requests.is_empty() {
            // Always, not only where this process held readers: a service
            // that restarts after the last bound request closed must
            // replace the stale document its predecessor left.
            self.readers.clear();
            self.problems.clear();
            state.set_bound_reply_modes(BTreeMap::new());
            self.record(state);
            return;
        }
        let snapshot = binding_registry_snapshot(registry);
        self.pane_claims = BTreeMap::new();
        for agent in &snapshot.agents {
            if let Some(pane) = agent.pane_id.as_ref().filter(|pane| !pane.is_empty()) {
                self.pane_claims
                    .entry(pane.clone())
                    .or_default()
                    .insert(agent.name.clone());
            }
        }
        let (mut groups, mut problems) =
            resolve(requests, &snapshot, registry, chat_runtime::unix_millis());
        // A rename or a kind change earns a fresh reader through the same
        // discovery slice, because retargeting would look for a transcript
        // outside that bound and nothing of the old source may stay.
        self.readers.retain(|id, reader| {
            groups.get(id).is_some_and(|group| {
                reader.record.name == group.record.name
                    && kind_of(&reader.record) == kind_of(&group.record)
            })
        });
        let mut fresh = rotated(
            groups
                .keys()
                .filter(|id| !self.readers.contains_key(*id))
                .cloned()
                .collect(),
            self.start_cursor.as_deref(),
        );
        let capacity = MAX_BOUND_READERS.saturating_sub(self.readers.len());
        let over_limit = fresh.split_off(capacity.min(fresh.len()));
        for id in over_limit {
            if let Some(group) = groups.remove(&id) {
                problems.push(Problem {
                    stored_agent: group.record.name.clone(),
                    problem: "reader-limit",
                    detail: format!(
                        "this bridge already keeps {MAX_BOUND_READERS} bound readers; these \
                         requests wait for a place to free and their prompts give the \
                         explicit reply command meanwhile"
                    ),
                    reply_ids: group.reply_ids.into_iter().take(MAX_LISTED_IDS).collect(),
                    requests: group.requests,
                });
            }
        }
        let starting = if all {
            fresh.len()
        } else {
            DISCOVERY_SLICE.min(fresh.len())
        };
        let deferred = fresh.split_off(starting);
        for id in deferred {
            if let Some(group) = groups.remove(&id) {
                problems.push(Problem {
                    stored_agent: group.record.name.clone(),
                    problem: "reader-starting",
                    detail: format!(
                        "one sync discovers at most {DISCOVERY_SLICE} new bound \
                         transcripts; a later sync starts this reader and its prompts \
                         give the explicit reply command meanwhile"
                    ),
                    reply_ids: group.reply_ids.into_iter().take(MAX_LISTED_IDS).collect(),
                    requests: group.requests,
                });
            }
        }
        if let Some(last) = fresh.last() {
            self.start_cursor = Some(reader_id(last));
        }
        for (id, group) in groups {
            match self.readers.get_mut(&id) {
                Some(reader) => {
                    reader.record = group.record;
                    reader.stored_names = group.stored_names;
                    reader.requests = group.requests;
                    reader.reply_ids = group.reply_ids;
                    *reader
                        .scope
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = reader.scope();
                }
                None => {
                    let name = group.record.name.clone();
                    let reply_ids = group.reply_ids.clone();
                    let requests = group.requests.clone();
                    let reader = self.make_reader(state, registry.to_path_buf(), id.clone(), group);
                    // Look once now, bracketed by the record, so the first
                    // prompt and the conflict check know this reader's source.
                    if reader.blocks().is_none() {
                        problems.push(Problem {
                            stored_agent: name,
                            problem: "unknown",
                            detail: "the agent changed while its transcript was being \
                                     discovered, so no reader was started for it"
                                .to_owned(),
                            reply_ids: reply_ids.into_iter().take(MAX_LISTED_IDS).collect(),
                            requests,
                        });
                        continue;
                    }
                    if !self.quiet {
                        service_log(format_args!(
                            "agentctl: bound reader for {} started: {}",
                            reader.record.name,
                            reader.reason()
                        ));
                    }
                    self.readers.insert(id, reader);
                }
            }
        }
        self.problems = problems;
        self.refresh_conflicts(state);
        self.publish_modes(state);
        self.record(state);
    }

    /// What each bound prompt may give, from the readers and problems
    /// standing now.
    fn publish_modes(&self, state: &BridgeState) {
        let mut modes = BTreeMap::new();
        for reader in self.readers.values() {
            let mode = BoundReplyMode {
                identity: BoundRequestIdentity {
                    stored_agent: String::new(),
                    token: None,
                },
                command_only: !source_available(reader.facts()),
                reason: reader.reason(),
            };
            for (key, identity) in &reader.requests {
                modes.insert(
                    key.clone(),
                    BoundReplyMode {
                        identity: identity.clone(),
                        ..mode.clone()
                    },
                );
            }
        }
        for problem in &self.problems {
            for (key, identity) in &problem.requests {
                modes.insert(
                    key.clone(),
                    BoundReplyMode {
                        identity: identity.clone(),
                        command_only: true,
                        reason: format!(
                            "replies are commanded only: bound agent {} has no reply \
                             reader ({}): {}",
                            problem.stored_agent, problem.problem, problem.detail
                        ),
                    },
                );
            }
        }
        state.set_bound_reply_modes(modes);
    }

    /// Refuse a pane or transcript two records claim. The target's
    /// transcript counts too, although its screen is already proved by the
    /// ordinary pane identity checks.
    fn refresh_conflicts(&mut self, state: &BridgeState) {
        let mut paths: BTreeMap<PathBuf, usize> = BTreeMap::new();
        if let Some(path) = state.reply_source().and_then(|source| source.path) {
            *paths.entry(path).or_default() += 1;
        }
        for reader in self.readers.values() {
            if let Some(path) = reader.source().and_then(|source| source.path) {
                *paths.entry(path).or_default() += 1;
            }
        }
        for reader in self.readers.values_mut() {
            // A cloud history and a headless log do not come from the
            // recorded pane, so a pane claim cannot refuse either.
            reader.pane_conflict =
                matches!(kind_of(&reader.record), Kind::Pane | Kind::Unknown)
                    && reader.record.pane_id.as_ref().is_some_and(|pane| {
                        self.pane_claims.get(pane).is_some_and(|n| n.len() > 1)
                    });
            reader.transcript_conflict = reader
                .source()
                .and_then(|source| source.path)
                .is_some_and(|path| paths.get(&path).is_some_and(|count| *count > 1));
        }
    }
}

impl BoundReplyReaders {
    /// Poll bound readers if due, or now when `force`. `prepare` syncs
    /// even where no capture is due, because the caller is about to
    /// compose prompts and a prompt must follow a proved reader. A poll
    /// and a tick capture the same slice; a tick's cursor rides in the
    /// sources document, so repeated ticks rotate instead of rereading
    /// the first readers. Captured replies are sent through the ordinary
    /// pass, so pacing, dedup and receipts keep one implementation. A
    /// failure for one agent is logged in its source and never stops the
    /// bridge or another reader.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn poll<A: ManagedApi + ?Sized>(
        &mut self,
        state: &BridgeState,
        manager: &ManagedAgents<'_, A>,
        delivery: DrainOptions,
        routes: &mut RouteCache,
        control: &mut PassControl<'_>,
        force: bool,
        prepare: bool,
    ) -> CycleReport {
        let now = Instant::now();
        let due = force || self.next_poll.is_none_or(|at| now >= at);
        if !due && !prepare {
            return CycleReport::default();
        }
        self.sync(state, manager.registry(), false);
        if !due {
            return CycleReport::default();
        }
        self.next_poll = Some(now + POLL_INTERVAL);
        if self.readers.is_empty() {
            return CycleReport::default();
        }
        let mut chosen = rotated(
            self.readers.keys().cloned().collect(),
            self.poll_cursor.as_deref(),
        );
        let more = chosen.len() > POLL_SLICE;
        chosen.truncate(POLL_SLICE);
        self.poll_cursor = chosen.last().map(|id| reader_id(id));
        let mut report =
            self.capture_chosen(state, manager, delivery, routes, control, chosen, force);
        report.more_work |= more;
        report
    }

    /// Capture the bound readers a headless wrapper woke this bridge for
    /// (`#3178 headless-push-events`), by current agent name and outside the
    /// round-robin slice. The caller runs the delivery scan first, so a
    /// block written by a fast turn is answerable by the time this reads
    /// it. A wake moves no ordinary poll time and no cursor: everyone the
    /// wake didn't name keeps the cadence they had, and a name with no
    /// proved reader — another bridge's bound agent, or one this bridge
    /// doesn't serve — captures nothing.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn poll_woken<A: ManagedApi + ?Sized>(
        &mut self,
        state: &BridgeState,
        manager: &ManagedAgents<'_, A>,
        delivery: DrainOptions,
        routes: &mut RouteCache,
        control: &mut PassControl<'_>,
        agents: &BTreeSet<String>,
    ) -> CycleReport {
        if agents.is_empty() {
            return CycleReport::default();
        }
        self.sync(state, manager.registry(), false);
        let chosen: Vec<String> = self
            .readers
            .values()
            .filter(|reader| agents.contains(&reader.record.name))
            .map(|reader| reader.id.clone())
            .collect();
        if chosen.is_empty() {
            return CycleReport::default();
        }
        // Forced, because delivery may have been recorded moments ago for
        // a log and a request set that haven't changed since the last look.
        self.capture_chosen(state, manager, delivery, routes, control, chosen, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn capture_chosen<A: ManagedApi + ?Sized>(
        &mut self,
        state: &BridgeState,
        manager: &ManagedAgents<'_, A>,
        delivery: DrainOptions,
        routes: &mut RouteCache,
        control: &mut PassControl<'_>,
        chosen: Vec<String>,
        force: bool,
    ) -> CycleReport {
        let mut report = CycleReport::default();
        for id in chosen {
            if control.stopped() {
                break;
            }
            match self.poll_one(
                &id,
                state,
                manager,
                delivery.clone(),
                routes,
                control,
                force,
            ) {
                Ok(found) => report.merge(found),
                Err(error) => {
                    let agent = self
                        .readers
                        .get(&id)
                        .map(|reader| reader.record.name.clone())
                        .unwrap_or_default();
                    service_log(format_args!(
                        "agentctl: bound reader for {agent} failed; a later poll tries again: \
                         {error}"
                    ));
                }
            }
        }
        self.refresh_conflicts(state);
        self.publish_modes(state);
        self.record(state);
        report
    }

    #[allow(clippy::too_many_arguments)]
    fn poll_one<A: ManagedApi + ?Sized>(
        &mut self,
        id: &str,
        state: &BridgeState,
        manager: &ManagedAgents<'_, A>,
        delivery: DrainOptions,
        routes: &mut RouteCache,
        control: &mut PassControl<'_>,
        force: bool,
    ) -> Result<CycleReport, ChatServiceError> {
        let Some(reader) = self.readers.get_mut(id) else {
            return Ok(CycleReport::default());
        };
        let kind = kind_of(&reader.record);
        let agent = reader.record.name.clone();
        // One deadline and one generation for everything this reader does
        // to its agent: the manager refuses a replacement under this name,
        // and the deadline ends its lock, screen, history and queue waits.
        let deadline = Instant::now() + READER_DEADLINE;
        let _expected = manager.expect_agent(&reader.names(), id);
        // Transcript first: its source decides the conflict check, and a
        // headless or stopped agent may have no screen at all.
        let Some(mut blocks) = reader.blocks() else {
            self.readers.remove(id);
            self.publish_modes(state);
            return Ok(CycleReport::default());
        };
        let paths: Vec<PathBuf> = self
            .readers
            .values()
            .filter(|other| other.id != id)
            .filter_map(|other| other.source().and_then(|source| source.path))
            .chain(state.reply_source().and_then(|source| source.path))
            .collect();
        let reader = self.readers.get_mut(id).expect("reader still held");
        reader.transcript_conflict = reader
            .source()
            .and_then(|source| source.path)
            .is_some_and(|path| paths.contains(&path));
        if reader.transcript_conflict {
            blocks.clear();
        }
        let following = !reader.transcript_conflict && reader.following();
        let screen = if reader.pane_conflict {
            reader.screen_problem =
                Some("two registered agents claim this pane, so its screen is not read".to_owned());
            String::new()
        } else if kind == Kind::Headless || (!running(&reader.record) && kind != Kind::Cloud) {
            reader.screen_problem = None;
            String::new()
        } else if state.forced_command_only().is_some() {
            // Capture is off; the transcript watch still warns about a
            // printed block, as it does for the target.
            String::new()
        } else {
            let runtime = StopRuntime::until(control.stop, deadline);
            match manager.peek_capture_with_runtime(&agent, SNAPSHOT_LINES, &runtime) {
                Ok(text) => {
                    if reader.screen_problem.take().is_some() {
                        service_log(format_args!(
                            "agentctl: bound reader for {agent}: its screen reads again"
                        ));
                    }
                    text
                }
                Err(error) if control.stopped() => return Err(error.into()),
                Err(error) => {
                    let problem = format!("its screen could not be read: {error}");
                    if reader.screen_problem.as_deref() != Some(problem.as_str()) {
                        service_log(format_args!(
                            "agentctl: bound reader for {agent}: {problem}; a later poll \
                             tries again"
                        ));
                        reader.screen_problem = Some(problem);
                    }
                    String::new()
                }
            }
        };
        let seen = (screen.clone(), blocks.clone(), reader.requests.clone());
        if !force && reader.last_seen.as_ref() == Some(&seen) {
            return Ok(CycleReport::default());
        }
        // Give the transcript the same moment to catch up with a closing
        // marker on screen that the target gets.
        if !screen.is_empty() && !reader.transcript_conflict {
            if let Some(transcript) = &reader.transcript {
                chat_runtime::settle_reader(
                    &mut *transcript
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                    &screen,
                );
                let Some(settled) = reader.blocks() else {
                    self.readers.remove(id);
                    self.publish_modes(state);
                    return Ok(CycleReport::default());
                };
                blocks = settled;
            }
        }
        let scope = reader.scope();
        let marks = reader.marks.clone();
        let gate = state.prompt_gate_scoped(
            &CancellableDelivery {
                manager,
                runtime: StopRuntime::until(control.stop, deadline),
            },
            None,
            &scope,
        )?;
        let (text, cut) = bounded_snapshot(&screen);
        let capture =
            state.capture_snapshot_scoped(text, &gate, &scope, blocks, following, Some(&marks))?;
        if let Some(reader) = self.readers.get_mut(id) {
            reader.last_seen = Some(seen);
        }
        let mut report = CycleReport {
            captured: capture.replies.clone(),
            ..CycleReport::default()
        };
        if cut {
            report.note(format!(
                "output of bound agent {agent} exceeded the snapshot size limit, so only its \
                 newest complete lines were read"
            ));
        }
        if capture.overflowed || capture.inline_overflowed {
            report.note(format!(
                "output of bound agent {agent} held more than {} reply blocks, so the oldest \
                 were not read",
                chat_runtime::MAX_VISIBLE_MARKERS
            ));
        }
        for refusal in &capture.refused {
            report.note(refusal);
        }
        log_late_deliveries(&capture.late_blocks);
        // Routing notices go to this agent, with its own open requests and
        // feedback record. A stopped or paused agent of any kind is not
        // typed to, and feedback carries the reader's deadline through
        // its queue reads and its typing guard's screen read.
        if self
            .readers
            .get(id)
            .is_some_and(|reader| reachable(&reader.record))
        {
            match chat_runtime::withdraw_answered_feedback_scoped(
                state,
                &CancellableDelivery {
                    manager,
                    runtime: StopRuntime::until(control.stop, deadline),
                },
                &scope,
            ) {
                Ok(true) => control.log(format!(
                    "agentctl: chat reply fence feedback withdrawn from the queue of bound \
                     agent {agent}: every block it reported has since been sent"
                )),
                Ok(false) => {}
                Err(error) => report.error("reply-fence-feedback", &agent, error),
            }
            if !capture.unknown_ids.is_empty() || !capture.covered_ids.is_empty() {
                let notes = TypingNotes::default();
                let result = deliver_feedback_scoped(
                    state,
                    manager,
                    &scope,
                    &capture.unknown_ids,
                    &capture.covered_ids,
                    bounded_delivery(delivery.clone(), deadline),
                    control.stop,
                    Some(deadline),
                    &notes,
                );
                report_receipt_errors(&notes, &mut report);
                match result {
                    Ok(CoordinatorDeliveryResult::Pending(_)) => report.more_work = true,
                    Ok(_) => {}
                    Err(error) => report.error("reply-fence-feedback", &agent, error),
                }
            }
        }
        if capture.replies.is_empty() {
            return Ok(report);
        }
        for (key, ordinals) in &capture.replies {
            for ordinal in ordinals {
                let from_transcript = capture
                    .transcript_replies
                    .iter()
                    .any(|(other, found)| other == key && found.contains(ordinal));
                control.log(format!(
                    "agentctl: chat reply {ordinal} of request {} captured from bound agent \
                     {agent} ({})",
                    key.get(..12).unwrap_or(key),
                    if kind == Kind::Headless {
                        "from its event log"
                    } else if kind == Kind::Cloud {
                        "from its session history"
                    } else if from_transcript {
                        "with its text from its transcript"
                    } else {
                        "from its screen"
                    }
                ));
            }
        }
        // A request rebound since capture is not this reader's to drive;
        // the ordinary pass publishes what capture stored for it.
        let keys: Vec<String> = capture
            .replies
            .iter()
            .map(|(key, _)| key.clone())
            .filter(|key| scope.contains_key(state, key))
            .collect();
        let sent = process_keys_until(
            state,
            manager,
            bounded_delivery(delivery, deadline),
            &keys,
            control,
            Some(deadline),
        )?;
        for key in &sent.processed_keys {
            routes.replace(key, state.next_reply_route(key)?);
        }
        report.merge(sent);
        Ok(report)
    }
}

fn turn_times(
    marks: &SharedTurnMarks,
    pick: fn(&crate::chat_transcript::TurnMarks) -> Vec<u64>,
) -> Vec<u64> {
    let marks = marks
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if marks.following {
        pick(&marks)
    } else {
        Vec::new()
    }
}

impl BoundReplyReaders {
    /// The capture-miss watch of at most [`WATCH_SLICE`] bound readers a
    /// step, in round-robin order at the target watch's cadence. A
    /// screen-setting pane reader has no transcript to miss captures in,
    /// exactly as a screen-setting target has none.
    pub(crate) fn watch_step<A: ManagedApi + ?Sized>(
        &mut self,
        state: &BridgeState,
        manager: &ManagedAgents<'_, A>,
        stop: &StopState,
        delivery: DrainOptions,
        control: &mut PassControl<'_>,
    ) {
        self.sync(state, manager.registry(), false);
        let mut ids = rotated(
            self.readers
                .values()
                .filter(|reader| reader.transcript.is_some() && !reader.transcript_conflict)
                .map(|reader| reader.id.clone())
                .collect(),
            self.watch_cursor.as_deref(),
        );
        ids.truncate(WATCH_SLICE);
        self.watch_cursor = ids.last().map(|id| reader_id(id));
        for id in ids {
            if stop.is_stopped() {
                break;
            }
            let Some(reader) = self.readers.get(&id) else {
                continue;
            };
            if reader.transcript.is_none() || reader.transcript_conflict {
                continue;
            }
            let Some(source) = reader.source() else {
                continue;
            };
            let transcript = reader.transcript.clone();
            let marks = reader.marks.clone();
            let scope = reader.scope();
            let registry = reader.registry.clone();
            let name = reader.record.name.clone();
            let tell = reachable(&reader.record);
            let deadline = Instant::now() + READER_DEADLINE;
            let _expected = manager.expect_agent(&reader.names(), &id);
            let lost = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let blocks = {
                let lost = Arc::clone(&lost);
                let id = id.clone();
                move || match checked_blocks(&registry, &name, &id, transcript.as_ref()) {
                    Some(blocks) => blocks,
                    None => {
                        lost.store(true, std::sync::atomic::Ordering::SeqCst);
                        Vec::new()
                    }
                }
            };
            let _ = blocks();
            if lost.load(std::sync::atomic::Ordering::SeqCst) {
                self.readers.remove(&id);
                continue;
            }
            let source = self
                .readers
                .get(&id)
                .and_then(|reader| reader.source())
                .unwrap_or(source);
            let times = |pick: fn(&crate::chat_transcript::TurnMarks) -> Vec<u64>| {
                let marks = marks.clone();
                let lost = Arc::clone(&lost);
                move || {
                    if lost.load(std::sync::atomic::Ordering::SeqCst) {
                        Vec::new()
                    } else {
                        turn_times(&marks, pick)
                    }
                }
            };
            let tools = times(|m| m.tools.iter().copied().collect());
            let ends = times(|m| m.ends.iter().copied().collect());
            let prompts = times(|m| m.prompts.iter().copied().collect());
            let view = TranscriptView {
                source,
                blocks: &blocks,
                tool_times: &tools,
                end_times: &ends,
                prompt_times: &prompts,
            };
            if let Some(reader) = self.readers.get_mut(&id) {
                reader.watch.step_scoped(
                    state,
                    manager,
                    stop,
                    bounded_delivery(delivery.clone(), deadline),
                    outbound(control.transport),
                    &scope,
                    &view,
                    Some(deadline),
                    tell,
                );
            }
            if lost.load(std::sync::atomic::Ordering::SeqCst) {
                self.readers.remove(&id);
            }
        }
        self.refresh_conflicts(state);
        self.publish_modes(state);
        self.record(state);
    }

    /// Late continuations in every bound transcript, for `chat late-blocks`.
    /// This syncs readers once and reads no screen, so the command stays a
    /// local read of records and transcripts.
    pub(crate) fn late_blocks(
        &mut self,
        state: &BridgeState,
        registry: &std::path::Path,
    ) -> Vec<(String, chat_runtime::LateContinuation)> {
        self.quiet = true;
        // The explicit all-reader read: local transcripts only, each
        // bracketed by its record, with no screen and nothing typed.
        self.sync(state, registry, true);
        let mut found = Vec::new();
        for reader in self.readers.values() {
            if reader.transcript_conflict {
                continue;
            }
            let Some(blocks) = reader.blocks() else {
                continue;
            };
            if let Ok(late) = state.late_continuation_blocks_scoped(&reader.scope(), &blocks) {
                found.extend(
                    late.into_iter()
                        .map(|block| (reader.record.name.clone(), block)),
                );
            }
        }
        found
    }

    fn record(&mut self, state: &BridgeState) {
        if self.quiet {
            return;
        }
        let readers: Vec<Value> = self
            .readers
            .values()
            .map(|reader| {
                // Degraded misses first, so the listed slice names the
                // misses health judges; late continuations count apart.
                let (mut misses, late): (Vec<_>, Vec<_>) = reader
                    .watch
                    .misses_value()
                    .into_iter()
                    .partition(|miss| miss["kind"] != "late-continuation");
                let degraded_miss_count = misses.len();
                let late_continuation_count = late.len();
                misses.extend(late);
                json!({
                    "reader_id": reader.reader_id(),
                    "agent": reader.record.name,
                    "stored_names": reader.stored_names,
                    "kind": kind_of(&reader.record).name(),
                    "lifecycle": reader.record.lifecycle,
                    "harness": reader.record.harness,
                    "request_count": reader.requests.len(),
                    "reply_ids": reader.reply_ids.iter().take(MAX_LISTED_IDS).collect::<Vec<_>>(),
                    "source": reader.source(),
                    "reason": reader.reason(),
                    "screen_problem": reader.screen_problem,
                    "pane_conflict": reader.pane_conflict,
                    "transcript_conflict": reader.transcript_conflict,
                    "source_available": source_available(reader.facts()),
                    "paused": reader.record.paused,
                    "capture_misses": misses.iter().take(MAX_LISTED_MISSES).collect::<Vec<_>>(),
                    "capture_miss_count": misses.len(),
                    "degraded_miss_count": degraded_miss_count,
                    "late_continuation_count": late_continuation_count,
                    "began_at_millis": reader.watch.began_at_millis(),
                })
            })
            .collect();
        let problems: Vec<Value> = self
            .problems
            .iter()
            .map(|problem| {
                json!({
                    "stored_agent": problem.stored_agent,
                    "problem": problem.problem,
                    "detail": problem.detail,
                    "request_count": problem.requests.len(),
                    "reply_ids": problem.reply_ids,
                })
            })
            .collect();
        let document = json!({
            "schema": "agentctl-chat-bound-reply-sources/v1",
            "agent": state.config().agent_name,
            "readers": readers,
            "problems": problems,
            "limits": {
                "readers": MAX_BOUND_READERS,
                "poll_slice": POLL_SLICE,
                "discovery_slice": DISCOVERY_SLICE,
                "watch_slice": WATCH_SLICE,
                "poll_seconds": POLL_INTERVAL.as_secs(),
                "reader_deadline_seconds": READER_DEADLINE.as_secs(),
            },
            "cursors": {
                "poll": self.poll_cursor,
                "start": self.start_cursor,
                "watch": self.watch_cursor,
            },
        });
        if self.written.as_ref() == Some(&document) {
            return;
        }
        let mut written = document.clone();
        written["written_at_millis"] = json!(chat_runtime::unix_millis());
        state.note_bound_reply_sources(&written);
        self.written = Some(document);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(name: &str, token: &str) -> BindingRegistryAgent {
        BindingRegistryAgent {
            name: name.to_owned(),
            token: token.to_owned(),
            former_tokens: Vec::new(),
            lifecycle: "running".to_owned(),
            adapter: "herdr-pane".to_owned(),
            harness: "claude".to_owned(),
            paused: false,
            pane_id: Some(format!("pane-{name}")),
        }
    }

    fn request(stored: &str, token: Option<&str>, id: &str) -> BoundReplyRequest {
        BoundReplyRequest {
            key: format!("{id:0>64}"),
            stored_agent: stored.to_owned(),
            token: token.map(str::to_owned),
            reply_id: id.to_owned(),
        }
    }

    fn registry(agents: Vec<BindingRegistryAgent>, complete: bool) -> BindingRegistry {
        BindingRegistry {
            completeness: if complete {
                RegistryCompleteness::Ok
            } else {
                RegistryCompleteness::Partial
            },
            names: agents.iter().map(|agent| agent.name.clone()).collect(),
            agents,
            alias_target: None,
        }
    }

    #[test]
    fn a_token_follows_a_rename_and_a_revive_but_never_a_replacement() {
        // #3073: the request stored `old` and token t1. The same token
        // under `new` is a rename; t1 as a former token is a revive; a
        // familiar name with another token is a replacement, not a reader.
        let path = std::path::Path::new("/registry");
        let (groups, problems) = resolve(
            vec![request("old", Some("t1"), "001")],
            &registry(vec![agent("new", "t1")], true),
            path,
            0,
        );
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(groups["t1"].record.name, "new");
        assert!(groups["t1"].stored_names.contains("old"));

        let mut revived = agent("new", "t2");
        revived.former_tokens = vec!["t1".to_owned()];
        let (groups, _) = resolve(
            vec![request("old", Some("t1"), "001")],
            &registry(vec![revived], true),
            path,
            0,
        );
        assert!(groups.contains_key("t2"), "{groups:?}");

        let (groups, problems) = resolve(
            vec![request("old", Some("t1"), "001")],
            &registry(vec![agent("old", "t9")], true),
            path,
            0,
        );
        assert!(groups.is_empty());
        assert_eq!(problems[0].problem, "missing");
    }

    #[test]
    fn missing_unknown_unreadable_and_ambiguous_agents_get_no_guessed_reader() {
        let path = std::path::Path::new("/registry");
        // A partial registry cannot prove a token missing.
        let (_, problems) = resolve(
            vec![request("gone", Some("t1"), "001")],
            &registry(Vec::new(), false),
            path,
            0,
        );
        assert_eq!(problems[0].problem, "unknown");
        // A registered name whose record did not read is unreadable.
        let mut partial = registry(Vec::new(), false);
        partial.names = vec!["broken".to_owned()];
        let (_, problems) = resolve(vec![request("broken", None, "001")], &partial, path, 0);
        assert_eq!(problems[0].problem, "unreadable");
        // A readable record in a partial registry gets no reader either:
        // an unreadable record may claim its token or its pane.
        let mut partial = registry(vec![agent("a", "t1")], false);
        partial.names.push("broken".to_owned());
        let (groups, problems) = resolve(vec![request("a", Some("t1"), "001")], &partial, path, 0);
        assert!(groups.is_empty(), "{groups:?}");
        assert_eq!(problems[0].problem, "unknown");
        assert_eq!(problems[0].requests.len(), 1);
        // Two records holding one token are ambiguous.
        let (groups, problems) = resolve(
            vec![request("a", Some("t1"), "001")],
            &registry(vec![agent("a", "t1"), agent("b", "t1")], true),
            path,
            0,
        );
        assert!(groups.is_empty());
        assert_eq!(problems[0].problem, "ambiguous");
        // Stopped and unknown-harness agents still resolve: their reader
        // decides what it can honestly read.
        let mut stopped = agent("a", "t1");
        stopped.lifecycle = "stopped".to_owned();
        let mut unknown = agent("b", "t2");
        unknown.harness = "unknown".to_owned();
        let (groups, problems) = resolve(
            vec![
                request("a", Some("t1"), "001"),
                request("b", Some("t2"), "002"),
            ],
            &registry(vec![stopped, unknown], true),
            path,
            0,
        );
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(groups.len(), 2);
        assert_eq!(kind_of(&groups["t2"].record), Kind::Unknown);
    }

    #[test]
    fn kinds_follow_the_record_not_the_bridge_target() {
        let mut record = agent("a", "t1");
        assert_eq!(kind_of(&record), Kind::Pane);
        record.adapter = crate::headless::ADAPTER.to_owned();
        assert_eq!(kind_of(&record), Kind::Headless);
        record.adapter = "agentcloud".to_owned();
        assert_eq!(kind_of(&record), Kind::Cloud);
    }

    #[test]
    fn only_a_readable_source_earns_marker_lines() {
        let facts = |kind| SourceFacts {
            kind,
            running: true,
            pane: true,
            pane_conflict: false,
            transcript_conflict: false,
            has_transcript: true,
            transcript_path: false,
        };
        // A headless log that has not appeared is followed when it does,
        // but a conflicting log has no screen to fall back to.
        assert!(source_available(facts(Kind::Headless)));
        assert!(!source_available(SourceFacts {
            transcript_conflict: true,
            ..facts(Kind::Headless)
        }));
        // A stopped pane needs its transcript; the screen setting and a
        // missing transcript both leave it nothing.
        assert!(!source_available(SourceFacts {
            running: false,
            ..facts(Kind::Pane)
        }));
        assert!(source_available(SourceFacts {
            running: false,
            transcript_path: true,
            ..facts(Kind::Pane)
        }));
        // Either conflict alone keeps the other source, and both refuse.
        assert!(source_available(SourceFacts {
            transcript_conflict: true,
            transcript_path: true,
            ..facts(Kind::Pane)
        }));
        assert!(source_available(SourceFacts {
            pane_conflict: true,
            transcript_path: true,
            ..facts(Kind::Pane)
        }));
        assert!(!source_available(SourceFacts {
            pane_conflict: true,
            transcript_conflict: true,
            transcript_path: true,
            ..facts(Kind::Pane)
        }));
        assert!(!source_available(SourceFacts {
            pane: false,
            ..facts(Kind::Unknown)
        }));
        // Cloud history does not come from the recorded pane.
        assert!(source_available(SourceFacts {
            running: false,
            pane: false,
            pane_conflict: true,
            ..facts(Kind::Cloud)
        }));
        // Nothing is typed to a stopped or paused agent, cloud included.
        let mut record = agent("a", "t1");
        assert!(reachable(&record));
        record.paused = true;
        assert!(!reachable(&record));
        record.paused = false;
        record.lifecycle = "stopped".to_owned();
        record.adapter = "agentcloud".to_owned();
        assert!(!reachable(&record));
    }

    #[test]
    fn rotation_wraps_after_the_persisted_reader_id() {
        let ids: Vec<String> = (0..20).map(|n| format!("t{n}")).collect();
        let first = rotated(ids.clone(), None);
        let cursor = reader_id(&first[7]);
        let next = rotated(ids, Some(&cursor));
        assert_eq!(&next[..8], &first[8..16]);
        assert_eq!(&next[12..], &first[..8]);
        assert!(!cursor.contains('t'), "a cursor names no raw token");
    }

    #[test]
    fn a_reader_deadline_caps_lock_and_drain_waits() {
        let delivery = DrainOptions {
            deadline: Some(Duration::from_secs(30)),
            lock_timeout: Some(Duration::from_secs(5)),
            ..DrainOptions::default()
        };
        let bounded = bounded_delivery(delivery, Instant::now() + Duration::from_secs(2));
        assert!(bounded
            .deadline
            .is_some_and(|at| at <= Duration::from_secs(2)));
        assert!(bounded
            .lock_timeout
            .is_some_and(|at| at <= Duration::from_secs(2)));
        let spent = bounded_delivery(DrainOptions::default(), Instant::now());
        assert_eq!(spent.deadline, Some(Duration::ZERO));
    }
}
