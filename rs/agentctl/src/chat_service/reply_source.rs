//! Where the bridge's reply text comes from, and replies it never captured (#783
//! chat-reply-capture-miss).
//!
//! On 2026-11-02 a coordinator printed a well-formed reply block in a message of its own, and the
//! bridge captured nothing: its record named no conversation, so the transcript reader had no
//! file to read, the screen capture missed the block, and the request stayed delivered with no
//! reply and no word to anyone. The transcript reader now discovers such a coordinator's
//! transcript (see `crate::chat_transcript`). At each scan, [`ReplySourceWatch::step`] then:
//!
//! 1. binds into the coordinator's record a conversation that the reader found through a live
//!    process for a record that names none, never waiting for the record's locks (a sender can
//!    hold them for minutes): a busy record is bound at a later scan;
//! 2. finds capture misses ([`find_misses`]): requests delivered and not answered whose reply
//!    block the coordinator's transcript has held for [`CAPTURE_MISS_GRACE`] or longer, and
//!    never-printed misses ([`find_never_printed`]): delivered requests the transcript shows
//!    tool calls for after delivery, with no reply block ever printed for them (#2205). Each is
//!    logged and posted to the owner as an `[agentctl chat bridge] WARNING:` notice once, and the coordinator is
//!    told once, as a reply reminder is typed (only while it is ready, never behind another
//!    prompt), with the `chat reply` command that sends the reply; a notice it was not given is
//!    tried again at most every [`NOTICE_RETRY`] while the miss lasts. A reply block that a
//!    capture refused because its table could be read only from the screen, which draws it
//!    mangled (see `chat_runtime::SCREEN_FALLBACK_AFTER`), is told the same way;
//! 3. records where the text comes from, and the misses, in `reply-source.json` for
//!    `chat health`;
//! 4. tells the coordinator, once, of the replies a restart held back as stale (#781
//!    chat-no-stale-replies-on-restart; see `chat_runtime::HeldReply`), with the `chat held`
//!    commands that send or drop each.
//!
//! The watch speaks only for a request this bridge admitted and still retains (#3093
//! foreign-marker-miss). Every kind above starts from such a request: a candidate, a
//! printed block attributed to one, or a screen block captured for one. Two bridges can read
//! one agent's transcript, so a marker whose ID names no retained request is the other
//! bridge's reply, a retired one, or a guessed number. It earns no log line here, no owner
//! warning, no coordinator notice and no `reply-source.json` entry, so it cannot degrade
//! this bridge's health either. Quiet is not acceptance: `chat reply` still refuses an ID
//! no retained request was given, and the screen still reports an unavailable number in
//! this bridge's range to the coordinator.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::agent::DrainOptions;
use crate::chat_runtime::{
    self, AuthorOrigin, BridgeState, HeldReply, PendingReminder, PostContext, ReminderCandidate,
    ReminderOutcome, ReplyScope, RootMessageTransport, TranscriptBlock,
};
use crate::chat_transcript::ReplySource;
use crate::subagents::{ManagedAgents, ManagedApi};

use super::{
    post_owner_notices, service_log, CancellableDelivery, StopRuntime, StopState, TypingNotes,
    TypingWatch,
};

/// How long a reply block may wait in the coordinator's transcript, uncaptured, before it is a
/// capture miss. A capture takes a block seconds after it is written.
pub(crate) const CAPTURE_MISS_GRACE: Duration = Duration::from_secs(2 * 60);
/// The shortest time between two attempts to tell the coordinator of one miss.
const NOTICE_RETRY: Duration = Duration::from_secs(60);
/// The prefix of a capture-miss notice's ID in the coordinator's queue.
const NOTICE_MESSAGE_PREFIX: &str = "chat-capture-miss-";
/// The prefix of a held-replies notice's ID in the coordinator's queue.
const HELD_NOTICE_PREFIX: &str = "chat-held-replies-";
/// Most held replies a notice names, with their commands.
const MAX_HELD_LISTED: usize = 10;
/// Most untimed blocks remembered as first seen before the memory starts over.
const MAX_UNTIMED_SEEN: usize = 4_096;

/// A notice to the coordinator that is typed as a reply reminder is, until it is given.
#[derive(Debug)]
struct Notice {
    message_id: String,
    prompt: String,
    tried_at_millis: Option<u64>,
}

/// A request this bridge admitted and still retains, whose reply block the
/// coordinator's transcript holds while the bridge holds no reply to it. There is no
/// miss without such a request (#3093 foreign-marker-miss), so `key` is never empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Miss {
    pub(crate) key: String,
    /// The assigned reply ID of the request: the ID posting and resending use, never a
    /// continuation number another request may own (#2205).
    pub(crate) reply_id: String,
    /// The ID its marker lines carry, as printed; equal to `reply_id` except for a
    /// continuation block attributed to a request with a different assigned ID.
    pub(crate) block_id: String,
    /// Hex digest of the block's body under its request's key (empty when there
    /// is no block, as for a never-printed or screen-table miss): two blocks
    /// under one ID at one time are told apart by it (#2205).
    pub(crate) body_digest: String,
    /// Warn only, never post: a late continuation of an answered thread
    /// (#2205, liaison 1539).
    pub(crate) warn_only: bool,
    /// When the transcript recorded the block, in Unix milliseconds.
    pub(crate) block_at_millis: u64,
}

/// The capture misses among `candidates`, the requests delivered and not answered, at
/// `now_millis`: each whose reply ID heads a block in `blocks` that the transcript recorded after
/// the request was delivered and at least `grace` ago. A block with no time is never judged.
pub(crate) fn find_misses(
    candidates: &[ReminderCandidate],
    blocks: &[TranscriptBlock],
    now_millis: u64,
    grace: Duration,
) -> Vec<Miss> {
    let grace = u64::try_from(grace.as_millis()).unwrap_or(u64::MAX);
    candidates
        .iter()
        .filter_map(|candidate| {
            let first = blocks
                .iter()
                .filter(|block| block.identifier == candidate.reply_id)
                .filter(|block| {
                    block
                        .at_millis
                        .is_some_and(|at| at >= candidate.delivered_at_millis)
                })
                .min_by_key(|block| block.at_millis)?;
            let block_at_millis = first.at_millis?;
            (now_millis.saturating_sub(block_at_millis) >= grace).then(|| Miss {
                key: candidate.key.clone(),
                reply_id: candidate.reply_id.clone(),
                block_id: candidate.reply_id.clone(),
                body_digest: chat_runtime::transcript_digest_hex(&candidate.key, &first.body),
                warn_only: false,
                block_at_millis,
            })
        })
        .collect()
}

/// The `told` map's key for `miss`: one entry per printed block (request, assigned
/// ID, printed ID and block time), never one per request (#2205): a second block for
/// a request already told about is told, and posted, on its own.
fn told_key(miss: &Miss) -> String {
    format!(
        "{}|{}|{}|{}|{}",
        miss.key, miss.reply_id, miss.block_id, miss.block_at_millis, miss.body_digest
    )
}

/// Store a capture miss's transcript block as its request's reply, with a warning line, so the
/// service posts it (#2420 C4). Returns whether it was stored; logged either way. Under
/// forced command-only replies (chat-fallback-dedup) it stores nothing: capture is off
/// entirely, so a block printed anyway is warned about and the coordinator is directed
/// to the `chat reply` command instead of the block being posted from the transcript.
fn post_missed_block(
    state: &BridgeState,
    miss: &Miss,
    blocks: &[TranscriptBlock],
    now: u64,
) -> bool {
    if state.forced_command_only().is_some() {
        return false;
    }
    // The block is found by the ID it was printed under; it is posted under the
    // request's assigned ID (`miss.reply_id`), which `submit_reply_authored` recognizes.
    let Some(block) = blocks.iter().find(|block| {
        block.identifier == miss.block_id
            && block.at_millis == Some(miss.block_at_millis)
            && chat_runtime::transcript_digest_hex(&miss.key, &block.body) == miss.body_digest
    }) else {
        return false;
    };
    let minutes = now.saturating_sub(miss.block_at_millis) / 60_000;
    let body = format!(
        "[agentctl chat bridge] WARNING: missed when printed, posted from the transcript {minutes} min \
         later\n{}",
        block.body
    );
    // #3060: the agent whose transcript this scan read, stored with
    // the words, with no generation; the warning line the body
    // starts with is why this is not a plain captured reply.
    let context = PostContext::agent(
        AuthorOrigin::CaptureMissReply,
        &state.config().agent_name,
        None,
    );
    match state.submit_reply_authored(&miss.key, &miss.reply_id, &body, &context) {
        Ok(chat_runtime::ReplyStoreOutcome::Stored(_)) => {
            service_log(format_args!(
                "agentctl: CAPTURE MISS POSTED: the agent's transcript held a reply block for \
                 reply ID {} (request {}) since {} that no capture stored; it is posted from the \
                 transcript with a warning line",
                miss.reply_id,
                miss.key.get(..12).unwrap_or(&miss.key),
                chat_runtime::utc_timestamp(miss.block_at_millis)
            ));
            true
        }
        Ok(other) => {
            service_log(format_args!(
                "agentctl: CAPTURE MISS: the transcript block for reply ID {} could not be posted \
                 from the transcript ({other:?}); the owner and the agent are told",
                miss.reply_id
            ));
            false
        }
        Err(error) => {
            service_log(format_args!(
                "agentctl: CAPTURE MISS: the transcript block for reply ID {} could not be posted \
                 from the transcript ({error}); the owner and the agent are told",
                miss.reply_id
            ));
            false
        }
    }
}

/// Why a reply did not go out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    /// The transcript holds its block, and no capture stored it.
    Uncaptured,
    /// Its block was read only from the screen, and refused because its table would be sent
    /// mangled (see `chat_runtime::SCREEN_FALLBACK_AFTER`).
    ScreenTable,
    /// No block was ever printed for it, though the transcript shows the turn moved on
    /// with tool calls after its delivery (#2205, second cause).
    NeverPrinted,
}

/// The never-printed misses among `candidates` at `now_millis` (#2205): delivered and
/// unanswered requests whose reply ID heads no transcript block recorded since
/// delivery, whose turn has ENDED (a turn end at or after delivery; a prompt is
/// never a boundary, because a queued prompt is typed into a running turn) with
/// tool calls at or after delivery in it, whose turn end is at least `grace` old,
/// and whose turn end is not before `began_at_millis` (a watch never alarms on
/// turns that ended before it began, so a restart floods nobody). The grace is a
/// reply latency measured from the turn's end, not a capture lag from delivery: a
/// request still being investigated in a running turn, however long, is never
/// one. A request with a block is `find_misses`' concern; with no turn end
/// recorded the coordinator may simply not have reached the request.
#[allow(clippy::too_many_arguments)]
pub(crate) fn find_never_printed(
    candidates: &[ReminderCandidate],
    blocks: &[TranscriptBlock],
    tool_times: &[u64],
    end_times: &[u64],
    prompt_times: &[u64],
    now_millis: u64,
    grace: Duration,
    began_at_millis: u64,
) -> Vec<Miss> {
    let grace = u64::try_from(grace.as_millis()).unwrap_or(u64::MAX);
    candidates
        .iter()
        .filter_map(|candidate| {
            let delivered = candidate.delivered_at_millis;
            if !tool_times.iter().any(|at| *at >= delivered) {
                return None;
            }
            if blocks.iter().any(|block| {
                block.identifier == candidate.reply_id
                    && block.at_millis.is_some_and(|at| at >= delivered)
            }) {
                return None;
            }
            // The FIRST turn end at or after delivery is the boundary, and it
            // must itself not predate this watch: picking the first end after a
            // restart instead would flood every old unanswered request at the
            // first turn end after it. The end must also come after the first
            // tool call after delivery, so a request typed while the previous
            // turn was ending is judged by its own turn, not that turn's end.
            let first_tool = tool_times
                .iter()
                .copied()
                .filter(|at| *at >= delivered)
                .min()?;
            // The end must also follow the request's own prompt, when one is
            // recorded: a request delivered while its input still queued behind
            // a running turn is judged by its own turn, not that turn's end.
            let own_prompt = prompt_times
                .iter()
                .copied()
                .filter(|at| *at >= delivered)
                .min();
            let boundary = end_times
                .iter()
                .copied()
                .filter(|at| *at >= delivered && *at > first_tool)
                .filter(|at| own_prompt.is_none_or(|prompt| *at > prompt))
                .min()
                .filter(|at| *at >= began_at_millis)?;
            (now_millis.saturating_sub(boundary) >= grace).then(|| Miss {
                key: candidate.key.clone(),
                reply_id: candidate.reply_id.clone(),
                block_id: candidate.reply_id.clone(),
                body_digest: String::new(),
                warn_only: false,
                block_at_millis: delivered,
            })
        })
        .collect()
}

/// What one miss has been told.
#[derive(Debug)]
struct Told {
    miss: Miss,
    kind: Kind,
    /// The coordinator has been given its notice, or may have been.
    coordinator: bool,
    /// When the coordinator was last tried, in Unix milliseconds.
    tried_at_millis: Option<u64>,
    attempts: u32,
}

/// One agent's transcript as a watch reads it (#3073). `blocks` polls the
/// reader each time, so the delayed recheck before a never-printed warning
/// sees a reply printed during this step, exactly as the target's does.
pub(crate) struct TranscriptView<'a> {
    pub(crate) source: ReplySource,
    pub(crate) blocks: &'a dyn Fn() -> Vec<TranscriptBlock>,
    pub(crate) tool_times: &'a dyn Fn() -> Vec<u64>,
    pub(crate) end_times: &'a dyn Fn() -> Vec<u64>,
    pub(crate) prompt_times: &'a dyn Fn() -> Vec<u64>,
}

/// The capture-miss watch and conversation binding of one `chat run`: see the module
/// documentation.
#[derive(Debug)]
pub(crate) struct ReplySourceWatch {
    /// How long an uncaptured block waits before it is a miss: [`CAPTURE_MISS_GRACE`].
    grace: Duration,
    /// The misses known, by request key.
    told: BTreeMap<String, Told>,
    /// Untimed transcript blocks, by request key and body digest: when this
    /// watch first saw each, in Unix milliseconds (#3055).
    untimed_seen: BTreeMap<(String, String), u64>,
    /// The last failure to bind, logged once until it changes.
    bind_problem: Option<String>,
    /// The record last written, written again only when it changes.
    written: Option<Value>,
    /// The held replies the coordinator has been told of, by handle.
    held_told: BTreeSet<String>,
    /// The held-replies notice not given yet.
    held_notice: Option<Notice>,
    /// The reply runaways the owner has been told of, by thread and mark time (#2420 D1).
    runaways_told: BTreeSet<String>,
    /// When this watch first stepped, on the BRIDGE HOST's clock: a block or turn
    /// end already past the grace at that moment is not judged, so a first deploy
    /// never posts or alarms on old sequential-ID blocks still in the reader's
    /// window (#2205; pre-watch captures are #781's stale hold, not this watch's).
    /// Transcript times can come from another clock (an agentcloud session's
    /// history), so a skewed transcript only shifts these warnings; capture
    /// itself never consults `began`.
    began_at_millis: Option<u64>,
    /// The previous process's late-continuation entries, read when this watch
    /// was CREATED (before any `record` call of its own could overwrite them):
    /// a warn-only block matching one was already warned about, so a restart
    /// never warns again (#2205). The seed comes from the record, not from a
    /// delivered warning: posting that warning is best effort, so a block the
    /// owner never actually saw may stay unwarned - acceptable, since the
    /// alternative is warning on every restart. Unmatched entries stay in the
    /// record (see `record`) until their block leaves the transcript window.
    pending_seed: Vec<(String, String, u64)>,
}

impl Default for ReplySourceWatch {
    fn default() -> Self {
        Self {
            grace: CAPTURE_MISS_GRACE,
            told: BTreeMap::new(),
            untimed_seen: BTreeMap::new(),
            bind_problem: None,
            written: None,
            held_told: BTreeSet::new(),
            held_notice: None,
            runaways_told: BTreeSet::new(),
            began_at_millis: None,
            pending_seed: Vec::new(),
        }
    }
}

impl ReplySourceWatch {
    /// A watch that first reads the previous process's reply-source record, so
    /// its warn-once set survives the restart (#2205): creation is the only
    /// moment that record is guaranteed unread-overwritten.
    pub(super) fn new(state: &BridgeState) -> Self {
        let pending_seed = state
            .reply_source_record()
            .map(|previous| {
                previous["capture_misses"]
                    .as_array()
                    .map(|entries| {
                        entries
                            .iter()
                            .filter(|entry| entry["kind"] == "late-continuation")
                            .filter_map(|entry| {
                                Some((
                                    entry["key"].as_str()?.to_owned(),
                                    entry["reply_id"].as_str()?.to_owned(),
                                    entry["block_at_millis"].as_u64()?,
                                ))
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        Self {
            pending_seed,
            ..Self::default()
        }
    }

    /// A bound reader's watch, seeded with the previous process's
    /// late-continuation entries for that reader (#3073, #2205).
    pub(crate) fn seeded(pending_seed: Vec<(String, String, u64)>) -> Self {
        Self {
            pending_seed,
            ..Self::default()
        }
    }

    /// This watch, judging a block a miss once it is `grace` old.
    #[cfg(test)]
    pub(super) fn with_grace(grace: Duration) -> Self {
        Self {
            grace,
            ..Self::default()
        }
    }

    /// This watch as if it began at `began_at_millis` (tests: no stale window).
    #[cfg(test)]
    pub(super) fn with_grace_and_began(grace: Duration, began_at_millis: u64) -> Self {
        Self {
            grace,
            began_at_millis: Some(began_at_millis),
            ..Self::default()
        }
    }

    /// This watch with `grace` and `began`, seeded from `state`'s record (tests).
    #[cfg(test)]
    pub(super) fn seeded_with(grace: Duration, began_at_millis: u64, state: &BridgeState) -> Self {
        let mut watch = Self::new(state);
        watch.grace = grace;
        watch.began_at_millis = Some(began_at_millis);
        watch
    }

    /// One step, as the module documentation describes. Every problem is logged and the next
    /// step tries again; nothing here ends the loop.
    pub(super) fn step<A: ManagedApi + ?Sized>(
        &mut self,
        state: &BridgeState,
        manager: &ManagedAgents<'_, A>,
        stop: &StopState,
        delivery: DrainOptions,
        transport: Option<&mut dyn RootMessageTransport>,
    ) {
        let Some(source) = state.reply_source() else {
            // No transcript reader, or screen text by request.
            return;
        };
        let view = TranscriptView {
            source,
            blocks: &|| state.transcript_blocks(),
            tool_times: &|| state.transcript_tool_times(),
            end_times: &|| state.transcript_end_times(),
            prompt_times: &|| state.transcript_prompt_times(),
        };
        self.step_scoped(
            state,
            manager,
            stop,
            delivery,
            transport,
            &ReplyScope::Target,
            &view,
            None,
            true,
        );
    }

    /// One step for one agent's scope and transcript (#3073). The target's
    /// step also writes `reply-source.json`; a bound reader's manager writes
    /// every bound source together, from [`Self::misses_value`]. A bound
    /// step carries that reader's deadline on its agent notices, and
    /// `tell_agent` is false for a stopped or paused agent: the owner is
    /// still warned and a missed block still posts, but nothing is typed
    /// to an agent that cannot take it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn step_scoped<A: ManagedApi + ?Sized>(
        &mut self,
        state: &BridgeState,
        manager: &ManagedAgents<'_, A>,
        stop: &StopState,
        delivery: DrainOptions,
        transport: Option<&mut dyn RootMessageTransport>,
        scope: &ReplyScope,
        view: &TranscriptView<'_>,
        deadline: Option<Instant>,
        tell_agent: bool,
    ) {
        let source = &view.source;
        let now = chat_runtime::unix_millis();
        let began = *self.began_at_millis.get_or_insert(now);
        if source.evidence == crate::chat_transcript::HEADLESS_NO_LOG_EVIDENCE
            || source.evidence == crate::chat_transcript::RESTING_EVIDENCE
        {
            // No transcript is followed (a headless agent whose event log has not appeared, or
            // no target agent): there is nothing to miss captures in.
            if matches!(scope, ReplyScope::Target) {
                self.record(state, source, now);
            }
            return;
        }
        let agent = scope.agent(state).to_owned();
        if let Some(session) = &source.unbound_session {
            self.bind(manager, &agent, session);
        }
        let candidates = match state.reply_reminder_candidates_scoped(scope) {
            Ok(candidates) => candidates.candidates,
            Err(error) => {
                service_log(format_args!(
                    "agentctl: capture-miss check skipped: the request records are unreadable: \
                     {error}"
                ));
                return;
            }
        };
        let mut misses = find_misses(&candidates, &(view.blocks)(), now, self.grace);
        // Printed but never stored, for answered requests too (#2205): `find_misses`
        // only sees unanswered candidates, so a request whose first reply landed hid
        // every later block from this watch. Every entry names a retained request in
        // this scope, so another bridge's block in the same transcript, and a block
        // for another agent's request, never reaches here (#3093, #3073).
        match state.printed_unsent_blocks_scoped(now, self.grace, scope, &(view.blocks)()) {
            Ok(unsent) => {
                for entry in unsent {
                    // A block already past the grace when this watch began is never
                    // judged here: a first deploy must not post or alarm on old
                    // blocks in the reader's window (#2205).
                    // A late continuation capture skipped (#2205, liaison 1532)
                    // is exempt: the watch, not capture, judges it, and it warns
                    // or posts - never silently.
                    let continuation = entry.block_id != entry.reply_id;
                    let grace_millis = u64::try_from(self.grace.as_millis()).unwrap_or(u64::MAX);
                    if !continuation && entry.block_at_millis.saturating_add(grace_millis) < began {
                        continue;
                    }
                    // Warn-only is only for HISTORICAL continuations (printed
                    // before this watch began) of answered threads; a recent one
                    // is posted as any other miss (#2205, liaison 1539).
                    let miss = Miss {
                        warn_only: entry.answered
                            && entry.block_id != entry.reply_id
                            && entry.block_at_millis.saturating_add(
                                u64::try_from(self.grace.as_millis()).unwrap_or(u64::MAX),
                            ) < began,
                        key: entry.key,
                        reply_id: entry.reply_id,
                        block_id: entry.block_id,
                        body_digest: entry.body_digest,
                        block_at_millis: entry.block_at_millis,
                    };
                    if !misses.iter().any(|held| told_key(held) == told_key(&miss)) {
                        misses.push(miss);
                    }
                }
            }
            Err(error) => service_log(format_args!(
                "agentctl: printed-but-unsent check skipped: {error}"
            )),
        }
        // Asked, worked on, never printed (#2205, second cause): no block exists to post
        // from the transcript, so the owner and the coordinator are only told, and nothing
        // is held, dropped or delayed (warn-and-deliver).
        let mut never_printed = find_never_printed(
            &candidates,
            &(view.blocks)(),
            &(view.tool_times)(),
            &(view.end_times)(),
            &(view.prompt_times)(),
            now,
            self.grace,
            began,
        );
        // Pending seed entries expire with their request: once it is no longer
        // retained (retired or gone), its entry leaves the record and health.
        if !self.pending_seed.is_empty() {
            if let Ok(keys) = state.request_keys() {
                self.pending_seed.retain(|(key, _, _)| keys.contains(key));
            }
        }
        // Apply the creation-time seed: a warn-only block the previous process
        // already warned about is told here, so it is never warned again.
        if !self.pending_seed.is_empty() {
            for miss in misses.iter().filter(|miss| miss.warn_only) {
                if self.pending_seed.iter().any(|(key, reply_id, at)| {
                    key == &miss.key && reply_id == &miss.reply_id && at == &miss.block_at_millis
                }) {
                    self.told.insert(
                        told_key(miss),
                        Told {
                            miss: miss.clone(),
                            kind: Kind::Uncaptured,
                            coordinator: true,
                            tried_at_millis: None,
                            attempts: 0,
                        },
                    );
                }
            }
        }
        // A miss answered since, by `chat reply` or a later capture, is no longer one; nor is a
        // refused screen table whose request has been answered.
        self.told.retain(|key, told| match told.kind {
            Kind::Uncaptured => misses.iter().any(|miss| told_key(miss) == *key),
            Kind::NeverPrinted => never_printed.iter().any(|miss| told_key(miss) == *key),
            // Told once; the posted reply answers its request, so the entry is kept
            // while its block is recent, never dropped and told again (#2420 C3);
            // past a week it expires, so old entries cannot hold health degraded
            // forever (#2205).
            Kind::ScreenTable => now.saturating_sub(told.miss.block_at_millis) < 7 * 24 * 3_600_000,
        });
        let mut owner = Vec::new();
        for refusal in state.take_screen_refusals_scoped(scope) {
            // A screen table is posted with its warning (#2420 C3), so its request is answered
            // by then: the notice goes out whether or not the request is still a candidate.
            // Told per block (#2205), so a later block for the same request is told too.
            let refusal_miss = Miss {
                key: refusal.key.clone(),
                reply_id: refusal.identifier.clone(),
                block_id: refusal.identifier.clone(),
                body_digest: String::new(),
                warn_only: false,
                block_at_millis: refusal.first_seen_millis,
            };
            if self.told.contains_key(&told_key(&refusal_miss)) {
                continue;
            }
            service_log(format_args!(
                "agentctl: SCREEN TABLE POSTED WITH A WARNING: a reply block for reply ID {} \
                 (request {}) holds a table that was read only from the screen, and the \
                 transcript of {agent} has held no such block since {}; it was posted with a \
                 warning line (#2420)",
                refusal.identifier,
                refusal.key.get(..12).unwrap_or(&refusal.key),
                chat_runtime::utc_timestamp(refusal.first_seen_millis)
            ));
            owner.push(format!(
                "[agentctl chat bridge] WARNING: {agent} wrote a reply with a table to your message (reply \
                 ID {}), but the bridge could read it only from the screen, where tables can be \
                 drawn mangled. It was posted with a warning line; {agent} has been asked to send \
                 it again if it reads wrong.",
                refusal.identifier
            ));
            self.told.insert(
                told_key(&refusal_miss),
                Told {
                    miss: refusal_miss,
                    kind: Kind::ScreenTable,
                    coordinator: false,
                    tried_at_millis: None,
                    attempts: 0,
                },
            );
        }
        // Historical continuations of answered threads (#2205, liaison 1539):
        // never posted, and told once per THREAD with their count, not per block.
        {
            let mut per_thread: BTreeMap<&str, (usize, &Miss)> = BTreeMap::new();
            for miss in misses.iter().filter(|miss| miss.warn_only) {
                if self.told.contains_key(&told_key(miss)) {
                    continue;
                }
                let entry = per_thread.entry(miss.key.as_str()).or_insert((0, miss));
                entry.0 += 1;
            }
            for (key, (count, miss)) in per_thread {
                service_log(format_args!(
                    "agentctl: LATE CONTINUATIONS NOT POSTED: {count} late continuation block(s) \
                     for request {} (reply ID {}) were not posted, because its thread already \
                     holds a reply; `agentctl chat late-blocks` lists them (#2205)",
                    key.get(..12).unwrap_or(key),
                    miss.reply_id
                ));
                owner.push(format!(
                    "[agentctl chat bridge] WARNING: {agent} wrote {count} late continuation(s) to your \
                     message (reply ID {}) before the bridge restarted; they were not posted, \
                     because that thread already holds a reply. They are listed by \
                     `agentctl chat late-blocks`.",
                    miss.reply_id
                ));
            }
        }
        let blocks = (view.blocks)();
        for miss in &misses {
            if self.told.contains_key(&told_key(miss)) {
                continue;
            }
            if miss.warn_only {
                // Counted and warned once per thread above; recorded per block
                // (health counts them) and never prompted to the coordinator.
                self.told.insert(
                    told_key(miss),
                    Told {
                        miss: miss.clone(),
                        kind: Kind::Uncaptured,
                        coordinator: true,
                        tried_at_millis: None,
                        attempts: 0,
                    },
                );
                continue;
            }
            // The block is the coordinator's own reply to a request this bridge
            // retains: it is posted from the transcript with a warning line, never
            // left unsent until the coordinator resends it (#2420 C4, owner
            // decision: warning at most, never hold). Only when it cannot be stored
            // are the owner and the coordinator told, as before. Under forced
            // command-only replies (chat-fallback-dedup) `post_missed_block` stores
            // nothing, so every miss is only told: the coordinator is directed to the
            // `chat reply` command and the printed block is never posted.
            if !scope.contains_key(state, &miss.key) {
                // Rebound during this step: this transcript no longer
                // answers that request, and no warning names it here.
                continue;
            }
            if post_missed_block(state, miss, &blocks, now) {
                continue;
            }
            let forced = state.forced_command_only();
            service_log(format_args!(
                "agentctl: CAPTURE MISS: the transcript of {agent} has held a reply block \
                 for reply ID {} (request {}) since {}, but the bridge captured no reply to it",
                miss.reply_id,
                miss.key.get(..12).unwrap_or(&miss.key),
                chat_runtime::utc_timestamp(miss.block_at_millis)
            ));
            owner.push(if forced.is_some() {
                format!(
                    "[agentctl chat bridge] WARNING: {agent} printed a reply to your message (reply ID \
                     {}) {} min ago, but command-only replies are forced, so printed blocks \
                     are not captured and it was not posted. {agent} has been asked to send \
                     it with the chat reply command.",
                    miss.reply_id,
                    now.saturating_sub(miss.block_at_millis) / 60_000
                )
            } else {
                format!(
                    "[agentctl chat bridge] WARNING: {agent} wrote a reply to your message (reply ID {}) {} min \
                     ago, but the bridge did not capture it, so it was not posted. {agent} has been \
                     asked to send it again.",
                    miss.reply_id,
                    now.saturating_sub(miss.block_at_millis) / 60_000
                )
            });
            self.told.insert(
                told_key(miss),
                Told {
                    miss: miss.clone(),
                    kind: Kind::Uncaptured,
                    coordinator: false,
                    tried_at_millis: None,
                    attempts: 0,
                },
            );
        }
        // The scans and posts above can take long enough for the coordinator to
        // print the reply while they run, with capture still behind this step
        // (#3055, reply 126). Recheck a fresh transcript poll before any warning
        // is built, and again before a coordinator notice is typed.
        self.drop_settled_never_printed(state, scope, view, &mut never_printed);
        for miss in &never_printed {
            if self.told.contains_key(&told_key(miss)) {
                continue;
            }
            service_log(format_args!(
                "agentctl: CAPTURE MISS (never printed): the request with reply ID {} (request \
                 {}) was delivered at {}, the transcript of {agent} shows tool calls after \
                 that and no reply block for it, and the bridge holds no reply to it",
                miss.reply_id,
                miss.key.get(..12).unwrap_or(&miss.key),
                chat_runtime::utc_timestamp(miss.block_at_millis)
            ));
            owner.push(format!(
                "[agentctl chat bridge] WARNING: {agent} was asked a question (reply ID {}) {} min \
                 ago and its transcript shows it worked on without printing a reply, so \
                 nothing was posted. {agent} has been asked to send it.",
                miss.reply_id,
                now.saturating_sub(miss.block_at_millis) / 60_000
            ));
            self.told.insert(
                told_key(miss),
                Told {
                    miss: miss.clone(),
                    kind: Kind::NeverPrinted,
                    coordinator: false,
                    tried_at_millis: None,
                    attempts: 0,
                },
            );
        }
        // A reply runaway is paced, never stopped (#2420 D1); the owner is told once per runaway.
        // An identical-send hold (chat-fallback-dedup) is duplicate suppression, told once
        // per (thread, body) trip, distinctly from pacing.
        {
            let breaker = state.reply_breaker_report();
            let own_threads = state.scope_threads(scope);
            for hold in breaker["identical_holds"].as_array().into_iter().flatten() {
                let thread = hold["thread_id"].as_str().unwrap_or("?");
                if !own_threads.contains(thread) {
                    continue;
                }
                let handle = format!(
                    "identical:{thread}:{}@{}",
                    hold["body_hash"].as_str().unwrap_or("?"),
                    hold["at_millis"]
                );
                if self.runaways_told.insert(handle) {
                    service_log(format_args!(
                        "agentctl: REPLY DUPLICATE HELD told: thread {thread} sent {} identical \
                         replies in {} minutes; further identical replies are held until the \
                         oldest leaves the window, different replies are not held",
                        breaker["identical_threshold"],
                        breaker["identical_window_seconds"]
                            .as_u64()
                            .map_or(10, |seconds| seconds / 60)
                    ));
                    owner.push(format!(
                        "[agentctl chat bridge] WARNING: {agent} sent the same reply repeatedly in one \
                         thread, so further copies of that one reply are held back for up to \
                         {} minutes; different replies still go out. Ask {agent} to look at \
                         it if this is not expected.",
                        breaker["identical_window_seconds"]
                            .as_u64()
                            .map_or(10, |seconds| seconds / 60)
                    ));
                }
            }
            for runaway in breaker["runaways"].as_array().into_iter().flatten() {
                let thread = runaway["thread_id"].as_str().unwrap_or("?");
                if !own_threads.contains(thread) {
                    continue;
                }
                let handle = format!("{thread}@{}", runaway["at_millis"]);
                if self.runaways_told.insert(handle) {
                    service_log(format_args!(
                        "agentctl: REPLY RUNAWAY told: thread {thread} sent more than 60 replies in \
                         10 minutes; its replies are paced, never stopped"
                    ));
                    owner.push(format!(
                        "[agentctl chat bridge] WARNING: {agent}'s replies in one thread look like a loop: \
                         more than 60 in 10 minutes. They keep going, paced at 8 a minute, and \
                         nothing is stopped; ask {agent} to look at it if this is not expected."
                    ));
                }
            }
        }
        // #3060: every warning above is one reply-warning family:
        // capture miss, late continuations, never printed, screen
        // table, identical-send hold, and runaway.
        post_owner_notices(
            owner,
            state,
            transport,
            "capture-miss warning",
            chat_runtime::BridgeLevel::Warning,
            AuthorOrigin::ReplyWarning,
        );
        if tell_agent {
            self.tell_coordinator(
                state,
                manager,
                stop,
                delivery.clone(),
                now,
                scope,
                view,
                deadline,
            );
            self.announce_held(state, manager, stop, delivery, now, scope, deadline);
        }
        if matches!(scope, ReplyScope::Target) {
            self.record(state, source, now);
        }
    }

    /// Tell the coordinator, once, of the replies held back as stale that it has not been told
    /// of, naming the `chat held` command that sends or drops each.
    #[allow(clippy::too_many_arguments)]
    fn announce_held<A: ManagedApi + ?Sized>(
        &mut self,
        state: &BridgeState,
        manager: &ManagedAgents<'_, A>,
        stop: &StopState,
        delivery: DrainOptions,
        now: u64,
        scope: &ReplyScope,
        deadline: Option<Instant>,
    ) {
        let held = match state.held_replies() {
            Ok(held) => held
                .into_iter()
                .filter(|entry| scope.contains_key(state, &entry.key))
                .collect::<Vec<_>>(),
            Err(error) => {
                service_log(format_args!(
                    "agentctl: the held replies cannot be read; a later scan tries again: {error}"
                ));
                return;
            }
        };
        self.held_told
            .retain(|handle| held.iter().any(|entry| entry.handle() == *handle));
        let fresh: Vec<&HeldReply> = held
            .iter()
            .filter(|entry| !self.held_told.contains(&entry.handle()))
            .collect();
        if !fresh.is_empty() {
            for entry in &fresh {
                service_log(format_args!(
                    "agentctl: HELD STALE REPLY: reply {} of request {}, captured {}, is held: {}",
                    entry.ordinal,
                    entry.key.get(..12).unwrap_or(&entry.key),
                    chat_runtime::utc_timestamp(entry.captured_at_millis),
                    entry.reason.describe()
                ));
            }
            self.held_told
                .extend(fresh.iter().map(|entry| entry.handle()));
            self.held_notice = Some(Notice {
                message_id: format!("{HELD_NOTICE_PREFIX}{now}"),
                prompt: held_notice(state, &held, now),
                tried_at_millis: None,
            });
        }
        if !held
            .iter()
            .all(|entry| scope.contains_key(state, &entry.key))
        {
            // A rebind during this step moved a held reply elsewhere; the
            // next scan composes what this agent still owns.
            self.held_notice = None;
            return;
        }
        let retry = u64::try_from(NOTICE_RETRY.as_millis()).unwrap_or(u64::MAX);
        let Some(notice) = self.held_notice.as_mut() else {
            return;
        };
        if stop.is_stopped()
            || deadline.is_some_and(|at| Instant::now() >= at)
            || notice
                .tried_at_millis
                .is_some_and(|at| now.saturating_sub(at) < retry)
        {
            return;
        }
        notice.tried_at_millis = Some(now);
        let notes = TypingNotes::default();
        let outcome = chat_runtime::deliver_reminder_scoped(
            state,
            &TypingWatch {
                delivery: &CancellableDelivery {
                    manager,
                    runtime: match deadline {
                        Some(at) => StopRuntime::until(Some(stop), at),
                        None => StopRuntime::new(stop),
                    },
                },
                notes: &notes,
                state,
                receipts: stop.ack_queue.as_ref(),
            },
            scope,
            &PendingReminder {
                message_id: notice.message_id.clone(),
                keys: held.iter().map(|entry| entry.key.clone()).collect(),
                prompt: notice.prompt.clone(),
            },
            delivery,
        );
        let given = !matches!(outcome, ReminderOutcome::Withdrawn(_));
        service_log(format_args!(
            "agentctl: held-replies notice {}",
            if given {
                outcome.describe()
            } else {
                format!("{}; tried again in {}s", outcome.describe(), retry / 1000)
            }
        ));
        if given {
            self.held_notice = None;
        }
    }

    /// Bind `session` into `agent`'s record, logging a failure once until it changes.
    fn bind<A: ManagedApi + ?Sized>(
        &mut self,
        manager: &ManagedAgents<'_, A>,
        agent: &str,
        session: &str,
    ) {
        match manager.bind_discovered_session(agent, session) {
            Ok(true) => {
                self.bind_problem = None;
                service_log(format_args!(
                    "agentctl: bound conversation {session}, which the process in {agent}'s pane \
                     names, into its record, which named none"
                ));
            }
            Ok(false) => self.bind_problem = None,
            Err(error) => {
                let problem = error.to_string();
                if self.bind_problem.as_deref() != Some(problem.as_str()) {
                    service_log(format_args!(
                        "agentctl: conversation {session} of {agent} is not bound yet; a later \
                         scan tries again: {problem}"
                    ));
                    self.bind_problem = Some(problem);
                }
            }
        }
    }

    /// Drop the never-printed misses in `pending` and among those already told
    /// that a fresh transcript poll settles (#3055, reply 126): the transcript
    /// now holds a timed block for the request, which the delayed capture will
    /// store, or the request is no longer delivered and unanswered. Capture can
    /// be a whole slow owner-loop step behind the transcript, so a miss judged
    /// at the start of a step must not warn at its end without this recheck. An
    /// uncaptured block is not judged here: this step already tried to post it,
    /// and forced command-only replies capture nothing by design.
    ///
    /// A block with no time only defers its warning, one grace from when this
    /// watch first saw it. A headless log always stamps its text, but a Muse,
    /// Claude Code or Codex line whose time is missing or unreadable has none,
    /// and transcript capture skips it: its ID alone cannot date it, so it may
    /// be an old block, and settling on it for good would erase the only
    /// recovery when the screen never shows it. The grace outlasts the screen
    /// fallback, so a screen capture still behind it can answer the request
    /// first; still unanswered after it, the warning goes out. Forced
    /// command-only replies defer nothing, because they capture no screen
    /// block either. A miss already told to the owner is kept while deferred,
    /// so the owner is not warned again when the grace runs out; the deferred
    /// keys are returned, so the coordinator is not typed to meanwhile.
    fn drop_settled_never_printed(
        &mut self,
        state: &BridgeState,
        scope: &ReplyScope,
        view: &TranscriptView<'_>,
        pending: &mut Vec<Miss>,
    ) -> BTreeSet<String> {
        if pending.is_empty()
            && !self
                .told
                .values()
                .any(|told| told.kind == Kind::NeverPrinted)
        {
            return BTreeSet::new();
        }
        let blocks = (view.blocks)();
        let candidates = state
            .reply_reminder_candidates_scoped(scope)
            .ok()
            .map(|found| found.candidates);
        if let Some(found) = &candidates {
            self.untimed_seen
                .retain(|(key, _), _| found.iter().any(|candidate| candidate.key == *key));
        }
        if self.untimed_seen.len() > MAX_UNTIMED_SEEN {
            // A bound: forgetting only restarts a deferral.
            self.untimed_seen.clear();
        }
        let now = chat_runtime::unix_millis();
        let grace = u64::try_from(self.grace.as_millis()).unwrap_or(u64::MAX);
        let untimed_blocks = if state.forced_command_only().is_some() {
            &[][..]
        } else {
            &blocks[..]
        };
        // Each miss judged once, however it is held.
        #[derive(Clone, Copy)]
        enum Recheck {
            Settled,
            /// Deferred, and whether this scan first saw the block: a deferral
            /// already logged is rejudged at every scan, silently.
            Deferred(bool),
        }
        let mut dropped: BTreeMap<String, (String, Recheck)> = BTreeMap::new();
        let mut misses: BTreeMap<String, Miss> = BTreeMap::new();
        for miss in pending.iter().chain(
            self.told
                .values()
                .filter(|told| told.kind == Kind::NeverPrinted)
                .map(|told| &told.miss),
        ) {
            misses.entry(told_key(miss)).or_insert_with(|| miss.clone());
        }
        for (key, miss) in misses {
            let printed = blocks.iter().any(|block| {
                block.identifier == miss.reply_id
                    && block.at_millis.is_some_and(|at| at >= miss.block_at_millis)
            });
            let answered = candidates
                .as_ref()
                .is_some_and(|found| !found.iter().any(|candidate| candidate.key == miss.key));
            if printed || answered {
                dropped.insert(key, (miss.reply_id, Recheck::Settled));
                continue;
            }
            let mut deferred = false;
            let mut fresh = false;
            for block in untimed_blocks
                .iter()
                .filter(|block| block.identifier == miss.reply_id && block.at_millis.is_none())
            {
                let seen = (
                    miss.key.clone(),
                    chat_runtime::transcript_digest_hex(&miss.key, &block.body),
                );
                let (first, new) = match self.untimed_seen.entry(seen) {
                    std::collections::btree_map::Entry::Occupied(held) => (*held.get(), false),
                    std::collections::btree_map::Entry::Vacant(held) => (*held.insert(now), true),
                };
                if now.saturating_sub(first) < grace {
                    deferred = true;
                    fresh |= new;
                }
            }
            if deferred {
                dropped.insert(key, (miss.reply_id, Recheck::Deferred(fresh)));
            }
        }
        pending.retain(|miss| !dropped.contains_key(&told_key(miss)));
        self.told.retain(|key, told| {
            told.kind != Kind::NeverPrinted
                || !matches!(dropped.get(key), Some((_, Recheck::Settled)))
        });
        for (reply_id, recheck) in dropped.values() {
            match recheck {
                Recheck::Deferred(true) => service_log(format_args!(
                    "agentctl: capture-miss warning for reply ID {reply_id} deferred: the \
                     transcript holds a block for it with no time, which no transcript capture \
                     stores, so a screen capture is given the grace first"
                )),
                Recheck::Settled => service_log(format_args!(
                    "agentctl: capture-miss warning for reply ID {reply_id} settled before it was \
                     sent: the transcript or the request record now holds its reply"
                )),
                Recheck::Deferred(false) => {}
            }
        }
        dropped
            .into_iter()
            .filter_map(|(key, (_, recheck))| {
                matches!(recheck, Recheck::Deferred(_)).then_some(key)
            })
            .collect()
    }

    /// Give the coordinator each notice it has not been given, as a reply reminder is typed.
    #[allow(clippy::too_many_arguments)]
    fn tell_coordinator<A: ManagedApi + ?Sized>(
        &mut self,
        state: &BridgeState,
        manager: &ManagedAgents<'_, A>,
        stop: &StopState,
        delivery: DrainOptions,
        now: u64,
        scope: &ReplyScope,
        view: &TranscriptView<'_>,
        deadline: Option<Instant>,
    ) {
        let retry = u64::try_from(NOTICE_RETRY.as_millis()).unwrap_or(u64::MAX);
        for key in self.told.keys().cloned().collect::<Vec<_>>() {
            let Some(told) = self.told.get(&key) else {
                continue;
            };
            if told.coordinator
                || told
                    .tried_at_millis
                    .is_some_and(|at| now.saturating_sub(at) < retry)
                || stop.is_stopped()
                || deadline.is_some_and(|at| Instant::now() >= at)
                || !scope.contains_key(state, &told.miss.key)
            {
                continue;
            }
            // Posting the owner's warnings, and typing an earlier notice, can
            // take long enough for this reply to be printed meanwhile (#3055,
            // reply 126): recheck immediately before this notice is typed.
            let never_printed = told.kind == Kind::NeverPrinted;
            if never_printed
                && self
                    .drop_settled_never_printed(state, scope, view, &mut Vec::new())
                    .contains(&key)
            {
                continue;
            }
            let Some(told) = self.told.get_mut(&key) else {
                continue;
            };
            told.tried_at_millis = Some(now);
            told.attempts += 1;
            let notice = PendingReminder {
                message_id: format!(
                    "{NOTICE_MESSAGE_PREFIX}{}-{}",
                    told.miss.key.get(..16).unwrap_or(&told.miss.key),
                    told.attempts
                ),
                keys: vec![told.miss.key.clone()],
                prompt: coordinator_notice(state, &told.miss, told.kind, now),
            };
            let notes = TypingNotes::default();
            let outcome = chat_runtime::deliver_reminder_scoped(
                state,
                &TypingWatch {
                    delivery: &CancellableDelivery {
                        manager,
                        runtime: match deadline {
                            Some(at) => StopRuntime::until(Some(stop), at),
                            None => StopRuntime::new(stop),
                        },
                    },
                    notes: &notes,
                    state,
                    receipts: stop.ack_queue.as_ref(),
                },
                scope,
                &notice,
                delivery.clone(),
            );
            told.coordinator = !matches!(outcome, ReminderOutcome::Withdrawn(_));
            service_log(format_args!(
                "agentctl: capture-miss notice for reply ID {} {}",
                told.miss.reply_id,
                if told.coordinator {
                    outcome.describe()
                } else {
                    format!("{}; tried again in {}s", outcome.describe(), retry / 1000)
                }
            ));
        }
    }

    pub(crate) fn began_at_millis(&self) -> Option<u64> {
        self.began_at_millis
    }

    /// This watch's capture misses, including unmatched seed entries, as
    /// `reply-source.json` and `bound-reply-sources.json` record them.
    pub(crate) fn misses_value(&self) -> Vec<Value> {
        let misses: Vec<Value> = self
            .told
            .values()
            .map(|told| {
                json!({
                    "key": told.miss.key,
                    // No new persisted kind (#2205): a never-printed miss is recorded as
                    // uncaptured, so older readers of this v1 record see no new value.
                    "kind": if told.miss.warn_only {
                        "late-continuation"
                    } else {
                        match told.kind {
                            Kind::Uncaptured | Kind::NeverPrinted => "uncaptured",
                            Kind::ScreenTable => "screen-table-posted",
                        }
                    },
                    "reply_id": told.miss.reply_id,
                    "block_at_millis": told.miss.block_at_millis,
                    "coordinator_told": told.coordinator,
                })
            })
            .collect();
        // Unmatched seed entries stay recorded until their block leaves the
        // transcript window, so an early return or an empty first step never
        // erases the previous process's warnings (#2205).
        let mut misses = misses;
        for (key, reply_id, at) in &self.pending_seed {
            let matched = self.told.values().any(|told| {
                &told.miss.key == key
                    && &told.miss.reply_id == reply_id
                    && &told.miss.block_at_millis == at
            });
            if !matched {
                misses.push(json!({
                    "key": key,
                    "kind": "late-continuation",
                    "reply_id": reply_id,
                    "block_at_millis": at,
                    "coordinator_told": false,
                }));
            }
        }
        misses
    }

    /// Write `reply-source.json` when what it says changed.
    fn record(&mut self, state: &BridgeState, source: &ReplySource, now: u64) {
        let misses = self.misses_value();
        let document = json!({
            "schema": "agentctl-chat-reply-source/v1",
            "agent": state.config().agent_name,
            "source": source,
            "capture_misses": misses,
            "began_at_millis": self.began_at_millis.unwrap_or(now),
        });
        if self.written.as_ref() == Some(&document) {
            return;
        }
        let mut written = document.clone();
        written["written_at_millis"] = json!(now);
        state.note_reply_source(&written);
        self.written = Some(document);
    }
}

/// The notice that tells the coordinator of the replies `held` back as stale at `now`.
pub(super) fn held_notice(state: &BridgeState, held: &[HeldReply], now: u64) -> String {
    let mut lines = vec![format!(
        "[agentctl chat bridge] NOTICE: The chat bridge restarted and is holding back {} of your replies that it \
had not sent: each was captured long ago, or its thread has moved on, so it is not sent unless \
you say so. For each, send it as it is, or drop it (to change it, drop it and send the new text \
with `agentctl chat reply`):",
        held.len()
    )];
    for entry in held.iter().take(MAX_HELD_LISTED) {
        let preview: String = state
            .held_reply_text(&entry.key, entry.ordinal)
            .unwrap_or_default()
            .chars()
            .take(120)
            .collect::<String>()
            .replace('\n', " ");
        let send = state.held_command("send", &entry.handle());
        let drop = state.held_command("drop", &entry.handle());
        lines.push(format!(
            "- reply {} captured {} min ago ({}): \"{preview}\"\n  send: {}\n  drop: {}",
            entry.ordinal,
            now.saturating_sub(entry.captured_at_millis) / 60_000,
            entry.reason.describe(),
            send.as_deref()
                .unwrap_or("agentctl chat held --send KEY/ORDINAL"),
            drop.as_deref()
                .unwrap_or("agentctl chat held --drop KEY/ORDINAL")
        ));
    }
    if held.len() > MAX_HELD_LISTED {
        lines.push(format!(
            "- and {} more: `agentctl chat held` lists them all",
            held.len() - MAX_HELD_LISTED
        ));
    }
    lines.join("\n")
}

/// The notice that tells the coordinator its reply to `miss` did not go out, and why.
fn coordinator_notice(state: &BridgeState, miss: &Miss, kind: Kind, now: u64) -> String {
    let send = state
        .capture_miss_reply_command(&miss.key, &miss.reply_id)
        .map_or_else(
            || "with `agentctl chat reply`, which `agentctl chat help` describes".to_owned(),
            |command| format!("with `{command}`, after writing the reply's text to that file"),
        );
    let what = match kind {
        Kind::Uncaptured if state.forced_command_only().is_some() => format!(
            "command-only replies are forced, so the bridge captures nothing you print: \
your transcript holds the reply you printed {} min ago, but nothing was stored for it \
and nothing was posted",
            now.saturating_sub(miss.block_at_millis) / 60_000
        ),
        Kind::Uncaptured => format!(
            "your transcript holds the reply you printed {} min ago, but the bridge stored \
nothing for it and posted nothing",
            now.saturating_sub(miss.block_at_millis) / 60_000
        ),
        Kind::NeverPrinted => format!(
            "your transcript shows tool calls after this request arrived {} min ago, but no \
reply block printed as ordinary text for it (a reply written only in your thinking is not \
delivered), and the bridge holds no reply to it",
            now.saturating_sub(miss.block_at_millis) / 60_000
        ),
        Kind::ScreenTable => {
            return format!(
                "[agentctl chat bridge] WARNING: The chat bridge could read your reply to the chat request \
with reply ID {} only from the screen, which can draw its table mangled, and your transcript holds \
no such block. It posted it with a warning line (#2420). If the table reads wrong, send that reply \
again {send}. This notice is sent only once.",
                miss.reply_id
            );
        }
    };
    format!(
        "[agentctl chat bridge] WARNING: The chat bridge did not send your reply to the chat request with \
reply ID {}: {what}. Send that reply again {send}. If you already sent it another way, ignore \
this notice; it is sent only once.",
        miss.reply_id
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(key: &str, reply_id: &str, delivered: u64) -> ReminderCandidate {
        ReminderCandidate {
            key: key.to_owned(),
            reply_id: reply_id.to_owned(),
            delivered_at_millis: delivered,
        }
    }

    fn block(identifier: &str, at: Option<u64>) -> TranscriptBlock {
        TranscriptBlock {
            identifier: identifier.to_owned(),
            body: "text".to_owned(),
            at_millis: at,
        }
    }

    #[test]
    fn a_block_held_past_the_grace_for_an_unanswered_request_is_a_miss() {
        let minute = 60_000;
        let candidates = [
            candidate("a", "31", 10 * minute),
            candidate("b", "32", 10 * minute),
            candidate("c", "33", 10 * minute),
            candidate("d", "34", 10 * minute),
        ];
        let blocks = [
            // Written 3 minutes ago: a miss, dated by its first block.
            block("31", Some(12 * minute)),
            block("31", Some(13 * minute)),
            // Written 1 minute ago: the capture may still take it.
            block("32", Some(14 * minute)),
            // Written before the request was delivered: an earlier request's ID.
            block("33", Some(5 * minute)),
            // No time: never judged.
            block("34", None),
            // A block for a request already answered is not a candidate at all.
            block("99", Some(minute)),
        ];
        assert_eq!(
            find_misses(&candidates, &blocks, 15 * minute, CAPTURE_MISS_GRACE),
            [Miss {
                key: "a".into(),
                reply_id: "31".into(),
                block_id: "31".into(),
                body_digest: chat_runtime::transcript_digest_hex("a", "text"),
                warn_only: false,
                block_at_millis: 12 * minute,
            }]
        );
        assert!(find_misses(&candidates, &[], 15 * minute, CAPTURE_MISS_GRACE).is_empty());
    }

    #[test]
    fn a_worked_on_request_with_no_block_printed_is_a_never_printed_miss() {
        let minute = 60_000;
        // Delivered at 10, worked on at 11, turn ended at 12, judged at 15: the
        // grace (2 min) is a reply latency from the turn's end, so it is a miss.
        let candidates = [candidate("a", "31", 10 * minute)];
        assert_eq!(
            find_never_printed(
                &candidates,
                &[],
                &[11 * minute],
                &[12 * minute],
                &[],
                15 * minute,
                CAPTURE_MISS_GRACE,
                0
            ),
            [Miss {
                key: "a".into(),
                reply_id: "31".into(),
                block_id: "31".into(),
                body_digest: String::new(),
                warn_only: false,
                block_at_millis: 10 * minute,
            }]
        );
        // A turn that ended before this watch began (boundary 12 < began 13) is
        // never judged: a restart floods nobody with old unanswered requests,
        // even when a later turn end (25) exists after the restart.
        assert!(find_never_printed(
            &candidates,
            &[],
            &[11 * minute],
            &[12 * minute, 25 * minute],
            &[],
            30 * minute,
            CAPTURE_MISS_GRACE,
            13 * minute
        )
        .is_empty());
        // An end before the first tool call after delivery (the previous turn
        // ending as this request was typed, its own turn still running) is not
        // this request's boundary.
        assert!(find_never_printed(
            &candidates,
            &[],
            &[11 * minute],
            &[10 * minute + 30_000],
            &[11 * minute],
            15 * minute,
            CAPTURE_MISS_GRACE,
            0
        )
        .is_empty());
    }

    #[test]
    fn a_busy_turn_that_has_not_ended_is_never_a_never_printed_miss() {
        let minute = 60_000;
        let candidates = [candidate("a", "31", 10 * minute)];
        // Investigated with tools for an hour, turn still running: no boundary, no
        // alarm however old the delivery is (the 2026-12-02 false-alarm shape).
        assert!(find_never_printed(
            &candidates,
            &[],
            &[11 * minute, 40 * minute, 70 * minute],
            &[],
            &[],
            71 * minute,
            CAPTURE_MISS_GRACE,
            0
        )
        .is_empty());
        // Turn ended a minute ago: still within the reply latency, no alarm yet.
        assert!(find_never_printed(
            &candidates,
            &[],
            &[11 * minute],
            &[70 * minute],
            &[],
            71 * minute,
            CAPTURE_MISS_GRACE,
            0
        )
        .is_empty());
        // The only end follows the first tool but precedes the request's own
        // prompt (typed while the previous turn ended, model starts it after):
        // judged by its own turn, so no miss. Without the prompt rule the end
        // at 11 would qualify.
        assert!(find_never_printed(
            &candidates,
            &[],
            &[10 * minute + 30_000],
            &[11 * minute],
            &[11 * minute + 30_000],
            15 * minute,
            CAPTURE_MISS_GRACE,
            0
        )
        .is_empty());
        // No tool call at or after delivery: never reached, no inference.
        assert!(find_never_printed(
            &candidates,
            &[],
            &[5 * minute],
            &[12 * minute],
            &[],
            15 * minute,
            CAPTURE_MISS_GRACE,
            0
        )
        .is_empty());
    }

    #[test]
    fn a_block_printed_after_delivery_clears_the_never_printed_miss() {
        let minute = 60_000;
        let candidates = [candidate("a", "31", 10 * minute)];
        let tools = [11 * minute];
        let ends = [12 * minute];
        assert_eq!(
            find_never_printed(
                &candidates,
                &[],
                &tools,
                &ends,
                &[],
                15 * minute,
                CAPTURE_MISS_GRACE,
                0
            )
            .len(),
            1
        );
        // The block printed (even uncaptured): find_misses judges it, this watch does not.
        let blocks = [block("31", Some(12 * minute))];
        assert!(find_never_printed(
            &candidates,
            &blocks,
            &tools,
            &ends,
            &[],
            15 * minute,
            CAPTURE_MISS_GRACE,
            0
        )
        .is_empty());
        // A block from before delivery (an earlier request's reused ID) does not clear it.
        let stale = [block("31", Some(5 * minute))];
        assert_eq!(
            find_never_printed(
                &candidates,
                &stale,
                &tools,
                &ends,
                &[],
                15 * minute,
                CAPTURE_MISS_GRACE,
                0
            )
            .len(),
            1
        );
    }
}
