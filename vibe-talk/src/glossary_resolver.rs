//! One resolver for what a glossary term means (`#3452`, first slice).
//!
//! WTF?, Daily's unknown terms, a coding agent's reply and the
//! understanding metric used to each keep a piece of the meaning rules:
//! the lookup and its retrieval buckets lived in the HTTP layer, reply
//! extraction filed by weaker rules beside it, and the metric kept its
//! own candidate extractor and closure. This module owns those rules
//! whole, so a surface may spend less without meaning something weaker
//! by "understood". Storage stays where it was ([`crate::glossary`],
//! [`crate::glossary_dynamic`] and the logs), the HTTP routes keep auth,
//! probe admission, redaction, logging and response shaping, Daily keeps
//! its sequencing, warm-up selection, pending question and the manual
//! Ask post, and [`crate::understanding`] keeps denominators, rates,
//! recurrence splits and roll-ups while consuming the pure extractor
//! and closure here.
//!
//! Cheap grounding is the boundary this slice draws. A reviewed entry,
//! a learned entry whose source still links, and a source that
//! explicitly defines the term are cheap; everything else is a miss.
//! The model proposes a term, a definition and a source, and code
//! verifies all three before anything is filed: the term occurs in the
//! seed, the part of the chosen source the model was shown defines
//! rather than uses the term, and the definition's words come from that
//! gloss. Code finds the gloss itself instead of asking the model to
//! quote it, because a quote the model must copy exactly is one more
//! way for a real definition to fail and no extra trust once code has
//! to check it anyway. Usage-only evidence therefore becomes a miss
//! carrying the source messages it found, never a learned row a small
//! model coined. Existing learned rows carry no evidence kind, so
//! tightening new filing doesn't clean old coinages; a held row is
//! trusted while its source still links, and that limit is stated
//! rather than hidden.
//!
//! What this slice deliberately doesn't know: unregistered pidgin
//! inside a definition, direct or deictic references, ambiguous
//! cross-channel definitions, and edges at rest. Dependencies are the
//! registered terms and the candidate names a caller supplies, edges
//! are derived in memory per resolution, and global retrieval still
//! crosses channels exactly as it did before the move.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::auth::Scope;
use crate::catchup::ShownEntry;
use crate::glossary_dynamic::{normalize, DynamicEntry, GlossarySource};
use crate::model::{ChannelId, Message, MessageId};
use crate::ops;
use crate::state::AppState;
use crate::untrusted;

/// A term's identity inside one resolution: [`normalize`]d, with the
/// metric's wrong-case suffix where a case-sensitive definition makes
/// another spelling a different candidate.
pub type TermKey = String;

/// Definition origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// Human-reviewed file.
    Reviewed,
    /// Learned, unreviewed.
    Learned,
}

/// One channel-scoped definition, as a snapshot or a fresh lookup holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Definition {
    /// Term.
    pub term: String,
    /// Meaning.
    pub definition: String,
    /// Origin.
    pub origin: Origin,
    /// A source a reader can still open, or a reviewed file. For a
    /// learned row this is checked, not assumed from the row naming a
    /// source: see [`source_still_links`].
    pub sourced: bool,
    /// Exact case only.
    pub case_sensitive: bool,
    /// The learned row's source, where it has one.
    pub source: Option<GlossarySource>,
}

/// The resources one resolution may spend, counted where they cost.
///
/// The caps used to be a term count in Daily and constants scattered
/// through the lookup. Daily still decides how many terms it sends,
/// because its sequencing isn't this slice's to change, but what those
/// terms may spend — model calls, all-channel retrieval searches and
/// retrieval time — is enforced here across the seeds, with the old
/// per-lookup retrieval caps inside it. There is no definition-request budget because
/// the resolver can't post one; the pending question and the manual
/// Ask keep their own existing bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    /// Model calls across the whole resolution.
    pub model_calls: usize,
    /// All-channel searches across the whole resolution. The thread and
    /// recent-channel scans and the fetched-document search are
    /// cache-only reads of bounded windows, so they don't spend this,
    /// exactly as the query budget counted before.
    pub retrieval_searches: usize,
    /// Retrieval time in milliseconds, checked before each search. A
    /// search already running finishes.
    pub retrieval_ms: u64,
}

impl Budget {
    /// What one lookup spent before the resolver existed: one model
    /// call, [`crate::glossary_query::QUERY_BUDGET`] searches, and the
    /// state's retrieval time budget. WTF? sends this; Daily sends
    /// [`Budget::for_terms`] of it, so neither surface got dearer or
    /// cheaper in the move.
    #[must_use]
    pub fn lookup(state: &AppState) -> Self {
        Self {
            model_calls: 1,
            retrieval_searches: crate::glossary_query::QUERY_BUDGET,
            retrieval_ms: state.glossary_time_budget_ms,
        }
    }

    /// One lookup's budget for each of `terms` terms, shared across the
    /// batch. The per-term retrieval caps still apply inside the
    /// resolver, so a pathological first term can't spend the searches
    /// or retrieval time the later terms were given.
    #[must_use]
    pub fn for_terms(self, terms: usize) -> Self {
        Self {
            model_calls: self.model_calls.saturating_mul(terms),
            retrieval_searches: self.retrieval_searches.saturating_mul(terms),
            retrieval_ms: self
                .retrieval_ms
                .saturating_mul(u64::try_from(terms).unwrap_or(u64::MAX)),
        }
    }

    /// What reply extraction spent before: five search pages and three
    /// candidate replies shown to the model.
    #[must_use]
    pub const fn reply() -> Self {
        Self {
            model_calls: 3,
            retrieval_searches: 5,
            retrieval_ms: u64::MAX,
        }
    }
}

/// What a resolution actually spent of its [`Budget`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Spend {
    /// Model calls made.
    pub model_calls: usize,
    /// All-channel searches run.
    pub retrieval_searches: usize,
    /// Milliseconds spent retrieving.
    pub retrieval_ms: u64,
}

/// An operator probe (`#2232`), as the route admits it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    /// Evidence only: no model call.
    Retrieval,
    /// The whole lookup, but nothing is saved.
    Full,
}

impl Probe {
    /// The log's name for the probe.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Retrieval => "retrieval",
            Self::Full => "full",
        }
    }
}

/// How one surface asks: whose scope retrieval reads with, whether an
/// operator probe stands, and whether a verified definition is filed.
///
/// The scope difference is load-bearing and stays. WTF? reads with the
/// press's write scope; Daily reads with the read scope, so its
/// retrieval writes no read state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    /// Scope retrieval reads with.
    pub caller: Scope,
    /// Operator probe, where the route admitted one.
    pub probe: Option<Probe>,
    /// Whether a verified definition joins the learned glossary.
    pub persist: bool,
}

impl Policy {
    /// A reader's WTF? press, or an operator probe of one. A probe
    /// skips the learned-entry short-circuit and never saves.
    #[must_use]
    pub const fn wtf(probe: Option<Probe>) -> Self {
        Self {
            caller: Scope::Write,
            probe,
            persist: probe.is_none(),
        }
    }

    /// Daily's unattended lookup: read scope, no probe, verified
    /// definitions filed for later warm-ups.
    #[must_use]
    pub const fn daily() -> Self {
        Self {
            caller: Scope::Read,
            probe: None,
            persist: true,
        }
    }
}

/// One thing a caller wants defined.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Seed {
    /// The selected or reported words.
    pub selected: String,
    /// The containing line, where the caller holds one.
    pub context: String,
    /// The message the words stand in, where the caller knows it.
    pub message_id: Option<String>,
}

/// Whether an [`EvidenceRef`] names a message or a fetched document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    /// A cached message.
    Message,
    /// An already-fetched document.
    Document,
}

impl SourceKind {
    /// The page contract's name for the kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Document => "document",
        }
    }
}

/// One source a resolution found, linked the way a reader would open it.
///
/// A usage-only miss carries these, so whoever asks a coding agent next
/// can point at the messages that used the term instead of starting
/// from the bare words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidenceRef {
    /// Message or document.
    pub kind: SourceKind,
    /// Message id or document key.
    pub id: String,
    /// The message's channel; empty for a document.
    pub channel: String,
    /// In-app address for a message, the key itself for a document.
    pub href: String,
    /// Human label, as the popover shows it.
    pub label: String,
}

/// Why a reference dangles, where the resolver can prove one. Ambiguous
/// scope, direct and deictic references aren't here because no
/// extractor finds them yet; claiming them would be a lie in a type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dangling {
    /// No evidence held a definition, or none was supplied.
    NoDefinition,
    /// Evidence used the term without explicitly defining it.
    UsageOnly,
    /// Definitions lean on each other in a circle.
    Cycle,
    /// A dependency doesn't close.
    MissingDependency,
    /// The learned row's source no longer links.
    InaccessibleSource,
    /// The term's lookup failed on infrastructure or the provider.
    LookupError,
}

impl Dangling {
    /// The metric record's name for the reason.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoDefinition => "no_definition",
            Self::UsageOnly => "usage_only",
            Self::Cycle => "cycle",
            Self::MissingDependency => "missing_dependency",
            Self::InaccessibleSource => "inaccessible_source",
            Self::LookupError => "lookup_error",
        }
    }
}

/// Why work wasn't attempted. Unattempted is never unknown: a budget
/// that ran out says nothing about whether the term has a definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unattempted {
    /// The model-call budget was spent before this term's turn.
    ModelBudget,
    /// No model is configured, so only cache hits could answer.
    NoModel,
    /// A retrieval probe stops before the model on purpose.
    RetrievalOnly,
}

/// One node's closure verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// A sourced definition closing over its dependencies to plain
    /// English, which here means no registered or supplied term is left.
    Grounded,
    /// The reference dangles, for a proven reason.
    Dangling(Dangling),
    /// The closure wasn't attempted to completion. A node with a
    /// definition can still read this way when a dependency's turn
    /// never came; [`Node::attempted`] says whether this term itself
    /// was looked up.
    Unattempted(Unattempted),
    /// Too long or too many words to look up at all.
    Ineligible,
}

/// One term in a resolution, with what the resolver holds for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    /// Identity inside the resolution.
    pub key: TermKey,
    /// The term as written.
    pub term: String,
    /// The definition, where one stands.
    pub definition: Option<Definition>,
    /// Closure verdict.
    pub status: Status,
    /// Sources found for it: the chosen one on a hit, the bounded
    /// retrieval set on a miss.
    pub evidence: Vec<EvidenceRef>,
    /// Whether this term itself was looked up or answered from a
    /// snapshot, rather than waiting for a turn that never came.
    pub attempted: bool,
    /// Whether the day's model reported it unknown. A flagged term
    /// can't ground another term, whatever its own definition does.
    pub reported_unknown: bool,
}

/// A dependency: `from`'s definition names `to`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Edge {
    /// The term whose definition does the naming.
    pub from: TermKey,
    /// The term it names.
    pub to: TermKey,
}

/// The pure closure's answer: every node it reached, and the edges
/// between them. Edges live in memory only in this slice.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Closure {
    /// Nodes by key.
    pub nodes: BTreeMap<TermKey, Node>,
    /// Dependency edges.
    pub edges: BTreeSet<Edge>,
}

/// How one seed came back, before a surface shapes its own answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeedState {
    /// A definition stands, cached or freshly verified.
    Found,
    /// No verified definition; `reason` says what was searched.
    NotFound,
    /// A retrieval probe held strong evidence and stopped there.
    Evidence,
    /// The budget ran out before this seed's turn. Never a miss: it
    /// says nothing about whether a definition stands.
    Unattempted,
    /// This seed couldn't be answered at all; `error` says why. Other
    /// seeds in the batch still ran, as Daily's loop always continued.
    Error,
}

impl SeedState {
    /// The name for the state. Only the first three reach the page
    /// contract; a caller turns the other two into its own answer.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Found => "found",
            Self::NotFound => "not_found",
            Self::Evidence => "evidence",
            Self::Unattempted => "unattempted",
            Self::Error => "error",
        }
    }
}

/// One seed's answer. The HTTP route turns this into the page contract
/// and Daily into its term outcome, so the two surfaces can't drift on
/// what the resolver decided.
#[derive(Debug)]
pub struct SeedOutcome {
    /// Found, not found, or probe evidence.
    pub state: SeedState,
    /// The term answered, or the selection on a miss.
    pub term: String,
    /// The definition, where one stands.
    pub definition: Option<String>,
    /// The source it rests on, where it has one.
    pub source: Option<GlossarySource>,
    /// A reviewed or learned entry answered, with no model call.
    pub cached: bool,
    /// A freshly verified definition was filed.
    pub saved: bool,
    /// The honest searched-scope sentence on a miss.
    pub reason: Option<String>,
    /// The seed's node in [`Resolution::nodes`].
    pub key: TermKey,
    /// Sources found, as on the node.
    pub evidence: Vec<EvidenceRef>,
    /// Why this seed failed, where it did.
    pub error: Option<ResolveError>,
}

/// Everything one resolution decided and spent.
#[derive(Debug, Default)]
pub struct Resolution {
    /// One outcome per seed, in the caller's order. A seed's failure
    /// rides on its own outcome and doesn't stop the rest.
    pub seeds: Vec<SeedOutcome>,
    /// Every node reached, seeds and dependencies alike.
    pub nodes: BTreeMap<TermKey, Node>,
    /// Dependency edges between them.
    pub edges: BTreeSet<Edge>,
    /// Resources spent.
    pub spend: Spend,
    /// One lookup record per seed, in caller order. An errored seed's
    /// record keeps an empty outcome, as the old lookup left it, so the
    /// caller stamps the error it answers with. Logging and redaction
    /// stay with the caller.
    pub traces: Vec<crate::glossary_lookup_log::LookupRecord>,
}

/// Why one seed couldn't be answered at all.
#[derive(Debug)]
pub enum ResolveError {
    /// The channel isn't configured.
    UnknownChannel,
    /// The selection is empty, too long, or too many words.
    BadSelection,
    /// There's no model to ask on this deployment.
    NotAvailable,
    /// The model failed or answered in a shape that can't be used.
    Summarizer(crate::summarize::SummaryError),
}

/// Reviewed glossary entries for one channel: the warm-up files the channel
/// loads, parsed. Unreadable files are left out, as the warm-up leaves them.
pub fn reviewed_entries(
    state: &AppState,
    channel_id: Option<&str>,
) -> Vec<crate::glossary::GlossaryEntry> {
    let files = match channel_id {
        Some(id) => {
            let label = state.channel(id).map(|c| c.label).unwrap_or_default();
            crate::catchup::select_warmup_files(&state.config.summaries, id, &label)
        }
        None => state.config.summaries.catchup_warmup_files.clone(),
    };
    let mut entries: Vec<crate::glossary::GlossaryEntry> = Vec::new();
    for path in &files {
        if let Ok(text) = std::fs::read_to_string(path) {
            for entry in crate::glossary::parse_glossary(&text) {
                if !entries
                    .iter()
                    .any(|held| held.term.eq_ignore_ascii_case(&entry.term))
                {
                    entries.push(entry);
                }
            }
        }
    }
    entries
}

/// Learned entries for this deployment, every channel and legacy rows
/// included (empty without a state directory).
pub fn learned_entries(state: &AppState) -> Vec<crate::glossary_dynamic::DynamicEntry> {
    crate::glossary_dynamic::state_dir_of(state.config.storage.path.as_deref())
        .map(|dir| crate::glossary_dynamic::load_entries(&dir))
        .unwrap_or_default()
}

/// Whether a learned row's source still links to something a reader
/// can open, checked cache-only like every other piece of resolver
/// evidence.
///
/// A message source links while its channel is still configured and
/// the message cache still holds the message whole. That doesn't prove
/// a missing message was deleted upstream — the cache is disposable —
/// so the dangling reason is "inaccessible", never "deleted", and the
/// row itself stays on disk for a later lookup to replace. A document
/// source links while the documents index still knows its key, because
/// the fetched copy is bounded and memory-resident while the index
/// entry is what `GET /api/v1/documents/{key}` answers from; requiring
/// the copy would call every document moved after a restart. With no
/// cache open at all the server can't say either way, so a configured
/// channel's message keeps its link rather than every row dangling at
/// once on a storage decision.
pub async fn source_still_links(state: &AppState, source: &GlossarySource) -> bool {
    match source {
        GlossarySource::Message {
            channel, message, ..
        } => {
            state.channel(channel).is_some()
                && (!state.message_cache.cache_open()
                    || state
                        .message_cache
                        .held_message(&ChannelId(channel.clone()), &MessageId(message.clone()))
                        .await
                        .is_some())
        }
        GlossarySource::Document { key, .. } => state.documents.index.get(key).is_some(),
    }
}

/// One learned row in a snapshot, with its source already checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LearnedDefinition {
    /// The row as stored.
    pub row: DynamicEntry,
    /// Whether its source still links; false where it names none.
    pub source_still_links: bool,
}

/// One channel's glossary at one moment: reviewed entries, then the
/// learned rows scoped exactly to the channel.
///
/// Exact-channel scope is the rule the metric, the warm-up and the
/// lookup already shared, because a slug from one project mustn't
/// gloss the same words in another. Legacy unchannelled rows stay
/// out here and still appear in page linking, which reads
/// [`learned_entries`] directly; that survivor isn't this slice's to
/// settle.
#[derive(Clone, Debug, Default)]
pub struct DefinitionSnapshot {
    /// Reviewed entries, first spelling winning across files.
    pub reviewed: Vec<crate::glossary::GlossaryEntry>,
    /// Learned rows for exactly this channel, sources checked.
    pub learned: Vec<LearnedDefinition>,
}

impl DefinitionSnapshot {
    /// Reviewed definitions first, then learned, in the order every
    /// consumer dedupes by. A learned row whose source moved stays in
    /// the snapshot with `sourced: false`, so the metric's candidates
    /// don't change just because its grounding check got honest.
    #[must_use]
    pub fn definitions(&self) -> Vec<Definition> {
        let mut out: Vec<Definition> = self.reviewed.iter().map(reviewed_definition).collect();
        out.extend(self.learned.iter().map(learned_definition));
        out
    }
    /// Definitions by key, reviewed beating learned for the same term.
    #[must_use]
    pub fn by_key(&self) -> BTreeMap<TermKey, Definition> {
        let mut out = BTreeMap::new();
        for definition in self.definitions() {
            out.entry(normalize(&definition.term)).or_insert(definition);
        }
        out
    }
}

/// Take one channel's snapshot, checking every learned source.
///
/// Daily calls this at exactly the point it built its definition list
/// before — after pending replies, before summarising — so the
/// metric's timing doesn't move with the code.
pub async fn snapshot(state: &AppState, channel_id: &str) -> DefinitionSnapshot {
    let reviewed = reviewed_entries(state, Some(channel_id));
    let rows = crate::glossary_dynamic::scoped_to_channel(learned_entries(state), channel_id);
    let mut learned = Vec::with_capacity(rows.len());
    for row in rows {
        let source_still_links = match &row.source {
            Some(source) => source_still_links(state, source).await,
            None => false,
        };
        learned.push(LearnedDefinition {
            row,
            source_still_links,
        });
    }
    DefinitionSnapshot { reviewed, learned }
}

/// How often `term` occurs in `text` as its own words.
///
/// The one term-matching rule the resolver and the metric use, for
/// candidates, dependencies and summary terms alike. Underscores and
/// hyphens join words. The warm-up's ranking keeps its own substring
/// count for now, because changing what the warm-up selects changes
/// summaries and needs evidence of its own; that survivor is named
/// rather than hidden.
pub fn occurrences(text: &str, term: &str, case_sensitive: bool) -> usize {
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

/// One candidate the pure extractor found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// Identity, wrong-case suffix included where one applies.
    pub key: TermKey,
    /// The definition's spelling where one stands, else the reported one.
    pub term: String,
    /// Occurrences in the shown bodies.
    pub occurrences: usize,
    /// Whether the model reported it unknown.
    pub unknown: bool,
}

/// What the pure extractor holds: definitions by key, reported unknowns
/// by key, and the candidates in key order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CandidateSet {
    /// Definitions, first spelling winning.
    pub definitions: BTreeMap<TermKey, Definition>,
    /// Reported unknowns by key; empty where no heading reported any.
    pub unknowns: BTreeMap<TermKey, String>,
    /// Candidates in key order.
    pub candidates: Vec<Candidate>,
}

/// The metric's candidate extractor, moved whole and still pure:
/// definitions occurring in the shown bodies, plus every reported
/// unknown even where it occurs zero times.
///
/// `unknowns` is `None` where the model reported no heading at all,
/// which is a different fact from an empty list and stays one. The
/// extractor's output didn't change in the move — same matching rule,
/// same wrong-case keys, same order. The metric's series still split,
/// because its snapshot now checks whether a learned source links;
/// see [`crate::understanding::EXTRACTOR`].
#[must_use]
pub fn candidates(
    shown: &[ShownEntry],
    definitions: &[Definition],
    unknowns: Option<&[String]>,
) -> CandidateSet {
    let mut by_key: BTreeMap<TermKey, Definition> = BTreeMap::new();
    for definition in definitions {
        by_key
            .entry(normalize(&definition.term))
            .or_insert_with(|| definition.clone());
    }
    let shown = shown
        .iter()
        .map(|entry| entry.body.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    // Wrong case of a case-sensitive definition is not that term.
    let mut reported: BTreeMap<TermKey, String> = BTreeMap::new();
    for term in unknowns.unwrap_or_default() {
        let term = term.trim();
        if term.is_empty() {
            continue;
        }
        let norm = normalize(term);
        let key = match by_key.get(&norm) {
            Some(d) if d.case_sensitive && d.term != term => format!("{norm}\u{1}{term}"),
            _ => norm,
        };
        reported.entry(key).or_insert_with(|| term.to_owned());
    }
    let mut keys = BTreeSet::new();
    let mut occ = BTreeMap::new();
    for (key, definition) in &by_key {
        let n = occurrences(&shown, &definition.term, definition.case_sensitive);
        if n > 0 {
            keys.insert(key.clone());
            occ.insert(key.clone(), n);
        }
    }
    for (key, term) in &reported {
        keys.insert(key.clone());
        occ.entry(key.clone())
            .or_insert_with(|| occurrences(&shown, term, false));
    }
    let candidates = keys
        .into_iter()
        .map(|key| Candidate {
            term: by_key
                .get(&key)
                .map(|d| d.term.clone())
                .or_else(|| reported.get(&key).cloned())
                .unwrap_or_else(|| key.clone()),
            occurrences: occ.get(&key).copied().unwrap_or(0),
            unknown: reported.contains_key(&key),
            key,
        })
        .collect();
    CandidateSet {
        definitions: by_key,
        unknowns: reported,
        candidates,
    }
}

/// The terms one definition names: registered definitions first in key
/// order, then supplied candidate or reported names it also mentions.
///
/// Mentioning itself isn't a dependency, with one exception the metric
/// already had: a term the model reported unknown today, sitting
/// inside its own definition, still can't ground itself. A reported
/// name is checked case-insensitively even where a case-sensitive
/// definition of it didn't match, exactly as the metric's unknown
/// scan did.
fn dependencies_of(
    definitions: &BTreeMap<TermKey, Definition>,
    known: &BTreeMap<TermKey, String>,
    flagged: &BTreeSet<TermKey>,
    key: &str,
    definition: &Definition,
) -> Vec<TermKey> {
    let mut out: Vec<TermKey> = Vec::new();
    for (dep_key, dep) in definitions {
        if dep_key == key {
            continue;
        }
        if occurrences(&definition.definition, &dep.term, dep.case_sensitive) > 0 {
            out.push(dep_key.clone());
        }
    }
    for (dep_key, term) in known {
        if out.contains(dep_key) {
            continue;
        }
        if dep_key == key && !flagged.contains(dep_key) {
            continue;
        }
        if occurrences(&definition.definition, term, false) > 0 {
            out.push(dep_key.clone());
        }
    }
    out
}

struct ClosureWalk<'a> {
    definitions: &'a BTreeMap<TermKey, Definition>,
    known: &'a BTreeMap<TermKey, String>,
    flagged: &'a BTreeSet<TermKey>,
    nodes: BTreeMap<TermKey, Node>,
    edges: BTreeSet<Edge>,
    settled: BTreeMap<TermKey, Status>,
}

impl ClosureWalk<'_> {
    fn ensure(&mut self, key: &str) {
        if self.nodes.contains_key(key) {
            return;
        }
        let definition = self.definitions.get(key).cloned();
        let term = definition
            .as_ref()
            .map(|d| d.term.clone())
            .or_else(|| self.known.get(key).cloned())
            .unwrap_or_else(|| key.to_owned());
        self.nodes.insert(
            key.to_owned(),
            Node {
                key: key.to_owned(),
                term,
                attempted: definition.is_some(),
                definition,
                status: Status::Dangling(Dangling::NoDefinition),
                evidence: Vec::new(),
                reported_unknown: self.flagged.contains(key),
            },
        );
    }

    fn status(&mut self, key: &str, visiting: &mut Vec<TermKey>) -> Status {
        if let Some(held) = self.settled.get(key) {
            return *held;
        }
        if visiting.iter().any(|seen| seen == key) {
            return Status::Dangling(Dangling::Cycle);
        }
        self.ensure(key);
        let node = self.nodes[key].clone();
        let Some(definition) = node.definition else {
            // A miss, an unattempted term or a bare unknown: the node
            // already says which, and nothing here may upgrade it.
            self.settled.insert(key.to_owned(), node.status);
            return node.status;
        };
        if !definition.sourced {
            // The definition isn't trusted, so its words don't become
            // edges either. The metric read an unsourced dependency as
            // a missing one for its parent, and that stays below.
            let status = Status::Dangling(Dangling::InaccessibleSource);
            self.nodes.get_mut(key).expect("ensured").status = status;
            self.settled.insert(key.to_owned(), status);
            return status;
        }
        let deps = dependencies_of(self.definitions, self.known, self.flagged, key, &definition);
        for dep in &deps {
            self.ensure(dep);
            self.edges.insert(Edge {
                from: key.to_owned(),
                to: dep.clone(),
            });
        }
        visiting.push(key.to_owned());
        let mut reason: Option<Dangling> = None;
        let mut unattempted: Option<Unattempted> = None;
        for dep in &deps {
            if dep == key {
                reason.get_or_insert(Dangling::MissingDependency);
                continue;
            }
            match self.status(dep, visiting) {
                Status::Grounded => {
                    if self.flagged.contains(dep) {
                        reason.get_or_insert(Dangling::MissingDependency);
                    }
                }
                // A cycle beats a missing dependency, as it did in the
                // metric: the circle is the fact a reader can act on.
                Status::Dangling(Dangling::Cycle) => reason = Some(Dangling::Cycle),
                Status::Dangling(_) | Status::Ineligible => {
                    if reason != Some(Dangling::Cycle) {
                        reason = Some(Dangling::MissingDependency);
                    }
                }
                Status::Unattempted(why) => {
                    if self.flagged.contains(dep) {
                        if reason != Some(Dangling::Cycle) {
                            reason = Some(Dangling::MissingDependency);
                        }
                    } else {
                        unattempted.get_or_insert(why);
                    }
                }
            }
        }
        visiting.pop();
        // A proven dangling dependency decides the parent even where
        // another dependency's turn never came, because spending more
        // couldn't close it. Only an otherwise-clean closure reads
        // unattempted.
        let status = match (reason, unattempted) {
            (Some(why), _) => Status::Dangling(why),
            (None, Some(why)) => Status::Unattempted(why),
            (None, None) => Status::Grounded,
        };
        self.nodes.get_mut(key).expect("ensured").status = status;
        // A cycle depends on where the walk entered it, so it isn't
        // settled for other callers; everything else is a fact about
        // the definition.
        if status != Status::Dangling(Dangling::Cycle) {
            self.settled.insert(key.to_owned(), status);
        }
        status
    }
}

fn closure_with(
    nodes: BTreeMap<TermKey, Node>,
    definitions: &BTreeMap<TermKey, Definition>,
    known: &BTreeMap<TermKey, String>,
    flagged: &BTreeSet<TermKey>,
    seeds: &[TermKey],
) -> Closure {
    let mut walk = ClosureWalk {
        definitions,
        known,
        flagged,
        nodes,
        edges: BTreeSet::new(),
        settled: BTreeMap::new(),
    };
    let mut keys: Vec<TermKey> = seeds.to_vec();
    for key in walk.nodes.keys() {
        if !keys.contains(key) {
            keys.push(key.clone());
        }
    }
    for key in &keys {
        walk.ensure(key);
        let mut visiting = Vec::new();
        walk.status(key, &mut visiting);
    }
    Closure {
        nodes: walk.nodes,
        edges: walk.edges,
    }
}

/// Close definitions over their dependencies, pure and free of I/O.
///
/// This is the metric's old closure check with the edges and per-node
/// status it never returned. Leaves are plain English, which here
/// means a definition that names no term the glossary or the supplied
/// unknowns hold; that undercounts pidgin nobody has registered yet,
/// and the extractor version says so. A term in `undefined` can't
/// ground another term even where a definition stands, because the
/// day's model couldn't understand it.
#[must_use]
pub fn closure(
    definitions: &BTreeMap<TermKey, Definition>,
    undefined: &BTreeMap<TermKey, String>,
    seeds: &[TermKey],
) -> Closure {
    let flagged: BTreeSet<TermKey> = undefined.keys().cloned().collect();
    closure_with(BTreeMap::new(), definitions, undefined, &flagged, seeds)
}

/// Words that open a status report rather than a gloss. "Row 7: still
/// broken" has a definitional cue and defines nothing, which is why a
/// cue alone was never enough.
const STATUS_FIRST: &[&str] = &[
    "again",
    "already",
    "blocked",
    "broken",
    "currently",
    "deployed",
    "done",
    "down",
    "failed",
    "failing",
    "finished",
    "flaky",
    "green",
    "just",
    "landed",
    "merged",
    "now",
    "passed",
    "passing",
    "ready",
    "red",
    "shipped",
    "soon",
    "still",
    "today",
    "tomorrow",
    "yesterday",
];

/// Words a definition may add around its gloss without the gloss
/// having to carry them.
const GLOSS_STOPWORDS: &[&str] = &[
    "about", "after", "and", "any", "are", "been", "before", "between", "during", "each", "for",
    "from", "had", "has", "have", "here", "how", "into", "its", "not", "one", "our", "over", "per",
    "than", "that", "the", "their", "then", "there", "they", "this", "through", "via", "was",
    "were", "what", "when", "where", "which", "who", "with", "you",
];

fn gloss_words(text: &str) -> Vec<String> {
    crate::glossary_query::match_fold(text)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() >= 3 && !GLOSS_STOPWORDS.contains(word))
        .map(crate::glossary_query::stem)
        .collect()
}

/// Folded quote text for pattern matching, line breaks kept because a
/// term standing alone as a heading defines by the line under it.
/// Emphasis marks go, and a spaced hyphen becomes an em dash before
/// folding would read it as a space.
fn pattern_text(text: &str) -> String {
    text.lines()
        .map(|line| {
            crate::glossary_query::match_fold(&line.replace(" - ", " — ").replace(['*', '`'], ""))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn bounded_spans(text: &str, needle: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if needle.is_empty() {
        return out;
    }
    let mut from = 0;
    while let Some(found) = text[from..].find(needle) {
        let start = from + found;
        let mut end = start + needle.len();
        let before_ok = text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let mut after = text[end..].chars();
        let after_ok = match after.next() {
            None => true,
            Some('s') if after.next().is_none_or(|c| !c.is_alphanumeric()) => {
                end += 1;
                true
            }
            Some(c) => !c.is_alphanumeric(),
        };
        if before_ok && after_ok {
            out.push((start, end));
        }
        from = start + text[start..].chars().next().map_or(1, char::len_utf8);
        if from >= text.len() {
            break;
        }
    }
    out
}

/// The gloss one occurrence of a term carries, where the words around
/// it define rather than use it. The bool says the gloss came from a
/// descriptive heading, whose preposition opening is its shape rather
/// than a status ("Memory safety in guest-memory access, which …").
fn gloss_at(text: &str, start: usize, end: usize) -> Option<(String, bool)> {
    let before = &text[..start];
    let tail = text[end..].trim_start_matches(['"', '\'', '”', '’']);
    let line_before = before.rsplit('\n').next().unwrap_or_default();
    let heading = line_before
        .trim_matches(|c: char| c.is_whitespace() || "#->".contains(c))
        .is_empty();
    // A term alone as a heading, defined by what follows it.
    if heading && tail.starts_with('\n') {
        return Some((tail[1..].to_owned(), false));
    }
    for cue in [
        " means is ",
        " is short for ",
        " refers to ",
        " refer to ",
        " stands for ",
        " short for ",
        " we mean ",
        " denotes ",
        " describes ",
        " means ",
        " mean ",
        " names ",
        " is ",
        " are ",
        " was ",
        " were ",
    ] {
        if let Some(gloss) = tail.strip_prefix(cue) {
            return Some((gloss.to_owned(), false));
        }
    }
    if let Some(rest) = tail.strip_prefix(" (").or_else(|| tail.strip_prefix('(')) {
        if let Some(close) = rest.find(')') {
            return Some((rest[..close].to_owned(), false));
        }
    }
    for separator in [":", " =", "=", " —", " –", " |"] {
        if let Some(gloss) = tail.strip_prefix(separator) {
            return Some((gloss.trim_start().to_owned(), false));
        }
    }
    for cue in [", i.e. ", ", that is ", ", which ", ", who "] {
        if let Some(gloss) = tail.strip_prefix(cue) {
            return Some((gloss.to_owned(), false));
        }
    }
    // An appositive: "Row 7, the alpha gate test, is green".
    for cue in [", a ", ", an ", ", the "] {
        if let Some(rest) = tail.strip_prefix(cue) {
            let article = cue.trim_matches(|c: char| c == ',' || c == ' ');
            // The appositive ends at its closing comma; what follows is
            // the sentence resuming, often a status.
            let rest = rest.split(',').next().unwrap_or_default();
            return Some((format!("{article} {rest}"), false));
        }
    }
    // A descriptive heading with a relative clause. The clause is what
    // separates it from a term merely standing in a sentence, and the
    // gloss stops where a colon turns the heading into a list.
    if heading
        && [" in ", " of ", " for ", " that ", " which "]
            .iter()
            .any(|cue| tail.starts_with(cue))
        && [", which ", ", who ", " that "]
            .iter()
            .any(|cue| tail.contains(cue))
    {
        let gloss = tail.split([':', '\n']).next().unwrap_or_default();
        return Some((gloss.trim_start().to_owned(), true));
    }
    // The reverse shapes, where the gloss stands in front.
    for cue in ["called ", "known as ", "named "] {
        if let Some(head) = before.strip_suffix(cue) {
            let gloss = head
                .rsplit(['.', '\n', ';'])
                .next()
                .unwrap_or_default()
                .trim();
            if !gloss.is_empty() {
                return Some((gloss.to_owned(), false));
            }
        }
    }
    None
}

/// Bound a gloss to the clause that carries it: a definition's words
/// must come from its own sentence, not from whatever the source said
/// next.
fn bounded_gloss(gloss: &str) -> &str {
    let mut end = gloss.len();
    for mark in ["\n\n", ". ", ";\n", "! ", "? "] {
        if let Some(at) = gloss.find(mark) {
            end = end.min(at + usize::from(mark == ". "));
        }
    }
    // One line, unless the gloss opened on the line under a heading and
    // that line is the definition. Either way the first line holds it,
    // because sources here are messages and snippets, not wrapped books.
    if let Some(at) = gloss.find('\n') {
        // Keep a following line only where the first is too short to be
        // a gloss at all, as with a heading over a short lead-in.
        if gloss[..at].split_whitespace().count() >= 3 {
            end = end.min(at);
        }
    }
    &gloss[..end]
}

/// Whether `source` explicitly defines `term`, and `definition` is the
/// gloss it carries rather than a meaning the model coined around it.
///
/// `source` is the part of the chosen source the model was actually
/// shown, so a source that fell off the evidence cut can't define
/// anything. Code checks three things, because each one alone has a
/// hole the old lookup fell through. The term stands in the source on
/// word boundaries. The words around it take a defining shape, with
/// status openings refused, so "Row 7: still broken" and "the
/// frobnicator exploded again" are usages however confidently the
/// model answers. And at least two thirds of the definition's content
/// words come from that gloss, so a real definition can't launder an
/// invented meaning.
///
/// This is a structural check, not understanding. A status written as
/// a noun phrase ("Row 7: the broken widget build, again") can still
/// pass, and a genuine definition in a shape nobody listed — "the
/// Zephyr cache keeps runner results", say — becomes a miss carrying
/// its sources. Both failures are visible and neither files a coinage
/// from bare usage, which is the trade this slice makes on purpose.
#[must_use]
pub fn explicit_definition(term: &str, definition: &str, source: &str) -> bool {
    let text = pattern_text(source);
    let needle = crate::glossary_query::match_fold(term);
    let term_words = gloss_words(term);
    let wanted: Vec<String> = gloss_words(definition)
        .into_iter()
        .filter(|word| !term_words.contains(word))
        .collect();
    if wanted.len() < 2 {
        return false;
    }
    bounded_spans(&text, &needle)
        .into_iter()
        .any(|(start, end)| {
            let Some((gloss, descriptive)) = gloss_at(&text, start, end) else {
                return false;
            };
            let gloss = bounded_gloss(&gloss).to_owned();
            let first = gloss
                .split(|c: char| !c.is_alphanumeric())
                .find(|word| !word.is_empty())
                .unwrap_or_default();
            if STATUS_FIRST.contains(&first)
                || (!descriptive
                    && ["in", "on", "at", "under", "over", "behind", "ahead", "to"]
                        .contains(&first))
            {
                return false;
            }
            let held = gloss_words(&gloss);
            if held.len() < 2 {
                return false;
            }
            let supported = wanted.iter().filter(|word| held.contains(word)).count();
            supported >= 2 && supported * 3 >= wanted.len() * 2
        })
}

/// Whether the model's term is the seed's own words, on word boundaries
/// with hyphens read as spaces. A model that answers about a term the
/// reader didn't select has answered a different question.
fn term_in_seed(term: &str, selected: &str, head: &str) -> bool {
    let needle = crate::glossary_query::match_fold(term);
    [selected, head].iter().any(|text| {
        crate::glossary_query::bounded_contains(&crate::glossary_query::match_fold(text), &needle)
    })
}

/// What one retrieval gathered: the capped candidate set plus the
/// human-readable scope for the not-found answer (`#2189`, `#2232`).
struct GlossaryRetrieval {
    /// Candidates in evidence order: thread, channel history, link-target,
    /// then global.
    hits: Vec<Message>,
    /// One logged line per candidate, in the same order.
    meta: Vec<crate::glossary_lookup_log::LoggedCandidate>,
    /// Candidates naming the head on word boundaries with a definitional cue.
    strong: usize,
    /// `no definition found; searched …` for a miss.
    reason: String,
}

/// The newest messages of the pressed channel scanned for the head (`#2232`).
const GLOSSARY_CHANNEL_RECENT_WINDOW: usize = 300;
/// Reserved slots per bucket; twelve candidates in all.
const GLOSSARY_BUCKET_SLOTS: usize = 4;
/// Total candidates handed to the model.
const GLOSSARY_MAX_CANDIDATES: usize = 12;

/// Folded word set of a selection with hyphens read as spaces (`#2189`).
fn glossary_word_set(selected: &str) -> Vec<String> {
    crate::search_query::fold(&selected.replace('-', " "))
        .split(' ')
        .map(crate::glossary_query::clean_word)
        .filter(|w| !w.is_empty())
        .collect()
}

/// Whether folded `text` holds every word of `words`, stem-insensitively.
fn glossary_holds(text: &str, words: &[String]) -> bool {
    !words.is_empty()
        && words.iter().all(|word| {
            text.contains(word.as_str())
                || text.contains(crate::glossary_query::stem(word).as_str())
        })
}

/// Definitional-fit score of one candidate (`#2189`): phrase adjacency and
/// definitional cues beat scattered single-word matches.
fn glossary_score(message: &Message, words: &[String], phrases: &[String]) -> i32 {
    let text = crate::search_query::fold(&message.content);
    let matched = words
        .iter()
        .filter(|word| {
            text.contains(word.as_str())
                || text.contains(crate::glossary_query::stem(word).as_str())
        })
        .count() as i32;
    let mut score = matched * 10;
    if phrases
        .iter()
        .any(|phrase| !phrase.is_empty() && text.contains(phrase.as_str()))
    {
        score += 25;
    }
    if text.contains(" is ") || text.contains(" are ") || text.contains(" means ") {
        score += 8;
    }
    if matched <= 1 && words.len() > 1 {
        score -= 12;
    }
    score
}

/// How one candidate fits the selection's head (`#2232`).
struct HeadFit {
    score: i32,
    head_match: bool,
    strong: bool,
    /// An ordinal head's label with another number ("Row 70" for "Row 7").
    conflicts: bool,
}

/// The selection's head and qualifier, folded for matching (`#2232`).
struct HeadTarget {
    head: String,
    label: Option<String>,
    qualifier_words: Vec<String>,
    words: Vec<String>,
    phrases: Vec<String>,
}

impl HeadTarget {
    fn new(selected: &str, split: &crate::glossary_query::HeadSplit) -> Self {
        let head = crate::glossary_query::match_fold(&split.head);
        let label = crate::glossary_query::is_ordinal_head(&split.head)
            .then(|| head.split(' ').next().unwrap_or_default().to_owned());
        let qualifier_words = split
            .qualifier
            .as_deref()
            .map(glossary_word_set)
            .unwrap_or_default()
            .into_iter()
            .filter(|w| crate::glossary_query::is_informative(w))
            .collect();
        Self {
            head,
            label,
            qualifier_words,
            words: glossary_word_set(selected),
            phrases: vec![
                crate::search_query::fold(&selected.replace('-', " ")),
                crate::search_query::fold(selected),
                selected.replace(['-', ' '], "").to_lowercase(),
            ],
        }
    }

    fn fit(&self, message: &Message) -> HeadFit {
        let text = crate::glossary_query::match_fold(&message.content);
        let head_match = crate::glossary_query::bounded_contains(&text, &self.head);
        let defines = head_match && crate::glossary_query::defines_head(&text, &self.head);
        let mut score = glossary_score(message, &self.words, &self.phrases);
        if head_match {
            score += 20;
        }
        if defines {
            score += 20;
        }
        score += 4 * self
            .qualifier_words
            .iter()
            .filter(|w| text.contains(w.as_str()))
            .count() as i32;
        let conflicts = !head_match
            && self
                .label
                .as_deref()
                .is_some_and(|label| crate::glossary_query::bounded_contains(&text, label));
        HeadFit {
            score,
            head_match,
            strong: defines,
            conflicts,
        }
    }
}

fn glossary_candidate(
    message: &Message,
    bucket: &str,
    fit: &HeadFit,
) -> crate::glossary_lookup_log::LoggedCandidate {
    crate::glossary_lookup_log::LoggedCandidate {
        id: message.id.as_str().to_owned(),
        channel: message.channel_id.as_str().to_owned(),
        bucket: bucket.to_owned(),
        score: fit.score,
        head_match: fit.head_match,
    }
}

/// Link-target keys in `text` (`#2189`): only real link targets — URLs and
/// diff/task-style ids as linked in the text. Author handles, dates and
/// other letter+digit words are not links and never become keys.
fn glossary_link_tokens(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in text
        .split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | ','))
    {
        let token = raw.trim_matches(|c| matches!(c, '.' | ';' | ':' | '!' | '?'));
        let is_url = token.starts_with("http://") || token.starts_with("https://");
        let is_id = {
            let upper: String = token
                .chars()
                .take_while(|c| c.is_ascii_alphabetic() || *c == '-')
                .collect();
            let digits = token.chars().filter(|c| c.is_ascii_digit()).count();
            token.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                && upper.chars().all(|c| c.is_ascii_uppercase() || c == '-')
                && digits >= 3
                && token.len() >= 5
                && token
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '/')
        };
        if (is_url || is_id) && !out.iter().any(|held: &String| held == token) {
            out.push(token.to_owned());
        }
        if out.len() >= 5 {
            break;
        }
    }
    out
}

/// "a", "a and b", "a, b and c".
fn glossary_and_list(items: &[String]) -> String {
    match items.len() {
        0 => String::new(),
        1 => items[0].clone(),
        n => format!("{} and {}", items[..n - 1].join(", "), items[n - 1]),
    }
}

/// Cache-only retrieval with reserved buckets (`#2189`, `#2232`): the
/// selection's own thread, then the pressed channel's recent history scanned
/// for the head noun phrase on word boundaries, then link-target hits, then
/// global searches planned head-first ([`crate::glossary_query::plan`]),
/// twelve candidates in all. Searching stops early once enough strong
/// candidates are held, and never runs more than
/// [`crate::glossary_query::QUERY_BUDGET`] all-channel searches, the
/// resolution's remaining searches, or past the tighter of the state's
/// time budget and the resolution's remaining retrieval time. Every
/// search and candidate is recorded in `trace`, and what it spent
/// joins `spend`.
#[allow(clippy::too_many_arguments)]
async fn glossary_retrieval(
    state: &AppState,
    caller: Scope,
    channel_id: &str,
    selected: &str,
    context: &str,
    message_id: Option<&str>,
    budget: Budget,
    spend: &mut Spend,
    trace: &mut crate::glossary_lookup_log::LookupRecord,
) -> GlossaryRetrieval {
    use crate::glossary_lookup_log::LoggedQuery;
    use crate::glossary_query as gq;
    let started = std::time::Instant::now();
    // The old per-lookup caps, narrowed by what the resolution has left:
    // a batch budget can't let its first term spend the rest.
    let search_cap = crate::glossary_query::QUERY_BUDGET.min(
        budget
            .retrieval_searches
            .saturating_sub(spend.retrieval_searches),
    );
    let time_cap = state
        .glossary_time_budget_ms
        .min(budget.retrieval_ms.saturating_sub(spend.retrieval_ms));
    let split = gq::split_head(selected);
    trace.head = split.head.clone();
    trace.qualifier = split.qualifier.clone();
    let target = HeadTarget::new(selected, &split);
    let channels = state.all_channels();
    let search = async |q: &str, limit: usize| -> Vec<Message> {
        crate::server_search::search(
            state,
            caller,
            channels.clone(),
            &crate::server_search::Ask {
                q: q.to_owned(),
                tz: None,
                below_ms: None,
                limit: Some(limit),
            },
        )
        .await
        .map(|answer| answer.hits)
        .unwrap_or_default()
    };
    let mut strong = 0usize;
    // Thread-first: resolve the selected message from the cache alone.
    let mut thread_hits: Vec<(HeadFit, Message)> = Vec::new();
    let selected_message = match message_id {
        Some(id) if !id.is_empty() => {
            state
                .message_cache
                .held_message(&ChannelId(channel_id.to_owned()), &MessageId(id.to_owned()))
                .await
        }
        _ => None,
    };
    if let Some(held) = &selected_message {
        if let Some(thread) = held.thread.as_ref().map(|t| t.id.clone()) {
            if let Ok(fetched) = ops::catchup_fetch(
                state,
                caller,
                ops::CatchupWindowRequest::thread(channel_id, &thread, 64),
            )
            .await
            {
                trace.buckets.thread_searched = true;
                let mut scored: Vec<(HeadFit, Message)> = fetched
                    .messages
                    .into_iter()
                    .filter(|m| {
                        glossary_holds(&crate::search_query::fold(&m.content), &target.words)
                            || gq::bounded_contains(&gq::match_fold(&m.content), &target.head)
                    })
                    .map(|m| (target.fit(&m), m))
                    .filter(|(fit, _)| !fit.conflicts)
                    .collect();
                scored.sort_by_key(|(fit, m)| (fit.score, m.created_ms().unwrap_or(0)));
                scored.reverse();
                thread_hits = scored.into_iter().take(GLOSSARY_BUCKET_SLOTS).collect();
            }
        }
    }
    let held_ids = |lists: &[&Vec<(HeadFit, Message)>], id: &MessageId| {
        lists
            .iter()
            .any(|list| list.iter().any(|(_, held)| &held.id == id))
    };
    // `#2232`: the pressed channel's own recent history, scanned for the head
    // on word boundaries. Cache-only; the selected message itself is skipped.
    let mut recent_hits: Vec<(HeadFit, Message)> = Vec::new();
    if let Ok(fetched) = ops::catchup_fetch(
        state,
        caller,
        ops::CatchupWindowRequest::channel(
            channel_id,
            crate::threads::TimelineView::Main,
            GLOSSARY_CHANNEL_RECENT_WINDOW,
        ),
    )
    .await
    {
        trace.buckets.channel_recent_scanned = fetched.messages.len();
        let mut scored: Vec<(HeadFit, Message)> = fetched
            .messages
            .into_iter()
            .filter(|m| message_id != Some(m.id.as_str()))
            .filter(|m| !held_ids(&[&thread_hits], &m.id))
            .map(|m| (target.fit(&m), m))
            .filter(|(fit, _)| fit.head_match)
            .collect();
        scored.sort_by_key(|(fit, m)| (fit.score, m.created_ms().unwrap_or(0)));
        scored.reverse();
        recent_hits = scored.into_iter().take(GLOSSARY_BUCKET_SLOTS).collect();
    }
    strong += thread_hits.iter().filter(|(fit, _)| fit.strong).count();
    strong += recent_hits.iter().filter(|(fit, _)| fit.strong).count();
    // Link-target keys from the containing line and the held message.
    let mut token_text = context.to_owned();
    if let Some(held) = &selected_message {
        token_text.push(' ');
        token_text.push_str(&held.content);
    }
    token_text.push(' ');
    token_text.push_str(selected);
    let tokens = glossary_link_tokens(&token_text);
    trace.buckets.link_keys = tokens.len();
    let mut searches = 0usize;
    let elapsed = |started: std::time::Instant| {
        u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
    };
    let mut link_hits: Vec<(HeadFit, Message)> = Vec::new();
    for token in tokens.iter().take(gq::LINK_QUERY_BUDGET) {
        if let Err(stop) =
            gq::next_search_allowed(searches, elapsed(started), 0, search_cap, time_cap)
        {
            trace.stopped = Some(stop.as_str().to_owned());
            break;
        }
        let began = std::time::Instant::now();
        let found = search(token, 6).await;
        searches += 1;
        let mut kept = 0;
        for hit in &found {
            let folded = crate::search_query::fold(&hit.content);
            if folded.contains(&token.to_lowercase())
                && !held_ids(&[&thread_hits, &recent_hits, &link_hits], &hit.id)
                && link_hits.len() < GLOSSARY_BUCKET_SLOTS
            {
                link_hits.push((target.fit(hit), hit.clone()));
                kept += 1;
            }
        }
        trace.queries.push(LoggedQuery {
            q: token.clone(),
            kind: "link".to_owned(),
            hits: found.len(),
            kept,
            ms: elapsed(began),
        });
        if link_hits.len() >= GLOSSARY_BUCKET_SLOTS {
            break;
        }
    }
    strong += link_hits.iter().filter(|(fit, _)| fit.strong).count();
    // Global searches, head first, rarity-weighted by definitional fit.
    let mut global: Vec<(HeadFit, Message)> = Vec::new();
    let mut searched_for: Vec<String> = Vec::new();
    if trace.stopped.is_none() {
        for planned in gq::plan(selected) {
            if let Err(stop) =
                gq::next_search_allowed(searches, elapsed(started), strong, search_cap, time_cap)
            {
                trace.stopped = Some(stop.as_str().to_owned());
                break;
            }
            let began = std::time::Instant::now();
            let found = search(&planned.query, 12).await;
            searches += 1;
            searched_for.push(planned.human.clone());
            let mut kept = 0;
            for hit in found.iter() {
                if held_ids(&[&thread_hits, &recent_hits, &link_hits, &global], &hit.id) {
                    continue;
                }
                let mut fit = target.fit(hit);
                if fit.conflicts {
                    continue;
                }
                fit.score += i32::from(hit.channel_id.as_str() == channel_id) * 3;
                if fit.strong {
                    strong += 1;
                }
                global.push((fit, hit.clone()));
                kept += 1;
            }
            trace.queries.push(LoggedQuery {
                q: planned.human.clone(),
                kind: planned.kind.as_str().to_owned(),
                hits: found.len(),
                kept,
                ms: elapsed(began),
            });
        }
    }
    global.sort_by_key(|(fit, m)| (fit.score, m.created_ms().unwrap_or(0)));
    global.reverse();
    trace.buckets.thread = thread_hits.len();
    trace.buckets.channel_recent = recent_hits.len();
    trace.buckets.link = link_hits.len();
    let mut hits: Vec<Message> = Vec::new();
    let mut meta = Vec::new();
    for (bucket, list) in [
        ("thread", thread_hits),
        ("channel_recent", recent_hits),
        ("link", link_hits),
        ("global", global),
    ] {
        for (fit, message) in list {
            if hits.len() >= GLOSSARY_MAX_CANDIDATES {
                break;
            }
            if bucket == "global" {
                trace.buckets.global += 1;
            }
            meta.push(glossary_candidate(&message, bucket, &fit));
            hits.push(message);
        }
    }
    // The honest not-found sentence: the searches that actually ran.
    let mut quoted: Vec<String> = searched_for
        .iter()
        .take(5)
        .map(|q| format!("\"{q}\""))
        .collect();
    if searched_for.len() > 5 {
        quoted.push(format!("{} shorter forms", searched_for.len() - 5));
    }
    let mut also: Vec<String> = Vec::new();
    if trace.buckets.thread_searched {
        also.push("searched its thread".to_owned());
    }
    if trace.buckets.channel_recent_scanned > 0 && !split.head.is_empty() {
        also.push(format!(
            "scanned this channel's recent messages for \"{}\"",
            split.head
        ));
    }
    if !tokens.is_empty() {
        also.push("followed the links in this message".to_owned());
    }
    let tail = if also.is_empty() {
        "this message has no thread or links to follow".to_owned()
    } else {
        format!("I also {}", glossary_and_list(&also))
    };
    let reason = if quoted.is_empty() {
        format!("I searched no messages beyond this channel; {tail}.")
    } else {
        format!(
            "I searched recent messages and fetched documents for {}; {tail}.",
            glossary_and_list(&quoted)
        )
    };
    trace.ms.retrieval = elapsed(started);
    spend.retrieval_searches += searches;
    spend.retrieval_ms = spend.retrieval_ms.saturating_add(trace.ms.retrieval);
    GlossaryRetrieval {
        hits,
        meta,
        strong,
        reason,
    }
}

/// A message as a reader would open it.
fn message_evidence(state: &AppState, message: &Message) -> EvidenceRef {
    let provider = state
        .channel(message.channel_id.as_str())
        .and_then(|c| c.provider)
        .unwrap_or_else(|| "discord".to_owned());
    EvidenceRef {
        kind: SourceKind::Message,
        id: message.id.as_str().to_owned(),
        channel: message.channel_id.as_str().to_owned(),
        href: crate::catchup::message_link(
            &provider,
            message.channel_id.as_str(),
            "all",
            None,
            &message.id,
            message.thread.as_ref().map(|t| t.id.as_str()),
        ),
        label: if message.spoken_time.is_empty() {
            format!("message, {}", message.timestamp)
        } else {
            format!("message, {}", message.spoken_time)
        },
    }
}

fn document_evidence(hit: &crate::documents::DocSearchHit) -> EvidenceRef {
    EvidenceRef {
        kind: SourceKind::Document,
        id: hit.key.clone(),
        channel: String::new(),
        href: hit.key.clone(),
        label: format!("document: {}", hit.title),
    }
}

fn source_evidence(source: &GlossarySource) -> EvidenceRef {
    match source {
        GlossarySource::Message {
            channel,
            message,
            href,
            label,
        } => EvidenceRef {
            kind: SourceKind::Message,
            id: message.clone(),
            channel: channel.clone(),
            href: href.clone(),
            label: label.clone(),
        },
        GlossarySource::Document {
            key, href, label, ..
        } => EvidenceRef {
            kind: SourceKind::Document,
            id: key.clone(),
            channel: String::new(),
            href: href.clone(),
            label: label.clone(),
        },
    }
}

fn bare_node(term: &str, status: Status, attempted: bool) -> Node {
    Node {
        key: normalize(term),
        term: term.to_owned(),
        definition: None,
        status,
        evidence: Vec::new(),
        attempted,
        reported_unknown: false,
    }
}

fn defined_node(definition: Definition, evidence: Vec<EvidenceRef>) -> Node {
    Node {
        key: normalize(&definition.term),
        term: definition.term.clone(),
        definition: Some(definition),
        // The closure settles this once every seed has run.
        status: Status::Dangling(Dangling::NoDefinition),
        evidence,
        attempted: true,
        reported_unknown: false,
    }
}

struct SeedResult {
    outcome: SeedOutcome,
    node: Node,
    fresh: Option<Definition>,
}

fn seed_result(
    state: SeedState,
    node: Node,
    cached: bool,
    saved: bool,
    reason: Option<String>,
    error: Option<ResolveError>,
    fresh: Option<Definition>,
) -> SeedResult {
    SeedResult {
        outcome: SeedOutcome {
            state,
            term: node.term.clone(),
            definition: node.definition.as_ref().map(|d| d.definition.clone()),
            source: node.definition.as_ref().and_then(|d| d.source.clone()),
            cached,
            saved,
            reason,
            key: node.key.clone(),
            evidence: node.evidence.clone(),
            error,
        },
        node,
        fresh,
    }
}

fn miss(selected: &str, why: Dangling, reason: &str, evidence: Vec<EvidenceRef>) -> SeedResult {
    let mut node = bare_node(selected, Status::Dangling(why), true);
    node.evidence = evidence;
    seed_result(
        SeedState::NotFound,
        node,
        false,
        false,
        Some(reason.to_owned()),
        None,
        None,
    )
}

fn seed_error(node: Node, error: ResolveError) -> SeedResult {
    seed_result(
        SeedState::Error,
        node,
        false,
        false,
        None,
        Some(error),
        None,
    )
}

/// One evidence source as the model was shown it. `check` is the part
/// that survived the evidence cut, which is all that may define a term.
struct ShownSource {
    reference: EvidenceRef,
    check: String,
    message: Option<Message>,
    document: Option<crate::documents::DocSearchHit>,
}

/// The evidence text and its sources, cut exactly as the old lookup cut
/// them: 400 characters per source, 6,000 in all.
fn shown_evidence(
    state: &AppState,
    hits: &[Message],
    docs: &[crate::documents::DocSearchHit],
) -> (String, Vec<ShownSource>) {
    const EVIDENCE_CHARS: usize = 6000;
    let mut evidence = String::new();
    let mut pending: Vec<(ShownSource, usize, String, Option<String>)> = Vec::new();
    for message in hits {
        let label = if message.spoken_time.is_empty() {
            message.timestamp.clone()
        } else {
            message.spoken_time.clone()
        };
        let header = format!(
            "[msg id={} channel={} at={} by={}] ",
            message.id.as_str(),
            message.channel_id.as_str(),
            label,
            message.author
        );
        let body: String = message.content.chars().take(400).collect();
        let start = evidence.chars().count() + header.chars().count();
        evidence.push_str(&header);
        evidence.push_str(&body);
        evidence.push('\n');
        pending.push((
            ShownSource {
                reference: message_evidence(state, message),
                check: String::new(),
                message: Some(message.clone()),
                document: None,
            },
            start,
            body,
            None,
        ));
    }
    for hit in docs {
        let header = format!("[doc key={} title={}] ", hit.key, hit.title);
        let body: String = hit.snippet.chars().take(400).collect();
        let start = evidence.chars().count() + header.chars().count();
        evidence.push_str(&header);
        evidence.push_str(&body);
        evidence.push('\n');
        pending.push((
            ShownSource {
                reference: document_evidence(hit),
                check: String::new(),
                message: None,
                document: Some(hit.clone()),
            },
            start,
            body,
            Some(hit.title.clone()),
        ));
    }
    let sources = pending
        .into_iter()
        .map(|(mut source, start, body, title)| {
            let room = EVIDENCE_CHARS.saturating_sub(start);
            let seen: String = body.chars().take(room).collect();
            source.check = match title {
                // A document's title stood in the evidence too, and a
                // title over its snippet is a heading shape.
                Some(title) if !seen.is_empty() => format!("{title}\n{seen}"),
                _ => seen,
            };
            source
        })
        .collect();
    (evidence.chars().take(EVIDENCE_CHARS).collect(), sources)
}

fn evidence_mentions(sources: &[ShownSource], term: &str, head: &str) -> bool {
    sources.iter().any(|source| {
        let text = crate::glossary_query::match_fold(&source.check);
        [term, head].iter().any(|name| {
            !name.is_empty()
                && crate::glossary_query::bounded_contains(
                    &text,
                    &crate::glossary_query::match_fold(name),
                )
        })
    })
}

fn miss_reason(sources: &[ShownSource], term: &str, head: &str) -> Dangling {
    if evidence_mentions(sources, term, head) {
        Dangling::UsageOnly
    } else {
        Dangling::NoDefinition
    }
}

/// The first learned row a selection names, longest word span first, as
/// the old selection probe chose it. A moved row still wins its
/// span: the caller falls through to retrieval for that term rather
/// than answering with a shorter, more generic one.
fn learned_for_selection<'a>(
    snapshot: &'a DefinitionSnapshot,
    selected: &str,
) -> Option<&'a LearnedDefinition> {
    let words: Vec<&str> = selected.split_whitespace().collect();
    for take in (1..=words.len()).rev() {
        for start in 0..=(words.len() - take) {
            let candidate = normalize(&words[start..start + take].join(" "));
            if let Some(held) = snapshot.learned.iter().find(|h| h.row.norm == candidate) {
                return Some(held);
            }
        }
    }
    None
}

fn reviewed_definition(entry: &crate::glossary::GlossaryEntry) -> Definition {
    Definition {
        term: entry.term.clone(),
        definition: entry.definition.clone(),
        origin: Origin::Reviewed,
        sourced: true,
        case_sensitive: entry.case_sensitive,
        source: None,
    }
}

fn learned_definition(held: &LearnedDefinition) -> Definition {
    Definition {
        term: held.row.term.clone(),
        definition: held.row.definition.clone(),
        origin: Origin::Learned,
        sourced: held.source_still_links,
        case_sensitive: held.row.case_sensitive,
        source: held.row.source.clone(),
    }
}

fn cached_result(
    definition: Definition,
    outcome: &str,
    cached: bool,
    trace: &mut crate::glossary_lookup_log::LookupRecord,
) -> SeedResult {
    trace.outcome = outcome.to_owned();
    trace.term = Some(definition.term.clone());
    trace.definition = Some(definition.definition.clone());
    let evidence = definition
        .source
        .as_ref()
        .map(|source| vec![source_evidence(source)])
        .unwrap_or_default();
    seed_result(
        SeedState::Found,
        defined_node(definition, evidence),
        cached,
        false,
        None,
        None,
        None,
    )
}

fn bad_selection(selected: &str) -> bool {
    selected.is_empty()
        || selected.chars().count() > crate::glossary_dynamic::MAX_SELECTION_CHARS
        || selected.split_whitespace().count() > crate::glossary_dynamic::MAX_TERM_WORDS
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn resolve_seed(
    state: &AppState,
    channel_id: &str,
    seed: &Seed,
    snapshot: &mut DefinitionSnapshot,
    budget: Budget,
    policy: Policy,
    spend: &mut Spend,
    trace: &mut crate::glossary_lookup_log::LookupRecord,
) -> SeedResult {
    use crate::glossary_dynamic as dyn_gloss;
    let selected = seed.selected.trim().to_owned();
    if bad_selection(&selected) {
        return seed_error(
            bare_node(&selected, Status::Ineligible, false),
            ResolveError::BadSelection,
        );
    }
    let context = trace.context.clone();
    // 1. Exact-hit short-circuit: no model call. Reviewed prefixes
    // first, probes included, then the learned spans. A learned row
    // whose source no longer links doesn't answer here; retrieval may
    // replace it, and a miss is honester than a dangling link.
    let words: Vec<&str> = selected.split_whitespace().collect();
    for take in (1..=words.len()).rev() {
        let candidate = words[..take].join(" ");
        if let Some(entry) = snapshot
            .reviewed
            .iter()
            .find(|e| e.term.eq_ignore_ascii_case(&candidate))
        {
            return cached_result(reviewed_definition(entry), "reviewed_hit", true, trace);
        }
    }
    if policy.probe.is_none() {
        if let Some(held) =
            learned_for_selection(snapshot, &selected).filter(|held| held.source_still_links)
        {
            return cached_result(learned_definition(held), "learned_hit", true, trace);
        }
    }
    let agent = state.catchup_summarizer.clone();
    if agent.is_none() && policy.probe != Some(Probe::Retrieval) {
        return seed_error(
            bare_node(&selected, Status::Unattempted(Unattempted::NoModel), false),
            ResolveError::NotAvailable,
        );
    }
    if policy.probe != Some(Probe::Retrieval) && spend.model_calls >= budget.model_calls {
        trace.outcome = "unattempted_model_budget".to_owned();
        return seed_result(
            SeedState::Unattempted,
            bare_node(
                &selected,
                Status::Unattempted(Unattempted::ModelBudget),
                false,
            ),
            false,
            false,
            Some("the resolution's model budget ran out before this term".to_owned()),
            None,
            None,
        );
    }
    // 2. Cache-only evidence, bucketed as before, plus fetched documents.
    let retrieval = glossary_retrieval(
        state,
        policy.caller,
        channel_id,
        &selected,
        &context,
        seed.message_id.as_deref(),
        budget,
        spend,
        trace,
    )
    .await;
    let searched_reason = retrieval.reason.clone();
    let strong = retrieval.strong;
    trace.candidates = retrieval.meta;
    let hits = retrieval.hits;
    let docs_started = std::time::Instant::now();
    let doc_query = crate::search_query::parse(&selected);
    // The glossary's evidence is every channel's (`#3417` scopes only
    // the Documents view). Cross-channel scope is a candidate class of
    // its own, so this move doesn't quietly narrow it.
    let mut doc_search = state.documents.search_documents(&doc_query, 5, None);
    let space_form = selected.replace('-', " ").trim().to_owned();
    if space_form != selected {
        let extra =
            state
                .documents
                .search_documents(&crate::search_query::parse(&space_form), 5, None);
        for hit in extra.hits {
            if doc_search.hits.len() < 5 && !doc_search.hits.iter().any(|held| held.key == hit.key)
            {
                doc_search.hits.push(hit);
            }
        }
    }
    trace.ms.docs = u64::try_from(docs_started.elapsed().as_millis()).unwrap_or(u64::MAX);
    trace.buckets.docs = doc_search.hits.len();
    trace.docs = doc_search.hits.iter().map(|h| h.key.clone()).collect();
    if hits.is_empty() && doc_search.hits.is_empty() {
        trace.outcome = "miss_no_evidence".to_owned();
        return miss(
            &selected,
            Dangling::NoDefinition,
            &searched_reason,
            Vec::new(),
        );
    }
    let (evidence, sources) = shown_evidence(state, &hits, &doc_search.hits);
    let references: Vec<EvidenceRef> = sources.iter().map(|s| s.reference.clone()).collect();
    // A retrieval probe stops here: evidence means a candidate that
    // names the head on word boundaries with a definitional cue, or a
    // fetched document.
    let Some(agent) = agent.filter(|_| policy.probe != Some(Probe::Retrieval)) else {
        if strong > 0 || !doc_search.hits.is_empty() {
            trace.outcome = "evidence".to_owned();
            let mut node = bare_node(
                &trace.head.clone(),
                Status::Unattempted(Unattempted::RetrievalOnly),
                false,
            );
            node.evidence = references;
            return seed_result(SeedState::Evidence, node, false, false, None, None, None);
        }
        trace.outcome = "miss_no_evidence".to_owned();
        return miss(
            &selected,
            miss_reason(&sources, &selected, &trace.head),
            &searched_reason,
            references,
        );
    };
    // 3. One model step: pick the logical term, define it from evidence.
    let system = "You maintain a project glossary. From the fenced evidence only, decide what \
the reader's selected words mean. Choose the logical term: the shorter name when the phrase \
around it is just this instance of it, the full phrase when the phrase itself is the named \
thing. The term must be words from the selection itself. When the selection is a head phrase followed by a qualifier, as in \"Row 4, the nightly \
build check\", the head phrase is usually the term and the qualifier describes it. Answer with \
exactly one JSON object and nothing else: \
{\"term\": \"<term>\", \"definition\": \"<one line, at most 240 characters>\", \
\"source_kind\": \"message\" or \"document\", \"source_id\": \"<the msg id or doc key the \
definition rests on>\"}. Answer {\"term\": null} unless one source explicitly defines the term: a source that only uses the words, reports their status, or mentions them in passing is not a definition, however much it suggests one. Write the definition in the defining source's own words. Never invent a meaning the evidence does not support, and never copy a usage sentence as the definition.";
    let qualifier_line = trace
        .qualifier
        .as_deref()
        .map(|q| format!("Qualifier: {q}\n"))
        .unwrap_or_default();
    let prompt = format!(
        "Selected words: {selected}\nHead phrase: {}\n{qualifier_line}Containing line: {context}\n\nEvidence:\n{}",
        trace.head,
        untrusted::fenced(&evidence)
    );
    let model = state
        .catchup_model
        .as_deref()
        .unwrap_or("side-agent")
        .to_owned();
    trace.model = Some(model.clone());
    let model_started = std::time::Instant::now();
    spend.model_calls += 1;
    let raw = agent.complete_prompt(system, &prompt).await;
    trace.ms.model = u64::try_from(model_started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let raw = match raw {
        Ok(raw) => raw,
        Err(crate::summarize::SummaryError::NotConfigured(_)) => {
            return seed_error(
                bare_node(&selected, Status::Unattempted(Unattempted::NoModel), true),
                ResolveError::NotAvailable,
            )
        }
        Err(other) => {
            let mut node = bare_node(&selected, Status::Dangling(Dangling::LookupError), true);
            node.evidence = references;
            return seed_error(node, ResolveError::Summarizer(other));
        }
    };
    let parsed: serde_json::Value =
        serde_json::from_str(raw.trim()).unwrap_or(serde_json::Value::Null);
    let term = parsed
        .get("term")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    let Some(term) = term else {
        trace.outcome = "miss_model_declined".to_owned();
        return miss(
            &selected,
            miss_reason(&sources, &selected, &trace.head),
            &searched_reason,
            references,
        );
    };
    if term.chars().count() > dyn_gloss::MAX_SELECTION_CHARS
        || term.split_whitespace().count() > dyn_gloss::MAX_TERM_WORDS
    {
        trace.error = Some("term_too_long".to_owned());
        return seed_error(
            bare_node(&selected, Status::Dangling(Dangling::LookupError), true),
            ResolveError::Summarizer(crate::summarize::SummaryError::Shape(
                "the glossary answer named a term longer than a selection may be".to_owned(),
            )),
        );
    }
    let definition_text = parsed
        .get("definition")
        .and_then(serde_json::Value::as_str)
        .map(|d| d.trim().replace('\n', " "))
        .filter(|d| !d.is_empty())
        .map(|d| {
            d.chars()
                .take(dyn_gloss::MAX_DEFINITION_CHARS)
                .collect::<String>()
        });
    let Some(definition_text) = definition_text else {
        trace.error = Some("no_definition".to_owned());
        return seed_error(
            bare_node(&selected, Status::Dangling(Dangling::LookupError), true),
            ResolveError::Summarizer(crate::summarize::SummaryError::Shape(
                "the glossary answer carried no definition".to_owned(),
            )),
        );
    };
    if !term_in_seed(&term, &selected, &trace.head) {
        trace.outcome = "miss_term_not_in_seed".to_owned();
        trace.term = Some(term);
        trace.definition = Some(definition_text);
        return miss(
            &selected,
            miss_reason(&sources, &selected, &trace.head),
            &searched_reason,
            references,
        );
    }
    let source_kind = parsed
        .get("source_kind")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let source_id = parsed
        .get("source_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let chosen = sources.iter().find(|source| {
        source.reference.kind.as_str() == source_kind && source.reference.id == source_id
    });
    let Some(chosen) = chosen else {
        trace.outcome = "miss_unlinked_source".to_owned();
        trace.term = Some(term);
        trace.definition = Some(definition_text);
        return miss(
            &selected,
            miss_reason(&sources, &selected, &trace.head),
            &searched_reason,
            references,
        );
    };
    // The cheap-grounding gate. The old lookup asked only that the cited
    // source be among the hits, and compared the definition with the
    // containing line alone, so any usage the model dressed up became a
    // learned row. Now the shown source itself must define the term.
    if !explicit_definition(&term, &definition_text, &chosen.check) {
        trace.outcome = "miss_usage_only".to_owned();
        trace.term = Some(term.clone());
        trace.definition = Some(definition_text);
        return miss(
            &selected,
            miss_reason(&sources, &term, &trace.head),
            &searched_reason,
            references,
        );
    }
    // The model's term may be a span the short-circuit never tried, as
    // with a reviewed name in the middle of a selection. Recheck before
    // filing, so a learned row never shadows a held definition. A probe
    // files nothing and keeps measuring the fresh path.
    if policy.persist {
        if let Some(entry) = snapshot
            .reviewed
            .iter()
            .find(|e| normalize(&e.term) == normalize(&term))
        {
            return cached_result(reviewed_definition(entry), "reviewed_hit", false, trace);
        }
        if let Some(held) = snapshot
            .learned
            .iter()
            .find(|h| h.row.norm == normalize(&term) && h.source_still_links)
        {
            return cached_result(learned_definition(held), "learned_hit", false, trace);
        }
    }
    let source = chosen_source(state, chosen, &term);
    trace.outcome = "found".to_owned();
    trace.term = Some(term.clone());
    trace.definition = Some(definition_text.clone());
    trace.source = Some(crate::glossary_lookup_log::LoggedSource {
        kind: chosen.reference.kind.as_str().to_owned(),
        id: chosen.reference.id.clone(),
        channel: chosen.reference.channel.clone(),
    });
    // 4. Persist (best-effort) and answer. A probe never persists.
    let mut saved = false;
    if policy.persist {
        let row = dyn_gloss::DynamicEntry {
            v: 1,
            norm: dyn_gloss::normalize(&term),
            term: term.clone(),
            definition: definition_text.clone(),
            source: Some(source.clone()),
            model,
            created: jiff::Timestamp::now().to_string(),
            deleted: false,
            case_sensitive: false,
            channel: Some(channel_id.to_owned()),
        };
        if let Some(state_dir) = dyn_gloss::state_dir_of(state.config.storage.path.as_deref()) {
            let path = dyn_gloss::glossary_path(&state_dir);
            match dyn_gloss::append_row(&path, &row, dyn_gloss::DEFAULT_MAX_BYTES) {
                Ok(()) => {
                    saved = true;
                    // Later seeds see what this batch filed, as Daily's
                    // per-term reread let them.
                    snapshot.learned.retain(|held| held.row.norm != row.norm);
                    snapshot.learned.push(LearnedDefinition {
                        row,
                        source_still_links: true,
                    });
                }
                Err(error) => {
                    tracing::warn!(error = %error, "dynamic glossary append failed");
                }
            }
        }
    }
    let definition = Definition {
        term,
        definition: definition_text,
        origin: Origin::Learned,
        sourced: true,
        case_sensitive: false,
        source: Some(source.clone()),
    };
    seed_result(
        SeedState::Found,
        defined_node(definition.clone(), vec![source_evidence(&source)]),
        false,
        saved,
        None,
        None,
        Some(definition),
    )
}

/// The chosen source as a learned row holds it, with a document narrowed
/// to its section where the evidence names one.
fn chosen_source(state: &AppState, chosen: &ShownSource, term: &str) -> GlossarySource {
    if let Some(message) = &chosen.message {
        return GlossarySource::Message {
            channel: message.channel_id.as_str().to_owned(),
            message: message.id.as_str().to_owned(),
            href: chosen.reference.href.clone(),
            label: chosen.reference.label.clone(),
        };
    }
    let hit = chosen
        .document
        .as_ref()
        .expect("a source is one or the other");
    let heading = state.documents.cached(&hit.key).and_then(|fetched| {
        crate::documents::headings(&fetched.content)
            .into_iter()
            .find(|h| h.text.to_lowercase().contains(&term.to_lowercase()))
            .map(|h| h.text)
    });
    GlossarySource::Document {
        key: hit.key.clone(),
        heading: heading.clone(),
        href: hit.key.clone(),
        label: match &heading {
            Some(h) => format!("document: {} § {h}", hit.title),
            None => format!("document: {}", hit.title),
        },
    }
}

/// Resolve seeds in order under one budget, then close what they hold
/// over the channel's snapshot and each other.
///
/// Seeds run sequentially and a seed's failure doesn't stop the rest,
/// which is the order Daily's loop always had. Dependencies aren't
/// fetched beyond the snapshot and the seeds themselves: the extractor
/// that could name unregistered pidgin inside a definition doesn't
/// exist yet, so a closure here means no registered or supplied term
/// is left, and the metric's extractor version says the same. A budget
/// that runs out mid-chain leaves the later seed unattempted and its
/// parent unattempted with it, never unknown.
pub async fn resolve(
    state: &AppState,
    channel_id: &str,
    seeds: &[Seed],
    budget: Budget,
    policy: Policy,
) -> Resolution {
    let mut traces = Vec::with_capacity(seeds.len());
    let mut outcomes = Vec::with_capacity(seeds.len());
    let mut nodes: BTreeMap<TermKey, Node> = BTreeMap::new();
    let mut spend = Spend::default();
    if state.channel(channel_id).is_none() {
        for seed in seeds {
            traces.push(seed_trace(channel_id, seed, policy));
            let selected = seed.selected.trim().to_owned();
            let result = seed_error(
                bare_node(&selected, Status::Dangling(Dangling::LookupError), false),
                ResolveError::UnknownChannel,
            );
            nodes.insert(result.node.key.clone(), result.node);
            outcomes.push(result.outcome);
        }
        return Resolution {
            seeds: outcomes,
            nodes,
            edges: BTreeSet::new(),
            spend,
            traces,
        };
    }
    // Read only where a seed can actually run, so a bad selection
    // still answers 400 without reading the glossary.
    let mut held = if seeds
        .iter()
        .any(|seed| !bad_selection(seed.selected.trim()))
    {
        snapshot(state, channel_id).await
    } else {
        DefinitionSnapshot::default()
    };
    let mut fresh: Vec<Definition> = Vec::new();
    for seed in seeds {
        let mut trace = seed_trace(channel_id, seed, policy);
        let result = resolve_seed(
            state, channel_id, seed, &mut held, budget, policy, &mut spend, &mut trace,
        )
        .await;
        traces.push(trace);
        if let Some(definition) = result.fresh {
            fresh.push(definition);
        }
        nodes.insert(result.node.key.clone(), result.node);
        outcomes.push(result.outcome);
    }
    let mut definitions = held.by_key();
    for definition in fresh {
        let key = normalize(&definition.term);
        // A fresh row replaces a moved learned one; reviewed still wins.
        if definitions
            .get(&key)
            .is_none_or(|held| held.origin == Origin::Learned)
        {
            definitions.insert(key, definition);
        }
    }
    let known: BTreeMap<TermKey, String> = nodes
        .iter()
        .map(|(key, node)| (key.clone(), node.term.clone()))
        .collect();
    let keys: Vec<TermKey> = outcomes.iter().map(|seed| seed.key.clone()).collect();
    let closed = closure_with(nodes, &definitions, &known, &BTreeSet::new(), &keys);
    Resolution {
        seeds: outcomes,
        nodes: closed.nodes,
        edges: closed.edges,
        spend,
        traces,
    }
}

fn seed_trace(
    channel_id: &str,
    seed: &Seed,
    policy: Policy,
) -> crate::glossary_lookup_log::LookupRecord {
    crate::glossary_lookup_log::LookupRecord {
        v: crate::glossary_lookup_log::RECORD_VERSION,
        ts: jiff::Timestamp::now().to_string(),
        engine: crate::glossary_lookup_log::ENGINE.to_owned(),
        channel: channel_id.to_owned(),
        message_id: seed.message_id.clone().filter(|id| !id.is_empty()),
        selected: seed.selected.trim().to_owned(),
        context: seed
            .context
            .chars()
            .take(crate::glossary_dynamic::MAX_CONTEXT_CHARS)
            .collect(),
        probe: policy.probe.map(|probe| probe.as_str().to_owned()),
        ..crate::glossary_lookup_log::LookupRecord::default()
    }
}

pub(crate) fn search_reached(oldest: Option<i64>, resume: Option<i64>, asked_ms: i64) -> bool {
    oldest.is_some_and(|at| at <= asked_ms)
        || resume.is_none()
        || resume.is_some_and(|at| at <= asked_ms)
}

/// One definition extracted from a coding agent's reply, with its source link.
pub struct ExtractedDefinition {
    /// The one-sentence definition, already filed in the learned glossary.
    pub definition: String,
    /// The reply's in-app address, empty where a held definition answered.
    pub href: String,
    /// The term's node, closed over the channel's snapshot.
    pub node: Node,
    /// Dependency edges the closure derived, in memory only.
    pub edges: BTreeSet<Edge>,
}

/// Find a reply after a glossary question and file what it defines.
///
/// The page's Ask button and the daily glossary cycle (`#3233`) share this
/// path, so an unattended question can't learn a definition by weaker rules
/// than a reader's press would: the reply itself must explicitly define
/// the term ([`explicit_definition`]), where a model's `defined:true`
/// over a later mention used to be enough. `Ok(None)` means no reply defines the term
/// yet. A model failure is an error rather than a miss, because the daily
/// job has to record it visibly instead of quietly asking again.
///
/// # Errors
///
/// A sentence naming the search or model failure, with no upstream text the
/// caller hasn't already decided how to show.
#[allow(clippy::too_many_arguments)]
pub async fn extract_reply(
    state: &AppState,
    caller: Scope,
    channel_id: &str,
    term: &str,
    question_id: Option<&str>,
    asked_ms: i64,
    budget: Budget,
    spend: &mut Spend,
) -> Result<Option<ExtractedDefinition>, String> {
    let channel = ops::allowed_channel(state, channel_id)
        .await
        .map_err(|error| error.to_string())?;
    let mut hits = Vec::new();
    let mut below_ms = None;
    let mut reached = false;
    let started = std::time::Instant::now();
    let pages = 5.min(
        budget
            .retrieval_searches
            .saturating_sub(spend.retrieval_searches),
    );
    for _ in 0..pages {
        if spend
            .retrieval_ms
            .saturating_add(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX))
            >= budget.retrieval_ms
        {
            break;
        }
        let answer = crate::server_search::search(
            state,
            caller,
            vec![channel.clone()],
            &crate::server_search::Ask {
                q: term.to_owned(),
                tz: None,
                below_ms,
                limit: Some(50),
            },
        )
        .await
        .map_err(|error| format!("searching for the agent reply failed: {error}"))?;
        spend.retrieval_searches += 1;
        let oldest = answer.hits.iter().filter_map(|m| m.created_ms()).min();
        let resume = answer.resume_below_ms;
        hits.extend(answer.hits);
        if search_reached(oldest, resume, asked_ms) {
            reached = true;
            break;
        }
        below_ms = resume;
    }
    spend.retrieval_ms = spend
        .retrieval_ms
        .saturating_add(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    if !reached {
        return Err("reply search didn't reach the question within its page bound".to_owned());
    }
    // Where the provider names its coding agents, only they can answer.
    // Replies to the question come first, then the earliest mentions: a
    // later usage mustn't hide the definition that answered it.
    let agents: Vec<String> = state
        .channel(channel_id)
        .and_then(|held| held.provider)
        .and_then(|key| state.config.provider(&key))
        .map(|provider| provider.coding_agent_user_ids.clone())
        .unwrap_or_default();
    let owner = crate::owner::Owner::of(state);
    let mut candidates: Vec<_> = hits
        .into_iter()
        .filter(|m| {
            Some(m.id.as_str()) != question_id
                && m.created_ms().unwrap_or(0) > asked_ms
                && !owner.is_owner(m.author_id.as_str())
                && (agents.is_empty() || agents.iter().any(|id| id == m.author_id.as_str()))
        })
        .collect();
    candidates.sort_by_key(|m| {
        (
            m.reply_to.as_ref().map(|id| id.as_str()) != question_id,
            m.created_ms().unwrap_or(0),
        )
    });
    candidates.truncate(3.min(budget.model_calls.saturating_sub(spend.model_calls)));
    if candidates.is_empty() {
        return Ok(None);
    }
    let (Some(summarizer), Some(model)) = (
        state.catchup_summarizer.clone(),
        state.catchup_model.clone(),
    ) else {
        return Ok(None);
    };
    let mut found = None;
    for reply in candidates {
        let shown: String = reply.content.chars().take(3000).collect();
        let prompt = format!(
            "Extract a one-sentence definition of {term:?} ONLY if this reply explicitly \
             defines what it is. A reply that only uses the term, reports its status, or \
             mentions it in passing is not a definition. Write the definition in the \
             reply's own words. Answer ONLY JSON {{\"defined\":true,\"definition\":\"...\"}} or \
             {{\"defined\":false,\"definition\":null}}. Reply: {}",
            shown
        );
        spend.model_calls += 1;
        let raw = summarizer
            .complete_prompt("You extract glossary definitions.", &prompt)
            .await
            .map_err(|error| error.to_string())?;
        let parsed: Option<serde_json::Value> = raw
            .find('{')
            .zip(raw.rfind('}'))
            .and_then(|(a, b)| serde_json::from_str(&raw[a..=b]).ok());
        let definition = parsed
            .as_ref()
            .filter(|v| v["defined"].as_bool() == Some(true))
            .and_then(|v| v["definition"].as_str())
            .map(|d| d.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|d| !d.is_empty())
            .map(|d| {
                d.chars()
                    .take(crate::glossary_dynamic::MAX_DEFINITION_CHARS)
                    .collect::<String>()
            })
            // Code checks the reply the model was shown, so a confident
            // `defined:true` over usage files nothing and a later reply
            // that really defines the term still gets its turn.
            .filter(|d| explicit_definition(term, d, &shown));
        if let Some(definition) = definition {
            found = Some((reply, definition));
            break;
        }
    }
    let Some((reply, definition)) = found else {
        return Ok(None);
    };
    // A held definition wins over filing a fresh one, reviewed first. A
    // learned row whose source moved doesn't: this reply replaces it.
    let held = snapshot(state, channel_id).await;
    if let Some(entry) = held
        .reviewed
        .iter()
        .find(|e| normalize(&e.term) == normalize(term))
    {
        let definition = reviewed_definition(entry);
        return Ok(Some(extracted(&held, definition, String::new())));
    }
    if let Some(row) = held
        .learned
        .iter()
        .find(|h| h.row.norm == normalize(term) && h.source_still_links)
    {
        let definition = learned_definition(row);
        return Ok(Some(extracted(&held, definition, String::new())));
    }
    let reference = message_evidence(state, &reply);
    let href = reference.href.clone();
    let source = GlossarySource::Message {
        channel: channel_id.to_owned(),
        message: reply.id.as_str().to_owned(),
        href: href.clone(),
        label: "agent reply".to_owned(),
    };
    if let Some(dir) = crate::glossary_dynamic::state_dir_of(state.config.storage.path.as_deref()) {
        let row = crate::glossary_dynamic::DynamicEntry {
            v: 1,
            norm: normalize(term),
            term: term.to_owned(),
            definition: definition.clone(),
            source: Some(source.clone()),
            model: model.to_string(),
            created: jiff::Timestamp::now().to_string(),
            deleted: false,
            case_sensitive: false,
            channel: Some(channel_id.to_owned()),
        };
        crate::glossary_dynamic::append_row(
            &crate::glossary_dynamic::glossary_path(&dir),
            &row,
            crate::glossary_dynamic::DEFAULT_MAX_BYTES,
        )
        .map_err(|error| format!("learned glossary append failed: {error}"))?;
    }
    let fresh = Definition {
        term: term.to_owned(),
        definition,
        origin: Origin::Learned,
        sourced: true,
        case_sensitive: false,
        source: Some(source),
    };
    Ok(Some(extracted(&held, fresh, href)))
}

/// An extraction's answer, with its node closed over the snapshot.
fn extracted(
    held: &DefinitionSnapshot,
    definition: Definition,
    href: String,
) -> ExtractedDefinition {
    let mut definitions = held.by_key();
    let key = normalize(&definition.term);
    if definitions
        .get(&key)
        .is_none_or(|seen| seen.origin == Origin::Learned)
    {
        definitions.insert(key.clone(), definition.clone());
    }
    let evidence = definition
        .source
        .as_ref()
        .map(|source| vec![source_evidence(source)])
        .unwrap_or_default();
    let node = defined_node(definition.clone(), evidence);
    let known = BTreeMap::from([(key.clone(), node.term.clone())]);
    let closed = closure_with(
        BTreeMap::from([(key.clone(), node)]),
        &definitions,
        &known,
        &BTreeSet::new(),
        std::slice::from_ref(&key),
    );
    ExtractedDefinition {
        definition: definition.definition,
        href,
        node: closed.nodes.get(&key).cloned().expect("the seed closes"),
        edges: closed.edges,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defined(term: &str, definition: &str) -> Definition {
        Definition {
            term: term.into(),
            definition: definition.into(),
            origin: Origin::Learned,
            sourced: true,
            case_sensitive: false,
            source: None,
        }
    }

    fn map(definitions: Vec<Definition>) -> BTreeMap<TermKey, Definition> {
        definitions
            .into_iter()
            .map(|d| (normalize(&d.term), d))
            .collect()
    }

    #[test]
    fn explicit_definitions_pass_and_usage_does_not() {
        for (term, definition, source) in [
            (
                "Row 7",
                "the widget build on the baseline image",
                "Status table. Row 7: widget build on the baseline image, owned by team blue",
            ),
            (
                "quiesce",
                "waiting until the cache writer has filed everything",
                "Quiesce means waiting until the cache writer has filed everything it was handed.",
            ),
            (
                "moonbase",
                "the nightly job that sweeps caches",
                "The nightly job that sweeps caches is called moonbase",
            ),
            (
                "Zephyr cache",
                "a cache for runner results",
                "Zephyr cache\nA cache for runner results, kept by the fleet.",
            ),
            (
                "Row 7",
                "the alpha gate test",
                "Row 7, the alpha gate test, is green after the retry",
            ),
        ] {
            assert!(
                explicit_definition(term, definition, source),
                "{term}: {source}"
            );
        }
        for (term, definition, source) in [
            // Bare usage, however confidently the model answers.
            (
                "frobnicator",
                "a tool that rewrites deployment manifests",
                "the frobnicator exploded again during the nightly deploy run",
            ),
            // A definitional cue over a status defines nothing.
            ("Row 7", "the broken widget build", "Row 7: still broken"),
            ("Row 7", "the red gate check", "Row 7 is red again today"),
            // A functional description in no defining shape is a miss
            // carrying its sources, on purpose.
            (
                "Zephyr cache",
                "a cache for runner results",
                "The Zephyr cache keeps runner results for the synthetic fleet",
            ),
            // A real gloss can't launder an invented meaning.
            (
                "Row 7",
                "the packaging check for the sample installer on windows",
                "Row 7: widget build on the baseline image",
            ),
            // The gloss ends with its sentence; the next one can't
            // supply the definition's words.
            (
                "Row 7",
                "the packaging check for the installer",
                "Row 7: widget build. The packaging check for the installer ran later.",
            ),
            // A term the source never names.
            (
                "Row 7",
                "the widget build on the baseline image",
                "Row 70: widget build on the baseline image",
            ),
        ] {
            assert!(
                !explicit_definition(term, definition, source),
                "{term}: {source}"
            );
        }
    }

    #[test]
    fn a_chain_closes_to_plain_english_with_its_edges() {
        let definitions = map(vec![
            defined("alpha lane", "the crew that runs the beta sweep"),
            defined("beta sweep", "the nightly cleanup the gamma job schedules"),
            defined("gamma job", "a scheduled cleanup of old files"),
        ]);
        let closed = closure(&definitions, &BTreeMap::new(), &["alpha lane".into()]);
        assert_eq!(closed.nodes["alpha lane"].status, Status::Grounded);
        assert_eq!(closed.nodes["beta sweep"].status, Status::Grounded);
        assert_eq!(
            closed.edges,
            BTreeSet::from([
                Edge {
                    from: "alpha lane".into(),
                    to: "beta sweep".into()
                },
                Edge {
                    from: "beta sweep".into(),
                    to: "gamma job".into()
                },
            ])
        );
    }

    #[test]
    fn cycles_pidgin_and_a_moved_source_dangle_by_name() {
        // A cycle beats a missing dependency, as it did in the metric.
        let definitions = map(vec![
            defined("splice", "the assembly lane output after wave three"),
            defined("assembly lane", "the lane that makes the splice"),
        ]);
        let unknowns = BTreeMap::from([("wave three".to_owned(), "wave three".to_owned())]);
        let closed = closure(&definitions, &unknowns, &["splice".into()]);
        assert_eq!(
            closed.nodes["splice"].status,
            Status::Dangling(Dangling::Cycle)
        );
        assert!(closed.edges.contains(&Edge {
            from: "splice".into(),
            to: "assembly lane".into()
        }));

        // Pidgin a caller registered: one dependency holds, one doesn't.
        let definitions = map(vec![
            defined(
                "alpha lane",
                "the crew that runs the beta sweep after wave three",
            ),
            defined("beta sweep", "the nightly cleanup of old files"),
        ]);
        let closed = closure(&definitions, &unknowns, &["alpha lane".into()]);
        assert_eq!(
            closed.nodes["alpha lane"].status,
            Status::Dangling(Dangling::MissingDependency)
        );
        assert_eq!(closed.nodes["beta sweep"].status, Status::Grounded);
        assert!(closed.nodes["wave three"].reported_unknown);

        // A moved source dangles as inaccessible, and its parent reads
        // a missing dependency rather than trusting its words.
        let mut moved = defined("beta sweep", "the nightly cleanup of old files");
        moved.sourced = false;
        let definitions = map(vec![
            defined("alpha lane", "the crew that runs the beta sweep"),
            moved,
        ]);
        let closed = closure(&definitions, &BTreeMap::new(), &["alpha lane".into()]);
        assert_eq!(
            closed.nodes["beta sweep"].status,
            Status::Dangling(Dangling::InaccessibleSource)
        );
        assert_eq!(
            closed.nodes["alpha lane"].status,
            Status::Dangling(Dangling::MissingDependency)
        );

        // A term the model reported unknown can't ground another term,
        // whatever its own definition does.
        let definitions = map(vec![
            defined("alpha lane", "the crew that runs the beta sweep"),
            defined("beta sweep", "the nightly cleanup of old files"),
        ]);
        let flagged = BTreeMap::from([("beta sweep".to_owned(), "beta sweep".to_owned())]);
        let closed = closure(&definitions, &flagged, &["alpha lane".into()]);
        assert_eq!(
            closed.nodes["alpha lane"].status,
            Status::Dangling(Dangling::MissingDependency)
        );
    }

    #[test]
    fn candidates_keep_wrong_case_and_zero_occurrence_unknowns() {
        let mut exact = defined("Row", "a status line");
        exact.case_sensitive = true;
        let definitions = vec![exact, defined("gate", "the validation run")];
        let shown = vec![ShownEntry {
            id: MessageId("1".into()),
            body: "the gate passed and the row moved".into(),
            settled: false,
            configured_owner: false,
            cut: false,
        }];
        let set = candidates(
            &shown,
            &definitions,
            Some(&["row".to_owned(), "wave three".to_owned()]),
        );
        let keys: Vec<&str> = set.candidates.iter().map(|c| c.key.as_str()).collect();
        assert!(keys.contains(&"gate"), "{keys:?}");
        assert!(
            keys.iter().any(|key| key.starts_with("row\u{1}")),
            "wrong case is its own candidate: {keys:?}"
        );
        assert!(
            set.candidates
                .iter()
                .any(|c| c.key == "wave three" && c.occurrences == 0 && c.unknown),
            "a reported unknown stands even at zero occurrences"
        );
        // No heading is a different fact from an empty one.
        assert!(candidates(&shown, &definitions, None).unknowns.is_empty());
        assert_eq!(candidates(&shown, &definitions, None).candidates.len(), 1);
    }
    #[test]
    fn a_selection_prefers_the_longest_learned_span() {
        let row = |term: &str| LearnedDefinition {
            row: DynamicEntry {
                v: 1,
                term: term.into(),
                norm: normalize(term),
                definition: "a gloss with words".into(),
                source: None,
                model: String::new(),
                created: String::new(),
                deleted: false,
                case_sensitive: false,
                channel: Some("c1".into()),
            },
            source_still_links: true,
        };
        let held = DefinitionSnapshot {
            reviewed: Vec::new(),
            learned: vec![row("Family A"), row("Family")],
        };
        assert_eq!(
            learned_for_selection(&held, "the Family A test fix landed")
                .map(|held| held.row.term.as_str()),
            Some("Family A")
        );
        assert!(learned_for_selection(&held, "something else entirely").is_none());
    }
}
