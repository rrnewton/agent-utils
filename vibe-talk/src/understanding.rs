//! What Discuss understood, recorded once per daily run.
//! `#3447 daily-understanding-metric`.
//!
//! This module owns the metric whole: record, denominators, views, rates,
//! roll-ups, and aggregate. A report generator that recomputed a rate would
//! become a second definition, so reports format aggregates from here.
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

/// Shape version.
pub const RECORD_VERSION: u32 = 2;
/// Candidate extractor.
pub const EXTRACTOR: &str = "shown-glossary-terms-plus-reported-unknowns/v2";
/// State subdirectory.
pub const RECORD_SUBDIR: &str = "understanding";
/// Record file.
pub const RECORD_FILE: &str = "records.jsonl";

/// Definition origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// Human-reviewed file.
    Reviewed,
    /// Learned, unreviewed.
    Learned,
}

/// One channel-scoped definition held before the model answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Definition {
    /// Term.
    pub term: String,
    /// Meaning.
    pub definition: String,
    /// Origin.
    pub origin: Origin,
    /// Source a reader can open, or reviewed file.
    pub sourced: bool,
    /// Exact case only.
    pub case_sensitive: bool,
}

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
    /// Warm-up text.
    pub warmup: String,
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
    /// Period rows cache fetch held, after placeholders and fetch bound.
    pub period_messages_held: usize,
    /// Noise/placeholders builder hid from period rows.
    pub noise_hidden: usize,
    /// Plain words in period rows held, comparable with shown words.
    pub period_words_held: usize,
    /// Bodies exactly shown.
    pub shown: Vec<ShownEntry>,
    /// Summary prose.
    pub summary: String,
    /// Cited messages.
    pub cited_messages: usize,
    /// Reported unknowns kept.
    pub unknown_terms: Vec<String>,
    /// Channel definitions before model answered.
    pub definitions: Vec<Definition>,
    /// Exact outcome per reported unknown, by term.
    pub term_outcomes: Vec<(String, TermOutcome)>,
    /// Configured glossary cap.
    pub glossary_cap: usize,
    /// Budget remaining after pending replies.
    pub glossary_budget_remaining: usize,
    /// Terms pending replies taught before model.
    pub learned_from_pending: Vec<String>,
    /// Terms learned after summary.
    pub newly_learned: Vec<String>,
}

/// Denominators with exact meanings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Denominators {
    /// Period rows fetch held after placeholders/bounds.
    pub period_messages_held: usize,
    /// Noise hidden by builder.
    pub noise_hidden: usize,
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

/// Term occurrences as own words. Underscores and hyphens join words.
/// How often `term` occurs in `text` as its own words.
///
/// The one term-matching rule the metric uses, for candidates, dependencies
/// and summary terms alike. The warm-up's ranking keeps its own substring
/// count for now, because changing what the warm-up selects changes
/// summaries and needs evidence of its own; that survivor is named rather
/// than hidden.
fn occurrences(text: &str, term: &str, case_sensitive: bool) -> usize {
    let term = term.trim();
    if term.is_empty() {
        return 0;
    }
    let (haystack, needle) = if case_sensitive {
        (text.to_owned(), term.to_owned())
    } else {
        (text.to_lowercase(), term.to_lowercase())
    };
    let edge = |text: &str, first: bool| {
        if first {
            text.chars().next()
        } else {
            text.chars().last()
        }
        .is_some_and(char::is_alphanumeric)
    };
    let (guard_before, guard_after) = (edge(&needle, true), edge(&needle, false));
    let mut count = 0;
    let mut rest = haystack.as_str();
    while let Some(at) = rest.find(&needle) {
        let after = &rest[at + needle.len()..];
        let before_ok = !guard_before
            || rest[..at]
                .chars()
                .last()
                .is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '-'));
        let after_ok = !guard_after
            || after
                .chars()
                .next()
                .is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '-'));
        if before_ok && after_ok {
            count += 1;
        }
        // Step past this match's first character, so overlapping spellings
        // can't stall the scan and a rejected match doesn't hide a later one.
        let step = at + rest[at..].chars().next().map_or(1, char::len_utf8);
        rest = &rest[step.min(rest.len())..];
        if rest.is_empty() {
            break;
        }
    }
    count
}

/// Why one definition didn't close, or `None` where it did.
///
/// Pure and free of I/O on purpose: when a resolver module owns retrieval,
/// this closure check should move there whole, and a function that only
/// reads the definitions it's handed makes that move mechanical. Leaves are
/// plain English, which here means a definition that names no term the
/// glossary or the day's unknowns hold. That undercounts pidgin nobody has
/// registered yet, and the extractor version says so.
fn closure_reason(
    norm: &str,
    definitions: &BTreeMap<String, Definition>,
    undefined: &BTreeSet<String>,
    visiting: &mut Vec<String>,
    settled: &mut BTreeMap<String, Option<String>>,
) -> Option<String> {
    if let Some(held) = settled.get(norm) {
        return held.clone();
    }
    if visiting.iter().any(|seen| seen == norm) {
        return Some("cycle".to_owned());
    }
    let Some(definition) = definitions.get(norm) else {
        return Some("no_definition".to_owned());
    };
    if !definition.sourced {
        settled.insert(norm.to_owned(), Some("inaccessible_source".to_owned()));
        return Some("inaccessible_source".to_owned());
    }
    visiting.push(norm.to_owned());
    let mut reason = None;
    for (dep_norm, dep) in definitions {
        if occurrences(&definition.definition, &dep.term, dep.case_sensitive) == 0 {
            continue;
        }
        if dep_norm == norm {
            continue;
        } // mentioning itself isn't a dependency cycle
        match closure_reason(dep_norm, definitions, undefined, visiting, settled) {
            None => {}
            Some(why) if why == "cycle" => {
                reason = Some(why);
                break;
            }
            Some(_) => reason = Some("missing_dependency".to_owned()),
        }
    }
    if reason.is_none() {
        // A term the model couldn't understand today, sitting inside the
        // definition that's supposed to explain something else.
        let leans_on_unknown = undefined
            .iter()
            .any(|term| occurrences(&definition.definition, term, false) > 0);
        if leans_on_unknown {
            reason = Some("missing_dependency".to_owned());
        }
    }
    visiting.pop();
    // A cycle depends on where the walk entered it, so it isn't settled for
    // other callers; everything else is a fact about the definition.
    if reason.as_deref() != Some("cycle") {
        settled.insert(norm.to_owned(), reason.clone());
    }
    reason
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
    let mut definitions: BTreeMap<String, Definition> = BTreeMap::new();
    for d in &facts.definitions {
        definitions
            .entry(normalize(&d.term))
            .or_insert_with(|| d.clone());
    }
    let shown = facts
        .shown
        .iter()
        .map(|e| e.body.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    // Wrong case of case-sensitive definition is not that term.
    let mut unknowns: BTreeMap<String, String> = BTreeMap::new();
    if facts.unknowns_reported {
        for term in &facts.unknown_terms {
            let term = term.trim();
            if term.is_empty() {
                continue;
            }
            let norm = normalize(term);
            let key = match definitions.get(&norm) {
                Some(d) if d.case_sensitive && d.term != term => format!("{norm}\u{1}{term}"),
                _ => norm,
            };
            unknowns.entry(key).or_insert_with(|| term.to_owned());
        }
    }
    let outcomes: BTreeMap<String, TermOutcome> = facts
        .term_outcomes
        .iter()
        .map(|(t, o)| (normalize(t), o.clone()))
        .collect();
    // Flagged terms can't ground dependencies, defined or not.
    let undefined_terms: BTreeSet<String> = unknowns.values().cloned().collect();
    let in_warmup: BTreeSet<String> = crate::glossary::parse_glossary(&facts.warmup)
        .iter()
        .map(|e| normalize(&e.term))
        .collect();
    let mut norms = BTreeSet::new();
    let mut occ = BTreeMap::new();
    for (norm, d) in &definitions {
        let n = occurrences(&shown, &d.term, d.case_sensitive);
        if n > 0 {
            norms.insert(norm.clone());
            occ.insert(norm.clone(), n);
        }
    }
    for (key, term) in &unknowns {
        norms.insert(key.clone());
        occ.entry(key.clone())
            .or_insert_with(|| occurrences(&shown, term, false));
    }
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
    let mut settled = BTreeMap::new();
    let mut defined_seen = 0;
    for norm in &norms {
        let definition = definitions.get(norm);
        let term = definition
            .map(|d| d.term.clone())
            .or_else(|| unknowns.get(norm).cloned())
            .unwrap_or_else(|| norm.clone());
        let seen = occ.get(norm).copied().unwrap_or(0);
        let unknown = unknowns.contains_key(norm);
        let outcome = unknowns
            .get(norm)
            .and_then(|t| outcomes.get(&normalize(t)).cloned());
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
            let mut visiting = Vec::new();
            match closure_reason(
                norm,
                &definitions,
                &undefined_terms,
                &mut visiting,
                &mut settled,
            ) {
                None => {
                    views.grounded += 1;
                    match d.origin {
                        Origin::Reviewed => views.grounded_reviewed += 1,
                        Origin::Learned => views.grounded_learned += 1,
                    }
                    ("grounded", None)
                }
                Some(why) => {
                    *views.dangling.entry(why.clone()).or_default() += 1;
                    ("dangling", Some(why))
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
    let mut summary_terms = 0;
    for d in definitions.values() {
        if occurrences(&facts.summary, &d.term, d.case_sensitive) > 0 {
            summary_terms += 1;
            if d.sourced {
                views.summary_terms_with_sourced_definition += 1;
            }
        }
    }
    for term in unknowns
        .iter()
        .filter(|(k, _)| !definitions.contains_key(*k))
        .map(|(_, t)| t)
    {
        if occurrences(&facts.summary, term, false) > 0 {
            summary_terms += 1;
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
        rates: rates_capped(&denominators, &views, reported, facts.unknowns_capped),
        denominators,
        views,
        not_measured: [
            "one_click_discuss_panel",
            "ambiguous_scope",
            "deictic_reference",
            "unresolved_direct_reference",
            "redefined_or_ambiguous",
            "acronyms_and_labels_nobody_registered",
            "definitions_the_glossary_does_not_hold",
            "unregistered_pidgin_inside_definitions",
            "thread_replies_cache_never_held",
        ]
        .iter()
        .map(|s| (*s).into())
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
    let (mut models, mut not_measured) = (BTreeSet::new(), BTreeSet::new());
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
        if !r.model.is_empty() {
            models.insert(r.model.clone());
        }
        not_measured.extend(r.not_measured.clone());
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
        return format!("No understanding records in last {days} days; that's no data, not a good week. Torn lines: {torn}.\n");
    }
    let line = |name: &str, a: &Aggregate| {
        let (d, v) = (&a.denominators, &a.views);
        let dangling = v
            .dangling
            .iter()
            .map(|(k, n)| format!("{k} {n}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("{name} [{}]: {} records ({} reported, {} unreported, {} capped, {} truncated, {} empty, {} quiet-unproven), {} shown messages, {} shown words; {} unknown terms on reported days; grounded {}/{} reported candidates, reported-unknown-defined {}, dangling {} ({}), capped {}, ineligible {}, unmeasured {}, recurring {}/{}, sourced summary terms {}/{} (panel links unmeasured), {} cited; not measured: {}\n",
        a.extractor,a.records,a.reported_records,a.unreported_records,a.capped_records,a.truncated_records,a.empty_records, a.quiet_unproven_records,d.shown_messages,d.shown_words,a.reported_views.unknown_terms,a.reported_views.grounded,a.reported_denominators.candidates,v.reported_unknown_defined,v.dangling_total(),if dangling.is_empty(){"none".into()}else{dangling},v.capped,v.ineligible,v.unmeasured_candidates,a.reported_views.recurring.terms,a.reported_denominators.defined_candidates_seen,a.reported_views.summary_terms_with_sourced_definition,a.reported_denominators.summary_terms,v.cited_messages,a.not_measured.join(", "))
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
                ("wave three".into(), TermOutcome::NotFound),
                ("assembly lane".into(), TermOutcome::Capped),
                ("splice".into(), TermOutcome::AlreadyDefined),
            ],
            glossary_cap: 1,
            glossary_budget_remaining: 1,
            warmup: "- **gate**: the validation run a change must pass\n".into(),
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
            ("wave three".into(), TermOutcome::LookupError),
            ("assembly lane".into(), TermOutcome::Ineligible),
            ("splice".into(), TermOutcome::AlreadyDefined),
        ];
        let r = record(&f);
        assert_eq!(r.views.dangling.get("lookup_error"), Some(&1));
        assert_eq!(r.views.ineligible, 1);
        f.term_outcomes[0].1 = TermOutcome::DefinedAfterSummary;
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
        f.term_outcomes = vec![("wave three".into(), TermOutcome::NotFound)];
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
    }
}
