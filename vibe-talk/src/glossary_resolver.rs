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
//! probe admission and response shaping, [`crate::glossary_calibration`]
//! owns warm-up selection, pending replies, learning and the question
//! Daily schedules, the manual Ask post stays on its route, and
//! [`crate::understanding`] keeps denominators, rates,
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
//! inside a definition, ambiguous definitions inside one channel,
//! and edges at rest. Dependencies are the registered terms and the
//! candidate names a caller supplies, and edges are derived in
//! memory per resolution. Retrieval still crosses channels for
//! context (`#3463`), because another channel's usage can tell a
//! model what kind of thing it's looking at, but the scope travels
//! with every source and only this channel's messages and documents
//! mentioned here may define a term or land in its glossary. Each
//! message search runs over this channel and the rest apart, so
//! another channel can't spend this one's limit or row budget before
//! ranking ever sees a local definition, though this channel's own
//! newest-first limit still can. Where the model chooses context
//! anyway and eligible evidence carries a defining shape, the seed
//! gets one bounded second attempt over eligible sources alone; only
//! a model that has judged that evidence, or a channel holding no
//! eligible gloss at all, earns the miss that says where the
//! definition stood. That miss is what sends Daily to the coding
//! agent instead of filing another team's meaning as this channel's.
//! Existing learned rows keep the
//! source they were filed with; nothing here retroactively distrusts
//! a row a person may already have read.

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
    /// source: see [`sources_still_link`].
    pub sourced: bool,
    /// Exact case only.
    pub case_sensitive: bool,
    /// The learned row's source, where it has one.
    pub source: Option<GlossarySource>,
    /// Terms the answer that filed this definition said it leans on
    /// (`#3455`), beside the registered terms its own words mention.
    /// Reviewed entries carry none, because their file is the whole
    /// statement a person reviewed.
    pub dependencies: Vec<String>,
}

/// One glossary name a definition's words can mention, whether or not
/// a definition stands for it in the snapshot being checked.
///
/// Discovery and presence are different questions, and the dated
/// grounding check needs them apart (`#3462`): names come from the
/// all-time glossary, while the definitions beside them hold only what
/// stood at the instant asked about. Scanning the dated definitions
/// for mentions, as the check first did, made a dependency defined
/// next month vanish from a words-only definition altogether — the
/// usual kind, since reviewed and model-learned definitions carry no
/// explicit edges — and the popover called the result grounded. The
/// spelling and the case rule travel with the name because they're
/// what the word scan matches by, and they're the dated meaning's
/// where one stood and the first meaning's where none had yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredName {
    /// The term as written.
    pub term: String,
    /// Exact case only.
    pub case_sensitive: bool,
}

/// The resources one resolution may spend, counted where they cost.
///
/// The caps used to be a term count in Daily and constants scattered
/// through the lookup. Calibration still decides how many terms it sends,
/// because its sequencing isn't the resolver's to change. First model
/// attempts are enforced here across the seeds, because a call either
/// happened or it didn't, so a shared count can't overrun; a seed's
/// one bounded scope retry ([`Budget::scope_retry`]) stands outside
/// that pool, for the same starvation reason the retrieval caps do.
/// Retrieval searches
/// and retrieval time stay caps on each seed, as they were on each
/// lookup before the resolver: the time cap is only consulted before
/// a search starts, so a shared pool would let a slow first term —
/// its thread fetch, recent-history scan and any search already
/// running all finish on their own — charge the batch more than its
/// share and starve the later terms, which would then read as misses
/// nobody had finished searching for. [`Spend`] reports what the
/// whole resolution spent all the same. There is no
/// definition-request budget because the resolver can't post one; the
/// pending question and the manual Ask keep their own existing
/// bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    /// First model attempts across the whole resolution. A scope
    /// retry doesn't spend this pool (see [`Budget::scope_retry`]), so
    /// the gate before each seed compares first attempts alone, while
    /// [`Spend::model_calls`] still reports every call that happened.
    pub model_calls: usize,
    /// Whether each seed may make one bounded second model attempt
    /// when the scope gate refuses a definition from elsewhere and an
    /// eligible source carries an explicit gloss for the same term
    /// (`#3463`). The allowance belongs to the seed, exactly as the
    /// retrieval caps do: a pathological first term that needs its
    /// retry can't spend a later term's first attempt, which a retry
    /// charged to the shared pool plainly would. Only that provable
    /// condition buys the call, so an ordinary press still spends one.
    pub scope_retry: bool,
    /// Planned message searches one seed may run; each runs over this
    /// channel and the rest apart, and still counts once. The thread and
    /// recent-channel scans and the fetched-document search are
    /// cache-only reads of bounded windows, so they don't spend this,
    /// exactly as the query budget counted before.
    pub retrieval_searches: usize,
    /// Retrieval time in milliseconds for one seed, checked before
    /// each search. A search already running finishes, and the
    /// overrun stays with that seed rather than coming out of a later
    /// seed's cap.
    pub retrieval_ms: u64,
}

impl Budget {
    /// One lookup's budget: one first model attempt, the seed's one
    /// bounded scope retry where the gate proves it's needed,
    /// [`crate::glossary_query::QUERY_BUDGET`] searches, and the
    /// state's retrieval time budget. WTF? sends this, an operator's
    /// full probe included, since a probe exists to measure the real
    /// lookup; Daily sends [`Budget::for_terms`] of it.
    #[must_use]
    pub fn lookup(state: &AppState) -> Self {
        Self {
            model_calls: 1,
            scope_retry: true,
            retrieval_searches: crate::glossary_query::QUERY_BUDGET,
            retrieval_ms: state.glossary_time_budget_ms,
        }
    }

    /// One lookup's budget for each of `terms` terms. Only the first
    /// model attempts scale, because only they form a pool the batch
    /// shares; the scope retry and the retrieval caps already belong
    /// to each seed, so a
    /// pathological first term can't spend the searches or retrieval
    /// time the later terms were given, however long its own scans
    /// and searches took.
    #[must_use]
    pub fn for_terms(self, terms: usize) -> Self {
        Self {
            model_calls: self.model_calls.saturating_mul(terms),
            ..self
        }
    }

    /// What one seed's retrieval may spend: the old per-lookup caps,
    /// narrowed by this budget and by nothing another seed did. The
    /// spend so far isn't an input on purpose, since that's exactly
    /// the starvation this shape exists to prevent.
    fn retrieval_caps(self, state_ms: u64) -> (usize, u64) {
        (
            crate::glossary_query::QUERY_BUDGET.min(self.retrieval_searches),
            state_ms.min(self.retrieval_ms),
        )
    }

    /// What reply extraction spent before: five search pages and three
    /// candidate replies shown to the model. It reads one channel's
    /// own thread, so no source it meets stands outside the scope and
    /// it gets no scope retry.
    #[must_use]
    pub const fn reply() -> Self {
        Self {
            model_calls: 3,
            scope_retry: false,
            retrieval_searches: 5,
            retrieval_ms: u64::MAX,
        }
    }
}

/// What a resolution actually spent of its [`Budget`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Spend {
    /// Model calls made, scope retries included. Receipts report
    /// this true total; only the pool gate sets the retries aside.
    pub model_calls: usize,
    /// How many of [`Spend::model_calls`] were a seed's bounded scope
    /// retry, which is also how often the model chose context the
    /// prompt told it not to choose beside an eligible gloss.
    pub scope_retries: usize,
    /// Planned message searches run, each over this channel and the
    /// rest apart and counted once.
    pub retrieval_searches: usize,
    /// Milliseconds spent retrieving.
    pub retrieval_ms: u64,
    /// Who answered each model call that answered, in call order
    /// (`#3457`). A call every backend failed has no winner here, so
    /// this can stand shorter than [`Spend::model_calls`] and says so
    /// by its length rather than naming the configured model.
    pub winners: Vec<crate::summarize::CallWinner>,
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
    /// Who the lookup log says asked (`#3457`): `reader` or
    /// `daily`. The scope beside it happens to agree today, and a
    /// report shouldn't have to infer a person from a permission.
    pub asked_by: &'static str,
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
            asked_by: "reader",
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
            asked_by: "daily",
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
    /// An outside definition site an answer cited.
    Link,
}

impl SourceKind {
    /// The page contract's name for the kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Document => "document",
            Self::Link => "link",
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
    /// The message itself, where retrieval held one. A definition
    /// request needs its thread, its instant and its permalink, and
    /// none of those can be read back from an in-app href.
    pub message: Option<Message>,
    /// The part of the source the model was actually shown, after the
    /// evidence cut. Empty where the cut left nothing or where the
    /// reference came from a stored row, and a request carries only
    /// sources whose excerpt stands and names the term (`#3455`):
    /// the retrieval list alone includes link-target hits and
    /// sources past the cut, which would point a coding agent at
    /// messages that never used the words.
    pub excerpt: String,
}

/// Why a reference dangles, where the resolver can prove one. Ambiguous
/// scope isn't here because no extractor proves it yet, and direct or
/// deictic shapes (`#3463`) are counts in the metric rather than
/// closure verdicts; claiming either would be a lie in a type.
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
    /// A bounded closure checked its stated number of dependencies
    /// before this term's turn came (`#3462`).
    ClosureBound,
}

impl Unattempted {
    /// The wire's name for the reason.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ModelBudget => "model_budget",
            Self::NoModel => "no_model",
            Self::RetrievalOnly => "retrieval_only",
            Self::ClosureBound => "closure_bound",
        }
    }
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

/// One dependency a bounded closure checked, at the distance it was
/// first reached from the root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckedDependency {
    /// The node, with its closure verdict.
    pub node: Node,
    /// One for a term the root's own definition names, and so on.
    pub depth: usize,
}

/// What a bounded closure can honestly say about one definition
/// (`#3462 wtf-grounding-page`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundedClosure {
    /// The root's verdict. A proven dangling dependency decides it
    /// even where the bound left other work unattempted, because
    /// checking more couldn't close that one.
    pub status: Status,
    /// Dependencies checked, direct ones first and each once, at
    /// most the caller's bound of them.
    pub dependencies: Vec<CheckedDependency>,
    /// Distinct dependencies the walk reached the name of and the
    /// bound left unchecked. Their own dependencies weren't read at
    /// all, so this counts the known remainder rather than claiming
    /// the whole of what checking more would have found.
    pub unattempted: usize,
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
    /// The shared model-call budget ran out before this seed's turn.
    /// Retrieval can't produce this state, since its caps belong to
    /// each seed. Never a miss: it says nothing about whether a
    /// definition stands.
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
    /// record keeps an empty outcome, as the old lookup left it. Where
    /// the resolver knows which way it failed its own code stands in
    /// the record, and the caller stamps the error it answers with
    /// only where nobody wrote one. Logging and redaction stay with
    /// the caller.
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

/// Whether each learned row's source still links to something a
/// reader can open, in the caller's order, checked cache-only like
/// every other piece of resolver evidence.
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
/// once on a storage decision. That carve-out covers only the closed
/// cache, though. An open cache that doesn't route the channel, a
/// message held only as a partial push, or a transiently failing
/// cache file all come back as no message, and the routing case makes
/// that channel-wide: every learned row for the channel dangles at
/// once, and Daily relearns or asks about them again.
///
/// The batch is the point (`#3462`). Every caller checks a whole
/// snapshot, and asking per source meant a blocking task, a reader
/// checkout and a full-row query that materialised the message text
/// for each row, serially, to answer an existence question — twice on
/// a press, once for the resolver's snapshot and once for the page's
/// verdict. Message sources now group by channel, each channel
/// answers with one held-ids query that returns ids alone, and a
/// source several rows share is asked about once. The sink decides
/// whether a cache stood open, per channel and at its query, rather
/// than this function sampling that once ahead of the snapshot. The
/// gates are the ones the per-message read kept, not the served
/// reads': this isn't
/// [`crate::cache::sink::Sink::held_messages`], whose account check
/// would silently change which sources count as linked, because no
/// text travels here for that check to guard.
pub async fn sources_still_link(state: &AppState, sources: &[GlossarySource]) -> Vec<bool> {
    let mut out = vec![false; sources.len()];
    let mut wanted: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    // Asked once per channel rather than once per row, so one batch
    // reads one answer and a snapshot names one channel anyway.
    let mut configured: BTreeMap<String, bool> = BTreeMap::new();
    for (at, source) in sources.iter().enumerate() {
        match source {
            GlossarySource::Message {
                channel, message, ..
            } => {
                if !*configured
                    .entry(channel.clone())
                    .or_insert_with(|| state.channel(channel).is_some())
                {
                    continue;
                }
                wanted
                    .entry(channel.clone())
                    .or_default()
                    .insert(message.clone());
            }
            GlossarySource::Document { key, .. } => {
                out[at] = state.documents.index.get(key).is_some();
            }
            // Never fetched (`#3455`): the server holds no copy of an
            // outside site and mustn't go and get one to judge a
            // gloss, so the shape check the answer passed is re-run
            // and that's the whole verdict. A site that later moves
            // stays linked until a person or a newer answer replaces
            // the row.
            GlossarySource::Link { href, .. } => {
                out[at] = crate::glossary_dynamic::valid_link(href);
            }
        }
    }
    // One query per channel, each its own blocking task. Channels run
    // in turn rather than together: a snapshot names one channel and
    // whatever legacy rows cite, so there's rarely a second to wait
    // for, and nothing here should fan out over the reader pool.
    let mut held: BTreeMap<String, Option<std::collections::HashSet<String>>> = BTreeMap::new();
    for (channel, ids) in wanted {
        let ids: Vec<String> = ids.into_iter().collect();
        let whole = state
            .message_cache
            .held_whole_ids(&ChannelId(channel.clone()), &ids)
            .await;
        held.insert(channel, whole);
    }
    for (at, source) in sources.iter().enumerate() {
        if let GlossarySource::Message {
            channel, message, ..
        } = source
        {
            // `None` inside the map is the closed-cache carve-out, as
            // above; a channel the map doesn't hold wasn't configured.
            out[at] = match held.get(channel) {
                Some(None) => true,
                Some(Some(whole)) => whole.contains(message),
                None => false,
            };
        }
    }
    out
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
/// out here and still appear in page linking, which reads the history
/// directly; that survivor isn't this slice's to settle. A learned
/// meaning of a reviewed term stays out whole (`#3456`): reviewed
/// wins in every view, and leaving the row in beside it let the
/// selection probe answer with the learned gloss wherever the
/// reviewed name stood in the middle of a selection rather than at
/// its start. The history keeps the meaning and any proposal; this
/// snapshot is what the server may gloss with.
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
/// metric's timing doesn't move with the code. Daily isn't the only
/// caller, though, and the cost isn't Daily's alone: `resolve` and
/// `extract_reply` take a snapshot too, and a snapshot checks every
/// learned row in the channel on every WTF? press, not just the
/// pressed term. The checks go in one batch now (`#3462`,
/// [`sources_still_link`]), where each row used to pay its own blocking
/// task and full-row query in turn. The snapshot also can't see a row
/// another surface files while Daily runs, where the old per-term
/// reread could, so a concurrent press no longer short-circuits a
/// later seed and Daily's append can land on top of it.
pub async fn snapshot(state: &AppState, channel_id: &str) -> DefinitionSnapshot {
    let reviewed = reviewed_entries(state, Some(channel_id));
    let rows: Vec<_> =
        crate::glossary_dynamic::scoped_to_channel(learned_entries(state), channel_id)
            .into_iter()
            .filter(|row| {
                !reviewed
                    .iter()
                    .any(|entry| normalize(&entry.term) == row.norm)
            })
            .collect();
    let sourced: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.source.is_some())
        .map(|(at, _)| at)
        .collect();
    let sources: Vec<GlossarySource> = sourced
        .iter()
        .filter_map(|at| rows[*at].source.clone())
        .collect();
    let mut links = vec![false; rows.len()];
    for (at, held) in sourced
        .into_iter()
        .zip(sources_still_link(state, &sources).await)
    {
        links[at] = held;
    }
    let learned = rows
        .into_iter()
        .zip(links)
        .map(|(row, source_still_links)| LearnedDefinition {
            row,
            source_still_links,
        })
        .collect();
    DefinitionSnapshot { reviewed, learned }
}

/// How often `term` occurs in `text` as its own words.
///
/// The one term-matching rule the resolver, the metric and the warm-up
/// use, for candidates, dependencies, summary terms and selection
/// alike. Underscores and hyphens join words. The warm-up kept a
/// substring count until `#3461`, which changed its ranking deliberately
/// rather than leaving two meanings of a term occurring.
///
/// The scan lowercases the term alone and folds the text a character
/// at a time where it looks (`#3464 daily-repair-pass`). Lowercasing
/// the whole text here made every caller pay one full copy per
/// definition, which is exactly the mature-glossary cost a check over
/// a draft shouldn't have.
pub fn occurrences(text: &str, term: &str, case_sensitive: bool) -> usize {
    occurrence_spans(text, term, case_sensitive).len()
}

/// Where `term` occurs in `text` as its own words, by the same rule
/// [`occurrences`] counts (`#3464 daily-repair-pass`).
///
/// The repair check needs the places rather than the count, because a
/// draft sentence can hold `row` in front of a case-sensitive `Row`,
/// or `gate` in front of `merge gate`. Removing the first word that
/// folds the same way then sets aside the wrong token, and overlapping
/// targets set aside more than any of them covered. Overlapping
/// spellings still each keep their span here, exactly as they each
/// kept their count.
pub fn occurrence_spans(
    text: &str,
    term: &str,
    case_sensitive: bool,
) -> Vec<std::ops::Range<usize>> {
    let term = term.trim();
    if term.is_empty() {
        return Vec::new();
    }
    let needle: Vec<char> = if case_sensitive {
        term.chars().collect()
    } else {
        term.to_lowercase().chars().collect()
    };
    let guard_before = needle.first().is_some_and(|c| c.is_alphanumeric());
    let guard_after = needle.last().is_some_and(|c| c.is_alphanumeric());
    let joins = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    let mut spans = Vec::new();
    let mut before: Option<char> = None;
    for (at, first) in text.char_indices() {
        // One match attempt per character, so overlapping spellings
        // still count and a rejected match doesn't hide a later one.
        // The character before the attempt is the text's own, not the
        // remainder's: stepping past a rejected match used to lose it
        // and let the second letter of a longer word count.
        if !guard_before || before.is_none_or(|c| !joins(c)) {
            let mut wanted = needle.iter();
            let mut end = at;
            let mut matched = true;
            for held in text[at..].chars() {
                if wanted.as_slice().is_empty() {
                    break;
                }
                // Lowercasing one character can give several, so the
                // fold is a short run rather than a character.
                let mut folded = ['\0'; 3];
                let mut folded_len = 0;
                if case_sensitive {
                    folded[0] = held;
                    folded_len = 1;
                } else {
                    for c in held.to_lowercase() {
                        folded[folded_len] = c;
                        folded_len += 1;
                    }
                }
                if folded[..folded_len]
                    .iter()
                    .any(|c| wanted.next() != Some(c))
                {
                    matched = false;
                    break;
                }
                end += held.len_utf8();
            }
            if matched
                && wanted.as_slice().is_empty()
                && (!guard_after || text[end..].chars().next().is_none_or(|c| !joins(c)))
            {
                spans.push(at..end);
            }
        }
        before = Some(first);
    }
    spans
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
/// which is a different fact from an empty list and stays one. For
/// the same snapshot the extractor's output didn't change in the move
/// — same matching rule, same wrong-case keys, same order — though a
/// store that had rotated now recovers its backup rows into that
/// snapshot. The metric's series still split, because its snapshot
/// now checks whether a learned source links; see
/// [`crate::understanding::EXTRACTOR`] for that and the closure's two
/// label changes.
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

/// The register a caller without a date reads: every definition's own
/// name. The metric, the warm-up and a fresh resolution all close over
/// one standing snapshot, where discovery and presence are the same
/// set, so deriving the names here keeps their closure exactly the one
/// they had before the dated check needed the two apart.
fn names_of(definitions: &BTreeMap<TermKey, Definition>) -> BTreeMap<TermKey, RegisteredName> {
    definitions
        .iter()
        .map(|(key, definition)| {
            (
                key.clone(),
                RegisteredName {
                    term: definition.term.clone(),
                    case_sensitive: definition.case_sensitive,
                },
            )
        })
        .collect()
}

/// How the answers that filed these definitions spelled the
/// dependencies they named outright, first spelling winning in key
/// order. Collected once per closure or graph, because recovering one
/// missing name's spelling used to scan every definition's edge list
/// again, per missing node.
fn explicit_spellings(definitions: &BTreeMap<TermKey, Definition>) -> BTreeMap<TermKey, String> {
    let mut out: BTreeMap<TermKey, String> = BTreeMap::new();
    for term in definitions
        .values()
        .flat_map(|held| held.dependencies.iter())
    {
        out.entry(normalize(term)).or_insert_with(|| term.clone());
    }
    out
}

/// The terms one definition names: registered names first in key
/// order, then supplied candidate or reported names it also mentions,
/// then the dependencies the answer that filed it named outright
/// (`#3455`). Those last ones join even where nobody has defined them
/// and the definition's words don't spell them, because the agent said
/// the gloss leans on them; a missing one keeps the term dangling
/// instead of letting it read as plain English.
///
/// The first scan reads names rather than definitions (`#3462`), and
/// that separation is the whole fix for the dated check: a caller with
/// a dated snapshot registers the all-time glossary's names beside the
/// definitions that stood, so a dependency defined later is discovered
/// in the words and then found absent, instead of never being
/// discovered at all. Absent names spend the bound in key order with
/// everything else and keep their case rule, which is why they don't go
/// through `known` — that loop runs after the register and matches
/// case-insensitively. Callers without a date derive the register from
/// their definitions ([`names_of`]), and their edges don't move.
///
/// Mentioning itself isn't a dependency, with one exception the metric
/// already had: a term the model reported unknown today, sitting
/// inside its own definition, still can't ground itself. A reported
/// name is checked case-insensitively even where a case-sensitive
/// definition of it didn't match, exactly as the metric's unknown
/// scan did.
fn dependencies_of(
    names: &BTreeMap<TermKey, RegisteredName>,
    known: &BTreeMap<TermKey, String>,
    flagged: &BTreeSet<TermKey>,
    key: &str,
    definition: &Definition,
) -> Vec<TermKey> {
    let mut out: Vec<TermKey> = Vec::new();
    for (dep_key, dep) in names {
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
    for term in &definition.dependencies {
        let dep_key = normalize(term);
        if dep_key.is_empty() || out.contains(&dep_key) {
            continue;
        }
        if dep_key == key && !flagged.contains(&dep_key) {
            continue;
        }
        out.push(dep_key);
    }
    out
}

struct ClosureWalk<'a> {
    definitions: &'a BTreeMap<TermKey, Definition>,
    names: &'a BTreeMap<TermKey, RegisteredName>,
    spellings: &'a BTreeMap<TermKey, String>,
    known: &'a BTreeMap<TermKey, String>,
    flagged: &'a BTreeSet<TermKey>,
    /// Edges a [`DependencyGraph`] already computed, where one is
    /// asking. Those edges carry no supplied names, so a walk with any
    /// in `known` or `flagged` mustn't be handed them; the full
    /// closure passes an empty map and computes as it always did.
    adjacency: &'a BTreeMap<TermKey, Vec<TermKey>>,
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
            // A name the glossary registers and this snapshot doesn't
            // hold — a term defined after the instant being checked —
            // keeps the register's spelling, which is the meaning that
            // hadn't arrived yet.
            .or_else(|| self.names.get(key).map(|held| held.term.clone()))
            .or_else(|| self.known.get(key).cloned())
            // A dependency an answer named and nobody has defined yet
            // keeps the spelling that answer used.
            .or_else(|| self.spellings.get(key).cloned())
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
        // A graph's adjacency where one stands, so the verdict doesn't
        // rescan the register for edges the bounded walk already read.
        // Anything unlisted computes here, which is every node of a
        // full closure and nothing a bounded walk expands.
        let deps = self.adjacency.get(key).cloned().unwrap_or_else(|| {
            dependencies_of(self.names, self.known, self.flagged, key, &definition)
        });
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

/// The full closure over one standing snapshot, where the register is
/// the definitions' own names and no edge is computed twice for a
/// second caller to reuse. A dated or bounded check goes through
/// [`DependencyGraph`] instead, which owns the register and the edges.
fn closure_with(
    nodes: BTreeMap<TermKey, Node>,
    definitions: &BTreeMap<TermKey, Definition>,
    known: &BTreeMap<TermKey, String>,
    flagged: &BTreeSet<TermKey>,
    seeds: &[TermKey],
) -> Closure {
    let names = names_of(definitions);
    let spellings = explicit_spellings(definitions);
    let adjacency = BTreeMap::new();
    closure_over(
        ClosureWalk {
            definitions,
            names: &names,
            spellings: &spellings,
            known,
            flagged,
            adjacency: &adjacency,
            nodes,
            edges: BTreeSet::new(),
            settled: BTreeMap::new(),
        },
        seeds,
    )
}

fn closure_over(mut walk: ClosureWalk<'_>, seeds: &[TermKey]) -> Closure {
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
/// unknowns hold and that carries no dependency an answer named;
/// that still undercounts pidgin nobody has registered or named yet,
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

/// One snapshot's definitions, the names their words can mention, and
/// the edges between them as far as anyone has asked (`#3462`).
///
/// The graph owns the adjacency because the bound on a closure never
/// bounded the work behind it. A term list asking for every root in
/// turn rescanned the whole register for the root and each checked
/// node, then rescanned it again for the verdict, so 2,000 chained
/// definitions took about nine seconds of word matching to produce
/// lists of at most twelve. Edges now compute once per sourced
/// definition and stand for every root and every verdict after that,
/// which leaves one honest pass of names against texts. That pass is
/// still the cost — discovery inherently scans names against texts,
/// and each match lowercases both sides afresh — so folding each text
/// and name once is the next step if a real glossary ever shows this
/// hot, rather than something to do on a synthetic one's say-so.
///
/// Names and definitions are separate maps on purpose. A dated check
/// registers the all-time glossary and holds only the definitions that
/// stood, so a name with no definition here is a dependency the walk
/// discovers and finds absent. Only sourced definitions get edges: an
/// untrusted definition's words don't become edges, as in the full
/// closure, and an absent name has no words to read.
#[derive(Clone, Debug)]
pub struct DependencyGraph {
    definitions: BTreeMap<TermKey, Definition>,
    names: BTreeMap<TermKey, RegisteredName>,
    spellings: BTreeMap<TermKey, String>,
    adjacency: BTreeMap<TermKey, Vec<TermKey>>,
}

impl DependencyGraph {
    /// A graph over `definitions`, discovering mentions of `names`.
    /// The explicit edges' spellings are collected here, once; no edge
    /// is computed until somebody asks for one.
    #[must_use]
    pub fn new(
        definitions: BTreeMap<TermKey, Definition>,
        names: BTreeMap<TermKey, RegisteredName>,
    ) -> Self {
        let spellings = explicit_spellings(&definitions);
        Self {
            definitions,
            names,
            spellings,
            adjacency: BTreeMap::new(),
        }
    }

    /// Every term a definition stands for, in key order. Absent names
    /// aren't roots: there's no definition there to check.
    #[must_use]
    pub fn definition_keys(&self) -> Vec<TermKey> {
        self.definitions.keys().cloned().collect()
    }

    /// Whether a definition stands for `key` in this snapshot.
    #[must_use]
    pub fn holds(&self, key: &str) -> bool {
        self.definitions.contains_key(key)
    }

    /// One sourced definition's edges, computed on first asking and
    /// kept. A term with no definition here, or one whose source moved,
    /// has none and isn't remembered, so the adjacency holds exactly
    /// the sourced nodes somebody expanded.
    fn edges(&mut self, key: &str) -> Vec<TermKey> {
        if let Some(held) = self.adjacency.get(key) {
            return held.clone();
        }
        let Some(definition) = self.definitions.get(key).filter(|held| held.sourced) else {
            return Vec::new();
        };
        // No supplied names: a bounded check judges the glossary alone,
        // which is what makes these edges safe to share between roots.
        let edges = dependencies_of(
            &self.names,
            &BTreeMap::new(),
            &BTreeSet::new(),
            key,
            definition,
        );
        self.adjacency.insert(key.to_owned(), edges.clone());
        edges
    }

    /// Compute every sourced definition's edges now, for a caller about
    /// to ask about most of them. The term list does this once and then
    /// answers every root from the adjacency. A single dated check or
    /// press shouldn't, since it expands at most the bound plus its
    /// root, and eager adjacency would make the popover pay for the
    /// whole glossary to fix the list; its walk memoizes the nodes it
    /// actually visits instead.
    pub fn build_adjacency(&mut self) {
        let keys: Vec<TermKey> = self
            .definitions
            .iter()
            .filter(|(_, held)| held.sourced)
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            self.edges(&key);
        }
    }

    /// Close one definition over at most `bound` dependencies, direct
    /// ones first, and label the known remainder unattempted (`#3462`).
    ///
    /// A reader's popover can't carry a whole glossary, and a list the
    /// server checked whole before cutting it for display would call work
    /// it really did unattempted. So the bound is on the checking itself:
    /// the walk expands the root, then the dependencies it took in the
    /// order it reached them, and a name reached after the bound stands
    /// in the closure as an unattempted node whose own words are never
    /// read. A registered name with no definition in this snapshot is a
    /// checked dependency like any other where the bound reaches it — it
    /// dangles, and a proven dangling term decides its parent — while one
    /// past the bound is unattempted, because the walk never looked. The
    /// verdicts then come from the full closure's own walk, over that
    /// seeded remainder and the same adjacency, so a cycle, a moved source
    /// and a missing dependency mean here exactly what they mean to the
    /// metric. A root nobody defined here, or one whose source moved, has
    /// no dependencies to check: an untrusted definition's words don't
    /// become edges, as in the full closure.
    #[must_use]
    pub fn bounded_closure(&mut self, root: &str, bound: usize) -> BoundedClosure {
        let Some(held) = self.definitions.get(root) else {
            return BoundedClosure {
                status: Status::Dangling(Dangling::NoDefinition),
                dependencies: Vec::new(),
                unattempted: 0,
            };
        };
        if !held.sourced {
            return BoundedClosure {
                status: Status::Dangling(Dangling::InaccessibleSource),
                dependencies: Vec::new(),
                unattempted: 0,
            };
        }
        // Breadth first, so the bound spends itself on the terms nearest
        // the definition the reader is looking at rather than on one
        // deep chain. The root counts as visited without counting toward
        // the bound, which is how a circle back to it stays a circle
        // instead of the root listing itself as its own dependency.
        let mut checked: Vec<(TermKey, usize)> = Vec::new();
        let mut remainder: BTreeSet<TermKey> = BTreeSet::new();
        let mut queue: Vec<(TermKey, usize)> = vec![(root.to_owned(), 0)];
        let mut at = 0;
        while at < queue.len() {
            let (key, depth) = queue[at].clone();
            at += 1;
            // Memoized where the node is sourced, and empty where it isn't
            // or where no definition stands for it here.
            for dep in self.edges(&key) {
                if dep == root
                    || checked.iter().any(|(held, _)| held == &dep)
                    || remainder.contains(&dep)
                {
                    continue;
                }
                if checked.len() < bound {
                    checked.push((dep.clone(), depth + 1));
                    queue.push((dep, depth + 1));
                } else {
                    remainder.insert(dep);
                }
            }
        }
        let seeded: BTreeMap<TermKey, Node> = remainder
            .iter()
            .map(|key| {
                (
                    key.clone(),
                    Node {
                        key: key.clone(),
                        term: key.clone(),
                        definition: None,
                        status: Status::Unattempted(Unattempted::ClosureBound),
                        evidence: Vec::new(),
                        attempted: false,
                        reported_unknown: false,
                    },
                )
            })
            .collect();
        let empty_known = BTreeMap::new();
        let empty_flagged = BTreeSet::new();
        let closed = closure_over(
            ClosureWalk {
                definitions: &self.definitions,
                names: &self.names,
                spellings: &self.spellings,
                known: &empty_known,
                flagged: &empty_flagged,
                adjacency: &self.adjacency,
                nodes: seeded,
                edges: BTreeSet::new(),
                settled: BTreeMap::new(),
            },
            &[root.to_owned()],
        );
        BoundedClosure {
            status: closed.nodes[root].status,
            dependencies: checked
                .into_iter()
                .filter_map(|(key, depth)| {
                    closed.nodes.get(&key).map(|node| CheckedDependency {
                        // Checked against the snapshot, missing ones
                        // included: the full closure leaves a missing node
                        // unattempted because nobody looked it up, while
                        // this walk's whole job was looking.
                        node: Node {
                            attempted: true,
                            ..node.clone()
                        },
                        depth,
                    })
                })
                .collect(),
            unattempted: remainder.len(),
        }
    }
}

/// Status words. "Row 7: still broken" has a definitional cue and
/// defines nothing, which is why a cue alone was never enough. The
/// same word can modify a noun, though — "frob: green build marker
/// for the gate" is a gloss, and a bullet list in a coding agent's
/// reply is exactly where that shape turns up — so what follows the
/// word and what cue carried it both matter.
const STATUS_WORDS: &[&str] = &[
    "blocked", "broken", "deployed", "done", "down", "failed", "failing", "finished", "flaky",
    "green", "landed", "merged", "passed", "passing", "ready", "red", "shipped",
];

/// Words that can stand in front of a gloss without changing what the
/// clause does. The check steps over them, so "is now the runner cache
/// sweep" defines while "is still not the runner cache" and "is still
/// broken" don't.
const GLOSS_FILLERS: &[&str] = &[
    "actually",
    "already",
    "also",
    "basically",
    "certainly",
    "currently",
    "definitely",
    "essentially",
    "just",
    "merely",
    "now",
    "really",
    "simply",
    "still",
];

/// Time words that open a status report in their own right.
const TEMPORAL_FIRST: &[&str] = &[
    "again",
    "becoming",
    "formerly",
    "previously",
    "soon",
    "today",
    "tomorrow",
    "yesterday",
];

/// Modals that put the gloss in the future or in doubt: "frob: will be
/// the runner cache after the rename" names what the term isn't yet.
const MODAL_FIRST: &[&str] = &[
    "could", "gonna", "may", "might", "must", "should", "will", "would",
];

/// Hedges. A clause carrying one of these before the term, or a gloss
/// opening with one, is somebody guessing rather than a source
/// defining anything, however clean the shape looks.
const HEDGE_WORDS: &[&str] = &[
    "allegedly",
    "arguably",
    "apparently",
    "assumed",
    "believed",
    "guess",
    "guessing",
    "hypothetically",
    "maybe",
    "perhaps",
    "possibly",
    "presumably",
    "probably",
    "reportedly",
    "seemingly",
    "suppose",
    "supposedly",
    "supposing",
    "thought",
    "unclear",
    "unsure",
];

/// Hedge wording no single token carries, matched against the clause
/// in front of the term.
const HEDGE_PHRASES: &[&str] = &[
    "could be",
    "false that",
    "i think",
    "is not true",
    "isn't true",
    "isn\u{2019}t true",
    "looks like",
    "may be",
    "might be",
    "not sure",
    "seems like",
    "sounds like",
    "they think",
    "we think",
    "wrong that",
];

/// Conditional words, judged only in the clause segment the term sits
/// in: "if frob is the runner cache, the sweep would have cleared it"
/// defines nothing, while a document saying what happens if a runner
/// restarts can still define frob in its next clause.
const CONDITIONALS: &[&str] = &["if", "unless", "whether"];

/// Corrections inside the defining sentence. A source can contrast a
/// gloss with what the term isn't, so a bare `but` or `not` later in
/// the sentence isn't enough; these are the shapes that take the
/// gloss back.
const CORRECTIONS: &[&str] = &[
    " but actually",
    " but in fact",
    " but it is",
    " but it's",
    " but it\u{2019}s",
    " but now",
    " but really",
    " but that",
    " but today",
    ", actually",
    "; actually",
    " \u{2014} actually",
    " correction:",
    " in fact it",
    " in fact, it",
    " is not true",
    " is wrong",
    " isn't true",
    " isn\u{2019}t true",
    " not true",
    " or rather",
    " scratch that",
    " was wrong",
    " which is false",
    " which is wrong",
];

/// Event nouns a status section counts: "Frob" over "Twelve failures
/// in the runner cache since Tuesday" is a heading over a report, and
/// a document title over its snippet takes the same shape.
const EVENT_WORDS: &[&str] = &[
    "alerts",
    "breakages",
    "crashes",
    "defects",
    "errors",
    "failures",
    "incidents",
    "issues",
    "outages",
    "problems",
    "regressions",
    "retries",
    "tickets",
];

/// Count words that can open such a section.
const COUNT_WORDS: &[&str] = &[
    "dozen",
    "eight",
    "eleven",
    "fifteen",
    "five",
    "forty",
    "four",
    "fourteen",
    "hundred",
    "many",
    "nine",
    "nineteen",
    "one",
    "several",
    "seven",
    "seventeen",
    "six",
    "sixteen",
    "sixty",
    "ten",
    "thirteen",
    "thirty",
    "thousand",
    "three",
    "twelve",
    "twenty",
    "two",
];

/// What can't follow a status word being read as a modifier, because
/// a modifier needs a noun after it.
const NON_NOUN: &[&str] = &[
    "a",
    "after",
    "again",
    "ahead",
    "already",
    "an",
    "and",
    "as",
    "at",
    "before",
    "behind",
    "but",
    "by",
    "for",
    "from",
    "here",
    "in",
    "it",
    "now",
    "of",
    "on",
    "or",
    "over",
    "since",
    "soon",
    "still",
    "than",
    "that",
    "the",
    "then",
    "there",
    "this",
    "to",
    "today",
    "tomorrow",
    "under",
    "until",
    "with",
    "yesterday",
];

/// How a gloss reached the term, because the refusals aren't the same
/// for every shape. `to <verb>` is the natural gloss for a verb term
/// after `means` or a colon, while "frob is to rebuild the cache" says
/// what frob ought to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GlossKind {
    /// `means`, `refers to`, `stands for`, `defined as`, `i.e.`.
    Strong,
    /// `is`, `are`, `was`, `were`, and a relative clause's copula.
    Copula,
    /// A colon, dash, equals or table pipe, bullets included.
    Separator,
    /// The term alone as a heading, glossed by the line under it.
    Heading,
    /// An appositive, a parenthetical, or a relative clause.
    Appositive,
    /// A descriptive heading whose preposition opening is its shape.
    Descriptive,
    /// The gloss stands in front: `called`, `aka`, an acronym's paren.
    Reverse,
}

/// One gloss and the shape that carried it.
struct Gloss {
    text: String,
    kind: GlossKind,
    /// The reply shape "Frob? It's the runner cache sweep.", where the
    /// question mark belongs to the question the gloss answers rather
    /// than to the gloss itself.
    answered_question: bool,
}

impl Gloss {
    fn new(text: String, kind: GlossKind) -> Self {
        Self {
            text,
            kind,
            answered_question: false,
        }
    }
}

/// Folded words with their internal hyphens kept, so `in-memory` and
/// `done-task` stay modifiers instead of dissolving into a preposition
/// and a status word.
fn gloss_tokens(text: &str) -> Vec<&str> {
    text.split_whitespace()
        .map(|word| {
            word.trim_matches(|c: char| {
                !c.is_alphanumeric() && c != '-' && c != '\'' && c != '\u{2019}'
            })
            .trim_matches(['-', '\'', '\u{2019}'])
        })
        .filter(|word| !word.is_empty())
        .collect()
}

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
/// Emphasis marks go, and a spaced or doubled hyphen becomes an em
/// dash. Hyphens inside a word stay, which is why this doesn't use
/// `match_fold`: that reads them as spaces, and `in-memory cache`
/// then opened its gloss with the preposition `in` while `anti-frob`
/// handed `frob` a word boundary it never had.
fn pattern_text(text: &str) -> String {
    text.lines()
        .map(|line| {
            crate::search_query::fold(
                &line
                    .replace(['\u{2010}', '\u{2011}'], "-")
                    .replace(" -- ", " \u{2014} ")
                    .replace("--", "\u{2014}")
                    .replace(" - ", " \u{2014} ")
                    .replace(['*', '`'], ""),
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether the character at this edge glues the term to another word, as in
/// `anti-frob`, `non-frob` or `runner_frob`. A bullet's hyphen has a
/// space after it and a dash has been folded away, so neither counts.
fn joins_word(edge: Option<char>, beyond: Option<char>) -> bool {
    matches!(edge, Some('-' | '_')) && beyond.is_some_and(char::is_alphanumeric)
}

/// Where the folded `needle` stands in `text` as its own words. A space
/// in the needle matches a hyphen in the text, so a term written
/// `zephyr cache` still finds `zephyr-cache`, and a trailing plural `s`
/// belongs to the span. The term itself may not be half of a compound.
fn bounded_spans(text: &str, needle: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if needle.is_empty() {
        return out;
    }
    for (start, _) in text.char_indices() {
        let mut end = start;
        let mut rest = text[start..].chars();
        let matched = needle.chars().all(|want| match rest.next() {
            Some(got) if got == want || (want == ' ' && got == '-') => {
                end += got.len_utf8();
                true
            }
            _ => false,
        });
        if !matched {
            continue;
        }
        let mut before = text[..start].chars().rev();
        let edge = before.next();
        let before_ok =
            edge.is_none_or(|c| !c.is_alphanumeric()) && !joins_word(edge, before.next());
        if !before_ok {
            continue;
        }
        // Step over a plural first, then judge the edge it leaves.
        let mut after = text[end..].chars();
        let mut edge = after.next();
        if edge == Some('s') && after.clone().next().is_none_or(|c| !c.is_alphanumeric()) {
            end += 1;
            edge = after.next();
        }
        if edge.is_none_or(|c| !c.is_alphanumeric()) && !joins_word(edge, after.next()) {
            out.push((start, end));
        }
    }
    out
}

/// The gloss one occurrence of a term carries, where the words around
/// it define rather than use it, with the shape that carried it. A
/// descriptive heading's preposition opening is its shape rather than
/// a status ("Memory safety in guest-memory access, which …"), and
/// the other kinds answer to their own refusals in [`gloss_refused`].
fn gloss_at(text: &str, start: usize, end: usize) -> Option<Gloss> {
    let before = &text[..start];
    // Quotes around the term go, but the apostrophe of "frob's the
    // runner cache sweep" is the copula, so it stays.
    let tail = text[end..].trim_start_matches(['"', '\u{201d}']);
    let tail = match tail.strip_prefix(['\'', '\u{2019}']) {
        Some(rest) if !rest.starts_with("s ") => rest,
        _ => tail,
    };
    let line_before = before.rsplit('\n').next().unwrap_or_default();
    let heading = line_before
        .trim_matches(|c: char| c.is_whitespace() || "#->".contains(c))
        .is_empty();
    // A term alone as a heading, defined by what follows it.
    if heading && tail.starts_with('\n') {
        return Some(Gloss::new(tail[1..].to_owned(), GlossKind::Heading));
    }
    // The reply that restates the question before answering it:
    // "Frob? It's the runner cache sweep." The question mark is the
    // question's, and the answer still has to survive every refusal.
    if let Some(rest) = tail.strip_prefix('?') {
        let answer = rest.trim_start_matches([' ', '\n']);
        for cue in [
            "it's ",
            "it\u{2019}s ",
            "it is ",
            "that's ",
            "that\u{2019}s ",
            "that is ",
            "this is ",
            "it means ",
        ] {
            if let Some(gloss) = answer.strip_prefix(cue) {
                let kind = if cue == "it means " {
                    GlossKind::Strong
                } else {
                    GlossKind::Copula
                };
                return Some(Gloss {
                    answered_question: true,
                    ..Gloss::new(gloss.to_owned(), kind)
                });
            }
        }
        // Anything else after the mark is the question standing, not
        // an answer a check can recognise.
        return None;
    }
    for (cues, kind) in [
        (
            &[
                " means is ",
                " is defined as ",
                " defined as ",
                " is short for ",
                " is the name for ",
                " is a name for ",
                " refers to ",
                " refer to ",
                " stands for ",
                " short for ",
                " expands to ",
                " we mean ",
                " denotes ",
                " describes ",
                " means ",
                " mean ",
                " names ",
            ][..],
            GlossKind::Strong,
        ),
        (&[" is ", " are ", " was ", " were "][..], GlossKind::Copula),
    ] {
        for cue in cues {
            if let Some(gloss) = tail.strip_prefix(cue) {
                return Some(Gloss::new(gloss.to_owned(), kind));
            }
        }
    }
    // A contracted copula, where an article says it isn't a possessive:
    // "frob's the runner cache sweep", never "frob's cache is cold".
    for cue in [
        "'s the ",
        "'s a ",
        "'s an ",
        "\u{2019}s the ",
        "\u{2019}s a ",
        "\u{2019}s an ",
    ] {
        if let Some(rest) = tail.strip_prefix(cue) {
            let article = cue.split_whitespace().nth(1).unwrap_or_default();
            return Some(Gloss::new(format!("{article} {rest}"), GlossKind::Copula));
        }
    }
    if let Some(rest) = tail.strip_prefix(" (").or_else(|| tail.strip_prefix('(')) {
        if let Some(close) = rest.find(')') {
            return Some(Gloss::new(rest[..close].to_owned(), GlossKind::Appositive));
        }
    }
    // The bullet list a coding agent answers in stands here, with the
    // dash spaced or not and doubled hyphens already folded to one.
    for separator in [
        ":",
        " =",
        "=",
        " \u{2014}",
        "\u{2014}",
        " \u{2013}",
        "\u{2013}",
        " |",
    ] {
        if let Some(gloss) = tail.strip_prefix(separator) {
            return Some(Gloss::new(
                gloss.trim_start().to_owned(),
                GlossKind::Separator,
            ));
        }
    }
    for cue in [", i.e. ", ", that is "] {
        if let Some(gloss) = tail.strip_prefix(cue) {
            return Some(Gloss::new(gloss.to_owned(), GlossKind::Strong));
        }
    }
    // A relative clause defines where the term is its subject. "We
    // shipped frob, which platform rebuilt last week" reports what
    // somebody else did to it, and the noun in front of the verb is
    // the only sign a structural check gets.
    for cue in [", which ", ", who "] {
        if let Some(gloss) = tail.strip_prefix(cue) {
            for copula in ["is ", "are ", "was ", "were "] {
                if let Some(rest) = gloss.strip_prefix(copula) {
                    return Some(Gloss::new(rest.to_owned(), GlossKind::Copula));
                }
            }
            let first = gloss_tokens(gloss).first().copied().unwrap_or_default();
            if first.ends_with('s')
                || first.ends_with("ed")
                || [
                    "built", "can", "found", "has", "held", "kept", "made", "ran", "read", "sent",
                    "took", "wrote",
                ]
                .contains(&first)
            {
                return Some(Gloss::new(gloss.to_owned(), GlossKind::Appositive));
            }
            return None;
        }
    }
    // An appositive: "Row 7, the alpha gate test, is green".
    for (cue, article) in [
        (", or the ", "the"),
        (", or a ", "a"),
        (", or an ", "an"),
        (", a ", "a"),
        (", an ", "an"),
        (", the ", "the"),
    ] {
        if let Some(rest) = tail.strip_prefix(cue) {
            // The appositive ends at its closing comma; what follows is
            // the sentence resuming, often a status.
            let rest = rest.split(',').next().unwrap_or_default();
            return Some(Gloss::new(
                format!("{article} {rest}"),
                GlossKind::Appositive,
            ));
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
        return Some(Gloss::new(
            gloss.trim_start().to_owned(),
            GlossKind::Descriptive,
        ));
    }
    // The reverse shapes, where the gloss stands in front. "We reset
    // the runner cache and called frob done" shares the cue and none of
    // the meaning, so the words on both sides of the name have to read
    // as a naming: no conjunction or pronoun left dangling in front,
    // and no status handed to the term after it.
    let tail_first = gloss_tokens(tail).first().copied();
    let named = !matches!(
        tail_first,
        Some(word) if STATUS_WORDS.contains(&word)
            || TEMPORAL_FIRST.contains(&word)
            || ["complete", "off", "out", "over"].contains(&word)
    ) || tail.starts_with([',', '.', ';', ':', ')', '\n']);
    for cue in [
        "called the ",
        "called ",
        "known as the ",
        "known as ",
        "named the ",
        "named ",
        "a.k.a. ",
        "aka ",
    ] {
        if let Some(head) = before.strip_suffix(cue) {
            let gloss = head
                .rsplit(['.', '\n', ';'])
                .next()
                .unwrap_or_default()
                .trim()
                .trim_end_matches(',');
            let last = gloss_tokens(gloss).last().copied().unwrap_or_default();
            if named
                && !gloss.is_empty()
                && ![
                    "and", "but", "he", "i", "it", "or", "she", "so", "then", "they", "to", "we",
                    "you",
                ]
                .contains(&last)
            {
                return Some(Gloss::new(gloss.to_owned(), GlossKind::Reverse));
            }
            return None;
        }
    }
    // "We call the runner cache sweep the frob", where the gloss sits
    // between the verb and the name. Two content words at least, or
    // "I call the team frob" would gloss a nickname from a noun.
    let sentence = clause_before(text, start);
    for cue in [" call ", " calls "] {
        if let Some(at) = sentence.rfind(cue) {
            let gloss = sentence[at + cue.len()..].trim();
            let gloss = [" the", " a", " an"]
                .iter()
                .find_map(|article| gloss.strip_suffix(article))
                .unwrap_or(gloss)
                .trim();
            if named && gloss_words(gloss).len() >= 2 && !gloss.contains(',') {
                return Some(Gloss::new(gloss.to_owned(), GlossKind::Reverse));
            }
        }
    }
    // A name in parentheses after what it names: "Continuous
    // integration checks (CI) run on every change".
    if tail.starts_with(')') {
        if let Some(head) = before.trim_end().strip_suffix('(') {
            let gloss = head
                .rsplit(['.', '\n', ';'])
                .next()
                .unwrap_or_default()
                .trim();
            if gloss_words(gloss).len() >= 2 {
                return Some(Gloss::new(gloss.to_owned(), GlossKind::Reverse));
            }
        }
    }
    None
}

/// The sentence the term sits in, up to the term. A line break bounds
/// it too, because these sources are messages and snippets rather than
/// wrapped books.
fn clause_before(text: &str, start: usize) -> &str {
    let before = &text[..start];
    match before.rfind(['.', '!', '?', ';', '\n']) {
        Some(at) => &before[at + 1..],
        None => before,
    }
}

/// Whether the clause in front of the term guesses, conditions or
/// denies rather than stating. Nothing used to look at these words at
/// all, so "maybe frob is the runner cache" and "if frob is the runner
/// cache, the sweep would have cleared it" filed as cleanly as a
/// definition did.
fn clause_hedges(before: &str) -> bool {
    let tokens = gloss_tokens(before);
    if tokens.iter().any(|word| HEDGE_WORDS.contains(word))
        || HEDGE_PHRASES.iter().any(|phrase| before.contains(phrase))
    {
        return true;
    }
    // A conditional governs the segment it's in, which is the part
    // after the sentence's last comma.
    let segment = before.rsplit(',').next().unwrap_or_default();
    gloss_tokens(segment)
        .iter()
        .any(|word| CONDITIONALS.contains(word))
}

/// Whether the defining sentence asks rather than states, or takes its
/// gloss back — in the sentence itself, or in the one right after it.
/// The scan starts where the gloss does, so a heading's gloss line and
/// a reply's answer are what's judged.
fn clause_asks_or_corrects(text: &str, end: usize, gloss: &Gloss) -> bool {
    let mut from = end;
    if gloss.answered_question {
        from += text[from..].find('?').map_or(0, |at| at + 1);
    }
    if text[from..].starts_with('\n') {
        from += 1;
    }
    let rest = &text[from..];
    let stop = rest.find(['.', '!', '?', '\n']).unwrap_or(rest.len());
    let sentence = &rest[..stop];
    if rest[stop..].starts_with('?') {
        return true;
    }
    if CORRECTIONS.iter().any(|phrase| sentence.contains(phrase)) {
        return true;
    }
    // "Frob is the runner cache. Actually it schedules retries."
    let next = rest[stop..]
        .strip_prefix('.')
        .unwrap_or_default()
        .trim_start();
    [
        "actually",
        "correction",
        "in fact",
        "no,",
        "nope",
        "rather,",
        "scratch that",
        "that is wrong",
        "that was wrong",
    ]
    .iter()
    .any(|opener| {
        next.strip_prefix(opener)
            .is_some_and(|rest| rest.chars().next().is_none_or(|c| !c.is_alphanumeric()))
    })
}

/// Whether the gloss itself refuses to define: it negates, hedges,
/// reports a status, counts a status section's failures, or names an
/// owner instead of a meaning. Each refusal reads the shape that
/// carried the gloss, because the same opening word isn't the same
/// claim after a copula and after a colon.
fn gloss_refused(gloss: &Gloss, bounded: &str) -> bool {
    let tokens = gloss_tokens(bounded);
    let mut at = 0;
    while tokens
        .get(at)
        .is_some_and(|word| GLOSS_FILLERS.contains(word))
    {
        at += 1;
    }
    let Some(&first) = tokens.get(at) else {
        return true;
    };
    let next = tokens.get(at + 1).copied();
    let kind = gloss.kind;
    let defining_cue = matches!(
        kind,
        GlossKind::Strong | GlossKind::Separator | GlossKind::Heading
    );
    if HEDGE_WORDS.contains(&first)
        || TEMPORAL_FIRST.contains(&first)
        || MODAL_FIRST.contains(&first)
        || ["likely", "going", "seems", "seemed"].contains(&first)
    {
        return true;
    }
    // Negation in front of the gloss, which the word support could
    // never see: `not` is a stopword there, so "frob is not the runner
    // cache" supported "the runner cache" perfectly. A verb term can
    // still mean not doing something after a defining cue.
    let negated_verb = defining_cue && next.is_some_and(|word| word.ends_with("ing"));
    match first {
        "not" | "never" if !negated_verb => return true,
        "neither" | "nor" => return true,
        "no" if kind == GlossKind::Copula
            || kind == GlossKind::Appositive
            || matches!(next, Some("longer" | "more" | "the" | "a" | "an")) =>
        {
            return true;
        }
        "isn't" | "isn\u{2019}t" | "aren't" | "aren\u{2019}t" | "wasn't" | "wasn\u{2019}t"
        | "weren't" | "weren\u{2019}t" | "can't" | "can\u{2019}t" | "cannot" | "won't"
        | "won\u{2019}t" => return true,
        _ => {}
    }
    // A reverse gloss is negated at its far end, just in front of the
    // naming cue: "the runner cache is not called frob".
    if kind == GlossKind::Reverse
        && tokens.iter().rev().take(3).any(|word| {
            [
                "aren't",
                "aren\u{2019}t",
                "isn't",
                "isn\u{2019}t",
                "longer",
                "never",
                "not",
                "wasn't",
                "wasn\u{2019}t",
                "weren't",
                "weren\u{2019}t",
            ]
            .contains(word)
        })
    {
        return true;
    }
    if STATUS_WORDS.contains(&first) {
        // After a copula the word is the claim. Elsewhere it may modify
        // a noun, and then a noun has to follow inside a phrase long
        // enough to be one: "green build marker for the gate" passes,
        // "down for maintenance" and "green again" don't.
        let modifier = kind != GlossKind::Copula
            && tokens.len() - at >= 3
            && next.is_some_and(|word| !NON_NOUN.contains(&word) && !STATUS_WORDS.contains(&word));
        if !modifier {
            return true;
        }
    }
    if kind != GlossKind::Descriptive
        && ["in", "on", "at", "under", "over", "behind", "ahead", "to"].contains(&first)
    {
        // `in-memory` never reaches here, since hyphens survive the
        // fold. What's left is a place or a direction, except for the
        // verb term's own shape: "frob means to rebuild the runner
        // cache" and "- frob: to rebuild runner caches".
        let to_verb = first == "to"
            && (defining_cue || kind == GlossKind::Reverse)
            && next.is_some_and(|word| {
                ![
                    "a", "an", "it", "that", "the", "them", "this", "those", "these",
                ]
                .contains(&word)
                    && !NON_NOUN.contains(&word)
                    && !word.ends_with("ing")
            });
        if !to_verb {
            return true;
        }
    }
    if matches!(kind, GlossKind::Heading | GlossKind::Separator) {
        let counted = first.chars().all(|c| c.is_ascii_digit()) || COUNT_WORDS.contains(&first);
        if (counted && next.is_some_and(|word| EVENT_WORDS.contains(&word)))
            || (EVENT_WORDS.contains(&first) && tokens.contains(&"since"))
        {
            return true;
        }
        // An owner in front of the gloss is a status section, not a
        // meaning: "frob: platform team owns the migration". A
        // relative clause ends the reach, so "the cache that the
        // platform team owns" still defines.
        if tokens[at + 1..]
            .iter()
            .take(4)
            .take_while(|word| !["that", "which", "who"].contains(word))
            .any(|word| ["own", "owns"].contains(word))
        {
            return true;
        }
    }
    false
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
    // One line, however short it is. Sources here are messages and
    // snippets, not wrapped books, and keeping the next line where the
    // first held under three words let "frob: a cache" over an
    // unrelated packaging line support a definition about packaging.
    // The sentence bound above never covered that, since the line
    // under a short gloss is a sentence of its own.
    if let Some(at) = gloss.find('\n') {
        end = end.min(at);
    }
    &gloss[..end]
}

/// Every explicit gloss `source` carries for `term`, each bounded to
/// its own sentence and line, in the order the term occurs.
///
/// This is the whole of [`explicit_definition`] except the last step,
/// which compares a proposed definition's words with a gloss. The
/// scope retry asks the same search whether an eligible source holds
/// a defining shape at all (`#3463`), and sharing the code is what
/// keeps that question from drifting away from the filing gate: a
/// second, looser idea of a gloss would buy a model call wherever a
/// usage looked promising, while a narrower one would refuse a retry
/// beside a source the gate itself would have accepted. A gloss with
/// no content words isn't returned, since no definition could ever
/// draw its words from one.
fn explicit_glosses(term: &str, source: &str) -> Vec<String> {
    let text = pattern_text(source);
    let needle = crate::glossary_query::match_fold(term);
    bounded_spans(&text, &needle)
        .into_iter()
        .filter_map(|(start, end)| {
            let gloss = gloss_at(&text, start, end)?;
            if clause_hedges(clause_before(&text, start))
                || clause_asks_or_corrects(&text, end, &gloss)
            {
                return None;
            }
            let bounded = bounded_gloss(&gloss.text);
            if gloss_refused(&gloss, bounded) || gloss_words(bounded).is_empty() {
                return None;
            }
            Some(bounded.to_owned())
        })
        .collect()
}

/// Whether `source` carries an explicit gloss for `term`, whatever
/// words a definition drawn from it might use. See
/// [`explicit_glosses`]; the residuals named on
/// [`explicit_definition`] stand here too, so a property copula
/// counts, which is why this only ever buys a model another look
/// rather than filing anything itself.
fn has_explicit_gloss(term: &str, source: &str) -> bool {
    !explicit_glosses(term, source).is_empty()
}

/// Whether `source` explicitly defines `term`, and `definition` is the
/// gloss it carries rather than a meaning the model coined around it.
///
/// `source` is the part of the chosen source the model was actually
/// shown, so a source that fell off the evidence cut can't define
/// anything. Code checks four things, because each one alone has a
/// hole the old lookup fell through. The term stands in the source as
/// its own words, never as half of `anti-frob`. The words around it
/// take a defining shape — the bullet a coding agent answers in, a
/// heading, `means to <verb>`, an `aka` — and the clause carrying that
/// shape states rather than negates, asks, hedges or corrects itself,
/// so "Row 7: still broken", "frob is not the runner cache" and "the
/// frobnicator exploded again" are usages however confidently the
/// model answers. The gloss stops at its own sentence and its own
/// line. And more than two thirds of the definition's distinct content
/// words come from that gloss, so a real definition can't launder an
/// invented meaning and repeats can't dilute the words that weren't
/// there.
///
/// This is a structural check, not understanding, and its residuals
/// are named in the fixtures rather than hidden. The property copula
/// still passes: "frob is owned by the platform team", "is expensive
/// because each run rebuilds images" and "was deleted from the runner
/// cache" all read as a copula over a supported phrase, and telling
/// them from "is used by runners to cache results" takes the
/// understanding this check doesn't have. So do a status written as a
/// noun phrase ("Row 7: the broken widget build, again"), an action
/// item after a colon, which is spelled exactly like a verb term's
/// answer, and a parenthetical instance. In the other direction a
/// genuine definition in a shape nobody listed — "the Zephyr cache
/// keeps runner results", a gloss whose substance sits in its second
/// sentence, a paraphrase that shares few words with its source —
/// becomes a miss carrying its sources. A miss can be asked about; a
/// filed coinage can't, which is the trade this slice makes on purpose.
#[must_use]
pub fn explicit_definition(term: &str, definition: &str, source: &str) -> bool {
    let term_words = gloss_words(term);
    // Distinct words, or one invention rides in behind repeats of the
    // gloss: "runner runner runner cache cache cache scheduler".
    let wanted: BTreeSet<String> = gloss_words(definition)
        .into_iter()
        .filter(|word| !term_words.contains(word))
        .collect();
    if wanted.is_empty() {
        return false;
    }
    explicit_glosses(term, source).iter().any(|bounded| {
        let held: BTreeSet<String> = gloss_words(bounded).into_iter().collect();
        // A one-content-word gloss stands where it's exact, since
        // "TBH means honestly" and "the AI cache" have no longer
        // honest shape. More than two thirds everywhere else, so
        // one invented word among three doesn't ride through.
        let supported = wanted.iter().filter(|word| held.contains(*word)).count();
        supported >= 1 && supported * 3 > wanted.len() * 2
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
#[derive(Clone)]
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
/// [`crate::glossary_query::QUERY_BUDGET`] planned message searches or
/// this seed's own search cap, or past the tighter of the state's
/// time budget and this seed's own retrieval time. Each planned query
/// and link token runs over this channel and the rest as two disjoint
/// scopes, with today's limit per scope (`#3463`), and it still counts
/// as one search with its hit counts summed. Ranking afterwards keeps
/// its shape; it just stops being the only defence, because a merged
/// search cut to its limit across channels and trimmed everything
/// older than the newest point any channel stopped on, so a busy
/// foreign channel could spend this one's limit and row budget before
/// the resolver ranked anything. What partitioning doesn't promise is
/// worth saying too: within one channel, search is still newest-first
/// under a limit and a row budget, so this channel's own newer usages
/// can still keep its older definition out of a twelve-hit answer.
/// Another seed's overrun never narrows either cap. Every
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
    // This seed's own caps. `spend` still gathers what the batch
    // spent, but nothing here reads it back: the thread fetch and the
    // recent-history scan below run before the time cap is ever
    // consulted, so charging them to a shared pool would starve
    // later terms and turn them into misses nobody searched for.
    let (search_cap, time_cap) = budget.retrieval_caps(state.glossary_time_budget_ms);
    let split = gq::split_head(selected);
    trace.head = split.head.clone();
    trace.qualifier = split.qualifier.clone();
    let target = HeadTarget::new(selected, &split);
    // This channel and the rest, disjoint (`#3463`).
    // `server_search::search` already takes the channel list, and
    // reply extraction already hands it one channel, so a scoped
    // search is neither a new API nor a new idea here. Each half keeps
    // its own merge, which is the point: the merged answer cut to one
    // limit across channels and discarded everything older than the
    // newest point any channel stopped on, its row budget included.
    // The duplicated work is parsing the query twice and rendering up
    // to twice as many hits, both bounded and both small beside the
    // cache search, since every channel still resolves its
    // classification once and searches its copy once per query.
    let (this_channel, the_rest): (Vec<_>, Vec<_>) = state
        .all_channels()
        .into_iter()
        .partition(|channel| channel.id.as_str() == channel_id);
    let search = async |q: &str, limit: usize| -> Vec<Message> {
        let ask = crate::server_search::Ask {
            q: q.to_owned(),
            tz: None,
            below_ms: None,
            limit: Some(limit),
            // Evidence never comes from infrastructure (`#3468`): a
            // definition answer teaches the glossary only through
            // the thread recorded for its question.
            include_system: false,
        };
        let (local, rest) = tokio::join!(
            crate::server_search::search(state, caller, this_channel.clone(), &ask),
            crate::server_search::search(state, caller, the_rest.clone(), &ask),
        );
        // Each scope fails on its own. One closure over every channel
        // turned a single `Err` into no hits at all, so a store that
        // couldn't answer a foreign channel's classification took
        // this channel's answer down with it.
        let mut hits = local.map(|answer| answer.hits).unwrap_or_default();
        hits.extend(rest.map(|answer| answer.hits).unwrap_or_default());
        hits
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
        // Six hits per scope, one search against the budget, and the
        // logged hit count sums both halves.
        let found = search(token, 6).await;
        searches += 1;
        let mut kept = 0;
        for hit in &found {
            let folded = crate::search_query::fold(&hit.content);
            if folded.contains(&token.to_lowercase())
                && !held_ids(&[&thread_hits, &recent_hits, &link_hits], &hit.id)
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
        // A bucket already full of this channel's hits needs no more
        // tokens; foreign hits alone don't close it.
        if link_hits
            .iter()
            .filter(|(_, m)| m.channel_id.as_str() == channel_id)
            .count()
            >= GLOSSARY_BUCKET_SLOTS
        {
            break;
        }
    }
    // This channel's link hits take the bucket's slots first
    // (`#3463`): another channel's message is context, and context
    // shouldn't crowd out a source that may actually define the term.
    link_hits.sort_by_key(|(_, m)| m.channel_id.as_str() != channel_id);
    link_hits.truncate(GLOSSARY_BUCKET_SLOTS);
    strong += link_hits
        .iter()
        .filter(|(fit, m)| fit.strong && m.channel_id.as_str() == channel_id)
        .count();
    // Global searches, head first, rarity-weighted by definitional
    // fit. Twelve hits per scope, one search against the budget per
    // planned query, and the logged hit count sums both halves.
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
                let fit = target.fit(hit);
                if fit.conflicts {
                    continue;
                }
                // Only a local definition stops the searching. A
                // strong hit elsewhere can't define the term here, so
                // letting it spend the strong count would end the
                // search before this channel's own answer turned up.
                if fit.strong && hit.channel_id.as_str() == channel_id {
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
    global.sort_by_key(|(fit, m)| {
        (
            m.channel_id.as_str() == channel_id,
            fit.score,
            m.created_ms().unwrap_or(0),
        )
    });
    global.reverse();
    let mut hits: Vec<Message> = Vec::new();
    let mut meta = Vec::new();
    let lists = [
        ("thread", thread_hits),
        ("channel_recent", recent_hits),
        ("link", link_hits),
        ("global", global),
    ];
    // Local candidates fill the twelve slots in bucket order, and
    // another channel's context takes what's left. Bucket order alone
    // let four foreign link hits close the list in front of this
    // channel's older defining message.
    for want_local in [true, false] {
        for (bucket, list) in &lists {
            for (fit, message) in list {
                if (message.channel_id.as_str() == channel_id) != want_local
                    || hits.len() >= GLOSSARY_MAX_CANDIDATES
                {
                    continue;
                }
                // Buckets count what the model was handed, since a
                // foreign link hit a local global hit pushed out
                // isn't a candidate in any honest sense.
                match *bucket {
                    "thread" => trace.buckets.thread += 1,
                    "channel_recent" => trace.buckets.channel_recent += 1,
                    "link" => trace.buckets.link += 1,
                    _ => trace.buckets.global += 1,
                }
                meta.push(glossary_candidate(message, bucket, fit));
                hits.push(message.clone());
            }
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
/// One message as a glossary source, linked in-app. Definition sites
/// and observed uses share this, so a use and a site naming the same
/// message can't link it two ways.
#[must_use]
pub fn message_glossary_source(state: &AppState, message: &Message) -> GlossarySource {
    let reference = message_evidence(state, message);
    GlossarySource::Message {
        channel: message.channel_id.as_str().to_owned(),
        message: message.id.as_str().to_owned(),
        href: reference.href,
        label: reference.label,
    }
}

fn message_evidence(state: &AppState, message: &Message) -> EvidenceRef {
    let provider = state
        .channel(message.channel_id.as_str())
        .map_or_else(|| "chat".to_owned(), |c| state.link_provider_key(&c));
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
        message: Some(message.clone()),
        excerpt: String::new(),
    }
}

fn document_evidence(hit: &crate::documents::DocSearchHit) -> EvidenceRef {
    EvidenceRef {
        kind: SourceKind::Document,
        id: hit.key.clone(),
        channel: String::new(),
        href: hit.key.clone(),
        label: format!("document: {}", hit.title),
        message: None,
        excerpt: String::new(),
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
            message: None,
            excerpt: String::new(),
        },
        GlossarySource::Document {
            key, href, label, ..
        } => EvidenceRef {
            kind: SourceKind::Document,
            id: key.clone(),
            channel: String::new(),
            href: href.clone(),
            label: label.clone(),
            message: None,
            excerpt: String::new(),
        },
        GlossarySource::Link { href, label } => EvidenceRef {
            kind: SourceKind::Link,
            id: href.clone(),
            channel: String::new(),
            href: href.clone(),
            label: label.clone(),
            message: None,
            excerpt: String::new(),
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

/// Where one evidence source stands beside the channel that asked
/// (`#3463`). The scope travels in the prompt header and in code at
/// once, because asking a model to prefer local sources isn't a
/// boundary: the filing gate reads the same value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EvidenceScope {
    /// A message in the channel that asked.
    ThisChannel,
    /// A fetched document this channel mentioned, which is what makes
    /// it the channel's document rather than the deployment's.
    DocumentMentionedHere,
    /// A message in another channel: context, never a definition.
    AnotherChannel,
    /// A document no surviving mention ties to this channel.
    DocumentNotMentionedHere,
}

impl EvidenceScope {
    fn as_str(self) -> &'static str {
        match self {
            Self::ThisChannel => "this_channel",
            Self::DocumentMentionedHere => "document_mentioned_here",
            Self::AnotherChannel => "another_channel",
            Self::DocumentNotMentionedHere => "document_not_mentioned_here",
        }
    }
    /// Whether this source may define a term for the channel, and so
    /// land in its glossary.
    fn may_define(self) -> bool {
        matches!(self, Self::ThisChannel | Self::DocumentMentionedHere)
    }
}

/// One evidence source as the model was shown it. `check` is the part
/// that survived the evidence cut, which is all that may define a term.
struct ShownSource {
    reference: EvidenceRef,
    check: String,
    message: Option<Message>,
    document: Option<crate::documents::DocSearchHit>,
    scope: EvidenceScope,
}

/// The evidence text and its sources, cut as the old lookup cut them:
/// 400 characters per source, 6,000 in all. What changed is the
/// order the cut meets them in. This channel's messages and the
/// documents it mentioned stand first, so context from elsewhere
/// can't spend the room a defining source needed, and every header
/// names its scope for the model beside the code that enforces it.
fn shown_evidence(
    state: &AppState,
    channel_id: &str,
    hits: &[Message],
    docs: &[(crate::documents::DocSearchHit, bool)],
) -> (String, Vec<ShownSource>) {
    const EVIDENCE_CHARS: usize = 6000;
    let mut pending: Vec<(ShownSource, String, String, Option<String>)> = Vec::new();
    for message in hits {
        let scope = if message.channel_id.as_str() == channel_id {
            EvidenceScope::ThisChannel
        } else {
            EvidenceScope::AnotherChannel
        };
        let label = if message.spoken_time.is_empty() {
            message.timestamp.clone()
        } else {
            message.spoken_time.clone()
        };
        let header = format!(
            "[msg id={} channel={} scope={} at={} by={}] ",
            message.id.as_str(),
            message.channel_id.as_str(),
            scope.as_str(),
            label,
            message.author
        );
        pending.push((
            ShownSource {
                reference: message_evidence(state, message),
                check: String::new(),
                message: Some(message.clone()),
                document: None,
                scope,
            },
            header,
            message.content.chars().take(400).collect(),
            None,
        ));
    }
    for (hit, mentioned_here) in docs {
        let scope = if *mentioned_here {
            EvidenceScope::DocumentMentionedHere
        } else {
            EvidenceScope::DocumentNotMentionedHere
        };
        let header = format!(
            "[doc key={} scope={} title={}] ",
            hit.key,
            scope.as_str(),
            hit.title
        );
        pending.push((
            ShownSource {
                reference: document_evidence(hit),
                check: String::new(),
                message: None,
                document: Some(hit.clone()),
                scope,
            },
            header,
            hit.snippet.chars().take(400).collect(),
            Some(hit.title.clone()),
        ));
    }
    // Stable, so retrieval order stands inside each scope.
    pending.sort_by_key(|(source, _, _, _)| !source.scope.may_define());
    let mut evidence = String::new();
    let mut sources = Vec::new();
    for (mut source, header, body, title) in pending {
        let start = evidence.chars().count() + header.chars().count();
        evidence.push_str(&header);
        evidence.push_str(&body);
        evidence.push('\n');
        let room = EVIDENCE_CHARS.saturating_sub(start);
        let seen: String = body.chars().take(room).collect();
        source.check = match title {
            // A document's title stood in the evidence too, and a
            // title over its snippet is a heading shape.
            Some(title) if !seen.is_empty() => format!("{title}\n{seen}"),
            _ => seen,
        };
        source.reference.excerpt = source.check.clone();
        sources.push(source);
    }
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

/// A verified definition the scope gate turned away, kept across the
/// seed's second attempt so a retry that declines still answers with
/// the same honest miss the first attempt would have earned, term,
/// definition and scope included.
struct RefusedDefinition {
    term: String,
    definition: String,
    scope: EvidenceScope,
}

/// The cross-channel miss, in words bounded retrieval can stand
/// behind. It used to say nothing in this channel defined the term,
/// which a capped cache searched under limits has never been able to
/// prove, and which was plainly false wherever eligible evidence
/// stood in front of a model that chose context instead.
fn cross_channel_miss(
    selected: &str,
    refused: &RefusedDefinition,
    searched_reason: &str,
    references: Vec<EvidenceRef>,
    trace: &mut crate::glossary_lookup_log::LookupRecord,
) -> SeedResult {
    trace.outcome = "miss_cross_channel_definition".to_owned();
    trace.term = Some(refused.term.clone());
    trace.definition = Some(refused.definition.clone());
    let where_it_stood = match refused.scope {
        EvidenceScope::AnotherChannel => "another channel defines it",
        _ => "a document this channel hasn't mentioned defines it",
    };
    miss(
        selected,
        Dangling::UsageOnly,
        &format!(
            "I didn't find a definition in this channel for {:?}, though {where_it_stood}; \
             this channel keeps its own glossary, so I didn't file that meaning here. \
             {searched_reason}",
            refused.term
        ),
        references,
    )
}

/// A scope retry that came back unusable. Code already knows a
/// defining shape stood in front of the model, since that's what
/// bought the call, so garbage, a term outside the seed, an unlinked
/// source or usage dressed up can't read as a miss: none of them is a
/// judgement that this channel holds no definition. Only an explicit
/// decline is. The record keeps an empty outcome, as every errored
/// seed's does, while the resolver's own code for which way the
/// retry failed stands in it — the caller writes its API code only
/// where the resolver didn't — and the node keeps its evidence,
/// since Daily's lookup-error request
/// still wants messages to point at.
fn scope_retry_error(
    selected: &str,
    references: Vec<EvidenceRef>,
    trace: &mut crate::glossary_lookup_log::LookupRecord,
    code: &str,
    why: &str,
) -> SeedResult {
    trace.error = Some(code.to_owned());
    let mut node = bare_node(selected, Status::Dangling(Dangling::LookupError), true);
    node.evidence = references;
    seed_error(
        node,
        ResolveError::Summarizer(crate::summarize::SummaryError::Shape(why.to_owned())),
    )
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

pub(crate) fn reviewed_definition(entry: &crate::glossary::GlossaryEntry) -> Definition {
    Definition {
        term: entry.term.clone(),
        definition: entry.definition.clone(),
        origin: Origin::Reviewed,
        sourced: true,
        case_sensitive: entry.case_sensitive,
        source: None,
        dependencies: Vec::new(),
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
        dependencies: held.row.dependencies.clone(),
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
    // 1. Exact-hit short-circuit: no model call. Reviewed spans
    // first, probes included, then the learned spans. Reviewed used
    // to match prefixes alone while learned matched any span, so a
    // reviewed name in the middle of a selection could be answered by
    // a learned gloss for the same words; reviewed wins in every
    // view (`#3456`), and the snapshot no longer carries that row
    // either. A learned row whose source no longer links doesn't
    // answer here; retrieval may replace it, and a miss is honester
    // than a dangling link.
    let words: Vec<&str> = selected.split_whitespace().collect();
    for take in (1..=words.len()).rev() {
        for start in 0..=(words.len() - take) {
            let candidate = words[start..start + take].join(" ");
            if let Some(entry) = snapshot
                .reviewed
                .iter()
                .find(|e| e.term.eq_ignore_ascii_case(&candidate))
            {
                return cached_result(reviewed_definition(entry), "reviewed_hit", true, trace);
            }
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
    // First attempts alone answer to the shared pool. A retry that
    // simply incremented spend would let a pathological first term
    // spend a later term's call, which is exactly the starvation the
    // per-seed retrieval caps were built to prevent.
    if policy.probe != Some(Probe::Retrieval)
        && spend.model_calls.saturating_sub(spend.scope_retries) >= budget.model_calls
    {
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
    // Documents this channel mentioned take the bucket first, and the
    // rest are context (`#3463`); `#3417`'s channel scope is what
    // tells the two apart, from surviving mentions alone. `#3467`: the
    // copies examined are the ones a reader may see, because a
    // definition answer's source mustn't teach the next definition
    // through the copy it caused to be fetched. A store that can't
    // answer leaves this bucket empty and says so in the log, rather
    // than failing a lookup the other evidence can still settle.
    let visible = match ops::document_view(state, policy.caller).await {
        Ok(view) => view.entries,
        Err(error) => {
            tracing::warn!(error = %error, "document evidence unavailable");
            Vec::new()
        }
    };
    let space_form = selected.replace('-', " ").trim().to_owned();
    // One pass per spelling, with the mention scope beside each hit:
    // searching mentioned documents and then every document cloned
    // the whole fetched cache twice per seed, four times for a
    // hyphenated term, and the two lists haven't moved.
    let (mut mentioned_docs, mut every_doc) = state
        .documents
        .search_documents_by_mention(&doc_query, 5, channel_id, &visible);
    if space_form != selected {
        let (mentioned, every) = state.documents.search_documents_by_mention(
            &crate::search_query::parse(&space_form),
            5,
            channel_id,
            &visible,
        );
        for (hits, more) in [(&mut mentioned_docs, mentioned), (&mut every_doc, every)] {
            for hit in more {
                if hits.len() < 5 && !hits.iter().any(|held| held.key == hit.key) {
                    hits.push(hit);
                }
            }
        }
    }
    let mut doc_hits: Vec<(crate::documents::DocSearchHit, bool)> =
        mentioned_docs.into_iter().map(|hit| (hit, true)).collect();
    for hit in every_doc {
        if doc_hits.len() < 5 && !doc_hits.iter().any(|(held, _)| held.key == hit.key) {
            doc_hits.push((hit, false));
        }
    }
    trace.ms.docs = u64::try_from(docs_started.elapsed().as_millis()).unwrap_or(u64::MAX);
    trace.buckets.docs = doc_hits.len();
    trace.docs = doc_hits.iter().map(|(h, _)| h.key.clone()).collect();
    if hits.is_empty() && doc_hits.is_empty() {
        trace.outcome = "miss_no_evidence".to_owned();
        return miss(
            &selected,
            Dangling::NoDefinition,
            &searched_reason,
            Vec::new(),
        );
    }
    let (mut evidence, mut sources) = shown_evidence(state, channel_id, &hits, &doc_hits);
    let references: Vec<EvidenceRef> = sources.iter().map(|s| s.reference.clone()).collect();
    // A retrieval probe stops here: evidence means a local candidate
    // that names the head on word boundaries with a definitional cue,
    // or a document this channel mentioned. Context from elsewhere
    // isn't evidence a probe may call strong, since no lookup could
    // file a definition from it.
    let Some(agent) = agent.filter(|_| policy.probe != Some(Probe::Retrieval)) else {
        if strong > 0 || doc_hits.iter().any(|(_, here)| *here) {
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
    // 3. The model step: pick the logical term, define it from
    // evidence. Once, ordinarily. A seed whose first attempt chose
    // context beside an eligible gloss gets one bounded second
    // attempt over eligible sources alone (`#3463`), and both
    // attempts run this same stretch, because a retry that skipped a
    // gate would be a new hole rather than a repair. An operator's
    // full probe retries too, since it exists to measure the real
    // lookup; a retrieval probe already stopped above and still
    // calls no model at all.
    let system = "You maintain a project glossary. From the fenced evidence only, decide what \
the reader's selected words mean. Choose the logical term: the shorter name when the phrase \
around it is just this instance of it, the full phrase when the phrase itself is the named \
thing. The term must be words from the selection itself. When the selection is a head phrase followed by a qualifier, as in \"Row 4, the nightly \
build check\", the head phrase is usually the term and the qualifier describes it. Answer with \
exactly one JSON object and nothing else: \
{\"term\": \"<term>\", \"definition\": \"<one line, at most 240 characters>\", \
\"source_kind\": \"message\" or \"document\", \"source_id\": \"<the msg id or doc key the \
definition rests on>\"}. Answer {\"term\": null} unless one source explicitly defines the term: a source that only uses the words, reports their status, or mentions them in passing is not a definition, however much it suggests one. Write the definition in the defining source's own words. Never invent a meaning the evidence does not support, and never copy a usage sentence as the definition. Sources marked scope=another_channel or scope=document_not_mentioned_here are context only: never choose one as the source, however clearly it defines the term, because this channel keeps its own glossary.";
    let qualifier_line = trace
        .qualifier
        .as_deref()
        .map(|q| format!("Qualifier: {q}\n"))
        .unwrap_or_default();
    // Who answered comes from the completion, never from the
    // configuration (`#3457`). The configured model is the first
    // backend's, fixed at startup, and stamping it here before the
    // call ran filed a fallback's answer — and a call every backend
    // failed — under the primary's name.
    let mut winner: Option<crate::summarize::CallWinner> = None;
    // What the scope gate refused, once it has. Its presence is also
    // what makes this the second attempt, and the retry's evidence
    // holds eligible sources alone, so the loop can't come round a
    // third time: nothing left in it can fail the scope gate.
    let mut refused: Option<RefusedDefinition> = None;
    let (term, definition_text, chosen_at) = loop {
        let prompt = format!(
        "Selected words: {selected}\nHead phrase: {}\n{qualifier_line}Containing line: {context}\n\nEvidence:\n{}",
        trace.head,
        untrusted::fenced(&evidence)
    );
        let model_started = std::time::Instant::now();
        spend.model_calls += 1;
        if refused.is_some() {
            // Charged where the call happens, a transport failure
            // included: the call was made, and the log should say the
            // model disobeyed once whatever the second attempt did.
            spend.scope_retries += 1;
            trace.scope_retry = true;
            // The retry is a second call and can land on a second
            // provider, so the first attempt's winner moves aside
            // rather than being overwritten by whatever answers next,
            // a transport failure included. It moves, rather than
            // being copied (`#3457` review): both error arms below
            // return the trace as it stands, and a retry that failed
            // on every backend used to file its error under the
            // first provider, with that provider repeated beside it.
            // An outcome that rests on a failure has no winner.
            trace.first_attempt = winner.take();
            trace.backend = None;
            trace.dialect = None;
            trace.model = None;
        }
        let raw = agent.complete_prompt_with_meta(system, &prompt).await;
        trace.ms.model = trace
            .ms
            .model
            .saturating_add(u64::try_from(model_started.elapsed().as_millis()).unwrap_or(u64::MAX));
        let raw = match raw {
            Ok(completion) => {
                let answered = completion.winner();
                spend.winners.push(answered.clone());
                trace.backend = Some(answered.backend.clone());
                trace.dialect = answered.dialect.clone();
                trace.model = answered.model.clone();
                winner = Some(answered);
                completion.text
            }
            Err(crate::summarize::SummaryError::NotConfigured(_)) => {
                return seed_error(
                    bare_node(&selected, Status::Unattempted(Unattempted::NoModel), true),
                    ResolveError::NotAvailable,
                );
            }
            Err(other) => {
                let mut node = bare_node(&selected, Status::Dangling(Dangling::LookupError), true);
                node.evidence = references;
                return seed_error(node, ResolveError::Summarizer(other));
            }
        };
        let parsed: Option<serde_json::Value> = serde_json::from_str(raw.trim()).ok();
        // An explicit `{"term": null}` is the model judging the evidence
        // it was shown. Everything else that names no term — text that
        // isn't JSON, an object without the field, a term that isn't a
        // string or stands empty — is an answer nobody can use. The first
        // attempt keeps reading both as a decline, as it always has; the
        // retry can't, because code knows a defining shape stood in front
        // of the model there.
        let declined = parsed.as_ref().is_some_and(|parsed| {
            parsed.is_object() && parsed.get("term") == Some(&serde_json::Value::Null)
        });
        let parsed = parsed.unwrap_or(serde_json::Value::Null);
        let term = parsed
            .get("term")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        let Some(term) = term else {
            if let Some(refused) = &refused {
                if !declined {
                    return scope_retry_error(
                        &selected,
                        references,
                        trace,
                        "scope_retry_garbage",
                        "the glossary retry answered in a shape that can't be used",
                    );
                }
                // The model has now judged the eligible evidence on its
                // own and found no definition in it — the eligible gloss
                // was a property copula or a status line, which the
                // check's own documentation admits it can't tell apart.
                // This miss is finally honest.
                return cross_channel_miss(&selected, refused, &searched_reason, references, trace);
            }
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
            let mut node = bare_node(&selected, Status::Dangling(Dangling::LookupError), true);
            node.evidence = references;
            return seed_error(
                node,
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
            let mut node = bare_node(&selected, Status::Dangling(Dangling::LookupError), true);
            node.evidence = references;
            return seed_error(
                node,
                ResolveError::Summarizer(crate::summarize::SummaryError::Shape(
                    "the glossary answer carried no definition".to_owned(),
                )),
            );
        };
        if !term_in_seed(&term, &selected, &trace.head) {
            if refused.is_some() {
                return scope_retry_error(
                    &selected,
                    references,
                    trace,
                    "scope_retry_term_not_in_seed",
                    "the glossary retry answered about a term outside the selection",
                );
            }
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
        let chosen_at = sources.iter().position(|source| {
            source.reference.kind.as_str() == source_kind && source.reference.id == source_id
        });
        let Some(chosen_at) = chosen_at else {
            if refused.is_some() {
                return scope_retry_error(
                    &selected,
                    references,
                    trace,
                    "scope_retry_unlinked_source",
                    "the glossary retry cited a source it wasn't shown",
                );
            }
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
        let chosen = &sources[chosen_at];
        // The cheap-grounding gate. The old lookup asked only that the cited
        // source be among the hits, and compared the definition with the
        // containing line alone, so any usage the model dressed up became a
        // learned row. Now the shown source itself must define the term.
        if !explicit_definition(&term, &definition_text, &chosen.check) {
            if refused.is_some() {
                // The same reasoning as garbage: a defining shape stood
                // in the retry's evidence and the model answered from
                // something else, or paraphrased it past recognition.
                // Neither says this channel holds no definition.
                return scope_retry_error(
                    &selected,
                    references,
                    trace,
                    "scope_retry_usage_only",
                    "the glossary retry cited a source that doesn't define the term",
                );
            }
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
        // The scope gate (`#3463`), after the definition check so the
        // outcome names a real definition turned away rather than usage
        // dressed up. The prompt already calls these sources context
        // only, and code doesn't rely on the model obeying it: a meaning
        // another channel or an unmentioned document carries never lands
        // in this channel's glossary.
        //
        // Refusing it isn't the end, though, and turning it straight into
        // a miss was the review's finding: the gate exists for a model
        // that disobeys the prompt, so it shouldn't convert that
        // disobedience into a factual claim about the channel, least of
        // all where a local definition stood in the same evidence ranked
        // ahead of the foreign one. Code doesn't guess the definition
        // itself — handing the foreign meaning to a local source would
        // file another team's words under a local citation wherever the
        // vocabularies overlapped, and the folded gloss alone is a
        // fragment no reader would recognise. It asks once more instead,
        // and only where an eligible source carries an explicit gloss for
        // the term the model named. That condition matters: without it,
        // the common disobedience, a foreign definition beside local
        // usages where the model should simply have declined, would buy a
        // second call that can only decline again.
        if !chosen.scope.may_define() {
            let turned_away = RefusedDefinition {
                term: term.clone(),
                definition: definition_text,
                scope: chosen.scope,
            };
            // `refused` is still empty here however the loop got here,
            // since a retry's evidence holds nothing this gate can
            // refuse. The check says the bound in code rather than only
            // in that argument.
            if !budget.scope_retry
                || refused.is_some()
                || !sources.iter().any(|source| {
                    source.scope.may_define() && has_explicit_gloss(&term, &source.check)
                })
            {
                return cross_channel_miss(
                    &selected,
                    &turned_away,
                    &searched_reason,
                    references,
                    trace,
                );
            }
            refused = Some(turned_away);
            // Eligible sources alone, rebuilt through the same cut.
            // They already stood first in it, so the retry can't show
            // less of them than the first call did, and no foreign scope
            // or excerpt reaches the second prompt at all.
            let local_hits: Vec<Message> = hits
                .iter()
                .filter(|message| message.channel_id.as_str() == channel_id)
                .cloned()
                .collect();
            let mentioned_docs: Vec<_> =
                doc_hits.iter().filter(|(_, here)| *here).cloned().collect();
            (evidence, sources) = shown_evidence(state, channel_id, &local_hits, &mentioned_docs);
            continue;
        }
        break (term, definition_text, chosen_at);
    };
    let chosen = &sources[chosen_at];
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
    let site_ms = chosen
        .message
        .as_ref()
        .and_then(crate::model::Message::created_ms);
    trace.source = Some(crate::glossary_lookup_log::LoggedSource {
        kind: chosen.reference.kind.as_str().to_owned(),
        id: chosen.reference.id.clone(),
        channel: chosen.reference.channel.clone(),
        href: match &source {
            GlossarySource::Message { href, .. }
            | GlossarySource::Document { href, .. }
            | GlossarySource::Link { href, .. } => href.clone(),
        },
        label: crate::glossary_history::source_label(&source),
        at_ms: site_ms,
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
            // The row's author is the model that answered the call
            // this definition rests on, empty where its backend
            // named none (`#3457`).
            model: winner
                .as_ref()
                .and_then(|held| held.model.clone())
                .unwrap_or_default(),
            created: jiff::Timestamp::now().to_string(),
            deleted: false,
            case_sensitive: false,
            channel: Some(channel_id.to_owned()),
            dependencies: Vec::new(),
            defined_on: None,
            verified_on: None,
        };
        if let Some(state_dir) = dyn_gloss::state_dir_of(state.config.storage.path.as_deref()) {
            // Off the async worker (`#3456`): an append waits for the
            // store lock, scans the store and syncs it, so a hung CLI
            // holding that lock would otherwise consume a worker per
            // request that files a definition.
            let filed = tokio::task::spawn_blocking(move || {
                let path = dyn_gloss::glossary_path(&state_dir);
                let done = crate::glossary_history::append_definition(&path, &row, site_ms, None);
                (row, done)
            })
            .await;
            match filed {
                Ok((row, Ok(_))) => {
                    saved = true;
                    // Later seeds see what this batch filed, as Daily's
                    // per-term reread let them.
                    snapshot.learned.retain(|held| held.row.norm != row.norm);
                    snapshot.learned.push(LearnedDefinition {
                        row,
                        source_still_links: true,
                    });
                }
                Ok((_, Err(error))) => {
                    tracing::warn!(error = %error, "dynamic glossary append failed");
                }
                Err(error) => {
                    tracing::warn!(error = %error, "dynamic glossary append task didn't finish");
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
        dependencies: Vec::new(),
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
/// is left, and the metric's extractor version says the same. A model
/// budget that runs out mid-chain leaves the later seed unattempted
/// and its parent unattempted with it, never unknown; retrieval caps
/// belong to each seed, so a slow term can't leave a later one
/// half-searched and reading as a miss.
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
        caller: Some(policy.asked_by.to_owned()),
        ..crate::glossary_lookup_log::LookupRecord::default()
    }
}

pub(crate) fn search_reached(oldest: Option<i64>, resume: Option<i64>, asked_ms: i64) -> bool {
    oldest.is_some_and(|at| at <= asked_ms)
        || resume.is_none()
        || resume.is_some_and(|at| at <= asked_ms)
}

/// One reply-search page as the paging loop reads it.
struct ReplyPage {
    hits: Vec<Message>,
    resume_below_ms: Option<i64>,
}

/// Page a reply search back to its question, charging `spend` for every
/// page asked for and for the loop's elapsed time on every exit. A failed
/// page still spent a search, and an error on the second page doesn't
/// lose the first page's time either, because the receipt publishes these
/// counters as what calibration spent. The search itself stays a callback
/// so a fixture can fail a later page, which the cache search can't be
/// made to do on cue.
async fn search_reply_pages<F, Fut>(
    budget: Budget,
    asked_ms: i64,
    spend: &mut Spend,
    mut search: F,
) -> Result<(Vec<Message>, bool), String>
where
    F: FnMut(Option<i64>) -> Fut,
    Fut: std::future::Future<Output = Result<ReplyPage, String>>,
{
    let mut hits = Vec::new();
    let mut below_ms = None;
    let mut reached = false;
    let started = std::time::Instant::now();
    let charge = |spend: &mut Spend| {
        spend.retrieval_ms = spend
            .retrieval_ms
            .saturating_add(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    };
    // Retrieval caps belong to this term, as in `resolve`: an earlier
    // term's slow search isn't this one's debt. Only the caller's model
    // calls answer to the shared spend.
    let pages = 5.min(budget.retrieval_searches);
    for _ in 0..pages {
        if u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX) >= budget.retrieval_ms {
            break;
        }
        spend.retrieval_searches = spend.retrieval_searches.saturating_add(1);
        let answer = match search(below_ms).await {
            Ok(answer) => answer,
            Err(why) => {
                charge(spend);
                return Err(why);
            }
        };
        let oldest = answer.hits.iter().filter_map(|m| m.created_ms()).min();
        let resume = answer.resume_below_ms;
        hits.extend(answer.hits);
        if search_reached(oldest, resume, asked_ms) {
            reached = true;
            break;
        }
        below_ms = resume;
    }
    charge(spend);
    Ok((hits, reached))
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
/// A question standing in a recorded definition thread is read from that
/// thread explicitly (`#3467`), cache only and whole. That's the
/// load-bearing counter-case to every other exclusion in the slice: a
/// term search with system included would also return the envelope that
/// asked, and one without it — which is what #3468 makes search — would
/// never find the answer at all. Reading the thread needs no flag,
/// because the question itself names where the answer belongs. A
/// question nothing can place in such a thread keeps the term search,
/// which hides system traffic in its SQL now (`#3468`) and still has its
/// hits checked against the rows in hand, since a root only the hub holds
/// can class a reply the copy's evidence couldn't. Infrastructure only
/// ever teaches the glossary through the thread recorded for it.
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
    let recorded = match question_id {
        Some(question_id) => {
            ops::definition_thread_for_question(state, caller, &channel.id, question_id)
                .await
                .map_err(|error| format!("placing the glossary question failed: {error}"))?
        }
        None => None,
    };
    let hits = if let Some(thread) = recorded {
        // The thread whole, then the term: a weekly thread carries
        // every term the week asked about, and showing the model the
        // earliest answers whatever they define would spend its three
        // calls before this term's turn. The scan counts its time and
        // no search, as a lookup's thread scan does.
        let started = std::time::Instant::now();
        let needle = crate::glossary_query::match_fold(term);
        let hits: Vec<Message> = ops::held_thread_messages(state, &channel.id, &thread)
            .await
            .into_iter()
            .filter(|message| {
                crate::glossary_query::bounded_contains(
                    &crate::glossary_query::match_fold(&message.content),
                    &needle,
                )
            })
            .collect();
        spend.retrieval_ms = spend
            .retrieval_ms
            .saturating_add(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
        hits
    } else {
        let (hits, reached) = search_reply_pages(budget, asked_ms, spend, |below_ms| {
            let channel = channel.clone();
            async move {
                crate::server_search::search(
                    state,
                    caller,
                    vec![channel],
                    &crate::server_search::Ask {
                        q: term.to_owned(),
                        tz: None,
                        below_ms,
                        limit: Some(50),
                        include_system: false,
                    },
                )
                .await
                .map(|answer| ReplyPage {
                    hits: answer.hits,
                    resume_below_ms: answer.resume_below_ms,
                })
                .map_err(|error| format!("searching for the agent reply failed: {error}"))
            }
        })
        .await?;
        if !reached {
            return Err("reply search didn't reach the question within its page bound".to_owned());
        }
        ops::without_system_messages(state, caller, &channel.id, hits)
            .await
            .map_err(|error| format!("classifying the reply search failed: {error}"))?
    };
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
    let Some(summarizer) = state.catchup_summarizer.clone() else {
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
        let completion = summarizer
            .complete_prompt_with_meta("You extract glossary definitions.", &prompt)
            .await
            .map_err(|error| error.to_string())?;
        spend.winners.push(completion.winner());
        let (raw, winner) = (completion.text.clone(), completion.winner());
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
            found = Some((reply, definition, winner));
            break;
        }
    }
    let Some((reply, definition, winner)) = found else {
        return Ok(None);
    };
    // A held definition wins over filing a fresh one, reviewed first. A
    // learned row whose source moved doesn't: this reply replaces it,
    // as a new dated meaning rather than over the old one.
    let held = snapshot(state, channel_id).await;
    let reference = message_evidence(state, &reply);
    let href = reference.href.clone();
    let source = GlossarySource::Message {
        channel: channel_id.to_owned(),
        message: reply.id.as_str().to_owned(),
        href: href.clone(),
        label: "agent reply".to_owned(),
    };
    let row = crate::glossary_dynamic::DynamicEntry {
        v: 1,
        norm: normalize(term),
        term: term.to_owned(),
        definition: definition.clone(),
        source: Some(source.clone()),
        model: winner.model.clone().unwrap_or_default(),
        // This stamp belongs to the unconditional definition below,
        // which appends against the snapshot and names no superseded
        // meaning (`#3456`). The judged proposal doesn't use it:
        // `append_judged` overwrites its own clone behind the lock, so
        // one row can serve both branches without either claiming the
        // other's instant.
        created: jiff::Timestamp::now().to_string(),
        deleted: false,
        case_sensitive: false,
        channel: Some(channel_id.to_owned()),
        dependencies: Vec::new(),
        defined_on: None,
        verified_on: None,
    };
    let dir = crate::glossary_dynamic::state_dir_of(state.config.storage.path.as_deref());
    if let Some(entry) = held
        .reviewed
        .iter()
        .find(|e| normalize(&e.term) == normalize(term))
    {
        // Reviewed wins, and the agent's different meaning isn't
        // thrown away with the race that produced it: it stays a
        // proposal a person decides (`#3456`).
        if let Some(dir) = &dir {
            if !crate::glossary_history::same_definition(&entry.definition, &definition) {
                // The standing read, the recording stamp and the append
                // under one lock in one blocking task, for the lookup
                // append's reason and so the proposal isn't judged
                // against a meaning that moved between them, or stamped
                // in front of one filed while it waited. The reader
                // still gets the reviewed gloss where the store
                // refuses, but the lost proposal
                // gets a line in the log rather than silence.
                let (dir, row, site_ms, channel, norm) = (
                    dir.clone(),
                    row.clone(),
                    reply.created_ms(),
                    channel_id.to_owned(),
                    normalize(term),
                );
                match tokio::task::spawn_blocking(move || {
                    crate::glossary_history::append_judged(
                        &crate::glossary_dynamic::glossary_path(&dir),
                        Some(&channel),
                        &norm,
                        &row,
                        |row, standing| {
                            crate::glossary_history::HistoryEvent::Proposal(
                                crate::glossary_history::ProposalEvent::coding_agent(
                                    row, site_ms, standing, true,
                                ),
                            )
                        },
                    )
                })
                .await
                {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) => {
                        tracing::warn!(error = %error, "glossary proposal append failed");
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, "glossary proposal task didn't finish");
                    }
                }
            }
        }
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
    if let Some(dir) = &dir {
        let (dir, row, site_ms) = (dir.clone(), row.clone(), reply.created_ms());
        tokio::task::spawn_blocking(move || {
            crate::glossary_history::append_definition(
                &crate::glossary_dynamic::glossary_path(&dir),
                &row,
                site_ms,
                None,
            )
        })
        .await
        .map_err(|error| format!("learned glossary append task didn't finish: {error}"))?
        .map_err(|error| format!("learned glossary append failed: {error}"))?;
    }
    let fresh = Definition {
        term: term.to_owned(),
        definition,
        origin: Origin::Learned,
        sourced: true,
        case_sensitive: false,
        source: Some(source),
        dependencies: Vec::new(),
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
            dependencies: Vec::new(),
        }
    }

    fn map(definitions: Vec<Definition>) -> BTreeMap<TermKey, Definition> {
        definitions
            .into_iter()
            .map(|d| (normalize(&d.term), d))
            .collect()
    }

    /// A graph whose register is exactly its definitions, as a
    /// standing snapshot's is.
    fn graph(definitions: BTreeMap<TermKey, Definition>) -> DependencyGraph {
        let names = names_of(&definitions);
        DependencyGraph::new(definitions, names)
    }

    /// A search that errors still spent a search and its time. The
    /// counters used to land only after a page answered, so an errored
    /// first page filed zero of both and an error on the second lost the
    /// first page's time too, just as Daily started publishing them as
    /// what calibration spent. The sleeps only set a floor the elapsed
    /// time can't fall under, so a hot machine can't flake this.
    #[tokio::test]
    async fn a_failed_reply_search_page_counts_its_search_and_its_time() {
        let mut spend = Spend::default();
        let answer = search_reply_pages(Budget::reply(), 1_000, &mut spend, |_| async {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            Err("searching for the agent reply failed: cache gone".to_owned())
        })
        .await;
        assert!(answer.is_err(), "{answer:?}");
        assert_eq!(spend.retrieval_searches, 1);
        assert!(spend.retrieval_ms >= 1, "{spend:?}");

        // The second page errors after the first one answered without
        // reaching the question. Both pages count, and the elapsed time
        // covers the whole loop rather than the pages that succeeded.
        let mut spend = Spend::default();
        let mut calls = 0;
        let answer = search_reply_pages(Budget::reply(), 1_000, &mut spend, |below_ms| {
            calls += 1;
            let call = calls;
            async move {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                if call == 1 {
                    assert_eq!(below_ms, None);
                    Ok(ReplyPage {
                        hits: Vec::new(),
                        resume_below_ms: Some(2_000),
                    })
                } else {
                    assert_eq!(
                        below_ms,
                        Some(2_000),
                        "paging resumes where page one left it"
                    );
                    Err("searching for the agent reply failed: cache gone".to_owned())
                }
            }
        })
        .await;
        assert!(answer.is_err(), "{answer:?}");
        assert_eq!(spend.retrieval_searches, 2);
        assert!(
            spend.retrieval_ms >= 2,
            "both pages' time stands: {spend:?}"
        );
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

    /// The cold review's probe cases, kept as fixtures because five
    /// passes and seven refusals weren't enough surface for a check
    /// that gates three writers. A careful model won't propose most of
    /// these, and the code check exists for the model that doesn't.
    #[test]
    fn a_clause_that_negates_asks_or_reports_status_defines_nothing() {
        for (term, definition, source) in [
            // Negation governing the gloss, in every shape that carried
            // it. `not` is a stopword in the word support, so these all
            // supported "the runner cache" perfectly before.
            ("frob", "the runner cache", "Frob is not the runner cache."),
            (
                "frob",
                "the runner cache",
                "Frob is never the runner cache; keep them apart.",
            ),
            (
                "frob",
                "the runner cache",
                "Frob: not the runner cache, despite the name",
            ),
            (
                "frob",
                "the runner cache",
                "Frob is not yet the runner cache.",
            ),
            (
                "frob",
                "the runner cache",
                "Frob is no longer the runner cache.",
            ),
            (
                "frob",
                "the runner cache",
                "Frob is still not the runner cache.",
            ),
            (
                "frob",
                "the runner cache",
                "The runner cache is not called frob.",
            ),
            // Questions, hedges, conditions and corrections.
            (
                "frob",
                "the runner cache",
                "Maybe frob is the runner cache? Nobody here knows.",
            ),
            (
                "frob",
                "the runner cache",
                "Frob is the runner cache, right?",
            ),
            ("frob", "the runner cache", "Frob: the runner cache?"),
            (
                "frob",
                "the runner cache",
                "I thought frob is the runner cache, but actually it schedules retries.",
            ),
            (
                "frob",
                "the runner cache",
                "If frob is the runner cache, the sweep would have cleared it.",
            ),
            (
                "frob",
                "the runner cache",
                "The ticket says frob is the runner cache, which is wrong.",
            ),
            (
                "frob",
                "the runner cache",
                "Frob is the runner cache. Actually it schedules retries.",
            ),
            (
                "frob",
                "the runner cache",
                "Frob is probably the runner cache.",
            ),
            (
                "frob",
                "the runner cache",
                "Frob might be the runner cache, nobody checked.",
            ),
            // Half of a compound isn't the term.
            (
                "frob",
                "the runner cache blocker",
                "Anti-frob is the runner cache blocker.",
            ),
            (
                "frob",
                "the runner cache case",
                "The non-frob is the runner cache case we already handle.",
            ),
            (
                "frob",
                "the runner cache job",
                "The runner_frob is the runner cache job.",
            ),
            (
                "frob",
                "the runner cache sweep",
                "The frob-cache is the runner cache sweep.",
            ),
            // Status sections under a heading or a colon, a future
            // rename, a relative clause about somebody else, and a
            // term somebody called done.
            (
                "frob",
                "twelve failures in the runner cache",
                "Frob\nTwelve failures in the runner cache since Tuesday.",
            ),
            (
                "frob",
                "twelve failures in the runner cache",
                "Frob\nTwelve failures in the runner cache since Tuesday, all in one lane.",
            ),
            (
                "frob",
                "platform team owns the runner cache migration",
                "Frob\nPlatform team owns the runner cache migration and reports Friday.",
            ),
            (
                "frob",
                "platform team owns the migration",
                "Frob: platform team owns the migration",
            ),
            (
                "frob",
                "the runner cache",
                "Frob: will be the runner cache after the rename",
            ),
            (
                "frob",
                "platform rebuilt last week",
                "We shipped frob, which platform rebuilt last week, to everyone.",
            ),
            (
                "frob",
                "reset the runner cache",
                "We reset the runner cache and called frob done.",
            ),
            ("frob", "red again today", "Frob is red again today."),
            ("frob", "down for maintenance", "Frob: down for maintenance"),
            // Word support: one invented word among three, repeats
            // diluting two inventions, and the short first line handing
            // its next line's words to the gloss.
            (
                "frob",
                "runner cache scheduler",
                "Frob is the runner cache.",
            ),
            (
                "frob",
                "runner runner runner cache cache cache scheduler orchestrator",
                "Frob is the runner cache.",
            ),
            (
                "frob",
                "a cache for packaging installer results",
                "Frob: a cache\nPackaging installer results ran later in another lane",
            ),
        ] {
            assert!(
                !explicit_definition(term, definition, source),
                "{term} shouldn't file from {source:?}"
            );
        }
    }

    /// The other half of the probe. The miss side matters most in reply
    /// extraction, where the coding agent already answered: a refused
    /// reply rides the pending question to its seven-day expiry without
    /// ever being learned, so the shapes that path produces come first.
    #[test]
    fn the_shapes_a_reply_answers_in_still_define() {
        for (term, definition, source) in [
            // A hyphenated modifier, which folding used to dissolve
            // into a preposition or a status word before any check saw
            // it, and a verb term's `to <verb>`.
            (
                "frob",
                "in-memory cache for runners",
                "- frob: in-memory cache for runners",
            ),
            (
                "frob",
                "to rebuild runner caches",
                "- frob: to rebuild runner caches",
            ),
            (
                "zephyr",
                "in-memory cache for runner results",
                "Zephyr: in-memory cache for runner results",
            ),
            (
                "zephyr",
                "in-memory cache for runner results",
                "Zephyr\nIn-memory cache for runner results.",
            ),
            (
                "frob",
                "to rebuild the runner cache",
                "Frob means to rebuild the runner cache.",
            ),
            (
                "frob",
                "to rebuild the runner cache",
                "Frob: to rebuild the runner cache",
            ),
            (
                "frob",
                "green build marker for the gate",
                "Frob: green build marker for the gate",
            ),
            (
                "frob",
                "done-task queue for runners",
                "Frob: done-task queue for runners",
            ),
            (
                "frob",
                "down-level cache for runners",
                "Frob: down-level cache for runners",
            ),
            // The rest of what a reply and a document write.
            ("frob", "retrying", "Frob means retrying."),
            ("tbh", "honestly", "TBH means honestly."),
            ("frob", "the AI cache", "Frob is the AI cache."),
            (
                "frob",
                "now the runner cache sweep",
                "Frob is now the runner cache sweep.",
            ),
            (
                "frob",
                "the runner cache sweep",
                "The runner cache sweep, aka frob, runs nightly.",
            ),
            (
                "frob",
                "the runner cache sweep",
                "The runner cache sweep is known as the frob.",
            ),
            (
                "frob",
                "the runner cache sweep",
                "We call the runner cache sweep the frob.",
            ),
            (
                "CI",
                "continuous integration checks",
                "Continuous integration checks (CI) run on every change.",
            ),
            (
                "frob",
                "the runner cache sweep",
                "Frob's the runner cache sweep.",
            ),
            (
                "frob",
                "the runner cache sweep",
                "Frob -- the runner cache sweep",
            ),
            (
                "frob",
                "the runner cache sweep",
                "Frob\u{2014}the runner cache sweep",
            ),
            (
                "frob",
                "the runner cache sweep",
                "Frob, or the runner cache sweep, runs nightly.",
            ),
            (
                "frob",
                "the runner cache sweep",
                "Frob? It's the runner cache sweep.",
            ),
            (
                "frob",
                "the runner cache sweep",
                "That would be frob, the thing that sweeps runner caches.",
            ),
            (
                "frob",
                "the runner cache sweep",
                "| frob | the runner cache sweep |",
            ),
            (
                "frob",
                "the runner cache sweep",
                "- frob: the runner cache sweep\n- zephyr: other thing",
            ),
            (
                "frob",
                "the runner cache sweep",
                "**Frob** \u{2014} the runner cache sweep.",
            ),
            (
                "frob",
                "the runner cache sweep",
                "1. Frob: the runner cache sweep",
            ),
            // Shapes the refusals have to leave alone: a term that
            // means not doing something, a contrast after the gloss, a
            // conditional in the clause before, an owner inside a
            // relative clause, a question the gloss doesn't sit in, and
            // the descriptive heading the thread fixture rides on.
            (
                "quiesce",
                "not accepting new cache work",
                "Quiesce means not accepting new cache work.",
            ),
            (
                "quiesce",
                "no new cache work accepted",
                "- quiesce: no new cache work accepted",
            ),
            (
                "frob",
                "the runner cache",
                "Frob is the runner cache, not the scheduler.",
            ),
            (
                "frob",
                "the runner cache sweep",
                "If a runner restarts, frob is the runner cache sweep.",
            ),
            (
                "frob",
                "the cache that the platform team owns",
                "Frob: the cache that the platform team owns",
            ),
            (
                "frob",
                "the runner cache sweep",
                "Questions? Frob is the runner cache sweep.",
            ),
            (
                "frob",
                "the runner cache sweep",
                "Frob is the runner cache sweep. Questions?",
            ),
            (
                "Memory safety",
                "guest-memory access safety that makes record and replay trustworthy",
                "Memory safety in guest-memory access, which makes record and replay trustworthy: Alpha fix",
            ),
            (
                "pair",
                "two workers sharing one slot",
                "Pair\nTwo workers sharing one slot.",
            ),
            (
                "frob",
                "the sweep that clears runner caches",
                "We shipped frob, which clears runner caches nightly, to everyone.",
            ),
        ] {
            assert!(
                explicit_definition(term, definition, source),
                "{term} should file from {source:?}"
            );
        }
    }

    /// What a structural check still can't tell apart, said plainly. If
    /// one of these starts failing, the check learned something and the
    /// fixture should move; until then nobody should read the refusals
    /// above as covering them.
    #[test]
    fn the_property_copula_and_its_neighbours_are_named_residuals() {
        for (term, definition, source) in [
            // The property copula: ownership, cost, a deletion and a
            // schedule all read as a copula over a supported phrase.
            (
                "frob",
                "owned by the platform team",
                "Frob is owned by the platform team this quarter.",
            ),
            (
                "frob",
                "expensive because each run rebuilds images",
                "Frob is expensive because each run rebuilds images.",
            ),
            (
                "frob",
                "deleted from the runner cache",
                "Frob was deleted from the runner cache yesterday.",
            ),
            (
                "frob",
                "scheduled after the runner cache sweep",
                "Frob is scheduled after the runner cache sweep.",
            ),
            // A status written as a noun phrase, an action item spelled
            // like a verb term's answer, and a parenthetical instance.
            (
                "frob",
                "the regression from Tuesday",
                "Frob is the regression from Tuesday, not a service.",
            ),
            (
                "frob",
                "rerun the sweep after the cache clears",
                "Frob: rerun the sweep after the cache clears",
            ),
            (
                "frob",
                "the 3am runner cache run",
                "Frob (the 3am runner cache run) failed again.",
            ),
            (
                "frob",
                "the runner cache migration",
                "We deployed frob, the runner cache migration incident, yesterday.",
            ),
            // Case, which this check never sees: whether `Row` answers
            // only to its exact spelling is a row's own flag, and no
            // caller passes one in here.
            (
                "Row",
                "a spreadsheet line",
                "row is a spreadsheet line here",
            ),
        ] {
            assert!(
                explicit_definition(term, definition, source),
                "residual, not a definition, and it still passes: {source:?}"
            );
        }
        // The misses that stay misses, each carrying its sources for
        // whoever asks the coding agent.
        for (term, definition, source) in [
            (
                "frob",
                "the sweep that clears runner caches nightly",
                "Frob is the sweep. It clears runner caches nightly.",
            ),
            (
                "frob",
                "the nightly cleanup of runner caches",
                "Frob is the sweep that clears build caches each night.",
            ),
            (
                "frob",
                "rebuilds runner caches",
                "Frob rebuilds runner caches every night; that's its whole job.",
            ),
        ] {
            assert!(
                !explicit_definition(term, definition, source),
                "a real definition this check still misses: {source:?}"
            );
        }
    }

    /// The review's arithmetic, as a fixture. Under a shared retrieval
    /// pool a first term taking 6,000 ms of a 4,000 ms cap left the
    /// second 2,000, a 9,000 ms opener left it zero, and five terms
    /// behind a 9,000 ms opener got 4,000/4,000/3,000/0. Retrieval caps
    /// belong to each seed now, so the spend another seed ran up isn't
    /// even an input, and no wall clock has to run to prove it.
    #[test]
    fn a_slow_first_term_cant_spend_the_later_terms_retrieval() {
        let one = Budget {
            model_calls: 1,
            scope_retry: true,
            retrieval_searches: crate::glossary_query::QUERY_BUDGET,
            retrieval_ms: 4_000,
        };
        for terms in [1, 2, 5, 12] {
            let batch = one.for_terms(terms);
            assert_eq!(batch.model_calls, terms, "only first attempts pool");
            assert!(
                batch.scope_retry,
                "the retry belongs to each seed, so it doesn't scale or vanish"
            );
            assert_eq!(
                batch.retrieval_caps(4_000),
                (crate::glossary_query::QUERY_BUDGET, 4_000),
                "every one of {terms} terms keeps a whole lookup's caps"
            );
        }
        // The caps still narrow to whichever bound is tighter, and they
        // don't widen past the state's budget or the query budget.
        assert_eq!(one.retrieval_caps(2_500).1, 2_500);
        assert_eq!(
            Budget {
                retrieval_searches: 2,
                retrieval_ms: 9_000,
                ..one
            }
            .retrieval_caps(4_000),
            (2, 4_000)
        );
        assert_eq!(
            Budget {
                retrieval_searches: usize::MAX,
                ..one
            }
            .retrieval_caps(4_000)
            .0,
            crate::glossary_query::QUERY_BUDGET
        );
        // Spend still reports the batch whole, overruns included.
        let mut spend = Spend::default();
        spend.retrieval_ms = spend.retrieval_ms.saturating_add(9_000);
        assert_eq!(spend.retrieval_ms, 9_000);
        assert_eq!(one.for_terms(5).retrieval_caps(4_000).1, 4_000);
        // Reply extraction reads one channel's own thread, so nothing
        // it meets can fail the scope gate and it buys no retry.
        assert!(!Budget::reply().scope_retry);
    }

    /// The one grounded verdict the shared closure changes. The old
    /// text scan looked for the uncollapsed spelling in the parent and
    /// grounded it on a term the model had just reported unknown.
    #[test]
    fn an_unknown_reported_with_two_spaces_still_flags_its_key() {
        let definitions = vec![
            defined("alpha lane", "the crew that runs the frob cache"),
            defined("frob cache", "a cache for runner results"),
        ];
        let shown = vec![ShownEntry {
            id: MessageId("1".into()),
            body: "the alpha lane warmed the frob cache".into(),
            settled: false,
            configured_owner: false,
            cut: false,
        }];
        let set = candidates(&shown, &definitions, Some(&["frob  cache".to_owned()]));
        assert!(
            set.unknowns.contains_key("frob cache"),
            "the key collapses the spacing: {:?}",
            set.unknowns
        );
        let closed = closure(&set.definitions, &set.unknowns, &["alpha lane".into()]);
        assert_eq!(
            closed.nodes["alpha lane"].status,
            Status::Dangling(Dangling::MissingDependency),
            "a term reported unknown can't ground its parent"
        );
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

    /// `#3462`: the bound is on the checking, direct terms first, and
    /// what it leaves reads unattempted rather than unknown or, worse,
    /// grounded. A proven dangling term still decides its parent.
    #[test]
    fn a_bounded_closure_checks_near_terms_first_and_labels_the_remainder() {
        let mut root = defined(
            "alpha lane",
            "the crew that runs the beta sweep and gamma job",
        );
        root.dependencies = vec!["wave three".to_owned()];
        let mut held = graph(map(vec![
            root,
            defined("beta sweep", "the nightly cleanup the delta job schedules"),
            defined("gamma job", "a scheduled cleanup of old files"),
            defined("delta job", "the scheduler for old files"),
        ]));
        // Whole, the answer-named term nobody defined keeps it dangling,
        // and every checked term carries the distance it was reached at.
        let whole = held.bounded_closure("alpha lane", 12);
        assert_eq!(whole.status, Status::Dangling(Dangling::MissingDependency));
        assert_eq!(whole.unattempted, 0);
        let shown: Vec<(&str, usize, Status)> = whole
            .dependencies
            .iter()
            .map(|held| (held.node.term.as_str(), held.depth, held.node.status))
            .collect();
        assert_eq!(
            shown,
            [
                ("beta sweep", 1, Status::Grounded),
                ("gamma job", 1, Status::Grounded),
                ("wave three", 1, Status::Dangling(Dangling::NoDefinition)),
                ("delta job", 2, Status::Grounded),
            ],
            "direct terms first, then what they lean on"
        );
        assert!(whole.dependencies.iter().all(|held| held.node.attempted));

        // Cut at two, the direct terms are what got checked, the deep
        // chain didn't spend the bound, and the missing term the walk
        // never reached says nothing either way.
        let cut = held.bounded_closure("alpha lane", 2);
        assert_eq!(
            cut.status,
            Status::Unattempted(Unattempted::ClosureBound),
            "an unchecked closure never reads grounded"
        );
        assert_eq!(
            cut.dependencies
                .iter()
                .map(|held| held.node.term.as_str())
                .collect::<Vec<_>>(),
            ["beta sweep", "gamma job"]
        );
        assert_eq!(
            cut.dependencies[0].node.status,
            Status::Unattempted(Unattempted::ClosureBound),
            "a checked term whose own dependency wasn't checked isn't grounded"
        );
        assert_eq!(cut.unattempted, 2, "wave three and delta job, once each");

        // A dangling term inside the bound decides the root even where
        // the remainder might have held anything.
        let mut moved = defined("beta sweep", "the nightly cleanup of old files");
        moved.sourced = false;
        let mut held = graph(map(vec![
            defined(
                "alpha lane",
                "the crew that runs the beta sweep and gamma job",
            ),
            moved,
            defined("gamma job", "a scheduled cleanup of old files"),
        ]));
        let cut = held.bounded_closure("alpha lane", 1);
        assert_eq!(cut.status, Status::Dangling(Dangling::MissingDependency));
        assert_eq!(cut.unattempted, 1);

        // A circle back to the root is a circle, and the root doesn't
        // list itself; a moved root has no edges at all.
        let mut held = graph(map(vec![
            defined("splice", "the assembly lane output"),
            defined("assembly lane", "the lane that makes the splice"),
        ]));
        let closed = held.bounded_closure("splice", 12);
        assert_eq!(closed.status, Status::Dangling(Dangling::Cycle));
        assert_eq!(closed.dependencies.len(), 1);
        assert_eq!(
            closed.dependencies[0].node.status,
            Status::Dangling(Dangling::Cycle)
        );
        let mut moved = defined("splice", "the assembly lane output");
        moved.sourced = false;
        let mut held = graph(map(vec![
            moved,
            defined("assembly lane", "a lane in the fleet"),
        ]));
        let closed = held.bounded_closure("splice", 12);
        assert_eq!(
            closed.status,
            Status::Dangling(Dangling::InaccessibleSource)
        );
        assert!(closed.dependencies.is_empty());
        assert_eq!(
            held.bounded_closure("nowhere", 12).status,
            Status::Dangling(Dangling::NoDefinition)
        );
    }

    /// `#3462`: a registered name with no definition in this snapshot
    /// is discovered in the words and found absent, at whatever depth
    /// the words put it. This is the dated check's shape — the register
    /// knows the all-time glossary, the definitions hold one instant —
    /// and it's what a dependency defined later used to vanish from.
    #[test]
    fn a_registered_name_with_no_definition_here_dangles_through_the_words() {
        let present = map(vec![
            defined("alpha lane", "the crew that runs the beta sweep"),
            defined("beta sweep", "the nightly cleanup the zephyr cache feeds"),
        ]);
        let mut names = names_of(&present);
        names.insert(
            "zephyr cache".to_owned(),
            RegisteredName {
                term: "zephyr cache".to_owned(),
                case_sensitive: false,
            },
        );
        let mut held = DependencyGraph::new(present, names);
        let closed = held.bounded_closure("alpha lane", 12);
        assert_eq!(
            closed.status,
            Status::Dangling(Dangling::MissingDependency),
            "a definition naming a term plainly read as grounded"
        );
        let shown: Vec<(&str, usize, Status)> = closed
            .dependencies
            .iter()
            .map(|one| (one.node.term.as_str(), one.depth, one.node.status))
            .collect();
        assert_eq!(
            shown,
            [
                (
                    "beta sweep",
                    1,
                    Status::Dangling(Dangling::MissingDependency)
                ),
                ("zephyr cache", 2, Status::Dangling(Dangling::NoDefinition)),
            ]
        );
        let absent = &closed.dependencies[1].node;
        assert!(
            absent.definition.is_none() && absent.attempted,
            "{absent:?}"
        );
        assert_eq!(closed.unattempted, 0);
    }

    /// The register carries a name's case rule, so an absent
    /// case-sensitive term isn't mentioned by the wrong case. Routing
    /// absent names through the supplied-names loop would have matched
    /// them case-insensitively and quietly broken this.
    #[test]
    fn an_absent_case_sensitive_name_keeps_its_case_rule() {
        let check = |definition: &str| {
            let present = map(vec![defined("alpha lane", definition)]);
            let mut names = names_of(&present);
            names.insert(
                "row".to_owned(),
                RegisteredName {
                    term: "Row".to_owned(),
                    case_sensitive: true,
                },
            );
            DependencyGraph::new(present, names).bounded_closure("alpha lane", 12)
        };
        let wrong = check("the crew that moves the row each night");
        assert_eq!(wrong.status, Status::Grounded, "{wrong:?}");
        assert!(wrong.dependencies.is_empty(), "{wrong:?}");
        // The control: the exact case is a mention, and it dangles.
        let exact = check("the crew that moves the Row each night");
        assert_eq!(exact.status, Status::Dangling(Dangling::MissingDependency));
        assert_eq!(exact.dependencies[0].node.term, "Row");
        assert_eq!(
            exact.dependencies[0].node.status,
            Status::Dangling(Dangling::NoDefinition)
        );
    }

    /// An absent name spends the bound in key order with everything
    /// else. Inside the bound it decides the root while a remainder
    /// stands, because checking more couldn't close it; past the bound
    /// the walk never looked, so it counts as unattempted rather than
    /// letting the checked part read grounded.
    #[test]
    fn an_absent_name_decides_inside_the_bound_and_waits_past_it() {
        let present = map(vec![
            defined(
                "alpha lane",
                "the crew that runs the beta cache, the delta job and the gamma job",
            ),
            defined("delta job", "the scheduler for old files"),
            defined("gamma job", "a scheduled cleanup of old files"),
        ]);
        let mut names = names_of(&present);
        names.insert(
            "beta cache".to_owned(),
            RegisteredName {
                term: "beta cache".to_owned(),
                case_sensitive: false,
            },
        );
        let mut held = DependencyGraph::new(present, names);
        // One place in the bound, and the absent name takes it: it's
        // first in key order, where a supplied name would have come
        // after every present definition.
        let cut = held.bounded_closure("alpha lane", 1);
        assert_eq!(cut.status, Status::Dangling(Dangling::MissingDependency));
        assert_eq!(cut.dependencies.len(), 1);
        assert_eq!(cut.dependencies[0].node.term, "beta cache");
        assert_eq!(
            cut.dependencies[0].node.status,
            Status::Dangling(Dangling::NoDefinition)
        );
        assert_eq!(cut.unattempted, 2, "the remainder still stands: {cut:?}");

        let present = map(vec![
            defined(
                "alpha lane",
                "the crew that runs the beta sweep, the gamma job and the zephyr cache",
            ),
            defined("beta sweep", "the nightly cleanup of old files"),
            defined("gamma job", "a scheduled cleanup of old files"),
        ]);
        let mut names = names_of(&present);
        names.insert(
            "zephyr cache".to_owned(),
            RegisteredName {
                term: "zephyr cache".to_owned(),
                case_sensitive: false,
            },
        );
        let cut = DependencyGraph::new(present, names).bounded_closure("alpha lane", 2);
        assert_eq!(
            cut.status,
            Status::Unattempted(Unattempted::ClosureBound),
            "an absent term the walk never reached read as grounded: {cut:?}"
        );
        assert_eq!(cut.unattempted, 1);
        assert!(
            cut.dependencies
                .iter()
                .all(|one| one.node.term != "zephyr cache" && one.node.status == Status::Grounded),
            "what was checked holds; the verdict is about the rest: {cut:?}"
        );
    }

    /// The adjacency stands once it's built, which is the structural
    /// half of the term list's cost: no wall clock, since a hot machine
    /// shouldn't decide this. A single check memoizes only the sourced
    /// nodes it expands, so the popover doesn't pay for the list.
    #[test]
    fn the_adjacency_is_built_once_and_a_single_check_reads_only_what_it_visits() {
        let fixture = || {
            let mut moved = defined("splice", "the assembly output");
            moved.sourced = false;
            let present = map(vec![
                defined("alpha lane", "the crew that runs the beta sweep"),
                defined("beta sweep", "the nightly cleanup the gamma job schedules"),
                defined("gamma job", "a scheduled cleanup of old files"),
                defined("delta lane", "the lane the zephyr cache feeds"),
                moved,
            ]);
            let mut names = names_of(&present);
            names.insert(
                "zephyr cache".to_owned(),
                RegisteredName {
                    term: "zephyr cache".to_owned(),
                    case_sensitive: false,
                },
            );
            DependencyGraph::new(present, names)
        };

        let mut held = fixture();
        held.build_adjacency();
        assert_eq!(
            held.adjacency.keys().collect::<Vec<_>>(),
            ["alpha lane", "beta sweep", "delta lane", "gamma job"],
            "every sourced definition once, and neither a moved source nor an absent name"
        );
        assert_eq!(held.adjacency["delta lane"], ["zephyr cache"]);
        let built = held.adjacency.clone();
        for key in held.definition_keys() {
            for bound in [0, 1, 12] {
                let _ = held.bounded_closure(&key, bound);
            }
        }
        assert_eq!(
            held.adjacency, built,
            "a closure rescanned the register for an edge the graph already held"
        );
        // An unchanged map alone wouldn't prove that, since a verdict
        // that rescanned the register without recording anything would
        // leave it unchanged too. So the words and the register move
        // under the built edges: only a walk reading the adjacency can
        // still find the chain, and the absent name at the end of it.
        held.names.clear();
        for definition in held.definitions.values_mut() {
            definition.definition = "plain words about old files".to_owned();
            definition.dependencies.clear();
        }
        let closed = held.bounded_closure("delta lane", 12);
        assert_eq!(closed.status, Status::Dangling(Dangling::MissingDependency));
        assert_eq!(
            closed
                .dependencies
                .iter()
                .map(|one| one.node.term.as_str())
                .collect::<Vec<_>>(),
            ["zephyr cache"],
            "the verdict rescanned words the adjacency already answered for"
        );
        assert_eq!(
            held.bounded_closure("alpha lane", 12).dependencies.len(),
            2,
            "the chain came from the edges rather than the words"
        );

        // Breadth first at a bound of one expands the root and the one
        // term it took, since that term's edges name the remainder.
        // The rest of the glossary is never read.
        let mut single = fixture();
        let cut = single.bounded_closure("alpha lane", 1);
        assert_eq!(cut.unattempted, 1);
        assert_eq!(
            single.adjacency.keys().collect::<Vec<_>>(),
            ["alpha lane", "beta sweep"]
        );
        // Asking again, wider, adds only the node the wider walk reaches.
        let _ = single.bounded_closure("alpha lane", 12);
        assert_eq!(
            single.adjacency.keys().collect::<Vec<_>>(),
            ["alpha lane", "beta sweep", "gamma job"]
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
                dependencies: Vec::new(),
                defined_on: None,
                verified_on: None,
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

    #[test]
    fn occurrences_fold_case_without_copying_the_text() {
        // The matching rule itself, now that the scan folds a
        // character at a time: word boundaries on both sides,
        // underscores and hyphens joining, exact case where asked, and
        // a lowercase that expands. The character before a rejected
        // match also stays in view, where stepping past it used to let
        // the second letter of a longer word count.
        assert_eq!(occurrences("Gate, gate and GATE.", "gate", false), 3);
        assert_eq!(
            occurrences("splice_host splice-host splice", "splice", false),
            1
        );
        assert_eq!(occurrences("xaa aa", "a", false), 0);
        assert_eq!(occurrences("the Row and a row", "Row", true), 1);
        assert_eq!(occurrences("the Row and a row", "row", false), 2);
        assert_eq!(
            occurrences("İstanbul istanbul", "i\u{307}stanbul", false),
            1
        );
        assert_eq!(
            occurrences("wave three, wave  three", "wave three", false),
            1
        );
        assert_eq!(occurrences("", "gate", false), 0);
        assert_eq!(occurrences("gate", "  ", false), 0);
        // The places beside the count (`#3464 daily-repair-pass`): a
        // case-sensitive term names only its own spelling, and a
        // longer term's span covers the shorter one inside it.
        let text = "a row, the Row, the merge gate";
        for (term, case_sensitive, span) in [
            ("Row", true, 11..14),
            ("merge gate", false, 20..30),
            ("gate", false, 26..30),
        ] {
            let spans = occurrence_spans(text, term, case_sensitive);
            assert_eq!(spans.len(), 1, "{term}: {spans:?}");
            assert_eq!(
                spans[0], span,
                "{term}: overlapping spellings each keep their span"
            );
        }
        assert_eq!(
            occurrence_spans("Gate, gate", "gate", false).len(),
            occurrences("Gate, gate", "gate", false)
        );
    }
}
