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
pub const RECORD_VERSION: u32 = 9;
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
///
/// `v8` (`#3457 understanding-metric-report`) adds the counter-measures
/// a daily page needs beside the language rates: citations the draft
/// attempted and the shown unread messages its standing citations
/// reach, the definition requests still unanswered when the run
/// finished, the fetch bound, and whether each candidate reached the
/// warm-up. None of that changes a candidate or a grounded verdict,
/// and the series still splits, because an older record's absent
/// counter-measures are no data and pooling them as zeros would
/// invent a week where nothing was cited and nobody was waiting.
/// The record shape moved with it ([`RECORD_VERSION`] 6), every new
/// field optional so an older record keeps saying it didn't measure
/// them.
///
/// `v9` (`#3463 glossary-reference-classes`) repairs the `v7`
/// reference shapes and the evidence scope beside them, and both
/// halves split the series on their own. The shape extractor moves
/// to `shown-reference-shapes/v2` — a malformed `www.` hangs no
/// longer, refused addresses don't leak their insides, a cut body
/// drops the token nobody saw whole, an open capitalised head has to
/// earn its capital, and the known set reads the register's own
/// spellings — so its counts simply aren't the `v1` counts. A lookup
/// also tries once more with only the evidence this channel may use
/// where the model chose another channel's definition, and message
/// search runs this channel and the rest apart, which moves learning
/// outcomes whether or not a candidate moved. No field changes, so
/// the record shape stays 6.
///
/// `v10` (`#3464 daily-repair-pass`) makes `repaired` mean what the
/// `v6` description above already claimed for it, and the series
/// splits rather than the claim being quietly rewritten under a name
/// an earlier commit of the same stack introduced. A changed sentence
/// kept three quarters of its words in any order beside a few new
/// ones, so a rewrite could gloss a term honestly while inserting
/// `do not` in front of its verb, trading `survive` for `vanish`,
/// deleting the term into a broken sentence or adding `999`, and each
/// of those filed as repaired. The draft's content words and citations
/// now stand in their old order with no negation or number beyond the
/// sentence's definitions, and a dropped term leaves a definition word
/// the rewrite added where the reader first met it. Candidates and
/// grounded rates still describe the draft, but which text stands can
/// move, so summary terms, citations and the repair counts aren't the
/// `v9` numbers. The record shape moved with it ([`RECORD_VERSION`]
/// 7): the repair counts carry the drafts too large to check, which an
/// older record doesn't say and a defaulted zero mustn't pool into
/// this series.
///
/// `v11` (`#3463 glossary-reference-classes`) makes the label count
/// mean something beyond sentence starts, and the reference shapes
/// move to `shown-reference-shapes/v3` with it. Closed heads used as
/// verbs, person initials and counts separated by commas, dashes or
/// pipes no longer invent labels, because a digit with a plural noun
/// behind it quantifies that noun, a lone capital behind an open head
/// doesn't count, and every separator chat uses opens a fragment.
/// Recognised schemes without slashes and stylesheet declarations
/// also stop leaking bare references. Candidates and grounded rates
/// don't move, but the label and bare counts aren't the `v10` counts,
/// so no series pools them. No field changes, so the record shape
/// stays 7.
///
/// `v12` (`#3457 understanding-metric-report`) records who actually
/// answered, because the model in the series identity was the
/// configured first backend's and a week a fallback wrote whole
/// pooled seamlessly under the primary's name. Every Daily call site
/// captures its completion's winner — summary, chunks, repair,
/// learning lookups and pending extraction, backend beside an
/// optional model — the record keeps them by role, and the identity
/// carries the summary's winner beside every distinct winner, so a
/// fallback answering anything breaks the series while a day that
/// needed no repair doesn't. A record too old to hold them is
/// unattributed rather than measured under its configured name,
/// since nothing in it can reconstruct the winner. The sourced
/// share also stops standing where the unknown list didn't arrive
/// whole: its denominator is defined terms plus the unknowns the
/// parser kept, so a missing heading printed a perfect score for a
/// day nobody measured. The record shape moved with it
/// ([`RECORD_VERSION`] 8) for the attribution field, absent from an
/// older record.
///
/// `v13` (`#3464 daily-repair-pass`) changes what counts as repaired.
/// Grammar and marks stand in the claim subsequence beside the
/// content, and hedges, quantities, units and meaning-bearing marks
/// answer as counts beside negations and numbers, so a rewrite that
/// weakened or widened a claim behind an honest gloss leaves the
/// draft standing where `v12` filed it repaired. No field moves, so
/// the record shape and export schema stay put.
///
/// `v14` (`#3457`) finishes the attribution `v12` started, because
/// `messages_api` isn't a provider. A winner carries its dialect
/// beside the backend and model, so an Anthropic primary and a
/// Vertex fallback serving the same Claude model — a plausible
/// failover pair, not an exotic one — stop pooling seamlessly
/// under one name, and every backend spells its slug the
/// configuration's way whether it ran alone or inside failover.
/// The identity itself doesn't change shape beyond that: it still
/// carries the summary's winner beside every distinct winner, so
/// mixed runs pool by that pair whatever role or share a fallback
/// held, and the caveats now say exactly that instead of claiming
/// a comparability the normalisation never had. A quiet run that
/// only extracted pending replies says so in its identity, since
/// a bare provider there drew a series break over rates that don't
/// exist. The record shape moved with it ([`RECORD_VERSION`] 9),
/// which is also what keeps a shape-8 winner — no dialect, and a
/// slug that depends on the configuration it ran in — from pooling
/// with a measured one even where the backend never had a dialect
/// to lose.
///
/// `v15` (`#3463 glossary-reference-classes`) brings the reference
/// claim down to the mechanism the shapes actually have, and the
/// shapes move to `shown-reference-shapes/v4` with it. `v11`'s rules
/// recognised mainly the neighbours their corpus carried: counts
/// joined by ordinary conjunctions still invented labels, common
/// plurals such as `schemas` and `APIs` didn't read as plurals, a
/// verb lost its cue to a noun subject or an adverb, and a React
/// declaration leaked its colours while lowercase prose after a
/// colour could swallow an issue. A plural head now refuses a plain
/// digit in every position, plurals answer to spelling, verb cues
/// survive a plural subject, negation and adverbs, partitives take
/// a counted or spelled whole, a stylesheet value answers to CSS's
/// own closed vocabulary and arity, and an unlisted app scheme
/// qualifies by address shape, with a colon in front of an issue
/// reading as a category. Predicate labels, bare imperatives,
/// comma-list issues and the rest stay priced in a seam-aimed corpus
/// rather than closed by a longer list, so the label and bare counts
/// aren't the `v14` counts and no series pools them. No field
/// changes, so the record shape and export schema stay put.
///
/// `v16` (`#3464 daily-repair-pass`) closes the repair families shape
/// and position can close, because `v13`'s list of hedges missed the
/// classes it was told to close and a repair that said bookmarks
/// fail to survive, seemed to survive or grew -5 percent still filed
/// as repaired. The claim's words stay as the draft wrote them apart
/// from case, `-ly` and marks past the gloss's glue answer by shape,
/// a word in front of `to`, beside a number or in front of a colon
/// has to be one the draft or packet held, and conditions, dates,
/// ordinals and plural magnitudes join the listed words, with
/// inflections travelling on the fold. Up to three foreign words,
/// with the grammar the count doesn't charge for, can still change
/// what a claim asserts or add a short one beside an honest gloss,
/// and the gloss can still spend the draft's grammar where it
/// re-supplies a token, so what counts as repaired moved without
/// becoming a judgement of sense. The prompt fingerprint doesn't
/// cover any of this — it holds the summary system prompt alone,
/// which 0.47.9 already named — so this bump is the whole of what
/// keeps the series apart. No field changes, so the record shape,
/// export schema and reference shapes stay put.
/// `v17` (`#3463 glossary-reference-classes`) makes a stylesheet
/// list property earn another colour with a comma, since 0.47.10
/// claimed arity while `background: red #3463` and a shadow's
/// second colour swallowed the issue with no next layer standing
/// there; a CSS-wide keyword ends the value, and a custom property
/// keeps its palette. A question's auxiliary anchors its verb
/// behind one subject token or a determiner and its noun, degree
/// adverbs step aside with the `-ly` ones, and a pronoun whole, a
/// grouped whole, `3 more of` and a conjunction between adjectives
/// join the partitives. A subject that runs longer, a wordier
/// partitive, an issue where a gradient's own colour would go and
/// a rarer keyword stay priced in the corpus rather than parsed.
/// The shapes move to `shown-reference-shapes/v5` with it, so the
/// new counts don't pool with `v16`'s; no field changes, so the
/// record shape and export schema stay put.
/// `v18` (`#3464 daily-repair-pass`) brings the repair claim down
/// to listed words and immediate adjacency, because 0.47.11 called
/// conditions and dates genuinely closed while `as long as`, `on
/// Fri` and `at midnight` walked past, and its residual gave three
/// foreign words three powers where one word can deny a claim. The
/// unambiguous condition words, date abbreviations and times of day,
/// a quantity's closers, a determiner in front of a number and a
/// spaced sign now refuse; an inversion, a date spelled some other
/// way, open quantifiers, a qualifier one noun away that nobody
/// listed and outright denial stay priced in tests. What counts as
/// repaired moved again, so this bump keeps the series apart, and
/// it's still the whole of what does; no field changes.
/// `v19` (`#3463 glossary-reference-classes`) closes the small sets
/// the reference rules had sampled — the determiners behind a
/// question's auxiliary, the pronoun wholes, `or` in an adjective
/// list, and a letter hex in a declaration, which the hashtag
/// parser counted as a label — while the remainder becomes a
/// property of the reader: an issue is missed wherever the code
/// still sees an unfilled colour slot, a colour leaks wherever no
/// readable declaration claims it, and a label goes either way
/// wherever the bounded rules can reach a plural or can't find an
/// anchor. The shapes move to `shown-reference-shapes/v6` with it;
/// no field changes.
/// `v20` (`#3464 daily-repair-pass`) states the repair allowance as
/// the property it is, because every enumeration of its powers
/// stopped short of the next ordinary word: up to three foreign
/// content words, with the grammar the count doesn't charge for, can
/// change what a claim asserts, its quantity included wherever the
/// listed words and immediate position don't reach, or stand a short
/// claim beside it. Numbers come down to the system the code holds
/// in the same pass — digits plus the spelled numbers through
/// quadrillion, `zeroth` and `dozenth` now refusing — which is the
/// one place what counts as repaired actually moved, and why the
/// series splits rather than the caveat alone changing. No field
/// changes.
pub const EXTRACTOR: &str = "shown-glossary-terms-plus-reported-unknowns/v20";
/// The aggregate export's own schema name (`#3457`). A report
/// generator refuses a schema it doesn't know rather than formatting
/// counts whose meaning moved under it. `v2` is the drafts too large
/// to check (`#3464 daily-repair-pass`): the Python formatter requires
/// the new key the way it requires every other count, so a `v1` export
/// meets the regenerate message rather than a missing-key complaint or
/// a quiet zero where a budget refused work. `v3` (`#3457`) replaces
/// the identity's configured model with who actually answered and
/// gives a WTF? row its backend, so a formatter that still read a
/// model string would draw the old claim over new numbers. `v4`
/// (`#3457`) gives a winner its dialect, a WTF? row the same, and a
/// quiet identity the fact that pending extraction was all it
/// spent; a formatter that dropped any of those would call Vertex
/// by the slug alone and draw a break over a quiet series. The
/// reference shapes don't move here, since nothing about what a
/// label is changed.
pub const EXPORT_SCHEMA: &str = "understanding-export/v4";
/// The zone a report day belongs to, the daily page's own.
pub const REPORT_TIMEZONE: &str = "America/New_York";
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
/// The statuses partition `checked`, and two counts stand beside them
/// because neither reached the check: the terms the parser cut, and
/// the drafts too large to check at all. Unattempted covers the
/// budgets that kept a checked term's work from running — the learning
/// cap and the repair packet — because neither says the term has no
/// definition, and folding one into dangling would make a busy day
/// read as a less understood one. An oversized draft was never scanned,
/// so it holds no terms for that count to speak for, which is how a
/// draft between the repair bound and the metric's own used to read as
/// a quiet day. Unglossed is its own count for the mirror reason: a
/// definition stands and the reader still met the term bare.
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
    /// Drafts the check stopped at its length bound: zero or one a
    /// record, summed in an aggregate. Nothing scans one to learn this,
    /// since the receipt already records the skip and its reason.
    /// Absent from an older record, whose silence the record shape
    /// keeps out of this series rather than pooling as a zero.
    #[serde(default)]
    pub drafts_too_large_to_check: usize,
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

/// Definition requests still waiting when a run finished (`#3457`),
/// counted rather than named. This is a snapshot of standing work,
/// never a flow: a roll-up takes each channel's latest run, because
/// summing seven snapshots would count one waiting term seven times
/// and read patience as a growing backlog. A legacy prose question
/// an older build left standing counts as one batch beside the
/// envelope batches, since the coding agent owes it an answer too.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnansweredDefinitionRequests {
    /// Batches standing, a legacy prose question included.
    pub batches: usize,
    /// Terms still unanswered across those batches.
    pub terms: usize,
    /// Terms whose request hadn't reached the channel yet, which is
    /// this server's backlog rather than the coding agent's silence.
    pub terms_not_posted: usize,
}

/// Who answered every model call one Daily run spent, by role
/// (`#3457 understanding-metric-report`).
///
/// One model field couldn't be honest even where it held a real
/// winner. Chunks, the merge and the repair can each land on a
/// different backend as cooldowns expire mid-run, learning lookups
/// shape what counts as dangling, and pending replies run before the
/// fetch and can teach the warm-up a definition. The unknown list
/// comes from the summary call alone, so that winner is the headline
/// — but the rest stand beside it rather than being averaged into it.
/// A call every backend failed has no winner, and a role that never
/// ran is empty, so neither borrows the configured model's name.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RunAttribution {
    /// The call that wrote the final draft: the single summary, or
    /// the merge where the day chunked. Absent where no summary stood.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<crate::summarize::CallWinner>,
    /// Each chunk call, in order, where the day chunked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chunks: Vec<crate::summarize::CallWinner>,
    /// The one repair call, where it answered. A rejected rewrite
    /// still names who wrote it; a call that failed everywhere and a
    /// repair nobody planned both leave this absent, and the repair
    /// counts beside it say which.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair: Option<crate::summarize::CallWinner>,
    /// Learning lookups after the summary, a scope retry included as
    /// the call it was.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lookups: Vec<crate::summarize::CallWinner>,
    /// Pending reply and prose extraction before the fetch, which is
    /// why a quiet day can still carry attribution.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<crate::summarize::CallWinner>,
}

impl RunAttribution {
    /// The form a series identity carries (`#3457`): the summary
    /// call's winner, beside every distinct winner the run's calls
    /// had. Exact roles stay on the record. An identity that carried
    /// them whole would split a series by which phases happened to
    /// run — a day that needed no repair isn't a different ruler from
    /// a day the same provider repaired — while this form still
    /// splits wherever a fallback answered anything, and wherever
    /// the summary itself changed hands.
    ///
    /// What it doesn't do is tell mixed runs apart by role or by
    /// share, and every reader-facing claim has to stop where the
    /// mechanism does. Chunks on a fallback beside lookups on the
    /// primary, the same two the other way round, a fallback repair
    /// alone, a fallback extracting one pending reply, and one
    /// fallback chunk of four beside three of four are one identity
    /// here, provided the summary winner and the winner set match.
    /// A role-aware form that didn't also split a busy day from a
    /// plain one would need a subtler rule than this one invites,
    /// and the record keeps the exact roles either way, so the
    /// caveats name the pooling rather than the identity pretending
    /// to more than it holds. The one role the identity does keep is
    /// pending extraction standing alone, because a quiet run has
    /// no summary and no rates, and a bare provider there read as a
    /// series somebody measured.
    #[must_use]
    pub fn normalized(&self) -> AttributionIdentity {
        let mut winners: BTreeSet<crate::summarize::CallWinner> = BTreeSet::new();
        winners.extend(self.summary.iter().map(|held| held.normalized()));
        winners.extend(self.chunks.iter().map(|held| held.normalized()));
        winners.extend(self.repair.iter().map(|held| held.normalized()));
        winners.extend(self.lookups.iter().map(|held| held.normalized()));
        winners.extend(self.pending.iter().map(|held| held.normalized()));
        AttributionIdentity {
            summary: self.summary.as_ref().map(|held| held.normalized()),
            winners: winners.into_iter().collect(),
            pending_only: self.summary.is_none()
                && self.chunks.is_empty()
                && self.repair.is_none()
                && self.lookups.is_empty()
                && !self.pending.is_empty(),
        }
    }

    /// Whether no call in the run answered at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.summary.is_none()
            && self.chunks.is_empty()
            && self.repair.is_none()
            && self.lookups.is_empty()
            && self.pending.is_empty()
    }

    /// The attribution in a reader's words. One provider answering
    /// a summary and everything around it reads as that provider
    /// alone; a mixed run names each role, because that's the case
    /// a single name would lie about, and a run with no summary
    /// names its roles too. A quiet day that only extracted a
    /// pending reply is `pending gemini_api/model-b`, never a bare
    /// provider standing where a measured series would.
    #[must_use]
    pub fn label(&self) -> String {
        let distinct = |held: &[crate::summarize::CallWinner]| {
            held.iter()
                .map(|held| held.normalized())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
        };
        let held = Self {
            summary: self.summary.as_ref().map(|held| held.normalized()),
            chunks: distinct(&self.chunks),
            repair: self.repair.as_ref().map(|held| held.normalized()),
            lookups: distinct(&self.lookups),
            pending: distinct(&self.pending),
        };
        let mut everyone: Vec<&crate::summarize::CallWinner> = Vec::new();
        everyone.extend(held.summary.iter());
        everyone.extend(&held.chunks);
        everyone.extend(held.repair.iter());
        everyone.extend(&held.lookups);
        everyone.extend(&held.pending);
        let distinct: BTreeSet<&crate::summarize::CallWinner> = everyone.into_iter().collect();
        match (distinct.len(), held.summary.is_some()) {
            (0, _) => "no model answered".to_owned(),
            (1, true) => distinct.into_iter().next().expect("one winner").label(),
            _ => {
                let many = |winners: &[crate::summarize::CallWinner]| {
                    winners
                        .iter()
                        .map(crate::summarize::CallWinner::label)
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                let mut parts = Vec::new();
                if let Some(winner) = &held.summary {
                    parts.push(format!("summary {}", winner.label()));
                }
                if !held.chunks.is_empty() {
                    parts.push(format!("chunks {}", many(&held.chunks)));
                }
                if let Some(winner) = &held.repair {
                    parts.push(format!("repair {}", winner.label()));
                }
                if !held.lookups.is_empty() {
                    parts.push(format!("lookups {}", many(&held.lookups)));
                }
                if !held.pending.is_empty() {
                    parts.push(format!("pending {}", many(&held.pending)));
                }
                parts.join(" · ")
            }
        }
    }
}

/// A run's attribution as a series identity carries it: who wrote
/// the summary, and every provider that answered anything in the run.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AttributionIdentity {
    /// The summary call's winner, absent where no summary stood.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<crate::summarize::CallWinner>,
    /// Every distinct winner across summary, chunks, repair, lookups
    /// and pending extraction, sorted. A fallback answering any one
    /// of those calls appears here and breaks the series. Which role
    /// it held, and how much of that role, aren't here at all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub winners: Vec<crate::summarize::CallWinner>,
    /// Pending extraction was the only work that answered, so no
    /// summary stood and the series holds no rates for a break to
    /// stand over (`#3457`). The one role this form keeps.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending_only: bool,
}

impl AttributionIdentity {
    /// The identity in a reader's words, saying no more than it
    /// holds: a mixed label names the summary's winner and the set,
    /// because which role a fallback held isn't in this form.
    #[must_use]
    pub fn label(&self) -> String {
        let everyone = self
            .winners
            .iter()
            .map(crate::summarize::CallWinner::label)
            .collect::<Vec<_>>()
            .join(", ");
        match (self.winners.len(), &self.summary, self.pending_only) {
            (0, _, _) => "no model answered".to_owned(),
            (1, _, true) => format!("pending {everyone}"),
            (_, _, true) => format!("pending mixed ({everyone})"),
            (1, Some(_), _) => everyone,
            (_, Some(winner), _) => {
                format!("summary {} · mixed ({everyone})", winner.label())
            }
            // Daily doesn't write this shape — the calls that need a
            // summary don't run without one — and a record that held
            // it anyway still shouldn't read as a measured series.
            (1, None, _) => format!("no summary · {everyone}"),
            (_, None, _) => format!("no summary · mixed ({everyone})"),
        }
    }
}

/// A record's attribution in a reader's words, older records
/// included. A record an older build wrote holds the configured
/// first backend's model and nothing from which anybody could
/// reconstruct the winner, so it reads as unattributed beside that
/// name rather than as a measured run under it.
#[must_use]
pub fn attribution_label(attribution: Option<&RunAttribution>, configured_model: &str) -> String {
    match attribution {
        Some(held) => held.label(),
        None if configured_model.is_empty() => "unattributed (no model named)".to_owned(),
        None => format!("unattributed (configured {configured_model})"),
    }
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
    /// Who answered each model call, by role (`#3457`). Absent only
    /// from a caller that didn't capture it, which the record then
    /// says plainly rather than naming a configured model.
    pub attribution: Option<RunAttribution>,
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
    /// The configured fetch bound (`daily_max_messages`), where the
    /// caller knows it. A bound change moves what a truncated day
    /// can show, so the series identity carries it (`#3457`).
    pub daily_max_messages: Option<usize>,
    /// Cited messages standing in the summary.
    pub cited_messages: usize,
    /// Their ids, so the metric itself can say how many reach a
    /// shown unread message. Ids stay in this call; the record
    /// keeps counts alone.
    pub cited_ids: Vec<String>,
    /// Distinct citation ids the draft wrote, before the packet
    /// dropped invented, outside and owner citations. The draft's
    /// count, never the repair's, because a repair only ever sees
    /// the cleaned draft and would flatter every day it touched.
    /// Absent where no summary stood.
    pub citations_attempted: Option<usize>,
    /// Definition requests standing when the run finished.
    pub unanswered_definition_requests: Option<UnansweredDefinitionRequests>,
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
    /// Summary terms with sourced definition on file.
    pub summary_terms_with_sourced_definition: usize,
    /// Cited messages standing in the summary, read ones included:
    /// Daily covers a period whole, so this alone can't say whether
    /// the summary still indexes what the reader hasn't read.
    pub cited_messages: usize,
    /// Distinct citation ids the draft wrote (`#3457`). Absent from
    /// an older record, and absent stays absent in a roll-up that
    /// holds one, because a partial sum would read as a whole week.
    #[serde(default)]
    pub citations_attempted: Option<usize>,
    /// Standing citations that reach a shown unread message. Shown
    /// matters: Daily may cite a period message a discarded chunk
    /// held, and counting that against the shown unread denominator
    /// could put the share past one.
    #[serde(default)]
    pub cited_shown_unread_messages: Option<usize>,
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
    /// Sourced summary terms/summary terms, where the unknown list
    /// arrived whole and every summary was scanned. The term set is
    /// defined terms plus the unknowns the parser kept, so a capped
    /// list drops unknowns from the denominator and a missing heading
    /// leaves defined terms alone in it: the rate would improve
    /// precisely where measurement failed (`#3457`).
    pub sourced_of_summary_terms: Option<f64>,
    /// Reviewed grounded/grounded (`#3457`): the reviewed share, so
    /// a week that grounds more by trusting more learned rows says
    /// so beside the grounded rate.
    #[serde(default)]
    pub reviewed_of_grounded: Option<f64>,
    /// Cited shown unread/shown unread. The counter-measure for a
    /// summary that stops indexing the reader's unread news.
    #[serde(default)]
    pub cited_shown_unread_of_shown_unread: Option<f64>,
    /// Citations standing/citations the draft attempted. The packet
    /// drops invented, outside and owner citations alike, so the
    /// remainder didn't stand rather than all of it being invented.
    #[serde(default)]
    pub citations_standing_of_attempted: Option<f64>,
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
    /// Whether the warm-up the model saw carried this term (`#3457`),
    /// so the drill-down can tell a term the warm-up never reached
    /// from one it reached and couldn't save. Absent from an older
    /// record, which didn't say.
    #[serde(default)]
    pub in_warmup: Option<bool>,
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
    /// The summary call's model, where one answered and named it.
    /// Kept for a reader of the old shape; [`Self::attribution`] is
    /// the fact, and a record without one holds the configured model
    /// an older build stamped instead.
    pub model: String,
    /// Who answered every model call, by role (`#3457`). Absent from
    /// a record an older build wrote, which is unattributed rather
    /// than measured under the name above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<RunAttribution>,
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
    /// Reference shapes in the shown bodies, counted. Labels outside
    /// the kept register, addresses carried whole, bare issue
    /// and short references, and closed-list deictic phrases; see
    /// [`crate::glossary_references`] for what each shape doesn't claim.
    #[serde(default)]
    pub references: crate::glossary_references::ReferenceCounts,
    /// The fetch bound this run was configured with (`#3457`), absent
    /// from an older record.
    #[serde(default)]
    pub daily_max_messages: Option<usize>,
    /// Definition requests standing when the run finished. Absent
    /// from an older record, which is no data rather than nobody
    /// waiting.
    #[serde(default)]
    pub unanswered_definition_requests: Option<UnansweredDefinitionRequests>,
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

/// Every rate a record or one population carries, from summed counts
/// alone. `reported` gates the language rates and the sourced
/// share alike, because a capped or missing unknown list can't say
/// what the model understood and shrinks the summary's own term set
/// to what the glossary already defines (`#3457`); citations were
/// measured either way and keep theirs. A summary past the repair
/// bound wasn't scanned at all, so `summary_measured` takes the
/// sourced share away rather than letting a partial denominator
/// stand for the population.
fn rates(d: &Denominators, v: &Views, reported: bool, summary_measured: bool) -> Rates {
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
        sourced_of_summary_terms: (reported && summary_measured)
            .then(|| {
                rate(
                    v.summary_terms_with_sourced_definition,
                    d.summary_terms,
                    1.0,
                )
            })
            .flatten(),
        reviewed_of_grounded: reported
            .then(|| rate(v.grounded_reviewed, v.grounded, 1.0))
            .flatten(),
        cited_shown_unread_of_shown_unread: v
            .cited_shown_unread_messages
            .and_then(|cited| rate(cited, d.shown_unread, 1.0)),
        citations_standing_of_attempted: v
            .citations_attempted
            .and_then(|attempted| rate(v.cited_messages, attempted, 1.0)),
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
        citations_attempted: facts.citations_attempted,
        // Distinct standing citations reaching a body the model was
        // shown and the reader hadn't settled (`#3457`). The shown
        // entries decide it, because only they know which bodies
        // survived the chunks and what their read state was.
        cited_shown_unread_messages: facts.citations_attempted.map(|_| {
            let unread: BTreeSet<&str> = facts
                .shown
                .iter()
                .filter(|entry| !entry.configured_owner && !entry.settled)
                .map(|entry| entry.id.as_str())
                .collect();
            facts
                .cited_ids
                .iter()
                .map(String::as_str)
                .filter(|id| unread.contains(id))
                .collect::<BTreeSet<_>>()
                .len()
        }),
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
            in_warmup: Some(in_warmup.contains(norm)),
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
    // summary can't change them. Labels in the kept register stay
    // with the candidates, which already carry their status, and a
    // cut body keeps its flag so the extractor can drop the token
    // nobody saw whole.
    let known: BTreeSet<String> = definitions
        .keys()
        .cloned()
        .chain(unknowns.values().map(|term| normalize(term)))
        .collect();
    let bodies: Vec<(&str, bool)> = facts
        .shown
        .iter()
        .map(|entry| (entry.body.as_str(), entry.cut))
        .collect();
    let references = crate::glossary_references::reference_shapes(&bodies, &known).counts();
    let reported = facts.unknowns_reported;
    UnderstandingRecord {
        v: RECORD_VERSION,
        extractor: EXTRACTOR.into(),
        channel: facts.channel.clone(),
        period: facts.period,
        outcome: facts.outcome.clone(),
        model: facts
            .attribution
            .as_ref()
            .and_then(|held| held.summary.as_ref())
            .and_then(|winner| winner.model.clone())
            .unwrap_or_default(),
        attribution: facts.attribution.clone(),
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
        daily_max_messages: facts.daily_max_messages,
        unanswered_definition_requests: facts.unanswered_definition_requests,
        rates: rates(
            &denominators,
            &views,
            reported && !facts.unknowns_capped,
            !summary_past_bound,
        ),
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
            "direct_reference_paths_hashes_and_mentions",
            "emoji_and_noun_form_short_references",
            "deictic_antecedent_resolution",
            "ordinary_pronouns_and_demonstratives",
            "model_proposed_dependencies",
            "reference_shape_live_precision",
            "thread_replies_cache_never_held",
        ]
        .iter()
        .copied()
        .chain(summary_past_bound.then_some("summary_terms_past_the_repair_bound"))
        // The label count checks the unknowns the parser kept, so a
        // capped or missing list may hold labels the count calls
        // outside the kept register (`#3463`).
        .chain(
            (facts.unknowns_capped || (facts.outcome == "summarised" && !reported))
                .then_some("labels_in_the_cut_or_missing_unknown_list"),
        )
        .map(Into::into)
        .collect(),
        candidates,
    }
}

/// What makes two runs comparable at all (`#3457
/// understanding-metric-report`).
///
/// The extractor alone wasn't enough, and pooling on it was the trap
/// this phase exists to close: a model change, a prompt change, a
/// new reference extractor or a moved cap all changed what a rate
/// meant while the extractor name stood still, and the old aggregate
/// listed the models it had pooled as though naming them made the
/// sum honest. Every field here therefore splits the series. The
/// model field this replaced was the configured first backend's,
/// though, so a week a fallback wrote whole pooled seamlessly under
/// the primary's name; the identity carries each role's actual
/// winners now, and a record too old to hold them is unattributed
/// rather than equal to a measured one. The
/// warm-up fingerprint deliberately doesn't, because the warm-up's
/// content is supposed to move as the glossary learns — that's the
/// improvement the metric is watching for, not a change in the
/// ruler. Channel composition doesn't split it either: the export
/// carries a channel count, and a deployment that enables a channel
/// mid-window changes what the aggregate covers, which the caveats
/// say out loud rather than a hash of private ids pretending to
/// solve it.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SeriesIdentity {
    /// Candidate extractor and grounding rules.
    pub extractor: String,
    /// Record shape version, beside the extractor because a shape
    /// can move where a name doesn't.
    pub record_version: u32,
    /// Who wrote the summary and every provider that answered
    /// anything in the run (`#3457`), which is all of it: mixed runs
    /// pool by that pair whatever role or share a fallback held.
    /// Absent where the records predate attribution, and those never
    /// pool with a measured run however the configured name reads.
    /// The backend and its dialect ride beside the model, so the
    /// same model name served through a different harness, or
    /// through Vertex rather than Anthropic, splits too.
    pub attribution: Option<AttributionIdentity>,
    /// The configured model an older build stamped, kept only where
    /// no attribution stands. It splits unattributed series by what
    /// was configured without claiming anybody answered.
    pub configured_model: String,
    /// System-prompt fingerprint; zero where no model ran.
    pub prompt_fingerprint: u64,
    /// Reference-shape extractor; empty where shapes went unmeasured.
    pub reference_extractor: String,
    /// Configured learning cap. It decides how much of a busy day
    /// reads capped rather than dangling.
    pub glossary_cap: usize,
    /// Configured fetch bound, absent from an older record.
    pub daily_max_messages: Option<usize>,
}

/// Which runs inside one series may share a denominator (`#3457`).
///
/// Quiet and busy days stay apart, and so do the ways a summarised
/// day can fail to measure itself. A truncated day showed the newest
/// messages of a longer period, a merge reported unknowns for chunks
/// it never read whole, and a capped or missing unknown list can't
/// say what the model understood at all — pooling any of those with
/// a whole, reported day would let the shape of the week masquerade
/// as the language getting better. There is no pooled headline
/// anywhere in the export for the same reason.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Population {
    /// `summarised`, `empty`, `quiet_unproven`, or `other` for a
    /// record this build doesn't know the outcome of.
    pub outcome: String,
    /// A fetch or chunk bound cut the period.
    pub truncated: bool,
    /// `reported`, `capped` or `unreported` for a summary;
    /// `not_applicable` where no model answered.
    pub measurement: String,
    /// `summary` or `merge` where a summary stood, else empty.
    pub unknowns_source: String,
}

/// One population's summed counts and the rates this module computed
/// from them. A report generator formats these and recomputes
/// nothing, which the shared fixtures pin in both languages.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PopulationAggregate {
    /// Which runs these are.
    pub population: Population,
    /// Records.
    pub records: usize,
    /// Distinct channels, counted and never named.
    pub channels: usize,
    /// Earliest period end in the population.
    pub first_period_end_ms: i64,
    /// Latest period end.
    pub last_period_end_ms: i64,
    /// Records whose standing summary came from the repair pass.
    pub repaired_records: usize,
    /// Records whose summary past the repair bound went unscanned,
    /// which is why a sourced share may be absent beside counts.
    pub summary_terms_unmeasured_records: usize,
    /// The draft checks, summed.
    pub repair: RepairCounts,
    /// Reference shapes, summed where an extractor counted them.
    /// Distinct counts stay record-distinct, as candidates do, since
    /// an aggregate holds no names.
    pub references: crate::glossary_references::ReferenceCounts,
    /// Unmeasured views, unioned.
    pub not_measured: Vec<String>,
    /// Lost gap total, in milliseconds.
    pub gap_ms: i64,
    /// Denominators, summed. Never an average of daily percentages.
    pub denominators: Denominators,
    /// Views, summed over exactly the same records.
    pub views: Views,
    /// Rates from the sums above.
    pub rates: Rates,
}

/// One comparable series: an identity and its populations, kept
/// apart inside it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Series {
    /// What these runs share.
    pub identity: SeriesIdentity,
    /// Earliest period end across its populations.
    pub first_period_end_ms: i64,
    /// Latest period end.
    pub last_period_end_ms: i64,
    /// Populations in reading order.
    pub populations: Vec<PopulationAggregate>,
}

fn identity_of(record: &UnderstandingRecord) -> SeriesIdentity {
    SeriesIdentity {
        extractor: record.extractor.clone(),
        record_version: record.v,
        attribution: record.attribution.as_ref().map(RunAttribution::normalized),
        configured_model: if record.attribution.is_some() {
            String::new()
        } else {
            record.model.clone()
        },
        prompt_fingerprint: record.prompt_fingerprint,
        reference_extractor: record.reference_extractor.clone(),
        glossary_cap: record.views.glossary_cap,
        daily_max_messages: record.daily_max_messages,
    }
}

pub(crate) fn population_of(record: &UnderstandingRecord) -> Population {
    let outcome = match record.outcome.as_str() {
        "summarised" | "empty" | "quiet_unproven" => record.outcome.clone(),
        _ => "other".to_owned(),
    };
    let summarised = outcome == "summarised";
    Population {
        measurement: if !summarised {
            "not_applicable".to_owned()
        } else if record.unknowns_capped {
            "capped".to_owned()
        } else if record.unknowns_reported {
            "reported".to_owned()
        } else {
            "unreported".to_owned()
        },
        unknowns_source: if !summarised {
            String::new()
        } else {
            match record.unknowns_source.as_str() {
                "summary" | "merge" => record.unknowns_source.clone(),
                _ => "other".to_owned(),
            }
        },
        outcome,
        truncated: record.truncated,
    }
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

/// Sum a count every record must have measured. One absent record
/// makes the population's count absent, because a partial sum
/// wearing a whole population's name is worse than no number.
fn add_measured(into: &mut Option<usize>, value: Option<usize>, first: bool) {
    *into = match (*into, value, first) {
        (_, held, true) => held,
        (Some(total), Some(held), false) => Some(total + held),
        _ => None,
    };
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
    add_measured(
        &mut into.recurring.redefined_or_ambiguous,
        v.recurring.redefined_or_ambiguous,
        first,
    );
    into.summary_terms_with_sourced_definition += v.summary_terms_with_sourced_definition;
    into.cited_messages += v.cited_messages;
    add_measured(&mut into.citations_attempted, v.citations_attempted, first);
    add_measured(
        &mut into.cited_shown_unread_messages,
        v.cited_shown_unread_messages,
        first,
    );
}

fn aggregate_population(
    population: Population,
    records: &[UnderstandingRecord],
) -> PopulationAggregate {
    let mut out = PopulationAggregate {
        population,
        first_period_end_ms: i64::MAX,
        last_period_end_ms: i64::MIN,
        ..PopulationAggregate::default()
    };
    let (mut channels, mut not_measured) = (BTreeSet::new(), BTreeSet::new());
    for (index, record) in records.iter().enumerate() {
        out.records += 1;
        channels.insert(record.channel.clone());
        out.first_period_end_ms = out.first_period_end_ms.min(record.period.1);
        out.last_period_end_ms = out.last_period_end_ms.max(record.period.1);
        out.gap_ms += record.gap_ms;
        if record.summary_pass == "repaired" {
            out.repaired_records += 1;
        }
        if record
            .not_measured
            .iter()
            .any(|held| held == "summary_terms_past_the_repair_bound")
        {
            out.summary_terms_unmeasured_records += 1;
        }
        out.repair.checked += record.repair.checked;
        out.repair.grounded += record.repair.grounded;
        out.repair.repaired += record.repair.repaired;
        out.repair.dangling += record.repair.dangling;
        out.repair.unattempted += record.repair.unattempted;
        out.repair.ineligible += record.repair.ineligible;
        out.repair.unglossed += record.repair.unglossed;
        out.repair.unknown_terms_cut_by_parser += record.repair.unknown_terms_cut_by_parser;
        out.repair.drafts_too_large_to_check += record.repair.drafts_too_large_to_check;
        out.repair.logical_model_calls += record.repair.logical_model_calls;
        not_measured.extend(record.not_measured.clone());
        if !record.reference_extractor.is_empty() {
            out.references.add(record.references);
        }
        add_denominators(&mut out.denominators, &record.denominators);
        add_views(&mut out.views, &record.views, index == 0);
    }
    if records.is_empty() {
        out.first_period_end_ms = 0;
        out.last_period_end_ms = 0;
    }
    out.channels = channels.len();
    out.not_measured = not_measured.into_iter().collect();
    out.rates = rates(
        &out.denominators,
        &out.views,
        out.population.measurement == "reported",
        out.summary_terms_unmeasured_records == 0,
    );
    out
}

fn population_order(population: &Population) -> (u8, bool, u8, String) {
    let outcome = match population.outcome.as_str() {
        "summarised" => 0,
        "empty" => 1,
        "quiet_unproven" => 2,
        _ => 3,
    };
    let measurement = match population.measurement.as_str() {
        "reported" => 0,
        "capped" => 1,
        "unreported" => 2,
        _ => 3,
    };
    (
        outcome,
        population.truncated,
        measurement,
        population.unknowns_source.clone(),
    )
}

/// Group records into comparable series and, inside each, the
/// populations that may share a denominator (`#3457`). Series read
/// in the order they first appear, so a version or model change
/// stands where it happened rather than where its name sorts.
#[must_use]
pub fn series_of(records: &[UnderstandingRecord]) -> Vec<Series> {
    let mut groups: BTreeMap<SeriesIdentity, BTreeMap<Population, Vec<UnderstandingRecord>>> =
        BTreeMap::new();
    for record in records {
        groups
            .entry(identity_of(record))
            .or_default()
            .entry(population_of(record))
            .or_default()
            .push(record.clone());
    }
    let mut series: Vec<Series> = groups
        .into_iter()
        .map(|(identity, populations)| {
            let mut populations: Vec<PopulationAggregate> = populations
                .into_iter()
                .map(|(population, held)| aggregate_population(population, &held))
                .collect();
            populations.sort_by_key(|held| population_order(&held.population));
            Series {
                first_period_end_ms: populations
                    .iter()
                    .map(|held| held.first_period_end_ms)
                    .min()
                    .unwrap_or(0),
                last_period_end_ms: populations
                    .iter()
                    .map(|held| held.last_period_end_ms)
                    .max()
                    .unwrap_or(0),
                identity,
                populations,
            }
        })
        .collect();
    series.sort_by(|a, b| {
        a.first_period_end_ms
            .cmp(&b.first_period_end_ms)
            .then_with(|| a.identity.cmp(&b.identity))
    });
    series
}

/// One report day. A day no run ended on is `no_data` with no
/// series at all, because a zero there would read as a quiet day
/// somebody measured.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DayExport {
    /// ET calendar day, `YYYY-MM-DD`, by period end.
    pub day: String,
    /// `data` or `no_data`.
    pub status: String,
    /// Records ending that day.
    pub records: usize,
    /// That day's series, unpooled.
    pub series: Vec<Series>,
}

/// Logged reader WTF? presses under one engine and winner (`#3457`).
///
/// From `wtf-engine-7` a model row holds only the presses that
/// reached a model and got an answer from it, so its miss share is
/// conditional on reaching the model at all. Hits settled before a
/// model call, no-evidence misses, unattempted presses, early
/// errors and calls every backend failed — a scope retry included —
/// stand together in the row where no model answered, rather than
/// being assigned to whichever model a neighbouring press used. A
/// reviewed or learned hit the model discovered keeps its winner
/// instead, because that press did reach the model. That makes each
/// row honest about the presses in it and useless as a whole-week
/// hit rate, which is exactly why the export offers no pooled one
/// and the caveats say what the rows condition on. A scope retry's
/// press stands under the winner its outcome rests on; the private
/// log line keeps the first attempt's. An engine-6 row keeps the
/// winner that build filed, a retry that failed everywhere
/// included, since its lines can't tell that case apart.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WtfSeries {
    /// Lookup engine tag.
    pub engine: String,
    /// Backend that answered, in the one spelling readers compare,
    /// absent where none did and absent from every line that
    /// predates attribution, whose model is the configured one.
    pub backend: Option<String>,
    /// Wire dialect it spoke, where its backend has one. An older
    /// `messages_api` line has none to give, so its row keeps apart
    /// from a known Anthropic or Vertex one.
    pub dialect: Option<String>,
    /// Model that answered, where its backend named one.
    pub model: Option<String>,
    /// Logged reader presses.
    pub presses: usize,
    /// Presses a definition answered.
    pub hits: usize,
    /// Presses that came back a named miss.
    pub misses: usize,
    /// Presses infrastructure failed.
    pub errors: usize,
    /// Presses a budget kept from running, which aren't misses.
    pub unattempted: usize,
    /// Outcomes this build doesn't classify.
    pub other: usize,
    /// Every outcome, counted exactly.
    pub outcomes: BTreeMap<String, usize>,
    /// Misses/presses in this row alone.
    pub misses_of_presses: Option<f64>,
}

/// What the lookup log can say about WTF? in the window.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WtfExport {
    /// `logged_only` where reader presses stand, else `no_data`.
    /// Never a measured zero: logging can be off, a day file can
    /// reach its cap, and this export reads files alone.
    pub status: String,
    /// Reader presses by engine and winner.
    pub series: Vec<WtfSeries>,
    /// Log lines from before the log said who asked, which can't be
    /// told from Daily's own lookups and so count as neither.
    pub unclassified_records: usize,
    /// Daily's unattended lookups, excluded from the presses.
    pub daily_lookup_records: usize,
    /// Operator probes, excluded the same way.
    pub probe_records: usize,
    /// Lines that didn't parse, plus instants that didn't.
    pub torn_lines: usize,
}

/// Definition requests standing at the window's end, as far as the
/// records can say.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UnansweredExport {
    /// `measured`, `partial` where some channel's latest run
    /// predates the snapshot, or `no_data`.
    pub status: String,
    /// Channels whose latest run carried a snapshot.
    pub channels_measured: usize,
    /// Channels whose latest run didn't.
    pub channels_unmeasured: usize,
    /// Batches standing across the measured channels.
    pub batches: usize,
    /// Terms still unanswered.
    pub terms: usize,
    /// Terms whose request hadn't reached the channel yet.
    pub terms_not_posted: usize,
    /// Latest period end among the snapshots used.
    pub latest_period_end_ms: Option<i64>,
}

/// The aggregate that may leave the deployment (`#3457`): counts,
/// rates, denominators, reasons and versions, with no channel id,
/// term or message text anywhere in it. `scripts/gate_stats.py`
/// formats this and learns nothing about what dangling means.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UnderstandingExport {
    /// [`EXPORT_SCHEMA`].
    pub schema: String,
    /// Zone the days belong to.
    pub timezone: String,
    /// First ET day in the window.
    pub first_day: String,
    /// Last ET day, which the daily page checks against its own.
    pub last_day: String,
    /// Days in the window.
    pub days: u32,
    /// `data` where a Daily record stands in the window, else
    /// `no_data`.
    pub status: String,
    /// Understanding record lines that didn't parse.
    pub torn_lines: usize,
    /// Every day, missing ones included.
    pub daily: Vec<DayExport>,
    /// The window's roll-up, denominators summed inside each
    /// population and nothing pooled across them.
    pub series: Vec<Series>,
    /// Logged WTF? presses and misses.
    pub wtf: WtfExport,
    /// Definition requests still unanswered.
    pub unanswered_definition_requests: UnansweredExport,
    /// What a reader mustn't claim from these numbers, written
    /// here so a formatter doesn't invent its own version.
    pub caveats: Vec<String>,
}

fn eastern() -> jiff::tz::TimeZone {
    jiff::tz::TimeZone::get(REPORT_TIMEZONE).unwrap_or(jiff::tz::TimeZone::UTC)
}

/// The ET calendar day an instant belongs to.
#[must_use]
pub fn report_day(at_ms: i64) -> Option<String> {
    jiff::Timestamp::from_millisecond(at_ms)
        .ok()
        .map(|instant| instant.to_zoned(eastern()).strftime("%Y-%m-%d").to_string())
}

fn window_days(days: u32, last_day: &str) -> Result<Vec<String>, String> {
    if days == 0 || days > 366 {
        return Err("understanding-report: --days must be between 1 and 366".to_owned());
    }
    let last: jiff::civil::Date = last_day
        .parse()
        .map_err(|_| format!("understanding-report: --day {last_day:?} isn't a YYYY-MM-DD day"))?;
    if last.to_string() != last_day {
        return Err(format!(
            "understanding-report: --day {last_day:?} isn't a YYYY-MM-DD day"
        ));
    }
    let mut out = Vec::new();
    for back in (0..i64::from(days)).rev() {
        let day = last
            .checked_sub(jiff::Span::new().days(back))
            .map_err(|_| "understanding-report: that window leaves the calendar".to_owned())?;
        out.push(day.to_string());
    }
    Ok(out)
}

fn records_in(records: &[UnderstandingRecord], days: &[String]) -> Vec<UnderstandingRecord> {
    let wanted: BTreeSet<&str> = days.iter().map(String::as_str).collect();
    records
        .iter()
        .filter(|record| {
            report_day(record.period.1).is_some_and(|day| wanted.contains(day.as_str()))
        })
        .cloned()
        .collect()
}

fn wtf_export(
    lookups: &[crate::glossary_lookup_log::LookupRecord],
    torn: usize,
    days: &[String],
) -> WtfExport {
    let wanted: BTreeSet<&str> = days.iter().map(String::as_str).collect();
    let mut out = WtfExport {
        torn_lines: torn,
        ..WtfExport::default()
    };
    // Engine, backend, dialect, model.
    type RowKey = (String, Option<String>, Option<String>, Option<String>);
    let mut series: BTreeMap<RowKey, WtfSeries> = BTreeMap::new();
    for record in lookups {
        let Ok(instant) = record.ts.parse::<jiff::Timestamp>() else {
            out.torn_lines += 1;
            continue;
        };
        if !report_day(instant.as_millisecond()).is_some_and(|day| wanted.contains(day.as_str())) {
            continue;
        }
        // Who asked decides everything here. Daily files its
        // unattended lookups in this same log through the same
        // resolver, so a line that doesn't say is unclassified
        // rather than a reader's press by default.
        if record.probe.is_some() {
            out.probe_records += 1;
            continue;
        }
        match record.caller.as_deref() {
            Some("daily") => {
                out.daily_lookup_records += 1;
                continue;
            }
            Some("reader") => {}
            _ => {
                out.unclassified_records += 1;
                continue;
            }
        }
        let engine = if record.engine.is_empty() {
            "unknown".to_owned()
        } else {
            record.engine.clone()
        };
        // One spelling on the way in (`#3457`): an older lone
        // backend wrote `messages-api` where failover wrote
        // `messages_api`, and those are one row, still apart from a
        // line that knows its dialect.
        let backend = record
            .backend
            .clone()
            .filter(|held| !held.is_empty())
            .map(|held| crate::summarize::canonical_backend(&held).to_owned());
        let dialect = record
            .dialect
            .clone()
            .filter(|held| !held.trim().is_empty() && backend.is_some());
        let model = record.model.clone().filter(|held| !held.is_empty());
        let row = series
            .entry((
                engine.clone(),
                backend.clone(),
                dialect.clone(),
                model.clone(),
            ))
            .or_insert_with(|| WtfSeries {
                engine,
                backend,
                dialect,
                model,
                ..WtfSeries::default()
            });
        row.presses += 1;
        *row.outcomes.entry(record.outcome.clone()).or_default() += 1;
        if record.is_hit() {
            row.hits += 1;
        } else if record.outcome.starts_with("miss_") {
            row.misses += 1;
        } else if record.outcome == "error" {
            row.errors += 1;
        } else if record.outcome.starts_with("unattempted") {
            row.unattempted += 1;
        } else {
            row.other += 1;
        }
    }
    out.series = series
        .into_values()
        .map(|mut row| {
            row.misses_of_presses = rate(row.misses, row.presses, 1.0);
            row
        })
        .collect();
    out.status = if out.series.is_empty() {
        "no_data".to_owned()
    } else {
        "logged_only".to_owned()
    };
    out
}

fn unanswered_export(records: &[UnderstandingRecord]) -> UnansweredExport {
    // Each channel's latest run in the window, ties going to the
    // later line. An earlier snapshot never substitutes for a
    // latest run that didn't carry one, since what's standing now
    // is the question.
    let mut latest: BTreeMap<&str, (i64, usize, &UnderstandingRecord)> = BTreeMap::new();
    for (index, record) in records.iter().enumerate() {
        let held =
            latest
                .entry(record.channel.as_str())
                .or_insert((record.period.1, index, record));
        if (record.period.1, index) >= (held.0, held.1) {
            *held = (record.period.1, index, record);
        }
    }
    let mut out = UnansweredExport::default();
    for (_, _, record) in latest.into_values() {
        match record.unanswered_definition_requests {
            Some(standing) => {
                out.channels_measured += 1;
                out.batches += standing.batches;
                out.terms += standing.terms;
                out.terms_not_posted += standing.terms_not_posted;
                out.latest_period_end_ms = Some(
                    out.latest_period_end_ms
                        .map_or(record.period.1, |held| held.max(record.period.1)),
                );
            }
            None => out.channels_unmeasured += 1,
        }
    }
    out.status = if out.channels_measured == 0 {
        "no_data".to_owned()
    } else if out.channels_unmeasured > 0 {
        "partial".to_owned()
    } else {
        "measured".to_owned()
    };
    out
}

/// Build the aggregate export for the ET days ending on `last_day`
/// (`#3457`).
///
/// # Errors
///
/// A sentence where the day isn't a real `YYYY-MM-DD` day or the
/// window is empty or absurd.
pub fn export_window(
    records: &[UnderstandingRecord],
    lookups: &[crate::glossary_lookup_log::LookupRecord],
    torn: usize,
    lookup_torn: usize,
    days: u32,
    last_day: &str,
) -> Result<UnderstandingExport, String> {
    let window = window_days(days, last_day)?;
    let kept = records_in(records, &window);
    let daily = window
        .iter()
        .map(|day| {
            let held: Vec<UnderstandingRecord> = kept
                .iter()
                .filter(|record| report_day(record.period.1).as_deref() == Some(day.as_str()))
                .cloned()
                .collect();
            DayExport {
                day: day.clone(),
                status: if held.is_empty() {
                    "no_data".to_owned()
                } else {
                    "data".to_owned()
                },
                records: held.len(),
                series: series_of(&held),
            }
        })
        .collect();
    Ok(UnderstandingExport {
        schema: EXPORT_SCHEMA.to_owned(),
        timezone: REPORT_TIMEZONE.to_owned(),
        first_day: window.first().cloned().unwrap_or_default(),
        last_day: last_day.to_owned(),
        days,
        status: if kept.is_empty() {
            "no_data".to_owned()
        } else {
            "data".to_owned()
        },
        torn_lines: torn,
        daily,
        series: series_of(&kept),
        wtf: wtf_export(lookups, lookup_torn, &window),
        unanswered_definition_requests: unanswered_export(&kept),
        caveats: [
            "A day no Daily run ended on is no data, never a zero, and a failed run writes no record at all.",
            "Series that differ in extractor, record shape, summary winner, winner set, prompt, reference extractor or caps aren't pooled, and neither are quiet, truncated, capped, unreported or merged days inside one series. There's no headline rate across them.",
            "Mixed runs pool by the summary's winner and the set of winners alone, whatever role or share a fallback held. A week where the fallback wrote every chunk shares denominators with a week where it only extracted one pending reply, provided the summary winner and the set match; the record itself keeps the exact roles, and a quiet run that only extracted pending replies says so.",
            "Attribution names the backend, dialect and model that actually answered each role's calls — summary, chunks, repair, lookups and pending extraction — with an unknown model left unknown. Records that predate it hold the configured first backend's model and nothing from which anybody could reconstruct the winner, so they read as unattributed and never pool with a measured run. A messages_api winner with no dialect is an older record whose provider nobody recorded, and it never pools with a known Anthropic or Vertex one.",
            "Reasoning effort and the output budget aren't in a winner. The catch-up agent forces medium effort for meta_gateway and muse_exec while messages_api and gemini_api send none, so only claude_session or codex_session entries differing in configured effort, or one changed mid-window, can pool where they shouldn't.",
            "From wtf-engine-7, a WTF? model row holds only the presses that reached a model and got an answer from it, so its miss share is conditional on reaching the model. Hits settled before a model call, no-evidence misses, unattempted presses and calls every backend failed, a scope retry included, stand in the row where no model answered; a reviewed or learned hit the model discovered keeps its winner, because that press did reach the model. Engine-6 lines keep the winner that build filed, a retry that failed everywhere included.",
            "Roll-ups sum denominators inside one population; they never average daily percentages.",
            "Read the counter-measures beside the rates. A week where unknowns fall while citations collapse isn't progress.",
            "WTF? counts are logged reader presses alone. Logging can be off, a day file can reach its cap, and older log lines don't say who asked, so absence is no data rather than nobody pressing.",
            "Unanswered definition requests are each measured channel's latest snapshot in the window, summed across channels and never across days.",
            "Channel composition isn't part of a series identity. A channel enabled mid-window changes what an aggregate covers, and the channel count is what says so.",
            "No target and no alert stand on these numbers yet. A few weeks of quiet and busy days kept apart come first.",
            "Term names stay in the authenticated glossary panel and the local text report. Whether they may also appear in a private report is still the owner's decision, so this export doesn't carry them.",
            "Candidates are glossary terms in the shown bodies plus what the model reported unknown, so pidgin outside the kept register still isn't a candidate, though its label shapes get counts of their own.",
            "A repaired term passed the sentence check; it isn't a judgement that the gloss means the right thing. The check keeps the draft's claim in its order and counts what a gloss adds by shape, by immediate position and by a list of load-bearing words, but up to three foreign content words, together with the grammar the count doesn't charge for, can change what a claim asserts — its quantity included, wherever the listed words and immediate position don't reach — or stand a short claim beside it, and definition words can attach in the wrong sense, and a gloss that re-supplies a word can cover the claim trading its own. Free paraphrase pays the other way, so a refusal can be an incidental word rather than a changed claim.",
            "Reference shapes count spellings, not meanings, and shape can't tell every family apart. A real label is missed whenever the same spelling also reads as an ordinary count, verb or status to the bounded rules, a plural in the next clause reachable through the punctuation and conjunctions those rules step over included, while ordinary English invents one whenever it gives the rules no anchor or shape they know. An issue is missed wherever the code still sees an unfilled colour slot in a declaration it can read, whether CSS would really take a colour there or not, and a colour leaks wherever no declaration the code can read claims it. The extractor's corpus aims at those seams and prices both sides, so its fixture counts aren't an estimate of live precision.",
        ]
        .iter()
        .map(|held| (*held).to_owned())
        .collect(),
    })
}

/// One channel's records in a window, newest first, for the
/// authenticated drill-down. Term names live here and in the local
/// text report, never in the export.
#[must_use]
pub fn drilldown_records(
    records: &[UnderstandingRecord],
    channel: &str,
    days: u32,
    now_ms: i64,
) -> Vec<UnderstandingRecord> {
    let Some(last_day) = report_day(now_ms) else {
        return Vec::new();
    };
    let Ok(window) = window_days(days.clamp(1, 31), &last_day) else {
        return Vec::new();
    };
    let mut held: Vec<UnderstandingRecord> = records_in(records, &window)
        .into_iter()
        .filter(|record| record.channel == channel && record.period.1 <= now_ms)
        .collect();
    held.sort_by_key(|record| std::cmp::Reverse(record.period.1));
    held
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
    /// ET days in the window, by period end.
    pub days: u32,
    /// Structured aggregate for a report generator.
    pub json: bool,
    /// Last ET day of the window, where the caller named one.
    pub day: Option<String>,
    /// Name the terms too, in text alone. This is the local
    /// drill-down; the JSON export never carries a term.
    pub terms: bool,
    /// The deployment's state directory.
    pub state_dir: PathBuf,
}

/// Parse `understanding-report [--days N] [--day YYYY-MM-DD] [--terms]
/// [--json] STATE_DIR`.
///
/// # Errors
///
/// A usage sentence where the arguments don't say a state directory
/// and, optionally, a sane day count, a real ET day, or terms in
/// text. `--terms --json` refuses outright, because the export's
/// whole contract is that term names don't leave the deployment.
pub fn parse_report_args(
    args: impl Iterator<Item = String>,
) -> Result<Option<ReportOptions>, String> {
    let mut days = 7;
    let mut json = false;
    let mut day = None;
    let mut terms = false;
    let mut state_dir = None;
    let mut args = args.peekable();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                print!("{REPORT_USAGE}");
                return Ok(None);
            }
            "--json" => json = true,
            "--terms" => terms = true,
            "--days" => {
                let value = args.next().ok_or("--days needs a number")?;
                days = value
                    .parse::<u32>()
                    .ok()
                    .filter(|held| (1..=366).contains(held))
                    .ok_or("--days must be between 1 and 366")?;
            }
            "--day" => {
                let value = args.next().ok_or("--day needs a YYYY-MM-DD day")?;
                window_days(1, &value)?;
                day = Some(value);
            }
            other if !other.starts_with('-') && state_dir.is_none() => {
                state_dir = Some(PathBuf::from(other));
            }
            other => return Err(format!("understanding-report: unexpected {other:?}")),
        }
    }
    if terms && json {
        return Err(
            "understanding-report: --terms is text alone; the JSON export carries no channel, term or message text"
                .to_owned(),
        );
    }
    state_dir
        .map(|state_dir| ReportOptions {
            days,
            json,
            day,
            terms,
            state_dir,
        })
        .map(Some)
        .ok_or_else(|| {
            "usage: vibe-talk understanding-report [--days N] [--day YYYY-MM-DD] [--terms] [--json] STATE_DIR"
                .to_owned()
        })
}

/// Help.
pub const REPORT_USAGE: &str = "vibe-talk understanding-report — what Discuss understood, per channel\n\nUSAGE:\n    vibe-talk understanding-report [--days N] [--day YYYY-MM-DD] [--terms] [--json] STATE_DIR\n\nReads daily records and the WTF? lookup log under STATE_DIR, over the N\nAmerica/New_York days ending on --day (default today, default N 7), by\nperiod end. A day no run ended on is no data. Series that differ in\nextractor, record shape, summary winner, winner set, prompt,\nreference extractor or caps aren't pooled, and quiet, truncated, capped, unreported and merged days\nstay apart inside one series; roll-ups sum denominators. Mixed runs\npool by the summary's winner and the set of winners alone, whatever\nrole or share a fallback held, so a fallback that wrote every chunk\nshares denominators with one that only extracted a pending reply\nwhere that pair matches. Text keys\nchannels locally, and --terms adds the terms themselves. JSON is the\naggregate export a report generator formats: counts, rates,\ndenominators, reasons and versions, with no channel, term or message\ntext, which is why --terms --json refuses. Local files only.\n\nEXAMPLE:\n    vibe-talk understanding-report --days 7 --day 2026-12-29 --json STATE_DIR > understanding-export.json\n";

/// A WTF? row's winner in a reader's words. A line that predates
/// attribution carries a model and no backend, which is the
/// configured name and says so; a row with neither is where no model
/// answered, hits settled before a model call and no-evidence
/// misses included.
fn wtf_winner_label(row: &WtfSeries) -> String {
    match (&row.backend, &row.model) {
        (Some(backend), model) => crate::summarize::CallWinner {
            backend: backend.clone(),
            dialect: row.dialect.clone(),
            model: model.clone(),
        }
        .label(),
        (None, Some(model)) => format!("unattributed (configured {model})"),
        (None, None) => "no model answered".to_owned(),
    }
}

fn population_line(name: &str, series: &Series, a: &PopulationAggregate) -> String {
    let (d, v, identity, p) = (&a.denominators, &a.views, &series.identity, &a.population);
    let dangling = v
        .dangling
        .iter()
        .map(|(k, n)| format!("{k} {n}"))
        .collect::<Vec<_>>()
        .join(", ");
    // A population no reference extractor counted says so, because
    // its zeros are an older record's silence.
    let references = if identity.reference_extractor.is_empty() {
        "reference shapes unmeasured".to_owned()
    } else {
        format!(
            "reference shapes [{}] {} labels ({} occurrences), {} linked ({}), {} bare ({}), {} deictic phrases ({})",
            identity.reference_extractor,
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
    let cited_unread = v.cited_shown_unread_messages.map_or_else(
        || "cited shown unread unmeasured".to_owned(),
        |held| format!("cited shown unread {held}/{}", d.shown_unread),
    );
    let attempted = v.citations_attempted.map_or_else(
        || "citations attempted unmeasured".to_owned(),
        |held| format!("citations {}/{held} standing", v.cited_messages),
    );
    // Record shape 7 is where an oversized draft started counting
    // itself. An older record's defaulted zero is its silence, and
    // the identity beside the count is what tells the two apart.
    let too_large = if identity.record_version >= 7 {
        format!(
            "{} drafts too large to check",
            a.repair.drafts_too_large_to_check
        )
    } else {
        "drafts too large to check unmeasured".to_owned()
    };
    format!(
        "{name} [{} v{} {} prompt {}] {} {} {} {}: {} records in {} channels, {} shown messages ({} unread), {} shown words, {} system messages excluded; {} unknown terms; grounded {}/{} candidates ({} reviewed, {} learned), reported-unknown-defined {}, dangling {} ({}), capped {}, ineligible {}, unmeasured {}, recurring {}/{} ({} missed the warm-up, {} reached it and still failed), sourced summary terms {}/{} in {} summary words, {} cited, {cited_unread}, {attempted}; draft check {} terms, {} repaired in {} records, {} unglossed, {} dangling, {} unattempted, {} parser-cut, {too_large}, {} logical repair calls; {references}; not measured: {}\n",
        identity.extractor,
        identity.record_version,
        identity.attribution.as_ref().map_or_else(
            || attribution_label(None, &identity.configured_model),
            AttributionIdentity::label,
        ),
        identity.prompt_fingerprint,
        p.outcome,
        if p.truncated { "truncated" } else { "whole" },
        p.measurement,
        if p.unknowns_source.is_empty() {
            "-"
        } else {
            &p.unknowns_source
        },
        a.records,
        a.channels,
        d.shown_messages,
        d.shown_unread,
        d.shown_words,
        d.system_hidden,
        v.unknown_terms,
        v.grounded,
        d.candidates,
        v.grounded_reviewed,
        v.grounded_learned,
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
        v.recurring.terms,
        d.defined_candidates_seen,
        v.recurring.not_in_warmup,
        v.recurring.in_warmup_still_unknown,
        v.summary_terms_with_sourced_definition,
        d.summary_terms,
        d.summary_words,
        v.cited_messages,
        a.repair.checked,
        a.repair.repaired,
        a.repaired_records,
        a.repair.unglossed,
        a.repair.dangling,
        a.repair.unattempted,
        a.repair.unknown_terms_cut_by_parser,
        a.repair.logical_model_calls,
        a.not_measured.join(", ")
    )
}

/// Report a window without the lookup log, as the unit tests and
/// older callers ask for it.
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
    run_report_full(records, &[], torn, 0, days, None, json, false, now_ms)
        .unwrap_or_else(|why| format!("{why}\n"))
}

/// The whole report: the JSON export, or text that keys channels
/// locally and names terms where the caller asked.
///
/// Without `--day` the window ends today in ET and holds nothing
/// from later today, since a record from the future is a clock
/// problem rather than data. With one, the named day stands whole,
/// which is what a daily page regenerated for last week needs.
///
/// # Errors
///
/// A sentence where the day or the window doesn't make sense.
#[allow(clippy::too_many_arguments)]
pub fn run_report_full(
    records: &[UnderstandingRecord],
    lookups: &[crate::glossary_lookup_log::LookupRecord],
    torn: usize,
    lookup_torn: usize,
    days: u32,
    day: Option<&str>,
    json: bool,
    terms: bool,
    now_ms: i64,
) -> Result<String, String> {
    let last_day = match day {
        Some(held) => held.to_owned(),
        None => report_day(now_ms)
            .ok_or_else(|| "understanding-report: the clock isn't a real instant".to_owned())?,
    };
    let (records, lookups): (Vec<_>, Vec<_>) = if day.is_some() {
        (records.to_vec(), lookups.to_vec())
    } else {
        (
            records
                .iter()
                .filter(|record| record.period.1 <= now_ms)
                .cloned()
                .collect(),
            lookups
                .iter()
                .filter(|record| {
                    record
                        .ts
                        .parse::<jiff::Timestamp>()
                        .is_ok_and(|instant| instant.as_millisecond() <= now_ms)
                })
                .cloned()
                .collect(),
        )
    };
    let export = export_window(&records, &lookups, torn, lookup_torn, days, &last_day)?;
    if json {
        return serde_json::to_string_pretty(&export)
            .map_err(|why| format!("understanding-report: the export didn't serialize: {why}"));
    }
    let window = window_days(days, &last_day)?;
    let kept = records_in(&records, &window);
    if kept.is_empty() {
        return Ok(format!(
            "No understanding records from {} to {last_day} ET; that's no data, not a good week. Torn lines: {torn}.\n",
            export.first_day
        ));
    }
    let mut out = format!(
        "Understanding, {} to {last_day} ET (torn lines {torn})\n",
        export.first_day
    );
    for held in &export.daily {
        if held.status == "no_data" {
            out.push_str(&format!(
                "{}: no data, no Daily run ended that day\n",
                held.day
            ));
        }
    }
    let mut channels: BTreeMap<String, Vec<UnderstandingRecord>> = BTreeMap::new();
    for record in &kept {
        channels
            .entry(record.channel.clone())
            .or_default()
            .push(record.clone());
    }
    for (channel, held) in &channels {
        for series in series_of(held) {
            for population in &series.populations {
                out.push_str(&population_line(channel, &series, population));
            }
        }
    }
    for series in &export.series {
        for population in &series.populations {
            out.push_str(&population_line("all channels", series, population));
        }
    }
    let standing = &export.unanswered_definition_requests;
    out.push_str(&match standing.status.as_str() {
        "no_data" => "Unanswered definition requests: no data.\n".to_owned(),
        _ => format!(
            "Unanswered definition requests: {} terms in {} batches across {} measured channels ({} unmeasured, {} terms not posted yet), each channel's latest snapshot.\n",
            standing.terms,
            standing.batches,
            standing.channels_measured,
            standing.channels_unmeasured,
            standing.terms_not_posted
        ),
    });
    if export.wtf.status == "no_data" {
        out.push_str(&format!(
            "WTF? presses: no data ({} unclassified log lines, {} Daily lookups, {} probes, {} torn).\n",
            export.wtf.unclassified_records,
            export.wtf.daily_lookup_records,
            export.wtf.probe_records,
            export.wtf.torn_lines
        ));
    } else {
        for row in &export.wtf.series {
            out.push_str(&format!(
                "WTF? logged reader presses [{} {}]: {} presses, {} hits, {} misses, {} errors, {} unattempted.\n",
                row.engine,
                wtf_winner_label(row),
                row.presses,
                row.hits,
                row.misses,
                row.errors,
                row.unattempted
            ));
        }
    }
    if terms {
        // The local drill-down. Every candidate of every run, in
        // the run's own order, because the person fixing the
        // glossary before lunch needs the names a rate can't give.
        let mut held = kept.clone();
        held.sort_by(|a, b| {
            a.channel
                .cmp(&b.channel)
                .then_with(|| a.period.1.cmp(&b.period.1))
        });
        for record in &held {
            out.push_str(&format!(
                "Terms {} {} [{} {}] {}:\n",
                record.channel,
                report_day(record.period.1).unwrap_or_default(),
                record.extractor,
                attribution_label(record.attribution.as_ref(), &record.model),
                record.outcome
            ));
            if record.candidates.is_empty() {
                out.push_str("  no candidates\n");
            }
            for candidate in &record.candidates {
                out.push_str(&format!(
                    "  {} — {}, {} shown occurrences{}{}{}\n",
                    candidate.term,
                    candidate.status,
                    candidate.occurrences,
                    candidate
                        .reason
                        .as_deref()
                        .map_or_else(String::new, |why| format!(", {why}")),
                    if candidate.unknown {
                        ", reported unknown"
                    } else {
                        ""
                    },
                    match candidate.in_warmup {
                        Some(true) => ", in the warm-up",
                        Some(false) => ", not in the warm-up",
                        None => ", warm-up unmeasured",
                    }
                ));
            }
        }
    }
    Ok(out)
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
    fn winner(backend: &str, model: &str) -> crate::summarize::CallWinner {
        crate::summarize::CallWinner {
            backend: backend.into(),
            // A `messages_api` winner this build writes always knows
            // its dialect (`#3457`); a test that wants an older one
            // clears it and says so.
            dialect: (backend == "messages_api").then(|| "anthropic".to_owned()),
            model: Some(model.into()),
        }
    }

    fn vertex(model: &str) -> crate::summarize::CallWinner {
        crate::summarize::CallWinner {
            dialect: Some("vertex".to_owned()),
            ..winner("messages_api", model)
        }
    }

    fn answered_by(backend: &str, model: &str) -> Option<RunAttribution> {
        Some(RunAttribution {
            summary: Some(winner(backend, model)),
            lookups: vec![winner(backend, model)],
            ..RunAttribution::default()
        })
    }

    fn busy() -> RunFacts {
        RunFacts {
            channel: "lead".into(),
            period: (0, 86_400_000),
            outcome: "summarised".into(),
            attribution: answered_by("messages_api", "small"),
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
    fn only_population(records: &[UnderstandingRecord]) -> PopulationAggregate {
        let series = series_of(records);
        assert_eq!(series.len(), 1, "{series:?}");
        assert_eq!(series[0].populations.len(), 1, "{series:?}");
        series[0].populations[0].clone()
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
        let a = only_population(&[r]);
        assert_eq!(a.population.measurement, "unreported");
        assert_eq!(a.rates.grounded_of_candidates, None);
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
            text.contains(EXTRACTOR)
                && text.contains("not measured")
                && text.contains("summarised whole reported"),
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
        assert_eq!(series_of(&[a.clone(), b]).len(), 2);
        let week = only_population(&[a.clone(), a]);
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
        let a = only_population(&[r]);
        assert_eq!(a.population.measurement, "capped");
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
        assert_eq!(r.v, 9);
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
        let a = only_population(&[r.clone(), draft]);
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
        f.repair = RepairCounts {
            drafts_too_large_to_check: 1,
            ..RepairCounts::default()
        };
        let r = record(&f);
        assert_eq!(r.repair.drafts_too_large_to_check, 1);
        assert_eq!(r.repair.checked, 0);
        assert_eq!(
            only_population(std::slice::from_ref(&r))
                .repair
                .drafts_too_large_to_check,
            1,
            "the aggregate carries the refused work rather than a quiet day"
        );
        assert!(
            run_report(std::slice::from_ref(&r), 7, false, 86_400_000)
                .contains("1 drafts too large to check"),
            "the text report says it beside the parser-cut count"
        );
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
        // `#3463 glossary-reference-classes`: the shown bodies carry a label outside the kept register,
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
            "direct_reference_paths_hashes_and_mentions",
            "emoji_and_noun_form_short_references",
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
            text.contains("reference shapes [shown-reference-shapes/v6] 1 labels"),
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

        // A capped unknown list may hold labels in its cut tail, and
        // the record says so rather than calling them unreported.
        let mut capped = busy();
        capped.unknowns_capped = true;
        capped.shown.push(shown("Row 7 needs #3463"));
        let r = record(&capped);
        assert!(
            r.not_measured
                .iter()
                .any(|held| held == "labels_in_the_cut_or_missing_unknown_list"),
            "{:?}",
            r.not_measured
        );
        assert!(
            !record(&busy())
                .not_measured
                .iter()
                .any(|held| held == "labels_in_the_cut_or_missing_unknown_list"),
            "a whole reported day knows its register"
        );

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
    fn at_day(day: &str) -> i64 {
        format!("{day}T17:00:00Z")
            .parse::<jiff::Timestamp>()
            .expect("a December noon in ET")
            .as_millisecond()
    }

    fn shown_id(id: &str, body: &str, settled: bool) -> ShownEntry {
        ShownEntry {
            id: crate::model::MessageId(id.into()),
            body: body.into(),
            settled,
            configured_owner: false,
            cut: false,
        }
    }

    /// One summarised day of the shared fixture (`#3457`): a
    /// recurring term the warm-up never reached beside one it
    /// reached and couldn't save, citations that don't all stand,
    /// and a summary term with no sourced definition.
    fn fixture_day(day: &str, channel: &str) -> RunFacts {
        let mut facts = busy();
        facts.channel = channel.into();
        facts.period = (at_day(day) - 86_400_000, at_day(day));
        facts.attribution = answered_by("messages_api", "model-a");
        facts.prompt_fingerprint = 111;
        facts.daily_max_messages = Some(400);
        facts.glossary_cap = 8;
        facts.glossary_budget_remaining = 8;
        facts.period_messages_held = 5;
        facts.period_words_held = 40;
        facts.shown = vec![
            shown_id("m1", "the gate passed and the splice landed", false),
            shown_id(
                "m2",
                "another splice, then wave three started during quiesce",
                false,
            ),
            shown_id("m3", "the assembly lane owns the splice", false),
            shown_id(
                "m4",
                "Row 7 needs #3457, and the above is at https://example.com/plan",
                true,
            ),
        ];
        facts.summary =
            "The splice landed after the gate. Wave three started during quiesce.".into();
        facts.cited_messages = 2;
        // One shown unread message and one settled one stand, of
        // four the draft attempted. The links don't all resolve,
        // and the settled citation can't flatter the unread share.
        facts.cited_ids = vec!["m1".into(), "m4".into()];
        facts.citations_attempted = Some(4);
        facts.unknown_terms = vec![
            "wave three".into(),
            "assembly lane".into(),
            "splice".into(),
            "quiesce".into(),
        ];
        facts.unknowns_listed = 4;
        facts.definitions.push(defined(
            "quiesce",
            "waiting for in-flight work to drain",
            Origin::Reviewed,
        ));
        facts
            .term_outcomes
            .push(outcome_of("quiesce", TermOutcome::AlreadyDefined));
        facts.warmup_terms = vec!["gate".into(), "quiesce".into()];
        facts.unanswered_definition_requests = Some(UnansweredDefinitionRequests {
            batches: 1,
            terms: 2,
            terms_not_posted: 0,
        });
        facts
    }

    fn fixture_records() -> Vec<UnderstandingRecord> {
        // 2026-12-23 has no run at all. The 24th ran under the old
        // extractor, the 25th to 27th under model-a with a busy
        // truncated merge, a capped day, an unreported day and a
        // quiet-unproven one that only extracted a pending reply.
        // The 28th holds a mixed run beside the provider change,
        // because a fixture where every run had one provider shipped
        // the mixed and pending labels unproved (`#3457`).
        let mut old = record(&fixture_day("2026-12-24", "channel-secret-alpha"));
        old.v = 5;
        // An older build stamped the configured model and captured
        // no winner, which is exactly the record nobody can repair.
        old.attribution = None;
        old.model = "model-a".into();
        old.extractor = "shown-glossary-terms-plus-reported-unknowns/v7".into();
        // A `v7` day counted its shapes under `v1`, whatever the
        // current record this one was wound back from says.
        old.reference_extractor = "shown-reference-shapes/v1".into();
        old.not_measured.retain(|held| {
            !matches!(
                held.as_str(),
                "direct_reference_paths_hashes_and_mentions"
                    | "emoji_and_noun_form_short_references"
                    | "labels_in_the_cut_or_missing_unknown_list"
            )
        });
        old.daily_max_messages = None;
        old.unanswered_definition_requests = None;
        old.views.citations_attempted = None;
        old.views.cited_shown_unread_messages = None;
        for candidate in &mut old.candidates {
            candidate.in_warmup = None;
        }
        let reported = record(&fixture_day("2026-12-25", "channel-secret-alpha"));
        let mut truncated = fixture_day("2026-12-26", "channel-secret-alpha");
        truncated.truncated = true;
        truncated.chunks = 4;
        truncated.unknowns_source = "merge".into();
        if let Some(held) = truncated.attribution.as_mut() {
            held.chunks = vec![winner("messages_api", "model-a"); 4];
        }
        truncated.period_messages_held = 500;
        truncated.period_words_held = 9_000;
        // The busy merge's draft passed the repair bound, so its check
        // holds no terms and the export has to say why (`#3464
        // daily-repair-pass`). A fixture where every count here read
        // zero would ship the display half unproved.
        truncated.repair = RepairCounts {
            drafts_too_large_to_check: 1,
            unknown_terms_cut_by_parser: 2,
            ..RepairCounts::default()
        };
        let mut capped = fixture_day("2026-12-26", "channel-secret-beta");
        capped.unknowns_capped = true;
        capped.unknowns_listed = 90;
        let mut unreported = fixture_day("2026-12-27", "channel-secret-alpha");
        unreported.unknowns_reported = false;
        unreported.unknown_terms.clear();
        unreported.term_outcomes.clear();
        unreported.unknowns_listed = 0;
        let quiet = |day: &str, outcome: &str, terms: usize, pending: Vec<_>| {
            record(&RunFacts {
                channel: "channel-secret-beta".into(),
                period: (at_day(day) - 86_400_000, at_day(day)),
                outcome: outcome.into(),
                attribution: Some(RunAttribution {
                    pending,
                    ..RunAttribution::default()
                }),
                glossary_cap: 8,
                glossary_budget_remaining: 8,
                daily_max_messages: Some(400),
                unanswered_definition_requests: Some(UnansweredDefinitionRequests {
                    batches: 1,
                    terms,
                    terms_not_posted: 0,
                }),
                ..RunFacts::default()
            })
        };
        // A mixed run: Anthropic wrote the summary and a fallback
        // answered its lookups, so the series names the summary's
        // winner beside the set and nothing about the role.
        let mut mixed = fixture_day("2026-12-28", "channel-secret-beta");
        if let Some(held) = mixed.attribution.as_mut() {
            held.lookups = vec![winner("gemini_api", "model-b")];
        }
        let mut model_b = fixture_day("2026-12-28", "channel-secret-alpha");
        model_b.attribution = answered_by("gemini_api", "model-b");
        let mut latest = fixture_day("2026-12-29", "channel-secret-alpha");
        latest.attribution = answered_by("gemini_api", "model-b");
        latest.unanswered_definition_requests = Some(UnansweredDefinitionRequests {
            batches: 2,
            terms: 3,
            terms_not_posted: 1,
        });
        vec![
            old,
            reported,
            record(&truncated),
            record(&capped),
            record(&unreported),
            quiet(
                "2026-12-27",
                "quiet_unproven",
                2,
                vec![winner("gemini_api", "model-b")],
            ),
            record(&mixed),
            record(&model_b),
            record(&latest),
            quiet("2026-12-29", "empty", 1, Vec::new()),
        ]
    }

    fn fixture_lookups() -> Vec<crate::glossary_lookup_log::LookupRecord> {
        let lookup = |day: &str,
                      caller: Option<&str>,
                      probe: Option<&str>,
                      outcome: &str,
                      winner: Option<(&str, &str)>| {
            crate::glossary_lookup_log::LookupRecord {
                v: 5,
                ts: format!("{day}T17:00:00Z"),
                engine: "wtf-engine-7".into(),
                channel: "channel-secret-alpha".into(),
                selected: "secret selected words".into(),
                context: "secret message text".into(),
                probe: probe.map(str::to_owned),
                caller: caller.map(str::to_owned),
                outcome: outcome.into(),
                backend: winner.map(|held| held.0.to_owned()),
                dialect: winner
                    .filter(|held| held.0 == "messages_api")
                    .map(|_| "anthropic".to_owned()),
                model: winner.map(|held| held.1.to_owned()),
                ..crate::glossary_lookup_log::LookupRecord::default()
            }
        };
        vec![
            lookup(
                "2026-12-25",
                Some("reader"),
                None,
                // No evidence never reaches a model, so no winner
                // stands here however the press was configured.
                "miss_no_evidence",
                None,
            ),
            lookup(
                "2026-12-25",
                Some("reader"),
                None,
                "found",
                Some(("messages_api", "model-a")),
            ),
            lookup("2026-12-26", Some("reader"), None, "reviewed_hit", None),
            // A learned hit the model discovered by naming a term the
            // short-circuit never tried (`#3457`): that press did
            // reach the model, so its winner stands where the hit
            // above, settled before a model call, has none.
            lookup(
                "2026-12-28",
                Some("reader"),
                None,
                "learned_hit",
                Some(("gemini_api", "model-b")),
            ),
            // A scope retry that failed on every backend: the first
            // attempt survives on the private line and the error
            // itself has no winner (`#3457`).
            crate::glossary_lookup_log::LookupRecord {
                scope_retry: true,
                first_attempt: Some(winner("messages_api", "model-a")),
                error: Some("summarizer_error".into()),
                ..lookup("2026-12-28", Some("reader"), None, "error", None)
            },
            lookup(
                "2026-12-28",
                Some("reader"),
                None,
                "miss_usage_only",
                Some(("gemini_api", "model-b")),
            ),
            lookup("2026-12-28", Some("daily"), None, "miss_no_evidence", None),
            lookup(
                "2026-12-28",
                Some("reader"),
                Some("full"),
                "miss_no_evidence",
                None,
            ),
            // A version 1 line as that build wrote one: it doesn't
            // say who asked, and it predates the current shape, the
            // current engine and any backend at all. Its model is
            // whatever was configured (`#3457` review).
            crate::glossary_lookup_log::LookupRecord {
                v: 1,
                engine: "wtf-engine-1".into(),
                backend: None,
                dialect: None,
                model: Some("model-b".into()),
                ..lookup("2026-12-28", None, None, "found", None)
            },
        ]
    }

    fn check_fixture(name: &str, export: &UnderstandingExport, checked_in: &str) {
        if std::env::var_os("UPDATE_UNDERSTANDING_FIXTURE").is_some() {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../cross/understanding_report")
                .join(name);
            std::fs::create_dir_all(path.parent().expect("a directory")).expect("fixture home");
            let mut text = serde_json::to_string_pretty(export).expect("the export serializes");
            text.push('\n');
            std::fs::write(&path, text).expect("the fixture writes");
            return;
        }
        let want: serde_json::Value =
            serde_json::from_str(checked_in).expect("the shared fixture parses");
        assert_eq!(
            serde_json::to_value(export).expect("the export serializes"),
            want,
            "{name} moved; regenerate it with UPDATE_UNDERSTANDING_FIXTURE=1 and read the diff"
        );
    }

    #[test]
    fn the_shared_fixture_week_keeps_every_series_apart() {
        // `#3457 understanding-metric-report`: the same JSON
        // `py/tests/test_gate_stats.py` formats. Rust owns every
        // rate and grouping in it; Python only draws it.
        let export = export_window(
            &fixture_records(),
            &fixture_lookups(),
            1,
            1,
            7,
            "2026-12-29",
        )
        .expect("a real window");
        assert_eq!(export.daily[0].day, "2026-12-23");
        assert_eq!(export.daily[0].status, "no_data");
        assert!(
            export.daily[0].series.is_empty(),
            "a missing run isn't a zero"
        );
        assert_eq!(
            export
                .series
                .iter()
                .map(|held| (
                    held.identity.extractor.as_str(),
                    attribution_label(None, &held.identity.configured_model),
                    held.identity
                        .attribution
                        .as_ref()
                        .map(AttributionIdentity::label),
                ))
                .collect::<Vec<_>>(),
            vec![
                (
                    "shown-glossary-terms-plus-reported-unknowns/v7",
                    "unattributed (configured model-a)".to_owned(),
                    None,
                ),
                (
                    EXTRACTOR,
                    "unattributed (no model named)".to_owned(),
                    Some("messages_api (anthropic)/model-a".to_owned()),
                ),
                (
                    EXTRACTOR,
                    "unattributed (no model named)".to_owned(),
                    Some("pending gemini_api/model-b".to_owned()),
                ),
                (
                    EXTRACTOR,
                    "unattributed (no model named)".to_owned(),
                    Some("gemini_api/model-b".to_owned()),
                ),
                (
                    EXTRACTOR,
                    "unattributed (no model named)".to_owned(),
                    Some(
                        "summary messages_api (anthropic)/model-a · mixed \
                         (gemini_api/model-b, messages_api (anthropic)/model-a)"
                            .to_owned(),
                    ),
                ),
                (
                    EXTRACTOR,
                    "unattributed (no model named)".to_owned(),
                    Some("no model answered".to_owned()),
                ),
            ],
            "an extractor change, a pending-only quiet run, a provider change, a mixed run and an unattributed record each stand apart"
        );
        let current = &export.series[1];
        assert_eq!(
            current
                .populations
                .iter()
                .map(|held| (
                    held.population.truncated,
                    held.population.measurement.as_str(),
                    held.population.unknowns_source.as_str()
                ))
                .collect::<Vec<_>>(),
            vec![
                (false, "reported", "summary"),
                (false, "capped", "summary"),
                (false, "unreported", "summary"),
                (true, "reported", "merge"),
            ],
            "busy, capped and unreported days don't pool with a whole reported one"
        );
        let reported = &current.populations[0];
        assert_eq!(
            reported.views.recurring.not_in_warmup, 1,
            "splice missed it"
        );
        assert_eq!(
            reported.views.recurring.in_warmup_still_unknown, 1,
            "quiesce reached it and still failed"
        );
        assert_eq!(reported.views.citations_attempted, Some(4));
        assert_eq!(reported.views.cited_messages, 2);
        assert_eq!(reported.views.cited_shown_unread_messages, Some(1));
        assert_eq!(reported.denominators.summary_terms, 4);
        assert_eq!(reported.views.summary_terms_with_sourced_definition, 3);
        assert_eq!(reported.rates.citations_standing_of_attempted, Some(0.5));
        assert_eq!(
            current.populations[3].repair.drafts_too_large_to_check, 1,
            "the truncated merge's draft was too large to check, and the export says so"
        );
        assert_eq!(current.populations[3].repair.checked, 0);
        // The counts stand and the share doesn't (`#3457`): a capped
        // list and a missing heading both shrink the summary's term
        // set to what the glossary already defines, and the
        // unreported day used to print a perfect score for it.
        for held in [&current.populations[1], &current.populations[2]] {
            assert!(held.denominators.summary_terms > 0, "{held:?}");
            assert_eq!(held.rates.sourced_of_summary_terms, None, "{held:?}");
        }
        assert!(reported.rates.sourced_of_summary_terms.is_some());
        assert_eq!(export.schema, "understanding-export/v4");
        // The old series measured none of the counter-measures, and
        // absence doesn't become a zero on the way out.
        let old = &export.series[0].populations[0];
        assert_eq!(old.views.citations_attempted, None);
        assert_eq!(old.rates.cited_shown_unread_of_shown_unread, None);
        // Two model-b days sum their denominators.
        let model_b = &export.series[3].populations[0];
        assert_eq!(model_b.records, 2);
        assert_eq!(model_b.denominators.shown_messages, 8);
        // Standing work is each channel's latest snapshot: alpha's
        // three terms plus beta's one, never seven days of them.
        let standing = &export.unanswered_definition_requests;
        assert_eq!(
            (standing.terms, standing.batches, standing.terms_not_posted),
            (4, 3, 1)
        );
        assert_eq!(standing.channels_measured, 2);
        // Reader presses alone, by engine and model. Daily's own
        // lookup, the probe and the line that doesn't say who asked
        // count as themselves.
        assert_eq!(export.wtf.status, "logged_only");
        assert_eq!(export.wtf.series.len(), 3);
        // The no-evidence miss stands with the hit settled before a
        // model call and the retry that failed everywhere, where no
        // model answered, so a model row's share conditions on
        // reaching the model and the fixture doesn't mask that by
        // stamping a model the resolver never called. The learned
        // hit the model discovered stands in its model's row.
        let rows: Vec<_> = export
            .wtf
            .series
            .iter()
            .map(|row| (wtf_winner_label(row), row.presses, row.misses))
            .collect();
        assert!(
            rows.contains(&("no model answered".to_owned(), 3, 1)),
            "{rows:?}"
        );
        assert!(
            rows.contains(&("messages_api (anthropic)/model-a".to_owned(), 1, 0)),
            "{rows:?}"
        );
        assert!(
            rows.contains(&("gemini_api/model-b".to_owned(), 2, 1)),
            "{rows:?}"
        );
        assert_eq!(
            (
                export.wtf.unclassified_records,
                export.wtf.daily_lookup_records,
                export.wtf.probe_records,
                export.wtf.torn_lines
            ),
            (1, 1, 1, 1)
        );
        let text = serde_json::to_string(&export).expect("the export serializes");
        for private in [
            "channel-secret",
            "splice",
            "quiesce",
            "wave three",
            "secret selected",
            "secret message",
            "example.com",
        ] {
            assert!(
                !text.contains(private),
                "{private} left the deployment: {text}"
            );
        }
        check_fixture(
            "export.json",
            &export,
            include_str!("../../cross/understanding_report/export.json"),
        );
        let empty = export_window(&[], &[], 0, 0, 7, "2026-12-29").expect("a real window");
        assert_eq!(empty.status, "no_data");
        assert!(empty.daily.iter().all(|day| day.status == "no_data"));
        assert_eq!(empty.wtf.status, "no_data");
        check_fixture(
            "no-data.json",
            &empty,
            include_str!("../../cross/understanding_report/no-data.json"),
        );
    }

    #[test]
    fn nothing_that_moves_a_rates_meaning_pools() {
        // Each identity field on its own, because the extractor
        // alone was the old rule and a model change pooled under it.
        let base = record(&fixture_day("2026-12-29", "alpha"));
        let mut moved: Vec<(&str, UnderstandingRecord)> = Vec::new();
        let mut held = base.clone();
        held.attribution = answered_by("gemini_api", "model-b");
        moved.push(("provider", held));
        // The same model name through a different harness, a fallback
        // answering one lookup beside the primary's summary, and a
        // record too old to name anybody: each splits, because each
        // is a different ruler or no ruler anybody can name.
        let mut held = base.clone();
        held.attribution = answered_by("muse_exec", "model-a");
        moved.push(("backend", held));
        let mut held = base.clone();
        if let Some(held) = held.attribution.as_mut() {
            held.lookups.push(winner("gemini_api", "model-b"));
        }
        moved.push(("mixed run", held));
        let mut held = base.clone();
        held.attribution = None;
        held.model = "model-a".into();
        moved.push(("unattributed record", held));
        let mut held = base.clone();
        held.prompt_fingerprint = 222;
        moved.push(("prompt", held));
        let mut held = base.clone();
        held.reference_extractor = "shown-reference-shapes/v1".into();
        moved.push(("reference extractor", held));
        // The mixture an operator actually meets in the week a
        // deployment upgrades: a record that counted no shapes at
        // all beside one that did (`#3463`).
        let mut held = base.clone();
        held.reference_extractor = String::new();
        moved.push(("empty reference extractor", held));
        let mut held = base.clone();
        held.v = 6;
        moved.push(("record shape", held));
        let mut held = base.clone();
        held.views.glossary_cap = 16;
        moved.push(("learning cap", held));
        let mut held = base.clone();
        held.daily_max_messages = Some(800);
        moved.push(("fetch bound", held));
        let mut held = base.clone();
        held.extractor = "other/v1".into();
        moved.push(("extractor", held));
        for (name, other) in moved {
            assert_eq!(
                series_of(&[base.clone(), other]).len(),
                2,
                "a {name} change pooled"
            );
        }
        // The warm-up's content is supposed to move as the glossary
        // learns, so it alone doesn't split a series.
        let mut learned = base.clone();
        learned.warmup_fingerprint = 999;
        assert_eq!(series_of(&[base.clone(), learned]).len(), 1);
        // Which phases happened to run isn't the ruler either: a
        // chunked, repaired day the same provider answered whole
        // stands with a plain one, in its own population.
        let mut busy_day = base.clone();
        if let Some(held) = busy_day.attribution.as_mut() {
            held.chunks = vec![winner("messages_api", "model-a"); 4];
            held.repair = Some(winner("messages_api", "model-a"));
            held.pending = vec![winner("messages_api", "model-a")];
        }
        assert_eq!(series_of(&[base.clone(), busy_day]).len(), 1);
        // Populations inside one series.
        let mut populations = Vec::new();
        let mut held = base.clone();
        held.truncated = true;
        populations.push(("truncated", held));
        let mut held = base.clone();
        held.unknowns_source = "merge".into();
        populations.push(("merge", held));
        let mut held = base.clone();
        held.unknowns_capped = true;
        populations.push(("capped", held));
        let mut held = base.clone();
        held.unknowns_reported = false;
        populations.push(("unreported", held));
        for (name, other) in populations {
            let series = series_of(&[base.clone(), other]);
            assert_eq!(series.len(), 1, "{name}");
            assert_eq!(series[0].populations.len(), 2, "a {name} day pooled");
        }
        // A count one record didn't measure takes the population's
        // count away rather than summing what's left.
        let mut partial = base.clone();
        partial.views.citations_attempted = None;
        partial.views.cited_shown_unread_messages = None;
        let held = only_population(&[base.clone(), partial]);
        assert_eq!(held.views.citations_attempted, None);
        assert_eq!(held.rates.citations_standing_of_attempted, None);
        // A summary past the repair bound takes the sourced share
        // away from its population, counts beside it.
        let mut unscanned = base.clone();
        unscanned
            .not_measured
            .push("summary_terms_past_the_repair_bound".into());
        let held = only_population(&[base, unscanned]);
        assert_eq!(held.summary_terms_unmeasured_records, 1);
        assert_eq!(held.rates.sourced_of_summary_terms, None);
    }

    #[test]
    fn mixed_runs_pool_by_summary_and_set_and_the_claim_says_so() {
        // The review's probe, kept whole (`#3457`). The identity is
        // the summary's winner beside the set of winners, so role
        // swaps and fallback shares pool by design; what changed is
        // that every claim now stops there. A test that only checked
        // the splits would let the sentence grow back.
        let p = winner("messages_api", "model-a");
        let f = winner("gemini_api", "model-b");
        let run = |summary: Option<_>, chunks, repair, lookups, pending| RunAttribution {
            summary,
            chunks,
            repair,
            lookups,
            pending,
        };
        let chunks_f = run(
            Some(p.clone()),
            vec![f.clone(); 4],
            None,
            vec![p.clone()],
            Vec::new(),
        );
        for (name, other) in [
            (
                "the same two the other way round",
                run(
                    Some(p.clone()),
                    vec![p.clone(); 4],
                    None,
                    vec![f.clone()],
                    Vec::new(),
                ),
            ),
            (
                "a fallback repair alone",
                run(
                    Some(p.clone()),
                    Vec::new(),
                    Some(f.clone()),
                    Vec::new(),
                    Vec::new(),
                ),
            ),
            (
                "a fallback extracting one pending reply",
                run(
                    Some(p.clone()),
                    Vec::new(),
                    None,
                    Vec::new(),
                    vec![f.clone()],
                ),
            ),
            (
                "one fallback chunk of four",
                run(
                    Some(p.clone()),
                    vec![f.clone(), p.clone(), p.clone(), p.clone()],
                    None,
                    Vec::new(),
                    Vec::new(),
                ),
            ),
            (
                "three fallback chunks of four",
                run(
                    Some(p.clone()),
                    vec![f.clone(), f.clone(), f.clone(), p.clone()],
                    None,
                    Vec::new(),
                    Vec::new(),
                ),
            ),
        ] {
            assert_eq!(
                chunks_f.normalized(),
                other.normalized(),
                "{name} stopped pooling, so the caveats are wrong again"
            );
            // Through the series grouping too, not only the form.
            let base = record(&fixture_day("2026-12-29", "alpha"));
            let mut a = base.clone();
            a.attribution = Some(chunks_f.clone());
            let mut b = base;
            b.attribution = Some(other);
            assert_eq!(series_of(&[a, b]).len(), 1, "{name}");
        }
        assert_eq!(
            chunks_f.normalized().label(),
            "summary messages_api (anthropic)/model-a · mixed \
             (gemini_api/model-b, messages_api (anthropic)/model-a)",
            "the label names the pair it holds and no role it doesn't"
        );
        // What does split: the summary changing hands, either
        // provider answering whole, the same model through another
        // harness, an unknown model, and a busy day one provider
        // answered whole standing with a plain one.
        let summary_f = run(
            Some(f.clone()),
            vec![p.clone()],
            None,
            Vec::new(),
            Vec::new(),
        );
        assert_ne!(chunks_f.normalized(), summary_f.normalized());
        let plain = run(Some(p.clone()), Vec::new(), None, Vec::new(), Vec::new());
        let busy = run(
            Some(p.clone()),
            vec![p.clone(); 4],
            Some(p.clone()),
            vec![p.clone()],
            vec![p.clone()],
        );
        assert_eq!(plain.normalized(), busy.normalized());
        for other in [
            run(Some(f.clone()), Vec::new(), None, Vec::new(), Vec::new()),
            run(
                Some(winner("muse_exec", "model-a")),
                Vec::new(),
                None,
                Vec::new(),
                Vec::new(),
            ),
            run(
                Some(crate::summarize::CallWinner {
                    model: None,
                    ..p.clone()
                }),
                Vec::new(),
                None,
                Vec::new(),
                Vec::new(),
            ),
            RunAttribution::default(),
        ] {
            assert_ne!(plain.normalized(), other.normalized(), "{other:?}");
        }
        // The export's own words, since those are what a reader
        // meets. The old sentence claimed series differing in who
        // answered each call weren't pooled.
        let export = export_window(&[], &[], 0, 0, 7, "2026-12-29").expect("a window");
        let caveats = export.caveats.join("\n");
        assert!(
            caveats.contains("whatever role or share a fallback held")
                && caveats.contains("wrote every chunk shares denominators"),
            "{caveats}"
        );
        assert!(
            !caveats.contains("who answered each model call"),
            "{caveats}"
        );
        assert!(REPORT_USAGE.contains("whatever\nrole or share a fallback held"));
        assert!(!REPORT_USAGE.contains("who answered each model call"));
    }

    #[test]
    fn a_dialect_is_part_of_who_answered_and_an_old_winner_has_none() {
        // `#3457` review: `messages_api` isn't a provider. Anthropic
        // and Vertex serving the same model split, a shape-8 winner
        // with no dialect splits from both and reads as unknown, and
        // the hyphenated slug a lone backend used to write folds to
        // the one spelling rather than becoming a third provider.
        let anthropic = winner("messages_api", "model-a");
        let held_vertex = vertex("model-a");
        let old = crate::summarize::CallWinner {
            backend: "messages-api".into(),
            dialect: None,
            model: Some("model-a".into()),
        };
        let old_failover = crate::summarize::CallWinner {
            backend: "messages_api".into(),
            ..old.clone()
        };
        assert_eq!(old.normalized(), old_failover.normalized());
        assert_eq!(old.label(), "messages_api (dialect unknown)/model-a");
        assert_eq!(held_vertex.label(), "messages_api (vertex)/model-a");
        let base = record(&fixture_day("2026-12-29", "alpha"));
        let series_with = |held: crate::summarize::CallWinner| {
            let mut one = base.clone();
            one.attribution = Some(RunAttribution {
                summary: Some(held),
                ..RunAttribution::default()
            });
            one
        };
        for (a, b) in [
            (anthropic.clone(), held_vertex.clone()),
            (anthropic.clone(), old.clone()),
            (held_vertex, old.clone()),
        ] {
            assert_eq!(
                series_of(&[series_with(a), series_with(b)]).len(),
                2,
                "a dialect, or its absence, pooled"
            );
        }
        // Record shape 9 keeps a shape-8 run apart even where the
        // backend never had a dialect to lose, and the old JSON
        // still reads whole.
        let mut older: serde_json::Value = serde_json::from_str(
            &serde_json::to_string(&series_with(winner("gemini_api", "model-b"))).unwrap(),
        )
        .unwrap();
        older["v"] = serde_json::json!(8);
        older["extractor"] = serde_json::json!("shown-glossary-terms-plus-reported-unknowns/v13");
        let older: UnderstandingRecord =
            serde_json::from_str(&older.to_string()).expect("a shape-8 record still reads");
        assert_eq!(
            series_of(&[series_with(winner("gemini_api", "model-b")), older]).len(),
            2
        );
        // Nothing here denies unknown fields, which is what lets a
        // rollback build read a record, receipt or lookup line this
        // one wrote. The old binary isn't here to ask, so this pins
        // the half this tree controls: a field from a newer build
        // doesn't refuse the record.
        let mut newer: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&base).unwrap()).unwrap();
        newer["a_field_from_later"] = serde_json::json!({"held": true});
        assert!(serde_json::from_str::<UnderstandingRecord>(&newer.to_string()).is_ok());

        // WTF? rows split the same way, and an engine-6 row keeps
        // apart from a known dialect under its own engine.
        let lookup = |engine: &str, held: Option<crate::summarize::CallWinner>| {
            crate::glossary_lookup_log::LookupRecord {
                v: 5,
                ts: "2026-12-29T17:00:00Z".into(),
                engine: engine.into(),
                channel: "alpha".into(),
                caller: Some("reader".into()),
                outcome: "found".into(),
                backend: held.as_ref().map(|one| one.backend.clone()),
                dialect: held.as_ref().and_then(|one| one.dialect.clone()),
                model: held.and_then(|one| one.model),
                ..crate::glossary_lookup_log::LookupRecord::default()
            }
        };
        let export = export_window(
            &[],
            &[
                lookup("wtf-engine-7", Some(anthropic)),
                lookup("wtf-engine-7", Some(vertex("model-a"))),
                lookup("wtf-engine-7", Some(old.clone())),
                lookup("wtf-engine-7", Some(old_failover)),
                lookup("wtf-engine-6", Some(old)),
            ],
            0,
            0,
            7,
            "2026-12-29",
        )
        .expect("a window");
        let rows: Vec<_> = export
            .wtf
            .series
            .iter()
            .map(|row| (row.engine.as_str(), wtf_winner_label(row), row.presses))
            .collect();
        assert_eq!(rows.len(), 4, "{rows:?}");
        assert!(
            rows.contains(&(
                "wtf-engine-7",
                "messages_api (dialect unknown)/model-a".to_owned(),
                2
            )),
            "the two old spellings are one row: {rows:?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.1 == "messages_api (vertex)/model-a"),
            "{rows:?}"
        );
    }

    #[test]
    fn a_quiet_pending_run_names_its_role_and_holds_no_rates() {
        // `#3457` review: pending extraction alone read as a bare
        // provider, and the daily page drew a series break over it.
        let pending = RunAttribution {
            pending: vec![winner("gemini_api", "model-b")],
            ..RunAttribution::default()
        };
        assert_eq!(pending.label(), "pending gemini_api/model-b");
        assert!(pending.normalized().pending_only);
        assert_eq!(pending.normalized().label(), "pending gemini_api/model-b");
        let both = RunAttribution {
            pending: vec![winner("gemini_api", "model-b"), vertex("model-a")],
            ..RunAttribution::default()
        };
        assert_eq!(
            both.normalized().label(),
            "pending mixed (gemini_api/model-b, messages_api (vertex)/model-a)"
        );
        assert_ne!(pending.normalized(), both.normalized());
        assert_ne!(pending.normalized(), RunAttribution::default().normalized());
        // A summarised run that also extracted pending replies isn't
        // pending-only, whatever else it shares.
        let summarised = RunAttribution {
            summary: Some(winner("gemini_api", "model-b")),
            pending: vec![winner("gemini_api", "model-b")],
            ..RunAttribution::default()
        };
        assert!(!summarised.normalized().pending_only);
        assert_ne!(pending.normalized(), summarised.normalized());
    }

    #[test]
    fn the_drilldown_names_terms_and_the_export_doesnt() {
        let records = fixture_records();
        let text = run_report_full(
            &records,
            &fixture_lookups(),
            0,
            0,
            7,
            Some("2026-12-29"),
            false,
            true,
            0,
        )
        .expect("text");
        assert!(text.contains("splice — reported_unknown_defined"), "{text}");
        assert!(text.contains("not in the warm-up"), "{text}");
        assert!(text.contains("quiesce"), "{text}");
        assert!(text.contains("2026-12-23: no data"), "{text}");
        assert!(
            parse_report_args(
                ["--terms", "--json", "/state"]
                    .iter()
                    .map(|held| (*held).to_owned())
            )
            .is_err(),
            "terms don't ride in the export"
        );
        let held = drilldown_records(&records, "channel-secret-alpha", 7, at_day("2026-12-29"));
        assert_eq!(held.len(), 6);
        assert_eq!(held[0].period.1, at_day("2026-12-29"), "newest first");
        assert!(held.iter().all(|record| record.channel.ends_with("alpha")));
    }
}
