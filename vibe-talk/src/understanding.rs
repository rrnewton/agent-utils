//! What Discuss understood, recorded once per daily run.
//! `#3447 daily-understanding-metric`.
//!
//! This module owns the metric: record, denominators, views, rates,
//! roll-ups, and aggregate. Candidates, term matching and the dependency
//! closure come from [`crate::glossary_resolver`] (`#3452`), so the metric
//! can't mean something weaker by "understood" than a reader's press does.
//! A report generator that recomputed a rate would become a second
//! definition, so reports format aggregates from here.
//!
//! Honesty is in the shape. A missing unknown-terms heading is no data, never
//! zero; a capped list says so; grounded requires a reported answer that
//! didn't flag the term and a sourced definition closing over registered
//! dependencies. That still doesn't prove unregistered pidgin was understood,
//! so extractor and unmeasured views travel through aggregates, and reports
//! split extractor versions instead of pooling them. The Discuss panel draws
//! no glossary links today, so one-click coverage is unmeasured rather than
//! renamed into existence. Terms with a sourced definition on file are named
//! exactly that.
//!
//! Records are private state in their own `0700` subdirectory and `0600`
//! file. Text reporting keys channels locally; JSON for report generators
//! carries only aggregates, with no channel, term, or message text.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::catchup::ShownEntry;
use crate::glossary_dynamic::normalize;
use crate::glossary_resolver::{occurrences, Status};

pub use crate::glossary_resolver::{Definition, Origin};

/// Shape version.
pub const RECORD_VERSION: u32 = 5;
/// The series a record belongs to: candidate extractor plus the
/// grounding rules its snapshot was taken under.
///
/// `v3` (`#3452`) counts a learned entry as sourced only while its
/// source still links, where `v2` trusted the row for naming one.
/// Grounded rates across that change aren't comparable, so the series
/// split rather than pool. The record shape didn't change, so
/// [`RECORD_VERSION`] didn't move. Three qualifications travel with
/// the split, because "the extractor moved unchanged" only holds
/// under conditions worth naming:
///
/// - Candidates are unchanged for the same snapshot — same matching,
///   same wrong-case keys, same timing, and a row whose source moved
///   stays in the snapshot unsourced so the set doesn't shrink. A
///   deployment that rotated before this change now recovers its
///   backup rows into the snapshot (`#3465`), so its candidates grow
///   on the first `v3` run. That's the rotation fix working, and the
///   split covers the comparability.
/// - Dangling reasons move in one direction. The old closure recursed
///   only through definitions and scanned unknowns afterward, and
///   only where nothing else had decided the node; the shared one
///   makes unknowns real edges and recurses through a reported name
///   whose exact case didn't match. Some nodes that read
///   `missing_dependency` therefore read `cycle` now — every changed
///   node in the review's 20,000-graph probe moved that way, with no
///   grounded verdict among them — and a cycle reached through
///   lowercase `row` pointing at case-sensitive `Row` is arguably
///   worse information than the missing dependency it replaced.
/// - One grounded verdict does change, and the new answer is right.
///   An unknown reported as `frob  cache` with two spaces keys to
///   `frob cache`; the old text scan looked for the uncollapsed
///   spelling in the parent, found nothing, and grounded the parent
///   on a term the model had just reported unknown. Flagging by key
///   closes that.
///
/// `v4` (`#3467`) measures a window infrastructure never entered. The
/// catchup gate drops system traffic before its cap and the walk keeps
/// stepping back until the clean window fills, so shown bodies,
/// candidates and the period denominators describe ordinary work alone
/// — not the old denominators minus what the app said to itself, since
/// a capped window admits older ordinary work in infrastructure's
/// place. A rate pooled across that line would still credit the summary
/// with understanding its own envelopes. The record shape moved with it ([`RECORD_VERSION`] 3): denominators carry
/// `system_hidden`, absent as zero from a record an older server wrote,
/// which is honest there because no older fetch excluded anything.
///
/// `v5` (`#3455`) closes over the dependencies a coding agent's answer
/// named, beside the registered terms a definition's words mention. A
/// gloss that leans on a name nobody has defined therefore reads
/// `missing_dependency` where `v4` called it grounded, because the old
/// scan could only see pidgin somebody had already registered.
///
/// `v6` (`#3464 daily-repair-pass`) checks the draft against its own
/// terms and may file one repaired summary in its place. Candidates,
/// grounded rates and the unknown list still describe the draft and
/// the snapshot it was written from, since a repair mustn't flatter
/// what the model understood before learning helped it. Summary words,
/// summary terms and citations describe the text that stands, though,
/// and `summary_pass` on the record says which pass that was; pooling
/// those with `v5` would read a repair as the model getting better on
/// its own. The warm-up also ranks the bodies the kept chunks showed
/// rather than a second rendering of the whole period, so a term in a
/// discarded chunk no longer spends room a shown term needed, and
/// the merge gets that warm-up too because it writes the final draft.
/// A repaired term is one the server's sentence check found glossed or
/// dropped, while a definition the reader still meets bare counts
/// unglossed. The record shape moved with it ([`RECORD_VERSION`] 4):
/// `summary_pass`
/// and the repair counts, both absent from an older record, which
/// reads as a draft nobody checked because that's what it was.
///
/// `v7` (`#3463 glossary-reference-classes`) counts the reference
/// shapes the shown bodies held, beside the candidates rather than inside them. Candidates,
/// grounded rates and the denominator don't move — a label shape
/// isn't a term anybody defined, and folding one in would change
/// what "understood" means to flatter or punish a day for its caps
/// words. The series still splits, because a `v6` record's absent
/// reference counts are no data and pooling them as zeros would
/// invent a quiet week. Resolver evidence also scopes its defining
/// sources to the channel in this version, so a term another
/// channel defined now reads as a miss the coding agent gets asked
/// about, which moves learning outcomes on its own. The record shape
/// moved with it ([`RECORD_VERSION`] 5): `reference_extractor` and
/// the counts, both absent from an older record.
pub const EXTRACTOR: &str = "shown-glossary-terms-plus-reported-unknowns/v7";
/// The longest standing summary whose terms the record scans: the
/// repair's draft bound, its definition packet and its slack, with a
/// little room for the headings around them (`#3464
/// daily-repair-pass`).
const MAX_MEASURED_SUMMARY_CHARS: usize = 9_000;
/// State subdirectory.
pub const RECORD_SUBDIR: &str = "understanding";
/// Record file.
pub const RECORD_FILE: &str = "records.jsonl";

/// Exact glossary-cycle outcome for one reported unknown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TermOutcome {
    /// Already defined in channel.
    AlreadyDefined,
    /// Too long or too many words.
    Ineligible,
    /// Eligible, budget ran out.
    Capped,
    /// Search saved a definition after summary.
    DefinedAfterSummary,
    /// Search found an existing exact term but didn't save this spelling.
    FoundExisting,
    /// Found exact term but didn't save it.
    FoundUnsaved,
    /// Found only a prefix term.
    FoundPrefix,
    /// Search couldn't define it.
    NotFound,
    /// Infrastructure or provider error.
    LookupError,
}

/// Cache facts, not a proof boolean invented from truncation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coverage {
    /// Scope proof came from: flat where held, else main.
    pub scope: String,
    /// Coverage intervals cover whole period.
    pub main_covers_period: bool,
    /// Newest Main row provider time, if head exists.
    pub main_head_ms: Option<i64>,
    /// Local time read of newest Main end started.
    pub main_head_listed_ms: Option<i64>,
    /// Late-visibility band settled.
    pub main_head_settled: bool,
}

/// What checking the draft against its own terms found (`#3464
/// daily-repair-pass`), counted rather than named where an aggregate
/// carries it.
///
/// The statuses partition `checked`, and the parser-cut count stands
/// beside them because those terms never reached the check.
/// Unattempted covers every budget that kept work from running — the
/// learning cap, the repair packet, a draft too large to send back —
/// because none of those says the term has no definition, and folding
/// one into dangling would make a busy day read as a less understood
/// one. Unglossed is its own count for the mirror reason: a definition
/// stands and the reader still met the term bare.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairCounts {
    /// Registered terms and reported unknowns the draft used.
    pub checked: usize,
    /// Grounded, and the draft's first use already carried the
    /// definition's substance.
    pub grounded: usize,
    /// A definition stands, but the standing summary doesn't show
    /// what it means.
    #[serde(default)]
    pub unglossed: usize,
    /// Glossed by the one accepted repair, which the server checked
    /// sentence by sentence rather than trusting a changed answer.
    pub repaired: usize,
    /// No grounded definition stands.
    pub dangling: usize,
    /// A budget kept the lookup or the repair from running.
    pub unattempted: usize,
    /// Too long or too many words to look up.
    pub ineligible: usize,
    /// Reported unknowns the parser cut before the check saw them.
    #[serde(default)]
    pub unknown_terms_cut_by_parser: usize,
    /// Logical repair calls spent: zero or one a record. Failover
    /// attempts inside one aren't counted, because the trait doesn't
    /// report them.
    #[serde(default, alias = "model_calls")]
    pub logical_model_calls: usize,
}

/// One learning outcome as Daily hands it to the metric, checked
/// identity and exact spelling together (`#3464 daily-repair-pass`).
/// The key judges first; the spelling only answers where the draft
/// and the shown bodies spelled a case-sensitive term differently,
/// and it matches exactly, so `Row` and `row` still can't fold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TermOutcomeFact {
    /// Checked identity, wrong-case suffix included.
    pub key: String,
    /// The term exactly as learning was asked about it.
    pub term: String,
    /// What learning made of it.
    pub outcome: TermOutcome,
}

/// Facts one run holds.
#[derive(Clone, Debug, Default)]
pub struct RunFacts {
    /// One channel.
    pub channel: String,
    /// Period.
    pub period: (i64, i64),
    /// summarised or empty.
    pub outcome: String,
    /// Model.
    pub model: String,
    /// Prompt fingerprint.
    pub prompt_fingerprint: u64,
    /// Warm-up fingerprint.
    pub warmup_fingerprint: u64,
    /// Terms the warm-up carried, dependencies included, as calibration
    /// selected them. Reparsing the warm-up text would also claim
    /// glossary-shaped prose lines nobody selected (`#3461`).
    pub warmup_terms: Vec<String>,
    /// Cache coverage facts.
    pub coverage: Coverage,
    /// Any fetch/chunk bound cut messages.
    pub truncated: bool,
    /// Days server downtime lost before this period, in ms.
    pub gap_ms: i64,
    /// Model chunks kept.
    pub chunks: usize,
    /// summary or merge; empty has none.
    pub unknowns_source: String,
    /// Heading reported unknowns.
    pub unknowns_reported: bool,
    /// Distinct listed before cap.
    pub unknowns_listed: usize,
    /// Parser cap cut list.
    pub unknowns_capped: bool,
    /// Period rows cache fetch held, after placeholders, system traffic
    /// and the fetch bound.
    pub period_messages_held: usize,
    /// Noise/placeholders builder hid from period rows.
    pub noise_hidden: usize,
    /// System messages inside the period, excluded before the message
    /// limit (`#3467`).
    pub system_hidden: usize,
    /// Plain words in period rows held, comparable with shown words.
    pub period_words_held: usize,
    /// Bodies exactly shown.
    pub shown: Vec<ShownEntry>,
    /// Which pass `summary` came from: `draft`, `repaired`, or empty
    /// where no summary stood (`#3464 daily-repair-pass`).
    pub summary_pass: String,
    /// The summary prose that stands, repaired where one was accepted.
    /// Candidates and the unknown list beside it still describe the draft.
    pub summary: String,
    /// Cited messages.
    pub cited_messages: usize,
    /// Reported unknowns kept.
    pub unknown_terms: Vec<String>,
    /// Channel definitions before model answered.
    pub definitions: Vec<Definition>,
    /// Exact outcome per term learning judged, by checked key.
    pub term_outcomes: Vec<TermOutcomeFact>,
    /// Configured glossary cap.
    pub glossary_cap: usize,
    /// Learning budget for the run. Pending replies spend a budget of
    /// their own, so this is the whole cap rather than a remainder.
    pub glossary_budget_remaining: usize,
    /// Terms pending replies taught before model.
    pub learned_from_pending: Vec<String>,
    /// Terms learned after summary.
    pub newly_learned: Vec<String>,
    /// Definitions the server held after learning, for the standing
    /// summary's terms alone (`#3464 daily-repair-pass`). Empty reads as the pre-draft
    /// snapshot, which is what a caller that never checked a draft has.
    pub summary_definitions: Vec<Definition>,
    /// What the draft's own check found, counted.
    pub repair: RepairCounts,
}

/// Denominators with exact meanings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Denominators {
    /// Period rows fetch held after placeholders, system traffic and
    /// bounds.
    pub period_messages_held: usize,
    /// Noise hidden by builder.
    pub noise_hidden: usize,
    /// System messages inside the period, excluded before the message
    /// limit (`#3467`). Beside the denominators rather than inside one,
    /// so an empty day still names what it left out.
    #[serde(default)]
    pub system_hidden: usize,
    /// Bodies shown.
    pub shown_messages: usize,
    /// Shown, not configured owner, not settled.
    pub shown_unread: usize,
    /// Shown settled: read set (including automatic own/bridge handling) or bridge warning.
    pub shown_settled: usize,
    /// Shown configured-owner messages; who-is-who-only identities aren't claimed here.
    pub shown_configured_owner: usize,
    /// Bodies cut.
    pub shown_bodies_cut: usize,
    /// Plain period words held.
    pub period_words_held: usize,
    /// Plain body words actually shown.
    pub shown_words: usize,
    /// Distinct candidates in shown bodies or reported unknowns.
    pub candidates: usize,
    /// Candidate occurrences in shown bodies.
    pub candidate_occurrences: usize,
    /// Summary words.
    pub summary_words: usize,
    /// Internal terms summary used.
    pub summary_terms: usize,
    /// Defined candidates seen in shown bodies.
    pub defined_candidates_seen: usize,
}

/// Recurring split.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recurring {
    /// Defined terms reported unknown.
    pub terms: usize,
    /// Their shown occurrences.
    pub occurrences: usize,
    /// Warm-up omitted definition.
    pub not_in_warmup: usize,
    /// Warm-up carried it, still unknown.
    pub in_warmup_still_unknown: usize,
    /// Not measured yet.
    pub redefined_or_ambiguous: Option<usize>,
}

/// Views. Every candidate is in exactly one status count.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Views {
    /// Kept unknown terms; meaningful only if reported.
    pub unknown_terms: usize,
    /// Reported answer didn't flag term and sourced definition closes.
    pub grounded: usize,
    /// Reviewed grounded.
    pub grounded_reviewed: usize,
    /// Learned grounded.
    pub grounded_learned: usize,
    /// Defined but model reported unknown.
    pub reported_unknown_defined: usize,
    /// Dangling by reason.
    pub dangling: BTreeMap<String, usize>,
    /// Eligible but budget ran out.
    pub capped: usize,
    /// Too long / many words.
    pub ineligible: usize,
    /// No unknown heading, so understanding unmeasured.
    pub unmeasured_candidates: usize,
    /// Configured cap (largest in aggregate).
    pub glossary_cap: usize,
    /// Budget remaining (sum is not meaningful; aggregate keeps minimum? see Aggregate note).
    pub glossary_budget_remaining: usize,
    /// Learned after summary.
    pub newly_learned: usize,
    /// Learned from pending replies before model.
    pub learned_from_pending: usize,
    /// Recurring.
    pub recurring: Recurring,
    /// Summary terms with sourced definition on file. Panel draws no link.
    pub summary_terms_with_sourced_definition: usize,
    /// Cited messages.
    pub cited_messages: usize,
}

impl Views {
    /// Dangling total.
    #[must_use]
    pub fn dangling_total(&self) -> usize {
        self.dangling.values().sum()
    }
}

/// Rates; None for zero denominator or unreported unknowns.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rates {
    /// Unknown per 100 shown messages, reported days only.
    pub unknown_per_100_shown_messages: Option<f64>,
    /// Unknown per 10k shown words, reported days only.
    pub unknown_per_10000_shown_words: Option<f64>,
    /// Grounded/candidates, reported days only.
    pub grounded_of_candidates: Option<f64>,
    /// Dangling/candidates.
    pub dangling_of_candidates: Option<f64>,
    /// Recurring/defined seen.
    pub recurring_of_defined_seen: Option<f64>,
    /// Sourced summary terms/summary terms.
    pub sourced_of_summary_terms: Option<f64>,
}

/// Candidate drill-down.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateRecord {
    /// Term.
    pub term: String,
    /// Shown occurrences.
    pub occurrences: usize,
    /// Reported unknown.
    pub unknown: bool,
    /// Definition origin.
    pub origin: Option<Origin>,
    /// Exact status.
    pub status: String,
    /// Dangling reason.
    pub reason: Option<String>,
    /// Glossary outcome where reported.
    pub glossary_outcome: Option<TermOutcome>,
}

/// One record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UnderstandingRecord {
    /// Version.
    pub v: u32,
    /// Extractor.
    pub extractor: String,
    /// Channel.
    pub channel: String,
    /// Period.
    pub period: (i64, i64),
    /// Outcome.
    pub outcome: String,
    /// Model.
    pub model: String,
    /// Prompt fingerprint.
    pub prompt_fingerprint: u64,
    /// Warm-up fingerprint.
    pub warmup_fingerprint: u64,
    /// Coverage facts.
    pub coverage: Coverage,
    /// Truncated.
    pub truncated: bool,
    /// Lost gap.
    pub gap_ms: i64,
    /// Chunks.
    pub chunks: usize,
    /// Unknown source.
    pub unknowns_source: String,
    /// Heading reported.
    pub unknowns_reported: bool,
    /// Listed before cap.
    pub unknowns_listed: usize,
    /// Capped.
    pub unknowns_capped: bool,
    /// Which pass the summary numbers describe (`#3464 daily-repair-pass`): `draft` or
    /// `repaired` where a summary stood, `none` where none did, and
    /// empty from a record an older build wrote. Candidates, grounded
    /// rates and the unknown count describe the draft either way; the
    /// sourced-summary-terms rate follows the text that stands.
    #[serde(default)]
    pub summary_pass: String,
    /// The draft's own check, counted. Zero throughout where no
    /// summary stood or an older build wrote the record.
    #[serde(default)]
    pub repair: RepairCounts,
    /// The reference extractor that counted the shown bodies
    /// (`#3463`), empty from a record an older build wrote. Empty
    /// means the counts beside it are no data, never a measured zero.
    #[serde(default)]
    pub reference_extractor: String,
    /// Reference shapes in the shown bodies, counted. Labels nobody
    /// registered or reported, addresses carried whole, bare issue
    /// and short references, and closed-list deictic phrases; see
    /// [`crate::glossary_references`] for what each shape doesn't claim.
    #[serde(default)]
    pub references: crate::glossary_references::ReferenceCounts,
    /// Denominators.
    pub denominators: Denominators,
    /// Views.
    pub views: Views,
    /// Rates.
    pub rates: Rates,
    /// Unmeasured views.
    pub not_measured: Vec<String>,
    /// Private candidates.
    pub candidates: Vec<CandidateRecord>,
}

/// Prompt fingerprint.
#[must_use]
pub fn fingerprint(text: &str) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

fn rate(numerator: usize, denominator: usize, scale: f64) -> Option<f64> {
    if denominator == 0 {
        None
    } else {
        #[allow(clippy::cast_precision_loss)]
        Some(numerator as f64 * scale / denominator as f64)
    }
}

fn rates(d: &Denominators, v: &Views, reported: bool) -> Rates {
    rates_capped(d, v, reported, false)
}
fn rates_capped(d: &Denominators, v: &Views, reported: bool, capped: bool) -> Rates {
    let reported = reported && !capped;
    Rates {
        unknown_per_100_shown_messages: reported
            .then(|| rate(v.unknown_terms, d.shown_messages, 100.0))
            .flatten(),
        unknown_per_10000_shown_words: reported
            .then(|| rate(v.unknown_terms, d.shown_words, 10_000.0))
            .flatten(),
        grounded_of_candidates: reported
            .then(|| rate(v.grounded, d.candidates, 1.0))
            .flatten(),
        dangling_of_candidates: reported
            .then(|| rate(v.dangling_total(), d.candidates, 1.0))
            .flatten(),
        recurring_of_defined_seen: reported
            .then(|| rate(v.recurring.terms, d.defined_candidates_seen, 1.0))
            .flatten(),
        sourced_of_summary_terms: reported
            .then(|| {
                rate(
                    v.summary_terms_with_sourced_definition,
                    d.summary_terms,
                    1.0,
                )
            })
            .flatten(),
    }
}

/// Count one run. Definitions were held before model answered.
#[must_use]
pub fn record(facts: &RunFacts) -> UnderstandingRecord {
    // The resolver's pure extractor and closure (`#3452`). A missing
    // heading is `None`, never an empty list, and flagged terms can't
    // ground dependencies, defined or not.
    let extracted = crate::glossary_resolver::candidates(
        &facts.shown,
        &facts.definitions,
        facts
            .unknowns_reported
            .then_some(facts.unknown_terms.as_slice()),
    );
    let definitions = &extracted.definitions;
    let unknowns = &extracted.unknowns;
    let keys: Vec<String> = extracted
        .candidates
        .iter()
        .map(|candidate| candidate.key.clone())
        .collect();
    let closed = crate::glossary_resolver::closure(definitions, unknowns, &keys);
    let outcomes: BTreeMap<String, TermOutcome> = facts
        .term_outcomes
        .iter()
        .filter(|held| !held.key.is_empty())
        .map(|held| (held.key.clone(), held.outcome.clone()))
        .collect();
    let in_warmup: BTreeSet<String> = facts
        .warmup_terms
        .iter()
        .map(|term| normalize(term))
        .collect();
    let mut views = Views {
        unknown_terms: unknowns.len(),
        glossary_cap: facts.glossary_cap,
        glossary_budget_remaining: facts.glossary_budget_remaining,
        newly_learned: facts.newly_learned.len(),
        learned_from_pending: facts.learned_from_pending.len(),
        cited_messages: facts.cited_messages,
        ..Views::default()
    };
    let mut candidates = Vec::new();
    let mut defined_seen = 0;
    for candidate in &extracted.candidates {
        let norm = &candidate.key;
        let definition = definitions.get(norm);
        let term = candidate.term.clone();
        let seen = candidate.occurrences;
        let unknown = candidate.unknown;
        let outcome = unknowns.get(norm).and_then(|reported| {
            outcomes.get(norm).cloned().or_else(|| {
                facts
                    .term_outcomes
                    .iter()
                    .find(|held| &held.term == reported)
                    .map(|held| held.outcome.clone())
            })
        });
        if definition.is_some() && seen > 0 {
            defined_seen += 1;
        }
        if unknown && definition.is_some() && seen > 0 {
            views.recurring.terms += 1;
            views.recurring.occurrences += seen;
            if in_warmup.contains(norm) {
                views.recurring.in_warmup_still_unknown += 1;
            } else {
                views.recurring.not_in_warmup += 1;
            }
        }
        let (status, reason) = if !facts.unknowns_reported && facts.outcome == "summarised" {
            views.unmeasured_candidates += 1;
            ("unmeasured_no_unknown_heading", None)
        } else if unknown && definition.is_some() {
            views.reported_unknown_defined += 1;
            ("reported_unknown_defined", None)
        } else if let Some(d) = definition {
            match closed.nodes.get(norm).map(|node| node.status) {
                Some(Status::Grounded) => {
                    views.grounded += 1;
                    match d.origin {
                        Origin::Reviewed => views.grounded_reviewed += 1,
                        Origin::Learned => views.grounded_learned += 1,
                    }
                    ("grounded", None)
                }
                // The pure closure over a snapshot attempts everything
                // it holds, so unattempted and ineligible can't arise
                // here; they map to the views that already name them
                // rather than into dangling.
                Some(Status::Unattempted(_)) => {
                    views.capped += 1;
                    ("capped", None)
                }
                Some(Status::Ineligible) => {
                    views.ineligible += 1;
                    ("ineligible", None)
                }
                Some(Status::Dangling(why)) => {
                    let why = why.as_str().to_owned();
                    *views.dangling.entry(why.clone()).or_default() += 1;
                    ("dangling", Some(why))
                }
                None => {
                    *views.dangling.entry("no_definition".into()).or_default() += 1;
                    ("dangling", Some("no_definition".into()))
                }
            }
        } else {
            match outcome.clone() {
                Some(TermOutcome::Ineligible) => {
                    views.ineligible += 1;
                    ("ineligible", None)
                }
                Some(TermOutcome::Capped) | None => {
                    views.capped += 1;
                    ("capped", None)
                }
                Some(TermOutcome::LookupError) => {
                    *views.dangling.entry("lookup_error".into()).or_default() += 1;
                    ("dangling", Some("lookup_error".into()))
                }
                Some(TermOutcome::DefinedAfterSummary)
                | Some(TermOutcome::FoundExisting)
                | Some(TermOutcome::FoundUnsaved)
                | Some(TermOutcome::FoundPrefix) => {
                    *views
                        .dangling
                        .entry("no_definition_at_summary".into())
                        .or_default() += 1;
                    ("dangling", Some("no_definition_at_summary".into()))
                }
                Some(_) => {
                    *views.dangling.entry("no_definition".into()).or_default() += 1;
                    ("dangling", Some("no_definition".into()))
                }
            }
        };
        candidates.push(CandidateRecord {
            term,
            occurrences: seen,
            unknown,
            origin: definition.map(|d| d.origin),
            status: status.into(),
            reason,
            glossary_outcome: outcome,
        });
    }
    // The standing summary's terms read the definitions held after
    // learning (`#3464 daily-repair-pass`), so a term the repair glossed counts as
    // sourced there. Everything above kept the pre-draft snapshot,
    // and the record's pass says which text these numbers describe.
    let mut summary_definitions: BTreeMap<String, &Definition> = BTreeMap::new();
    for definition in &facts.summary_definitions {
        summary_definitions
            .entry(normalize(&definition.term))
            .or_insert(definition);
    }
    if summary_definitions.is_empty() {
        summary_definitions = definitions
            .iter()
            .map(|(key, definition)| (key.clone(), definition))
            .collect();
    }
    // Length first here too. A repaired summary can't pass the
    // repair's own bounds, so a standing summary past them is a draft
    // nobody checked, and scanning it against a mature glossary would
    // put back exactly the unbounded work the check refused. Its
    // summary terms read unmeasured below rather than as a zero
    // somebody counted.
    let summary_past_bound = facts.summary.chars().count() > MAX_MEASURED_SUMMARY_CHARS;
    let mut summary_terms = 0;
    if !summary_past_bound {
        for d in summary_definitions.values() {
            if occurrences(&facts.summary, &d.term, d.case_sensitive) > 0 {
                summary_terms += 1;
                if d.sourced {
                    views.summary_terms_with_sourced_definition += 1;
                }
            }
        }
        for term in unknowns
            .iter()
            .filter(|(k, _)| !summary_definitions.contains_key(*k))
            .map(|(_, t)| t)
        {
            if occurrences(&facts.summary, term, false) > 0 {
                summary_terms += 1;
            }
        }
    }
    let (mut unread, mut settled_count, mut owner) = (0, 0, 0);
    for e in &facts.shown {
        if e.configured_owner {
            owner += 1;
        } else if e.settled {
            settled_count += 1;
        } else {
            unread += 1;
        }
    }
    let denominators = Denominators {
        period_messages_held: facts.period_messages_held,
        noise_hidden: facts.noise_hidden,
        system_hidden: facts.system_hidden,
        shown_messages: facts.shown.len(),
        shown_unread: unread,
        shown_settled: settled_count,
        shown_configured_owner: owner,
        shown_bodies_cut: facts.shown.iter().filter(|e| e.cut).count(),
        period_words_held: facts.period_words_held,
        shown_words: facts
            .shown
            .iter()
            .map(|e| crate::glossary::word_count(&e.body))
            .sum(),
        candidates: candidates.len(),
        candidate_occurrences: candidates.iter().map(|c| c.occurrences).sum(),
        summary_words: crate::glossary::word_count(&facts.summary),
        summary_terms,
        defined_candidates_seen: defined_seen,
    };
    // Reference shapes read the shown bodies alone (`#3463`), so a
    // missing unknown heading doesn't unmeasure them and a repaired
    // summary can't change them. Known labels stay with the
    // candidates, which already carry their status.
    let known: BTreeSet<String> = definitions
        .keys()
        .cloned()
        .chain(unknowns.values().map(|term| normalize(term)))
        .collect();
    let bodies: Vec<&str> = facts
        .shown
        .iter()
        .map(|entry| entry.body.as_str())
        .collect();
    let references = crate::glossary_references::reference_shapes(&bodies, &known).counts();
    let reported = facts.unknowns_reported;
    UnderstandingRecord {
        v: RECORD_VERSION,
        extractor: EXTRACTOR.into(),
        channel: facts.channel.clone(),
        period: facts.period,
        outcome: facts.outcome.clone(),
        model: facts.model.clone(),
        prompt_fingerprint: facts.prompt_fingerprint,
        warmup_fingerprint: facts.warmup_fingerprint,
        coverage: facts.coverage.clone(),
        truncated: facts.truncated,
        gap_ms: facts.gap_ms,
        chunks: facts.chunks,
        unknowns_source: facts.unknowns_source.clone(),
        unknowns_reported: reported,
        unknowns_listed: facts.unknowns_listed,
        unknowns_capped: facts.unknowns_capped,
        summary_pass: if facts.summary_pass.is_empty() {
            if facts.outcome == "summarised" {
                "draft".into()
            } else {
                "none".into()
            }
        } else {
            facts.summary_pass.clone()
        },
        repair: facts.repair,
        reference_extractor: crate::glossary_references::REFERENCE_EXTRACTOR.into(),
        references,
        rates: rates_capped(&denominators, &views, reported, facts.unknowns_capped),
        denominators,
        views,
        // What the shapes don't claim, named one remainder at a time
        // (`#3463`). A label's meaning, a bare reference's target, a
        // deictic phrase's antecedent, configured id rules, ordinary
        // pronouns, ambiguous definitions and model-proposed
        // dependencies all need evidence this record hasn't got, and
        // fixture precision isn't live precision.
        not_measured: [
            "one_click_discuss_panel",
            "ambiguous_scope",
            "redefined_or_ambiguous",
            "definitions_the_glossary_does_not_hold",
            "unregistered_pidgin_inside_definitions",
            "unregistered_pidgin_beyond_label_shapes",
            "label_shape_meanings",
            "direct_reference_targets",
            "configured_reference_ids",
            "deictic_antecedent_resolution",
            "ordinary_pronouns_and_demonstratives",
            "model_proposed_dependencies",
            "reference_shape_live_precision",
            "thread_replies_cache_never_held",
        ]
        .iter()
        .copied()
        .chain(summary_past_bound.then_some("summary_terms_past_the_repair_bound"))
        .map(Into::into)
        .collect(),
        candidates,
    }
}

/// Aggregate for one extractor only.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Aggregate {
    /// Extractor; empty when no records.
    pub extractor: String,
    /// Records.
    pub records: usize,
    /// Rate-eligible reported records (capped excluded).
    pub reported_records: usize,
    /// Summarised records missing heading.
    pub unreported_records: usize,
    /// Records whose unknown list was capped.
    pub capped_records: usize,
    /// Truncated records.
    pub truncated_records: usize,
    /// Empty records.
    pub empty_records: usize,
    /// Quiet but unproven records.
    pub quiet_unproven_records: usize,
    /// Records whose standing summary came from the repair pass.
    #[serde(default)]
    pub repaired_records: usize,
    /// The draft checks, summed. Counts alone, as every aggregate here.
    #[serde(default)]
    pub repair: RepairCounts,
    /// Reference extractors seen; empty where no record measured the
    /// shapes, which is how an aggregate says no data.
    #[serde(default)]
    pub reference_extractors: Vec<String>,
    /// Reference shapes, summed. Distinct counts stay record-distinct,
    /// as candidates do, since an aggregate holds no names.
    #[serde(default)]
    pub references: crate::glossary_references::ReferenceCounts,
    /// Models seen.
    pub models: Vec<String>,
    /// Unmeasured views union.
    pub not_measured: Vec<String>,
    /// Lost gap total ms.
    pub gap_ms: i64,
    /// Denominators all records.
    pub denominators: Denominators,
    /// Denominators rate-eligible reported records only.
    pub reported_denominators: Denominators,
    /// Views all records.
    pub views: Views,
    /// Views reported only is derivable? Rates use reported subsets below.
    pub reported_views: Views,
    /// Rates from appropriate sums.
    pub rates: Rates,
}

fn add_denominators(into: &mut Denominators, d: &Denominators) {
    into.period_messages_held += d.period_messages_held;
    into.noise_hidden += d.noise_hidden;
    into.system_hidden += d.system_hidden;
    into.shown_messages += d.shown_messages;
    into.shown_unread += d.shown_unread;
    into.shown_settled += d.shown_settled;
    into.shown_configured_owner += d.shown_configured_owner;
    into.shown_bodies_cut += d.shown_bodies_cut;
    into.period_words_held += d.period_words_held;
    into.shown_words += d.shown_words;
    into.candidates += d.candidates;
    into.candidate_occurrences += d.candidate_occurrences;
    into.summary_words += d.summary_words;
    into.summary_terms += d.summary_terms;
    into.defined_candidates_seen += d.defined_candidates_seen;
}
fn add_views(into: &mut Views, v: &Views, first: bool) {
    into.unknown_terms += v.unknown_terms;
    into.grounded += v.grounded;
    into.grounded_reviewed += v.grounded_reviewed;
    into.grounded_learned += v.grounded_learned;
    into.reported_unknown_defined += v.reported_unknown_defined;
    for (k, n) in &v.dangling {
        *into.dangling.entry(k.clone()).or_default() += n;
    }
    into.capped += v.capped;
    into.ineligible += v.ineligible;
    into.unmeasured_candidates += v.unmeasured_candidates;
    into.glossary_cap = into.glossary_cap.max(v.glossary_cap);
    into.glossary_budget_remaining = if first {
        v.glossary_budget_remaining
    } else {
        into.glossary_budget_remaining
            .min(v.glossary_budget_remaining)
    };
    into.newly_learned += v.newly_learned;
    into.learned_from_pending += v.learned_from_pending;
    into.recurring.terms += v.recurring.terms;
    into.recurring.occurrences += v.recurring.occurrences;
    into.recurring.not_in_warmup += v.recurring.not_in_warmup;
    into.recurring.in_warmup_still_unknown += v.recurring.in_warmup_still_unknown;
    into.recurring.redefined_or_ambiguous = match (
        into.recurring.redefined_or_ambiguous,
        v.recurring.redefined_or_ambiguous,
        first,
    ) {
        (_, Some(b), true) => Some(b),
        (Some(a), Some(b), false) => Some(a + b),
        _ => None,
    };
    into.summary_terms_with_sourced_definition += v.summary_terms_with_sourced_definition;
    into.cited_messages += v.cited_messages;
}

/// Aggregate same-extractor records; callers split first.
#[must_use]
fn aggregate(records: &[UnderstandingRecord]) -> Aggregate {
    let Some(first) = records.first() else {
        return Aggregate::default();
    };
    let extractor = first.extractor.clone();
    let mut out = Aggregate {
        extractor: extractor.clone(),
        ..Aggregate::default()
    };
    let (mut models, mut not_measured, mut reference_extractors) =
        (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    for (i, r) in records
        .iter()
        .filter(|r| r.extractor == extractor)
        .enumerate()
    {
        out.records += 1;
        out.gap_ms += r.gap_ms;
        if r.truncated {
            out.truncated_records += 1;
        }
        if r.unknowns_capped {
            out.capped_records += 1;
        }
        if r.outcome == "empty" {
            out.empty_records += 1;
        }
        if r.outcome == "quiet_unproven" {
            out.quiet_unproven_records += 1;
        }
        if r.summary_pass == "repaired" {
            out.repaired_records += 1;
        }
        out.repair.checked += r.repair.checked;
        out.repair.grounded += r.repair.grounded;
        out.repair.repaired += r.repair.repaired;
        out.repair.dangling += r.repair.dangling;
        out.repair.unattempted += r.repair.unattempted;
        out.repair.ineligible += r.repair.ineligible;
        out.repair.unglossed += r.repair.unglossed;
        out.repair.unknown_terms_cut_by_parser += r.repair.unknown_terms_cut_by_parser;
        out.repair.logical_model_calls += r.repair.logical_model_calls;
        if !r.model.is_empty() {
            models.insert(r.model.clone());
        }
        not_measured.extend(r.not_measured.clone());
        if !r.reference_extractor.is_empty() {
            reference_extractors.insert(r.reference_extractor.clone());
            out.references.add(r.references);
        }
        add_denominators(&mut out.denominators, &r.denominators);
        add_views(&mut out.views, &r.views, i == 0);
        if r.unknowns_reported && !r.unknowns_capped {
            out.reported_records += 1;
            let first_rep = out.reported_records == 1;
            add_denominators(&mut out.reported_denominators, &r.denominators);
            add_views(&mut out.reported_views, &r.views, first_rep);
        } else if r.outcome == "summarised" && !r.unknowns_reported {
            out.unreported_records += 1;
        }
    }
    out.models = models.into_iter().collect();
    out.not_measured = not_measured.into_iter().collect();
    out.reference_extractors = reference_extractors.into_iter().collect();
    out.rates = rates(
        &out.reported_denominators,
        &out.reported_views,
        out.reported_records > 0,
    );
    out
}

/// Split by extractor, never pool.
#[must_use]
pub fn aggregate_by_extractor(records: &[UnderstandingRecord]) -> BTreeMap<String, Aggregate> {
    let mut groups: BTreeMap<String, Vec<UnderstandingRecord>> = BTreeMap::new();
    for r in records {
        groups
            .entry(r.extractor.clone())
            .or_default()
            .push(r.clone());
    }
    groups
        .iter()
        .map(|(k, v)| (k.clone(), aggregate(v)))
        .collect()
}

/// Record path.
#[must_use]
pub fn record_path(state_dir: &Path) -> PathBuf {
    state_dir.join(RECORD_SUBDIR).join(RECORD_FILE)
}

/// Append privately, tightening pre-existing file.
/// # Errors
/// I/O or serialization error; caller warns.
pub fn append(state_dir: &Path, record: &UnderstandingRecord) -> std::io::Result<()> {
    let dir = state_dir.join(RECORD_SUBDIR);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let mut line = serde_json::to_string(record).map_err(std::io::Error::other)?;
    line.push('\n');
    let path = record_path(state_dir);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(line.as_bytes())?;
    file.sync_all()
}

/// Records and torn-line count.
#[must_use]
pub fn read_records_counted(state_dir: &Path) -> (Vec<UnderstandingRecord>, usize) {
    let text = std::fs::read_to_string(record_path(state_dir)).unwrap_or_default();
    let (mut records, mut torn) = (Vec::new(), 0);
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str(line) {
            Ok(r) => records.push(r),
            Err(_) => torn += 1,
        }
    }
    (records, torn)
}
/// Records only.
#[must_use]
pub fn read_records(state_dir: &Path) -> Vec<UnderstandingRecord> {
    read_records_counted(state_dir).0
}

/// What `vibe-talk understanding-report` was asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportOptions {
    /// Days of records to include, by period end.
    pub days: u32,
    /// Structured output for a report generator.
    pub json: bool,
    /// The deployment's state directory.
    pub state_dir: PathBuf,
}

/// Parse `understanding-report [--days N] [--json] STATE_DIR`.
///
/// # Errors
///
/// A usage sentence where the arguments don't say a state directory and,
/// optionally, a positive day count.
pub fn parse_report_args(
    args: impl Iterator<Item = String>,
) -> Result<Option<ReportOptions>, String> {
    let mut days = 7;
    let mut json = false;
    let mut state_dir = None;
    let mut args = args.peekable();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                print!("{REPORT_USAGE}");
                return Ok(None);
            }
            "--json" => json = true,
            "--days" => {
                let value = args.next().ok_or("--days needs a number")?;
                days = value
                    .parse::<u32>()
                    .ok()
                    .filter(|days| *days > 0)
                    .ok_or("--days needs a positive number")?;
            }
            other if !other.starts_with('-') && state_dir.is_none() => {
                state_dir = Some(PathBuf::from(other));
            }
            other => return Err(format!("understanding-report: unexpected {other:?}")),
        }
    }
    state_dir
        .map(|state_dir| ReportOptions {
            days,
            json,
            state_dir,
        })
        .map(Some)
        .ok_or_else(|| {
            "usage: vibe-talk understanding-report [--days N] [--json] STATE_DIR".to_owned()
        })
}

/// Help.
pub const REPORT_USAGE: &str = "vibe-talk understanding-report — what Discuss understood, per channel\n\nUSAGE:\n    vibe-talk understanding-report [--days N] [--json] STATE_DIR\n\nReads daily records under STATE_DIR. Text keys channels locally and prints\nextractor, unmeasured views, truncated/unreported/capped days beside counts.\nJSON contains only aggregates by extractor, with no channel, term, or text.\nLocal files only.\n";

/// Report records ending in (now-days, now].
#[must_use]
pub fn run_report(records: &[UnderstandingRecord], days: u32, json: bool, now_ms: i64) -> String {
    run_report_counted(records, 0, days, json, now_ms)
}
/// Report with torn lines.
#[must_use]
pub fn run_report_counted(
    records: &[UnderstandingRecord],
    torn: usize,
    days: u32,
    json: bool,
    now_ms: i64,
) -> String {
    let cutoff = now_ms.saturating_sub(i64::from(days) * 86_400_000);
    let kept: Vec<UnderstandingRecord> = records
        .iter()
        .filter(|r| r.period.1 > cutoff && r.period.1 <= now_ms)
        .cloned()
        .collect();
    if json {
        return serde_json::to_string_pretty(&serde_json::json!({"days":days,"torn_lines":torn,"by_extractor":aggregate_by_extractor(&kept)})).unwrap_or_else(|_|"{}".into());
    }
    if kept.is_empty() {
        return format!(
            "No understanding records in last {days} days; that's no data, not a good week. Torn lines: {torn}.\n"
        );
    }
    let line = |name: &str, a: &Aggregate| {
        let (d, v) = (&a.denominators, &a.views);
        let dangling = v
            .dangling
            .iter()
            .map(|(k, n)| format!("{k} {n}"))
            .collect::<Vec<_>>()
            .join(", ");
        // An aggregate no reference extractor ever counted says so,
        // because its zeros are an older record's silence.
        let references = if a.reference_extractors.is_empty() {
            "reference shapes unmeasured".to_owned()
        } else {
            format!(
                "reference shapes [{}] {} labels ({} occurrences), {} linked ({}), {} bare ({}), {} deictic phrases ({})",
                a.reference_extractors.join(", "),
                a.references.labels,
                a.references.label_occurrences,
                a.references.linked_references,
                a.references.linked_occurrences,
                a.references.bare_references,
                a.references.bare_occurrences,
                a.references.deictic_phrases,
                a.references.deictic_occurrences,
            )
        };
        format!(
            "{name} [{}]: {} records ({} reported, {} unreported, {} capped, {} truncated, {} empty, {} quiet-unproven), {} shown messages, {} shown words, {} system messages excluded; {} unknown terms on reported days; grounded {}/{} reported candidates, reported-unknown-defined {}, dangling {} ({}), capped {}, ineligible {}, unmeasured {}, recurring {}/{}, sourced summary terms {}/{} (panel links unmeasured), {} cited; draft check {} terms, {} repaired in {} records, {} unglossed, {} dangling, {} unattempted, {} parser-cut, {} logical repair calls; {}; not measured: {}\n",
            a.extractor,
            a.records,
            a.reported_records,
            a.unreported_records,
            a.capped_records,
            a.truncated_records,
            a.empty_records,
            a.quiet_unproven_records,
            d.shown_messages,
            d.shown_words,
            d.system_hidden,
            a.reported_views.unknown_terms,
            a.reported_views.grounded,
            a.reported_denominators.candidates,
            v.reported_unknown_defined,
            v.dangling_total(),
            if dangling.is_empty() {
                "none".into()
            } else {
                dangling
            },
            v.capped,
            v.ineligible,
            v.unmeasured_candidates,
            a.reported_views.recurring.terms,
            a.reported_denominators.defined_candidates_seen,
            a.reported_views.summary_terms_with_sourced_definition,
            a.reported_denominators.summary_terms,
            v.cited_messages,
            a.repair.checked,
            a.repair.repaired,
            a.repaired_records,
            a.repair.unglossed,
            a.repair.dangling,
            a.repair.unattempted,
            a.repair.unknown_terms_cut_by_parser,
            a.repair.logical_model_calls,
            references,
            a.not_measured.join(", ")
        )
    };
    let mut out = format!("Understanding, last {days} days (torn lines {torn})\n");
    let mut channels: BTreeMap<String, Vec<UnderstandingRecord>> = BTreeMap::new();
    for r in &kept {
        channels
            .entry(r.channel.clone())
            .or_default()
            .push(r.clone());
    }
    for (channel, records) in &channels {
        for a in aggregate_by_extractor(records).values() {
            out.push_str(&line(channel, a));
        }
    }
    for a in aggregate_by_extractor(&kept).values() {
        out.push_str(&line("all channels", a));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn defined(term: &str, definition: &str, origin: Origin) -> Definition {
        Definition {
            term: term.into(),
            definition: definition.into(),
            origin,
            sourced: true,
            case_sensitive: false,
            source: None,
            dependencies: Vec::new(),
        }
    }
    fn outcome_of(term: &str, outcome: TermOutcome) -> TermOutcomeFact {
        TermOutcomeFact {
            key: normalize(term),
            term: term.into(),
            outcome,
        }
    }
    fn shown(body: &str) -> ShownEntry {
        ShownEntry {
            id: crate::model::MessageId("1".into()),
            body: body.into(),
            settled: false,
            configured_owner: false,
            cut: false,
        }
    }
    fn busy() -> RunFacts {
        RunFacts {
            channel: "lead".into(),
            period: (0, 86_400_000),
            outcome: "summarised".into(),
            model: "small".into(),
            period_messages_held: 3,
            period_words_held: 20,
            chunks: 1,
            unknowns_source: "summary".into(),
            unknowns_reported: true,
            unknowns_listed: 3,
            shown: vec![
                shown("the gate passed and the splice landed"),
                shown("another splice, then wave three started"),
                shown("the assembly lane owns the splice"),
            ],
            summary: "The splice landed after the gate. Wave three started.".into(),
            cited_messages: 2,
            unknown_terms: vec!["wave three".into(), "assembly lane".into(), "splice".into()],
            definitions: vec![
                defined(
                    "gate",
                    "the validation run a change must pass",
                    Origin::Reviewed,
                ),
                defined(
                    "splice",
                    "what the assembly lane does after wave three",
                    Origin::Learned,
                ),
            ],
            term_outcomes: vec![
                outcome_of("wave three", TermOutcome::NotFound),
                outcome_of("assembly lane", TermOutcome::Capped),
                outcome_of("splice", TermOutcome::AlreadyDefined),
            ],
            glossary_cap: 1,
            glossary_budget_remaining: 1,
            warmup_terms: vec!["gate".into()],
            ..RunFacts::default()
        }
    }
    #[test]
    fn candidates_land_exactly_and_unknown_defined_never_grounds() {
        let r = record(&busy());
        assert_eq!(r.denominators.candidates, 4);
        assert_eq!(
            r.views.grounded
                + r.views.reported_unknown_defined
                + r.views.dangling_total()
                + r.views.capped
                + r.views.ineligible
                + r.views.unmeasured_candidates,
            4
        );
        assert_eq!(
            (
                r.views.grounded,
                r.views.reported_unknown_defined,
                r.views.capped
            ),
            (1, 1, 1)
        );
        assert_eq!(r.views.dangling.get("no_definition"), Some(&1));
        assert_eq!(r.views.recurring.not_in_warmup, 1);
    }
    #[test]
    fn missing_heading_is_unmeasured_never_zero() {
        let mut f = busy();
        f.unknowns_reported = false;
        f.unknown_terms.clear();
        f.term_outcomes.clear();
        let r = record(&f);
        assert_eq!(r.views.unmeasured_candidates, 2);
        assert_eq!(r.rates.unknown_per_100_shown_messages, None);
        assert_eq!(r.rates.grounded_of_candidates, None);
        let a = aggregate(&[r]);
        assert_eq!((a.unreported_records, a.reported_records), (1, 0));
    }
    #[test]
    fn outcomes_stay_exact() {
        let mut f = busy();
        f.term_outcomes = vec![
            outcome_of("wave three", TermOutcome::LookupError),
            outcome_of("assembly lane", TermOutcome::Ineligible),
            outcome_of("splice", TermOutcome::AlreadyDefined),
        ];
        let r = record(&f);
        assert_eq!(r.views.dangling.get("lookup_error"), Some(&1));
        assert_eq!(r.views.ineligible, 1);
        f.term_outcomes[0].outcome = TermOutcome::DefinedAfterSummary;
        assert_eq!(
            record(&f).views.dangling.get("no_definition_at_summary"),
            Some(&1)
        );
    }
    #[test]
    fn cycles_unsourced_and_matching() {
        let mut f = busy();
        f.definitions = vec![
            defined("splice", "the assembly lane output", Origin::Learned),
            defined(
                "assembly lane",
                "the lane that makes the splice",
                Origin::Learned,
            ),
            Definition {
                sourced: false,
                ..defined("gate", "gate is a validation run", Origin::Learned)
            },
        ];
        f.unknown_terms = vec!["wave three".into()];
        f.term_outcomes = vec![outcome_of("wave three", TermOutcome::NotFound)];
        let r = record(&f);
        assert_eq!(r.views.grounded, 0);
        assert_eq!(r.views.dangling.get("cycle"), Some(&2));
        assert_eq!(
            occurrences("splice_host splice-host splice", "splice", false),
            1
        );
    }
    #[test]
    fn panel_links_unmeasured_and_report_keeps_caveats() {
        let r = record(&busy());
        assert!(r
            .not_measured
            .iter()
            .any(|n| n == "one_click_discuss_panel"));
        let text = run_report(std::slice::from_ref(&r), 7, false, 86_400_000);
        assert!(
            text.contains(EXTRACTOR) && text.contains("not measured") && text.contains("truncated"),
            "{text}"
        );
        let json = run_report(std::slice::from_ref(&r), 7, true, 86_400_000);
        assert!(!json.contains("lead") && !json.contains("splice"), "{json}");
        assert!(
            run_report(&[r], 7, false, 0).contains("No understanding"),
            "future record excluded"
        );
    }
    #[test]
    fn extractors_never_pool_and_rollups_sum() {
        let a = record(&busy());
        let mut b = a.clone();
        b.extractor = "old/v1".into();
        assert_eq!(aggregate_by_extractor(&[a.clone(), b]).len(), 2);
        let week = aggregate(&[a.clone(), a]);
        assert_eq!(week.denominators.candidates, 8);
        assert_eq!(week.rates.grounded_of_candidates, rate(2, 8, 1.0));
    }
    #[test]
    fn records_private_torn_counted() {
        let dir = crate::testing::TempDir::new("understanding");
        let r = record(&busy());
        append(dir.path(), &r).unwrap();
        std::fs::set_permissions(
            record_path(dir.path()),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        append(dir.path(), &r).unwrap();
        assert_eq!(
            std::fs::metadata(record_path(dir.path()))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let mut text = std::fs::read_to_string(record_path(dir.path())).unwrap();
        text.push_str("{torn\n");
        std::fs::write(record_path(dir.path()), text).unwrap();
        assert_eq!(read_records_counted(dir.path()).1, 1);
    }
    #[test]
    fn capped_days_never_regain_rates_in_aggregate() {
        let mut f = busy();
        f.unknowns_capped = true;
        f.unknowns_listed = 90;
        let r = record(&f);
        assert_eq!(r.rates.grounded_of_candidates, None);
        let a = aggregate_by_extractor(&[r]).into_values().next().unwrap();
        assert_eq!(a.capped_records, 1);
        assert_eq!(a.reported_records, 0);
        assert_eq!(a.rates.grounded_of_candidates, None);
        assert_eq!(a.rates.unknown_per_100_shown_messages, None);
    }
    #[test]
    fn mixed_capped_text_uses_eligible_subset() {
        let clean = record(&busy());
        let mut f = busy();
        f.unknowns_capped = true;
        let text = run_report(&[clean, record(&f)], 7, false, 86_400_000);
        assert!(text.contains("sourced summary terms 2/3"), "{text}");
        assert!(!text.contains("sourced summary terms 4/6"), "{text}");
    }
    #[test]
    fn quiet_has_no_rate() {
        let r = record(&RunFacts {
            channel: "x".into(),
            outcome: "empty".into(),
            ..RunFacts::default()
        });
        assert_eq!(r.rates.grounded_of_candidates, None);
        assert_eq!(r.summary_pass, "none");
    }
    #[test]
    fn a_repair_moves_the_summary_numbers_and_not_the_candidates() {
        // `#3464 daily-repair-pass`: learning defined wave three after the draft, so the
        // repaired text counts it as sourced while the candidates,
        // the unknown count and the rates keep describing a draft
        // written without it.
        let draft = record(&busy());
        let mut f = busy();
        f.summary_pass = "repaired".into();
        f.summary_definitions = f.definitions.clone();
        f.summary_definitions
            .push(defined("wave three", "the third rollout", Origin::Learned));
        f.repair = RepairCounts {
            checked: 3,
            grounded: 1,
            repaired: 1,
            unattempted: 1,
            logical_model_calls: 1,
            ..RepairCounts::default()
        };
        let r = record(&f);
        assert_eq!(r.v, 5);
        assert_eq!(r.summary_pass, "repaired");
        assert_eq!(r.denominators.candidates, draft.denominators.candidates);
        assert_eq!(r.views.grounded, draft.views.grounded);
        assert_eq!(r.views.unknown_terms, draft.views.unknown_terms);
        assert_eq!(
            r.rates.grounded_of_candidates,
            draft.rates.grounded_of_candidates
        );
        assert_eq!(
            r.rates.unknown_per_100_shown_messages,
            draft.rates.unknown_per_100_shown_messages
        );
        assert_eq!(r.denominators.summary_terms, 3);
        assert_eq!(
            r.views.summary_terms_with_sourced_definition, 3,
            "the standing text's terms read the definitions held after learning"
        );
        assert_eq!(draft.views.summary_terms_with_sourced_definition, 2);
        let a = aggregate(&[r.clone(), draft]);
        assert_eq!(a.repaired_records, 1);
        assert_eq!(a.repair.checked, 3);
        assert_eq!(a.repair.unattempted, 1);
        let text = run_report(std::slice::from_ref(&r), 7, false, 86_400_000);
        assert!(
            text.contains("draft check 3 terms, 1 repaired in 1 records"),
            "{text}"
        );
        let json = run_report(std::slice::from_ref(&r), 7, true, 86_400_000);
        assert!(!json.contains("wave three"), "{json}");

        // A record an older build wrote has neither field, and reads
        // as a draft nobody checked because that's what it was.
        let mut older: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
        let object = older.as_object_mut().unwrap();
        object.remove("summary_pass");
        object.remove("repair");
        object["v"] = serde_json::json!(3);
        let older: UnderstandingRecord =
            serde_json::from_str(&older.to_string()).expect("an older record still reads");
        assert_eq!(older.summary_pass, "");
        assert_eq!(older.repair, RepairCounts::default());

        // A draft past the repair's bounds isn't scanned against the
        // glossary for its summary terms either, and the record names
        // that gap rather than filing a counted zero.
        let mut f = busy();
        f.summary = "The splice landed after the gate. ".repeat(400);
        let r = record(&f);
        assert_eq!(r.denominators.summary_terms, 0);
        assert!(
            r.not_measured
                .iter()
                .any(|held| held == "summary_terms_past_the_repair_bound"),
            "{:?}",
            r.not_measured
        );
    }
    #[test]
    fn reference_shapes_are_counted_beside_the_candidates() {
        // `#3463 glossary-reference-classes`: the shown bodies carry a label nobody registered,
        // an address, a bare issue and a phrase that points outside
        // itself. The candidates don't move, because a shape isn't a
        // term with a status, and the export carries counts alone.
        let mut f = busy();
        f.shown.push(shown(
            "Row 7 needs #3463, and the above is at https://example.com/plan",
        ));
        let r = record(&f);
        assert_eq!(
            r.denominators.candidates,
            record(&busy()).denominators.candidates
        );
        assert_eq!(
            r.reference_extractor,
            crate::glossary_references::REFERENCE_EXTRACTOR
        );
        assert_eq!(
            (
                r.references.labels,
                r.references.linked_references,
                r.references.bare_references,
                r.references.deictic_phrases
            ),
            (1, 1, 1, 1),
            "{:?}",
            r.references
        );
        for remainder in [
            "label_shape_meanings",
            "direct_reference_targets",
            "configured_reference_ids",
            "deictic_antecedent_resolution",
            "ordinary_pronouns_and_demonstratives",
            "model_proposed_dependencies",
            "reference_shape_live_precision",
            "ambiguous_scope",
        ] {
            assert!(
                r.not_measured.iter().any(|held| held == remainder),
                "{remainder} should stay named unmeasured: {:?}",
                r.not_measured
            );
        }
        let text = run_report(std::slice::from_ref(&r), 7, false, 86_400_000);
        assert!(
            text.contains("reference shapes [shown-reference-shapes/v1] 1 labels"),
            "{text}"
        );
        let json = run_report(std::slice::from_ref(&r), 7, true, 86_400_000);
        assert!(
            !json.contains("Row 7") && !json.contains("example.com"),
            "{json}"
        );

        // A known label is a candidate already, and a missing heading
        // doesn't unmeasure the shapes the bodies plainly held.
        f.definitions
            .push(defined("Row 7", "the widget build", Origin::Reviewed));
        f.unknowns_reported = false;
        f.unknown_terms.clear();
        let r = record(&f);
        assert_eq!(r.references.labels, 0);
        assert_eq!(r.references.bare_references, 1);

        // An older record's silence stays silence in the report.
        let mut older: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&record(&busy())).unwrap()).unwrap();
        let object = older.as_object_mut().unwrap();
        object.remove("reference_extractor");
        object.remove("references");
        object["v"] = serde_json::json!(4);
        object["extractor"] = serde_json::json!("shown-glossary-terms-plus-reported-unknowns/v6");
        let older: UnderstandingRecord =
            serde_json::from_str(&older.to_string()).expect("an older record still reads");
        assert!(older.reference_extractor.is_empty());
        let text = run_report(std::slice::from_ref(&older), 7, false, 86_400_000);
        assert!(text.contains("reference shapes unmeasured"), "{text}");
        assert!(!text.contains("0 labels"), "{text}");
    }
}
