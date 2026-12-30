//! The glossary feedback loop, in one home (`#3461`).
//!
//! [`crate::glossary_resolver`] owns what a term means. This module owns
//! when Discuss spends on that meaning and how much of it a summary is
//! shown: replies to a standing question before the summary, the warm-up
//! the summary carries, and learning from the terms the summary reported
//! unknown, question intent and idempotency included. Daily only
//! schedules those three steps around its fetch and its model calls, and
//! files the [`CalibrationReceipt`] they return, so the loop is no longer
//! private logic spread across Daily, the HTTP layer and the catch-up
//! prompt builder. [`crate::catchup`] still decides which files a channel
//! loads, because channel patterns live there; assembly is here.
//!
//! `#3455` replaced the prose question with the request loop in
//! [`crate::definition_requests`]: one weekly thread, a daily batch of
//! envelopes, and answers read back out of the thread each batch
//! stands in. A prose question an older build already posted still
//! reads its replies here, because an agent may have answered it, and
//! an unposted prose intent becomes an envelope batch rather than
//! posting words no bridge would admit. The page's manual Ask isn't
//! in this module at all. `#3464 daily-repair-pass` added the summary's own check here:
//! the draft's registered terms and reported unknowns, judged against
//! the snapshot and whatever learning just verified, with a packet for
//! at most one repair call where a grounded definition can actually
//! help. There are still no new candidate classes here: `#3463`
//! counts label shapes in the metric with fixtures of their own, and
//! counting is the whole of it, so a label nobody has registered or
//! reported unknown spends no learning budget on the strength of its
//! capitalisation.
//!
//! The warm-up is the one deliberate behaviour change, and the module
//! documentation on [`assemble_warmup`] states what moved. A term arrives
//! with its known closure whole or it doesn't arrive, and a learned row
//! whose source moved stops entering at all, which closes the gap the
//! `#3452` review named: the metric could call a definition ungrounded
//! while the warm-up was still telling the model what the term meant.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::auth::Scope;
use crate::glossary_dynamic::normalize;
use crate::glossary_resolver::{
    closure, occurrence_spans, occurrences, Definition, Origin, ResolveError, Spend, Status,
    TermKey,
};
use crate::model::{ChannelInfo, Message};
use crate::state::AppState;
use crate::understanding::TermOutcome;

/// How long a prose question an older build posted still reads its
/// replies. Envelope batches carry their own, longer bound in
/// [`crate::definition_requests::PENDING_REQUEST_MS`], because a
/// weekly thread is a place an answer can arrive late and still count.
const PENDING_QUESTION_MS: i64 = 7 * 24 * 60 * 60 * 1_000;

/// One batched glossary question still waiting for its coding agent.
///
/// Daily's state file carries this exactly as it did before calibration
/// had a home, field for field, so a question standing across the
/// upgrade reconciles under the key it was filed with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingQuestion {
    /// The question message's id, where the provider named one.
    pub question_id: Option<String>,
    /// When the question was posted, in Unix milliseconds.
    pub asked_ms: i64,
    /// Terms the deeper search couldn't define.
    pub terms: Vec<String>,
    /// Stable idempotency key, filed with the intent before any post.
    #[serde(default)]
    pub key: String,
    /// Whether the provider answered the post. An unposted intent is
    /// retried under the same key, never asked as a new question.
    #[serde(default)]
    pub posted: bool,
    /// The message the question replies to, where one used a term.
    #[serde(default)]
    pub reply_to: Option<String>,
}

/// The glossary fields of one channel's daily state.
///
/// Daily lifts these out of its own record before it schedules a step and
/// puts them back after, which keeps the state file's shape where it was
/// while calibration works on a type that names only its own concerns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChannelGlossary {
    /// A prose question an older build left standing.
    pub pending_question: Option<PendingQuestion>,
    /// Normalised terms already put to this channel, as older builds
    /// recorded them. Kept in step with `definition_attempts` so a
    /// rollback doesn't ask the whole glossary again.
    pub asked_terms: Vec<String>,
    /// Envelope batches still waiting on their coding agent, oldest
    /// first. Several can stand at once: a daily batch doesn't wait
    /// for yesterday's answer.
    pub pending_requests: Vec<crate::definition_requests::PendingDefinitionRequest>,
    /// How often each term has been asked, and what came of it.
    pub definition_attempts: Vec<crate::definition_requests::TermAttempt>,
    /// Envelopes this channel has put in front of the bridge, by UTC
    /// day. It lives in the persisted state rather than a run,
    /// because the bridge's admission cap is per UTC day while a
    /// daily run isn't a day.
    pub envelope_ledger: crate::definition_requests::EnvelopeLedger,
    /// Terms defined by the deeper search or an agent reply on this run.
    pub learned_terms: Vec<String>,
    /// Glossary failures on this run, redacted and bounded.
    pub glossary_failures: Vec<String>,
}

/// What the host still owns while calibration runs.
///
/// The question's intent has to reach disk before the post, and the disk
/// in question is Daily's state file, so persisting is a callback rather
/// than a path this module would have to understand. Learning hands the
/// callback its receipt so far alongside the glossary fields, because a
/// crash after the question posts mustn't leave a summarised day and a
/// standing question under `learning: None`, a shape that means the run
/// never reached learning. Describing a resolver failure is the HTTP
/// layer's work for a similar reason: an unattended failure record should
/// name the same categorised code a reader's press would see, without
/// this module learning HTTP.
///
/// The host's save: the channel's glossary fields, with learning's
/// receipt so far where learning is the step asking. The other steps pass
/// `None` and leave whatever learning receipt already stands alone.
pub type Persist<'a> =
    &'a mut (dyn FnMut(&ChannelGlossary, Option<&LearningReceipt>) -> Result<(), String> + Send);

/// The callbacks calibration runs under, as described above.
pub struct Host<'a> {
    /// File the channel's glossary fields now.
    pub persist: Persist<'a>,
    /// The caller's categorised sentence for one resolver failure.
    pub describe_resolve_error: &'a (dyn Fn(ResolveError) -> String + Send + Sync),
    /// Whether asking is on for this deployment, settled by Daily
    /// from the switch and its state file together (`#3455`). The
    /// config alone can't answer it, because an absent key means
    /// different things on a fresh deployment and one that already
    /// has Daily state.
    pub asking: bool,
    /// The pass's clock for the envelope budget alone: the instant
    /// Daily supplied, plus the time the pass has really spent. The
    /// envelope budget itself stands in the channel's persisted
    /// ledger, which backlog spends first, oldest first, because
    /// the bridge's daily admission cap doesn't care which step or
    /// which pass posted an envelope.
    pub clock: crate::definition_requests::PassClock,
}

/// Resources one calibration step spent, as the receipt files them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpendReceipt {
    /// Model calls made, a term's bounded scope retry included: the
    /// receipt reports the true total, even though that retry stands
    /// outside the batch's shared pool of first attempts.
    pub model_calls: usize,
    /// Searches counted here, which isn't every read retrieval made.
    /// Reply extraction counts each search page it asked for, a failed
    /// page included, and a lookup counts its planned message searches,
    /// each run over this channel and the rest apart and counted once. An
    /// extraction that read a recorded definition thread asked for no
    /// page (`#3467`), so it counts none. Document searches, thread and
    /// recent-channel scans, and a snapshot's source check per learned
    /// row don't count as searches either.
    pub retrieval_searches: usize,
    /// Milliseconds the counted retrieval took, failures included. A
    /// lookup's span runs from its thread and recent-channel scans
    /// through its planned message searches, while its document search and
    /// every snapshot source check stay outside it; reply extraction
    /// charges its whole paging loop, an error exit included, or its
    /// recorded-thread scan where it read one instead.
    pub retrieval_ms: u64,
    /// Who answered each model call that answered, in call order
    /// (`#3457`). Absent from a receipt an older build filed, and
    /// shorter than `model_calls` where a call failed everywhere.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub winners: Vec<crate::summarize::CallWinner>,
}

impl SpendReceipt {
    fn add(&mut self, spend: Spend) {
        self.model_calls = self.model_calls.saturating_add(spend.model_calls);
        self.retrieval_searches = self
            .retrieval_searches
            .saturating_add(spend.retrieval_searches);
        self.retrieval_ms = self.retrieval_ms.saturating_add(spend.retrieval_ms);
        self.winners.extend(spend.winners);
    }
}

/// Why calibration left one term alone on this run.
///
/// Unattempted is never unknown. A term the cap deferred, a question
/// nobody has answered yet and a term the model couldn't define are
/// different facts, and only the last one belongs in an outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnattemptedReason {
    /// The run's term cap was spent before this term's turn.
    TermCap,
    /// The resolver's model-call budget ran out before this term's turn.
    ModelBudget,
    /// Asking the coding agent is switched off, so a standing question
    /// isn't read either.
    AskingDisabled,
    /// The standing question reached its seven-day bound — read first,
    /// then cleared — or an unposted envelope did, with its attempt
    /// refunded because the agent never saw it.
    QuestionExpired,
    /// This run posted the standing intent, so there's no reply to read
    /// yet.
    AwaitingReply,
    /// The standing intent still couldn't be posted.
    QuestionNotPosted,
    /// A question already stands for this channel.
    StandingQuestion,
    /// This channel was already asked about the term.
    AlreadyAsked,
    /// A request for the term already stands, in this week's thread or
    /// an earlier one.
    StandingRequest,
    /// The term has had its asks. Nothing nags forever.
    AttemptLimit,
    /// The agent already said this isn't a term.
    NotATerm,
    /// The agent answered unknown or ambiguous too recently to ask
    /// once more.
    ReaskTooSoon,
    /// No classable weekly thread stands or can be made, so no
    /// envelope may post into the channel.
    ThreadNotClassable,
    /// One term on its own, sources and dependencies shed, still
    /// doesn't fit the provider's cap beside the bridge's — or a
    /// standing envelope no longer fits a cap that shrank under it.
    EnvelopeTooLarge,
    /// The envelope is one the bridge's `validate()` would refuse, so
    /// the producer didn't post it at all.
    InvalidEnvelope,
    /// This UTC day's envelope budget was spent on older work. The
    /// envelope stands unposted for the next run rather than meeting
    /// the bridge's daily cap as a refusal nobody re-offers.
    BridgeDailyCap,
    /// The channel isn't writable.
    ChannelNotWritable,
    /// The question's intent couldn't reach disk, so nothing posted.
    IntentNotFiled,
    /// This channel's bridge isn't asserted to configure the system
    /// sender class (`#3454`), so a request would post into a bridge
    /// that can't classify it. Nothing posts until it is.
    SenderClassNotConfigured,
    /// A grounded definition didn't fit the one repair call's
    /// definition packet, closure included (`#3464 daily-repair-pass`).
    RepairBound,
    /// The draft itself was too large to send back for one repair,
    /// so the check stopped at its bound and spent no call (`#3464
    /// daily-repair-pass`). The understanding record counts the draft
    /// itself, since a check that never ran holds no terms to call
    /// unattempted.
    SummaryTooLarge,
    /// `daily_glossary_terms` is zero, which skips the glossary cycle
    /// and its repair call along with it (`#3464 daily-repair-pass`).
    GlossaryCycleDisabled,
}

impl UnattemptedReason {
    /// The serialized name, for records that carry a reason as text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TermCap => "term_cap",
            Self::ModelBudget => "model_budget",
            Self::AskingDisabled => "asking_disabled",
            Self::QuestionExpired => "question_expired",
            Self::AwaitingReply => "awaiting_reply",
            Self::QuestionNotPosted => "question_not_posted",
            Self::StandingQuestion => "standing_question",
            Self::AlreadyAsked => "already_asked",
            Self::StandingRequest => "standing_request",
            Self::AttemptLimit => "attempt_limit",
            Self::NotATerm => "not_a_term",
            Self::ReaskTooSoon => "reask_too_soon",
            Self::ThreadNotClassable => "thread_not_classable",
            Self::EnvelopeTooLarge => "envelope_too_large",
            Self::InvalidEnvelope => "invalid_envelope",
            Self::BridgeDailyCap => "bridge_daily_cap",
            Self::ChannelNotWritable => "channel_not_writable",
            Self::IntentNotFiled => "intent_not_filed",
            Self::SenderClassNotConfigured => "sender_class_not_configured",
            Self::RepairBound => "repair_bound",
            Self::SummaryTooLarge => "summary_too_large",
            Self::GlossaryCycleDisabled => "glossary_cycle_disabled",
        }
    }
}

/// One term calibration didn't attempt, with the reason.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnattemptedTerm {
    /// The term as it was reported or asked.
    pub term: String,
    /// The checked identity it carried through learning (`#3464
    /// daily-repair-pass`), wrong-case suffix included. Empty where
    /// the term never went through a draft's check, and in a receipt
    /// an older build filed, because inventing a key by normalizing
    /// the name here is exactly the collapse the key exists to stop.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: TermKey,
    /// Why its turn didn't come.
    pub reason: UnattemptedReason,
}

/// A term with the identity a draft's check gave it.
///
/// The key travels beside the name through learning, the repair plan
/// and the cleanup afterward. Re-normalizing the name at any of those
/// steps would fold a case-sensitive `Row` and an unknown `row` back
/// into one term, which is how a repair of the first used to clear
/// the second.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyedTerm {
    /// Identity inside the check, wrong-case suffix included.
    pub key: TermKey,
    /// The term as it was reported or defined.
    pub term: String,
}

fn unattempted(terms: &[String], reason: UnattemptedReason) -> Vec<UnattemptedTerm> {
    terms
        .iter()
        .map(|term| UnattemptedTerm {
            term: term.clone(),
            key: String::new(),
            reason,
        })
        .collect()
}

/// What reading a standing question's replies did on one run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingReceipt {
    /// Terms charged to pending's prose budget, which is
    /// own cap-sized budget. Fence scans and settled checks are free
    /// and learning keeps the whole configured cap, so an unanswered
    /// batch can't stall new terms for the length of its bound.
    pub term_budget_used: usize,
    /// Reply extractions actually run, free fence scans included.
    pub extractions: usize,
    /// Standing terms a linked learned row already settled.
    #[serde(default)]
    pub settled: Vec<String>,
    /// Terms a reply defined on this run.
    pub learned: Vec<String>,
    /// Resources the extractions spent.
    pub spend: SpendReceipt,
    /// Standing terms this run didn't read a reply for.
    pub unattempted: Vec<UnattemptedTerm>,
    /// Whether this run posted a standing intent.
    pub question_posted: bool,
    /// Envelope posts this run put in a weekly thread.
    #[serde(default)]
    pub requests_posted: usize,
    /// What the agent answered, where it answered with a verdict.
    /// A defined term stands in `learned` too, where a row was filed.
    #[serde(default)]
    pub verdicts: Vec<VerdictRecord>,
    /// Every independent reason no envelope may post in this channel,
    /// filed on every run — a quiet day and an empty one included —
    /// so an operator who fixes the sender class doesn't learn about
    /// writability tomorrow, and yesterday's explanation isn't erased
    /// by a day nobody spoke. Per-term receipts keep the primary one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asking_refusals: Vec<UnattemptedReason>,
}

/// One term and the verdict its answer carried.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerdictRecord {
    /// The term as it was asked.
    pub term: String,
    /// What the agent said.
    pub verdict: crate::definition_requests::AnswerVerdict,
}

/// One term learning was asked about and what it made of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermOutcomeRecord {
    /// The term as the summary reported it, or as its own check named it.
    pub term: String,
    /// The checked identity learning was handed, so the plan and the
    /// metric judge this outcome against the term it belongs to and
    /// not against a name that normalizes the same way.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: TermKey,
    /// The metric's exact outcome for it.
    pub outcome: TermOutcome,
}

/// What learning from one summary's unknown terms did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearningReceipt {
    /// Whether the summary carried a well-formed unknown-terms section
    /// at all. A missing or malformed heading reads `false` with no
    /// terms, which is no data rather than the `true` a reported None
    /// carries. A receipt a build before this field filed also reads
    /// `false`, since it recorded nothing either way.
    #[serde(default)]
    pub unknowns_reported: bool,
    /// Terms sent to the resolver, which is what this step charged
    /// against the run's term cap.
    pub term_budget_used: usize,
    /// The exact outcome of every distinct term the summary reported,
    /// plus any registered term its own check sent behind them (`#3464 daily-repair-pass`).
    pub outcomes: Vec<TermOutcomeRecord>,
    /// Resources the resolver spent on the batch.
    pub spend: SpendReceipt,
    /// Requested terms nobody looked up. A term too long to look up isn't
    /// here, because ineligible isn't unattempted; its outcome says so.
    pub unattempted: Vec<UnattemptedTerm>,
    /// Unknown terms the summary parser cut before calibration saw them.
    /// Their names are gone by then, so a count is the honest form.
    pub unknown_terms_cut_by_parser: usize,
    /// Terms a new question carries, where this run filed one.
    pub question_terms: Vec<String>,
    /// Whether the provider answered that question's post.
    pub question_posted: bool,
    /// Envelope posts the day's batch split into and posted.
    #[serde(default)]
    pub requests_posted: usize,
    /// The weekly thread the batch stands in, where one was ensured.
    #[serde(default)]
    pub weekly_thread: Option<String>,
    /// Terms learning couldn't define and didn't put to the coding agent.
    /// They were attempted, so they don't belong in `unattempted`; the
    /// reason is still worth filing, because a standing question and a
    /// switched-off switch look identical from the outcomes alone.
    pub unasked: Vec<UnattemptedTerm>,
}

/// The largest draft one repair call may carry back (`#3464 daily-repair-pass`). The
/// daily prompt asks for 3,600 characters, so this leaves a model that
/// overshot some room without letting the check re-send a window's
/// worth of text to gloss a few terms.
pub const MAX_REPAIR_DRAFT_CHARS: usize = 6_000;
/// The most definition text one repair call may carry, closures
/// included. A term whose closure doesn't fit whole stays unattempted
/// for the repair rather than arriving explaining pidgin with pidgin.
pub const MAX_REPAIR_DEFINITION_CHARS: usize = 2_400;

/// How one term the draft itself used came out of its check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryTermStatus {
    /// A sourced definition closes, and the draft's first use already
    /// carried its substance, so the reader got an explanation
    /// without help. A term the model reported unknown never reads
    /// this way, however many of the definition's words stood nearby.
    Grounded,
    /// A grounded definition stands, but the standing summary doesn't
    /// show the reader what it means: the warm-up carried it and the
    /// draft still used it bare, or a repair that should have glossed
    /// it was rejected or failed. The reason beside it says which.
    /// This isn't dangling, because a definition does stand, and it
    /// isn't grounded either, because that read as an explanation
    /// nobody received.
    Unglossed,
    /// The one repair call carried a grounded definition the warm-up
    /// hadn't kept, and the rewrite glossed the sentence the reader
    /// first met the term in with that definition's substance, or
    /// replaced the term there with plain words from the definition.
    /// Every changed sentence kept the draft's words and citations in
    /// their order beside that, inside the sentences that used a
    /// target and nowhere else.
    Repaired,
    /// No grounded definition stands, for the reason beside it. A
    /// repair call can't invent one, so this is a mark and not a spend.
    Dangling,
    /// Work that could have helped didn't run: the learning cap, the
    /// repair packet, or a bound on the draft itself.
    Unattempted,
    /// Too long or too many words to look up at all.
    Ineligible,
}

/// One term the draft used, with what its check decided.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryTermRecord {
    /// The term as its definition spells it, else as the model reported it.
    pub term: String,
    /// The checked identity, wrong-case suffix included, so the
    /// receipt names the term the check judged rather than a name a
    /// later reader would have to normalize again.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: TermKey,
    /// Whether the draft's unknown-terms section named it.
    pub reported_unknown: bool,
    /// Whether the warm-up carried it to the call that wrote the final
    /// draft. The merge gets the warm-up on a chunked day, so this
    /// says the same thing on a busy day as on a quiet one; it still
    /// doesn't say the model saw no definition in the messages.
    pub in_warmup: bool,
    /// The check's verdict.
    pub status: SummaryTermStatus,
    /// Why it dangles or why its turn didn't come, where one applies.
    /// Dangling reasons are the resolver's names; unattempted ones are
    /// [`UnattemptedReason`]'s serialized form.
    pub reason: Option<String>,
}

/// What the one bounded repair pass did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepairOutcome {
    /// No grounded definition the warm-up hadn't kept could help a term
    /// it used, so no call ran. Dangling terms may still stand in the
    /// receipt, since a call with nothing to teach would only pay the
    /// model to guess or to delete claims.
    #[default]
    NotNeeded,
    /// The rewrite kept its sections and citations and now stands.
    Repaired,
    /// The rewrite didn't pass Daily's checks, so the draft stands.
    Rejected,
    /// The model call itself failed, so the draft stands.
    Failed,
    /// A bound kept the call from running at all.
    Skipped,
}

/// What checking one draft against its own terms did (`#3464 daily-repair-pass`).
///
/// The terms are the draft's registered terms plus the reported
/// unknowns it actually used, which is the whole set the existing
/// extractor can name honestly. `targets` is narrower on purpose: a
/// repair call runs only where the server holds a grounded definition
/// the warm-up didn't keep and the draft used the term bare, whether
/// learning just verified the definition or the warm-up's budget left
/// it out. The warm-up not keeping a term isn't proof the model never
/// met a definition in the messages, and the record doesn't claim it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairReceipt {
    /// Every checked term, in check order.
    pub terms: Vec<SummaryTermRecord>,
    /// Terms the repair call carried definitions for.
    pub targets: Vec<String>,
    /// Those targets' checked identities, in the same order. Marking
    /// and cleanup go by these, never by a normalized name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_keys: Vec<TermKey>,
    /// Reported unknowns the summary parser cut past its cap before
    /// the check saw them. Their names are gone by then, so the count
    /// stands here rather than the receipt reading as though every
    /// reported term had been checked.
    #[serde(default)]
    pub unknown_terms_cut_by_parser: usize,
    /// What the pass did.
    pub outcome: RepairOutcome,
    /// Why a rewrite was rejected or a call skipped, by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The model failure, redacted, where the call itself failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    /// Logical model calls spent: zero, or the one repair. Failover
    /// can spend several backend attempts inside that call, and the
    /// trait doesn't report them, so `model_ms` covers attempts this
    /// count doesn't name.
    #[serde(default, alias = "model_calls")]
    pub logical_model_calls: usize,
    /// Characters that call carried, system prompt included.
    pub input_chars: usize,
    /// Characters it answered with, where it answered.
    pub output_chars: usize,
    /// Milliseconds the call took.
    pub model_ms: u64,
    /// Who answered the repair call, where it answered (`#3457`).
    /// A rejected rewrite still names its writer; a call that failed
    /// everywhere, a repair nobody planned and a receipt an older
    /// build filed all leave this absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub winner: Option<crate::summarize::CallWinner>,
}

impl RepairReceipt {
    /// This receipt as the understanding record counts it, terms left
    /// behind where they belong. The oversized draft comes from the
    /// outcome and reason this receipt already records, since a
    /// second field beside them could only disagree with them.
    #[must_use]
    pub fn counts(&self) -> crate::understanding::RepairCounts {
        let mut counts = crate::understanding::RepairCounts {
            checked: self.terms.len(),
            unknown_terms_cut_by_parser: self.unknown_terms_cut_by_parser,
            drafts_too_large_to_check: usize::from(
                self.outcome == RepairOutcome::Skipped
                    && self.reason.as_deref() == Some(UnattemptedReason::SummaryTooLarge.as_str()),
            ),
            logical_model_calls: self.logical_model_calls,
            ..crate::understanding::RepairCounts::default()
        };
        for term in &self.terms {
            match term.status {
                SummaryTermStatus::Grounded => counts.grounded += 1,
                SummaryTermStatus::Unglossed => counts.unglossed += 1,
                SummaryTermStatus::Repaired => counts.repaired += 1,
                SummaryTermStatus::Dangling => counts.dangling += 1,
                SummaryTermStatus::Unattempted => counts.unattempted += 1,
                SummaryTermStatus::Ineligible => counts.ineligible += 1,
            }
        }
        counts
    }
}

/// What one daily run's calibration spent and left alone.
///
/// Daily resets this when it files an attempt and fills it in as the
/// steps run, so a quiet day, a failed summary and a filed summary each
/// leave a receipt that describes the run they actually had. `warmup`,
/// `learning` and `repair` stay absent where the run never reached
/// them, rather than reading as steps that spent nothing.
///
/// The state file is version 2, and only `calibration` itself
/// defaults there. The nested receipt types carry no blanket field
/// defaults, so every field added inside one of them needs its own
/// `#[serde(default)]`, as `settled` and `unknowns_reported` have, or a
/// version 1 file a previous build filed stops parsing whole.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibrationReceipt {
    /// The configured term cap this run worked under.
    pub term_cap: usize,
    /// Replies to a standing question, read before the summary.
    pub pending: PendingReceipt,
    /// The warm-up the summary carried, where one was assembled.
    pub warmup: Option<WarmupReceipt>,
    /// Learning from the summary's unknown terms, where a summary stood.
    pub learning: Option<LearningReceipt>,
    /// The draft checked against its own terms (`#3464 daily-repair-pass`), where a
    /// summary stood. Absent from a receipt an older build filed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair: Option<RepairReceipt>,
}

fn note_failure(state: &AppState, glossary: &mut ChannelGlossary, why: String) {
    // Bounded, because Daily's state is a standing receipt rather than a log.
    if glossary.glossary_failures.len() < 10 {
        glossary
            .glossary_failures
            .push(crate::diagnostics::redacted(&why, state));
    }
}

/// Warm-up header, shared by every file a channel loads.
pub const WARMUP_HEADER: &str =
    "Reference material for the work this channel discusses (background only; \
     the messages after it are the news):";

const LEARNED_HEADER: &str =
    "Reference material learned from earlier summaries (unreviewed; background only, \
     and a reviewed definition above wins where the two disagree):";

/// One warm-up file as the channel loads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WarmupFile {
    /// The name its heading carries.
    pub name: String,
    /// The file whole. A file with glossary entries contributes those
    /// entries and not its prose, exactly as selection always read it.
    pub text: String,
}

/// Why a term the warm-up considered didn't arrive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OmissionReason {
    /// Its closure was known, and the budget couldn't carry it whole.
    Budget,
    /// A learned row's source no longer links, or it names none. The
    /// row stays on disk for a later lookup to replace.
    InaccessibleSource,
    /// A dependency doesn't close, most often because the dependency's
    /// own source moved.
    MissingDependency,
    /// A reviewed entry covers the same words, spelling of the
    /// punctuation included.
    ReviewedWins,
}

impl OmissionReason {
    /// The receipt's name for the reason.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Budget => "budget",
            Self::InaccessibleSource => "inaccessible_source",
            Self::MissingDependency => "missing_dependency",
            Self::ReviewedWins => "reviewed_wins",
        }
    }
}

/// One term the warm-up kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WarmupTerm {
    /// The term as its definition spells it.
    pub term: String,
    /// Reviewed or learned.
    pub origin: Origin,
    /// How often it occurs in the window as its own words. A dependency
    /// pulled in by another term's closure often reads zero here, which
    /// is the closure doing its job rather than a ranking mistake.
    pub occurrences: usize,
}

/// One term the warm-up considered and left out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OmittedTerm {
    /// The term as its definition spells it.
    pub term: String,
    /// Reviewed or learned.
    pub origin: Origin,
    /// How often it occurs in the window as its own words.
    pub occurrences: usize,
    /// Why it didn't arrive.
    pub reason: OmissionReason,
}

/// The warm-up one summary call carries, and what selection did.
///
/// The considered terms are every reviewed entry, plus the learned rows
/// that occur in the window where the caller admitted learned entries at
/// all. A learned row that doesn't occur can still be kept, because a
/// kept term's closure may need it. One that neither occurs nor closes
/// anything that arrived wasn't considered on its own, so it isn't
/// reported as omitted, even where it's a dependency of a term the
/// budget omitted; the omitted term's reason is the fact on file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Warmup {
    /// The text in front of the prompt, empty where nothing fit or stood.
    pub text: String,
    /// Files and selected text together, so a log line can name which
    /// warm-up a run used without printing it.
    pub fingerprint: u64,
    /// Kept terms in relevance order: window occurrences, then term.
    pub kept: Vec<WarmupTerm>,
    /// Considered terms that didn't arrive, reviewed first and each
    /// group in relevance order.
    pub omitted: Vec<OmittedTerm>,
}

/// The warm-up as Daily's receipt files it.
///
/// The receipt is standing state rather than a log, so it names the
/// omitted terms that actually occurred in the window and counts the
/// rest by reason. A long glossary's zero-occurrence tail would
/// otherwise rewrite itself into the state file every day. That isn't
/// a numeric bound, though: `omitted_in_window` grows with the terms
/// one window mentions, and a window naming two hundred of them files
/// as many omissions as selection left out.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WarmupReceipt {
    /// The warm-up's fingerprint.
    pub fingerprint: u64,
    /// Characters the warm-up carried.
    pub chars: usize,
    /// Every term it carried, dependencies included.
    pub kept: Vec<WarmupTerm>,
    /// Omitted terms that occurred in the window, with their reasons.
    pub omitted_in_window: Vec<OmittedTerm>,
    /// Every omission, counted by reason.
    pub omitted_by_reason: BTreeMap<String, usize>,
}

impl Warmup {
    /// This warm-up as a standing receipt keeps it, zero-occurrence
    /// omissions counted rather than named.
    #[must_use]
    pub fn receipt(&self) -> WarmupReceipt {
        let mut omitted_by_reason: BTreeMap<String, usize> = BTreeMap::new();
        for omitted in &self.omitted {
            *omitted_by_reason
                .entry(omitted.reason.as_str().to_owned())
                .or_default() += 1;
        }
        WarmupReceipt {
            fingerprint: self.fingerprint,
            chars: self.text.chars().count(),
            kept: self.kept.clone(),
            omitted_in_window: self
                .omitted
                .iter()
                .filter(|omitted| omitted.occurrences > 0)
                .cloned()
                .collect(),
            omitted_by_reason,
        }
    }
}

enum Segment {
    Prose { name: String, text: String },
    Glossary { name: String },
}

/// The pieces [`assemble_warmup`] renders from, so a trial selection and
/// the final text can't disagree about what a closure costs.
struct Assembly {
    segments: Vec<Segment>,
    definitions: BTreeMap<TermKey, Definition>,
    /// The segment a reviewed term renders under. Learned terms aren't
    /// here, because they keep their own unreviewed heading.
    segment_of: BTreeMap<TermKey, usize>,
    hits: BTreeMap<TermKey, usize>,
}

fn rank(hits: usize, term: &str) -> (std::cmp::Reverse<usize>, String, String) {
    (
        std::cmp::Reverse(hits),
        term.to_lowercase(),
        term.to_owned(),
    )
}

impl Assembly {
    fn ranked(&self, mut keys: Vec<TermKey>) -> Vec<TermKey> {
        keys.sort_by_key(|key| {
            rank(
                self.hits.get(key).copied().unwrap_or(0),
                &self.definitions[key].term,
            )
        });
        keys
    }

    fn lines(&self, keys: Vec<TermKey>) -> String {
        self.ranked(keys)
            .iter()
            .map(|key| {
                let held = &self.definitions[key];
                format!("- {} — {}", held.term, held.definition)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn render(&self, kept: &BTreeSet<TermKey>) -> String {
        let mut sections: Vec<String> = Vec::new();
        for (index, segment) in self.segments.iter().enumerate() {
            match segment {
                Segment::Prose { name, text } => {
                    let heading = format!("## Reference: {name}");
                    sections.push(if text.is_empty() {
                        heading
                    } else {
                        format!("{heading}\n{text}")
                    });
                }
                Segment::Glossary { name } => {
                    let keys: Vec<TermKey> = kept
                        .iter()
                        .filter(|key| self.segment_of.get(*key) == Some(&index))
                        .cloned()
                        .collect();
                    if !keys.is_empty() {
                        sections.push(format!("## Reference: {name}\n{}", self.lines(keys)));
                    }
                }
            }
        }
        let mut parts: Vec<String> = Vec::new();
        if !sections.is_empty() {
            parts.push(format!("{WARMUP_HEADER}\n\n{}", sections.join("\n\n")));
        }
        let learned: Vec<TermKey> = kept
            .iter()
            .filter(|key| self.definitions[*key].origin == Origin::Learned)
            .cloned()
            .collect();
        if !learned.is_empty() {
            parts.push(format!(
                "{LEARNED_HEADER}\n\n## Reference: learned-glossary (unreviewed)\n{}",
                self.lines(learned)
            ));
        }
        parts.join("\n\n")
    }

    /// Add each seed's closure whole where the rendered warm-up still
    /// fits `cap`. A closure that doesn't fit is skipped entire, so a
    /// shorter later one may still arrive, as a shorter entry always could.
    fn take(
        &self,
        kept: &mut BTreeSet<TermKey>,
        seeds: &[TermKey],
        closures: &BTreeMap<TermKey, BTreeSet<TermKey>>,
        cap: usize,
    ) {
        for seed in seeds {
            if kept.contains(seed) {
                continue;
            }
            let Some(whole) = closures.get(seed) else {
                continue;
            };
            let trial: BTreeSet<TermKey> = kept.union(whole).cloned().collect();
            if self.render(&trial).chars().count() <= cap {
                *kept = trial;
            }
        }
    }
}

fn alphanumeric(term: &str) -> String {
    term.chars()
        .filter(|c| c.is_alphanumeric())
        .collect::<String>()
        .to_lowercase()
}

fn cut_to_budget(text: &str, max_chars: usize) -> String {
    let note = "\n[warm-up cut here by this server to fit its budget]";
    if max_chars <= note.chars().count() {
        return text
            .chars()
            .take(max_chars)
            .collect::<String>()
            .trim_end()
            .to_owned();
    }
    let kept: String = text
        .chars()
        .take(max_chars - note.chars().count())
        .collect();
    format!("{}{note}", kept.trim_end())
}

/// Assemble one warm-up from its files and the definitions a snapshot
/// holds, taking known closures whole.
///
/// `definitions` is the eligible universe and nothing wider: reviewed
/// entries always, learned rows only where the caller admitted them for
/// this channel. That matters, because a reviewed definition that
/// mentions a word nobody admitted has no dependency to close, where the
/// same words on a daily channel close over the learned row. Known
/// means every definition in the resolver's closure is sourced, which
/// isn't the metric's grounded: definitions that circle each other
/// arrive together, because a human-reviewed glossary really does
/// define a lane by its slot and a slot by its lane, and dropping both
/// would gut the committed file for a verdict the metric already
/// records honestly. A learned-only circle arrives whole too, and
/// that's a decision rather than a leftover of the reviewed argument:
/// both sourced rows under the unreviewed heading tell the model more
/// than neither one would, and the metric still calls them dangling.
/// A moved source is different, since nobody can open what the gloss
/// rests on, so it keeps itself and everything leaning on it out. A
/// known term arrives with every definition its closure needs,
/// reviewed or learned, or not at all.
///
/// Known closure means the resolver's edges, not semantic closure. A
/// plural mention, a wrong-case mention of a case-sensitive term and a
/// term naming itself produce no edge anywhere in the resolver, so
/// the warm-up can't close over what those words mean. The one edge
/// assembly adds is an alias: a definition naming a learned spelling
/// a reviewed entry covers, `dagrun` under a reviewed `dag-run` say,
/// depends on the reviewed key, because deleting the shadowed row
/// first used to hide that dependency and print the term alone under
/// a tight budget. The shadowed gloss contributes no edges of its
/// own, since the reviewed entry replaced it, and the metric keeps
/// both spellings as candidates either way.
///
/// What moved for summaries (`#3461`), deliberately:
///
/// - **The reserved third is a seed reservation now, not a text split.**
///   A closure crosses the reviewed/learned headings, so splitting the
///   characters would split the closure. Reviewed terms the window uses
///   go first under two thirds of the budget where a learned term occurs
///   in the window, learned-seeded closures then get the whole budget,
///   and reviewed seeds backfill whatever the reservation didn't use,
///   in-window terms first and the zero-occurrence tail last.
///   Zero-occurrence reviewed seeds don't spend in the capped phase at
///   all, because greedy filling there let terms the window never uses
///   evict a closure it leans on heavily, in both directions. A big
///   closure can still lose to several smaller terms the window does
///   use, which is ordinary greedy selection and not filler. That
///   last step is new: a small learned selection used to leave the
///   reviewed glossary capped at two thirds with room standing empty. A
///   closure that crosses headings also charges the step that seeded
///   it, so a reviewed term's learned dependency spends reviewed room.
///   Where no learned seed arrives at all, reviewed selection runs again
///   under the whole budget, as the reserved third always went back.
/// - **Matching is the resolver's, not a substring count.** Relevance
///   uses [`occurrences`], so `gate` no longer matches inside
///   `gateway`, underscores and hyphens join words, and a case-sensitive
///   term needs its own case. Some terms that ranked on accidents of
///   spelling will rank lower, and a learned row whose only window hit
///   was inside another word won't be considered. The metric, the
///   closure and the warm-up now mean one thing by a term occurring.
/// - **Normalized duplicates collapse before selection.** The first
///   reviewed spelling of one normalized term across files wins, as the
///   snapshot already decided, where the old per-file assembly could
///   print it twice under two headings and spend budget on both.
///   Punctuation variants inside the reviewed files aren't normalized
///   duplicates, so a reviewed `dag-run` beside a reviewed `dagrun`
///   still prints as two entries. A learned row a reviewed entry
///   covers, punctuation aside, stays out as it did and now says so,
///   while mentions of its spelling alias to the reviewed key above.
/// - **A moved dependency stays out, and prose can't push past the
///   budget.** Moved rows and their dependents used to arrive as if
///   they were known, while a cycle now arrives whole instead of
///   whichever half ranking happened to keep.
///   Prose files keep their place and count whole before terms are
///   selected, so a README after a glossary no longer gets cut away by
///   terms that filled the budget first; where prose alone exceeds the
///   budget it's cut, note included inside the budget, and no term
///   enters. A glossary heading also carries its file's real name where
///   the single-file path hard-coded one, a file that kept no terms
///   leaves no empty heading behind, and the omitted-to-fit note covers
///   every shape where it fits rather than one glossary file alone.
///
/// Ranking otherwise keeps its old shape: window occurrences, then term,
/// a total order over the same inputs. Unknown-term tallies don't join
/// it, because production never passed any and giving them weight would
/// be a ranking change hiding inside a move. Zero-occurrence reviewed
/// terms fill only room that's left after the capped in-window and
/// learned phases, while learned rows still need the window to use them
/// before they're considered on their own. A dependency can still
/// arrive with no window hit at all in any phase, because a closure
/// has to arrive whole, and a zero-occurrence reviewed term's closure
/// arrives whole in the backfill for the same reason. Prose wins
/// outright in this shape: an operator picks the files, so a README
/// that fits counts whole before any term and can leave the glossary
/// almost nothing, which is a policy to watch rather than a bug. An
/// empty prose file still prints its heading and the warm-up header, as
/// it did before the move.
#[must_use]
pub fn assemble_warmup(
    files: &[WarmupFile],
    definitions: &[Definition],
    window: &str,
    max_chars: usize,
    files_fingerprint: u64,
) -> Warmup {
    let reviewed: Vec<&Definition> = definitions
        .iter()
        .filter(|held| held.origin == Origin::Reviewed)
        .collect();
    let mut held_by_key: BTreeMap<TermKey, Definition> = BTreeMap::new();
    for held in &reviewed {
        held_by_key
            .entry(normalize(&held.term))
            .or_insert_with(|| (*held).clone());
    }
    // Reviewed wins over the same words however the punctuation stands,
    // which is wider than the normalized key: `dag-run` reviewed keeps a
    // learned `dagrun` out, exactly as the warm-up always read it. The
    // shadowed spelling still aliases below, though, so a definition
    // naming it keeps its dependency on the reviewed entry instead of
    // losing the edge with the row. An exact normalized match wins over
    // a punctuation variant, and the first reviewed entry wins within
    // either kind, as it does across files.
    let mut shadowed: Vec<OmittedTerm> = Vec::new();
    let mut aliases: Vec<(Definition, TermKey)> = Vec::new();
    for held in definitions
        .iter()
        .filter(|held| held.origin == Origin::Learned)
    {
        let hits = occurrences(window, &held.term, held.case_sensitive);
        let covering = reviewed
            .iter()
            .find(|other| normalize(&other.term) == normalize(&held.term))
            .or_else(|| {
                reviewed
                    .iter()
                    .find(|other| alphanumeric(&other.term) == alphanumeric(&held.term))
            });
        if let Some(covering) = covering {
            aliases.push((held.clone(), normalize(&covering.term)));
            if hits > 0 {
                shadowed.push(OmittedTerm {
                    term: held.term.clone(),
                    origin: Origin::Learned,
                    occurrences: hits,
                    reason: OmissionReason::ReviewedWins,
                });
            }
            continue;
        }
        held_by_key
            .entry(normalize(&held.term))
            .or_insert_with(|| held.clone());
    }
    let hits: BTreeMap<TermKey, usize> = held_by_key
        .iter()
        .map(|(key, held)| {
            (
                key.clone(),
                occurrences(window, &held.term, held.case_sensitive),
            )
        })
        .collect();
    let mut segments: Vec<Segment> = Vec::new();
    let mut entries_of: Vec<Vec<TermKey>> = Vec::new();
    for file in files {
        let entries = crate::glossary::parse_glossary(&file.text);
        entries_of.push(entries.iter().map(|entry| normalize(&entry.term)).collect());
        segments.push(if entries.is_empty() {
            Segment::Prose {
                name: file.name.clone(),
                text: file.text.trim_end().to_owned(),
            }
        } else {
            Segment::Glossary {
                name: file.name.clone(),
            }
        });
    }
    let mut segment_of: BTreeMap<TermKey, usize> = BTreeMap::new();
    for (key, held) in &held_by_key {
        if held.origin != Origin::Reviewed {
            continue;
        }
        if let Some(index) = entries_of.iter().position(|keys| keys.contains(key)) {
            segment_of.insert(key.clone(), index);
        }
    }
    // A reviewed term no file claims can only mean the files moved
    // between the snapshot and this read, or a caller supplied
    // definitions without files. It still renders, under the name the
    // single-file path used to hard-code, rather than vanishing.
    if held_by_key
        .iter()
        .any(|(key, held)| held.origin == Origin::Reviewed && !segment_of.contains_key(key))
    {
        let index = segments.len();
        segments.push(Segment::Glossary {
            name: "discuss-glossary.md".to_owned(),
        });
        for (key, held) in &held_by_key {
            if held.origin == Origin::Reviewed {
                segment_of.entry(key.clone()).or_insert(index);
            }
        }
    }
    let assembly = Assembly {
        segments,
        definitions: held_by_key,
        segment_of,
        hits,
    };

    let reviewed_seeds = assembly.ranked(
        assembly
            .definitions
            .iter()
            .filter(|(_, held)| held.origin == Origin::Reviewed)
            .map(|(key, _)| key.clone())
            .collect(),
    );
    let learned_seeds = assembly.ranked(
        assembly
            .definitions
            .iter()
            .filter(|(key, held)| {
                held.origin == Origin::Learned && assembly.hits.get(*key).copied().unwrap_or(0) > 0
            })
            .map(|(key, _)| key.clone())
            .collect(),
    );
    let every_key: Vec<TermKey> = assembly.definitions.keys().cloned().collect();
    let closed = closure(&assembly.definitions, &BTreeMap::new(), &every_key);
    let mut depends_on: BTreeMap<TermKey, Vec<TermKey>> = BTreeMap::new();
    for edge in &closed.edges {
        depends_on
            .entry(edge.from.clone())
            .or_default()
            .push(edge.to.clone());
    }
    // Alias every mention of a shadowed learned spelling to the reviewed
    // key covering it. Only sourced definitions name dependencies, as in
    // the resolver's own walk, and naming your own covering entry isn't a
    // dependency. The shadowed row's source and gloss don't ride along:
    // a moved `dagrun` can't keep alpha out where `dag-run` stands, and a
    // sourced one defined by alpha can't make `dag-run` lean on alpha.
    for (key, held) in &assembly.definitions {
        if !held.sourced {
            continue;
        }
        for (shadowed, target) in &aliases {
            let named = held
                .dependencies
                .iter()
                .any(|dep| normalize(dep) == normalize(&shadowed.term));
            if target == key
                || (!named
                    && occurrences(&held.definition, &shadowed.term, shadowed.case_sensitive) == 0)
            {
                continue;
            }
            let edges = depends_on.entry(key.clone()).or_default();
            // The shadowed spelling itself leaves with the alias: an
            // answer that named it outright (`#3455`) put its key in
            // the closure, and no definition stands under that key
            // here, so keeping it would drop the term the reviewed
            // entry was meant to close.
            edges.retain(|edge| *edge != normalize(&shadowed.term));
            if !edges.contains(target) {
                edges.push(target.clone());
            }
        }
    }
    let mut closures: BTreeMap<TermKey, BTreeSet<TermKey>> = BTreeMap::new();
    for seed in reviewed_seeds.iter().chain(&learned_seeds) {
        let mut whole = BTreeSet::new();
        let mut waiting = vec![seed.clone()];
        while let Some(key) = waiting.pop() {
            if whole.insert(key.clone()) {
                waiting.extend(depends_on.get(&key).cloned().unwrap_or_default());
            }
        }
        // Known is sourced all the way down, cycle or not. Checking the
        // set itself matters, because the resolver lets a cycle beat a
        // missing dependency in a node's status, and a moved row must
        // not ride in behind a circle.
        if whole.iter().all(|key| {
            assembly
                .definitions
                .get(key)
                .is_some_and(|held| held.sourced)
        }) {
            closures.insert(seed.clone(), whole);
        }
    }
    let base = assembly.render(&BTreeSet::new());
    let mut kept: BTreeSet<TermKey> = BTreeSet::new();
    if max_chars > 0 && base.chars().count() <= max_chars {
        if learned_seeds.is_empty() {
            assembly.take(&mut kept, &reviewed_seeds, &closures, max_chars);
        } else {
            // Ranking already puts every in-window seed ahead of the
            // zero-occurrence tail. Splitting them keeps that tail out of
            // the capped phase outright: greedy filling there would let
            // filler spend the room a big in-window or learned closure
            // needed, and backfill can't evict what it took.
            let (in_window, zero_tail): (Vec<TermKey>, Vec<TermKey>) = reviewed_seeds
                .iter()
                .cloned()
                .partition(|seed| assembly.hits.get(seed).copied().unwrap_or(0) > 0);
            assembly.take(
                &mut kept,
                &in_window,
                &closures,
                max_chars.saturating_mul(2) / 3,
            );
            assembly.take(&mut kept, &learned_seeds, &closures, max_chars);
            if learned_seeds.iter().any(|seed| kept.contains(seed)) {
                assembly.take(&mut kept, &in_window, &closures, max_chars);
                assembly.take(&mut kept, &zero_tail, &closures, max_chars);
            } else {
                // Nothing learned arrived, by its own seed or another
                // term's closure, so the reservation goes back whole
                // instead of leaving the reviewed selection a capped
                // one with a smaller term where a larger would have fit.
                kept.clear();
                assembly.take(&mut kept, &reviewed_seeds, &closures, max_chars);
            }
        }
    }

    let omit = |key: &TermKey| -> OmittedTerm {
        let held = &assembly.definitions[key];
        let reason = if closures.contains_key(key) {
            OmissionReason::Budget
        } else if !held.sourced {
            OmissionReason::InaccessibleSource
        } else {
            OmissionReason::MissingDependency
        };
        OmittedTerm {
            term: held.term.clone(),
            origin: held.origin,
            occurrences: assembly.hits.get(key).copied().unwrap_or(0),
            reason,
        }
    };
    let mut omitted: Vec<OmittedTerm> = reviewed_seeds
        .iter()
        .filter(|seed| !kept.contains(*seed))
        .map(omit)
        .collect();
    let mut learned_omitted: Vec<OmittedTerm> = learned_seeds
        .iter()
        .filter(|seed| !kept.contains(*seed))
        .map(omit)
        .chain(shadowed)
        .collect();
    learned_omitted.sort_by_key(|held| rank(held.occurrences, &held.term));
    omitted.extend(learned_omitted);

    let text = if max_chars == 0 {
        String::new()
    } else if base.chars().count() > max_chars {
        cut_to_budget(&base, max_chars)
    } else {
        let mut text = assembly.render(&kept);
        let dropped = omitted
            .iter()
            .filter(|held| held.reason == OmissionReason::Budget)
            .count();
        if dropped > 0 && !text.is_empty() {
            // The note never displaces a term: selection already spent
            // what it could, and the note only joins where it fits.
            let note = format!("\n[glossary: {dropped} term(s) omitted to fit budget]");
            if text.chars().count() + note.chars().count() <= max_chars {
                text.push_str(&note);
            }
        }
        text
    };
    let kept = assembly
        .ranked(kept.into_iter().collect())
        .into_iter()
        .map(|key| WarmupTerm {
            term: assembly.definitions[&key].term.clone(),
            origin: assembly.definitions[&key].origin,
            occurrences: assembly.hits.get(&key).copied().unwrap_or(0),
        })
        .collect();
    Warmup {
        fingerprint: selection_fingerprint(files_fingerprint, &text),
        text,
        kept,
        omitted,
    }
}

/// Fingerprint of a selection: file fingerprint combined with the text hash.
///
/// Mixing in the assembled text means any edit that changes what Discuss
/// sees changes the fingerprint, even at the same file length and
/// modification instant, and a learned row entering or leaving the
/// selection moves it for the same reason.
#[must_use]
pub fn selection_fingerprint(files_fingerprint: u64, text: &str) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    files_fingerprint.hash(&mut hasher);
    text.hash(&mut hasher);
    hasher.finish()
}

/// A fingerprint of the warm-up files as they stand: path, modification
/// time, and length per file (an unreadable file fingerprints as absent),
/// hashed so a log line can name which warm-up a run used without
/// printing it.
#[must_use]
pub fn warmup_fingerprint(paths: &[String]) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    for path in paths {
        path.hash(&mut hasher);
        match std::fs::metadata(path) {
            Ok(meta) => {
                meta.len().hash(&mut hasher);
                meta.modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis())
                    .unwrap_or(0)
                    .hash(&mut hasher);
            }
            Err(_) => 0u8.hash(&mut hasher),
        }
    }
    hasher.finish()
}

/// The warm-up for one window from definitions a caller already
/// snapshotted.
///
/// Daily calls this with the snapshot it hands the understanding metric,
/// so the warm-up and the metric can't disagree about a source that
/// moved between two reads of the same glossary. The files are still
/// read here for their prose, headings and fingerprint. A file that
/// cannot be read is left out with a warning, never an error: warm-up is
/// an aid, not a gate.
#[must_use]
pub fn discuss_warmup_from(
    state: &AppState,
    channel_id: &str,
    window: &str,
    definitions: &[Definition],
) -> Warmup {
    let label = state
        .channel(channel_id)
        .map(|channel| channel.label)
        .unwrap_or_default();
    let paths = crate::catchup::select_warmup_files(&state.config.summaries, channel_id, &label);
    let files_fingerprint = warmup_fingerprint(&paths);
    let mut files: Vec<WarmupFile> = Vec::new();
    for path in &paths {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let name = std::path::Path::new(path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.clone());
                files.push(WarmupFile { name, text });
            }
            Err(error) => {
                tracing::warn!(path = %path, error = %error, "discuss warm-up file unreadable, left out");
            }
        }
    }
    assemble_warmup(
        &files,
        definitions,
        window,
        state.config.summaries.catchup_warmup_max_chars,
        files_fingerprint,
    )
}

/// The warm-up one summary call carries: this channel's reviewed
/// glossary files, plus learned definitions where the caller admits them.
///
/// `#2156` kept learned entries popover-only at first. The daily cycle
/// exists so the summarizer knows a term next time, though, so naming a
/// daily channel opens this path too; which channels those are stays the
/// caller's policy, and `include_learned` is its answer. Where learned
/// entries aren't admitted they aren't even read, so a manual summary on
/// an ordinary channel doesn't pay a source check per learned row for
/// definitions it couldn't show anyway. A daily channel's manual summary
/// does pay it now, one blocking cache lookup per learned row, plus
/// assembly scanning the window per term. The review measured 400
/// learned rows against a 192k-char window at about 54 ms for assembly
/// alone, which a model call dwarfs today; the cost grows with both the
/// store and the window, so it won't stay free forever.
pub async fn discuss_warmup(
    state: &AppState,
    channel_id: &str,
    window: &str,
    include_learned: bool,
) -> Warmup {
    let definitions = if include_learned {
        crate::glossary_resolver::snapshot(state, channel_id)
            .await
            .definitions()
    } else {
        crate::glossary_resolver::reviewed_entries(state, Some(channel_id))
            .into_iter()
            .map(|entry| Definition {
                term: entry.term,
                definition: entry.definition,
                origin: Origin::Reviewed,
                sourced: true,
                case_sensitive: entry.case_sensitive,
                source: None,
                dependencies: Vec::new(),
            })
            .collect()
    };
    discuss_warmup_from(state, channel_id, window, &definitions)
}

/// Whether the operator asserts this channel's bridge configures
/// the system sender class (`#3454`). Patterns match the id or the
/// configured label, as Daily's own channels do.
#[must_use]
pub fn sender_class_configured(state: &AppState, channel: &ChannelInfo) -> bool {
    state
        .config
        .summaries
        .daily_definition_request_channels
        .iter()
        .any(|pattern| {
            crate::catchup::channel_pattern_matches(pattern, channel.id.as_str())
                || crate::catchup::channel_pattern_matches(pattern, &channel.label)
        })
}

/// Seed attempt records from the flat asked list an older build kept,
/// and keep the two in step afterwards.
///
/// A term on that list was asked once, at a time nobody recorded. It
/// counts as one attempt with no time, so a term that recurs may be
/// asked once more under the envelope loop and then stops, exactly as
/// a term asked here would.
fn ensure_attempts(glossary: &mut ChannelGlossary) {
    for norm in glossary.asked_terms.clone() {
        if !glossary
            .definition_attempts
            .iter()
            .any(|held| held.normalized == norm)
        {
            glossary
                .definition_attempts
                .push(crate::definition_requests::TermAttempt {
                    term: norm.clone(),
                    normalized: norm,
                    attempts: 1,
                    last_asked_ms: 0,
                    verdict: None,
                    last_answered_ms: None,
                });
        }
    }
    evict_attempts(glossary);
}

/// Empty attempt records one channel keeps, meaning records that
/// carry neither a spent attempt nor a verdict. Everything else
/// grows with the terms a deployment has genuinely asked about, the
/// way terminal records and the flat list already did, because a
/// bound on those made "nothing nags forever" a lie at a slower pace
/// rather than a bound: sparing only terminal records still evicted
/// an `unknown` at one attempt, and a term that recurs rarely got
/// evicted between its first and second ask every time, returned
/// with no record, and was asked as attempt one indefinitely. Five
/// hundred fill in well under a year at the default cap, so that
/// wasn't a corner anybody had to work to reach, and the cap bought
/// no size protection worth the hole. A refunded ask is the one
/// record nothing rests on, since the agent never saw it.
const MAX_EMPTY_ATTEMPT_RECORDS: usize = 500;

fn empty_attempt(held: &crate::definition_requests::TermAttempt) -> bool {
    held.attempts == 0 && held.verdict.is_none()
}

/// Bound the empty records, evicting each term from the flat list and
/// the attempt records together. The two lists used to evict
/// independently, so `ensure_attempts` could reseed a term whose
/// record had gone while its flat entry stayed — verdict-free at one
/// attempt, which would now be an attempt nobody spent standing
/// forever.
fn evict_attempts(glossary: &mut ChannelGlossary) {
    while glossary
        .definition_attempts
        .iter()
        .filter(|held| empty_attempt(held))
        .count()
        > MAX_EMPTY_ATTEMPT_RECORDS
    {
        let Some(at) = glossary.definition_attempts.iter().position(empty_attempt) else {
            return;
        };
        let gone = glossary.definition_attempts.remove(at);
        glossary.asked_terms.retain(|norm| *norm != gone.normalized);
    }
}

fn attempt_mut<'a>(
    glossary: &'a mut ChannelGlossary,
    term: &str,
) -> &'a mut crate::definition_requests::TermAttempt {
    let norm = normalize(term);
    // A touched record moves to the back of both lists, so a term
    // that's asked or answered again isn't the next one evicted for
    // the crime of having been met early.
    if let Some(at) = glossary.asked_terms.iter().position(|held| *held == norm) {
        glossary.asked_terms.remove(at);
    }
    glossary.asked_terms.push(norm.clone());
    match glossary
        .definition_attempts
        .iter()
        .position(|held| held.normalized == norm)
    {
        Some(at) => {
            let held = glossary.definition_attempts.remove(at);
            glossary.definition_attempts.push(held);
        }
        None => glossary
            .definition_attempts
            .push(crate::definition_requests::TermAttempt {
                term: term.to_owned(),
                normalized: norm.clone(),
                attempts: 0,
                last_asked_ms: 0,
                verdict: None,
                last_answered_ms: None,
            }),
    }
    evict_attempts(glossary);
    glossary
        .definition_attempts
        .iter_mut()
        .find(|held| held.normalized == norm)
        .expect("the touched record stands at the back")
}

/// Why no envelope may post in this channel right now, where the
/// answer doesn't need a provider call to know.
///
/// Every independent condition stands here together — the switch, a
/// configured sender class, a writable channel, a classable thread —
/// because they're a day apart otherwise: an operator who fixes the
/// first shouldn't learn about the second tomorrow. Checking the
/// thread's provider half before a new intent is filed keeps a Google
/// Chat channel from accumulating batches no bridge could ever admit,
/// while a store that can't record a root still surfaces later, with
/// the intent standing.
fn asking_refusals(
    state: &AppState,
    channel: &ChannelInfo,
    host: &Host<'_>,
) -> Vec<UnattemptedReason> {
    let mut reasons = Vec::new();
    if !host.asking {
        reasons.push(UnattemptedReason::AskingDisabled);
    }
    if !sender_class_configured(state, channel) {
        reasons.push(UnattemptedReason::SenderClassNotConfigured);
    }
    if !channel.writable {
        reasons.push(UnattemptedReason::ChannelNotWritable);
    }
    if crate::definition_requests::bridge_kind(state, channel).is_none()
        || !crate::definition_requests::valid_resource(channel.id.as_str())
    {
        reasons.push(UnattemptedReason::ThreadNotClassable);
    }
    reasons
}

/// The primary refusal, which is what a per-term receipt names. The
/// channel-level list beside it carries every independent condition.
fn asking_refusal(
    state: &AppState,
    channel: &ChannelInfo,
    host: &Host<'_>,
) -> Option<UnattemptedReason> {
    asking_refusals(state, channel, host).first().copied()
}

struct Driven {
    posted: usize,
    /// Terms the split removed because they fit no envelope. Their
    /// attempts are already refunded here, for both callers.
    too_large: Vec<String>,
    /// Every term still unposted, with its own reason, so a partial
    /// batch's receipt doesn't call posted terms refused.
    deferred: Vec<UnattemptedTerm>,
}

/// Give one term its attempt back: the agent never saw the ask.
fn refund_attempt(glossary: &mut ChannelGlossary, term: &str) {
    let record = attempt_mut(glossary, term);
    record.attempts = record.attempts.saturating_sub(1);
}

/// The terms of `request` no posted envelope carries, under `reason`.
fn defer_unposted(
    request: &crate::definition_requests::PendingDefinitionRequest,
    reason: UnattemptedReason,
) -> Vec<UnattemptedTerm> {
    request
        .terms
        .iter()
        .filter(|term| {
            !request
                .post_for(&term.correlation_id)
                .is_some_and(|post| post.posted)
        })
        .map(|term| UnattemptedTerm {
            term: term.term.clone(),
            key: String::new(),
            reason,
        })
        .collect()
}

/// The pieces every envelope of `request` shares, naming `thread_id`
/// in the channel's namespace.
fn batch_base(
    channel: &ChannelInfo,
    request: &crate::definition_requests::PendingDefinitionRequest,
    thread_id: &str,
) -> crate::definition_requests::BatchBase {
    crate::definition_requests::BatchBase {
        stem: crate::definition_requests::stem(
            "daily-glossary",
            channel.id.as_str(),
            &request.asked_ms.to_string(),
        ),
        channel_id: channel.id.as_str().to_owned(),
        thread_id: crate::definition_requests::bridge_thread(channel.id.as_str(), thread_id),
        week: request.week.clone(),
        resolver_version: crate::glossary_lookup_log::ENGINE.to_owned(),
        extractor_version: crate::understanding::EXTRACTOR.to_owned(),
    }
}

/// A thread id shaped like the one this provider will answer with,
/// for the probe split before a root exists.
///
/// Length on the wire is the whole question, and nineteen zeros
/// answered it for neither provider. A Slack thread is its root's
/// timestamp, whose dot travels as a six-character escape, so the
/// real id renders longer than nineteen zeros and a borderline term
/// could slip past the probe to a root the exact split then left
/// empty. Counting characters instead of wire bytes makes the same
/// placeholder look conservative, which is how the comment came to
/// claim both directions at once. These shapes render exactly as long
/// as an id minted today does. They won't forever — a Discord
/// snowflake gains its twentieth digit around 2090 and a Slack
/// timestamp its eleventh second digit much later — and from then a
/// term within a byte of the cap slips to a root again, while the
/// exact split after it still decides what posts.
fn probe_thread_id(kind: crate::definition_requests::BridgeKind) -> &'static str {
    match kind {
        crate::definition_requests::BridgeKind::Slack => "0000000000.000000",
        crate::definition_requests::BridgeKind::Discord => "0000000000000000000",
    }
}

/// Take one standing batch as far as it can go: its weekly thread
/// ensured and recorded, its terms split at the provider's cap, the
/// split filed, and only then its envelopes posted, each saved as it
/// lands and all inside the day's envelope budget.
async fn drive_request(
    state: &AppState,
    channel: &ChannelInfo,
    glossary: &mut ChannelGlossary,
    index: usize,
    now_ms: i64,
    learning: Option<&LearningReceipt>,
    host: &mut Host<'_>,
) -> Driven {
    let mut driven = Driven {
        posted: 0,
        too_large: Vec::new(),
        deferred: Vec::new(),
    };
    if crate::definition_requests::envelopes_remaining(
        &glossary.envelope_ledger,
        state.config.summaries.daily_definition_request_envelopes,
        host.clock.now_ms(),
    ) == 0
    {
        // No root either: a week whose budget older work spent
        // shouldn't gain a thread announcing an ask that didn't post.
        driven.deferred = defer_unposted(
            &glossary.pending_requests[index],
            UnattemptedReason::BridgeDailyCap,
        );
        return driven;
    }
    let probe = (glossary.pending_requests[index].posts.is_empty()
        && glossary.pending_requests[index].thread_id.is_none())
    .then(|| crate::definition_requests::bridge_kind(state, channel))
    .flatten();
    if let Some(kind) = probe {
        // A probe split before the root. The envelope names its
        // thread, so the split can't be exact yet, but a placeholder
        // shaped like this provider's own id settles whether anything
        // can post at all, and the common lone-too-large week posts
        // nothing. A week whose thread already stands in the store
        // reaches this too, since the request doesn't know the id
        // until `ensure_thread` reads it, so a placeholder longer
        // than the real id wouldn't just save a root: it would drop
        // and refund a term that would have fit the thread that's
        // already there.
        let request = &glossary.pending_requests[index];
        let base = batch_base(channel, request, probe_thread_id(kind));
        let limit = state.chat.post_limit(&channel.id);
        let (posts, _) = crate::definition_requests::split_batch(&base, &request.terms, &limit);
        if posts.is_empty() {
            driven.too_large = request.terms.iter().map(|term| term.term.clone()).collect();
            glossary.pending_requests[index].terms.clear();
            for term in driven.too_large.clone() {
                refund_attempt(glossary, &term);
            }
            if let Err(why) = (host.persist)(glossary, learning) {
                tracing::error!(channel = %channel.id, why = %why, "daily glossary receipt save failed");
            }
            return driven;
        }
    }
    let thread_id = {
        let request = &mut glossary.pending_requests[index];
        match crate::definition_requests::ensure_thread(state, channel, request).await {
            Ok(thread_id) => thread_id,
            Err(crate::definition_requests::PostRefusal::ThreadNotClassable(why)) => {
                note_failure(state, glossary, why);
                // A root may have posted while its record failed. The
                // thread id it taught us reaches disk before we return,
                // or the next run would open a second root beside it.
                if let Err(why) = (host.persist)(glossary, learning) {
                    tracing::error!(channel = %channel.id, why = %why, "daily glossary receipt save failed");
                }
                driven.deferred = defer_unposted(
                    &glossary.pending_requests[index],
                    UnattemptedReason::ThreadNotClassable,
                );
                return driven;
            }
            Err(crate::definition_requests::PostRefusal::Failed(why)) => {
                note_failure(
                    state,
                    glossary,
                    format!("opening the weekly definition thread failed; intent stands: {why}"),
                );
                if let Err(why) = (host.persist)(glossary, learning) {
                    tracing::error!(channel = %channel.id, why = %why, "daily glossary receipt save failed");
                }
                driven.deferred = defer_unposted(
                    &glossary.pending_requests[index],
                    UnattemptedReason::QuestionNotPosted,
                );
                return driven;
            }
        }
    };
    if glossary.pending_requests[index].posts.is_empty() {
        let request = &glossary.pending_requests[index];
        let base = batch_base(channel, request, &thread_id);
        let limit = state.chat.post_limit(&channel.id);
        let (posts, too_large) =
            crate::definition_requests::split_batch(&base, &request.terms, &limit);
        driven.too_large = too_large.iter().map(|term| term.term.clone()).collect();
        let norms: Vec<&str> = too_large
            .iter()
            .map(|term| term.normalized.as_str())
            .collect();
        let request = &mut glossary.pending_requests[index];
        request
            .terms
            .retain(|term| !norms.contains(&term.normalized.as_str()));
        // The envelopes may carry fewer sources than the intent did,
        // where the cap made a term shed some. The standing terms
        // follow the envelopes, so the record says what was asked.
        if !posts.is_empty() {
            request.terms = posts
                .iter()
                .flat_map(|post| post.terms.iter().cloned())
                .collect();
        }
        request.posts = posts
            .into_iter()
            .map(|envelope| crate::definition_requests::PendingPost {
                envelope,
                posted: false,
                message_id: None,
                posted_ms: None,
                budget_charged: false,
            })
            .collect();
    }
    // A term that can't fit any envelope shouldn't spend an ask on
    // it, whichever caller drove the batch. The refund lives here
    // because the pending path used to file a receipt line and keep
    // the attempt.
    for term in driven.too_large.clone() {
        refund_attempt(glossary, &term);
    }
    // The thread and the exact envelopes reach disk before any of them
    // posts. A crash after this retries the same bytes — reconciled
    // against the thread first, since the posting key's window is only
    // a day — never a rebuilt batch the bridge would read as new work.
    if let Err(why) = (host.persist)(glossary, learning) {
        note_failure(
            state,
            glossary,
            format!("glossary intent wasn't filed: {why}"),
        );
        driven.deferred = defer_unposted(
            &glossary.pending_requests[index],
            UnattemptedReason::IntentNotFiled,
        );
        return driven;
    }
    if glossary.pending_requests[index].posts.is_empty() {
        return driven;
    }
    // The request and the ledger travel as copies so the save after
    // each landed envelope can file the whole glossary beside them,
    // the day's charge in the same write as the post it paid for.
    let mut request = glossary.pending_requests[index].clone();
    let mut ledger = glossary.envelope_ledger.clone();
    let report = {
        let persist = &mut *host.persist;
        let mut save =
            |held: &crate::definition_requests::PendingDefinitionRequest,
             ledger: &crate::definition_requests::EnvelopeLedger| {
                glossary.pending_requests[index] = held.clone();
                glossary.envelope_ledger = ledger.clone();
                persist(glossary, learning)
            };
        crate::definition_requests::post_batch(
            state,
            channel,
            &mut request,
            now_ms,
            host.clock,
            state.config.summaries.daily_definition_request_envelopes,
            &mut ledger,
            &mut save,
        )
        .await
    };
    glossary.pending_requests[index] = request;
    glossary.envelope_ledger = ledger;
    driven.posted = report.posted;
    driven.deferred = report
        .deferred
        .iter()
        .filter_map(|(correlation, why)| {
            glossary.pending_requests[index]
                .terms
                .iter()
                .find(|term| term.correlation_id == *correlation)
                .map(|term| UnattemptedTerm {
                    term: term.term.clone(),
                    key: String::new(),
                    reason: match why {
                        crate::definition_requests::PostDeferral::TooLarge => {
                            UnattemptedReason::EnvelopeTooLarge
                        }
                        crate::definition_requests::PostDeferral::InvalidEnvelope => {
                            UnattemptedReason::InvalidEnvelope
                        }
                        crate::definition_requests::PostDeferral::EnvelopeBudget => {
                            UnattemptedReason::BridgeDailyCap
                        }
                        crate::definition_requests::PostDeferral::NotPosted => {
                            UnattemptedReason::QuestionNotPosted
                        }
                    },
                })
        })
        .collect();
    match report.failure {
        None => {}
        Some(crate::definition_requests::PostRefusal::ThreadNotClassable(why)) => {
            note_failure(state, glossary, why);
            for held in &mut driven.deferred {
                held.reason = UnattemptedReason::ThreadNotClassable;
            }
        }
        Some(crate::definition_requests::PostRefusal::Failed(why)) => {
            note_failure(
                state,
                glossary,
                format!("asking the coding agent failed; intent stands: {why}"),
            );
        }
    }
    if let Err(why) = (host.persist)(glossary, learning) {
        tracing::error!(channel = %channel.id, why = %why, "daily glossary receipt save failed");
    }
    driven
}

/// A prose intent an older build never posted, as an envelope batch.
///
/// The terms were already counted as asked, so the batch carries that
/// attempt rather than minting a second one for the same ask. Its
/// sources are the one message the prose question would have replied
/// to, where the cache still holds it and it names the term; anything
/// wider would be evidence nobody retrieved.
async fn convert_prose_intent(
    state: &AppState,
    channel: &ChannelInfo,
    glossary: &mut ChannelGlossary,
    pending: PendingQuestion,
) {
    let week = crate::definition_requests::week_of(state, pending.asked_ms);
    let stem = crate::definition_requests::stem(
        "daily-glossary",
        channel.id.as_str(),
        &pending.asked_ms.to_string(),
    );
    let reply = match &pending.reply_to {
        Some(id) => {
            state
                .message_cache
                .held_message(&channel.id, &crate::model::MessageId(id.clone()))
                .await
        }
        None => None,
    };
    let mut terms = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for raw in &pending.terms {
        // A restored intent can hold a tabbed term or a duplicate the
        // bridge refuses whole. What doesn't clean doesn't travel.
        let Some(term) = crate::definition_requests::wire_term(raw) else {
            continue;
        };
        if !seen.insert(normalize(&term)) {
            continue;
        }
        let index = terms.len();
        // The ask's time is known here, so the record stops carrying
        // the zero `ensure_attempts` seeded it with.
        let record = attempt_mut(glossary, &term);
        record.attempts = record.attempts.max(1);
        record.last_asked_ms = record.last_asked_ms.max(pending.asked_ms);
        let attempt = record.attempts;
        let sources = reply
            .as_ref()
            .filter(|message| {
                crate::glossary_query::bounded_contains(
                    &crate::glossary_query::match_fold(&message.content),
                    &crate::glossary_query::match_fold(&term),
                )
            })
            .and_then(|message| {
                crate::definition_requests::source_of(state, message, &term, &message.content)
            })
            .into_iter()
            .collect();
        terms.push(crate::definition_requests::DefinitionTerm {
            normalized: normalize(&term),
            term,
            correlation_id: format!("{stem}-t{}", index + 1),
            attempt,
            met_on: crate::definition_requests::date_of(state, pending.asked_ms),
            period: crate::definition_requests::DefinitionPeriod {
                from: crate::clock::iso_from_ms(
                    pending.asked_ms.saturating_sub(24 * 60 * 60 * 1_000),
                ),
                until: crate::clock::iso_from_ms(pending.asked_ms),
            },
            scope: crate::definition_requests::DefinitionScope {
                channel_id: channel.id.as_str().to_owned(),
                thread_id: None,
            },
            dangling_reason: crate::definition_requests::DanglingReason::NoDefinition,
            dependencies_tried: Vec::new(),
            sources,
        });
    }
    if terms.is_empty() {
        return;
    }
    glossary
        .pending_requests
        .push(crate::definition_requests::PendingDefinitionRequest {
            week,
            thread_id: None,
            root_message_id: None,
            asked_ms: pending.asked_ms,
            terms,
            posts: Vec::new(),
            examined_prose: BTreeMap::new(),
        });
}

/// Whether a held learned definition already settles `term`: a row
/// whose closure grounds. A linked row that still dangles doesn't,
/// because that dangling row is often why the term was asked. A
/// reviewed term isn't settled here either (`#3456`): its thread is
/// read whole, so an answer that lost the race to the reviewed file
/// stands as a proposal a person decides instead of vanishing, and a
/// proven thread with no unread candidate settles it then.
fn settled_by_holdings(held: &crate::glossary_resolver::DefinitionSnapshot, term: &str) -> bool {
    let key = normalize(term);
    if !held
        .learned
        .iter()
        .any(|row| row.source_still_links && row.row.norm == key)
    {
        return false;
    }
    let closed = closure(&held.by_key(), &BTreeMap::new(), std::slice::from_ref(&key));
    closed
        .nodes
        .get(&key)
        .is_some_and(|node| node.status == crate::glossary_resolver::Status::Grounded)
}

/// File one accepted envelope answer in the receipt and the attempt
/// record, its own posting time included.
fn record_answer(
    receipt: &mut PendingReceipt,
    glossary: &mut ChannelGlossary,
    term: &crate::definition_requests::DefinitionTerm,
    answer: crate::definition_requests::AcceptedAnswer,
) {
    receipt.verdicts.push(VerdictRecord {
        term: term.term.clone(),
        verdict: answer.verdict,
    });
    let record = attempt_mut(glossary, &term.term);
    // Eviction can't drop a spent attempt any more, but a state an
    // older build wrote may still hold a standing batch whose record
    // it did drop, and `attempt_mut` recreates that one at zero. The
    // envelope knows which ask this was, so the record gets at least
    // that number back; otherwise an `unknown` would earn two fresh
    // asks beyond the one it just spent.
    record.attempts = record.attempts.max(term.attempt);
    record.term.clone_from(&term.term);
    record.verdict = Some(answer.verdict);
    record.last_answered_ms = Some(answer.answered_ms);
    if answer.definition.is_some() {
        receipt.learned.push(term.term.clone());
        if !glossary.learned_terms.contains(&term.term) {
            glossary.learned_terms.push(term.term.clone());
        }
    } else if answer.verdict == crate::definition_requests::AnswerVerdict::Defined {
        // A reviewed entry landed first, so the answer stands as a
        // proposal and the term is settled.
        receipt.settled.push(term.term.clone());
    }
}

/// Read standing requests' answers before the summary, so a definition
/// the coding agent already gave can warm it up.
///
/// Batches stand side by side and each is read in the thread it was
/// asked in, which is what lets a request survive its week: a run in
/// a later week still opens the earlier thread, and a late answer
/// counts. Fence scans and settled checks run free for every standing
/// term, because charging the cap for a cache walk and a string scan
/// let one unanswered batch stall learning for 28 days; only prose
/// that goes to a model spends pending's own cap-sized budget, the
/// legacy prose question first and then batches oldest first. A term
/// that budget deferred, or one whose prose candidates the model
/// hasn't read whole, isn't retired or settled — reviewed terms
/// included — however old its batch is, until the absolute bound in
/// [`crate::definition_requests::ABSOLUTE_REQUEST_MS`] leaves no
/// posted term standing. Each batch works per post: posted envelopes
/// read first, then the unposted remainder drives inside the day's
/// envelope budget, and
/// what still hasn't posted inside a week expires with its attempt
/// refunded.
#[allow(clippy::too_many_lines)]
pub async fn pending_replies(
    state: &AppState,
    channel: &ChannelInfo,
    now_ms: i64,
    glossary: &mut ChannelGlossary,
    host: &mut Host<'_>,
) -> PendingReceipt {
    let cap = state.config.summaries.daily_glossary_terms;
    let mut receipt = PendingReceipt {
        // Before any early return: pending runs before the fetch on
        // every due day, so a quiet or empty day still files why
        // nothing may post.
        asking_refusals: asking_refusals(state, channel, host),
        ..PendingReceipt::default()
    };
    ensure_attempts(glossary);
    glossary
        .pending_requests
        .sort_by_key(|request| request.asked_ms);
    let standing: Vec<String> = glossary
        .pending_question
        .iter()
        .flat_map(|pending| pending.terms.iter().cloned())
        .chain(
            glossary
                .pending_requests
                .iter()
                .flat_map(|request| request.terms.iter().map(|term| term.term.clone())),
        )
        .collect();
    if standing.is_empty() {
        glossary
            .pending_requests
            .retain(|request| !request.terms.is_empty());
        return receipt;
    }
    if cap == 0 || !host.asking {
        receipt.unattempted = unattempted(
            &standing,
            if cap == 0 {
                UnattemptedReason::TermCap
            } else {
                UnattemptedReason::AskingDisabled
            },
        );
        return receipt;
    }
    let mut budget = cap;
    let held = crate::glossary_resolver::snapshot(state, channel.id.as_str()).await;

    // The prose question first, where one stands.
    if let Some(pending) = glossary.pending_question.clone() {
        if !pending.posted {
            // Converted whatever its age or the channel's refusals:
            // the envelope loop below judges it per post, expiry and
            // refund included, where this branch used to let an old
            // intent vanish or stand behind a refusal forever.
            glossary.pending_question = None;
            convert_prose_intent(state, channel, glossary, pending).await;
            glossary
                .pending_requests
                .sort_by_key(|request| request.asked_ms);
            if (host.persist)(glossary, None).is_err() {
                // The prose intent is still on disk, so a later run
                // converts it again rather than losing the terms.
                tracing::error!(channel = %channel.id, "converted glossary intent wasn't filed");
            }
        } else {
            // Read first, expire afterwards, key or no key: a
            // deployment down ten days shouldn't throw away an answer
            // given on day two. Terms the prose budget defers stand
            // at the front for the next run rather than expiring
            // unread, and a settled term costs nothing.
            let expired = pending.key.is_empty()
                || now_ms.saturating_sub(pending.asked_ms) >= PENDING_QUESTION_MS;
            let mut deferred: Vec<String> = Vec::new();
            let mut unresolved: Vec<String> = Vec::new();
            for term in &pending.terms {
                let reviewed = held
                    .reviewed
                    .iter()
                    .any(|entry| normalize(&entry.term) == normalize(term));
                if !reviewed
                    && held
                        .learned
                        .iter()
                        .any(|row| row.source_still_links && row.row.norm == normalize(term))
                {
                    receipt.settled.push(term.clone());
                    continue;
                }
                if budget == 0 {
                    receipt.unattempted.push(UnattemptedTerm {
                        term: term.clone(),
                        key: String::new(),
                        reason: UnattemptedReason::TermCap,
                    });
                    deferred.push(term.clone());
                    continue;
                }
                budget -= 1;
                receipt.term_budget_used += 1;
                receipt.extractions += 1;
                let mut spend = Spend::default();
                let answer = crate::glossary_resolver::extract_reply(
                    state,
                    Scope::Read,
                    channel.id.as_str(),
                    term,
                    pending.question_id.as_deref(),
                    pending.asked_ms,
                    crate::glossary_resolver::Budget::reply(),
                    &mut spend,
                )
                .await;
                receipt.spend.add(spend);
                match answer {
                    Ok(Some(_)) if reviewed => {
                        receipt.settled.push(term.clone());
                        let record = attempt_mut(glossary, term);
                        record.verdict = Some(crate::definition_requests::AnswerVerdict::Defined);
                        record.last_answered_ms = Some(now_ms);
                    }
                    Ok(Some(_)) => {
                        receipt.learned.push(term.clone());
                        let record = attempt_mut(glossary, term);
                        record.verdict = Some(crate::definition_requests::AnswerVerdict::Defined);
                        // This path only ever files `Defined`, and the
                        // extractor doesn't hand back the reply's time,
                        // so the run's time is the honest cheap anchor.
                        record.last_answered_ms = Some(now_ms);
                        if !glossary.learned_terms.contains(term) {
                            glossary.learned_terms.push(term.clone());
                        }
                    }
                    Ok(None) if reviewed => receipt.settled.push(term.clone()),
                    Ok(None) if expired => receipt.unattempted.push(UnattemptedTerm {
                        term: term.clone(),
                        key: String::new(),
                        reason: UnattemptedReason::QuestionExpired,
                    }),
                    Ok(None) => unresolved.push(term.clone()),
                    Err(why) => {
                        note_failure(
                            state,
                            glossary,
                            format!("extracting {term:?} from the agent reply failed: {why}"),
                        );
                        if expired {
                            receipt.unattempted.push(UnattemptedTerm {
                                term: term.clone(),
                                key: String::new(),
                                reason: UnattemptedReason::QuestionExpired,
                            });
                        } else {
                            unresolved.push(term.clone());
                        }
                    }
                }
            }
            // Deferred terms first, as they always stood, so the cap
            // rotates instead of re-charging the same terms daily.
            deferred.extend(unresolved);
            glossary.pending_question = if deferred.is_empty() {
                None
            } else {
                Some(PendingQuestion {
                    terms: deferred,
                    ..pending
                })
            };
        }
    }

    // Envelope batches, oldest first, each one read once and worked
    // per post. A mid-batch failure used to mean answers to envelopes
    // that did land were never read, while the batch stood unposted
    // forever and blocked the channel behind it.
    let mut index = 0;
    while index < glossary.pending_requests.len() {
        if glossary.pending_requests[index].terms.is_empty() {
            glossary.pending_requests.remove(index);
            continue;
        }
        let read = match glossary.pending_requests[index].thread_id.clone() {
            Some(thread_id) => {
                let mut spend = Spend::default();
                let read =
                    crate::definition_requests::read_thread(state, channel, &thread_id, &mut spend)
                        .await;
                receipt.spend.add(spend);
                Some(read)
            }
            None => None,
        };
        if let Some(read) = &read {
            // Before reading or reposting anything: an envelope that
            // landed while its saves failed is adopted at its original
            // time, so this run can learn the answer beside it. The
            // adoption and its ledger charge reach disk now, or a
            // crash during the summary would charge the copy again
            // on a later day.
            let adopted = crate::definition_requests::reconcile_posts(
                state,
                channel,
                &mut glossary.pending_requests[index],
                &read.messages,
                host.clock,
                &mut glossary.envelope_ledger,
            );
            if adopted > 0 {
                if let Err(why) = (host.persist)(glossary, None) {
                    tracing::error!(channel = %channel.id, why = %why, "daily glossary receipt save failed");
                }
            }
        }
        let request = glossary.pending_requests[index].clone();
        let mut remaining = Vec::new();
        let mut examined: Vec<(String, Vec<String>)> = Vec::new();
        for term in &request.terms {
            let Some(post) = request
                .post_for(&term.correlation_id)
                .filter(|post| post.posted)
            else {
                remaining.push(term.clone());
                continue;
            };
            let posted_ms = post.posted_ms.unwrap_or(request.asked_ms);
            let reviewed = held
                .reviewed
                .iter()
                .any(|entry| normalize(&entry.term) == normalize(&term.term));
            if !reviewed && settled_by_holdings(&held, &term.term) {
                receipt.settled.push(term.term.clone());
                continue;
            }
            // Ninety days leaves no posted term standing, whatever
            // kept it there. Inside that, every branch below keeps a
            // term it couldn't judge whole.
            let absolute = crate::definition_requests::absolute_bound_passed(now_ms, posted_ms);
            let Some(read) = &read else {
                if !absolute {
                    remaining.push(term.clone());
                }
                continue;
            };
            receipt.extractions += 1;
            let scan =
                crate::definition_requests::scan_fences(state, channel, &request, term, read).await;
            let (prose, envelope_present) = match scan {
                Ok(crate::definition_requests::Extracted::Answered(answer)) => {
                    record_answer(&mut receipt, glossary, term, answer);
                    continue;
                }
                Ok(crate::definition_requests::Extracted::NoAnswer {
                    prose,
                    envelope_present,
                }) => (prose, envelope_present),
                Err(why) => {
                    // A filing failure on an accepted fence. The free
                    // scan retries next run, and discarding a definition
                    // the agent actually gave would be the wrong bound —
                    // inside a season. A deterministic failure doesn't
                    // get re-read forever, so the absolute bound drops
                    // the term with the failure standing in the record.
                    if !absolute {
                        remaining.push(term.clone());
                    }
                    note_failure(
                        state,
                        glossary,
                        format!(
                            "extracting {:?} from the definition thread failed: {why}",
                            term.term
                        ),
                    );
                    continue;
                }
            };
            if !prose.is_empty() && budget == 0 && !absolute {
                receipt.unattempted.push(UnattemptedTerm {
                    term: term.term.clone(),
                    key: String::new(),
                    reason: UnattemptedReason::TermCap,
                });
                remaining.push(term.clone());
                continue;
            }
            let mut answered = None;
            let mut failure = None;
            // Candidates the model hasn't read, where the budget let
            // it read any at all. Past the absolute bound with no
            // budget left, the bound decides and no call runs.
            let mut unexamined = !prose.is_empty();
            if !prose.is_empty() && budget > 0 {
                budget -= 1;
                receipt.term_budget_used += 1;
                let mut spend = Spend::default();
                let outcome = crate::definition_requests::extract_prose(
                    state,
                    channel,
                    term,
                    &prose,
                    crate::glossary_resolver::Budget::reply(),
                    &mut spend,
                )
                .await;
                receipt.spend.add(spend);
                unexamined = outcome.unexamined_remaining;
                examined.push((term.correlation_id.clone(), outcome.examined));
                match outcome.answer {
                    Ok(answer) => answered = answer,
                    Err(why) => failure = Some(why),
                }
            }
            if let Some(answer) = answered {
                record_answer(&mut receipt, glossary, term, answer);
            } else if let Some(why) = failure {
                note_failure(
                    state,
                    glossary,
                    format!(
                        "extracting {:?} from the definition thread failed: {why}",
                        term.term
                    ),
                );
                // The candidate a down model cut short, and the one a
                // filing failure handed back, both still stand
                // unexamined, so neither failure retires the term at
                // the ordinary bound. `may_retire` still lets the
                // absolute bound end a stall a deterministic failure
                // would otherwise re-read forever, with the failure
                // standing in the record.
                let retires = crate::definition_requests::may_retire(
                    read.proof,
                    envelope_present,
                    now_ms,
                    posted_ms,
                    unexamined,
                );
                if !retires {
                    remaining.push(term.clone());
                } else if reviewed {
                    receipt.settled.push(term.term.clone());
                }
            } else if reviewed {
                // A reviewed term's thread is read for the proposal
                // `#3456` keeps, and only a proven read that reached
                // every candidate settles it: the fourth candidate
                // may hold exactly that proposal, and three model
                // calls a run shouldn't decide whether it's kept. The
                // absolute bound settles what a season of reads
                // couldn't.
                if absolute
                    || (crate::definition_requests::proves_no_answer(read.proof, envelope_present)
                        && !unexamined)
                {
                    receipt.settled.push(term.term.clone());
                } else {
                    remaining.push(term.clone());
                }
            } else if !crate::definition_requests::may_retire(
                read.proof,
                envelope_present,
                now_ms,
                posted_ms,
                unexamined,
            ) {
                remaining.push(term.clone());
            }
        }
        glossary.pending_requests[index].terms = remaining;
        for (correlation, keys) in examined {
            let held = glossary.pending_requests[index]
                .examined_prose
                .entry(correlation)
                .or_default();
            for key in keys {
                if !held.contains(&key) {
                    held.push(key);
                }
            }
        }
        let live: BTreeSet<String> = glossary.pending_requests[index]
            .terms
            .iter()
            .map(|term| term.correlation_id.clone())
            .collect();
        glossary.pending_requests[index]
            .examined_prose
            .retain(|correlation, _| live.contains(correlation));

        // What still hasn't posted inside a week expires, refunded.
        // A disabled store, a root with no thread or a cap that shrank
        // all land here, and none of them wedges the channel now.
        if now_ms.saturating_sub(glossary.pending_requests[index].asked_ms)
            >= crate::definition_requests::UNPOSTED_REQUEST_MS
        {
            let expired = defer_unposted(
                &glossary.pending_requests[index],
                UnattemptedReason::QuestionExpired,
            );
            if !expired.is_empty() {
                let names: BTreeSet<&str> = expired.iter().map(|held| held.term.as_str()).collect();
                let request = &mut glossary.pending_requests[index];
                request
                    .terms
                    .retain(|term| !names.contains(term.term.as_str()));
                request.posts.retain(|post| post.posted);
                for held in &expired {
                    refund_attempt(glossary, &held.term);
                }
                receipt.unattempted.extend(expired);
            }
        }

        // Then the unposted remainder drives. Reading came first, so a
        // posting refusal can't hide answers already sitting there;
        // only the switch and a zero cap stop reading, above.
        let unposted = defer_unposted(
            &glossary.pending_requests[index],
            UnattemptedReason::QuestionNotPosted,
        );
        if !unposted.is_empty() {
            if let Some(reason) = asking_refusal(state, channel, host) {
                receipt
                    .unattempted
                    .extend(defer_unposted(&glossary.pending_requests[index], reason));
            } else {
                let before: BTreeSet<String> = glossary.pending_requests[index]
                    .terms
                    .iter()
                    .filter(|term| {
                        glossary.pending_requests[index]
                            .post_for(&term.correlation_id)
                            .is_some_and(|post| post.posted)
                    })
                    .map(|term| term.correlation_id.clone())
                    .collect();
                let driven =
                    drive_request(state, channel, glossary, index, now_ms, None, host).await;
                receipt.requests_posted += driven.posted;
                receipt.question_posted |= driven.posted > 0;
                receipt.unattempted.extend(unattempted(
                    &driven.too_large,
                    UnattemptedReason::EnvelopeTooLarge,
                ));
                receipt.unattempted.extend(driven.deferred);
                for term in &glossary.pending_requests[index].terms {
                    if !before.contains(&term.correlation_id)
                        && glossary.pending_requests[index]
                            .post_for(&term.correlation_id)
                            .is_some_and(|post| post.posted)
                    {
                        receipt.unattempted.push(UnattemptedTerm {
                            term: term.term.clone(),
                            key: String::new(),
                            reason: UnattemptedReason::AwaitingReply,
                        });
                    }
                }
            }
        }
        if glossary.pending_requests[index].terms.is_empty() {
            glossary.pending_requests.remove(index);
        } else {
            index += 1;
        }
    }
    receipt
}

/// One summary's unknown terms, as Daily hands them to learning.
pub struct LearningRequest<'a> {
    /// When learning runs, in Unix milliseconds. A new question's key
    /// carries it.
    pub now_ms: i64,
    /// The period's messages, for a term's context and the question's
    /// reply target.
    pub messages: &'a [Message],
    /// Whether the summary carried a well-formed unknown-terms section.
    /// A missing or malformed heading and a reported None both arrive
    /// with no terms, so the list alone can't tell no data from none.
    pub unknowns_reported: bool,
    /// Distinct terms the summary reported, in its order, each with
    /// the identity the draft's check gave it.
    pub unknown_terms: &'a [KeyedTerm],
    /// Registered terms the draft used that cheap grounding doesn't
    /// cover and the model didn't report (`#3464 daily-repair-pass`). They spend what's
    /// left of the same cap, after the unknowns, because the model
    /// already said the unknowns stopped it and a check shouldn't
    /// raise the day's lookup bill to help itself.
    pub summary_terms: &'a [KeyedTerm],
    /// Reported terms the parser cut before this list.
    pub unknown_terms_cut_by_parser: usize,
    /// The period the summary covered, `[from_ms, until_ms)`, as a
    /// definition request reports it.
    pub period: (i64, i64),
}

/// What learning returns: its receipt, and the sourced definitions it
/// holds for the terms it was asked about.
///
/// Daily repairs from these rather than taking another snapshot, since
/// a snapshot pays one source check per learned row in the channel and
/// the check would then cost more on a mature glossary than the terms
/// it can gloss are worth. The definitions are the ones learning's own
/// snapshot already checked, with a freshly verified exact term
/// replacing a moved row; a prefix hit contributes nothing, because a
/// shorter name's gloss isn't the reported phrase's meaning.
pub struct Learning {
    /// The receipt Daily files.
    pub receipt: LearningReceipt,
    /// Sourced exact definitions for requested terms, fresh ones included.
    pub definitions: Vec<Definition>,
}

/// One term cheap evidence didn't ground, with what the resolver held
/// for it. The request loop needs all of it: a bare name would ask the
/// agent to start from nothing, which is the work Discuss already did.
///
/// The checked key rides this far and into the unasked receipts, so
/// the receipt names the term learning judged rather than a name a
/// later reader would normalize again (`#3464 daily-repair-pass`).
/// It goes no further in this pass, and claiming otherwise would be
/// the dishonest half: standing requests, attempt history and the
/// wire envelope all outlive the run, so the asking dedupe still goes
/// by normalized name and a wrong-case `row` can still be suppressed
/// by `Row`'s standing request or attempts. That can only suppress or
/// duplicate a definition request, never clear an unknown, and
/// closing it is a persisted-state change in the request loop rather
/// than a repair-validator delta.
struct Unresolved {
    term: String,
    key: TermKey,
    reason: crate::definition_requests::DanglingReason,
    evidence: Vec<crate::glossary_resolver::EvidenceRef>,
    dependencies: Vec<crate::definition_requests::DependencyTried>,
}

fn unresolved_of(
    held: KeyedTerm,
    reason: crate::definition_requests::DanglingReason,
    answer: &crate::glossary_resolver::SeedOutcome,
    nodes: &BTreeMap<TermKey, crate::glossary_resolver::Node>,
    edges: &BTreeSet<crate::glossary_resolver::Edge>,
) -> Unresolved {
    // Edges only where the node is this term. A prefix hit's node
    // belongs to the shorter name, and its dependencies aren't the
    // reported term's.
    let KeyedTerm { key, term } = held;
    let dependencies = if answer.key == normalize(&term) {
        // Reviewed files, learned rows and answer-named names all
        // reach a node without cleaning, so the wire rule applies
        // here, before the bound, and the normalized form comes from
        // the cleaned term rather than the node's key. A nine-word
        // reviewed dependency still travels: the wire has no word rule.
        let mut seen: BTreeSet<String> = BTreeSet::new();
        edges
            .iter()
            .filter(|edge| edge.from == answer.key)
            .filter_map(|edge| nodes.get(&edge.to))
            .filter_map(|node| {
                let term = crate::definition_requests::wire_term(&node.term)?;
                let normalized = normalize(&term);
                seen.insert(normalized.clone()).then(|| {
                    crate::definition_requests::DependencyTried {
                        term,
                        normalized,
                        outcome: crate::definition_requests::DependencyOutcome::of(node.status),
                    }
                })
            })
            .take(crate::definition_requests::MAX_DEPENDENCIES)
            .collect()
    } else {
        Vec::new()
    };
    Unresolved {
        term,
        key,
        reason,
        evidence: answer.evidence.clone(),
        dependencies,
    }
}

/// Record the earliest and latest message of this window that used
/// each term the channel knows or the summary reported unknown
/// (`#3456`). Daily is the one place the server systematically sees a
/// channel's messages beside its glossary, which is why use is
/// observed here rather than wherever a page happens to link a term:
/// a channel without Daily simply has no observed uses, and the page
/// says nothing instead of inventing a first sighting.
///
/// Only the window's endpoints per term are kept. Every message would
/// grow the use file with chat volume rather than with terms, while
/// first and latest seen and the uses inside a meaning's interval are
/// exactly what endpoints across runs preserve. A failed write warns
/// and learning continues, as a glossary append does.
async fn record_observed_uses(
    state: &AppState,
    channel: &ChannelInfo,
    messages: &[Message],
    held: &crate::glossary_resolver::DefinitionSnapshot,
    unknown_terms: &[String],
) {
    let Some(dir) = crate::glossary_dynamic::state_dir_of(state.config.storage.path.as_deref())
    else {
        return;
    };
    let mut terms: Vec<(String, bool)> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for (term, case_sensitive) in held
        .reviewed
        .iter()
        .map(|entry| (entry.term.clone(), entry.case_sensitive))
        .chain(
            held.learned
                .iter()
                .map(|one| (one.row.term.clone(), one.row.case_sensitive)),
        )
        .chain(unknown_terms.iter().map(|term| (term.clone(), false)))
    {
        if !term.trim().is_empty() && seen.insert(normalize(&term)) {
            terms.push((term, case_sensitive));
        }
    }
    let mut dated: Vec<(&Message, i64, String)> = messages
        .iter()
        .filter_map(|message| {
            message
                .created_ms()
                .map(|at| (message, at, message.content.to_lowercase()))
        })
        .collect();
    dated.sort_by_key(|(_, at, _)| *at);
    let recorded = jiff::Timestamp::now().to_string();
    let mut uses = Vec::new();
    for (term, case_sensitive) in terms {
        let lower = term.to_lowercase();
        let hits: Vec<&(&Message, i64, String)> = dated
            .iter()
            .filter(|(message, _, content)| {
                // The substring is only a cheap gate; the resolver's
                // one matching rule decides whether the term stands
                // as its own words.
                (if case_sensitive {
                    message.content.contains(&term)
                } else {
                    content.contains(&lower)
                }) && occurrences(&message.content, &term, case_sensitive) > 0
            })
            .collect();
        let mut endpoints = Vec::new();
        if let Some(first) = hits.first() {
            endpoints.push(*first);
        }
        if let Some(last) = hits.last() {
            if endpoints
                .first()
                .is_none_or(|first| first.0.id != last.0.id)
            {
                endpoints.push(*last);
            }
        }
        for (message, at, _) in endpoints {
            uses.push(crate::glossary_history::TermUse::new(
                &term,
                channel.id.as_str(),
                *at,
                crate::glossary_resolver::message_glossary_source(state, message),
                recorded.clone(),
            ));
        }
    }
    // Only the write leaves the worker. Scanning the window's own
    // messages is Daily's ordinary CPU, while recording waits for the
    // store lock and syncs the file, and a hung CLI holding that lock
    // shouldn't hold an async worker with it (`#3456`).
    match tokio::task::spawn_blocking(move || crate::glossary_history::record_uses(&dir, &uses))
        .await
    {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => tracing::warn!(error = %error, "glossary use append failed"),
        Err(error) => {
            tracing::warn!(error = %error, "glossary use append task didn't finish");
        }
    }
}

/// Learn from the terms one summary reported unknown, then put what
/// couldn't be defined to the coding agent where asking is enabled.
///
/// Learning keeps the whole configured cap, because pending's prose
/// has a cap-sized budget of its own and its deterministic half is
/// free: the bound stays explicit at `cap` lookups plus `cap` prose
/// terms of three model calls each. Candidates keep the summary's
/// order, one resolution covers the batch, and lookup records file
/// after it in seed order. A standing
/// batch no longer blocks today's, though (`#3455`): each day asks what
/// that day couldn't ground, in the current week's thread, while
/// earlier batches wait in theirs. Registered terms the draft used
/// without cheap grounding join the batch behind the unknowns
/// (`#3464 daily-repair-pass`), under the same cap rather than a second one, and what
/// this returns is what Daily repairs from.
pub async fn learn_after_summary(
    state: &AppState,
    channel: &ChannelInfo,
    request: LearningRequest<'_>,
    glossary: &mut ChannelGlossary,
    host: &mut Host<'_>,
) -> Learning {
    let cap = state.config.summaries.daily_glossary_terms;
    // Terms clean here, at the entry, and the cleaned string serves
    // dedupe, the defined check, the seed and the receipt alike. A
    // tab inside a model's term or the trailing space a backticked
    // term keeps would otherwise search for a string no message
    // matches and then poison the whole envelope at admission. What
    // doesn't clean keeps its original name for its ineligible outcome.
    let cleaned = |held: &KeyedTerm| KeyedTerm {
        key: held.key.clone(),
        term: crate::definition_requests::clean_term(&held.term)
            .unwrap_or_else(|| held.term.clone()),
    };
    let unknown_terms: Vec<String> = request
        .unknown_terms
        .iter()
        .map(|held| cleaned(held).term)
        .collect();
    // The unknowns keep their order and their first claim on the cap.
    // A summary-only term is work the check found, so it fills what's
    // left and reads unattempted where nothing is. Checked identities
    // ride through both lists, so a case-sensitive term and its
    // wrong-case unknown stay two terms however their names normalize.
    let requested: Vec<KeyedTerm> = request
        .unknown_terms
        .iter()
        .map(cleaned)
        .chain(request.summary_terms.iter().map(cleaned))
        .collect();
    let held = crate::glossary_resolver::snapshot(state, channel.id.as_str()).await;
    record_observed_uses(state, channel, request.messages, &held, &unknown_terms).await;
    let mut receipt = LearningReceipt {
        unknowns_reported: request.unknowns_reported,
        unknown_terms_cut_by_parser: request.unknown_terms_cut_by_parser,
        ..LearningReceipt::default()
    };
    let mut seen = std::collections::HashSet::new();
    let mut outcomes: Vec<(KeyedTerm, TermOutcome)> = Vec::new();
    let mut candidates = Vec::new();
    for term in &requested {
        if !seen.insert(term.key.clone()) {
            continue;
        }
        // Cheap grounding, the resolver's boundary: reviewed, or a
        // learned row whose source still links. A moved row becomes a
        // candidate again rather than counting as known, and the wrong
        // case of a case-sensitive term isn't defined by that term.
        let defined = term.key == normalize(&term.term)
            && (held.reviewed.iter().any(|h| normalize(&h.term) == term.key)
                || held
                    .learned
                    .iter()
                    .any(|row| row.source_still_links && row.row.norm == term.key));
        if defined {
            outcomes.push((term.clone(), TermOutcome::AlreadyDefined));
        } else if crate::definition_requests::clean_term(&term.term).is_none() {
            outcomes.push((term.clone(), TermOutcome::Ineligible));
        } else if candidates.len() >= cap {
            outcomes.push((term.clone(), TermOutcome::Capped));
            receipt.unattempted.push(UnattemptedTerm {
                term: term.term.clone(),
                key: term.key.clone(),
                reason: UnattemptedReason::TermCap,
            });
        } else {
            candidates.push(term.clone());
        }
    }
    receipt.term_budget_used = candidates.len();
    // Sourced exact definitions this snapshot already checked, reviewed
    // first. The resolution below replaces a moved row where it verifies
    // a fresh one, and nothing here reads the glossary again.
    let mut definitions: Vec<Definition> = Vec::new();
    for definition in held.definitions() {
        if definition.sourced
            && seen.contains(&normalize(&definition.term))
            && !definitions
                .iter()
                .any(|held| normalize(&held.term) == normalize(&definition.term))
        {
            definitions.push(definition);
        }
    }
    let mut unresolved = Vec::new();
    // One resolution for the batch. Calibration still decides how many
    // terms it sends and in what order; only the first model attempts
    // form a shared pool, while a term's bounded scope retry and its
    // retrieval searches and time stay caps on that term, so
    // a pathological first term can't spend what the later ones were
    // given and leave them reading as misses. Batching does move the
    // lookup logs, though: they write after the whole batch in seed
    // order rather than between terms, which can carry a record across
    // a UTC day file and loses the batch's records to a crash
    // mid-cycle, where the learned rows themselves already landed.
    let seeds: Vec<crate::glossary_resolver::Seed> = candidates
        .iter()
        .map(|term| crate::glossary_resolver::Seed {
            selected: term.term.clone(),
            context: request
                .messages
                .iter()
                .find(|message| {
                    message
                        .content
                        .to_lowercase()
                        .contains(&term.term.to_lowercase())
                })
                .map(|message| {
                    message
                        .content
                        .chars()
                        .take(crate::glossary_dynamic::MAX_CONTEXT_CHARS)
                        .collect::<String>()
                })
                .unwrap_or_default(),
            message_id: None,
        })
        .collect();
    let resolution = if seeds.is_empty() {
        crate::glossary_resolver::Resolution::default()
    } else {
        crate::glossary_resolver::resolve(
            state,
            channel.id.as_str(),
            &seeds,
            crate::glossary_resolver::Budget::lookup(state).for_terms(seeds.len()),
            crate::glossary_resolver::Policy::daily(),
        )
        .await
    };
    receipt.spend.add(resolution.spend);
    let nodes = resolution.nodes.clone();
    let edges = resolution.edges.clone();
    for ((term, mut answer), mut record) in candidates
        .into_iter()
        .zip(resolution.seeds)
        .zip(resolution.traces)
    {
        if record.outcome.is_empty() && answer.error.is_some() {
            record.outcome = "error".to_owned();
        }
        crate::glossary_lookup_log::file(state, &mut record, jiff::Timestamp::now()).await;
        use crate::glossary_resolver::SeedState;
        // An exact sourced hit joins what Daily may repair from, saved
        // or not: the resolver verified an explicit definition either
        // way, and an append that failed doesn't make the gloss false.
        if answer.state == SeedState::Found && normalize(&answer.term) == normalize(&term.term) {
            if let Some(definition) = nodes
                .get(&answer.key)
                .and_then(|node| node.definition.clone())
                .filter(|definition| definition.sourced)
            {
                definitions.retain(|held| normalize(&held.term) != normalize(&definition.term));
                definitions.push(definition);
            }
        }
        if let Some(error) = answer.error.take() {
            outcomes.push((term.clone(), TermOutcome::LookupError));
            unresolved.push(unresolved_of(
                term.clone(),
                crate::definition_requests::DanglingReason::LookupError,
                &answer,
                &nodes,
                &edges,
            ));
            note_failure(
                state,
                glossary,
                format!(
                    "deeper search for {:?} failed: {}",
                    term.term,
                    (host.describe_resolve_error)(error)
                ),
            );
        } else if answer.state == SeedState::Found && answer.saved {
            outcomes.push((term.clone(), TermOutcome::DefinedAfterSummary));
            if !glossary.learned_terms.contains(&answer.term) {
                glossary.learned_terms.push(answer.term.clone());
            }
            // A fresh row whose closure still dangles isn't cheap
            // grounding either. The agent is asked about the term
            // itself, with the dependencies that didn't close named
            // in the envelope, because a definition that leans on
            // pidgin nobody has defined teaches a summary nothing.
            if normalize(&answer.term) == normalize(&term.term) {
                if let Some(crate::glossary_resolver::Status::Dangling(why)) =
                    nodes.get(&answer.key).map(|node| node.status)
                {
                    unresolved.push(unresolved_of(
                        term.clone(),
                        why.into(),
                        &answer,
                        &nodes,
                        &edges,
                    ));
                }
            }
        } else if answer.state == SeedState::Found
            && normalize(&answer.term) == normalize(&term.term)
        {
            outcomes.push((
                term.clone(),
                if answer.cached {
                    TermOutcome::FoundExisting
                } else {
                    TermOutcome::FoundUnsaved
                },
            ));
        } else if answer.state == SeedState::Found {
            outcomes.push((term.clone(), TermOutcome::FoundPrefix));
            unresolved.push(unresolved_of(
                term.clone(),
                crate::definition_requests::DanglingReason::NoDefinition,
                &answer,
                &nodes,
                &edges,
            ));
        } else if answer.state == SeedState::Unattempted {
            // Daily gives the batch one first model attempt per term,
            // and a term's scope retry can't spend a later term's, so
            // this can't arise today. It still mustn't fold into a miss if
            // that changes: Daily caps a term nobody looked up rather
            // than asking the coding agent about it as unknown.
            receipt.unattempted.push(UnattemptedTerm {
                term: term.term.clone(),
                key: term.key.clone(),
                reason: UnattemptedReason::ModelBudget,
            });
            outcomes.push((term, TermOutcome::Capped));
        } else {
            // A usage-only term lands here with its source messages held
            // on the resolver's node, which is what the definition
            // request points at.
            outcomes.push((term.clone(), TermOutcome::NotFound));
            let reason = match nodes.get(&answer.key).map(|node| node.status) {
                Some(crate::glossary_resolver::Status::Dangling(why)) => why.into(),
                _ => crate::definition_requests::DanglingReason::NoDefinition,
            };
            unresolved.push(unresolved_of(term.clone(), reason, &answer, &nodes, &edges));
        }
    }
    receipt.outcomes = outcomes
        .into_iter()
        .map(|(held, outcome)| TermOutcomeRecord {
            term: held.term,
            key: held.key,
            outcome,
        })
        .collect();
    if unresolved.is_empty() {
        return Learning {
            receipt,
            definitions,
        };
    }
    ensure_attempts(glossary);
    if let Some(reason) = asking_refusal(state, channel, host) {
        // The record says why nothing posted, whichever condition it
        // was. A channel that isn't writable also leaves a failure, as
        // it always has, because that's a configuration a person can fix.
        if reason == UnattemptedReason::ChannelNotWritable {
            note_failure(
                state,
                glossary,
                "the coding agent wasn't asked, because this channel isn't writable".to_owned(),
            );
        }
        receipt.unasked = unresolved
            .iter()
            .map(|held| UnattemptedTerm {
                term: held.term.clone(),
                key: held.key.clone(),
                reason,
            })
            .collect();
        return Learning {
            receipt,
            definitions,
        };
    }
    ask_coding_agent(
        state,
        channel,
        &request,
        unresolved,
        glossary,
        &mut receipt,
        host,
    )
    .await;
    Learning {
        receipt,
        definitions,
    }
}

/// One term a draft used, before learning has its say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckedTerm {
    /// Identity inside the check, wrong-case suffix included.
    pub key: TermKey,
    /// The definition's spelling where one stands, else the reported one.
    pub term: String,
    /// Whether the draft's unknown-terms section named it.
    pub reported_unknown: bool,
    /// Whether the warm-up the draft was written from carried it.
    pub in_warmup: bool,
}

/// A draft's own terms, and the ones worth a lookup it didn't report.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SummaryCheck {
    /// Reported unknowns the draft used, in its order, then registered
    /// terms it used without reporting them, in key order.
    pub terms: Vec<CheckedTerm>,
    /// Every reported unknown with its checked identity, in the order
    /// the model listed them and whether the draft used it or not.
    /// Learning and the unknown-terms cleanup go by these keys.
    pub reported_terms: Vec<KeyedTerm>,
    /// Registered terms above that cheap grounding doesn't cover: a
    /// learned row whose source moved, in practice. A sourced term
    /// whose dependency dangles isn't here, because looking the term
    /// itself up short-circuits to the row already held and would
    /// spend a cap slot to learn nothing.
    pub lookup_terms: Vec<KeyedTerm>,
    /// The draft passed [`MAX_REPAIR_DRAFT_CHARS`], so nobody scanned
    /// it against the glossary. The reported identities above are the
    /// whole of this check, and they're there because learning the
    /// unknowns the model named doesn't need the draft.
    pub too_large: bool,
}

/// Check one draft against the terms the server can name (`#3464
/// daily-repair-pass`).
///
/// This is the whole deterministic half, and it's pure: registered
/// definitions occurring in the draft, plus reported unknowns the
/// draft actually used, both by the resolver's one matching rule.
/// Unknowns the draft didn't use stay learning's business alone, and
/// a label nobody has registered or reported isn't invented here —
/// `#3463 glossary-reference-classes` counts that shape in the
/// metric, where a false positive costs a number rather than a model
/// call. Running this on the final draft only, never per chunk, is
/// what keeps a busy day's check the price of one summary.
///
/// Length comes first. A draft too large to send back can't be
/// repaired, so scanning it against a mature glossary and spending
/// summary-only lookups on it would be unbounded work for a receipt
/// that already knows its answer; the check names the reported
/// terms' identities and stops.
#[must_use]
pub fn check_summary_terms(
    summary: &str,
    definitions: &[Definition],
    unknown_terms: &[String],
    warmup_terms: &[String],
) -> SummaryCheck {
    let by_key = definitions_by_key(definitions);
    if summary.chars().count() > MAX_REPAIR_DRAFT_CHARS {
        return SummaryCheck {
            reported_terms: unknown_terms
                .iter()
                .map(|term| {
                    let term = cleaned_term(term);
                    KeyedTerm {
                        key: reported_key(None, &by_key, &term).0,
                        term,
                    }
                })
                .collect(),
            too_large: true,
            ..SummaryCheck::default()
        };
    }
    check_terms_in(summary, &by_key, unknown_terms, warmup_terms)
}

fn definitions_by_key(definitions: &[Definition]) -> BTreeMap<TermKey, Definition> {
    let mut by_key: BTreeMap<TermKey, Definition> = BTreeMap::new();
    for definition in definitions {
        by_key
            .entry(normalize(&definition.term))
            .or_insert_with(|| definition.clone());
    }
    by_key
}

/// Cleaned the way learning cleans a term, so a tab inside a model's
/// term doesn't make the check and the lookup disagree about which
/// string the draft used.
fn cleaned_term(term: &str) -> String {
    crate::definition_requests::clean_term(term).unwrap_or_else(|| term.to_owned())
}

/// A reported term's checked identity, and whether the text used it.
///
/// The wrong case of a case-sensitive definition isn't that term, but
/// only where the text really spelled it that way. A draft that used
/// `Row` alone with `row` reported used the registered term, and
/// calling the report a wrong-case term beside it would name a term
/// the draft never spelled. Where both spellings stand, both terms
/// stand too, with the suffix keeping them apart from here on.
fn reported_key(
    summary: Option<&str>,
    by_key: &BTreeMap<TermKey, Definition>,
    term: &str,
) -> (TermKey, bool) {
    let norm = normalize(term);
    let Some(definition) = by_key.get(&norm) else {
        return (
            norm,
            summary.is_some_and(|text| occurrences(text, term, false) > 0),
        );
    };
    if !definition.case_sensitive || definition.term == term {
        return (
            norm,
            summary.is_some_and(|text| occurrences(text, term, false) > 0),
        );
    }
    let wrong = format!("{norm}\u{1}{term}");
    let Some(text) = summary else {
        return (wrong, false);
    };
    if occurrences(text, term, true) > 0 {
        (wrong, true)
    } else if occurrences(text, &definition.term, true) > 0 {
        (norm, true)
    } else {
        (wrong, false)
    }
}

/// [`check_summary_terms`] without its length bound, for a rewrite
/// whose own bounds already passed. The caller owes the bound.
fn check_terms_in(
    summary: &str,
    by_key: &BTreeMap<TermKey, Definition>,
    unknown_terms: &[String],
    warmup_terms: &[String],
) -> SummaryCheck {
    let in_warmup: BTreeSet<String> = warmup_terms.iter().map(|term| normalize(term)).collect();
    let mut terms: Vec<CheckedTerm> = Vec::new();
    let mut seen: BTreeSet<TermKey> = BTreeSet::new();
    let mut reported_terms: Vec<KeyedTerm> = Vec::new();
    for term in unknown_terms {
        let term = cleaned_term(term);
        let (key, used) = reported_key(Some(summary), by_key, &term);
        reported_terms.push(KeyedTerm {
            key: key.clone(),
            term: term.clone(),
        });
        if !used || !seen.insert(key.clone()) {
            continue;
        }
        let norm = normalize(&term);
        let held = by_key.get(&norm);
        terms.push(CheckedTerm {
            term: match held {
                Some(definition) if key == norm => definition.term.clone(),
                _ => term,
            },
            in_warmup: key == norm && in_warmup.contains(&norm),
            key,
            reported_unknown: true,
        });
    }
    for (key, definition) in by_key {
        if seen.contains(key)
            || occurrences(summary, &definition.term, definition.case_sensitive) == 0
        {
            continue;
        }
        seen.insert(key.clone());
        terms.push(CheckedTerm {
            key: key.clone(),
            term: definition.term.clone(),
            reported_unknown: false,
            in_warmup: in_warmup.contains(key),
        });
    }
    let lookup_terms = terms
        .iter()
        .filter(|term| {
            !term.reported_unknown
                && by_key
                    .get(&term.key)
                    .is_some_and(|definition| !definition.sourced)
        })
        .map(|term| KeyedTerm {
            key: term.key.clone(),
            term: term.term.clone(),
        })
        .collect();
    SummaryCheck {
        terms,
        reported_terms,
        lookup_terms,
        too_large: false,
    }
}

/// The sentences one section holds, a line at a time.
///
/// A line break ends a sentence here whether punctuation does or not,
/// because headings, bullets and wrapped prose are all units a repair
/// has to copy rather than reflow. A full stop only ends one where
/// whitespace or the line follows it, so a version number or an
/// address stays inside its claim.
fn sentence_units(section: &str) -> Vec<String> {
    let mut units = Vec::new();
    for line in section.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut start = 0;
        for (at, held) in line.char_indices() {
            let end = at + held.len_utf8();
            if matches!(held, '.' | '!' | '?')
                && line[end..].chars().next().is_none_or(char::is_whitespace)
            {
                let unit = line[start..end]
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if !unit.is_empty() {
                    units.push(unit);
                }
                start = end;
            }
        }
        let unit = line[start..]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if !unit.is_empty() {
            units.push(unit);
        }
    }
    units
}

/// Every sentence of a summary in reading order, through its sections
/// where it kept them.
fn summary_units(text: &str) -> Vec<String> {
    match crate::catchup::product_ops_sections(text) {
        Some((product, ops)) => sentence_units(&product)
            .into_iter()
            .chain(sentence_units(&ops))
            .collect(),
        None => sentence_units(text),
    }
}

/// A word as the substance check compares it: lowercased, with the
/// ordinary English endings folded so `filed`, `filing` and `files`
/// answer as one word. This is deliberately shallow. It exists so a
/// gloss that conjugates the definition still counts, not to judge
/// whether two different words mean the same thing.
fn folded_word(word: &str) -> String {
    let mut held = word.to_lowercase();
    if !held.chars().all(|c| c.is_ascii_alphabetic()) {
        return held;
    }
    if held.len() > 4 && (held.ends_with("ing") || held.ends_with("ed")) {
        held.truncate(held.len() - if held.ends_with("ing") { 3 } else { 2 });
    } else if held.len() >= 5 && held.ends_with("es") {
        held.truncate(held.len() - 2);
    } else if held.len() > 4 && held.ends_with('s') && !held.ends_with("ss") {
        held.pop();
    }
    if held.len() > 4 && held.ends_with('e') {
        held.pop();
    }
    held
}

/// Whether a folded word is grammar rather than anything a claim
/// says, for the substance and foreign-word checks. The claim check
/// itself no longer sets grammar aside (`#3464 daily-repair-pass`):
/// a preposition or a modal left out of the subsequence was a word
/// the rewrite could move, drop or swap for free, and `before the
/// gate` came back `after the gate` as repaired.
fn is_grammar(folded: &str) -> bool {
    const GRAMMAR: &[&str] = &[
        "a", "an", "and", "are", "as", "at", "be", "been", "by", "can", "could", "d", "did", "do",
        "does", "each", "for", "from", "had", "has", "have", "in", "into", "is", "it", "its", "ll",
        "m", "may", "might", "of", "on", "one", "or", "re", "s", "should", "so", "t", "than",
        "that", "the", "then", "to", "until", "ve", "was", "were", "what", "when", "where",
        "which", "while", "who", "will", "with", "would",
    ];
    GRAMMAR.contains(&folded)
}

/// One alphanumeric run where it stands, in both spellings the check
/// asks about. The raw lowercase form carries a claim's wording,
/// while the folded form carries substance and the load-bearing
/// counts, where `filed` and `files` should answer as one word even
/// though a copied claim owes the draft `filed` itself.
struct ScannedWord {
    span: std::ops::Range<usize>,
    raw: String,
    folded: String,
    /// A `can` with `'t` or `’t` right behind it, which the word
    /// split would otherwise lose as grammar `can` beside grammar `t`.
    cant: bool,
}

/// A word, a citation or a mark, in the order the text carries them.
enum ScannedToken {
    Word(ScannedWord),
    Citation(String),
    /// One punctuation character where it stands. A `%`, a `<` or a
    /// currency sign is part of what a claim says, and a scan that
    /// only knew alphanumeric runs couldn't see one leave.
    Mark(std::ops::Range<usize>, char),
}

/// Scan `text` once: the citation spans
/// [`crate::catchup::citation_spans`] accepts, and the alphanumeric
/// runs in the gaps between them (`#3464 daily-repair-pass`).
///
/// Three scans disagreed before this one existed. The word scan
/// stripped anything from `[m:` to the next `]` on the line, so a
/// malformed `[m: [not]` vanished whole although the citation grammar
/// had never accepted it, and term matching knew places the word scan
/// couldn't see. Everything the repair check judges now comes from
/// here, substance and foreign words included, so brackets nobody
/// accepted can't hide a word from one half of the check while the
/// other half counts it.
fn scan_tokens(text: &str) -> Vec<ScannedToken> {
    let mut tokens = Vec::new();
    let mut at = 0;
    let words = |tokens: &mut Vec<ScannedToken>, from: usize, until: usize| {
        let mut start: Option<usize> = None;
        for (offset, held) in text[from..until].char_indices() {
            let at = from + offset;
            if held.is_alphanumeric() {
                start.get_or_insert(at);
                continue;
            }
            if let Some(begin) = start.take() {
                tokens.push(ScannedToken::Word(scanned_word(text, begin..at)));
            }
            if !held.is_whitespace() {
                tokens.push(ScannedToken::Mark(at..at + held.len_utf8(), held));
            }
        }
        if let Some(begin) = start {
            tokens.push(ScannedToken::Word(scanned_word(text, begin..until)));
        }
    };
    for (span, id) in crate::catchup::citation_spans(text) {
        words(&mut tokens, at, span.start);
        at = span.end;
        tokens.push(ScannedToken::Citation(id.0));
    }
    words(&mut tokens, at, text.len());
    tokens
}

fn scanned_word(text: &str, span: std::ops::Range<usize>) -> ScannedWord {
    // Fullwidth letters and digits are the same words set wide, so
    // they fold to ASCII here rather than walking past every rule
    // below as words nobody listed. A Cyrillic lookalike still does,
    // which the validator prices rather than pretending to read.
    let word: String = text[span.clone()]
        .chars()
        .map(|held| match held {
            '\u{ff10}'..='\u{ff19}' | '\u{ff21}'..='\u{ff3a}' | '\u{ff41}'..='\u{ff5a}' => {
                char::from_u32(held as u32 - 0xfee0).unwrap_or(held)
            }
            _ => held,
        })
        .collect();
    let raw = word.to_lowercase();
    let cant = raw == "can" && {
        let mut rest = text[span.end..].chars();
        matches!(rest.next(), Some('\'' | '’'))
            && rest.next().is_some_and(|c| c.eq_ignore_ascii_case(&'t'))
            && rest.next().is_none_or(|c| !c.is_alphanumeric())
    };
    ScannedWord {
        span,
        raw,
        folded: folded_word(&word),
        cant,
    }
}

/// The words `text` says something with, citations and grammar aside,
/// in the order and number it says them.
fn content_words(text: &str) -> Vec<String> {
    scan_tokens(text)
        .into_iter()
        .filter_map(|token| match token {
            ScannedToken::Word(word) if !is_grammar(&word.folded) => Some(word.folded),
            _ => None,
        })
        .collect()
}

/// What a definition says, its own term aside.
fn definition_words(definition: &Definition) -> BTreeSet<String> {
    let term: BTreeSet<String> = content_words(&definition.term).into_iter().collect();
    content_words(&definition.definition)
        .into_iter()
        .filter(|word| !term.contains(word))
        .collect()
}

/// How many of a definition's words a sentence has to carry before
/// the server calls the term explained there. A short definition
/// travels whole, and a long one owes its key words rather than every
/// qualifying clause, because the prompt asks for a gloss in the
/// draft's own claim and not for the glossary entry pasted in.
fn substance_needed(words: usize) -> usize {
    match words {
        0 => 0,
        1 => 1,
        2 | 3 => 2,
        held => (held.div_ceil(3)).clamp(2, 4),
    }
}

/// Whether one sentence carries a definition's substance.
fn carries_substance(unit: &str, definition: &Definition) -> bool {
    let wanted = definition_words(definition);
    if wanted.is_empty() {
        return false;
    }
    let held: BTreeSet<String> = content_words(unit).into_iter().collect();
    wanted.intersection(&held).count() >= substance_needed(wanted.len())
}

/// Whether the draft already explains a term where it first uses it.
/// A later gloss doesn't help the reader who met the bare term first,
/// so later sentences aren't asked.
fn draft_glossed(units: &[String], definition: &Definition) -> bool {
    first_use(units, definition).is_some_and(|at| carries_substance(&units[at], definition))
}

/// One repair pass as calibration planned it, before Daily spends it.
pub struct RepairPlan {
    /// The receipt so far. Daily sets the outcome and the spend once
    /// the call has run or plainly hasn't; a plan with targets reads
    /// `NotNeeded` until then, and no receipt files in that state.
    pub receipt: RepairReceipt,
    /// Definitions the call may carry, each target's closure whole.
    pub definitions: Vec<Definition>,
    /// Those definitions' keys, in the same order.
    pub definition_keys: Vec<TermKey>,
    /// Every definition the server holds after learning, for the
    /// metric's summary terms. The metric's candidates keep the
    /// snapshot from before the draft, so a repair can't flatter what
    /// the draft understood.
    pub final_definitions: Vec<Definition>,
}

/// Judge a checked draft after learning, and pack at most one repair.
///
/// The cost rule lives here. A call is planned only where a grounded
/// definition the warm-up didn't keep can gloss a term the draft used
/// bare at its first use — learning verified one, or the warm-up's
/// budget left a known closure out. What the code knows stops there:
/// a defining message in the shown window means the model may have
/// met the meaning anyway, so nothing here calls the term unseen.
/// Undefined and dangling terms get a mark rather than a call, since
/// the model has nothing true to add about them and the coding-agent
/// request is already where their meaning comes from. A term the
/// warm-up did carry gets no second showing either, however firmly
/// the model still reported it unknown: repeating the same input at
/// summary length is the spend this pass exists to avoid. It reads
/// unglossed rather than grounded, though, because the issue's
/// bargain is a repair or an honest mark and the reader met it bare
/// either way.
///
/// Budget exhaustion stays unattempted in every direction. A term the
/// learning cap deferred reads unattempted rather than dangling, a
/// closure that doesn't fit the definition packet whole does the
/// same, and a draft too large to send back skips the call outright.
#[must_use]
pub fn plan_summary_repair(
    check: &SummaryCheck,
    definitions: &[Definition],
    learned: &[Definition],
    learning: &LearningReceipt,
    term_cap: usize,
    draft: &str,
    unknown_terms_cut_by_parser: usize,
) -> RepairPlan {
    let draft_chars = draft.chars().count();
    let mut combined: BTreeMap<TermKey, Definition> = BTreeMap::new();
    for definition in definitions {
        combined
            .entry(normalize(&definition.term))
            .or_insert_with(|| definition.clone());
    }
    for definition in learned {
        let key = normalize(&definition.term);
        let replace = combined.get(&key).is_none_or(|held| {
            (!held.sourced && definition.sourced)
                || (held.origin == Origin::Learned && definition.origin == Origin::Reviewed)
        });
        if replace {
            combined.insert(key, definition.clone());
        }
    }
    // Unknowns nobody could define stay edges, so a definition leaning
    // on one dangles. An unknown learning just defined doesn't: the
    // draft couldn't understand it, but the repair can be shown it,
    // and flagging it here would keep its dependents dangling for a
    // reason the packet itself removes.
    let mut undefined: BTreeMap<TermKey, String> = BTreeMap::new();
    for held in &check.reported_terms {
        if !combined.contains_key(&held.key) {
            undefined
                .entry(held.key.clone())
                .or_insert_with(|| held.term.clone());
        }
    }
    let seeds: Vec<TermKey> = check
        .terms
        .iter()
        .filter(|term| combined.contains_key(&term.key))
        .map(|term| term.key.clone())
        .collect();
    let closed = closure(&combined, &undefined, &seeds);
    // By checked key throughout. An outcome an older receipt filed
    // without one answers for nothing here, since matching it by name
    // would fold the terms the key keeps apart.
    let outcomes: BTreeMap<String, &TermOutcome> = learning
        .outcomes
        .iter()
        .filter(|held| !held.key.is_empty())
        .map(|held| (held.key.clone(), &held.outcome))
        .collect();
    let deferred: BTreeMap<String, UnattemptedReason> = learning
        .unattempted
        .iter()
        .filter(|held| !held.key.is_empty())
        .map(|held| (held.key.clone(), held.reason))
        .collect();
    let units = if check.terms.is_empty() {
        Vec::new()
    } else {
        summary_units(draft)
    };

    let mut records: Vec<SummaryTermRecord> = Vec::new();
    for term in &check.terms {
        let outcome = outcomes.get(&term.key).copied();
        let (status, reason) = match outcome {
            Some(TermOutcome::Capped) => (
                SummaryTermStatus::Unattempted,
                Some(
                    deferred
                        .get(&term.key)
                        .copied()
                        .unwrap_or(UnattemptedReason::TermCap)
                        .as_str()
                        .to_owned(),
                ),
            ),
            Some(TermOutcome::Ineligible) => (SummaryTermStatus::Ineligible, None),
            _ => match combined.get(&term.key) {
                Some(definition) => {
                    if outcome == Some(&TermOutcome::LookupError) && !definition.sourced {
                        (SummaryTermStatus::Dangling, Some("lookup_error".to_owned()))
                    } else {
                        match closed.nodes.get(&term.key).map(|node| node.status) {
                            Some(Status::Grounded)
                                if !term.reported_unknown && draft_glossed(&units, definition) =>
                            {
                                (SummaryTermStatus::Grounded, None)
                            }
                            Some(Status::Grounded) => (
                                SummaryTermStatus::Unglossed,
                                term.in_warmup.then(|| "in_warmup".to_owned()),
                            ),
                            Some(Status::Dangling(why)) => {
                                (SummaryTermStatus::Dangling, Some(why.as_str().to_owned()))
                            }
                            Some(Status::Unattempted(why)) => (
                                SummaryTermStatus::Unattempted,
                                Some(why.as_str().to_owned()),
                            ),
                            Some(Status::Ineligible) => (SummaryTermStatus::Ineligible, None),
                            None => (
                                SummaryTermStatus::Dangling,
                                Some("no_definition".to_owned()),
                            ),
                        }
                    }
                }
                None => (
                    SummaryTermStatus::Dangling,
                    Some(
                        if outcome == Some(&TermOutcome::LookupError) {
                            "lookup_error"
                        } else {
                            "no_definition"
                        }
                        .to_owned(),
                    ),
                ),
            },
        };
        records.push(SummaryTermRecord {
            term: term.term.clone(),
            key: term.key.clone(),
            reported_unknown: term.reported_unknown,
            in_warmup: term.in_warmup,
            status,
            reason,
        });
    }

    // Reported unknowns first, since the model said those stopped it,
    // then the rest in check order.
    let mut eligible: Vec<usize> = records
        .iter()
        .enumerate()
        .filter(|(_, record)| record.status == SummaryTermStatus::Unglossed && !record.in_warmup)
        .map(|(index, _)| index)
        .collect();
    eligible.sort_by_key(|index| (!records[*index].reported_unknown, *index));

    let mut receipt = RepairReceipt {
        unknown_terms_cut_by_parser,
        ..RepairReceipt::default()
    };
    let mut packet: Vec<TermKey> = Vec::new();
    if check.too_large {
        // The check stopped at the bound, so there are no terms to
        // call unattempted and the receipt says why it holds none.
        receipt.outcome = RepairOutcome::Skipped;
        receipt.reason = Some(UnattemptedReason::SummaryTooLarge.as_str().to_owned());
    } else if eligible.is_empty() {
        // Nothing a call could teach. The terms above still say what
        // dangles and what the cap left alone.
    } else if term_cap == 0 || draft_chars > MAX_REPAIR_DRAFT_CHARS {
        let why = if term_cap == 0 {
            UnattemptedReason::GlossaryCycleDisabled
        } else {
            UnattemptedReason::SummaryTooLarge
        };
        for index in eligible {
            records[index].status = SummaryTermStatus::Unattempted;
            records[index].reason = Some(why.as_str().to_owned());
        }
        receipt.outcome = RepairOutcome::Skipped;
        receipt.reason = Some(why.as_str().to_owned());
    } else {
        let mut chars = 0_usize;
        for index in eligible {
            // The target's closure whole, target first: a gloss that
            // leans on another registered term arrives with that term,
            // or the repair would trade one label for the next.
            let mut reachable: Vec<TermKey> = Vec::new();
            let mut waiting = vec![check.terms[index].key.clone()];
            while let Some(key) = waiting.pop() {
                if !combined.contains_key(&key) || reachable.contains(&key) {
                    continue;
                }
                reachable.push(key.clone());
                waiting.extend(
                    closed
                        .edges
                        .iter()
                        .filter(|edge| edge.from == key)
                        .map(|edge| edge.to.clone()),
                );
            }
            let fresh: Vec<TermKey> = reachable
                .into_iter()
                .filter(|key| !packet.contains(key))
                .collect();
            let cost: usize = fresh
                .iter()
                .map(|key| {
                    let held = &combined[key];
                    held.term.chars().count() + held.definition.chars().count() + 6
                })
                .sum();
            if chars.saturating_add(cost) > MAX_REPAIR_DEFINITION_CHARS {
                records[index].status = SummaryTermStatus::Unattempted;
                records[index].reason = Some(UnattemptedReason::RepairBound.as_str().to_owned());
                continue;
            }
            chars += cost;
            packet.extend(fresh);
            receipt.targets.push(records[index].term.clone());
            receipt.target_keys.push(records[index].key.clone());
        }
        if receipt.targets.is_empty() {
            receipt.outcome = RepairOutcome::Skipped;
            receipt.reason = Some(UnattemptedReason::RepairBound.as_str().to_owned());
        }
    }
    receipt.terms = records;
    RepairPlan {
        receipt,
        definitions: packet
            .iter()
            .filter_map(|key| combined.get(key).cloned())
            .collect(),
        definition_keys: packet
            .iter()
            .filter(|key| combined.contains_key(*key))
            .cloned()
            .collect(),
        final_definitions: combined.into_values().collect(),
    }
}

/// The sentence a reader first meets a term in. A workstream heading
/// naming it doesn't count where prose follows, because the gloss
/// belongs in a claim; a term that stands in a heading alone still
/// has to answer for that heading.
fn first_use(units: &[String], definition: &Definition) -> Option<usize> {
    let held: Vec<usize> = units
        .iter()
        .enumerate()
        .filter(|(_, unit)| occurrences(unit, &definition.term, definition.case_sensitive) > 0)
        .map(|(index, _)| index)
        .collect();
    held.iter()
        .copied()
        .find(|index| !units[*index].trim_start().starts_with('#'))
        .or_else(|| held.first().copied())
}

fn word_counts(words: &[String]) -> BTreeMap<&str, usize> {
    let mut counts = BTreeMap::new();
    for word in words {
        *counts.entry(word.as_str()).or_default() += 1;
    }
    counts
}

/// One token of a claim: a word as the draft wrote it apart from
/// case, grammar included, a citation under its own id, or a mark.
#[derive(PartialEq, Eq)]
enum ClaimToken {
    Word(String),
    Citation(String),
    Mark(char),
}

/// Where the standing targets occur in `text`, every spelling and
/// every overlap of them.
fn target_spans(text: &str, targets: &[&Definition]) -> Vec<std::ops::Range<usize>> {
    targets
        .iter()
        .flat_map(|definition| occurrence_spans(text, &definition.term, definition.case_sensitive))
        .collect()
}

fn intersects(span: &std::ops::Range<usize>, held: &[std::ops::Range<usize>]) -> bool {
    held.iter()
        .any(|other| span.start < other.end && other.start < span.end)
}

/// A sentence's words, marks and citations interleaved in textual
/// order, with what a target span covers set aside. Grammar stands
/// in here beside the content (`#3464 daily-repair-pass`), because
/// the prompt promises a copy and a gloss is an insertion, so keeping
/// every word costs an honest repair nothing it wasn't already asked
/// for. Citations never go, since a target matching inside a citation
/// id shouldn't erase the citation it matched in.
fn claim_tokens(text: &str, excluded: &[std::ops::Range<usize>]) -> Vec<ClaimToken> {
    scan_tokens(text)
        .into_iter()
        .filter_map(|token| match token {
            ScannedToken::Citation(id) => Some(ClaimToken::Citation(id)),
            ScannedToken::Word(word) if !intersects(&word.span, excluded) => {
                Some(ClaimToken::Word(word.raw))
            }
            ScannedToken::Mark(span, mark) if !intersects(&span, excluded) => {
                Some(ClaimToken::Mark(mark))
            }
            _ => None,
        })
        .collect()
}

/// Whether a changed sentence still makes the draft's claim (`#3464
/// daily-repair-pass`).
///
/// The old sentence's words, marks and citations, targets aside,
/// have to stand in the new sentence in their old order. Grammar
/// stands in there beside the content since the second delta review,
/// because a word left out of the subsequence is a word the rewrite
/// may move, drop or trade for free: `in the cache` came back `by the
/// cache`, a modal left, and a `%` vanished unseen, all behind honest
/// glosses. The prompt promises a copy, so keeping every word costs
/// an honest repair nothing it wasn't already asked for. That's the
/// whole rule, and it's shaped like the work: a gloss is an insertion,
/// and a plain-words replacement removes only the target, so neither
/// needs a word of the claim to move or go. Counting retained words
/// at three quarters was the earlier idea, and the delta review filed
/// what it let through — `survive` traded for `vanish` in a short
/// sentence, two claims trading places around citations that never
/// moved, and a subject and object swapped, all as repaired. Order
/// with the citations interleaved catches each of those, and repeated
/// words and duplicate citations come free, since the draft's second
/// `cache` needs a second `cache` in its place.
///
/// Target spans decide what goes aside, never word removal. A
/// sentence holding `row` in front of a case-sensitive `Row` used to
/// lose the lowercase token, `gate` in front of `merge gate` lost the
/// wrong `gate`, and overlapping targets removed more between them
/// than any of them covered. The new sentence keeps all of its
/// tokens, since a target that stands is just an insertion as far as
/// this check cares, and an old sentence that held only a target — a
/// heading, in practice — passes here and leaves the verdict to the
/// gloss check.
///
/// The words themselves stopped folding in the third delta review.
/// Folding exists so a gloss may conjugate its definition, and it
/// had quietly let the claim move with it: `passed` came back
/// `passes`, `caches` came back `cache`, and a gate that was `close`
/// came back `closed`. A copy owes the draft its own words apart
/// from case, so case is what's left — `march` may still come back
/// `March` and `us` may come back `US`.
///
/// A subsequence of the whole sentence also can't tell the claim's
/// run from the gloss's, and that limit stands in grammar terms as
/// well as content ones. Where the gloss re-supplies a token in a
/// matching position, the claim may shed or trade its own copy
/// there: `waited until quiesce` passes as `waited with quiesce`
/// beside a gloss saying `waiting until`, and a writer who filed
/// the bookmarks can be elided into a gloss that says so. Counts
/// cap copies by word, which is why this is position-dependent
/// elision rather than open season, and aligning the gloss run out
/// costs edge cases wherever a gloss word coincides with a draft
/// word. This pass prices it instead, with tests pinning it.
///
/// Honest shapes fail, and the prompt prices them in advance by
/// promising the claim's wording stays. A verb conjugated or made
/// to agree around a replacement, irregularly or not, a number
/// reformatted (`6,000` to `6000`), an article adjusted around a
/// plain-words replacement, emphasis dropped, punctuation
/// normalised — curly quotes for straight ones, an en dash for the
/// draft's em dash or for the hyphen in `5-10`, code ticks gone —
/// and any reordering for readability all leave the draft standing.
fn claim_kept(old: &str, new: &str, targets: &[&Definition]) -> bool {
    let wanted = claim_tokens(old, &target_spans(old, targets));
    let mut held = claim_tokens(new, &[]).into_iter();
    // Earliest matching decides whether a subsequence stands. Nothing
    // downstream needs a truer alignment, so this doesn't try to
    // recover one where a gloss word coincides with a draft word.
    wanted
        .iter()
        .all(|token| held.by_ref().any(|standing| &standing == token))
}

/// A spelled cardinal as digits, judged on the folded word so the
/// plural magnitudes travel with the singular ones: `hundreds of`
/// was free while `hundred` counted, and `dozens` beside it.
fn spelled_number(folded: &str) -> Option<&'static str> {
    const SPELLED: &[(&str, &str)] = &[
        ("zero", "0"),
        ("one", "1"),
        ("two", "2"),
        ("three", "3"),
        ("four", "4"),
        ("five", "5"),
        ("six", "6"),
        ("seven", "7"),
        ("eight", "8"),
        ("nine", "9"),
        ("ten", "10"),
        // Too short for the fold to shed its `s`.
        ("tens", "10"),
        ("eleven", "11"),
        ("twelve", "12"),
        ("dozen", "12"),
        ("thirteen", "13"),
        ("fourteen", "14"),
        ("fifteen", "15"),
        ("sixteen", "16"),
        ("seventeen", "17"),
        ("eighteen", "18"),
        ("nineteen", "19"),
        ("twenty", "20"),
        ("thirty", "30"),
        ("forty", "40"),
        ("fifty", "50"),
        ("sixty", "60"),
        ("seventy", "70"),
        ("eighty", "80"),
        ("ninety", "90"),
        ("hundred", "100"),
        // The fold reads `hundred` as a past tense and `hundreds`
        // whole, so the plural needs its own entry here.
        ("hundreds", "100"),
        ("thousand", "1000"),
        ("million", "1000000"),
        ("billion", "1000000000"),
        ("trillion", "1000000000000"),
        ("quadrillion", "1000000000000000"),
    ];
    SPELLED
        .iter()
        .find(|(name, _)| folded_word(name) == folded)
        .map(|(_, digits)| *digits)
}

/// Whether a folded word is an ordinal in the system the code
/// holds. That system is digits plus the spelled numbers through
/// quadrillion, `zeroth` and `dozenth` included because zero and a
/// dozen stand in it, rather than stopping at `twelfth` the way the
/// old list did: the three irregulars, then a number stem behind
/// `th`. A hyphenated `twenty-first` arrives as a spelled cardinal
/// beside `first` and needs no rule of its own, and `growth` or
/// `month` don't qualify, since no number stands in front of their
/// `th`. Anything that names a number outside that system — a larger
/// or invented magnitude, an indeterminate ordinal, a Roman numeral
/// — isn't a number to this check, and the tests price those beside
/// the allowance rather than the sentence claiming numbers whole.
fn is_ordinal(folded: &str) -> bool {
    const STEMS: &[&str] = &[
        "zero",
        "dozen",
        "four",
        "fif",
        "six",
        "seven",
        "eigh",
        "nin",
        "ten",
        "eleven",
        "twelf",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
        "twentie",
        "thirtie",
        "fortie",
        "fiftie",
        "sixtie",
        "seventie",
        "eightie",
        "ninetie",
        "hundred",
        "thousand",
        "million",
        "billion",
        "trillion",
        "quadrillion",
    ];
    matches!(folded, "first" | "second" | "third")
        || folded
            .strip_suffix("th")
            .is_some_and(|stem| STEMS.contains(&stem))
}

/// Whether a word carries a number, in digits or in letters. Beside
/// the count itself this anchors [`placed_words`]: what stands next
/// to one of these is where a claim gains `over`, a unit or a sign's
/// word, so the position answers rather than a list of prepositions.
fn is_number(word: &ScannedWord) -> bool {
    word.raw.chars().any(|c| c.is_numeric())
        || spelled_number(&word.folded).is_some()
        || is_ordinal(&word.folded)
}

/// What a word counts as where the load-bearing check answers, where
/// it counts as anything there (`#3464 daily-repair-pass`).
///
/// Negations share one key, so the comparison reads counts alone: a
/// definition saying `doesn't file` has to permit a gloss saying
/// `does not file`. A spelled cardinal canonicalizes to digits for
/// the mirror reason, while a word carrying a numeric character keys
/// by its own lowercase form, so `3a` and `999` aren't each other.
/// Everything else keys by its folded form, because `may` in a
/// definition doesn't permit `must` in the claim, and folding is
/// what lets an inflection travel with its stem: the exact matching
/// before the third delta review counted `double` while `doubled`
/// and `halved` walked past, and a list holding `fail` would still
/// have missed `fails`. The fold has collisions of its own —
/// `seconds` answers as `second` — and the check prices those
/// beside the rest rather than going back to spellings.
///
/// Shape answers first where shape is the class. Any word ending in
/// `ly` counts, since `hardly`, `scarcely` and `supposedly` are one
/// family and enumerating it is how the last list missed all three;
/// the shape can't tell an adverb from `family` or `apply`, so a
/// paraphrase that reaches for one of those refuses too, while a
/// definition's own `nightly` travels on its allowance. A word
/// ending in `fold` counts the same way.
///
/// The list below holds listed words, and it shouldn't be read as
/// closing the classes it samples. Even numbers stand only as far
/// as the system the code holds — digits plus the spelled numbers
/// through quadrillion — and conditions and concessives, the adverbs
/// that don't end in `ly`, dates, quantifiers and units aren't
/// closed either, because English doesn't need to coin a member for
/// the list to miss an ordinary one it already had. `as long as` and `in case` condition
/// a claim in words that also stand in honest prose, an inversion
/// (`Had the gate passed`, `Were bookmarks to survive`) needs no
/// conditional word at all, `by standup` and `at Christmas` date a
/// claim the weekday and month lists don't reach, and `also`, `alone`,
/// `downstream`, `loads of` and `a couple of` stay ordinary words
/// the foreign-word allowance may carry. The list holds the modals,
/// the unambiguous condition and concession words, `or` and `but`,
/// some non-`-ly` adverbs, weekdays and months with their
/// abbreviations and the times of day, common quantifiers and
/// sequence adjectives, comparatives and focus words, fractions, a
/// quantity's closers, the verbs that negate or soften a claim
/// standing alone, and common units. What it doesn't hold is priced
/// beside the allowance, and the tests pin both sides rather than
/// enumerating this list back at itself.
/// `and`, `while`, `which` and `that` stay out, since they're the
/// gloss's ordinary grammar — `which means`, `the wait while` — and
/// a restrictive fragment or a second claim behind `and` is a priced
/// residual instead. Rarer comparatives and superlatives stay out
/// for the mirror reason: `-er` is how `writer` and `server` end,
/// and `-est` is how `request` and `honest` do, so the common ones
/// are listed and the rest are priced. Prepositions stay out as a
/// class, since a gloss paraphrasing `waiting until` as `waiting
/// for` shouldn't fail, and [`placed_words`] is what catches one
/// standing where it carries a quantity.
fn load_bearing_key(word: &ScannedWord) -> Option<String> {
    const NEGATIONS: &[&str] = &[
        "ain", "aint", "aren", "arent", "cannot", "cant", "couldn", "couldnt", "didn", "didnt",
        "doesn", "doesnt", "don", "dont", "hadn", "hadnt", "hasn", "hasnt", "haven", "havent",
        "isn", "isnt", "mightn", "mightnt", "mustn", "mustnt", "needn", "neednt", "neither",
        "never", "no", "nobody", "non", "none", "nor", "not", "nothing", "nowhere", "oughtn",
        "oughtnt", "shan", "shant", "shouldn", "shouldnt", "wasn", "wasnt", "weren", "werent",
        "without", "won", "wont", "wouldn", "wouldnt",
    ];
    if word.cant || NEGATIONS.contains(&word.raw.as_str()) {
        return Some("negation".to_owned());
    }
    // The families shape can close. `-ly` takes `hardly` and
    // `briskly` alike, which is the point: nobody listed the second
    // one, and a test pins it so the rule can't quietly become a list
    // again. Four letters keeps `fly` and `sly` out.
    if word.raw.len() >= 4
        && word.raw.chars().all(|c| c.is_ascii_alphabetic())
        && word.raw.ends_with("ly")
    {
        return Some(format!("ly:{}", word.folded));
    }
    if word.raw.len() > 4 && word.raw.ends_with("fold") {
        return Some(format!("fold:{}", word.folded));
    }
    // What's listed, as one list, because the check treats it alike
    // without any of it closing the class it samples:
    // the draft's own stand, a definition's may travel once, and
    // nobody else's arrive. Entries are written as a reader knows
    // them and folded once below, so `refusing`, `doubled` and
    // `fridays` answer for their stems. Several `-ly` words stand
    // here too, from before shape answered for them; they're
    // harmless, and leaving them keeps this diff about the rule.
    const LOAD_BEARING: &[&str] = &[
        "may",
        "might",
        "could",
        "should",
        "would",
        "can",
        "will",
        "must",
        "shall",
        "ought",
        "perhaps",
        "maybe",
        "possibly",
        "probably",
        "likely",
        "unlikely",
        "apparently",
        "seemingly",
        "reportedly",
        "allegedly",
        "presumably",
        "arguably",
        "roughly",
        "about",
        "around",
        "approximately",
        "approx",
        "circa",
        "nearly",
        "almost",
        "often",
        "sometimes",
        "usually",
        "typically",
        "generally",
        "mostly",
        "largely",
        "partly",
        "rarely",
        "seldom",
        "occasionally",
        "frequently",
        "always",
        "certainly",
        "definitely",
        "clearly",
        "obviously",
        "surely",
        "undoubtedly",
        "all",
        "few",
        "many",
        "several",
        "most",
        "some",
        "any",
        "each",
        "every",
        "both",
        "either",
        "more",
        "less",
        "fewer",
        "least",
        "better",
        "worse",
        "larger",
        "smaller",
        "higher",
        "lower",
        "faster",
        "slower",
        "earlier",
        "later",
        "longer",
        "shorter",
        "biggest",
        "largest",
        "smallest",
        "highest",
        "lowest",
        "fastest",
        "slowest",
        "earliest",
        "latest",
        "only",
        "just",
        "even",
        "still",
        "already",
        "yet",
        "half",
        "halves",
        "quarter",
        "quarters",
        "double",
        "twice",
        "triple",
        "single",
        "pair",
        "whole",
        "entire",
        "ms",
        "sec",
        "secs",
        "seconds",
        "minute",
        "minutes",
        "hour",
        "hours",
        "day",
        "days",
        "week",
        "weeks",
        "month",
        "months",
        "year",
        "years",
        "byte",
        "bytes",
        "kb",
        "mb",
        "gb",
        "tb",
        "kib",
        "mib",
        "gib",
        "percent",
        "percentage",
        "dollar",
        "dollars",
        "euro",
        "euros",
        "pound",
        "pounds",
        "cent",
        "cents",
        "km",
        "cm",
        "mm",
        "kg",
        "mg",
        "hz",
        "khz",
        "mhz",
        "ghz",
        "rpm",
        "px",
        "times",
        // The unambiguous conditionals and concessives, with the
        // coordinators that aren't a gloss's ordinary glue.
        // `provided` and `supposing` arrive through the fold on
        // their stems. `long` and `case` stay out on purpose, since
        // they're ordinary prose as readily as `as long as` and
        // `in case`, and those phrases are priced beside the
        // inversions no word list reaches.
        "if",
        "unless",
        "when",
        "whether",
        "once",
        "provide",
        "suppose",
        "assume",
        "although",
        "though",
        "whereas",
        "whilst",
        "lest",
        "whenever",
        "regardless",
        "notwithstanding",
        "insofar",
        "pending",
        "given",
        "or",
        "but",
        // The adverbs shape doesn't reach, because they don't end in
        // `ly`. `also` and `then` stay out: a gloss reaches for them
        // too readily for what they'd catch.
        "again",
        "instead",
        "somewhat",
        "however",
        "nevertheless",
        "nonetheless",
        "otherwise",
        "meanwhile",
        "hence",
        "thus",
        "therefore",
        "anyway",
        "besides",
        "moreover",
        "very",
        "quite",
        "rather",
        "everywhere",
        "somewhere",
        "anywhere",
        // Dates the list holds: weekdays and months with their
        // abbreviations, the times of day and the seasons. `march`
        // the verb pays for `March` the month where a definition
        // doesn't carry either, and `fall` stays out for the mirror
        // reason. A date spelled some other way — `by standup`, `at
        // Christmas`, `by payday` — still rides on the allowance.
        "yesterday",
        "today",
        "tomorrow",
        "tonight",
        "overnight",
        "now",
        "soon",
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
        "sunday",
        "january",
        "february",
        "march",
        "april",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
        "mon",
        "tue",
        "tues",
        "wed",
        "thu",
        "thur",
        "thurs",
        "fri",
        "sat",
        "sun",
        "jan",
        "feb",
        "mar",
        "apr",
        "jun",
        "jul",
        "aug",
        "sep",
        "sept",
        "oct",
        "nov",
        "dec",
        "midnight",
        "noon",
        "dawn",
        "dusk",
        "weekend",
        "morning",
        "afternoon",
        "evening",
        "winter",
        "spring",
        "summer",
        "autumn",
        "fortnight",
        "eod",
        // A quantity's closers. Position reads immediate adjacency,
        // so `5 checks plus` put the qualifier one noun away from
        // its number and did the work of `at least 5`; these words
        // quantify wherever they stand, which is why they're listed
        // rather than widening the window around every number and
        // refusing the gloss's own next word with them.
        "plus",
        "maximum",
        "minimum",
        "altogether",
        "total",
        // Quantifiers past the ones above, identity, and the
        // adjectives that place something in a sequence. The open
        // narrowing adjectives beside them — `pinned`, `new`,
        // `cached` — are the foreign-word allowance's price, since no
        // list of quantifiers will ever contain `pinned`.
        "numerous",
        "multiple",
        "various",
        "certain",
        "particular",
        "additional",
        "extra",
        "further",
        "other",
        "another",
        "same",
        "remaining",
        "countless",
        "innumerable",
        "last",
        "final",
        "next",
        "previous",
        "prior",
        "former",
        "latter",
        "initial",
        "ultimate",
        "penultimate",
        "preceding",
        "following",
        "thrice",
        "best",
        "worst",
        "halve",
        // The verbs that negate or soften a claim standing alone.
        // The open family around them is [`placed_words`]'s: anything
        // standing in front of `to` has to be a word the packet or
        // the draft already held, so `hesitate to` needs no entry
        // here. `stopped` stands beside `stop` because the fold
        // doesn't undo a doubled consonant.
        "fail",
        "refuse",
        "cease",
        "unable",
        "stop",
        "stopped",
        "seem",
        "appear",
        "lack",
    ];
    static FOLDED: std::sync::OnceLock<BTreeSet<String>> = std::sync::OnceLock::new();
    if FOLDED
        .get_or_init(|| LOAD_BEARING.iter().map(|held| folded_word(held)).collect())
        .contains(&word.folded)
    {
        return Some(format!("word:{}", word.folded));
    }
    if is_ordinal(&word.folded) {
        return Some(format!("ordinal:{}", word.folded));
    }
    if let Some(digits) = spelled_number(&word.folded) {
        return Some(digits.to_owned());
    }
    word.raw
        .chars()
        .any(|c| c.is_numeric())
        .then(|| word.raw.clone())
}
/// The load-bearing words and marks `text` carries, counted, with
/// what a target span covers set aside where the caller asks for
/// that.
///
/// Marks answer as a class too, and the class is everything past the
/// punctuation a gloss gets into a sentence with. Commas, stops,
/// colons, semicolons, brackets, dashes and Markdown's emphasis are
/// glue, so they don't count; every other mark does, which takes in
/// `%` and `<` beside scare quotes in any spelling, a `?` or a `!`
/// in front of the final stop, an ellipsis, a per-mille sign, a
/// fullwidth percent, `≈`, `∞`, and the zero-width and bidi marks
/// that would otherwise hide a word in plain sight. Naming the
/// marks that mattered is what left the lookalikes free, and there
/// are always more lookalikes. An apostrophe counts with the rest,
/// so a definition's `doesn't` travels while a contraction nobody
/// gave the gloss refuses.
///
/// A dash needs its position read rather than either answer whole.
/// Counting every hyphen would refuse the gloss's own punctuation,
/// and counting none is how `5` came back `-5`, so a hyphen, en dash
/// or em dash attached to the front of a number is a sign and counts
/// as one. A range isn't a sign: in `5-10` the dash stands attached
/// to a number on both sides, and the draft's own range keeps reading
/// as one. A spaced hyphen mid-sentence is a sign too, where a word
/// that isn't a number stands in front of it and a number behind it
/// (`grew - 5`), since a dash there isn't a bullet; the bullet in
/// `- 5 checks` and a spaced range (`5 - 10`) keep working, and a
/// hyphen a gloss used as its own dash in front of a definition's
/// number pays for the rule. What stays is scope punctuation — a claim parenthesised
/// whole, a colon moved into it, commas that turn a restrictive
/// clause loose — since those marks are the gloss's glue and telling
/// their scope apart is alignment work this pass doesn't take.
fn load_bearing_counts(text: &str, excluded: &[std::ops::Range<usize>]) -> BTreeMap<String, usize> {
    const GLUE: &[char] = &[
        ',', '.', ';', ':', '(', ')', '[', ']', '{', '}', '-', '–', '—', '*', '_', '`',
    ];
    let tokens = scan_tokens(text);
    let word_at = |at: usize| match tokens.get(at) {
        Some(ScannedToken::Word(word)) => Some(word),
        _ => None,
    };
    let mut counts = BTreeMap::new();
    for (at, token) in tokens.iter().enumerate() {
        let key = match token {
            ScannedToken::Word(word) if !intersects(&word.span, excluded) => load_bearing_key(word),
            ScannedToken::Mark(span, mark) if !intersects(span, excluded) => {
                let attached = matches!(mark, '-' | '–' | '—')
                    && word_at(at + 1)
                        .is_some_and(|after| after.span.start == span.end && is_number(after))
                    && !at
                        .checked_sub(1)
                        .and_then(word_at)
                        .is_some_and(|before| before.span.end == span.start && is_number(before));
                // `grew - 5`: a hyphen with a space in it, a word
                // that isn't a number in front and a number behind.
                // A bullet has no word in front of it here, and a
                // spaced range has a number.
                let spaced = *mark == '-'
                    && word_at(at + 1).is_some_and(is_number)
                    && at
                        .checked_sub(1)
                        .and_then(word_at)
                        .is_some_and(|before| !is_number(before));
                let sign = attached || spaced;
                if sign {
                    Some("sign".to_owned())
                } else if GLUE.contains(mark) {
                    None
                } else {
                    Some(format!("mark:{mark}"))
                }
            }
            _ => None,
        };
        if let Some(key) = key {
            *counts.entry(key).or_default() += 1;
        }
    }
    counts
}

/// The words `text` puts where a word carries the claim by standing
/// there, counted by folded form: in front of `to`, beside a number,
/// or in front of a colon (`#3464 daily-repair-pass`).
///
/// This is the rule an enumerated list couldn't be. Hedge verbs are
/// an open family — `seem to`, `tend to`, `used to`, `plan to`,
/// `struggle to`, `hesitate to` — and so are the words that qualify a
/// number, since the count deliberately leaves prepositions out as a
/// class and no list of units holds `cores` or `widgets`. What those
/// families share is a position rather than a spelling, so the check
/// asks about the position instead: a word standing in one of these
/// places has to be a word the draft or the packet already held, in
/// no greater number than they held it.
///
/// Asking for the word rather than for the same adjacency is what
/// keeps an honest gloss working. `waiting for the cache writer to
/// finish filing` puts `writer` in front of `to` where its definition
/// never did, and a parenthetical ending in a number puts a
/// definition's own word beside a draft number just as readily. Both
/// pass here, because the packet held those words. The price is the
/// wrong-run limit the counts already have: a packet verb may be
/// spent catenatively in the claim's run — `waiting to survive`
/// beside a definition that says `waiting until` — and a packet
/// preposition may qualify a draft number. That's narrower than an
/// open vocabulary, and it's named rather than hidden.
///
/// A colon's label joins them for the same reason. `False:`,
/// `Rumor:` and `update: reversed` are attribution by punctuation,
/// and the word in front of the colon is the whole of the trick,
/// while `quiesce: waiting until` keeps working because the draft
/// held `quiesce`. Attribution without the colon stays priced, since
/// `Users claim` and `the team hopes` are ordinary subjects and verbs
/// and no position tells them from a gloss's own.
///
/// Marks don't break adjacency, because `5% in 3 ms` and `fail, to`
/// shouldn't read differently from the same words set plainly, and a
/// citation does: a word on the far side of `[m:1]` isn't standing
/// beside anything here. One occurrence counts once however many of
/// these places it stands in, so the draft's own `5 checks to land`
/// doesn't owe the allowance two `checks`.
///
/// Adjacency is immediate, and that's the limit to name rather than
/// a class to claim. A determiner doesn't shield the word in front
/// of it — `beyond the 5` qualifies the number as plainly as
/// `beyond 5` — and a quantity's closers are listed words, but a
/// qualifier one noun away that nobody listed (`5 checks combined`,
/// `5 checks tops`), a citation between `hesitate` and `to`, and
/// scope punctuation such as `(False):` or `(5) percent` stay
/// priced. Widening the window whole would judge the gloss's own
/// next word beside every number, which is the honest work this
/// rule exists to keep.
fn placed_words(text: &str) -> BTreeMap<String, usize> {
    let tokens = scan_tokens(text);
    let mut placed: BTreeSet<usize> = BTreeSet::new();
    // Word token indices in reading order, with a citation standing
    // as a barrier between the words around it.
    let mut sequence: Vec<Option<usize>> = Vec::new();
    for (at, token) in tokens.iter().enumerate() {
        match token {
            ScannedToken::Word(_) => sequence.push(Some(at)),
            ScannedToken::Citation(_) => sequence.push(None),
            ScannedToken::Mark(_, ':') => {
                if let Some(before) = at.checked_sub(1) {
                    if matches!(tokens.get(before), Some(ScannedToken::Word(_))) {
                        placed.insert(before);
                    }
                }
            }
            ScannedToken::Mark(..) => {}
        }
    }
    let word_at = |at: usize| match tokens.get(at) {
        Some(ScannedToken::Word(word)) => Some(word),
        _ => None,
    };
    for pair in sequence.windows(2) {
        let (Some(before), Some(after)) = (pair[0], pair[1]) else {
            continue;
        };
        let (Some(first), Some(second)) = (word_at(before), word_at(after)) else {
            continue;
        };
        if second.raw == "to" || (is_number(second) && !is_number(first)) {
            placed.insert(before);
        }
        if is_number(first) && !is_number(second) {
            placed.insert(after);
        }
    }
    // A determiner in front of a number doesn't shield the word
    // before it: `beyond the 5` and `over our 5` qualify the number
    // the way `beyond 5` does, and the determiner itself is already
    // placed by the pair rule above.
    for triple in sequence.windows(3) {
        let (Some(before), Some(middle), Some(after)) = (triple[0], triple[1], triple[2]) else {
            continue;
        };
        let (Some(first), Some(second), Some(third)) =
            (word_at(before), word_at(middle), word_at(after))
        else {
            continue;
        };
        if is_number(third)
            && !is_number(first)
            && matches!(
                second.raw.as_str(),
                "the"
                    | "a"
                    | "an"
                    | "our"
                    | "your"
                    | "my"
                    | "his"
                    | "her"
                    | "its"
                    | "their"
                    | "this"
                    | "that"
                    | "these"
                    | "those"
            )
        {
            placed.insert(before);
        }
    }
    let mut counts = BTreeMap::new();
    for at in placed {
        if let Some(word) = word_at(at) {
            *counts.entry(vocabulary_key(&word.folded)).or_default() += 1;
        }
    }
    counts
}

/// A folded word with a short stem's final `e` gone too. The fold
/// keeps that `e` where the word is four letters, so `file` and
/// `files` answer apart, and a gloss conjugating its definition
/// beside a number shouldn't refuse for the fold's own edge.
fn vocabulary_key(folded: &str) -> String {
    match folded.strip_suffix('e') {
        Some(stem) if folded.len() > 3 => stem.to_owned(),
        _ => folded.to_owned(),
    }
}

/// Every word `text` holds, folded and counted, which is what
/// [`placed_words`] answers against.
fn vocabulary(text: &str) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for token in scan_tokens(text) {
        if let ScannedToken::Word(word) = token {
            *counts.entry(vocabulary_key(&word.folded)).or_default() += 1;
        }
    }
    counts
}

fn add_load_bearing(into: &mut BTreeMap<String, usize>, held: &BTreeMap<String, usize>) {
    for (key, count) in held {
        *into.entry(key.clone()).or_default() += count;
    }
}

/// What a packet permits a gloss to introduce, in the two forms the
/// check asks about: the load-bearing counts themselves, and every
/// word it held, since [`placed_words`] judges a position against
/// the words that were there rather than against a list.
#[derive(Default)]
struct LoadBearingAllowance {
    counts: BTreeMap<String, usize>,
    words: BTreeMap<String, usize>,
}

/// What a set of definitions permits a gloss to introduce: each term
/// and its definition together, since a gloss may bring a supporting
/// term's own name into the prose beside its meaning.
fn definitions_load_bearing<'a>(
    definitions: impl IntoIterator<Item = &'a Definition>,
) -> LoadBearingAllowance {
    let mut allowance = LoadBearingAllowance::default();
    for definition in definitions {
        for text in [&definition.term, &definition.definition] {
            add_load_bearing(&mut allowance.counts, &load_bearing_counts(text, &[]));
            add_load_bearing(&mut allowance.words, &vocabulary(text));
        }
    }
    allowance
}

/// Whether a changed sentence kept its load-bearing words and marks,
/// in both directions (`#3464 daily-repair-pass`).
///
/// Keeping the draft's words in their order doesn't stop an inserted
/// `not` or `999`, which is exactly how the delta review flipped a
/// claim behind an honest gloss, so additions answer here beside
/// drops. Negations and numbers were the whole of this until the
/// second delta review weakened and widened claims with hedges,
/// quantities, units and marks instead, and the third showed the
/// list that answered it missing the classes it was told to close,
/// so shape and position answer where they can now and
/// [`load_bearing_key`] says what's left to a list that names what
/// it holds rather than closing a class. The two directions take different baselines, and the
/// asymmetry carries weight. Drops are judged against the old
/// sentence with its target spans removed, because the subsequence
/// already covers a dropped word or mark and this look agrees with
/// it, while a numeric target like `step 3A` mustn't fail
/// its own replacement. Additions are judged against the whole old
/// sentence, targets included, since a numeric target used twice and
/// kept twice would otherwise exceed a packet allowance of one.
///
/// The allowance is this sentence's standing targets plus the
/// supporting definitions, never the whole packet, so one target's
/// `not` can't launder a flip in another target's sentence. Two
/// limits stay. Supporting provenance isn't in the plan, so a
/// supporting definition of a different target still counts here, and
/// counting is all this does, so a packet `may`, negation or verb
/// can still be spent in the wrong run of the right sentence.
/// Requiring it to stand
/// inside an inserted run holding definition words is a real option;
/// it costs alignment edge cases wherever a gloss word coincides with
/// a draft word, and this pass doesn't take it.
fn load_bearing_kept(
    old: &str,
    new: &str,
    targets: &[&Definition],
    supporting: &LoadBearingAllowance,
) -> bool {
    let spans = target_spans(old, targets);
    let standing = load_bearing_counts(new, &[]);
    if load_bearing_counts(old, &spans)
        .iter()
        .any(|(key, count)| standing.get(key).copied().unwrap_or(0) < *count)
    {
        return false;
    }
    let standing_targets = definitions_load_bearing(targets.iter().copied());
    let mut allowed = load_bearing_counts(old, &[]);
    add_load_bearing(&mut allowed, &supporting.counts);
    add_load_bearing(&mut allowed, &standing_targets.counts);
    if !standing
        .iter()
        .all(|(key, count)| *count <= allowed.get(key).copied().unwrap_or(0))
    {
        return false;
    }
    // Positions answer against words rather than counts, and only as
    // additions: the subsequence already owes the draft every word it
    // held, so a qualifier the draft had can't leave unnoticed except
    // where the gloss re-supplies it, which is the elision limit
    // `claim_kept` names.
    let mut words = vocabulary(old);
    add_load_bearing(&mut words, &supporting.words);
    add_load_bearing(&mut words, &standing_targets.words);
    placed_words(new)
        .iter()
        .all(|(word, count)| *count <= words.get(word).copied().unwrap_or(0))
}

/// How many distinct words of a definition a sentence carries, and
/// how many of those the rewrite is what put there. Requiring an
/// added word matters in both directions this serves: words the draft
/// already had nearby don't become a gloss because the model added
/// `today`, and a draft sentence that already mentioned the cache
/// can't let a bare deletion claim the cache as its replacement.
fn definition_words_present(old: &str, new: &str, definition: &Definition) -> (usize, usize) {
    let wanted = definition_words(definition);
    let old_words = content_words(old);
    let new_words = content_words(new);
    let old_counts = word_counts(&old_words);
    let new_counts = word_counts(&new_words);
    let total = wanted
        .iter()
        .filter(|word| new_counts.contains_key(word.as_str()))
        .count();
    let added = wanted
        .iter()
        .filter(|word| {
            new_counts.get(word.as_str()).copied().unwrap_or(0)
                > old_counts.get(word.as_str()).copied().unwrap_or(0)
        })
        .count();
    (total, added)
}

/// Whether a rewrite's sentence explains a target the draft's didn't.
/// The sentence has to carry the definition's substance, and the
/// rewrite has to be what put it there.
fn gloss_added(old: &str, new: &str, definition: &Definition) -> bool {
    let wanted = definition_words(definition).len();
    if wanted == 0 {
        return false;
    }
    let (total, added) = definition_words_present(old, new, definition);
    let needed = substance_needed(wanted);
    total >= needed && (added >= needed.min(2) || (total == wanted && added >= 1))
}

/// Whether the words a changed sentence gained are the packet's own.
/// Keeping the draft's claim isn't enough on its own, because a
/// rewrite can keep every word of it and append a new claim beside
/// the gloss. A little paraphrase around the definition is ordinary,
/// so up to three foreign content words pass where the definition's
/// words carry the change.
///
/// That allowance is the residual, and the sentence that names it
/// has to be a property of the count rather than the powers somebody
/// happened to probe, because each enumeration so far stopped short
/// of the next ordinary word. Up to three foreign content words,
/// together with the grammar the count doesn't charge for, can
/// change what a claim asserts — its quantity included, wherever the
/// listed words and immediate position don't reach — or stand a
/// short claim beside it. One word does a surprising amount of that
/// work in `It is false that bookmarks survive`, and the same frame
/// takes a word that makes the fact uncertain, required or intended
/// instead; `for everyone` moves a claim the other way from
/// `pinned`, and `and so` charges the count nothing at all. Listing
/// those words would only move the boundary to the next spelling,
/// and no rule short of refusing foreign words whole tells any of
/// them from the glue a paraphrase needs, so the tests pin spellings
/// on each side and the claim stops at the property.
/// The seven-word revenue story the shipped test refuses is refused
/// for its length and its `doubled`; a three-word second claim isn't,
/// which is what the sentence here used to claim otherwise.
fn added_words_are_the_packets(old: &str, new: &str, packet: &[Definition]) -> bool {
    const GLUE: &[&str] = &["call", "known", "mea", "mean", "namely"];
    let allowed: BTreeSet<String> = packet
        .iter()
        .flat_map(|definition| {
            definition_words(definition)
                .into_iter()
                .chain(content_words(&definition.term))
        })
        .chain(GLUE.iter().map(|word| (*word).to_owned()))
        .collect();
    let old_words = content_words(old);
    let new_words = content_words(new);
    let old_counts = word_counts(&old_words);
    let mut added = 0;
    let mut foreign = 0;
    for (word, count) in word_counts(&new_words) {
        let gained = count.saturating_sub(old_counts.get(word).copied().unwrap_or(0));
        added += gained;
        if !allowed.contains(word) {
            foreign += gained;
        }
    }
    foreign <= 3 && foreign * 3 <= added
}

/// Judge one repair rewrite against the draft it would replace
/// (`#3464 daily-repair-pass`).
///
/// Model output is the untrusted input here, so the prompt's
/// instructions aren't the check. Length answers first, before
/// anything scans the rewrite against the glossary, because the
/// call's own bound is the only thing standing between a pathological
/// answer and a mature glossary's worth of work. Sections and the
/// ordered citation sequence of each section come next, counts
/// included, so a citation can't move between claims or shed a
/// second use. The gloss itself is a sentence-scoped diff: the same
/// sentences in the same order, every sentence that used no target
/// copied exactly, every changed sentence keeping the draft's words, marks
/// and citations in their old order, with nothing load-bearing added
/// beyond its definitions or dropped at all and no word the draft or
/// the packet didn't hold standing in front of `to`, beside a number
/// or in front of a colon, and each target
/// answering for the sentence the reader first met it in — glossed
/// with its definition's substance where it still stands there, or
/// replaced by at least one definition word the rewrite added where
/// it's gone. A changed answer that did none of that isn't a repair,
/// however well shaped it is. Neither is one that changed the claim
/// in a way the shape, position and listed words can see, which is a
/// smaller promise than the sentence here used to make, since the
/// allowance below can change a claim in ways none of them reach.
///
/// What this can't judge stays named, and the biggest piece of it is
/// a property rather than an example. Up to three foreign content
/// words may ride on an honest gloss, together with the grammar the
/// count doesn't charge for, and that much can change what a claim
/// asserts — its quantity included, wherever the listed words and
/// immediate position don't reach — or stand a short claim beside
/// it. `It is false that …` is one spelling of that and an inserted
/// `zeta` is the least of it, so neither stands for the whole.
/// A keyword's worth of definition words worked into a sentence in
/// the wrong sense passes too, wherever the gloss attaches, because
/// deciding sense is the second model call this pass exists not to
/// make. The gloss can spend the draft's grammar where it re-supplies
/// a token in a matching position, a packet hedge, negation or verb
/// can be spent in the wrong run of the right sentence, and relative
/// fragments, scope punctuation, anything that names a number
/// outside the digits and spelled system through quadrillion the
/// code holds, and a Cyrillic lookalike for `not` all stand beside
/// them; a quantity the list and adjacency don't reach isn't a
/// second residual there, since the property above already carries
/// it.
/// [`claim_kept`], [`load_bearing_key`], [`placed_words`] and
/// [`added_words_are_the_packets`] say which rule leaves which piece.
///
/// The other direction costs something too, and free paraphrase pays
/// most of it. A gloss written in the definition's own words works,
/// while one that reaches for `can`, `just`, `still`, an adverb of
/// its own, an `-ly` noun such as `family`, `in other words`, or a
/// noun the packet didn't hold in front of `to` refuses on that
/// incidental word before the foreign-word allowance gets a say,
/// which is why the prompt asks for the definition's words rather
/// than listing categories. A verb conjugated or made to agree
/// around a replacement, a reformatted number, an article adjusted,
/// punctuation normalised and a claim reordered for readability fail
/// the same way. That cost lands on the draft standing, which is the
/// safe side for an unattended summary, and nobody has measured how
/// often a live model pays it.
///
/// # Errors
///
/// The rejection's name, as the receipt files it.
pub fn validate_summary_rewrite(
    draft: &str,
    rewrite: &str,
    check: &SummaryCheck,
    plan: &RepairPlan,
    unknown_terms: &[String],
    warmup_terms: &[String],
) -> Result<(), &'static str> {
    if rewrite.trim() == draft.trim() {
        return Err("unchanged");
    }
    let packet_chars: usize = plan
        .definitions
        .iter()
        .map(|held| held.term.chars().count() + held.definition.chars().count() + 6)
        .sum();
    if rewrite.chars().count() > draft.chars().count() + packet_chars + 400 {
        return Err("too_large");
    }
    if rewrite.chars().count() * 3 < draft.chars().count() * 2 {
        // Glossing a few terms doesn't shrink a summary by a third.
        // Something that did has dropped claims no citation check can
        // see, because uncited claims leave no token behind.
        return Err("too_short");
    }
    let Some((draft_product, draft_ops)) = crate::catchup::product_ops_sections(draft) else {
        return Err("sections");
    };
    let Some((product, ops)) = crate::catchup::product_ops_sections(rewrite) else {
        return Err("sections");
    };
    for (old, new) in [(&draft_product, &product), (&draft_ops, &ops)] {
        if crate::catchup::citation_sequence(old) != crate::catchup::citation_sequence(new) {
            return Err("citations");
        }
    }
    let mut pairs: Vec<(String, String)> = Vec::new();
    for (old, new) in [(&draft_product, &product), (&draft_ops, &ops)] {
        let (old, new) = (sentence_units(old), sentence_units(new));
        if old.len() != new.len() {
            return Err("sentences_changed");
        }
        pairs.extend(old.into_iter().zip(new));
    }
    let targets: Vec<&Definition> = plan
        .receipt
        .target_keys
        .iter()
        .filter_map(|key| {
            plan.definition_keys
                .iter()
                .position(|held| held == key)
                .and_then(|at| plan.definitions.get(at))
        })
        .collect();
    if targets.len() != plan.receipt.target_keys.len() {
        return Err("target_unglossed");
    }
    // The supporting definitions' allowance, counted once. Each
    // sentence adds its own standing targets beside this, so a
    // target's negation stays in the sentences that target stands in.
    let supporting = definitions_load_bearing(
        plan.definition_keys
            .iter()
            .zip(&plan.definitions)
            .filter(|(key, _)| !plan.receipt.target_keys.contains(key))
            .map(|(_, definition)| definition),
    );
    for (old, new) in &pairs {
        if old == new {
            continue;
        }
        let standing: Vec<&Definition> = targets
            .iter()
            .copied()
            .filter(|definition| occurrences(old, &definition.term, definition.case_sensitive) > 0)
            .collect();
        if standing.is_empty() {
            return Err("sentences_changed");
        }
        // The subsequence below covers this, but the sequence keeps
        // its own refusal name: a dropped or swapped citation reads
        // `citations`, while one that merely moved across a word
        // reads `claim_changed`.
        if crate::catchup::citation_sequence(old) != crate::catchup::citation_sequence(new) {
            return Err("citations");
        }
        if !claim_kept(old, new, &standing) || !load_bearing_kept(old, new, &standing, &supporting)
        {
            return Err("claim_changed");
        }
    }
    // The first sentence of the draft answers for each target, not
    // the first sentence the rewrite left it in. Anchoring on the new
    // text let a term deleted bare from its first use pass on a proper
    // gloss later, and a term deleted everywhere pass on nothing at
    // all. One added definition word is the bar where the term is
    // gone, rather than the gloss threshold: `the wait` is a plain
    // replacement working, and it separates that from nothing.
    let old_units: Vec<String> = pairs.iter().map(|(old, _)| old.clone()).collect();
    for definition in &targets {
        let Some(at) = first_use(&old_units, definition) else {
            return Err("target_unglossed");
        };
        let (old, new) = &pairs[at];
        let explained = if occurrences(new, &definition.term, definition.case_sensitive) > 0 {
            old != new && gloss_added(old, new, definition)
        } else {
            definition_words_present(old, new, definition).1 >= 1
        };
        if !explained {
            return Err("target_unglossed");
        }
    }
    // The foreign-word allowance keeps running last, after the target
    // loop, so a change that glossed nothing reads `target_unglossed`
    // rather than as a claim that moved. `today` isn't that case any
    // more: the listed date words answered earlier, beside the
    // negations and numbers, so adding one reads `claim_changed`
    // however bare the term stayed.
    if pairs
        .iter()
        .any(|(old, new)| old != new && !added_words_are_the_packets(old, new, &plan.definitions))
    {
        return Err("claim_changed");
    }
    // The draft's terms, plus the packet's own, which may join the
    // prose as glosses. This scan runs last, on text the bounds above
    // already admitted.
    let allowed: BTreeSet<&TermKey> = check
        .terms
        .iter()
        .map(|term| &term.key)
        .chain(plan.definition_keys.iter())
        .collect();
    let rewritten = check_terms_in(
        rewrite,
        &definitions_by_key(&plan.final_definitions),
        unknown_terms,
        warmup_terms,
    );
    if rewritten
        .terms
        .iter()
        .any(|term| !allowed.contains(&term.key))
    {
        return Err("new_terms");
    }
    Ok(())
}

fn mentions(content: &str, term: &str) -> bool {
    crate::glossary_query::bounded_contains(
        &crate::glossary_query::match_fold(content),
        &crate::glossary_query::match_fold(term),
    )
}

/// The sources one term carries, with room reserved both ways: two
/// period messages, three hits the model actually saw, then whatever
/// is left backfills. Front-clipping period usages first used to undo
/// the evidence narrowing entirely, because five usages left no slot
/// for a single hit. Dedupe runs throughout, by bridge message id.
///
/// The order the sources stand in is part of the reservation. The
/// split sheds sources from the end under a tight cap, so the hits a
/// model saw come first and the period's usages after them; the
/// reservation order alone put evidence last, and shrinking then
/// dropped every hit before it touched a usage. A message that is
/// both a usage and a hit counts as a hit, since the model saw it.
fn choose_sources(
    period: Vec<crate::definition_requests::DefinitionSource>,
    evidence: Vec<crate::definition_requests::DefinitionSource>,
) -> Vec<crate::definition_requests::DefinitionSource> {
    let mut chosen: Vec<crate::definition_requests::DefinitionSource> = Vec::new();
    let take = |list: &[crate::definition_requests::DefinitionSource],
                count: usize,
                chosen: &mut Vec<crate::definition_requests::DefinitionSource>| {
        let mut taken = 0;
        for source in list {
            if taken >= count || chosen.len() >= crate::definition_requests::MAX_SOURCES {
                return;
            }
            if !chosen
                .iter()
                .any(|seen| seen.message_id == source.message_id)
            {
                chosen.push(source.clone());
                taken += 1;
            }
        }
    };
    take(&period, 2, &mut chosen);
    take(&evidence, 3, &mut chosen);
    take(&period, usize::MAX, &mut chosen);
    take(&evidence, usize::MAX, &mut chosen);
    // Selection settled, order for the split: evidence in its own
    // order, then the usages that weren't hits in theirs.
    let held: BTreeSet<&str> = chosen
        .iter()
        .map(|source| source.message_id.as_str())
        .collect();
    let mut ordered: Vec<crate::definition_requests::DefinitionSource> = Vec::new();
    for source in evidence.iter().chain(&period) {
        if held.contains(source.message_id.as_str())
            && !ordered
                .iter()
                .any(|seen| seen.message_id == source.message_id)
        {
            ordered.push(source.clone());
        }
    }
    ordered
}

/// The checked key this run's batch held for `term`, where exactly
/// one term of the batch spelled it that way. The envelope split and
/// the driver answer in names, because the wire carries no key, and
/// matching an ambiguous name back by spelling would invent the very
/// identity the key exists to carry; an ambiguous or unknown name
/// keeps an empty key instead.
fn asked_key(asked: &[Unresolved], term: &str) -> TermKey {
    let mut matching = asked.iter().filter(|held| held.term == term);
    match (matching.next(), matching.next()) {
        (Some(held), None) => held.key.clone(),
        _ => String::new(),
    }
}

fn unasked_terms(
    asked: &[Unresolved],
    terms: &[String],
    reason: UnattemptedReason,
) -> Vec<UnattemptedTerm> {
    terms
        .iter()
        .map(|term| UnattemptedTerm {
            key: asked_key(asked, term),
            term: term.clone(),
            reason,
        })
        .collect()
}

/// File one day's batch and post it into the week's thread.
///
/// Intent before the external side effect, with learning's receipt so
/// far in the same save, as the prose question already had it. The
/// terms this run won't ask are named with their reasons rather than
/// dropped: a term already standing in an earlier thread, one the
/// agent called not a term, one asked too recently, and one that has
/// had its asks are four different facts, and only the last means the
/// loop has given up on it. Their receipts carry the checked key, but
/// the standing and attempt questions below still go by normalized
/// name, because that state outlives the run and carries no key yet;
/// [`Unresolved`] says what closing that half would take.
#[allow(clippy::too_many_lines)]
async fn ask_coding_agent(
    state: &AppState,
    channel: &ChannelInfo,
    request: &LearningRequest<'_>,
    unresolved: Vec<Unresolved>,
    glossary: &mut ChannelGlossary,
    receipt: &mut LearningReceipt,
    host: &mut Host<'_>,
) {
    let now_ms = request.now_ms;
    // No standing batch blocks today's. Pending already spent the
    // day's envelope budget oldest first, which is what keeps a week
    // of backlog from meeting the bridge's daily cap on the day the
    // provider recovers; today's terms simply stand unposted where
    // the budget ran out, and they'll expire or post in their turn.
    let standing: Vec<String> = glossary
        .pending_question
        .iter()
        .flat_map(|pending| pending.terms.iter().map(|term| normalize(term)))
        .chain(
            glossary
                .pending_requests
                .iter()
                .flat_map(|held| held.terms.iter().map(|term| term.normalized.clone())),
        )
        .collect();
    let mut asked: Vec<Unresolved> = Vec::new();
    for held in unresolved {
        let norm = normalize(&held.term);
        let attempt = glossary
            .definition_attempts
            .iter()
            .find(|seen| seen.normalized == norm);
        let reason = if standing.contains(&norm) {
            Some(UnattemptedReason::StandingRequest)
        } else if attempt.is_some_and(|seen| {
            seen.verdict == Some(crate::definition_requests::AnswerVerdict::NotATerm)
        }) {
            Some(UnattemptedReason::NotATerm)
        } else if attempt
            .is_some_and(|seen| seen.attempts >= crate::definition_requests::MAX_ATTEMPTS)
        {
            Some(UnattemptedReason::AttemptLimit)
        } else if attempt.is_some_and(|seen| {
            matches!(
                seen.verdict,
                Some(
                    crate::definition_requests::AnswerVerdict::Unknown
                        | crate::definition_requests::AnswerVerdict::Ambiguous
                )
            ) && now_ms.saturating_sub(seen.last_answered_ms.unwrap_or(seen.last_asked_ms))
                < crate::definition_requests::REASK_AFTER_MS
        }) {
            Some(UnattemptedReason::ReaskTooSoon)
        } else {
            None
        };
        match reason {
            Some(reason) => receipt.unasked.push(UnattemptedTerm {
                term: held.term,
                key: held.key,
                reason,
            }),
            None => asked.push(held),
        }
    }
    if asked.is_empty() {
        return;
    }
    let kind = crate::definition_requests::bridge_kind(state, channel)
        .expect("asking_refusal already judged the provider");
    let week = crate::definition_requests::week_of(state, now_ms);
    let stem = crate::definition_requests::stem(
        "daily-glossary",
        channel.id.as_str(),
        &now_ms.to_string(),
    );
    let mut terms = Vec::new();
    for (index, held) in asked.iter().enumerate() {
        // The period's own messages, where the term was met, beside
        // the evidence the resolver actually showed a model, with
        // slots reserved both ways. The retrieval list alone would
        // point at link-target hits and sources past the evidence cut,
        // so a source only travels where its excerpt stands and names
        // the term. Excerpts don't cross channels either: retrieval
        // still searches everywhere for the model, but the weekly
        // thread is readable by this channel's members, so another
        // channel's words don't get reposted into it.
        let period: Vec<&Message> = request
            .messages
            .iter()
            .filter(|message| mentions(&message.content, &held.term))
            .collect();
        let period_sources: Vec<_> = period
            .iter()
            .filter_map(|message| {
                // The whole message goes in: `source_of` clips around
                // the term and then checks the excerpt still names it,
                // so a long message's opening can't travel as evidence
                // for words it doesn't contain.
                crate::definition_requests::source_of(state, message, &held.term, &message.content)
            })
            .collect();
        let evidence_sources: Vec<_> = held
            .evidence
            .iter()
            .filter(|evidence| {
                !evidence.excerpt.is_empty() && mentions(&evidence.excerpt, &held.term)
            })
            .filter_map(|evidence| {
                let message = evidence.message.as_ref()?;
                (message.channel_id == channel.id)
                    .then(|| {
                        crate::definition_requests::source_of(
                            state,
                            message,
                            &held.term,
                            &evidence.excerpt,
                        )
                    })
                    .flatten()
            })
            .collect();
        let sources = choose_sources(period_sources, evidence_sources);
        let threads: BTreeSet<String> = period
            .iter()
            .filter_map(|message| crate::definition_requests::thread_of(kind, message))
            .collect();
        let record = attempt_mut(glossary, &held.term);
        record.attempts += 1;
        record.last_asked_ms = now_ms;
        record.term.clone_from(&held.term);
        record.verdict = None;
        record.last_answered_ms = None;
        let attempt = record.attempts;
        terms.push(crate::definition_requests::DefinitionTerm {
            term: held.term.clone(),
            normalized: normalize(&held.term),
            correlation_id: format!("{stem}-t{}", index + 1),
            attempt,
            met_on: crate::definition_requests::date_of(
                state,
                period
                    .first()
                    .and_then(|message| message.created_ms())
                    .unwrap_or(now_ms),
            ),
            period: crate::definition_requests::DefinitionPeriod {
                from: crate::clock::iso_from_ms(request.period.0),
                until: crate::clock::iso_from_ms(request.period.1),
            },
            scope: crate::definition_requests::DefinitionScope {
                channel_id: channel.id.as_str().to_owned(),
                thread_id: (threads.len() == 1)
                    .then(|| {
                        crate::definition_requests::bridge_thread(
                            channel.id.as_str(),
                            threads.first().expect("one thread"),
                        )
                    })
                    .filter(|held| crate::definition_requests::valid_resource(held)),
            },
            dangling_reason: held.reason,
            dependencies_tried: held.dependencies.clone(),
            sources,
        });
    }
    receipt.question_terms = terms.iter().map(|term| term.term.clone()).collect();
    glossary
        .pending_requests
        .push(crate::definition_requests::PendingDefinitionRequest {
            week,
            thread_id: None,
            root_message_id: None,
            asked_ms: now_ms,
            terms,
            posts: Vec::new(),
            examined_prose: BTreeMap::new(),
        });
    let index = glossary.pending_requests.len() - 1;
    if let Err(why) = (host.persist)(glossary, Some(receipt)) {
        // Nothing posted and nothing stands on disk, so the attempts
        // come back off too: a term shouldn't spend one of its two
        // asks on a save that failed.
        let batch = glossary.pending_requests.remove(index);
        for term in &batch.terms {
            let record = attempt_mut(glossary, &term.term);
            record.attempts = record.attempts.saturating_sub(1);
        }
        let terms = receipt.question_terms.clone();
        receipt.question_terms.clear();
        note_failure(
            state,
            glossary,
            format!("glossary intent wasn't filed: {why}"),
        );
        receipt.unasked.extend(unasked_terms(
            &asked,
            &terms,
            UnattemptedReason::IntentNotFiled,
        ));
        return;
    }
    let driven = drive_request(
        state,
        channel,
        glossary,
        index,
        now_ms,
        Some(&*receipt),
        host,
    )
    .await;
    receipt.requests_posted = driven.posted;
    receipt.weekly_thread = glossary.pending_requests[index].thread_id.clone();
    // Exact about a partial batch: the question carries only the
    // terms whose own envelope landed, beside the count that did,
    // and the rest stand unasked with their own reasons. Attempts for
    // too-large terms were already refunded where the split removed
    // them.
    receipt.question_posted = driven.posted > 0;
    receipt.unasked.extend(unasked_terms(
        &asked,
        &driven.too_large,
        UnattemptedReason::EnvelopeTooLarge,
    ));
    receipt
        .unasked
        .extend(driven.deferred.iter().cloned().map(|mut held| {
            if held.key.is_empty() {
                held.key = asked_key(&asked, &held.term);
            }
            held
        }));
    let unposted: BTreeSet<&str> = driven
        .too_large
        .iter()
        .map(String::as_str)
        .chain(driven.deferred.iter().map(|held| held.term.as_str()))
        .collect();
    receipt
        .question_terms
        .retain(|term| !unposted.contains(term.as_str()));
    if glossary.pending_requests[index].terms.is_empty() {
        glossary.pending_requests.remove(index);
    }
    if let Err(why) = (host.persist)(glossary, Some(receipt)) {
        tracing::error!(channel = %channel.id, why = %why, "daily glossary receipt save failed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(term: &str, definition: &str, origin: Origin, sourced: bool) -> Definition {
        Definition {
            term: term.to_owned(),
            definition: definition.to_owned(),
            origin,
            sourced,
            case_sensitive: false,
            source: None,
            dependencies: Vec::new(),
        }
    }

    fn reviewed(term: &str, definition: &str) -> Definition {
        held(term, definition, Origin::Reviewed, true)
    }

    fn learned(term: &str, definition: &str) -> Definition {
        held(term, definition, Origin::Learned, true)
    }

    fn glossary_file(name: &str, definitions: &[Definition]) -> WarmupFile {
        let mut text = String::from("# glossary\n");
        for held in definitions.iter().filter(|h| h.origin == Origin::Reviewed) {
            let mark = if held.case_sensitive {
                " [case-sensitive]"
            } else {
                ""
            };
            text.push_str(&format!("- **{}**{mark}: {}\n", held.term, held.definition));
        }
        WarmupFile {
            name: name.to_owned(),
            text,
        }
    }

    fn kept_terms(warmup: &Warmup) -> Vec<&str> {
        warmup.kept.iter().map(|term| term.term.as_str()).collect()
    }

    fn reason(warmup: &Warmup, term: &str) -> Option<OmissionReason> {
        warmup
            .omitted
            .iter()
            .find(|held| held.term == term)
            .map(|held| held.reason)
    }

    #[test]
    fn a_closure_arrives_whole_across_the_headings() {
        // `lane` is reviewed and leans on a learned term the window never
        // uses, which is exactly the case a reserved text split couldn't
        // carry: the dependency has to arrive under its own unreviewed
        // heading, or `lane` arrives explaining pidgin with pidgin.
        let definitions = vec![
            reviewed("lane", "one workstream the moonbase sweep keeps clean"),
            reviewed("gate", "the validation run a change must pass"),
            learned("moonbase", "the nightly cache sweep"),
        ];
        let files = vec![glossary_file("team.md", &definitions)];
        let warmup = assemble_warmup(
            &files,
            &definitions,
            "the lane landed, the lane again",
            6_000,
            7,
        );
        assert_eq!(kept_terms(&warmup), ["lane", "gate", "moonbase"]);
        assert_eq!(
            warmup.kept[2].occurrences, 0,
            "the closure pulled it in, not the window"
        );
        assert!(
            warmup.text.contains("## Reference: team.md"),
            "{}",
            warmup.text
        );
        assert!(
            warmup.text.contains("learned-glossary (unreviewed)"),
            "{}",
            warmup.text
        );
        assert!(warmup.text.contains("- moonbase — the nightly cache sweep"));
        assert!(warmup.omitted.is_empty(), "{:?}", warmup.omitted);
    }

    #[test]
    fn a_dependency_an_answer_named_joins_the_closure() {
        // `#3455`: the definition's words never spell the dependency,
        // because the agent named it in the fence instead. A defined
        // one arrives with the term, a missing one keeps the term out
        // whole, and a shadowed spelling aliases to the reviewed entry
        // covering it rather than dropping the term.
        let mut moonbase = learned("moonbase", "the nightly cache sweep");
        moonbase.dependencies = vec!["gate".to_owned()];
        let mut harbor = learned("harbor", "the place lanes wait");
        harbor.dependencies = vec!["splice".to_owned()];
        let mut alpha = learned("alpha", "the sweep itself");
        alpha.dependencies = vec!["dagrun".to_owned()];
        let definitions = vec![
            reviewed("gate", "the validation run"),
            reviewed("dag-run", "the validation runner"),
            learned("dagrun", "a machine gloss for the runner"),
            moonbase,
            harbor,
            alpha,
        ];
        let files = vec![glossary_file("team.md", &definitions)];
        let warmup = assemble_warmup(&files, &definitions, "moonbase harbor alpha", 6_000, 7);
        assert!(kept_terms(&warmup).contains(&"moonbase"), "{}", warmup.text);
        assert!(kept_terms(&warmup).contains(&"gate"), "{}", warmup.text);
        assert!(kept_terms(&warmup).contains(&"alpha"), "{}", warmup.text);
        assert!(kept_terms(&warmup).contains(&"dag-run"), "{}", warmup.text);
        assert_eq!(
            reason(&warmup, "harbor"),
            Some(OmissionReason::MissingDependency),
            "a dependency nobody has defined isn't plain English"
        );
        assert!(!warmup.text.contains("harbor —"), "{}", warmup.text);
    }

    #[test]
    fn a_closure_that_doesnt_fit_is_omitted_whole() {
        let definitions = vec![
            reviewed(
                "alpha",
                &format!("the moonbase job {}", "with a long story ".repeat(12)),
            ),
            reviewed("gamma", "a short gloss"),
            learned("moonbase", &"the nightly sweep ".repeat(12)),
        ];
        let files = vec![glossary_file("team.md", &definitions)];
        let warmup = assemble_warmup(&files, &definitions, "alpha alpha alpha gamma", 340, 7);
        assert_eq!(kept_terms(&warmup), ["gamma"], "{}", warmup.text);
        assert_eq!(reason(&warmup, "alpha"), Some(OmissionReason::Budget));
        assert!(
            !warmup.text.contains("moonbase"),
            "no dependency stranded without its term: {}",
            warmup.text
        );
        assert_eq!(
            reason(&warmup, "moonbase"),
            None,
            "it closes the omitted alpha, but it neither occurred nor closed anything that arrived"
        );
        assert!(warmup.text.chars().count() <= 340, "{}", warmup.text);
    }

    #[test]
    fn moved_sources_and_reviewed_wins_stay_out_while_cycles_arrive_whole() {
        let definitions = vec![
            reviewed("lane", "one workstream the moonbase sweep keeps clean"),
            reviewed("alpha", "the beta thing"),
            reviewed("beta", "the alpha thing"),
            reviewed("dag-run", "the validation runner"),
            reviewed("plain", "ordinary work"),
            held("moonbase", "a dangling old gloss", Origin::Learned, false),
            learned("dagrun", "a machine gloss for the runner"),
        ];
        let files = vec![glossary_file("team.md", &definitions)];
        let window = "lane alpha beta dag-run plain moonbase dagrun";
        let warmup = assemble_warmup(&files, &definitions, window, 6_000, 7);
        assert_eq!(
            kept_terms(&warmup),
            ["alpha", "beta", "dag-run", "plain"],
            "the circle arrives together: {}",
            warmup.text
        );
        assert_eq!(
            reason(&warmup, "moonbase"),
            Some(OmissionReason::InaccessibleSource),
            "the metric calls it ungrounded, so the warm-up won't teach it"
        );
        assert_eq!(
            reason(&warmup, "lane"),
            Some(OmissionReason::MissingDependency)
        );
        assert_eq!(
            reason(&warmup, "dagrun"),
            Some(OmissionReason::ReviewedWins)
        );
        assert!(
            !warmup.text.contains("dangling old gloss"),
            "{}",
            warmup.text
        );
        assert!(!warmup.text.contains("machine gloss"), "{}", warmup.text);
        // The standing receipt names the omissions the window used and
        // counts every one of them by reason.
        let receipt = warmup.receipt();
        assert_eq!(receipt.omitted_in_window.len(), 3);
        assert_eq!(receipt.omitted_by_reason["missing_dependency"], 1);
        assert_eq!(receipt.omitted_by_reason["inaccessible_source"], 1);
    }

    #[test]
    fn matching_is_by_words_and_case_not_substrings() {
        let mut discuss = reviewed("Discuss", "the summary agent");
        discuss.case_sensitive = true;
        let definitions = vec![
            reviewed("gate", "the validation run"),
            reviewed("lane", "one workstream"),
            discuss,
            learned("moonbase", "the nightly sweep"),
        ];
        let files = vec![glossary_file("team.md", &definitions)];
        let window = "gateway gateway gateway, one lane, discuss it, moonbases everywhere";
        let warmup = assemble_warmup(&files, &definitions, window, 6_000, 7);
        assert_eq!(
            kept_terms(&warmup),
            ["lane", "Discuss", "gate"],
            "one real hit outranks three substrings: {:?}",
            warmup.kept
        );
        assert!(warmup
            .kept
            .iter()
            .all(|term| term.term == "lane" || term.occurrences == 0));
        assert_eq!(
            reason(&warmup, "moonbase"),
            None,
            "a learned row inside another word wasn't considered"
        );
    }

    #[test]
    fn a_duplicate_across_files_arrives_once_from_the_first() {
        let first = reviewed("lane", "the first gloss");
        let second = reviewed("Lane", "the second gloss");
        let definitions = vec![first.clone(), second.clone()];
        let files = vec![
            glossary_file("a.md", std::slice::from_ref(&first)),
            glossary_file("b.md", std::slice::from_ref(&second)),
        ];
        let warmup = assemble_warmup(&files, &definitions, "lane", 6_000, 7);
        assert_eq!(
            warmup.text.matches("- lane —").count(),
            1,
            "{}",
            warmup.text
        );
        assert!(
            warmup.text.contains("## Reference: a.md"),
            "{}",
            warmup.text
        );
        assert!(!warmup.text.contains("second gloss"), "{}", warmup.text);
        assert!(
            !warmup.text.contains("## Reference: b.md"),
            "{}",
            warmup.text
        );
        // Punctuation variants inside the reviewed files aren't normalized
        // duplicates, and the changelog says only the normalized kind
        // collapses.
        let definitions = vec![
            reviewed("dag-run", "the validation runner"),
            reviewed("dagrun", "another gloss for the runner"),
        ];
        let files = vec![glossary_file("team.md", &definitions)];
        let warmup = assemble_warmup(&files, &definitions, "dag-run dagrun", 6_000, 7);
        assert_eq!(kept_terms(&warmup), ["dag-run", "dagrun"]);
    }

    #[test]
    fn a_shadowed_spelling_aliases_its_mentions_to_the_reviewed_key() {
        // The cold review's shape, at budgets where luck can't cover it. A
        // lookup for `dagrun` can learn that spelling beside a reviewed
        // `dag-run`, and deleting the row before building edges used to
        // print alpha alone, teaching it by a name nothing defined.
        let long = "the validation runner with a very long story ".repeat(10);
        for shadowed in [
            held("dagrun", "a dangling machine gloss", Origin::Learned, false),
            learned("dagrun", "the alpha machine"),
        ] {
            let definitions = vec![
                reviewed("alpha", "the dagrun sweep"),
                reviewed("gamma", &"a competing gloss ".repeat(8)),
                reviewed("dag-run", &long),
                shadowed,
            ];
            let files = vec![glossary_file("team.md", &definitions)];
            // The window never uses the shadowed spelling either, so the
            // alias can't ride on the row being considered on its own.
            let window = format!("{}{}", "alpha ".repeat(10), "gamma ".repeat(5));
            let warmup = assemble_warmup(&files, &definitions, &window, 700, 7);
            assert_eq!(
                kept_terms(&warmup),
                ["alpha", "dag-run"],
                "the closure pulled dag-run in ahead of gamma: {}",
                warmup.text
            );
            assert_eq!(reason(&warmup, "gamma"), Some(OmissionReason::Budget));
            assert_eq!(reason(&warmup, "dagrun"), None, "it never occurred");
            // Where the closure itself doesn't fit, alpha stays out whole
            // rather than arriving with a dangling name.
            let warmup = assemble_warmup(&files, &definitions, &window, 350, 7);
            assert_eq!(reason(&warmup, "alpha"), Some(OmissionReason::Budget));
            assert!(!kept_terms(&warmup).contains(&"alpha"), "{}", warmup.text);
        }
        // The alias runs one way. A sourced shadowed row defined by alpha
        // doesn't make the reviewed entry lean on alpha, so a moved
        // dependency of alpha's can't keep `dag-run` out.
        let definitions = vec![
            reviewed("alpha", "the dagrun sweep moonbase keeps"),
            reviewed("dag-run", "the validation runner"),
            learned("dagrun", "the alpha machine"),
            held("moonbase", "a dangling old gloss", Origin::Learned, false),
        ];
        let files = vec![glossary_file("team.md", &definitions)];
        let warmup = assemble_warmup(&files, &definitions, "alpha dagrun moonbase", 6_000, 7);
        assert_eq!(kept_terms(&warmup), ["dag-run"], "{}", warmup.text);
        assert_eq!(
            reason(&warmup, "alpha"),
            Some(OmissionReason::MissingDependency)
        );
    }

    #[test]
    fn zero_occurrence_filler_cant_evict_a_closure_the_window_uses() {
        // Both directions from the cold review, at the shipped 6,000-char
        // budget with a README counting whole, since prose is what makes
        // the cap bind in practice. A twelve-row learned chain under the
        // definition cap is the closure filler used to crowd out.
        let chain = || -> Vec<Definition> {
            (0..12)
                .map(|i| {
                    let next = if i < 11 {
                        format!("the dep{} cache ", i + 1)
                    } else {
                        "the plain cache ".to_owned()
                    };
                    learned(
                        &format!("dep{i}"),
                        &format!("{next}{}", "with operational details ".repeat(7)),
                    )
                })
                .collect()
        };
        let files_of = |definitions: &[Definition]| {
            vec![
                WarmupFile {
                    name: "prose-notes.md".to_owned(),
                    text: "This project builds the runner and its tools. ".repeat(55),
                },
                glossary_file("team.md", definitions),
            ]
        };
        let filler = |count: usize| -> Vec<Definition> {
            (0..count)
                .map(|i| {
                    reviewed(
                        &format!("term{i:02}"),
                        "a short reviewed gloss for ordinary work",
                    )
                })
                .collect()
        };
        let kept_chain = |warmup: &Warmup| {
            (0..12).all(|i| kept_terms(warmup).contains(&format!("dep{i}").as_str()))
        };

        // The hottest learned closure: the capped phase used to fill two
        // thirds with eighty zero-occurrence terms, and the chain then
        // didn't fit what was left.
        let mut definitions = filler(80);
        definitions.push(learned("moonbase", "the dep0 sweep"));
        definitions.extend(chain());
        let warmup = assemble_warmup(
            &files_of(&definitions),
            &definitions,
            &"moonbase ".repeat(50),
            6_000,
            7,
        );
        assert!(
            kept_terms(&warmup).contains(&"moonbase"),
            "{:?}",
            warmup.omitted
        );
        assert!(kept_chain(&warmup), "{:?}", kept_terms(&warmup));
        assert!(
            warmup
                .kept
                .iter()
                .any(|term| term.occurrences == 0 && term.origin == Origin::Reviewed),
            "filler still backfills the room that's left"
        );
        assert!(warmup.text.chars().count() <= 6_000);

        // The hottest reviewed closure, where one tiny learned hit triggers
        // the cap. With quiesce present alpha used to drop for 59 filler
        // terms, so a small learned hit made the summary strictly worse.
        let mut definitions = vec![reviewed("alpha", "the dep0 sweep")];
        definitions.extend(filler(60));
        definitions.extend(chain());
        definitions.push(learned("quiesce", "going quiet"));
        let warmup = assemble_warmup(
            &files_of(&definitions),
            &definitions,
            &format!("{}quiesce", "alpha ".repeat(50)),
            6_000,
            7,
        );
        assert!(
            kept_terms(&warmup).contains(&"alpha"),
            "{:?}",
            warmup.omitted
        );
        assert!(kept_chain(&warmup), "{:?}", kept_terms(&warmup));
        assert!(kept_terms(&warmup).contains(&"quiesce"));
        assert!(warmup.text.chars().count() <= 6_000);
    }

    #[test]
    fn a_learned_only_circle_arrives_whole_under_the_unreviewed_heading() {
        // A decision, not a leftover of the reviewed-glossary argument:
        // both sourced rows under the unreviewed heading beat neither,
        // and the metric still calls the circle dangling.
        let definitions = vec![
            learned("alpha", "the beta thing"),
            learned("beta", "the alpha thing"),
        ];
        let warmup = assemble_warmup(&[], &definitions, "alpha", 6_000, 7);
        assert_eq!(kept_terms(&warmup), ["alpha", "beta"], "{}", warmup.text);
        assert_eq!(warmup.kept[1].occurrences, 0, "the closure pulled beta in");
        assert!(warmup.text.contains("learned-glossary (unreviewed)"));
        assert!(warmup.omitted.is_empty(), "{:?}", warmup.omitted);
    }

    #[test]
    fn the_reservation_protects_learned_seeds_and_backfills() {
        // Twenty reviewed terms the window uses three times each would
        // fill the budget alone. The learned term it uses once still
        // arrives, because the daily cycle learned it for this summary,
        // and reviewed terms then take the room the reservation left.
        let mut definitions: Vec<Definition> = (0..20)
            .map(|i| reviewed(&format!("term{i:02}"), "a short reviewed gloss"))
            .collect();
        definitions.push(learned("moonbase", "the nightly sweep"));
        let files = vec![glossary_file("team.md", &definitions)];
        let mut window = String::from("moonbase ");
        for i in 0..20 {
            window.push_str(&format!("term{i:02} ").repeat(3));
        }
        let budget = 700;
        let warmup = assemble_warmup(&files, &definitions, &window, budget, 7);
        assert!(kept_terms(&warmup).contains(&"moonbase"), "{}", warmup.text);
        assert!(
            warmup
                .omitted
                .iter()
                .any(|held| held.reason == OmissionReason::Budget),
            "the glossary really didn't fit"
        );
        assert!(warmup.text.chars().count() <= budget, "{}", warmup.text);
        assert_eq!(
            warmup
                .kept
                .iter()
                .filter(|term| term.origin == Origin::Reviewed)
                .count(),
            10,
            "nine fit the two-thirds cap and backfill took a tenth: {}",
            warmup.text
        );
        // Where the learned term can't arrive, the reservation goes back
        // whole rather than capping the reviewed glossary at two thirds.
        let mut moved = definitions.clone();
        moved.last_mut().expect("learned").sourced = false;
        let warmup = assemble_warmup(&files, &moved, &window, budget, 7);
        assert_eq!(
            reason(&warmup, "moonbase"),
            Some(OmissionReason::InaccessibleSource)
        );
        assert!(
            warmup.text.chars().count() + 60 >= budget,
            "reviewed terms got the whole budget: {} chars",
            warmup.text.chars().count()
        );
    }

    #[test]
    fn prose_keeps_its_place_and_never_pushes_past_the_budget() {
        let definitions = vec![
            reviewed("lane", "one workstream"),
            reviewed("gate", &"the validation run ".repeat(20)),
        ];
        let prose = WarmupFile {
            name: "prose-notes.md".to_owned(),
            text: "This project builds the runner. ".repeat(8),
        };
        let files = vec![glossary_file("team.md", &definitions), prose.clone()];
        let warmup = assemble_warmup(&files, &definitions, "lane gate", 700, 7);
        assert!(
            warmup.text.contains(prose.text.trim_end()),
            "a README after a glossary isn't cut away by terms: {}",
            warmup.text
        );
        assert!(warmup.text.chars().count() <= 700);
        assert_eq!(reason(&warmup, "gate"), Some(OmissionReason::Budget));

        let huge = vec![WarmupFile {
            name: "prose-notes.md".to_owned(),
            text: "word ".repeat(400),
        }];
        let warmup = assemble_warmup(&huge, &definitions, "lane", 300, 7);
        assert!(
            warmup.text.chars().count() <= 300,
            "{}",
            warmup.text.chars().count()
        );
        assert!(warmup.text.contains("[warm-up cut here"), "{}", warmup.text);
        assert!(warmup.kept.is_empty());
        assert_eq!(reason(&warmup, "lane"), Some(OmissionReason::Budget));
    }

    #[test]
    fn selection_is_deterministic_and_the_fingerprint_moves_with_it() {
        let definitions: Vec<Definition> = (0..40)
            .map(|i| reviewed(&format!("term{i:02}"), &format!("definition number {i}.")))
            .collect();
        let files = vec![glossary_file("discuss-glossary.md", &definitions)];
        let window = "term00 and term01, term00 again";
        let first = assemble_warmup(&files, &definitions, window, 400, 7);
        let second = assemble_warmup(&files, &definitions, window, 400, 7);
        assert_eq!(
            first, second,
            "same glossary and window must inject identically"
        );
        assert!(first.text.chars().count() <= 400, "{}", first.text);
        assert_eq!(first.kept[0].term, "term00");
        assert!(!first.omitted.is_empty(), "40 entries cannot fit 400 chars");
        assert_eq!(first.kept.len() + first.omitted.len(), 40);

        // A different selection under the same files moves the
        // fingerprint, and so does an edited gloss the window keeps.
        let other = assemble_warmup(&files, &definitions, "term39 term39", 400, 7);
        assert_ne!(first.fingerprint, other.fingerprint);
        let mut edited = definitions.clone();
        edited[0].definition = "renamed gloss.".to_owned();
        let edited = assemble_warmup(&files, &edited, window, 400, 7);
        assert_ne!(first.fingerprint, edited.fingerprint);
        assert_ne!(
            warmup_fingerprint(&["no/such/file.md".to_owned()]),
            warmup_fingerprint(&["no/such/other.md".to_owned()])
        );
    }

    #[test]
    fn zero_budget_and_no_definitions_assemble_to_empty() {
        let definitions = vec![reviewed("lane", "one workstream")];
        let files = vec![glossary_file("team.md", &definitions)];
        let warmup = assemble_warmup(&files, &definitions, "lane", 0, 7);
        assert!(warmup.text.is_empty());
        assert_eq!(reason(&warmup, "lane"), Some(OmissionReason::Budget));
        let warmup = assemble_warmup(&[], &[], "lane", 6_000, 7);
        assert!(warmup.text.is_empty() && warmup.kept.is_empty() && warmup.omitted.is_empty());
    }

    #[test]
    fn a_moved_row_doesnt_ride_in_behind_a_cycle() {
        // The resolver lets a cycle beat a missing dependency in a
        // node's status, so eligibility checks the closure set itself.
        let definitions = vec![
            reviewed("alpha", "the beta thing moonbase sweeps"),
            reviewed("beta", "the alpha thing"),
            held("moonbase", "a dangling old gloss", Origin::Learned, false),
        ];
        let files = vec![glossary_file("team.md", &definitions)];
        let warmup = assemble_warmup(&files, &definitions, "alpha beta moonbase", 6_000, 7);
        assert!(warmup.kept.is_empty(), "{}", warmup.text);
        assert_eq!(
            reason(&warmup, "alpha"),
            Some(OmissionReason::MissingDependency)
        );
        assert_eq!(
            reason(&warmup, "beta"),
            Some(OmissionReason::MissingDependency)
        );
    }

    #[test]
    fn the_committed_glossary_still_arrives_whole() {
        // The shipped file defines a lane by its slot and a slot by its
        // lane, with Discuss, catch-up and vibe-talk circling beside
        // them. Grounded-only selection dropped 14 of its 34 terms at a
        // generous budget, which is how this fixture earned its place.
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("prompts/discuss-glossary.md");
        let text = std::fs::read_to_string(&path).expect("committed glossary");
        let entries = crate::glossary::parse_glossary(&text);
        let definitions: Vec<Definition> = entries
            .iter()
            .map(|entry| Definition {
                term: entry.term.clone(),
                definition: entry.definition.clone(),
                origin: Origin::Reviewed,
                sourced: true,
                case_sensitive: entry.case_sensitive,
                source: None,
                dependencies: Vec::new(),
            })
            .collect();
        let files = vec![WarmupFile {
            name: "discuss-glossary.md".to_owned(),
            text,
        }];
        let warmup = assemble_warmup(&files, &definitions, "the lane and the gate", 6_000, 7);
        assert_eq!(warmup.kept.len(), entries.len(), "{:?}", warmup.omitted);
        assert!(warmup.omitted.is_empty());
    }

    #[test]
    fn a_receipt_a_previous_build_filed_still_parses() {
        // The nested receipts carry no
        // blanket defaults, so each new field inside one needs its own.
        // Removing the newest two is exactly the file the build before
        // them wrote, learning receipt included.
        let receipt = CalibrationReceipt {
            term_cap: 2,
            learning: Some(LearningReceipt::default()),
            ..CalibrationReceipt::default()
        };
        let mut older = serde_json::to_value(&receipt).expect("receipt json");
        older["pending"]
            .as_object_mut()
            .expect("pending")
            .remove("settled");
        older["learning"]
            .as_object_mut()
            .expect("learning")
            .remove("unknowns_reported");
        // The request loop's fields too (`#3455`).
        for field in ["requests_posted", "verdicts", "asking_refusals"] {
            older["pending"]
                .as_object_mut()
                .expect("pending")
                .remove(field);
        }
        for field in ["requests_posted", "weekly_thread"] {
            older["learning"]
                .as_object_mut()
                .expect("learning")
                .remove(field);
        }
        assert_eq!(
            serde_json::from_value::<CalibrationReceipt>(older).expect("older receipt reads"),
            receipt
        );
    }

    #[test]
    fn the_probe_thread_id_renders_as_long_as_a_real_one() {
        // Wire length, not character count. A Slack timestamp is
        // seventeen characters and nineteen zeros looked conservative
        // beside it, while its dot travels as a six-character escape
        // and the real id renders three longer, so a borderline term
        // slipped past the probe to a root the exact split left empty.
        use crate::definition_requests::{bridge_thread, fence_json, BridgeKind};
        let wire = |thread: &str| {
            fence_json(
                &serde_json::json!({"thread_id": bridge_thread("C0000MAIN1", thread)}).to_string(),
            )
            .len()
        };
        assert_eq!(
            wire(probe_thread_id(BridgeKind::Slack)),
            wire("1789992420.000000")
        );
        assert_eq!(
            wire(probe_thread_id(BridgeKind::Discord)),
            wire("1450000000000000000")
        );
        assert!(
            wire("1789992420.000000") > wire(&"0".repeat(19)),
            "nineteen zeros weren't conservative for Slack"
        );
    }

    #[test]
    fn eviction_takes_only_records_nothing_rests_on() {
        // Sparing terminal records wasn't enough, and this test used
        // to prove only that half: an `unknown` at one attempt is
        // non-terminal, so a term that recurs rarely got evicted
        // between its first and second ask every time and returned as
        // attempt one indefinitely. The rare term therefore goes
        // through both asks here, with more than the old bound of
        // newer terms standing between them each time.
        use crate::definition_requests::AnswerVerdict;
        fn held<'a>(
            glossary: &'a ChannelGlossary,
            norm: &str,
        ) -> Option<&'a crate::definition_requests::TermAttempt> {
            glossary
                .definition_attempts
                .iter()
                .find(|held| held.normalized == norm)
        }
        let mut glossary = ChannelGlossary::default();
        for (term, attempts, verdict) in [
            ("rare", 1, Some(AnswerVerdict::Unknown)),
            ("defined", 1, Some(AnswerVerdict::Defined)),
            ("zephyr", 1, Some(AnswerVerdict::NotATerm)),
            ("splice", crate::definition_requests::MAX_ATTEMPTS, None),
            // A legacy reply can file a verdict on a record nobody
            // counted an ask for, and that verdict is still a fact.
            ("legacy", 0, Some(AnswerVerdict::Defined)),
            ("unanswered", 1, None),
        ] {
            let record = attempt_mut(&mut glossary, term);
            record.attempts = attempts;
            record.verdict = verdict;
            record.last_answered_ms = verdict.map(|_| 42);
        }
        for round in 0..2u32 {
            for at in 0..MAX_EMPTY_ATTEMPT_RECORDS + 100 {
                let record = attempt_mut(&mut glossary, &format!("term-{round}-{at}"));
                record.attempts = 1;
                record.verdict = Some(AnswerVerdict::Unknown);
            }
            ensure_attempts(&mut glossary);
            let rare = held(&glossary, "rare").expect("the rare term's record stands");
            assert_eq!(rare.attempts, round + 1, "round {round}");
            assert_eq!(rare.verdict, Some(AnswerVerdict::Unknown));
            assert!(glossary.asked_terms.iter().any(|norm| norm == "rare"));
            if round == 0 {
                // It recurs at last, and learning spends its second
                // ask on the record it already had rather than on a
                // fresh one. That's the whole claim.
                let record = attempt_mut(&mut glossary, "rare");
                record.attempts += 1;
                record.verdict = Some(AnswerVerdict::Unknown);
            }
        }
        assert_eq!(
            held(&glossary, "rare").expect("rare").attempts,
            crate::definition_requests::MAX_ATTEMPTS,
            "two asks, however many terms stood between them"
        );
        for term in ["defined", "zephyr", "splice", "legacy", "unanswered"] {
            assert!(held(&glossary, term).is_some(), "{term} went");
        }
        // Refunded asks still have a bound, since the agent never saw
        // one and nothing rests on its record. Touching `early` moves
        // it behind everything, so the eviction takes `empty-0`, and
        // both lists lose that term together.
        attempt_mut(&mut glossary, "early");
        for at in 0..MAX_EMPTY_ATTEMPT_RECORDS - 1 {
            attempt_mut(&mut glossary, &format!("empty-{at}"));
        }
        attempt_mut(&mut glossary, "early");
        attempt_mut(&mut glossary, "newest");
        ensure_attempts(&mut glossary);
        assert!(
            held(&glossary, "early").is_some(),
            "the touched term moved back"
        );
        assert!(held(&glossary, "empty-0").is_none());
        assert!(
            !glossary.asked_terms.iter().any(|norm| norm == "empty-0"),
            "both lists lose the same term, so nothing reseeds it"
        );
        assert_eq!(
            glossary
                .definition_attempts
                .iter()
                .filter(|held| empty_attempt(held))
                .count(),
            MAX_EMPTY_ATTEMPT_RECORDS
        );
    }

    #[test]
    fn sources_reserve_room_for_the_period_and_the_evidence() {
        let source = |id: &str| crate::definition_requests::DefinitionSource {
            channel_id: "c1".to_owned(),
            message_id: format!("c1/messages/{id}"),
            thread_id: "c1/threads/t1".to_owned(),
            at: "2026-09-18T00:00:00Z".to_owned(),
            permalink: None,
            excerpt: "moonbase ran".to_owned(),
        };
        let period: Vec<_> = (0..5).map(|at| source(&format!("p{at}"))).collect();
        let evidence: Vec<_> = (0..3).map(|at| source(&format!("e{at}"))).collect();
        let chosen = choose_sources(period.clone(), evidence);
        let ids: Vec<&str> = chosen.iter().map(|held| held.message_id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "c1/messages/e0",
                "c1/messages/e1",
                "c1/messages/e2",
                "c1/messages/p0",
                "c1/messages/p1"
            ],
            "five period usages don't crowd out every hit the model saw, \
             and the hits stand first so a tight cap drops usages"
        );
        // A duplicate doesn't spend a reserved slot, and the period
        // backfills what's left. A message that's both a usage and a
        // hit counts as a hit, since the model saw it.
        let chosen = choose_sources(period, vec![source("p0"), source("e0")]);
        let ids: Vec<&str> = chosen.iter().map(|held| held.message_id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "c1/messages/p0",
                "c1/messages/e0",
                "c1/messages/p1",
                "c1/messages/p2",
                "c1/messages/p3"
            ]
        );
    }

    #[test]
    fn a_verdict_for_a_missing_record_restores_the_envelopes_attempt() {
        // Eviction can't drop a spent attempt any more, but a state an
        // older build wrote may hold a standing batch whose record it
        // did drop while the batch waited. A late answer used to
        // recreate that one at zero attempts with a verdict, and an
        // `unknown` then earned two fresh asks beyond the one it just
        // spent.
        let mut glossary = ChannelGlossary::default();
        attempt_mut(&mut glossary, "moonbase").attempts = 1;
        glossary
            .definition_attempts
            .retain(|held| held.normalized != "moonbase");
        glossary.asked_terms.retain(|norm| norm != "moonbase");
        let term: crate::definition_requests::DefinitionTerm =
            serde_json::from_value(serde_json::json!({
                "term": "moonbase",
                "normalized": "moonbase",
                "correlation_id": "corr-1",
                "attempt": 1,
                "met_on": "2026-09-20",
                "period": {"from": "2026-09-19T00:00:00Z", "until": "2026-09-20T00:00:00Z"},
                "scope": {"channel_id": "c1"},
                "dangling_reason": "no_definition",
            }))
            .expect("an envelope term");
        let mut receipt = PendingReceipt::default();
        record_answer(
            &mut receipt,
            &mut glossary,
            &term,
            crate::definition_requests::AcceptedAnswer {
                verdict: crate::definition_requests::AnswerVerdict::Unknown,
                definition: None,
                answered_ms: 42,
            },
        );
        let held = glossary
            .definition_attempts
            .iter()
            .find(|held| held.normalized == "moonbase")
            .expect("the record stands again");
        assert_eq!(held.attempts, 1, "one ask spent, one left");
        assert_eq!(
            held.verdict,
            Some(crate::definition_requests::AnswerVerdict::Unknown)
        );
        // A second ask's answer spends it rather than making it new.
        let mut second = term;
        second.attempt = 2;
        glossary
            .definition_attempts
            .retain(|held| held.normalized != "moonbase");
        record_answer(
            &mut receipt,
            &mut glossary,
            &second,
            crate::definition_requests::AcceptedAnswer {
                verdict: crate::definition_requests::AnswerVerdict::Unknown,
                definition: None,
                answered_ms: 43,
            },
        );
        let held = glossary
            .definition_attempts
            .iter()
            .find(|held| held.normalized == "moonbase")
            .expect("the record");
        assert_eq!(held.attempts, crate::definition_requests::MAX_ATTEMPTS);
        assert!(!empty_attempt(held));
    }

    #[test]
    fn dependencies_clean_to_the_wire_without_losing_long_reviewed_names() {
        use crate::glossary_resolver::{Edge, Node, SeedOutcome, SeedState, Status};
        let node = |key: &str, term: &str| Node {
            key: key.to_owned(),
            term: term.to_owned(),
            definition: None,
            status: Status::Grounded,
            evidence: Vec::new(),
            attempted: true,
            reported_unknown: false,
        };
        let nine = "one two three four five six seven eight nine";
        let nodes = BTreeMap::from([
            ("gate lease".to_owned(), node("gate lease", "gate\tlease")),
            (nine.to_owned(), node(nine, nine)),
            ("bad".to_owned(), node("bad", "bad\u{7}term")),
        ]);
        let edges = BTreeSet::from([
            Edge {
                from: "moonbase".to_owned(),
                to: "gate lease".to_owned(),
            },
            Edge {
                from: "moonbase".to_owned(),
                to: nine.to_owned(),
            },
            Edge {
                from: "moonbase".to_owned(),
                to: "bad".to_owned(),
            },
        ]);
        let answer = SeedOutcome {
            state: SeedState::NotFound,
            term: "moonbase".to_owned(),
            definition: None,
            source: None,
            cached: false,
            saved: false,
            reason: None,
            key: "moonbase".to_owned(),
            evidence: Vec::new(),
            error: None,
        };
        let held = unresolved_of(
            KeyedTerm {
                key: "moonbase\u{1}moonbase".to_owned(),
                term: "moonbase".to_owned(),
            },
            crate::definition_requests::DanglingReason::NoDefinition,
            &answer,
            &nodes,
            &edges,
        );
        assert_eq!(
            held.key, "moonbase\u{1}moonbase",
            "the checked identity rides into the request loop, wrong-case suffix included"
        );
        assert_eq!(
            asked_key(std::slice::from_ref(&held), "moonbase"),
            "moonbase\u{1}moonbase"
        );
        assert_eq!(
            asked_key(std::slice::from_ref(&held), "Moonbase"),
            "",
            "a name this batch never held doesn't invent a key"
        );
        let terms: Vec<&str> = held
            .dependencies
            .iter()
            .map(|held| held.term.as_str())
            .collect();
        assert!(terms.contains(&"gate lease"), "{terms:?}");
        assert!(
            terms.contains(&nine),
            "the wire has no word rule: {terms:?}"
        );
        assert_eq!(terms.len(), 2, "the control didn't travel: {terms:?}");
    }

    #[test]
    fn every_channel_id_mints_a_key_the_poster_and_the_bridge_accept() {
        // One key serves the provider post and the bridge's replay
        // ledger, so it has to fit both charsets whatever the channel
        // id looks like. The weekly root's key is the widest.
        let long = "spaces/".to_owned() + &"x".repeat(200);
        for id in ["spaces/A", "spaces:A", "spaces-A", &long, "チャンネル/123"] {
            let batch = crate::definition_requests::stem("daily-glossary", id, "1700000000000");
            for key in [
                format!("{batch}-10"),
                crate::definition_requests::stem("daily-glossary-root", id, "2026-12-21"),
            ] {
                assert!(key.len() <= 64, "{id}: {key}");
                assert!(crate::ops::validate_idempotency_key(&key).is_ok(), "{key}");
                assert!(
                    key.bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
                    "{key}"
                );
            }
        }
        assert_ne!(
            crate::definition_requests::stem("daily-glossary", "spaces/A", "1"),
            crate::definition_requests::stem("daily-glossary", "spaces:A", "1")
        );
    }

    /// Learning as the check handed it over: each entry names a
    /// checked key, wrong-case suffix included, and the term comes
    /// from that key's spelled half.
    fn learning_of(
        outcomes: &[(&str, TermOutcome)],
        unattempted: &[(&str, UnattemptedReason)],
    ) -> LearningReceipt {
        let name = |key: &str| key.rsplit('\u{1}').next().unwrap_or(key).to_owned();
        LearningReceipt {
            outcomes: outcomes
                .iter()
                .map(|(key, outcome)| TermOutcomeRecord {
                    term: name(key),
                    key: (*key).to_owned(),
                    outcome: outcome.clone(),
                })
                .collect(),
            unattempted: unattempted
                .iter()
                .map(|(key, reason)| UnattemptedTerm {
                    term: name(key),
                    key: (*key).to_owned(),
                    reason: *reason,
                })
                .collect(),
            ..LearningReceipt::default()
        }
    }

    #[test]
    fn the_check_names_what_the_draft_used_and_repairs_what_the_warmup_didnt_keep() {
        let mut harbor = learned("harbor", "the place work waits");
        harbor.dependencies = vec!["splice".to_owned()];
        let mut row = reviewed("Row", "one tracked unit");
        row.case_sensitive = true;
        let definitions = vec![
            reviewed("lane", "one workstream"),
            reviewed("gate", "the validation run a change must pass"),
            harbor,
            row,
            held("moonbase", "an old gloss", Origin::Learned, false),
        ];
        let unknowns = vec!["quiesce".to_owned(), "zeta".to_owned(), "row".to_owned()];
        let summary = "The lane ran quiesce at the gate. Moonbase and harbor held the row.";
        let check = check_summary_terms(summary, &definitions, &unknowns, &["lane".to_owned()]);
        let names: Vec<&str> = check.terms.iter().map(|term| term.term.as_str()).collect();
        assert_eq!(
            names,
            ["quiesce", "row", "gate", "harbor", "lane", "moonbase"],
            "unknowns the draft didn't use and labels nobody registered stay out"
        );
        assert_eq!(
            check.lookup_terms,
            [KeyedTerm {
                key: "moonbase".to_owned(),
                term: "moonbase".to_owned(),
            }],
            "only the moved row is worth a lookup; harbor would short-circuit to itself"
        );

        let learning = learning_of(
            &[
                ("quiesce", TermOutcome::DefinedAfterSummary),
                ("row\u{1}row", TermOutcome::FoundExisting),
                ("moonbase", TermOutcome::Capped),
            ],
            &[("moonbase", UnattemptedReason::TermCap)],
        );
        let plan = plan_summary_repair(
            &check,
            &definitions,
            &[learned("quiesce", "waiting for the gate to finish")],
            &learning,
            2,
            summary,
            0,
        );
        assert_eq!(
            plan.receipt.targets,
            ["quiesce", "gate"],
            "the fresh unknown first, then the known closure the warm-up left out"
        );
        let packet: Vec<&str> = plan
            .definitions
            .iter()
            .map(|held| held.term.as_str())
            .collect();
        assert_eq!(packet, ["quiesce", "gate"], "closures arrive whole, once");
        let record = |term: &str| {
            plan.receipt
                .terms
                .iter()
                .find(|held| held.term == term)
                .expect("checked term")
        };
        assert_eq!(
            record("lane").status,
            SummaryTermStatus::Unglossed,
            "the warm-up carried it and the draft still used it bare"
        );
        assert_eq!(record("lane").reason.as_deref(), Some("in_warmup"));
        assert!(record("lane").in_warmup);
        assert_eq!(record("row").key, "row\u{1}row");
        assert_eq!(record("harbor").status, SummaryTermStatus::Dangling);
        assert_eq!(
            record("harbor").reason.as_deref(),
            Some("missing_dependency")
        );
        assert_eq!(
            record("row").status,
            SummaryTermStatus::Dangling,
            "wrong case of a case-sensitive term isn't that term"
        );
        assert_eq!(
            record("moonbase").status,
            SummaryTermStatus::Unattempted,
            "the cap deferred it, so it doesn't read as unknown"
        );
        assert_eq!(record("moonbase").reason.as_deref(), Some("term_cap"));
        assert_eq!(plan.receipt.counts().checked, 6);
        assert_eq!(plan.receipt.counts().unattempted, 1);
    }

    #[test]
    fn a_call_with_nothing_to_teach_is_never_planned() {
        let definitions = vec![
            reviewed("lane", "one workstream"),
            held("moonbase", "an old gloss", Origin::Learned, false),
        ];
        let unknowns = vec!["lane".to_owned(), "quiesce".to_owned()];
        let check = check_summary_terms(
            "The lane ran quiesce under moonbase.",
            &definitions,
            &unknowns,
            &["lane".to_owned()],
        );
        let learning = learning_of(
            &[
                ("lane", TermOutcome::AlreadyDefined),
                ("quiesce", TermOutcome::NotFound),
                ("moonbase", TermOutcome::NotFound),
            ],
            &[],
        );
        let plan = plan_summary_repair(
            &check,
            &definitions,
            &[],
            &learning,
            3,
            "The lane ran quiesce under moonbase.",
            5,
        );
        assert_eq!(
            plan.receipt.unknown_terms_cut_by_parser, 5,
            "terms the parser cut stand in the repair record as a count"
        );
        assert_eq!(plan.receipt.counts().unknown_terms_cut_by_parser, 5);
        assert_eq!(plan.receipt.counts().unglossed, 1);
        assert!(
            plan.receipt.targets.is_empty(),
            "the warm-up already showed lane, and nobody defined the rest"
        );
        assert_eq!(plan.receipt.outcome, RepairOutcome::NotNeeded);
        assert_eq!(plan.receipt.counts().dangling, 2);
        assert_eq!(plan.receipt.counts().logical_model_calls, 0);
    }

    #[test]
    fn every_repair_budget_leaves_its_term_unattempted() {
        // A closure past the packet, a draft past its bound, and a
        // switched-off cycle all say the same kind of thing: work that
        // could have helped didn't run.
        let big = reviewed("alpha", &"a long story ".repeat(300));
        let definitions = vec![big, reviewed("gate", "the validation run")];
        let check = check_summary_terms("Alpha met the gate.", &definitions, &[], &[]);
        let learning = learning_of(&[], &[]);
        let plan = plan_summary_repair(
            &check,
            &definitions,
            &[],
            &learning,
            3,
            "Alpha met the gate.",
            0,
        );
        assert_eq!(
            plan.receipt.targets,
            ["gate"],
            "a smaller closure still fits behind one that doesn't"
        );
        let alpha = &plan.receipt.terms[0];
        assert_eq!(alpha.status, SummaryTermStatus::Unattempted);
        assert_eq!(alpha.reason.as_deref(), Some("repair_bound"));

        let oversized = "Alpha met the gate. ".repeat(MAX_REPAIR_DRAFT_CHARS / 10);
        for (cap, draft, why, too_large) in [
            (3, oversized.as_str(), "summary_too_large", 1),
            (0, "Alpha met the gate.", "glossary_cycle_disabled", 0),
        ] {
            let plan = plan_summary_repair(&check, &definitions, &[], &learning, cap, draft, 0);
            assert!(plan.receipt.targets.is_empty(), "{why}");
            assert_eq!(plan.receipt.outcome, RepairOutcome::Skipped);
            assert_eq!(plan.receipt.reason.as_deref(), Some(why));
            assert!(
                plan.receipt
                    .terms
                    .iter()
                    .all(|term| term.status == SummaryTermStatus::Unattempted),
                "{why}: {:?}",
                plan.receipt.terms
            );
            assert_eq!(
                plan.receipt.counts().drafts_too_large_to_check,
                too_large,
                "{why}: only the bound itself counts a draft, and it counts this \
                 defensive path beside the check that stopped"
            );
        }
    }
    /// One draft with a fresh definition for quiesce, a registered term
    /// it never used, and claims in both sections.
    fn repair_fixture() -> (
        String,
        Vec<Definition>,
        SummaryCheck,
        RepairPlan,
        Vec<String>,
    ) {
        let draft = "## Product changes\n\n\
            Bookmarks survive a reload after quiesce [m:111]. Search finds a \
            bookmarked passage by its words [m:222].\n\n\
            ## Ops and infrastructure\n\n\
            A full disk stopped three checks before they started [m:333]. \
            The lane ran quiesce again before the next check."
            .to_owned();
        let definitions = vec![reviewed("zephyr", "the nightly sweep of idle slots")];
        let unknowns = vec!["quiesce".to_owned()];
        let check = check_summary_terms(&draft, &definitions, &unknowns, &[]);
        let learning = learning_of(&[("quiesce", TermOutcome::DefinedAfterSummary)], &[]);
        let plan = plan_summary_repair(
            &check,
            &definitions,
            &[learned(
                "quiesce",
                "waiting until the cache writer has filed everything it was handed",
            )],
            &learning,
            3,
            &draft,
            0,
        );
        assert_eq!(plan.receipt.target_keys, ["quiesce"]);
        (draft, definitions, check, plan, unknowns)
    }

    #[test]
    fn a_rewrite_has_to_gloss_its_target_inside_the_sentences_that_used_it() {
        let (draft, _, check, plan, unknowns) = repair_fixture();
        let glossed = draft.replace(
            "after quiesce [m:111]",
            "after quiesce — waiting until the cache writer has filed everything \
             it was handed [m:111]",
        );
        let judge = |rewrite: &str| {
            validate_summary_rewrite(&draft, rewrite, &check, &plan, &unknowns, &[])
        };
        assert_eq!(judge(&glossed), Ok(()), "the honest gloss stands");
        assert_eq!(
            judge(&draft.replace(
                "after quiesce [m:111]",
                "after quiesce, waiting for the cache writer to finish filing [m:111]",
            )),
            Ok(()),
            "a gloss that conjugates the definition still carries it"
        );
        assert_eq!(
            judge(
                &draft
                    .replace("after quiesce [m:111]", "after the wait [m:111]")
                    .replace("ran quiesce again", "ran the wait again")
            ),
            Ok(()),
            "dropping the term from every claim is a repair too"
        );

        // The cold review's probe, and each half of it on its own. A
        // changed answer isn't a repair, and the citation set can't
        // tell a swap from the draft.
        let swapped = glossed
            .replace("[m:111]", "[m:swap]")
            .replace("[m:222]", "[m:111]")
            .replace("[m:swap]", "[m:222]");
        for (why, rewrite, reason) in [
            ("unchanged", draft.clone(), "unchanged"),
            (
                // Dating the claim answers beside the claim now, so
                // this reads as the claim moving however bare the
                // term stayed.
                "today in the target's sentence",
                draft.replace("after quiesce", "after quiesce today"),
                "claim_changed",
            ),
            (
                "today in another sentence",
                glossed.replace("by its words", "by its words today"),
                "sentences_changed",
            ),
            (
                "the review's probe whole",
                draft
                    .replace("after quiesce [m:111]", "after quiesce today [m:222]")
                    .replace("its words [m:222]", "its words [m:111]"),
                "citations",
            ),
            ("citations swapped behind a gloss", swapped, "citations"),
            (
                "a citation moved between sections",
                glossed
                    .replace("[m:222]", "[m:333]")
                    .replace("started [m:333]", "started [m:222]"),
                "citations",
            ),
            (
                "a lost section",
                glossed.replace("## Ops and infrastructure\n\n", ""),
                "sections",
            ),
            (
                "an extra section",
                format!("{glossed}\n\n## Notes\n\nNothing else happened."),
                "sections",
            ),
            (
                "a section emptied",
                "## Product changes\n\nBookmarks survive a reload after quiesce — \
                 waiting until the cache writer has filed everything it was handed \
                 [m:111]. Search finds a bookmarked passage by its words [m:222].\n\n\
                 ## Ops and infrastructure\n"
                    .to_owned(),
                "sections",
            ),
            (
                "a term the draft never used",
                glossed.replace("after quiesce", "after zephyr and quiesce"),
                "new_terms",
            ),
            (
                "past the length bound",
                format!("{glossed} {}", "More words than a gloss needs. ".repeat(60)),
                "too_large",
            ),
            (
                "under the length bound",
                "## Product changes\n\nBookmarks survive quiesce [m:111].\n\n\
                 ## Ops and infrastructure\n\nA disk filled [m:333]."
                    .to_owned(),
                "too_short",
            ),
            (
                "the claim traded for the definition",
                draft.replace(
                    "Bookmarks survive a reload after quiesce [m:111].",
                    "Quiesce means waiting until the cache writer has filed \
                     everything it was handed [m:111].",
                ),
                "claim_changed",
            ),
            (
                "a new claim beside the gloss",
                glossed.replace(
                    "handed [m:111]",
                    "handed, and revenue doubled overnight across every region [m:111]",
                ),
                "claim_changed",
            ),
            (
                "today in a later use",
                glossed.replace("ran quiesce again", "ran quiesce again today"),
                "claim_changed",
            ),
            (
                "a sentence added",
                glossed.replace(
                    "The lane ran quiesce again",
                    "Nobody minded much. The lane ran quiesce again",
                ),
                "sentences_changed",
            ),
            (
                "an uncited sentence dropped",
                glossed.replace(" The lane ran quiesce again before the next check.", ""),
                "sentences_changed",
            ),
            (
                "only the later use glossed",
                draft.replace(
                    "ran quiesce again",
                    "ran quiesce, waiting until the cache writer has filed \
                     everything it was handed, again",
                ),
                "target_unglossed",
            ),
            (
                "one definition word isn't a gloss",
                draft.replace("after quiesce [m:111]", "after quiesce, the cache [m:111]"),
                "target_unglossed",
            ),
        ] {
            assert_eq!(judge(&rewrite), Err(reason), "{why}: {rewrite}");
        }

        // Counts ride in the sequence. A second use of one citation
        // dropped behind an honest gloss leaves the set untouched.
        let doubled = draft.replace("its words [m:222]", "its words [m:222] [m:111]");
        let check = check_summary_terms(&doubled, &[], &unknowns, &[]);
        let learning = learning_of(&[("quiesce", TermOutcome::DefinedAfterSummary)], &[]);
        let plan = plan_summary_repair(
            &check,
            &[],
            &[learned(
                "quiesce",
                "waiting until the cache writer has filed everything it was handed",
            )],
            &learning,
            3,
            &doubled,
            0,
        );
        let rewritten = doubled
            .replace(
                "after quiesce [m:111]",
                "after quiesce — waiting until the cache writer has filed everything \
                 it was handed [m:111]",
            )
            .replace("its words [m:222] [m:111]", "its words [m:222]");
        assert_eq!(
            validate_summary_rewrite(&doubled, &rewritten, &check, &plan, &unknowns, &[]),
            Err("citations")
        );

        // Numbers and negations aren't grammar a gloss may shed, and
        // the subsequence is what catches a shed one now.
        let target = learned("quiesce", "waiting for the cache writer");
        assert!(!claim_kept(
            "The lane did not run quiesce before three checks.",
            "The lane did run quiesce, waiting for the cache writer, before three checks.",
            &[&target],
        ));
        assert!(!claim_kept(
            "Quiesce held 3 checks back.",
            "Quiesce, waiting for the cache writer, held checks back.",
            &[&target],
        ));
    }

    #[test]
    fn a_changed_sentence_keeps_the_drafts_words_and_citations_in_their_order() {
        // `#3464 daily-repair-pass`, the delta review's pure probes.
        // Every sentence below kept its words under the old count, and
        // several of them say something the draft didn't.
        let quiesce = learned(
            "quiesce",
            "waiting until the cache writer has filed everything it was handed",
        );
        let gloss = "waiting until the cache writer has filed everything it was handed";
        let targets = [&quiesce];

        // Claims trading places around citations that never move, and
        // a subject and object swapped. The citation sequence is the
        // draft's own in both, which is why the citations have to sit
        // inside the word order rather than beside it.
        let old = "The gate passed the release [m:1.2], while quiesce blocked the deploy [m:2].";
        assert!(claim_kept(
            old,
            &format!(
                "The gate passed the release [m:1.2], while quiesce, {gloss}, blocked the deploy [m:2]."
            ),
            &targets,
        ));
        assert!(
            !claim_kept(
                old,
                &format!(
                    "Quiesce, {gloss}, blocked the deploy [m:1.2], while the gate passed the release [m:2]."
                ),
                &targets,
            ),
            "the claims traded citations without moving one"
        );
        assert!(!claim_kept(
            "Quiesce blocked the deploy [m:2].",
            &format!("The deploy blocked quiesce, {gloss} [m:2]."),
            &targets,
        ));
        assert!(
            !claim_kept(
                "Bookmarks survive a reload after quiesce [m:1].",
                &format!("Bookmarks vanish a reload after quiesce — {gloss} [m:1]."),
                &targets,
            ),
            "a short sentence has no room to lose its verb"
        );

        // Repeats and duplicates answer in place, a citation moving
        // across one word is a claim change, and a gloss may stand on
        // either side of the citation it belongs to.
        let old = "The lane fed the lane after quiesce [m:1] [m:1].";
        assert!(claim_kept(
            old,
            &format!("The lane fed the lane after quiesce — {gloss} [m:1] [m:1]."),
            &targets,
        ));
        assert!(!claim_kept(
            old,
            &format!("The lane fed after quiesce — {gloss} [m:1] [m:1]."),
            &targets,
        ));
        assert!(!claim_kept(
            old,
            &format!("The lane fed the lane after quiesce — {gloss} [m:1]."),
            &targets,
        ));
        assert!(!claim_kept(
            "Quiesce held the gate [m:1] back.",
            &format!("Quiesce, {gloss}, held the gate back [m:1]."),
            &targets,
        ));
        for new in [
            format!("Bookmarks survive after quiesce — {gloss} [m:1]."),
            format!("Bookmarks survive after quiesce [m:1] — {gloss}."),
        ] {
            assert!(
                claim_kept("Bookmarks survive after quiesce [m:1].", &new, &targets),
                "{new}"
            );
        }

        // Spans, never word removal. The first `gate` isn't the merge
        // gate's, overlapping targets don't remove more between them
        // than they cover, a hyphenated term covers both its runs, and
        // a lowercase `row` isn't the case-sensitive term beside it.
        let merge_gate = reviewed("merge gate", "the validation run");
        let gate = reviewed("gate", "the validation run");
        assert!(claim_kept(
            "The gate held the merge gate back.",
            "The gate held the merge gate, the validation run, back.",
            &[&merge_gate],
        ));
        assert!(
            !claim_kept(
                "The gate held the merge gate back.",
                "Held the merge gate, the validation run, back.",
                &[&merge_gate],
            ),
            "the first gate was the claim's, not the target's"
        );
        assert!(claim_kept(
            "The merge gate held the lane.",
            "The validation run held the lane.",
            &[&gate, &merge_gate],
        ));
        assert!(!claim_kept(
            "The merge gate held the lane.",
            "The validation run the lane.",
            &[&gate, &merge_gate],
        ));
        let writer = reviewed("cache-writer", "the process that files bookmarks");
        assert!(claim_kept(
            "The cache-writer filed the bookmarks before quiesce.",
            "The process filed the bookmarks before quiesce.",
            &[&writer],
        ));
        assert!(!claim_kept(
            "The cache-writer filed the bookmarks before quiesce.",
            "The process the bookmarks before quiesce.",
            &[&writer],
        ));
        let mut row = reviewed("Row", "one tracked unit of work");
        row.case_sensitive = true;
        assert!(claim_kept(
            "A row filled the cache before the Row moved.",
            "A row filled the cache before the Row, one tracked unit of work, moved.",
            &[&row],
        ));
        assert!(
            !claim_kept(
                "A row filled the cache before the Row moved.",
                "Filled the cache before the Row, one tracked unit of work, moved.",
                &[&row],
            ),
            "the lowercase row can't be spent as the registered one"
        );

        // The honest shapes this costs, named where a reader finds
        // them: an irregular verb and a reformatted number.
        assert!(!claim_kept(
            "Quiesce held the lane.",
            &format!("Quiesce, {gloss}, holds the lane."),
            &targets,
        ));
        assert!(!claim_kept(
            "Quiesce held 6,000 checks back.",
            &format!("Quiesce, {gloss}, held 6000 checks back."),
            &targets,
        ));
        // A heading that held only its target leaves the verdict to
        // the gloss check.
        assert!(claim_kept("### Quiesce", "### Quiesce, waiting", &targets));
    }

    #[test]
    fn an_added_negation_or_number_needs_a_definition_that_carries_it() {
        // `#3464 daily-repair-pass`: order alone doesn't stop an
        // insertion, and an honest gloss used to earn the foreign
        // allowance a `not` then spent.
        let quiesce = learned(
            "quiesce",
            "waiting until the cache writer has filed everything it was handed",
        );
        let gloss = "waiting until the cache writer has filed everything it was handed";
        let targets = [&quiesce];
        let none = LoadBearingAllowance::default();
        let old = "Bookmarks survive a reload after quiesce [m:1].";
        assert!(load_bearing_kept(
            old,
            &format!("Bookmarks survive a reload after quiesce — {gloss} [m:1]."),
            &targets,
            &none,
        ));
        for inserted in [
            "do not", "can't", "can’t", "never", "without", "nothing", "dont", "999", "three",
            "#3457",
        ] {
            let new =
                format!("Bookmarks {inserted} survive a reload after quiesce — {gloss} [m:1].");
            assert!(
                claim_kept(old, &new, &targets),
                "{inserted}: order alone lets this through, which is the point"
            );
            assert!(
                !load_bearing_kept(old, &new, &targets, &none),
                "{inserted} beside an honest gloss: {new}"
            );
        }
        // `one`, `first` and `second` were ordinary words here until
        // the second delta review, on the grounds that they're
        // pronouns and ordinals as often as quantities. In a claim
        // they're quantities, so they need a definition that carries
        // them like everything else.
        assert!(!load_bearing_kept(
            old,
            &format!(
                "Bookmarks survive one reload, the first after the second quiesce — {gloss} [m:1]."
            ),
            &targets,
            &none,
        ));
        // Brackets the citation grammar never accepted don't hide a
        // negation from the word scan.
        assert!(!load_bearing_kept(
            old,
            &format!("Bookmarks survive a reload after quiesce — {gloss} [m: [not] [m:1]."),
            &targets,
            &none,
        ));
        assert!(content_words("[m: [not]").contains(&"not".to_owned()));

        // A definition's own negation and number travel once, in
        // either spelling, and a second one doesn't.
        let batch = learned("quiesce", "waiting while the writer doesn't file 3 batches");
        let old = "The lane ran quiesce before the check.";
        assert!(load_bearing_kept(
            old,
            "The lane ran quiesce, waiting while the writer does not file three batches, before the check.",
            &[&batch],
            &none,
        ));
        assert!(
            !load_bearing_kept(
                old,
                "The lane never ran quiesce, waiting while the writer does not file three batches, before the check.",
                &[&batch],
                &none,
            ),
            "one packet negation doesn't cover two"
        );
        assert!(!load_bearing_kept(
            old,
            "The lane ran quiesce, waiting while the writer does not file 999 batches, before the check.",
            &[&batch],
            &none,
        ));
        // The named limit, priced rather than hidden: counting lets a
        // packet negation be spent in the claim's run instead of the
        // gloss's.
        assert!(load_bearing_kept(
            old,
            "The lane did not run quiesce, waiting while the writer files three batches, before the check.",
            &[&batch],
            &none,
        ));

        // Drops. The subsequence covers `can't` itself now that
        // grammar and marks stand in it, and this look agrees.
        let old = "The lane can't run quiesce before the check.";
        let new = format!("The lane can run quiesce, {gloss}, before the check.");
        assert!(!claim_kept(old, &new, &targets));
        assert!(!load_bearing_kept(old, &new, &targets, &none));
        assert!(load_bearing_kept(
            old,
            &format!("The lane can't run quiesce, {gloss}, before the check."),
            &targets,
            &none,
        ));

        // A numeric target answers for neither baseline wrongly: its
        // replacement doesn't owe the draft a `3a`, and keeping it
        // twice doesn't exceed an allowance of one.
        let step = reviewed("step 3A", "the third rollout stage");
        assert!(load_bearing_kept(
            "Step 3A held the lane back.",
            "The third rollout stage held the lane back.",
            &[&step],
            &none,
        ));
        assert!(claim_kept(
            "Step 3A held step 3A back.",
            "Step 3A, the third rollout stage, held step 3A back.",
            &[&step],
        ));
        assert!(load_bearing_kept(
            "Step 3A held step 3A back.",
            "Step 3A, the third rollout stage, held step 3A back.",
            &[&step],
            &none,
        ));
        // A supporting definition's term and text both permit what
        // they carry.
        let supporting = definitions_load_bearing([&reviewed(
            "sweep 12",
            "the pass that doesn't run a dozen times",
        )]);
        assert!(load_bearing_kept(
            "The lane ran quiesce.",
            &format!("The lane ran quiesce, {gloss}, the sweep that doesn't run twelve times."),
            &targets,
            &supporting,
        ));
    }

    #[test]
    fn grammar_hedges_and_marks_cant_change_a_claim_behind_a_gloss() {
        // `#3464 daily-repair-pass`, the second delta review. Keeping
        // content words in order left every grammar word free to move,
        // leave or trade places, and counting only negations and
        // numbers let a hedge, a quantity, a unit or a `%` arrive
        // behind an honest gloss. The shapes stand in quantity here,
        // because one example of each is how a check stops at the
        // case somebody happened to probe.
        let quiesce = learned(
            "quiesce",
            "waiting until the cache writer has filed everything it was handed",
        );
        let gloss = "waiting until the cache writer has filed everything it was handed";
        let targets = [&quiesce];
        let none = LoadBearingAllowance::default();

        // Grammar the draft held. A preposition traded, a modal or a
        // copula dropped, an article gone: each used to pass, since
        // none of those words reached the subsequence at all.
        for (old, new) in [
            (
                "Quiesce held the lane in the cache.",
                format!("Quiesce, {gloss}, held the lane by the cache."),
            ),
            (
                "Quiesce filed the bookmarks for the lane.",
                format!("Quiesce, {gloss}, filed the bookmarks from the lane."),
            ),
            (
                "Quiesce held the lane with the gate.",
                format!("Quiesce, {gloss}, held the lane until the gate."),
            ),
            (
                "Bookmarks may survive a reload after quiesce.",
                format!("Bookmarks survive a reload after quiesce — {gloss}."),
            ),
            (
                "The lane can run quiesce before the check.",
                format!("The lane run quiesce, {gloss}, before the check."),
            ),
            (
                "The gate is green after quiesce.",
                format!("The gate green after quiesce — {gloss}."),
            ),
            (
                "The lane was held by quiesce.",
                format!("The lane held by quiesce — {gloss}."),
            ),
            (
                "Bookmarks survive a reload after quiesce.",
                format!("Bookmarks survive reload after quiesce — {gloss}."),
            ),
            (
                "Quiesce held the lane, and the gate landed it.",
                format!("Quiesce, {gloss}, held the lane, or the gate landed it."),
            ),
        ] {
            assert!(!claim_kept(old, &new, &targets), "{old} -> {new}");
        }
        // Marks the draft held, which an alphanumeric scan never saw.
        for (old, new) in [
            (
                "Quiesce cut 5% of the checks.",
                format!("Quiesce, {gloss}, cut 5 of the checks."),
            ),
            (
                "Quiesce saved $5 a night.",
                format!("Quiesce, {gloss}, saved 5 a night."),
            ),
            (
                "Quiesce held <5 checks back.",
                format!("Quiesce, {gloss}, held 5 checks back."),
            ),
            (
                "Quiesce cut 1/2 the checks.",
                format!("Quiesce, {gloss}, cut 1 2 the checks."),
            ),
            (
                "Quiesce held the lane (the cache one) back.",
                format!("Quiesce, {gloss}, held the lane the cache one back."),
            ),
        ] {
            assert!(!claim_kept(old, &new, &targets), "{old} -> {new}");
        }
        // An honest gloss still gets into the sentence however it
        // punctuates itself, and a plain-words replacement still
        // removes only its target.
        for new in [
            format!("Bookmarks survive a reload after quiesce — {gloss} [m:1]."),
            format!("Bookmarks survive a reload after quiesce ({gloss}) [m:1]."),
            format!("Bookmarks survive a reload after quiesce, {gloss}, [m:1]."),
            "Bookmarks survive a reload after the wait [m:1].".to_owned(),
        ] {
            assert!(
                claim_kept(
                    "Bookmarks survive a reload after quiesce [m:1].",
                    &new,
                    &targets
                ),
                "{new}"
            );
        }

        // Insertions. Order can't stop any of these, which is the
        // point of asserting both halves, and a definition that
        // doesn't carry the word doesn't permit it however honest the
        // gloss beside it is.
        let old = "Bookmarks survive a reload after quiesce [m:1].";
        for inserted in [
            "may",
            "might",
            "could",
            "should",
            "would",
            "will",
            "must",
            "probably",
            "perhaps",
            "maybe",
            "likely",
            "apparently",
            "reportedly",
            "roughly",
            "about",
            "nearly",
            "almost",
            "often",
            "sometimes",
            "usually",
            "always",
            "certainly",
            "one",
            "first",
            "second",
            "all",
            "few",
            "many",
            "several",
            "most",
            "some",
            "any",
            "each",
            "every",
            "both",
            "more",
            "less",
            "fewer",
            "only",
            "just",
            "even",
            "half",
            "twice",
            "whole",
            "better",
            "faster",
            "ms",
            "minutes",
            "days",
            "mb",
            "percent",
            "dollars",
            "times",
            "%",
            "$",
            "<",
            ">",
            "=",
            "#",
            "+",
            "/",
            "~",
            "@",
            "&",
        ] {
            let new =
                format!("Bookmarks {inserted} survive a reload after quiesce — {gloss} [m:1].");
            assert!(
                claim_kept(old, &new, &targets),
                "{inserted}: order lets this through"
            );
            assert!(
                !load_bearing_kept(old, &new, &targets, &none),
                "{inserted} beside an honest gloss: {new}"
            );
        }

        // What a definition carries travels once, in its own spelling,
        // and a second one doesn't. `may` in the packet doesn't permit
        // `must` either, since only negations share a key.
        let batch = learned(
            "quiesce",
            "waiting while the writer may file several batches, probably the first 5% in 3 ms",
        );
        let targets = [&batch];
        let old = "The lane ran quiesce before the check.";
        let honest = "The lane ran quiesce, waiting while the writer may file several \
                      batches, probably the first 5% in 3 ms, before the check.";
        assert!(claim_kept(old, honest, &targets));
        assert!(load_bearing_kept(old, honest, &targets, &none));
        for extra in [
            honest.replace("The lane ran", "The lane may ran"),
            honest.replace("The lane ran", "The lane several ran"),
            honest.replace("before the check", "before the 5% check"),
            honest.replace("The lane ran", "The lane must ran"),
        ] {
            assert!(!load_bearing_kept(old, &extra, &targets, &none), "{extra}");
        }
        // The named limit, unchanged and priced: counting lets the
        // packet's `may` be spent in the claim's run instead of the
        // gloss's, exactly as it did with a negation.
        assert!(load_bearing_kept(
            old,
            "The lane may ran quiesce, waiting while the writer files several batches, \
             probably the first 5% in 3 ms, before the check.",
            &targets,
            &none,
        ));

        // Through the real validator, where a refusal has to keep its
        // name: a hedge, a quantity and a traded preposition behind
        // an honest gloss all read as the claim changing.
        let (draft, _, check, plan, unknowns) = repair_fixture();
        let glossed = draft.replace(
            "after quiesce [m:111]",
            &format!("after quiesce — {gloss} [m:111]"),
        );
        let judge = |rewrite: &str| {
            validate_summary_rewrite(&draft, rewrite, &check, &plan, &unknowns, &[])
        };
        assert_eq!(judge(&glossed), Ok(()));
        for rewrite in [
            glossed.replace("Bookmarks survive", "Bookmarks may survive"),
            glossed.replace("Bookmarks survive", "Most Bookmarks survive"),
            glossed.replace("Bookmarks survive", "Bookmarks probably survive"),
            glossed.replace("a reload after", "one reload after"),
            glossed.replace("a reload after", "a reload % after"),
        ] {
            assert_eq!(judge(&rewrite), Err("claim_changed"), "{rewrite}");
        }
    }

    #[test]
    fn shape_and_position_close_the_families_a_list_couldnt() {
        // `#3464 daily-repair-pass`, the third delta review. The table
        // above enumerates words already in the list it tests, which
        // is how `hardly`, `fail to`, `if`, plural magnitudes and a
        // minus sign stayed free while it passed. These cases carry
        // the prescribed core, and beside it the members nobody
        // listed — `briskly`, `hesitate to`, `past 5`, `5 widgets`,
        // `millionth` — since those are what prove a rule is a class
        // rather than a longer list.
        let quiesce = learned(
            "quiesce",
            "waiting until the cache writer has filed everything it was handed",
        );
        let gloss = "waiting until the cache writer has filed everything it was handed";
        let targets = [&quiesce];
        let none = LoadBearingAllowance::default();
        let refuses = |old: &str, new: &str| {
            assert!(
                claim_kept(old, new, &targets),
                "order alone lets this through, which is the point: {new}"
            );
            assert!(
                !load_bearing_kept(old, new, &targets, &none),
                "{old} -> {new}"
            );
        };
        let old = "Bookmarks survive a reload after quiesce [m:111].";
        let honest = format!("Bookmarks survive a reload after quiesce — {gloss} [m:111].");

        // `-ly` by shape, hedge and catenative verbs by the `to` they
        // stand in front of, and inflections through the fold. The
        // unlisted members matter most here.
        for inserted in [
            "hardly",
            "scarcely",
            "barely",
            "supposedly",
            "briskly",
            "cheerfully",
            "fail to",
            "refuse to",
            "unable to",
            "cease to",
            "seem to",
            "tend to",
            "used to",
            "plan to",
            "expect to",
            "hope to",
            "struggle to",
            "continue to",
            "hesitate to",
            "volunteer to",
            "contrive to",
            "fails to",
            "failed to",
            "refusing to",
            "ceases to",
            "seems to",
            "stop",
            "somewhat",
            "again",
            "instead",
            "once",
            "thrice",
        ] {
            refuses(
                old,
                &honest.replace(
                    "Bookmarks survive",
                    &format!("Bookmarks {inserted} survive"),
                ),
            );
        }
        // The listed conditionals refuse — the list isn't the class,
        // and the newer test pins what it doesn't hold — and the
        // colon's label is a position.
        for opening in [
            "If",
            "Unless",
            "When",
            "Provided",
            "Supposing",
            "Assuming",
            "Although",
        ] {
            refuses(
                old,
                &format!("{opening} {}", honest[0..1].to_lowercase() + &honest[1..]),
            );
        }
        for label in ["False:", "Rumor:", "Denied:", "Unverified:"] {
            refuses(old, &format!("{label} {honest}"));
        }
        refuses(
            old,
            &honest.replace("handed [m:111]", "handed — update: reversed [m:111]"),
        );
        // Dating a claim, in the words the list holds.
        for dated in [
            "yesterday",
            "tomorrow",
            "today",
            "overnight",
            "on Friday",
            "in December",
            "on Wednesdays",
        ] {
            refuses(
                old,
                &honest.replace("handed [m:111]", &format!("handed {dated} [m:111]")),
            );
        }

        // Quantities. What stands beside a number answers by position,
        // so the prepositions and units nobody listed refuse with the
        // ones the review named, and the number system doesn't stop
        // at `twelfth` or at the singular magnitudes.
        let counted = "The gate passed 5 checks during quiesce [m:111].";
        for qualified in [
            "over 5",
            "under 5",
            "above 5",
            "below 5",
            "beyond 5",
            "up to 5",
            "close to 5",
            "exactly 5",
            "5 plus",
            "minus 5",
            "negative 5",
            "5 or so",
            "short of 5",
            "past 5",
            "near 5",
            "toward 5",
            "5 yen",
            "5 cores",
            "5 widgets",
            "5 furlongs",
        ] {
            refuses(
                counted,
                &format!("The gate passed {qualified} checks during quiesce — {gloss} [m:111]."),
            );
        }
        for magnitude in [
            "hundreds of",
            "thousands of",
            "millions of",
            "billions of",
            "dozens of",
            "tens of",
        ] {
            refuses(
                old,
                &honest.replace(
                    "Bookmarks survive",
                    &format!("{magnitude} bookmarks survive"),
                ),
            );
        }
        for ordinal in [
            "thirteenth",
            "twentieth",
            "eightieth",
            "millionth",
            "final",
            "next",
        ] {
            refuses(
                old,
                &honest.replace("a reload", &format!("a {ordinal} reload")),
            );
        }
        for smuggled in [
            "revenue doubled overnight",
            "latency halved",
            "usage fivefold",
            "numerous bookmarks",
        ] {
            refuses(
                old,
                &honest.replace("handed [m:111]", &format!("handed, {smuggled} [m:111]")),
            );
        }

        // Marks past the gloss's glue, and a sign by its position. A
        // range and the draft's own negative stand in the honest table
        // below, since neither is a sign somebody added.
        let grew = "Usage grew 5 percent during quiesce [m:111].";
        for signed in ["-5", "−5", "–5", "≈5", "∼5", "＋5", "∞ 5"] {
            refuses(
                grew,
                &format!("Usage grew {signed} percent during quiesce — {gloss} [m:111]."),
            );
        }
        for marked in ["5‰", "5％"] {
            refuses(
                "Usage grew 5 during quiesce [m:111].",
                &format!("Usage grew {marked} during quiesce — {gloss} [m:111]."),
            );
        }
        for new in [
            honest.replace("survive", "\"survive\""),
            honest.replace("survive", "“survive”"),
            honest.replace("survive", "'survive'"),
            honest.replace("[m:111].", "[m:111]?."),
            honest.replace("[m:111].", "[m:111]!."),
            honest.replace("survive a", "survive… a"),
            honest.replace("Bookmarks survive", "Bookmarks ｎｏｔ survive"),
            honest.replace("Bookmarks survive", "Bookmarks n\u{200b}ot survive"),
        ] {
            refuses(old, &new);
        }

        // The claim's own words stopped folding, so tense, number and
        // the `close`/`closed` collision refuse in the subsequence
        // itself. Case is what's left, and the residual test pins it.
        for (old, new) in [
            (
                "The gate passed during quiesce [m:1].",
                format!("The gate passes during quiesce — {gloss} [m:1]."),
            ),
            (
                "The gate is close during quiesce [m:1].",
                format!("The gate is closed during quiesce — {gloss} [m:1]."),
            ),
            (
                "The caches broke during quiesce [m:1].",
                format!("The cache broke during quiesce — {gloss} [m:1]."),
            ),
            (
                "The lease expired during quiesce [m:1].",
                format!("The lease expires during quiesce — {gloss} [m:1]."),
            ),
        ] {
            assert!(!claim_kept(old, &new, &targets), "{old} -> {new}");
        }
    }

    #[test]
    fn honest_glosses_still_stand_and_the_allowance_keeps_its_price() {
        // `#3464 daily-repair-pass`: both sides of the shape and
        // position rules. A rule that refuses `seem to` by refusing
        // every word in front of `to` would refuse `waiting for the
        // cache writer to finish` with it, so the canonical shapes
        // stand here in quantity, and what still passes stands beside
        // them as the priced residual it is rather than as a surprise
        // for the next review.
        let quiesce = learned(
            "quiesce",
            "waiting until the cache writer has filed everything it was handed",
        );
        let gloss = "waiting until the cache writer has filed everything it was handed";
        let targets = [&quiesce];
        let none = LoadBearingAllowance::default();
        let stands = |old: &str, new: &str| {
            assert!(claim_kept(old, new, &targets), "order: {old} -> {new}");
            assert!(
                load_bearing_kept(old, new, &targets, &none),
                "counts: {old} -> {new}"
            );
        };
        let old = "Bookmarks survive a reload after quiesce [m:111].";
        for new in [
            format!("Bookmarks survive a reload after quiesce — {gloss} [m:111]."),
            format!("Bookmarks survive a reload after quiesce ({gloss}) [m:111]."),
            format!("Bookmarks survive a reload after quiesce; {gloss} [m:111]."),
            format!("Bookmarks survive a reload after quiesce: {gloss} [m:111]."),
            format!("Bookmarks survive a reload after quiesce, which means {gloss} [m:111]."),
            format!("Bookmarks survive a reload after quiesce, {gloss}, [m:111]."),
            format!("Bookmarks survive a reload after quiesce [m:111] — {gloss}."),
            // The gloss's own grammar moves where the packet's words
            // carry it: `writer` and `handed` stand in front of `to`
            // in neither definition nor draft, and both pass, because
            // the rule asks for the word rather than the adjacency.
            "Bookmarks survive a reload after quiesce — waiting for the cache \
             writer to finish filing everything [m:111]."
                .to_owned(),
            "Bookmarks survive a reload after quiesce — the wait while the cache \
             writer files everything handed to it [m:111]."
                .to_owned(),
            "Bookmarks survive a reload after the waiting [m:111].".to_owned(),
            format!("Bookmarks survive a reload after {gloss} [m:111]."),
            format!("**Bookmarks** survive a reload after `quiesce` — {gloss} [m:111]."),
        ] {
            stands(old, &new);
        }
        for (old, new) in [
            (
                "- Bookmarks survive after quiesce [m:1].",
                format!("- Bookmarks survive after quiesce — {gloss} [m:1]."),
            ),
            // A range isn't a sign somebody added, and neither is the
            // draft's own negative or a bullet in front of a number.
            (
                "The gate took 5-10 minutes during quiesce [m:1].",
                format!("The gate took 5-10 minutes during quiesce — {gloss} [m:1]."),
            ),
            (
                "Usage grew -5 during quiesce [m:1].",
                format!("Usage grew -5 during quiesce — {gloss} [m:1]."),
            ),
            (
                "- 5 checks passed after quiesce [m:1].",
                format!("- 5 checks passed after quiesce — {gloss} [m:1]."),
            ),
            (
                "The gate passed 5 checks to land during quiesce [m:1].",
                format!("The gate passed 5 checks to land during quiesce — {gloss} [m:1]."),
            ),
        ] {
            stands(old, &new);
        }

        // What a definition carries travels, `-ly` and a contraction
        // included, and a second copy doesn't. A packet verb spent in
        // the claim's run is the wrong-run limit, pinned rather than
        // claimed away.
        let moonbase = reviewed("moonbase", "the nightly job that sweeps regenerable caches");
        assert!(load_bearing_kept(
            "Moonbase ran cleanly [m:1].",
            "Moonbase, the nightly job that sweeps regenerable caches, ran cleanly [m:1].",
            &[&moonbase],
            &none,
        ));
        assert!(!load_bearing_kept(
            "Moonbase ran [m:1].",
            "Moonbase nightly, the nightly job that sweeps regenerable caches, ran [m:1].",
            &[&moonbase],
            &none,
        ));
        let batch = learned(
            "quiesce",
            "waiting while the writer may file several batches, probably the first 5% in 3 ms",
        );
        assert!(load_bearing_kept(
            "The lane ran quiesce before the check [m:1].",
            "The lane ran quiesce, waiting while the writer may file several \
             batches, probably the first 5% in 3 ms, before the check [m:1].",
            &[&batch],
            &none,
        ));
        let mut row = reviewed("Row", "one tracked unit of work");
        row.case_sensitive = true;
        assert!(load_bearing_kept(
            "A row filled the cache before the Row moved [m:1].",
            "A row filled the cache before the Row, one tracked unit of work, moved [m:1].",
            &[&row],
            &none,
        ));
        stands(
            old,
            &format!("Bookmarks waiting to survive a reload after quiesce — {gloss} [m:111]."),
        );

        // Gloss-supplied grammar, which the changelog used to cover
        // with "all refuse". The subsequence can't tell the claim's
        // run from the gloss's, so where the gloss re-supplies a token
        // in a matching position the claim may trade or shed its own;
        // counts cap the copies, which is why this stays
        // position-dependent. Case, a roman numeral, a relative
        // fragment, scope punctuation and a Cyrillic lookalike stand
        // with it.
        for (old, new) in [
            (
                "The lane waited until quiesce [m:111].",
                format!("The lane waited with quiesce — {gloss} [m:111]."),
            ),
            (
                "During quiesce the writer filed the bookmarks [m:1].",
                format!("During quiesce — {gloss} — the bookmarks [m:1]."),
            ),
            (
                "The lane will march during quiesce [m:1].",
                format!("The lane will March during quiesce — {gloss} [m:1]."),
            ),
            (
                "Bookmarks survive a reload after quiesce [m:111].",
                format!("IX bookmarks survive a reload after quiesce — {gloss} [m:111]."),
            ),
            (
                "Bookmarks survive a reload after quiesce [m:111].",
                format!("Bookmarks that survive a reload after quiesce — {gloss} [m:111]."),
            ),
            (
                "Bookmarks survive a reload after quiesce [m:111].",
                format!("(Bookmarks survive a reload after quiesce — {gloss}) [m:111]."),
            ),
            (
                "Bookmarks survive a reload after quiesce [m:111].",
                // A Cyrillic `о`: adversarial, and priced rather than read.
                format!("Bookmarks do n\u{43e}t survive a reload after quiesce — {gloss} [m:111]."),
            ),
        ] {
            stands(old, &new);
        }

        // The allowance itself, through the real validator. What it
        // can do is a property of the count rather than these
        // spellings, and the changelog says that instead of naming
        // `zeta` as though nonsense were the limit.
        let (draft, _, check, plan, unknowns) = repair_fixture();
        let glossed = draft.replace(
            "after quiesce [m:111]",
            &format!("after quiesce — {gloss} [m:111]"),
        );
        let judge = |rewrite: &str| {
            validate_summary_rewrite(&draft, rewrite, &check, &plan, &unknowns, &[])
        };
        assert_eq!(judge(&glossed), Ok(()));
        for rewrite in [
            glossed.replace("Bookmarks survive", "Bookmarks fail to survive"),
            glossed.replace("Bookmarks survive", "Bookmarks seem to survive"),
            glossed.replace("Bookmarks survive", "Bookmarks hardly survive"),
            glossed.replace("Bookmarks survive", "If bookmarks survive"),
            glossed.replace("after quiesce", "after quiesce yesterday"),
        ] {
            assert_eq!(judge(&rewrite), Err("claim_changed"), "{rewrite}");
        }
        for (why, rewrite) in [
            (
                "pinned",
                glossed.replace("Bookmarks survive", "Pinned bookmarks survive"),
            ),
            (
                "users claim",
                glossed.replace("Bookmarks survive", "Users claim bookmarks survive"),
            ),
            (
                "a short second claim",
                glossed.replace("handed [m:111]", "handed, and users lost data [m:111]"),
            ),
            (
                "the gloss on the wrong noun",
                draft.replace(
                    "Bookmarks survive a reload after quiesce [m:111].",
                    &format!("Bookmarks, {gloss}, survive a reload after quiesce [m:111]."),
                ),
            ),
        ] {
            assert_eq!(judge(&rewrite), Ok(()), "{why}: {rewrite}");
        }
    }

    #[test]
    fn the_list_names_what_it_holds_and_the_allowance_changes_the_claim() {
        // `#3464 daily-repair-pass`, the c54a delta review. Shape and
        // position weren't the problem; the claim was, since
        // conditions and dates stood as "genuinely closed" while
        // `as long as`, `on Fri` and `at midnight` walked past, a
        // qualifier one noun away from its number did the work of
        // `at least 5`, and every residual surface gave three foreign
        // words an enumerated few powers where one word can deny a
        // claim; the round after that found the same frame hedging a
        // fact, obliging it, widening it and causing it, which is why
        // the sentence is a property of the count now. The
        // cheap ordinary members refuse here, and what the list
        // doesn't hold stands beside them as the priced residual,
        // through the real validator where the allowance is what's
        // carrying it.
        let quiesce = learned(
            "quiesce",
            "waiting until the cache writer has filed everything it was handed",
        );
        let gloss = "waiting until the cache writer has filed everything it was handed";
        let targets = [&quiesce];
        let none = LoadBearingAllowance::default();
        let refuses = |old: &str, new: &str| {
            assert!(claim_kept(old, new, &targets), "order: {old} -> {new}");
            assert!(
                !load_bearing_kept(old, new, &targets, &none),
                "counts: {old} -> {new}"
            );
        };
        let stands = |old: &str, new: &str| {
            assert!(claim_kept(old, new, &targets), "order: {old} -> {new}");
            assert!(
                load_bearing_kept(old, new, &targets, &none),
                "counts: {old} -> {new}"
            );
        };
        let old = "Bookmarks survive a reload after quiesce [m:111].";
        let honest = format!("Bookmarks survive a reload after quiesce — {gloss} [m:111].");
        let lower = honest[0..1].to_lowercase() + &honest[1..];

        for opening in [
            "Lest",
            "Whenever",
            "Regardless,",
            "Notwithstanding that",
            "Pending",
            "Given",
            "Insofar as",
        ] {
            refuses(old, &format!("{opening} {lower}"));
        }
        for dated in [
            "on Fri",
            "in Dec",
            "in Sept",
            "at midnight",
            "at noon",
            "this weekend",
            "this morning",
            "in winter",
            "in spring",
            "at dawn",
            "at dusk",
            "by EOD",
            "a fortnight ago",
        ] {
            refuses(
                old,
                &honest.replace("handed [m:111]", &format!("handed {dated} [m:111]")),
            );
        }
        // Immediate adjacency, closed where a word or a determiner was
        // the whole shield and named where it wasn't.
        let counted = "The gate passed 5 checks during quiesce [m:111].";
        for new in [
            format!("The gate passed 5 checks plus during quiesce — {gloss} [m:111]."),
            format!("The gate passed 5 checks minimum during quiesce — {gloss} [m:111]."),
            format!("The gate passed 5 checks maximum during quiesce — {gloss} [m:111]."),
            format!("The gate passed 5 checks altogether during quiesce — {gloss} [m:111]."),
            format!("The gate passed 5 checks total during quiesce — {gloss} [m:111]."),
            format!("The gate passed beyond the 5 checks during quiesce — {gloss} [m:111]."),
            format!("The gate passed over our 5 checks during quiesce — {gloss} [m:111]."),
        ] {
            refuses(counted, &new);
        }
        refuses(
            "Usage grew 5 percent during quiesce [m:111].",
            &format!("Usage grew - 5 percent during quiesce — {gloss} [m:111]."),
        );
        // The draft's own closer, determiner and spaced range stand,
        // as the bullet beside them in the honest table does.
        for (old, new) in [
            (
                "The gate passed 5 checks total during quiesce [m:1].",
                format!("The gate passed 5 checks total during quiesce — {gloss} [m:1]."),
            ),
            (
                "The gate took 5 - 10 minutes during quiesce [m:1].",
                format!("The gate took 5 - 10 minutes during quiesce — {gloss} [m:1]."),
            ),
            (
                "The gate passed the 5 checks during quiesce [m:1].",
                format!("The gate passed the 5 checks during quiesce — {gloss} [m:1]."),
            ),
        ] {
            stands(old, &new);
        }

        // What the list and the adjacency don't reach. Each of these
        // is ordinary prose rather than a spelling somebody forgot,
        // which is why the changelog names them instead of calling
        // the classes closed.
        for opening in ["As long as", "In case"] {
            stands(old, &format!("{opening} {lower}"));
        }
        stands(
            old,
            &format!("Were bookmarks to survive a reload after quiesce — {gloss} [m:111]."),
        );
        stands(
            counted,
            &format!("Had the gate passed 5 checks during quiesce — {gloss} [m:111]."),
        );
        stands(
            old,
            &honest.replace("Bookmarks survive", "Bookmarks did survive"),
        );
        for dated in ["by standup", "at Christmas", "by payday"] {
            stands(
                old,
                &honest.replace("handed [m:111]", &format!("handed {dated} [m:111]")),
            );
        }
        for inserted in ["also", "alone", "somehow", "indeed", "downstream"] {
            stands(
                old,
                &honest.replace(
                    "Bookmarks survive",
                    &format!("Bookmarks {inserted} survive"),
                ),
            );
        }
        for quantity in ["Loads of", "Tons of", "A couple of", "Myriad", "Plenty of"] {
            stands(old, &format!("{quantity} {lower}"));
        }
        for new in [
            format!("The gate passed 5 checks combined during quiesce — {gloss} [m:111]."),
            format!("The gate passed 5 checks tops during quiesce — {gloss} [m:111]."),
            format!("The gate passed 5 checks max during quiesce — {gloss} [m:111]."),
            format!("The gate passed 5 checks and counting during quiesce — {gloss} [m:111]."),
        ] {
            stands(counted, &new);
        }
        // Numbers stand only as far as the system the code holds.
        // Zero and a dozen are in it, so their ordinals refuse, while
        // a number named any other way isn't a number to this check
        // and rides the allowance like any other foreign word.
        for inserted in ["zeroth", "dozenth"] {
            refuses(
                old,
                &honest.replace(
                    "Bookmarks survive",
                    &format!("The {inserted} bookmarks survive"),
                ),
            );
        }
        for quantity in ["Quintillions of", "Zillions of", "Scores of", "IX"] {
            stands(old, &format!("{quantity} {lower}"));
        }
        for inserted in ["quintillionth", "umpteenth"] {
            stands(
                old,
                &honest.replace(
                    "Bookmarks survive",
                    &format!("The {inserted} bookmarks survive"),
                ),
            );
        }
        stands(
            "Bookmarks [m:111] survive a reload after quiesce.",
            &format!("Bookmarks hesitate [m:111] to survive a reload after quiesce — {gloss}."),
        );
        stands(old, &format!("(False): {honest}"));
        stands(old, &format!("False — {honest}"));
        stands(
            "Usage grew 5 percent during quiesce [m:111].",
            &format!("Usage grew (5) percent during quiesce — {gloss} [m:111]."),
        );
        // The honest side pays for the same words: `in other words`
        // carries a listed quantifier, and `family` ends in `ly`.
        refuses(
            old,
            &honest.replace("quiesce — waiting", "quiesce, in other words waiting"),
        );
        refuses(
            old,
            &honest.replace("the cache writer", "the cache family writer"),
        );

        // The allowance's reach, through the real validator. These
        // spellings stand for a property of the count rather than
        // closing it: the same frame that denies a fact also makes it
        // uncertain or required, a few words widen it as readily as
        // they narrow it, and the grammar that causes one clause from
        // another charges the count nothing. Listing any of them
        // would only move the boundary to the next spelling.
        let (draft, _, check, plan, unknowns) = repair_fixture();
        let glossed = draft.replace(
            "after quiesce [m:111]",
            &format!("after quiesce — {gloss} [m:111]"),
        );
        let judge = |rewrite: &str| {
            validate_summary_rewrite(&draft, rewrite, &check, &plan, &unknowns, &[])
        };
        for (why, rewrite) in [
            (
                "false that",
                glossed.replace("Bookmarks survive", "It is false that bookmarks survive"),
            ),
            (
                "untrue",
                glossed.replace("Bookmarks survive", "It is untrue that bookmarks survive"),
            ),
            (
                "impossible",
                glossed.replace(
                    "Bookmarks survive",
                    "It is impossible that bookmarks survive",
                ),
            ),
            (
                "a myth",
                glossed.replace("Bookmarks survive", "It is a myth that bookmarks survive"),
            ),
            (
                "as long as",
                glossed.replace("Bookmarks survive", "As long as bookmarks survive"),
            ),
            (
                "in case",
                glossed.replace("Bookmarks survive", "In case bookmarks survive"),
            ),
            (
                "by standup",
                glossed.replace("handed [m:111]", "handed by standup [m:111]"),
            ),
            (
                "loads of",
                glossed.replace("Bookmarks survive", "Loads of bookmarks survive"),
            ),
            (
                "possible that",
                glossed.replace("Bookmarks survive", "It is possible that bookmarks survive"),
            ),
            (
                "required that",
                glossed.replace("Bookmarks survive", "It is required that bookmarks survive"),
            ),
            (
                "guaranteed that",
                glossed.replace(
                    "Bookmarks survive",
                    "It is guaranteed that bookmarks survive",
                ),
            ),
            (
                "for everyone",
                glossed.replace("a reload after", "a reload for everyone after"),
            ),
            (
                "and so",
                glossed.replace(
                    "Bookmarks survive",
                    "The writer flushed the cache and so bookmarks survive",
                ),
            ),
            (
                "scores of",
                glossed.replace("Bookmarks survive", "Scores of bookmarks survive"),
            ),
        ] {
            assert_eq!(judge(&rewrite), Ok(()), "{why}: {rewrite}");
        }
        for rewrite in [
            glossed.replace("Bookmarks survive", "Lest bookmarks survive"),
            glossed.replace("handed [m:111]", "handed on Fri [m:111]"),
        ] {
            assert_eq!(judge(&rewrite), Err("claim_changed"), "{rewrite}");
        }
    }

    #[test]
    fn a_dropped_target_leaves_plain_words_where_the_reader_first_met_it() {
        // `#3464 daily-repair-pass`: the first sentence of the draft
        // answers for each target, and the check's named limits stand
        // beside the refusals rather than being quietly tightened.
        let (draft, _, check, plan, unknowns) = repair_fixture();
        let glossed = draft.replace(
            "after quiesce [m:111]",
            "after quiesce — waiting until the cache writer has filed everything \
             it was handed [m:111]",
        );
        let judge = |rewrite: &str| {
            validate_summary_rewrite(&draft, rewrite, &check, &plan, &unknowns, &[])
        };
        for (why, rewrite, reason) in [
            (
                "deleted into a broken sentence",
                draft
                    .replace("after quiesce [m:111]", "after [m:111]")
                    .replace("ran quiesce again", "ran again"),
                "target_unglossed",
            ),
            (
                "the first use bare beside a proper later gloss",
                draft
                    .replace("after quiesce [m:111]", "after [m:111]")
                    .replace(
                        "ran quiesce again",
                        "ran quiesce, waiting until the cache writer has filed \
                         everything it was handed, again",
                    ),
                "target_unglossed",
            ),
            (
                "a flip beside an honest gloss",
                glossed.replace("Bookmarks survive", "Bookmarks do not survive"),
                "claim_changed",
            ),
            (
                "an added number beside an honest gloss",
                glossed.replace("Bookmarks survive", "999 Bookmarks survive"),
                "claim_changed",
            ),
        ] {
            assert_eq!(judge(&rewrite), Err(reason), "{why}: {rewrite}");
        }
        // Sense isn't judged, and neither is a stray word the paraphrase
        // allowance can't tell from ordinary glue. An inserted `zeta`,
        // definition words without sense and an antonym beside an
        // intact claim all stand; the changelog and the validator's
        // own documentation say so. A modal stood here too until the
        // second delta review, and it refuses now beside the other
        // hedges.
        for (why, rewrite) in [
            (
                "zeta beside an intact claim",
                glossed.replace("after quiesce", "after zeta quiesce"),
            ),
            (
                "keyword stuffing",
                draft.replace(
                    "after quiesce [m:111]",
                    "after quiesce — cache writer filed handed [m:111]",
                ),
            ),
            (
                "an antonym beside an intact claim",
                glossed.replace("a reload after", "a reload vanish after"),
            ),
        ] {
            assert_eq!(judge(&rewrite), Ok(()), "{why}: {rewrite}");
        }

        // A small judge for drafts the shared fixture doesn't hold.
        let judge_draft = |draft: &str, definitions: &[Definition], rewrite: &str| {
            let check = check_summary_terms(draft, definitions, &[], &[]);
            let plan = plan_summary_repair(
                &check,
                definitions,
                &[],
                &learning_of(&[], &[]),
                3,
                draft,
                0,
            );
            validate_summary_rewrite(draft, rewrite, &check, &plan, &[], &[])
        };
        let quiesce = vec![reviewed(
            "quiesce",
            "waiting until the cache writer has filed everything it was handed",
        )];
        let gloss = "waiting until the cache writer has filed everything it was handed";

        // A citation that merely moved across a word keeps the section
        // sequence, so the claim is what refuses it.
        let draft = "## Product changes\n\nQuiesce held the gate [m:1] back before the \
                     check.\n\n## Ops and infrastructure\n\nThe disk behaved [m:2].";
        assert_eq!(
            judge_draft(
                draft,
                &quiesce,
                &draft.replace("Quiesce held", &format!("Quiesce, {gloss}, held")),
            ),
            Ok(())
        );
        assert_eq!(
            judge_draft(
                draft,
                &quiesce,
                &draft
                    .replace("Quiesce held", &format!("Quiesce, {gloss}, held"))
                    .replace(
                        "the gate [m:1] back before the check",
                        "the gate back before the check [m:1]"
                    ),
            ),
            Err("claim_changed")
        );

        // A definition word the draft already held isn't a replacement,
        // while the same word added by the rewrite is.
        let draft = "## Product changes\n\nThe cache survived a reload after quiesce \
                     [m:1].\n\n## Ops and infrastructure\n\nThe disk behaved [m:2].";
        assert_eq!(
            judge_draft(draft, &quiesce, &draft.replace("after quiesce", "after")),
            Err("target_unglossed")
        );
        assert_eq!(
            judge_draft(
                draft,
                &quiesce,
                &draft.replace("after quiesce", "after the cache")
            ),
            Ok(())
        );

        // A heading doesn't count where prose follows, and a heading
        // alone takes the gloss itself, which is what the prompt says
        // now that it matches the check.
        let draft = "## Product changes\n\n### Quiesce\nBookmarks survive a reload after \
                     quiesce [m:1].\n\n## Ops and infrastructure\n\nThe disk behaved [m:2].";
        assert_eq!(
            judge_draft(
                draft,
                &quiesce,
                &draft.replace("### Quiesce\n", &format!("### Quiesce, {gloss}\n")),
            ),
            Err("target_unglossed"),
            "glossing the heading leaves the prose bare"
        );
        assert_eq!(
            judge_draft(
                draft,
                &quiesce,
                &draft.replace(
                    "after quiesce [m:1]",
                    &format!("after quiesce — {gloss} [m:1]")
                ),
            ),
            Ok(())
        );
        let draft = "## Product changes\n\n### Quiesce\nBookmarks survive a reload \
                     [m:1].\n\n## Ops and infrastructure\n\nThe disk behaved [m:2].";
        assert_eq!(
            judge_draft(
                draft,
                &quiesce,
                &draft.replace("### Quiesce\n", &format!("### Quiesce, {gloss}\n")),
            ),
            Ok(())
        );
        assert_eq!(
            judge_draft(draft, &quiesce, &draft.replace("### Quiesce\n", "###\n")),
            Err("target_unglossed")
        );

        // The allowance belongs to a sentence's own targets. The gate's
        // definition carries a negation, and it doesn't launder a flip
        // in quiesce's sentence; a supporting definition's negation and
        // number do travel, since a gloss may bring that term in.
        let definitions = vec![
            reviewed(
                "quiesce",
                "waiting until the cache writer has filed everything it was handed",
            ),
            reviewed(
                "gate",
                "the validation run that doesn't land a change alone",
            ),
        ];
        let draft = "## Product changes\n\nBookmarks survive after quiesce [m:1]. The gate \
                     held the lane [m:2].\n\n## Ops and infrastructure\n\nThe disk behaved \
                     [m:3].";
        let honest = draft
            .replace(
                "after quiesce [m:1]",
                &format!("after quiesce — {gloss} [m:1]"),
            )
            .replace(
                "The gate held",
                "The gate, the validation run that doesn't land a change alone, held",
            );
        assert_eq!(judge_draft(draft, &definitions, &honest), Ok(()));
        assert_eq!(
            judge_draft(
                draft,
                &definitions,
                &honest.replace("Bookmarks survive", "Bookmarks do not survive"),
            ),
            Err("claim_changed")
        );
        let definitions = vec![
            reviewed(
                "quiesce",
                "waiting for moonbase to finish filing everything",
            ),
            reviewed("moonbase", "the sweep that doesn't run 3 times a night"),
        ];
        let draft = "## Product changes\n\nBookmarks survive after quiesce [m:1].\n\n\
                     ## Ops and infrastructure\n\nThe disk behaved [m:2].";
        assert_eq!(
            judge_draft(
                draft,
                &definitions,
                &draft.replace(
                    "after quiesce [m:1]",
                    "after quiesce, waiting for moonbase to finish filing everything, \
                     the sweep that doesn't run 3 times a night [m:1]",
                ),
            ),
            Ok(()),
            "a supporting term may join the prose with what its definition carries"
        );
    }

    #[test]
    fn case_sensitive_terms_keep_their_identities_through_the_plan() {
        let mut row = reviewed("Row", "one tracked unit of work");
        row.case_sensitive = true;
        let definitions = vec![row];
        let unknowns = vec!["row".to_owned()];

        // Both spellings stand, so both terms do, and only the
        // registered one can be a target.
        let draft = "## Product changes\n\nThe Row moved to done [m:111].\n\n\
                     ## Ops and infrastructure\n\nA row filled the cache [m:222].";
        let check = check_summary_terms(draft, &definitions, &unknowns, &[]);
        assert_eq!(
            check
                .terms
                .iter()
                .map(|term| (term.key.as_str(), term.term.as_str()))
                .collect::<Vec<_>>(),
            [("row\u{1}row", "row"), ("row", "Row")]
        );
        let learning = learning_of(&[("row\u{1}row", TermOutcome::FoundExisting)], &[]);
        let plan = plan_summary_repair(&check, &definitions, &[], &learning, 3, draft, 0);
        assert_eq!(plan.receipt.targets, ["Row"]);
        assert_eq!(plan.receipt.target_keys, ["row"]);
        assert_eq!(plan.receipt.terms[0].status, SummaryTermStatus::Dangling);
        assert_eq!(
            validate_summary_rewrite(
                draft,
                &draft.replace("The Row moved", "The Row, one tracked unit of work, moved",),
                &check,
                &plan,
                &unknowns,
                &[],
            ),
            Ok(()),
            "glossing Row leaves the unknown row's sentence alone"
        );

        // Only the registered spelling stands. The report names that
        // term rather than inventing a wrong-case one beside it.
        let draft = "The Row moved to done.";
        let check = check_summary_terms(draft, &definitions, &unknowns, &[]);
        assert_eq!(check.terms.len(), 1, "{:?}", check.terms);
        assert_eq!(check.terms[0].term, "Row");
        assert!(check.terms[0].reported_unknown);
        assert_eq!(check.reported_terms[0].key, "row");

        // A draft the server explained itself needs no call, and the
        // same words reported unknown still do: the model said it
        // didn't know what it was saying.
        let definitions = vec![reviewed(
            "moonbase",
            "the nightly job that sweeps regenerable caches from idle slots",
        )];
        let draft = "Moonbase, the nightly job that sweeps regenerable caches from \
                     idle slots, ran cleanly.";
        for (unknowns, status, targets) in [
            (Vec::new(), SummaryTermStatus::Grounded, 0),
            (vec!["moonbase".to_owned()], SummaryTermStatus::Unglossed, 1),
        ] {
            let check = check_summary_terms(draft, &definitions, &unknowns, &[]);
            let plan = plan_summary_repair(
                &check,
                &definitions,
                &[],
                &learning_of(&[], &[]),
                3,
                draft,
                0,
            );
            assert_eq!(plan.receipt.terms[0].status, status, "{unknowns:?}");
            assert_eq!(plan.receipt.targets.len(), targets, "{unknowns:?}");
        }
    }

    #[test]
    fn an_oversized_draft_is_never_scanned_or_sent_to_learning() {
        let definitions = vec![
            held("moonbase", "an old gloss", Origin::Learned, false),
            reviewed("gate", "the validation run"),
        ];
        let draft = "Moonbase met the gate after quiesce. ".repeat(400);
        assert!(draft.chars().count() > MAX_REPAIR_DRAFT_CHARS);
        let check = check_summary_terms(&draft, &definitions, &["quiesce".to_owned()], &[]);
        assert!(check.too_large);
        assert!(check.terms.is_empty());
        assert!(
            check.lookup_terms.is_empty(),
            "learning spends no summary-only lookup on a draft nobody can repair"
        );
        assert_eq!(check.reported_terms[0].key, "quiesce");
        let plan = plan_summary_repair(
            &check,
            &definitions,
            &[],
            &learning_of(&[("quiesce", TermOutcome::NotFound)], &[]),
            3,
            &draft,
            2,
        );
        assert_eq!(plan.receipt.outcome, RepairOutcome::Skipped);
        assert_eq!(plan.receipt.reason.as_deref(), Some("summary_too_large"));
        assert_eq!(plan.receipt.unknown_terms_cut_by_parser, 2);
        assert_eq!(plan.receipt.counts().checked, 0);
        assert_eq!(plan.receipt.counts().unattempted, 0);
        assert_eq!(
            plan.receipt.counts().drafts_too_large_to_check,
            1,
            "no terms were checked, so the draft itself is what the record counts"
        );
        assert_eq!(
            plan.final_definitions.len(),
            2,
            "the metric still gets its snapshot"
        );
    }
}
