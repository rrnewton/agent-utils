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
//! in this module at all.
//! There's no repair pass and there are no new candidate classes either,
//! since `#3464` and `#3463` own those and need fixtures of their own.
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
    closure, occurrences, Definition, Origin, ResolveError, Spend, TermKey,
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
}

/// Resources one calibration step spent, as the receipt files them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpendReceipt {
    /// Model calls made.
    pub model_calls: usize,
    /// Searches counted here, which isn't every read retrieval made.
    /// Reply extraction counts each search page it asked for, a failed
    /// page included, and a lookup counts its all-channel searches. An
    /// extraction that read a recorded definition thread asked for no
    /// page (`#3467`), so it counts none. Document searches, thread and
    /// recent-channel scans, and a snapshot's source check per learned
    /// row don't count as searches either.
    pub retrieval_searches: usize,
    /// Milliseconds the counted retrieval took, failures included. A
    /// lookup's span runs from its thread and recent-channel scans
    /// through its all-channel searches, while its document search and
    /// every snapshot source check stay outside it; reply extraction
    /// charges its whole paging loop, an error exit included, or its
    /// recorded-thread scan where it read one instead.
    pub retrieval_ms: u64,
}

impl SpendReceipt {
    fn add(&mut self, spend: Spend) {
        self.model_calls = self.model_calls.saturating_add(spend.model_calls);
        self.retrieval_searches = self
            .retrieval_searches
            .saturating_add(spend.retrieval_searches);
        self.retrieval_ms = self.retrieval_ms.saturating_add(spend.retrieval_ms);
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
    /// The standing question reached its seven-day bound, or carried no
    /// key to reconcile under, and this run cleared it.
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
    /// doesn't fit the provider's cap beside the bridge's.
    EnvelopeTooLarge,
    /// The channel isn't writable.
    ChannelNotWritable,
    /// The question's intent couldn't reach disk, so nothing posted.
    IntentNotFiled,
    /// This channel's bridge isn't asserted to configure the system
    /// sender class (`#3454`), so a request would post into a bridge
    /// that can't classify it. Nothing posts until it is.
    SenderClassNotConfigured,
}

/// One term calibration didn't attempt, with the reason.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnattemptedTerm {
    /// The term as it was reported or asked.
    pub term: String,
    /// Why its turn didn't come.
    pub reason: UnattemptedReason,
}

fn unattempted(terms: &[String], reason: UnattemptedReason) -> Vec<UnattemptedTerm> {
    terms
        .iter()
        .map(|term| UnattemptedTerm {
            term: term.clone(),
            reason,
        })
        .collect()
}

/// What reading a standing question's replies did on one run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingReceipt {
    /// Terms charged against the run's term cap. A term a learned row
    /// already settles still charges one, as it always has, so this
    /// isn't the same number as the extractions below.
    pub term_budget_used: usize,
    /// Reply extractions actually run.
    pub extractions: usize,
    /// Standing terms a linked learned row already settled. Each one
    /// charged the term cap above without an extraction, so naming them
    /// is what keeps that charge from reading as work nobody can see.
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
}

/// One term and the verdict its answer carried.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerdictRecord {
    /// The term as it was asked.
    pub term: String,
    /// What the agent said.
    pub verdict: crate::definition_requests::AnswerVerdict,
}

/// One reported unknown and what learning made of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermOutcomeRecord {
    /// The term as the summary reported it.
    pub term: String,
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
    /// The exact outcome of every distinct term the summary reported.
    pub outcomes: Vec<TermOutcomeRecord>,
    /// Resources the resolver spent on the batch.
    pub spend: SpendReceipt,
    /// Reported terms nobody looked up. A term too long to look up isn't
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

/// What one daily run's calibration spent and left alone.
///
/// Daily resets this when it files an attempt and fills it in as the
/// steps run, so a quiet day, a failed summary and a filed summary each
/// leave a receipt that describes the run they actually had. `warmup`
/// and `learning` stay absent where the run never reached them, rather
/// than reading as steps that spent nothing.
///
/// The state file stays version 1, and only `calibration` itself
/// defaults there. The nested receipt types carry no blanket field
/// defaults, so every field added inside one of them needs its own
/// `#[serde(default)]`, as `settled` and `unknowns_reported` have, or a
/// state file a previous build filed stops parsing whole.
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
                });
        }
    }
}

fn attempt_mut<'a>(
    glossary: &'a mut ChannelGlossary,
    term: &str,
) -> &'a mut crate::definition_requests::TermAttempt {
    let norm = normalize(term);
    if !glossary.asked_terms.contains(&norm) {
        glossary.asked_terms.push(norm.clone());
        let excess = glossary.asked_terms.len().saturating_sub(500);
        glossary.asked_terms.drain(..excess);
    }
    if let Some(at) = glossary
        .definition_attempts
        .iter()
        .position(|held| held.normalized == norm)
    {
        return &mut glossary.definition_attempts[at];
    }
    glossary
        .definition_attempts
        .push(crate::definition_requests::TermAttempt {
            term: term.to_owned(),
            normalized: norm,
            attempts: 0,
            last_asked_ms: 0,
            verdict: None,
        });
    // Bounded like the flat list beside it. A term pushed out by five
    // hundred others could be asked again, which is a slower loop
    // than anyone will meet and a smaller state file than keeping
    // every term a deployment ever met.
    let excess = glossary.definition_attempts.len().saturating_sub(500);
    glossary.definition_attempts.drain(..excess);
    glossary
        .definition_attempts
        .last_mut()
        .expect("just pushed")
}

/// Why no envelope may post in this channel right now, where the
/// answer doesn't need a provider call to know.
///
/// The three conditions the record has to name stand together here: a
/// writable channel, a classable thread, and a configured sender
/// class. Checking the thread's provider half before an intent is
/// filed keeps a Google Chat channel from accumulating batches no
/// bridge could ever admit, while a store that can't record a root
/// still surfaces later, with the intent standing.
fn asking_refusal(
    state: &AppState,
    channel: &ChannelInfo,
    host: &Host<'_>,
) -> Option<UnattemptedReason> {
    if !host.asking {
        Some(UnattemptedReason::AskingDisabled)
    } else if !sender_class_configured(state, channel) {
        Some(UnattemptedReason::SenderClassNotConfigured)
    } else if !channel.writable {
        Some(UnattemptedReason::ChannelNotWritable)
    } else if crate::definition_requests::bridge_kind(state, channel).is_none()
        || !crate::definition_requests::valid_resource(channel.id.as_str())
    {
        Some(UnattemptedReason::ThreadNotClassable)
    } else {
        None
    }
}

struct Driven {
    posted: usize,
    too_large: Vec<String>,
    refusal: Option<UnattemptedReason>,
}

/// Take one standing batch as far as it can go: its weekly thread
/// ensured and recorded, its terms split at the provider's cap, the
/// split filed, and only then its envelopes posted.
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
        refusal: None,
    };
    let thread_id = {
        let request = &mut glossary.pending_requests[index];
        match crate::definition_requests::ensure_thread(state, channel, request).await {
            Ok(thread_id) => thread_id,
            Err(crate::definition_requests::PostRefusal::ThreadNotClassable(why)) => {
                note_failure(state, glossary, why);
                driven.refusal = Some(UnattemptedReason::ThreadNotClassable);
                return driven;
            }
            Err(crate::definition_requests::PostRefusal::Failed(why)) => {
                note_failure(
                    state,
                    glossary,
                    format!("opening the weekly definition thread failed; intent stands: {why}"),
                );
                driven.refusal = Some(UnattemptedReason::QuestionNotPosted);
                return driven;
            }
        }
    };
    if glossary.pending_requests[index].posts.is_empty() {
        let request = &glossary.pending_requests[index];
        let base = crate::definition_requests::BatchBase {
            stem: crate::definition_requests::stem(
                "daily-glossary",
                channel.id.as_str(),
                &request.asked_ms.to_string(),
            ),
            channel_id: channel.id.as_str().to_owned(),
            thread_id: crate::definition_requests::bridge_thread(channel.id.as_str(), &thread_id),
            week: request.week.clone(),
            resolver_version: crate::glossary_lookup_log::ENGINE.to_owned(),
            extractor_version: crate::understanding::EXTRACTOR.to_owned(),
        };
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
            })
            .collect();
    }
    // The thread and the exact envelopes reach disk before any of them
    // posts. A crash after this retries the same bytes under the same
    // keys, never a rebuilt batch the bridge would read as new work.
    if let Err(why) = (host.persist)(glossary, learning) {
        note_failure(
            state,
            glossary,
            format!("glossary intent wasn't filed: {why}"),
        );
        driven.refusal = Some(UnattemptedReason::IntentNotFiled);
        return driven;
    }
    if glossary.pending_requests[index].posts.is_empty() {
        return driven;
    }
    let answer = {
        let request = &mut glossary.pending_requests[index];
        crate::definition_requests::post_batch(state, channel, request, now_ms).await
    };
    match answer {
        Ok(posted) => driven.posted = posted,
        Err(crate::definition_requests::PostRefusal::ThreadNotClassable(why)) => {
            note_failure(state, glossary, why);
            driven.refusal = Some(UnattemptedReason::ThreadNotClassable);
        }
        Err(crate::definition_requests::PostRefusal::Failed(why)) => {
            note_failure(
                state,
                glossary,
                format!("asking the coding agent failed; intent stands: {why}"),
            );
            driven.refusal = Some(UnattemptedReason::QuestionNotPosted);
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
    for (index, term) in pending.terms.iter().enumerate() {
        let attempt = glossary
            .definition_attempts
            .iter()
            .find(|held| held.normalized == normalize(term))
            .map_or(1, |held| held.attempts.max(1));
        let sources = reply
            .as_ref()
            .filter(|message| {
                crate::glossary_query::bounded_contains(
                    &crate::glossary_query::match_fold(&message.content),
                    &crate::glossary_query::match_fold(term),
                )
            })
            .and_then(|message| {
                crate::definition_requests::source_of(state, message, &message.content)
            })
            .into_iter()
            .collect();
        terms.push(crate::definition_requests::DefinitionTerm {
            term: term.clone(),
            normalized: normalize(term),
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
    glossary
        .pending_requests
        .push(crate::definition_requests::PendingDefinitionRequest {
            week,
            thread_id: None,
            root_message_id: None,
            asked_ms: pending.asked_ms,
            terms,
            posts: Vec::new(),
        });
}

/// Whether a held learned definition already settles `term`: a row
/// whose closure grounds. A linked row that still dangles doesn't,
/// because that dangling row is often why the term was asked. A
/// reviewed term isn't settled here either (`#3456`): its thread is
/// read once, so an answer that lost the race to the reviewed file
/// stands as a proposal a person decides instead of vanishing, and a
/// thread with no answer settles it then.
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

/// Read standing requests' answers before the summary, so a definition
/// the coding agent already gave can warm it up.
///
/// Batches stand side by side and each is read in the thread it was
/// asked in, which is what lets a request survive its week: a run in
/// a later week still opens the earlier thread, and a late answer
/// counts. The term cap charges the prose question an older build
/// posted first, then batches oldest first, and a term the cap
/// deferred isn't retired however old its batch is — nobody read its
/// thread, so nobody can say it went unanswered. An unposted batch
/// posts under its own keys and waits, as the prose intent did.
#[allow(clippy::too_many_lines)]
pub async fn pending_replies(
    state: &AppState,
    channel: &ChannelInfo,
    now_ms: i64,
    glossary: &mut ChannelGlossary,
    host: &mut Host<'_>,
) -> PendingReceipt {
    let cap = state.config.summaries.daily_glossary_terms;
    let mut receipt = PendingReceipt::default();
    ensure_attempts(glossary);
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
        if pending.key.is_empty() || now_ms.saturating_sub(pending.asked_ms) >= PENDING_QUESTION_MS
        {
            glossary.pending_question = None;
            receipt.unattempted.extend(unattempted(
                &pending.terms,
                UnattemptedReason::QuestionExpired,
            ));
        } else if !pending.posted {
            if let Some(reason) = asking_refusal(state, channel, host) {
                receipt
                    .unattempted
                    .extend(unattempted(&pending.terms, reason));
            } else {
                glossary.pending_question = None;
                convert_prose_intent(state, channel, glossary, pending).await;
                if (host.persist)(glossary, None).is_err() {
                    // The prose intent is still on disk, so a later run
                    // converts it again rather than losing the terms.
                    tracing::error!(channel = %channel.id, "converted glossary intent wasn't filed");
                }
            }
        } else {
            let deferred: Vec<String> = pending.terms.iter().skip(budget).cloned().collect();
            receipt
                .unattempted
                .extend(unattempted(&deferred, UnattemptedReason::TermCap));
            let mut unresolved = deferred;
            let charged = pending.terms.len().min(budget);
            budget -= charged;
            receipt.term_budget_used += charged;
            for term in pending.terms.iter().take(charged) {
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
                        attempt_mut(glossary, term).verdict =
                            Some(crate::definition_requests::AnswerVerdict::Defined);
                    }
                    Ok(Some(_)) => {
                        receipt.learned.push(term.clone());
                        attempt_mut(glossary, term).verdict =
                            Some(crate::definition_requests::AnswerVerdict::Defined);
                        if !glossary.learned_terms.contains(term) {
                            glossary.learned_terms.push(term.clone());
                        }
                    }
                    Ok(None) if reviewed => receipt.settled.push(term.clone()),
                    Ok(None) => unresolved.push(term.clone()),
                    Err(why) => {
                        unresolved.push(term.clone());
                        note_failure(
                            state,
                            glossary,
                            format!("extracting {term:?} from the agent reply failed: {why}"),
                        );
                    }
                }
            }
            glossary.pending_question = if unresolved.is_empty()
                || now_ms.saturating_sub(pending.asked_ms) >= PENDING_QUESTION_MS
            {
                None
            } else {
                Some(PendingQuestion {
                    terms: unresolved,
                    ..pending
                })
            };
        }
    }

    // Envelope batches, oldest first. An unposted one posts and waits;
    // a posted one's terms charge the cap that's left.
    let mut index = 0;
    while index < glossary.pending_requests.len() {
        if glossary.pending_requests[index].terms.is_empty() {
            glossary.pending_requests.remove(index);
            continue;
        }
        if !glossary.pending_requests[index].posted() {
            let terms: Vec<String> = glossary.pending_requests[index]
                .terms
                .iter()
                .map(|term| term.term.clone())
                .collect();
            if let Some(reason) = asking_refusal(state, channel, host) {
                receipt.unattempted.extend(unattempted(&terms, reason));
                index += 1;
                continue;
            }
            let driven = drive_request(state, channel, glossary, index, now_ms, None, host).await;
            receipt.requests_posted += driven.posted;
            receipt.question_posted |= driven.posted > 0;
            receipt.unattempted.extend(unattempted(
                &driven.too_large,
                UnattemptedReason::EnvelopeTooLarge,
            ));
            let waiting: Vec<String> = glossary.pending_requests[index]
                .terms
                .iter()
                .map(|term| term.term.clone())
                .collect();
            receipt.unattempted.extend(unattempted(
                &waiting,
                driven.refusal.unwrap_or(UnattemptedReason::AwaitingReply),
            ));
            if glossary.pending_requests[index].terms.is_empty() {
                glossary.pending_requests.remove(index);
                continue;
            }
            index += 1;
            continue;
        }
        let request = glossary.pending_requests[index].clone();
        let mut remaining = Vec::new();
        for term in &request.terms {
            if budget == 0 {
                receipt.unattempted.push(UnattemptedTerm {
                    term: term.term.clone(),
                    reason: UnattemptedReason::TermCap,
                });
                remaining.push(term.clone());
                continue;
            }
            budget -= 1;
            receipt.term_budget_used += 1;
            let reviewed = held
                .reviewed
                .iter()
                .any(|entry| normalize(&entry.term) == normalize(&term.term));
            if !reviewed && settled_by_holdings(&held, &term.term) {
                receipt.settled.push(term.term.clone());
                continue;
            }
            receipt.extractions += 1;
            let mut spend = Spend::default();
            let answer = crate::definition_requests::extract_answer(
                state,
                channel,
                &request,
                term,
                crate::glossary_resolver::Budget::reply(),
                &mut spend,
            )
            .await;
            receipt.spend.add(spend);
            match answer {
                Ok(Some(answer)) => {
                    receipt.verdicts.push(VerdictRecord {
                        term: term.term.clone(),
                        verdict: answer.verdict,
                    });
                    attempt_mut(glossary, &term.term).verdict = Some(answer.verdict);
                    if answer.definition.is_some() {
                        receipt.learned.push(term.term.clone());
                        if !glossary.learned_terms.contains(&term.term) {
                            glossary.learned_terms.push(term.term.clone());
                        }
                    } else if answer.verdict == crate::definition_requests::AnswerVerdict::Defined {
                        // A reviewed entry landed first, so the answer
                        // stands as a proposal and the term is settled.
                        receipt.settled.push(term.term.clone());
                    }
                }
                Ok(None) if reviewed => receipt.settled.push(term.term.clone()),
                Ok(None) => {
                    let posted_ms = request
                        .post_for(&term.correlation_id)
                        .and_then(|post| post.posted_ms)
                        .unwrap_or(request.asked_ms);
                    // Read first, retire afterwards: a late answer
                    // counts whenever this run happened, and only a
                    // term this run actually looked for can retire.
                    if now_ms.saturating_sub(posted_ms)
                        < crate::definition_requests::PENDING_REQUEST_MS
                    {
                        remaining.push(term.clone());
                    }
                }
                Err(why) => {
                    remaining.push(term.clone());
                    note_failure(
                        state,
                        glossary,
                        format!(
                            "extracting {:?} from the definition thread failed: {why}",
                            term.term
                        ),
                    );
                }
            }
        }
        if remaining.is_empty() {
            glossary.pending_requests.remove(index);
        } else {
            glossary.pending_requests[index].terms = remaining;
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
    /// Distinct terms the summary reported, in its order.
    pub unknown_terms: &'a [String],
    /// Reported terms the parser cut before this list.
    pub unknown_terms_cut_by_parser: usize,
    /// Terms pending replies already charged against the run's cap.
    pub term_budget_used: usize,
    /// The period the summary covered, `[from_ms, until_ms)`, as a
    /// definition request reports it.
    pub period: (i64, i64),
}

/// One term cheap evidence didn't ground, with what the resolver held
/// for it. The request loop needs all of it: a bare name would ask the
/// agent to start from nothing, which is the work Discuss already did.
struct Unresolved {
    term: String,
    reason: crate::definition_requests::DanglingReason,
    evidence: Vec<crate::glossary_resolver::EvidenceRef>,
    dependencies: Vec<crate::definition_requests::DependencyTried>,
}

fn unresolved_of(
    term: String,
    reason: crate::definition_requests::DanglingReason,
    answer: &crate::glossary_resolver::SeedOutcome,
    nodes: &BTreeMap<TermKey, crate::glossary_resolver::Node>,
    edges: &BTreeSet<crate::glossary_resolver::Edge>,
) -> Unresolved {
    // Edges only where the node is this term. A prefix hit's node
    // belongs to the shorter name, and its dependencies aren't the
    // reported term's.
    let dependencies = if answer.key == normalize(&term) {
        edges
            .iter()
            .filter(|edge| edge.from == answer.key)
            .filter_map(|edge| nodes.get(&edge.to))
            .take(crate::definition_requests::MAX_DEPENDENCIES)
            .map(|node| crate::definition_requests::DependencyTried {
                term: node.term.clone(),
                normalized: node.key.clone(),
                outcome: crate::definition_requests::DependencyOutcome::of(node.status),
            })
            .collect()
    } else {
        Vec::new()
    };
    Unresolved {
        term,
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
fn record_observed_uses(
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
    if let Err(error) = crate::glossary_history::record_uses(&dir, &uses) {
        tracing::warn!(error = %error, "glossary use append failed");
    }
}

/// Learn from the terms one summary reported unknown, then put what
/// couldn't be defined to the coding agent where asking is enabled.
///
/// Daily's sequencing, unchanged: the cap counts pending and new terms
/// together, candidates keep the summary's order, one resolution covers
/// the batch, and lookup records file after it in seed order. A standing
/// batch no longer blocks today's, though (`#3455`): each day asks what
/// that day couldn't ground, in the current week's thread, while
/// earlier batches wait in theirs. No summary term is checked and nothing is
/// rewritten, because the repair pass is `#3464` and this receipt is what
/// it will repair from.
pub async fn learn_after_summary(
    state: &AppState,
    channel: &ChannelInfo,
    request: LearningRequest<'_>,
    glossary: &mut ChannelGlossary,
    host: &mut Host<'_>,
) -> LearningReceipt {
    let cap = state
        .config
        .summaries
        .daily_glossary_terms
        .saturating_sub(request.term_budget_used);
    let held = crate::glossary_resolver::snapshot(state, channel.id.as_str()).await;
    record_observed_uses(
        state,
        channel,
        request.messages,
        &held,
        request.unknown_terms,
    );
    let mut receipt = LearningReceipt {
        unknowns_reported: request.unknowns_reported,
        unknown_terms_cut_by_parser: request.unknown_terms_cut_by_parser,
        ..LearningReceipt::default()
    };
    let mut seen = std::collections::HashSet::new();
    let mut outcomes: Vec<(String, TermOutcome)> = Vec::new();
    let mut candidates = Vec::new();
    for term in request.unknown_terms {
        if !seen.insert(normalize(term)) {
            continue;
        }
        // Cheap grounding, the resolver's boundary: reviewed, or a
        // learned row whose source still links. A moved row becomes a
        // candidate again rather than counting as known.
        let defined = held
            .reviewed
            .iter()
            .any(|h| normalize(&h.term) == normalize(term))
            || held
                .learned
                .iter()
                .any(|row| row.source_still_links && row.row.norm == normalize(term));
        if defined {
            outcomes.push((term.clone(), TermOutcome::AlreadyDefined));
        } else if term.trim().is_empty()
            || term.chars().count() > crate::glossary_dynamic::MAX_SELECTION_CHARS
            || term.split_whitespace().count() > crate::glossary_dynamic::MAX_TERM_WORDS
        {
            outcomes.push((term.clone(), TermOutcome::Ineligible));
        } else if candidates.len() >= cap {
            outcomes.push((term.clone(), TermOutcome::Capped));
            receipt.unattempted.push(UnattemptedTerm {
                term: term.clone(),
                reason: UnattemptedReason::TermCap,
            });
        } else {
            candidates.push(term.clone());
        }
    }
    receipt.term_budget_used = candidates.len();
    let mut unresolved = Vec::new();
    // One resolution for the batch. Calibration still decides how many
    // terms it sends and in what order; only the model calls form a shared
    // pool, and retrieval searches and time stay caps on each term, so
    // a pathological first term can't spend what the later ones were
    // given and leave them reading as misses. Batching does move the
    // lookup logs, though: they write after the whole batch in seed
    // order rather than between terms, which can carry a record across
    // a UTC day file and loses the batch's records to a crash
    // mid-cycle, where the learned rows themselves already landed.
    let seeds: Vec<crate::glossary_resolver::Seed> = candidates
        .iter()
        .map(|term| crate::glossary_resolver::Seed {
            selected: term.clone(),
            context: request
                .messages
                .iter()
                .find(|message| {
                    message
                        .content
                        .to_lowercase()
                        .contains(&term.to_lowercase())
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
                    "deeper search for {term:?} failed: {}",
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
            if normalize(&answer.term) == normalize(&term) {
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
        } else if answer.state == SeedState::Found && normalize(&answer.term) == normalize(&term) {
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
                term,
                crate::definition_requests::DanglingReason::NoDefinition,
                &answer,
                &nodes,
                &edges,
            ));
        } else if answer.state == SeedState::Unattempted {
            // Daily gives the batch one model call per term, so this
            // can't arise today. It still mustn't fold into a miss if
            // that changes: Daily caps a term nobody looked up rather
            // than asking the coding agent about it as unknown.
            receipt.unattempted.push(UnattemptedTerm {
                term: term.clone(),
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
            unresolved.push(unresolved_of(term, reason, &answer, &nodes, &edges));
        }
    }
    receipt.outcomes = outcomes
        .into_iter()
        .map(|(term, outcome)| TermOutcomeRecord { term, outcome })
        .collect();
    if unresolved.is_empty() {
        return receipt;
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
        let terms: Vec<String> = unresolved.iter().map(|held| held.term.clone()).collect();
        receipt.unasked = unattempted(&terms, reason);
        return receipt;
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
    receipt
}

/// What a message said around `term`, capped so the term itself
/// survives the cut wherever in the message it stood.
fn excerpt_around(content: &str, term: &str) -> String {
    let lower = content.to_lowercase();
    let at = lower.find(&term.to_lowercase()).unwrap_or(0);
    let mut start = at.saturating_sub(200);
    while start > 0 && !content.is_char_boundary(start) {
        start -= 1;
    }
    crate::definition_requests::clip_bytes(
        &content[start..],
        crate::definition_requests::MAX_EXCERPT_BYTES,
    )
}

fn mentions(content: &str, term: &str) -> bool {
    crate::glossary_query::bounded_contains(
        &crate::glossary_query::match_fold(content),
        &crate::glossary_query::match_fold(term),
    )
}

/// File one day's batch and post it into the week's thread.
///
/// Intent before the external side effect, with learning's receipt so
/// far in the same save, as the prose question already had it. The
/// terms this run won't ask are named with their reasons rather than
/// dropped: a term already standing in an earlier thread, one the
/// agent called not a term, one asked too recently, and one that has
/// had its asks are four different facts, and only the last means the
/// loop has given up on it.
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
    // A batch that couldn't post blocks today's. Pending retries it
    // first every run, so this only stands where the provider or the
    // store is still refusing, and piling a week's batches behind
    // that refusal would spend the bridge's daily cap on backlog the
    // day it clears.
    if glossary.pending_requests.iter().any(|held| !held.posted()) {
        let terms: Vec<String> = unresolved.iter().map(|held| held.term.clone()).collect();
        receipt
            .unasked
            .extend(unattempted(&terms, UnattemptedReason::StandingRequest));
        return;
    }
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
            ) && now_ms.saturating_sub(seen.last_asked_ms)
                < crate::definition_requests::REASK_AFTER_MS
        }) {
            Some(UnattemptedReason::ReaskTooSoon)
        } else {
            None
        };
        match reason {
            Some(reason) => receipt.unasked.push(UnattemptedTerm {
                term: held.term,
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
        // The period's own messages first, because they're where the
        // term was met, then the evidence the resolver actually showed
        // a model. The retrieval list alone would point at link-target
        // hits and sources past the evidence cut, so a source only
        // travels where its excerpt stands and names the term.
        let period: Vec<&Message> = request
            .messages
            .iter()
            .filter(|message| mentions(&message.content, &held.term))
            .collect();
        let mut sources: Vec<crate::definition_requests::DefinitionSource> = Vec::new();
        for message in &period {
            if sources.len() >= crate::definition_requests::MAX_SOURCES {
                break;
            }
            if let Some(source) = crate::definition_requests::source_of(
                state,
                message,
                &excerpt_around(&message.content, &held.term),
            ) {
                if !sources
                    .iter()
                    .any(|seen| seen.message_id == source.message_id)
                {
                    sources.push(source);
                }
            }
        }
        for evidence in &held.evidence {
            if sources.len() >= crate::definition_requests::MAX_SOURCES {
                break;
            }
            let Some(message) = &evidence.message else {
                continue;
            };
            if evidence.excerpt.is_empty() || !mentions(&evidence.excerpt, &held.term) {
                continue;
            }
            if let Some(source) =
                crate::definition_requests::source_of(state, message, &evidence.excerpt)
            {
                if !sources
                    .iter()
                    .any(|seen| seen.message_id == source.message_id)
                {
                    sources.push(source);
                }
            }
        }
        let threads: BTreeSet<String> = period
            .iter()
            .filter_map(|message| crate::definition_requests::thread_of(kind, message))
            .collect();
        let record = attempt_mut(glossary, &held.term);
        record.attempts += 1;
        record.last_asked_ms = now_ms;
        record.term.clone_from(&held.term);
        record.verdict = None;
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
        receipt
            .unasked
            .extend(unattempted(&terms, UnattemptedReason::IntentNotFiled));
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
    receipt.question_posted = glossary.pending_requests[index].posted();
    if !driven.too_large.is_empty() {
        receipt
            .question_terms
            .retain(|term| !driven.too_large.contains(term));
        // A term that can't fit any envelope shouldn't spend an ask on
        // it either, though nothing later will make it smaller.
        for term in &driven.too_large {
            let record = attempt_mut(glossary, term);
            record.attempts = record.attempts.saturating_sub(1);
        }
        receipt.unasked.extend(unattempted(
            &driven.too_large,
            UnattemptedReason::EnvelopeTooLarge,
        ));
    }
    if let Some(reason) = driven.refusal {
        let terms = receipt.question_terms.clone();
        receipt.unasked.extend(unattempted(&terms, reason));
    }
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
        // The state file stays version 1 and the nested receipts carry no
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
        for field in ["requests_posted", "verdicts"] {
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
}
