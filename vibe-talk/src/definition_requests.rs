//! Asking a channel's coding agent to define what Discuss couldn't
//! ground cheaply. `#3455 definition-requests-weekly-thread`.
//!
//! One thread per channel per week carries the whole exchange, and
//! it's created lazily: a week where nothing dangled posts nothing,
//! because a root announcing no work is still a post somebody has to
//! ignore. Each day's batch goes into that thread as validated
//! `vibe-talk-definition-request/v1` envelopes, split wherever the
//! provider's own byte or character cap says, and the bridge on the
//! other side (`#3454`) admits them under its system sender class.
//! The agent answers in prose a person can read, with a response
//! fence beside it for this server. Extraction reads that fence
//! deterministically and keeps model extraction as the fallback for
//! a prose-only reply, since an agent that ignored the fence still
//! may have given a perfectly good definition.
//!
//! The envelope shape isn't this module's to invent. `#3454` settled
//! it, and the fixtures in `rs/agentctl/tests/fixtures/` pin the
//! canonical JSON, the hash and the fence escaping from both sides,
//! so a change here that the bridge wouldn't admit goes red here
//! first. Ids travel in the bridge's provider-neutral forms for the
//! same reason: admission compares an envelope with the post that
//! carries it, and it can't do that across two id namespaces.
//!
//! Nothing here enables asking on a deployment that hasn't asked for
//! it. Daily settles whether the switch is on, its state file
//! included, and this module only works where it's told to.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::chat::PostLimit;
use crate::glossary_dynamic::{normalize, GlossarySource};
use crate::model::{ChannelInfo, Message};
use crate::state::AppState;

/// The request schema `#3454` settled.
pub const REQUEST_SCHEMA: &str = "vibe-talk-definition-request/v1";
/// The fence label a request post carries; a provider may strip it.
pub const REQUEST_FENCE: &str = "vibe-talk-definition-request";
/// The response schema the bridge's prompt names and extraction reads.
pub const RESPONSE_SCHEMA: &str = "vibe-talk-definition-response/v1";
/// The fence label an answer carries; a provider may strip it too, so
/// extraction recognises the schema inside an unlabelled fence.
pub const RESPONSE_FENCE: &str = "vibe-talk-definition-response";
/// The largest whole provider post the bridge parses.
pub const MAX_POST_BYTES: usize = 18 * 1_024;
/// The largest fenced envelope, in escaped wire bytes.
pub const MAX_ENVELOPE_BYTES: usize = 16 * 1_024;
/// The most terms one envelope carries.
pub const MAX_TERMS: usize = 10;
/// The most source messages one term points at.
pub const MAX_SOURCES: usize = 5;
/// The most dependencies one term reports as tried, or an answer names.
pub const MAX_DEPENDENCIES: usize = 16;
/// The largest source excerpt, in UTF-8 bytes.
pub const MAX_EXCERPT_BYTES: usize = 600;
/// Asks one term may get, ever. A recurring term may be asked once
/// more than its first ask, and then nothing nags: an agent that
/// couldn't define a term twice won't define it on the fifth try,
/// and a weekly unattended post about the same words is the failure
/// this bound exists to prevent.
pub const MAX_ATTEMPTS: u32 = 2;
/// How long a posted request stands before a run that still found no
/// answer retires it. The run reads the thread first and retires
/// afterwards, so a late answer counts whenever the next run happens,
/// months later included; the bound only decides when an unanswered
/// term stops holding a place in the daily term budget.
pub const PENDING_REQUEST_MS: i64 = 28 * 24 * 60 * 60 * 1_000;
/// How soon a term an agent already answered `unknown` or `ambiguous`
/// may be asked once more, and only where it recurs in a summary.
/// Without the gap, yesterday's unknown would be today's batch again.
pub const REASK_AFTER_MS: i64 = 7 * 24 * 60 * 60 * 1_000;

/// One definition-request envelope, exactly as `#3454` spelled it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DefinitionRequest {
    /// Always [`REQUEST_SCHEMA`].
    pub schema: String,
    /// The request's stable id, admitted at most once.
    pub id: String,
    /// The posting key, also admitted at most once. It doubles as the
    /// provider post's idempotency key, so a crash retry can't put a
    /// second copy of one envelope in the thread.
    pub idempotency_key: String,
    /// SHA-256 of the schema line and the canonical envelope without
    /// this field.
    pub sha256: String,
    /// The bridge channel the post stands in.
    pub channel_id: String,
    /// The bridge thread the post stands in.
    pub thread_id: String,
    /// The weekly thread's Monday, `YYYY-MM-DD`, in the operator's zone.
    pub week: String,
    /// The resolver that couldn't ground these terms cheaply.
    pub resolver_version: String,
    /// The extractor that found the candidates.
    pub extractor_version: String,
    /// The terms, one to [`MAX_TERMS`].
    pub terms: Vec<DefinitionTerm>,
}

/// One term cheap evidence couldn't ground.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DefinitionTerm {
    /// The term as written.
    pub term: String,
    /// Its normalized form.
    pub normalized: String,
    /// The id its answer carries back.
    pub correlation_id: String,
    /// Which ask this is, from one.
    pub attempt: u32,
    /// The date it was met, `YYYY-MM-DD` in the operator's zone.
    pub met_on: String,
    /// The period the run covered.
    pub period: DefinitionPeriod,
    /// Where the term means what it means.
    pub scope: DefinitionScope,
    /// Why it dangles, in the resolver's vocabulary.
    pub dangling_reason: DanglingReason,
    /// Dependencies already tried, with their outcomes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies_tried: Vec<DependencyTried>,
    /// Source messages that used it, at most [`MAX_SOURCES`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<DefinitionSource>,
}

/// The period one run covered, as RFC 3339 instants.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DefinitionPeriod {
    /// The period's start, inclusive.
    pub from: String,
    /// The period's end, exclusive.
    pub until: String,
}

/// A term's channel scope, and the thread it was met in where every
/// period mention stood in one thread.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DefinitionScope {
    /// Always the envelope's channel.
    pub channel_id: String,
    /// The thread it was met in, when that's one thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

/// Why a term dangles: the resolver's own names.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DanglingReason {
    /// No evidence held a definition.
    NoDefinition,
    /// Evidence used the term without defining it.
    UsageOnly,
    /// Definitions lean on each other in a circle.
    Cycle,
    /// A dependency doesn't close.
    MissingDependency,
    /// A learned row's source no longer links.
    InaccessibleSource,
    /// The lookup failed on infrastructure or the provider.
    LookupError,
}

impl From<crate::glossary_resolver::Dangling> for DanglingReason {
    fn from(why: crate::glossary_resolver::Dangling) -> Self {
        use crate::glossary_resolver::Dangling as D;
        match why {
            D::NoDefinition => Self::NoDefinition,
            D::UsageOnly => Self::UsageOnly,
            D::Cycle => Self::Cycle,
            D::MissingDependency => Self::MissingDependency,
            D::InaccessibleSource => Self::InaccessibleSource,
            D::LookupError => Self::LookupError,
        }
    }
}

/// One dependency the resolver already tried.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DependencyTried {
    /// The dependency as written.
    pub term: String,
    /// Its normalized form.
    pub normalized: String,
    /// What came of trying it.
    pub outcome: DependencyOutcome,
}

/// What came of one dependency.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyOutcome {
    /// A sourced definition closes over it.
    Grounded,
    /// No evidence held a definition.
    NoDefinition,
    /// Evidence used it without defining it.
    UsageOnly,
    /// Definitions lean on each other in a circle.
    Cycle,
    /// A further dependency doesn't close.
    MissingDependency,
    /// A learned row's source no longer links.
    InaccessibleSource,
    /// The lookup failed.
    LookupError,
    /// Its turn never came.
    Unattempted,
    /// Too long or too many words to look up.
    Ineligible,
}

impl DependencyOutcome {
    /// One closure node's outcome, in the wire's vocabulary.
    #[must_use]
    pub fn of(status: crate::glossary_resolver::Status) -> Self {
        use crate::glossary_resolver::{Dangling as D, Status};
        match status {
            Status::Grounded => Self::Grounded,
            Status::Dangling(D::NoDefinition) => Self::NoDefinition,
            Status::Dangling(D::UsageOnly) => Self::UsageOnly,
            Status::Dangling(D::Cycle) => Self::Cycle,
            Status::Dangling(D::MissingDependency) => Self::MissingDependency,
            Status::Dangling(D::InaccessibleSource) => Self::InaccessibleSource,
            Status::Dangling(D::LookupError) => Self::LookupError,
            Status::Unattempted(_) => Self::Unattempted,
            Status::Ineligible => Self::Ineligible,
        }
    }
}

/// One source message that used a term.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DefinitionSource {
    /// The channel the message stands in. Retrieval may cross
    /// channels even though the term's scope doesn't.
    pub channel_id: String,
    /// The bridge message id.
    pub message_id: String,
    /// The bridge thread id the message stands in, or its own thread
    /// where it roots one or would.
    pub thread_id: String,
    /// When it was posted, RFC 3339.
    pub at: String,
    /// A permalink, where the provider forms one that links.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permalink: Option<String>,
    /// What the message said around the term, capped and redacted.
    pub excerpt: String,
}

fn canonical_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
        Value::Number(value) => out.push_str(&value.to_string()),
        Value::String(value) => {
            out.push_str(&serde_json::to_string(value).expect("a string serializes"));
        }
        Value::Array(values) => {
            out.push('[');
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                canonical_json(value, out);
            }
            out.push(']');
        }
        Value::Object(values) => {
            let mut keys: Vec<&String> = values.keys().collect();
            keys.sort();
            out.push('{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).expect("a key serializes"));
                out.push(':');
                canonical_json(&values[key], out);
            }
            out.push('}');
        }
    }
}

fn digest_of(value: &Value) -> String {
    let mut canonical = String::new();
    canonical_json(value, &mut canonical);
    let hash = ring::digest::digest(
        &ring::digest::SHA256,
        format!("{REQUEST_SCHEMA}\n{canonical}").as_bytes(),
    );
    hash.as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Escape compact JSON so a provider can't rewrite it inside a fence.
///
/// Slack auto-links bare domains and expands mentions even in code
/// blocks, so the characters that start those rewrites travel as JSON
/// escapes inside strings. `#3454`'s fixtures pin this spelling, and
/// the copy here is deliberate: the two crates don't share a
/// dependency, so a pinned fixture is what keeps them honest.
#[must_use]
pub fn fence_json(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    let mut in_string = false;
    let mut escaped = false;
    for character in json.chars() {
        if in_string && !escaped {
            match character {
                '"' => in_string = false,
                '\\' => escaped = true,
                '.' | ':' | '@' | '<' | '>' | '&' | '|' | '`' => {
                    out.push_str(&format!("\\u{:04x}", character as u32));
                    continue;
                }
                _ => {}
            }
        } else if in_string {
            escaped = false;
        } else if character == '"' {
            in_string = true;
        }
        out.push(character);
    }
    out
}

impl DefinitionRequest {
    /// Fill in the hash the bridge recomputes.
    pub fn seal(&mut self) {
        let mut value = serde_json::to_value(&*self).expect("an envelope serializes");
        if let Value::Object(values) = &mut value {
            values.remove("sha256");
        }
        self.sha256 = digest_of(&value);
    }

    /// The provider post: a short human line, then the envelope whole
    /// in its labelled fence. The human line names a count and no term,
    /// because terms are chat text and the bridge rightly lets none of
    /// that line reach a pane.
    #[must_use]
    pub fn render_post(&self) -> String {
        let value = serde_json::to_value(self).expect("an envelope serializes");
        let mut canonical = String::new();
        canonical_json(&value, &mut canonical);
        let terms = self.terms.len();
        let noun = if terms == 1 { "term" } else { "terms" };
        format!(
            "vibe-talk couldn't ground {terms} {noun} from cheap evidence; \
             it's asking the coding agent for sourced definitions.\n\
             ```{REQUEST_FENCE}\n{}\n```",
            fence_json(&canonical)
        )
    }

    /// Whether this envelope may go as one post under `limit`, the
    /// bridge's own caps included. Both caps matter: a provider with
    /// room to spare still can't deliver a post admission would refuse.
    #[must_use]
    pub fn fits(&self, limit: &PostLimit) -> bool {
        let post = self.render_post();
        self.terms.len() <= MAX_TERMS
            && post.len() <= MAX_POST_BYTES
            && post
                .lines()
                .nth(2)
                .is_some_and(|fence| fence.len() <= MAX_ENVELOPE_BYTES)
            && limit.admits(&post)
    }
}

/// What an agent answered for one term.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerVerdict {
    /// A sourced definition, filed.
    Defined,
    /// Not jargon at all. Terminal: asking again would only teach the
    /// agent that its answer didn't count.
    NotATerm,
    /// The agent couldn't define it from what it can reach.
    Unknown,
    /// The words mean more than one thing here, and the agent wouldn't
    /// pick without more evidence than the request carried.
    Ambiguous,
}

impl AnswerVerdict {
    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Defined => "defined",
            Self::NotATerm => "not_a_term",
            Self::Unknown => "unknown",
            Self::Ambiguous => "ambiguous",
        }
    }
}

/// One envelope post of a day's batch, as Daily's state holds it.
///
/// The envelope stands whole rather than as terms plus a promise to
/// rebuild it. A retry therefore posts the exact bytes under the exact
/// key, whatever the glossary or the provider's cap did meanwhile,
/// and extraction can match an answer's correlation id to the post
/// that asked for it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PendingPost {
    /// The sealed envelope.
    pub envelope: DefinitionRequest,
    /// Whether the provider answered the post.
    #[serde(default)]
    pub posted: bool,
    /// The post's message id, where the provider named one.
    #[serde(default)]
    pub message_id: Option<String>,
    /// When it posted, in Unix milliseconds.
    #[serde(default)]
    pub posted_ms: Option<i64>,
}

/// One day's batch still waiting on its coding agent.
///
/// A request survives its week on purpose. The thread it stands in is
/// named here rather than derived from today's date, so a run in a
/// later week still reads the thread the answer belongs in, and a
/// late answer counts instead of arriving in a thread nobody opens
/// again.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PendingDefinitionRequest {
    /// The week whose thread carries it, `YYYY-MM-DD`.
    pub week: String,
    /// That thread in this channel's namespace, once it's known. The
    /// intent reaches disk before the root posts, so it starts absent.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// The weekly root's message id, where the provider named one.
    #[serde(default)]
    pub root_message_id: Option<String>,
    /// When the batch was filed, in Unix milliseconds.
    pub asked_ms: i64,
    /// Terms still unanswered, as the envelopes carry them.
    pub terms: Vec<DefinitionTerm>,
    /// The batch split into posts, once the thread is known. Empty
    /// until then, because an envelope names its thread.
    #[serde(default)]
    pub posts: Vec<PendingPost>,
}

impl PendingDefinitionRequest {
    /// The post that asked for `correlation_id`, where the split has
    /// happened.
    #[must_use]
    pub fn post_for(&self, correlation_id: &str) -> Option<&PendingPost> {
        self.posts.iter().find(|post| {
            post.envelope
                .terms
                .iter()
                .any(|term| term.correlation_id == correlation_id)
        })
    }

    /// Whether every post of the batch is in the thread.
    #[must_use]
    pub fn posted(&self) -> bool {
        !self.posts.is_empty() && self.posts.iter().all(|post| post.posted)
    }
}

/// How often one term has been asked, and what came of the last ask.
///
/// This replaces the old flat list of asked terms, which could say a
/// term had been asked and nothing else — not how often, not when, and
/// not whether the agent had already called it not a term. Those are
/// exactly the facts that decide whether a recurring term may be
/// asked once more.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TermAttempt {
    /// The term as it was last asked.
    pub term: String,
    /// Its normalized identity.
    pub normalized: String,
    /// Asks filed for it, the standing one included.
    pub attempts: u32,
    /// When the last ask was filed, in Unix milliseconds. A term the
    /// old prose question asked carries zero, because that record kept
    /// names and no times, and inventing one would be worse.
    #[serde(default)]
    pub last_asked_ms: i64,
    /// What the agent last answered, where it answered at all.
    #[serde(default)]
    pub verdict: Option<AnswerVerdict>,
}

/// The pieces every envelope of one batch shares.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BatchBase {
    /// Stable stem for request ids and posting keys.
    pub stem: String,
    /// The bridge channel.
    pub channel_id: String,
    /// The bridge thread.
    pub thread_id: String,
    /// The week, `YYYY-MM-DD`.
    pub week: String,
    /// The resolver version.
    pub resolver_version: String,
    /// The extractor version.
    pub extractor_version: String,
}

impl BatchBase {
    fn envelope(&self, index: usize, terms: Vec<DefinitionTerm>) -> DefinitionRequest {
        let mut envelope = DefinitionRequest {
            schema: REQUEST_SCHEMA.to_owned(),
            id: format!("{}-{}", self.stem, index + 1),
            // One key for the provider post and the bridge's replay
            // ledger, in the charset both admit.
            idempotency_key: format!("{}-{}", self.stem, index + 1),
            sha256: String::new(),
            channel_id: self.channel_id.clone(),
            thread_id: self.thread_id.clone(),
            week: self.week.clone(),
            resolver_version: self.resolver_version.clone(),
            extractor_version: self.extractor_version.clone(),
            terms,
        };
        envelope.seal();
        envelope
    }
}

/// Split one day's terms into envelopes that each fit `limit` whole.
///
/// A term never splits across posts, because half an envelope is a
/// post the bridge refuses and a thread a person can't read. Terms
/// keep their order and pack greedily, which makes the split a
/// function of the terms and the cap alone; the shared batch fixture
/// holds both sides to that. A term too large even alone loses
/// sources from the end, then excerpt room, before it gives up —
/// evidence is worth less than the ask itself — and what still can't
/// fit comes back unasked rather than posting something the provider
/// would cut in the middle of a fence.
#[must_use]
pub fn split_batch(
    base: &BatchBase,
    terms: &[DefinitionTerm],
    limit: &PostLimit,
) -> (Vec<DefinitionRequest>, Vec<DefinitionTerm>) {
    let mut posts: Vec<DefinitionRequest> = Vec::new();
    let mut unasked: Vec<DefinitionTerm> = Vec::new();
    let mut held: Vec<DefinitionTerm> = Vec::new();
    for term in terms {
        let Some(term) = shrink_to_fit(base, term.clone(), limit) else {
            unasked.push(term.clone());
            continue;
        };
        let mut trial = held.clone();
        trial.push(term.clone());
        if !held.is_empty() && !base.envelope(posts.len(), trial).fits(limit) {
            posts.push(base.envelope(posts.len(), std::mem::take(&mut held)));
        }
        held.push(term);
    }
    if !held.is_empty() {
        posts.push(base.envelope(posts.len(), held));
    }
    (posts, unasked)
}

fn shrink_to_fit(
    base: &BatchBase,
    mut term: DefinitionTerm,
    limit: &PostLimit,
) -> Option<DefinitionTerm> {
    // Judged at the widest index a batch can reach, so a term that fits
    // alone in the first post also fits alone in the tenth.
    let fits = |term: &DefinitionTerm| base.envelope(9, vec![term.clone()]).fits(limit);
    while !fits(&term) && term.sources.len() > 1 {
        term.sources.pop();
    }
    while !fits(&term) {
        let Some(source) = term.sources.first_mut() else {
            break;
        };
        if source.excerpt.len() <= 80 {
            term.sources.clear();
            break;
        }
        let room = source.excerpt.len() / 2;
        source.excerpt = clip_bytes(&source.excerpt, room);
    }
    while !fits(&term) && !term.dependencies_tried.is_empty() {
        term.dependencies_tried.pop();
    }
    fits(&term).then_some(term)
}

/// `text` cut to at most `max` bytes on a character boundary, trimmed.
#[must_use]
pub fn clip_bytes(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.trim().to_owned();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].trim().to_owned()
}

/// The Monday of the week `now_ms` falls in, in the operator's zone.
///
/// A week is a calendar fact where the operator lives rather than a
/// UTC one, so a Sunday-evening run in New York doesn't open next
/// week's thread early.
#[must_use]
pub fn week_of(state: &AppState, now_ms: i64) -> String {
    let Some(instant) = jiff::Timestamp::from_millisecond(now_ms).ok() else {
        return "1970-01-05".to_owned();
    };
    let date = state.config.timezone.at(instant).date();
    let back = i64::from(date.weekday().to_monday_zero_offset());
    let monday = date
        .checked_sub(jiff::Span::new().days(back))
        .unwrap_or(date);
    format!(
        "{:04}-{:02}-{:02}",
        monday.year(),
        monday.month(),
        monday.day()
    )
}

/// The calendar date `now_ms` falls on, in the operator's zone.
#[must_use]
pub fn date_of(state: &AppState, now_ms: i64) -> String {
    jiff::Timestamp::from_millisecond(now_ms).map_or_else(
        |_| "1970-01-01".to_owned(),
        |instant| {
            state
                .config
                .timezone
                .at(instant)
                .strftime("%Y-%m-%d")
                .to_string()
        },
    )
}

/// Whether `value` is a date that exists, `YYYY-MM-DD`.
#[must_use]
pub fn valid_date(value: &str) -> bool {
    value.len() == 10
        && value.as_bytes()[4] == b'-'
        && value.as_bytes()[7] == b'-'
        && value.parse::<jiff::civil::Date>().is_ok()
}

/// Which bridge namespace a channel's ids translate into.
///
/// Only two providers can carry the loop today, because only two have
/// a bridge subscription that delivers the system class. A Discord
/// protocol bridge (Google Chat, say) and a provider with threads off
/// have no classable weekly thread to ask in, and saying so in the
/// record beats posting an envelope no bridge will ever admit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BridgeKind {
    /// Slack, where a thread is its root's timestamp.
    Slack,
    /// Native Discord, where a thread is its own channel.
    Discord,
}

/// The bridge kind for `channel`, where the loop can run there at all.
///
/// A Slack channel narrowed to one thread can't: its conversation is
/// elsewhere, and a weekly thread inside somebody else's thread isn't
/// a thing Slack holds.
#[must_use]
pub fn bridge_kind(state: &AppState, channel: &ChannelInfo) -> Option<BridgeKind> {
    let key = channel
        .provider
        .clone()
        .or_else(|| state.providers.key_for(&channel.id))?;
    let provider = state.config.provider(&key)?;
    match &provider.kind {
        crate::config::ProviderKind::Slack(_) => {
            crate::slack::ids::ChannelRef::parse(channel.id.as_str())
                .filter(|held| held.thread_ts.is_none())
                .map(|_| BridgeKind::Slack)
        }
        crate::config::ProviderKind::Discord(discord) => {
            (discord.thread_api == crate::threads::ThreadApi::Native).then_some(BridgeKind::Discord)
        }
    }
}

/// The bridge thread id for one of this server's thread ids.
#[must_use]
pub fn bridge_thread(channel_id: &str, thread_id: &str) -> String {
    format!("{channel_id}/threads/{thread_id}")
}

/// The bridge message id for `message`, in its own channel's namespace.
///
/// Slack counts a message by its timestamp, which this server encodes
/// as a snowflake, so the encoding comes back off here. A native
/// Discord reply physically stands in its thread's channel, and the
/// bridge reports it there even though its parent channel owns the
/// thread.
#[must_use]
pub fn bridge_message(kind: BridgeKind, message: &Message) -> Option<String> {
    match kind {
        BridgeKind::Slack => Some(format!(
            "{}/messages/{}",
            message.channel_id.as_str(),
            crate::slack::ids::ts_from_message_id(&message.id)?
        )),
        BridgeKind::Discord => {
            let physical = message
                .thread
                .as_ref()
                .filter(|thread| !thread.is_root)
                .map_or_else(
                    || message.channel_id.as_str().to_owned(),
                    |thread| thread.id.clone(),
                );
            Some(format!("{physical}/messages/{}", message.id.as_str()))
        }
    }
}

/// The thread a message stands in, in its channel's namespace. A root
/// nobody has replied to would root its own thread, which is where an
/// answer about it would land either way.
#[must_use]
pub fn thread_of(kind: BridgeKind, message: &Message) -> Option<String> {
    if let Some(thread) = &message.thread {
        return Some(thread.id.clone());
    }
    match kind {
        BridgeKind::Slack => crate::slack::ids::ts_from_message_id(&message.id),
        BridgeKind::Discord => Some(message.id.as_str().to_owned()),
    }
}

/// Whether an id can travel in an envelope at all: the bridge's own
/// resource rule, so a channel or thread id admission would refuse
/// keeps the batch from posting instead of posting into a refusal.
#[must_use]
pub fn valid_resource(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && value.bytes().all(|byte| {
            byte.is_ascii_graphic() && !matches!(byte, b'[' | b']' | b'<' | b'>' | b'`' | b'|')
        })
}

/// One source message as an envelope carries it, where its ids
/// translate and its excerpt still names the term.
#[must_use]
pub fn source_of(state: &AppState, message: &Message, excerpt: &str) -> Option<DefinitionSource> {
    let channel = state.channel(message.channel_id.as_str())?;
    let kind = bridge_kind(state, &channel)?;
    let excerpt = clip_bytes(
        &crate::diagnostics::redacted(excerpt, state),
        MAX_EXCERPT_BYTES,
    );
    if excerpt.is_empty()
        || excerpt
            .chars()
            .any(|c| c != '\n' && c != '\t' && c.is_control())
    {
        return None;
    }
    let source = DefinitionSource {
        channel_id: message.channel_id.as_str().to_owned(),
        message_id: bridge_message(kind, message)?,
        thread_id: bridge_thread(message.channel_id.as_str(), &thread_of(kind, message)?),
        at: crate::clock::iso_from_ms(message.created_ms()?),
        permalink: state
            .chat
            .upstream_url(&message.channel_id, &message.id, message.thread.as_ref())
            .filter(|link| crate::glossary_dynamic::valid_link(link)),
        excerpt,
    };
    (valid_resource(&source.channel_id)
        && valid_resource(&source.message_id)
        && valid_resource(&source.thread_id))
    .then_some(source)
}

/// A fixed-width stem for one batch's ids and keys, or one week's root.
/// Channel ids have no length or charset bound upstream, so the raw id
/// travels as a fingerprint, as the old question's key already did.
#[must_use]
pub fn stem(kind: &str, channel_id: &str, tail: &str) -> String {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let fingerprint = channel_id.bytes().fold(OFFSET, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(PRIME)
    });
    format!("{kind}-{fingerprint:016x}-{tail}")
}

/// Why a batch couldn't reach its thread, in the record's terms.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PostRefusal {
    /// No classable weekly thread: the provider can't carry the loop,
    /// the store can't record a root, or a root answered with no
    /// thread to record.
    ThreadNotClassable(String),
    /// The provider or the disk refused, and the intent stands.
    Failed(String),
}

/// Ensure this week's thread stands, creating it lazily, and record it
/// as this server's own before anything posts inside it.
///
/// The record comes before the envelopes for the same reason the
/// intent comes before the root: a request in a thread nothing has
/// classed is infrastructure every surface would show as ordinary
/// work, and the exchange is only safe to have in the channel because
/// the class hides it. A root that posted while its record failed
/// therefore waits, with its thread named in the intent, until a
/// later run records it; nothing asks inside it meanwhile.
///
/// # Errors
///
/// [`PostRefusal`] naming why no envelope may post yet.
pub async fn ensure_thread(
    state: &AppState,
    channel: &ChannelInfo,
    request: &mut PendingDefinitionRequest,
) -> Result<String, PostRefusal> {
    let Some(kind) = bridge_kind(state, channel) else {
        return Err(PostRefusal::ThreadNotClassable(
            "this channel's provider has no bridge thread a definition request can stand in"
                .to_owned(),
        ));
    };
    let _ = kind;
    if request.thread_id.is_none() {
        match state
            .store
            .definition_thread(&channel.id, &request.week)
            .await
        {
            Ok(Some(row)) => {
                request.thread_id = Some(row.thread_id);
                request.root_message_id = row.root_message_id.map(|id| id.as_str().to_owned());
            }
            Ok(None) => {}
            Err(why) => {
                return Err(PostRefusal::ThreadNotClassable(format!(
                    "the store couldn't say whether this week's definition thread stands: {why}"
                )));
            }
        }
    }
    if request.thread_id.is_none() {
        let title = crate::system_threads::glossary_definition_title(&request.week);
        let key = stem("daily-glossary-root", channel.id.as_str(), &request.week);
        let container = state.chat.thread_container(&channel.id);
        let posted = crate::ops::reply_scoped(
            state,
            channel.id.as_str(),
            &title,
            None,
            None,
            !container,
            false,
            container.then_some(title.as_str()),
            Some(&key),
            crate::ops::PostOrigin::System,
        )
        .await;
        let root = match posted {
            Ok((_, root, _)) => root,
            Err(crate::ops::OpError::PartiallyPosted {
                first: Some(first), ..
            }) => *first,
            Err(why) => return Err(PostRefusal::Failed(why.to_string())),
        };
        request.thread_id = thread_of(kind, &root);
        request.root_message_id = Some(root.id.as_str().to_owned());
        if request.thread_id.is_none() {
            return Err(PostRefusal::ThreadNotClassable(
                "the weekly root answered with no thread this server can name".to_owned(),
            ));
        }
    }
    let thread_id = request.thread_id.clone().expect("just ensured");
    state
        .store
        .record_system_thread(
            &channel.id,
            &crate::store::SystemThreadRecord {
                thread_id: thread_id.clone(),
                system: crate::system_threads::SystemThread {
                    kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                    source: crate::system_threads::SOURCE_OWN_RECORD.to_owned(),
                },
                week: Some(request.week.clone()),
                root_message_id: request.root_message_id.clone().map(crate::model::MessageId),
            },
        )
        .await
        .map_err(|why| {
            PostRefusal::ThreadNotClassable(format!(
                "the weekly definition thread couldn't be recorded as this server's own: {why}"
            ))
        })?;
    Ok(thread_id)
}

/// Post every envelope of a batch that hasn't posted yet, in order.
///
/// A failure stops the batch rather than skipping ahead, because the
/// posts are one day's ask and a later run retries the rest under
/// their own keys. The caller persists between the split and this
/// call, so what retries is the exact envelope.
///
/// # Errors
///
/// [`PostRefusal::Failed`] with the provider's reason, where a post
/// didn't land. Posts before it stand.
pub async fn post_batch(
    state: &AppState,
    channel: &ChannelInfo,
    request: &mut PendingDefinitionRequest,
    now_ms: i64,
) -> Result<usize, PostRefusal> {
    let thread_id = request.thread_id.clone().ok_or_else(|| {
        PostRefusal::ThreadNotClassable("the batch names no weekly thread".to_owned())
    })?;
    let mut posted = 0;
    for post in &mut request.posts {
        if post.posted {
            continue;
        }
        let text = post.envelope.render_post();
        let answer = crate::ops::reply_scoped(
            state,
            channel.id.as_str(),
            &text,
            None,
            Some(&thread_id),
            false,
            false,
            None,
            Some(&post.envelope.idempotency_key),
            crate::ops::PostOrigin::System,
        )
        .await;
        let message = match answer {
            Ok((_, message, parts)) => {
                if parts.len() != 1 {
                    // The split judged this post against the provider's
                    // cap, so a cut means the cap moved under a standing
                    // intent. The bridge refuses half an envelope, and
                    // the record should say the batch needs a person
                    // rather than calling it posted.
                    return Err(PostRefusal::Failed(
                        "the provider cut a definition request that was split to fit its cap"
                            .to_owned(),
                    ));
                }
                message
            }
            Err(why) => return Err(PostRefusal::Failed(why.to_string())),
        };
        post.posted = true;
        post.message_id = Some(message.id.as_str().to_owned());
        post.posted_ms = Some(message.created_ms().unwrap_or(now_ms));
        posted += 1;
    }
    Ok(posted)
}

/// One answer as its fence spelled it, before this server judges it.
#[derive(Clone, Debug, Deserialize)]
struct ResponseFence {
    schema: String,
    correlation_id: String,
    verdict: AnswerVerdict,
    #[serde(default)]
    term: Option<String>,
    #[serde(default)]
    definition: Option<String>,
    #[serde(default)]
    definition_site: Option<Value>,
    #[serde(default)]
    dependencies: Vec<String>,
    #[serde(default)]
    scope: Option<Value>,
    #[serde(default)]
    date: Option<String>,
}

/// An answer this server accepted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AcceptedAnswer {
    /// What the agent said.
    pub verdict: AnswerVerdict,
    /// The definition, where one was filed.
    pub definition: Option<String>,
}

/// Every response fence in one message, in the order they stand.
///
/// A provider may strip the label, and Slack may keep the fence on the
/// same line as its JSON, so the schema inside is what identifies a
/// fence rather than the label beside it. A fence that doesn't parse
/// as a response is left for the prose fallback instead of failing
/// the term: the words around it may still define the term.
fn response_fences(content: &str) -> Vec<ResponseFence> {
    content
        .split("```")
        .skip(1)
        .step_by(2)
        .filter_map(|body| {
            let body = body.trim();
            let body = body
                .strip_prefix(RESPONSE_FENCE)
                .or_else(|| body.strip_prefix("json"))
                .unwrap_or(body)
                .trim();
            let fence: ResponseFence = serde_json::from_str(body).ok()?;
            (fence.schema == RESPONSE_SCHEMA).then_some(fence)
        })
        .collect()
}

fn clean_term(value: &str) -> Option<String> {
    let term = value.split_whitespace().collect::<Vec<_>>().join(" ");
    (!term.is_empty()
        && term.chars().count() <= crate::glossary_dynamic::MAX_SELECTION_CHARS
        && term.split_whitespace().count() <= crate::glossary_dynamic::MAX_TERM_WORDS
        && !term.chars().any(char::is_control))
    .then_some(term)
}

fn clean_dependencies(values: &[String], own: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for value in values {
        let Some(term) = clean_term(value) else {
            continue;
        };
        let norm = normalize(&term);
        if norm == own || out.iter().any(|held| normalize(held) == norm) {
            continue;
        }
        out.push(term);
        if out.len() >= MAX_DEPENDENCIES {
            break;
        }
    }
    out
}

fn clean_label(value: Option<&str>, fallback: &str) -> String {
    let label = value
        .map(|held| held.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|held| !held.is_empty() && !held.chars().any(char::is_control))
        .unwrap_or_else(|| fallback.to_owned());
    label.chars().take(120).collect()
}

/// The definition site an answer cited, where a reader can still open
/// it. A link is judged by its shape and never fetched, a message has
/// to stand in the cache, and a document has to stand in the index —
/// the same three checks a stored row's source passes later, run
/// before filing so a row never begins life dangling.
async fn site_source(
    state: &AppState,
    channel: &ChannelInfo,
    site: &Value,
) -> Option<(GlossarySource, Option<i64>)> {
    let kind = site.get("kind")?.as_str()?;
    let label = site.get("label").and_then(Value::as_str);
    match kind {
        "link" => {
            let href = site.get("href")?.as_str()?.trim().to_owned();
            crate::glossary_dynamic::valid_link(&href).then(|| {
                (
                    GlossarySource::Link {
                        href,
                        label: clean_label(label, "definition site"),
                    },
                    None,
                )
            })
        }
        "document" => {
            let key = site.get("key")?.as_str()?.trim().to_owned();
            let heading = site
                .get("heading")
                .and_then(Value::as_str)
                .map(|held| held.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|held| !held.is_empty());
            state.documents.index.get(&key)?;
            Some((
                GlossarySource::Document {
                    href: key.clone(),
                    key,
                    heading,
                    label: clean_label(label, "document"),
                },
                None,
            ))
        }
        "message" => {
            let named = site
                .get("channel_id")
                .and_then(Value::as_str)
                .unwrap_or(channel.id.as_str());
            let held_channel = state.channel(named).unwrap_or_else(|| channel.clone());
            let bridge = bridge_kind(state, &held_channel)?;
            let raw = site.get("message_id")?.as_str()?;
            let raw = raw.rsplit("/messages/").next().unwrap_or(raw);
            let id = match bridge {
                BridgeKind::Slack => crate::slack::ids::message_id_from_ts(raw)
                    .unwrap_or_else(|| crate::model::MessageId(raw.to_owned())),
                BridgeKind::Discord => crate::model::MessageId(raw.to_owned()),
            };
            let message = state
                .message_cache
                .held_message(&held_channel.id, &id)
                .await?;
            let provider = state.link_provider_key(&held_channel);
            Some((
                GlossarySource::Message {
                    channel: held_channel.id.as_str().to_owned(),
                    message: message.id.as_str().to_owned(),
                    href: crate::catchup::message_link(
                        &provider,
                        held_channel.id.as_str(),
                        "all",
                        None,
                        &message.id,
                        message.thread.as_ref().map(|t| t.id.as_str()),
                    ),
                    label: clean_label(label, "message"),
                },
                message.created_ms(),
            ))
        }
        _ => None,
    }
}

/// Links standing in prose, in order. The prose fallback may only cite
/// one of these, so a model can't supply a source the agent never gave.
fn prose_links(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (at, _) in content.match_indices("https://") {
        let rest = &content[at..];
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`' | '|' | ']'))
            .unwrap_or(rest.len());
        let link = rest[..end]
            .trim_end_matches(['.', ',', ';', ':', ')', '!', '?'])
            .to_owned();
        if crate::glossary_dynamic::valid_link(&link) && !out.contains(&link) {
            out.push(link);
        }
    }
    out
}

/// The accounts that may answer in this channel, where the operator
/// named any. Empty keeps the old rule — anyone but the owner — since
/// a deployment that never named its agents still has a loop.
fn answering_agents(state: &AppState, channel: &ChannelInfo) -> Vec<String> {
    channel
        .provider
        .clone()
        .or_else(|| state.providers.key_for(&channel.id))
        .and_then(|key| state.config.provider(&key))
        .map(|provider| provider.coding_agent_user_ids.clone())
        .unwrap_or_default()
}

/// Read one term's answer out of the thread it was asked in, and file
/// what it defines.
///
/// The fence goes first and no model runs where it answers, which is
/// the point of asking for one: a correlation id, a verdict and a
/// site this server can check beat a model reading prose back. The
/// latest valid fence for the term wins, because an agent that
/// corrected itself before the next daily run meant the correction.
/// Prose is the fallback, bounded to replies that name the correlation
/// or the term, and it files nothing the reply's own words don't
/// explicitly define beside a link the reply itself carries.
///
/// Reviewed entries win before any of this, and again at filing. A
/// learned row whose closure already grounds settles the term in the
/// caller; one that still dangles may be replaced here, since that
/// dangling row is often why the term was asked.
///
/// # Errors
///
/// A sentence naming a model or glossary-append failure. No answer yet
/// is `Ok(None)`, which is a different fact from a failure.
#[allow(clippy::too_many_arguments)]
pub async fn extract_answer(
    state: &AppState,
    channel: &ChannelInfo,
    request: &PendingDefinitionRequest,
    term: &DefinitionTerm,
    budget: crate::glossary_resolver::Budget,
    spend: &mut crate::glossary_resolver::Spend,
) -> Result<Option<AcceptedAnswer>, String> {
    let Some(thread_id) = &request.thread_id else {
        return Ok(None);
    };
    let Some(post) = request
        .post_for(&term.correlation_id)
        .filter(|post| post.posted)
    else {
        return Ok(None);
    };
    let asked_ms = post.posted_ms.unwrap_or(request.asked_ms);
    let question_ids: BTreeSet<&str> = request
        .posts
        .iter()
        .filter_map(|post| post.message_id.as_deref())
        .chain(request.root_message_id.as_deref())
        .collect();
    let started = std::time::Instant::now();
    let messages = crate::ops::held_thread_messages(state, &channel.id, thread_id).await;
    spend.retrieval_ms = spend
        .retrieval_ms
        .saturating_add(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    let agents = answering_agents(state, channel);
    let owner = crate::owner::Owner::of(state);
    let mut candidates: Vec<Message> = messages
        .into_iter()
        .filter(|message| {
            !question_ids.contains(message.id.as_str())
                && message.created_ms().unwrap_or(0) > asked_ms
                && !owner.is_owner(message.author_id.as_str())
                && (agents.is_empty() || agents.iter().any(|id| id == message.author_id.as_str()))
                // Another day's envelope in the same weekly thread is
                // this server asking, never an answer.
                && !message.content.contains(REQUEST_SCHEMA)
        })
        .collect();
    candidates.sort_by_key(|message| message.created_ms().unwrap_or(0));
    if candidates.is_empty() {
        return Ok(None);
    }

    // The fence, latest valid one first.
    for message in candidates.iter().rev() {
        for fence in response_fences(&message.content).into_iter().rev() {
            if fence.correlation_id != term.correlation_id {
                continue;
            }
            if let Some(answer) = accept_fence(state, channel, term, &fence, message).await? {
                return Ok(Some(answer));
            }
        }
    }

    // Prose. A reply naming the correlation id is answering this term
    // whatever words it uses for it, so those go first; then replies
    // that name the term as its own words.
    let needle = crate::glossary_query::match_fold(&term.term);
    let mut prose: Vec<&Message> = candidates
        .iter()
        .filter(|message| {
            message.content.contains(&term.correlation_id)
                || crate::glossary_query::bounded_contains(
                    &crate::glossary_query::match_fold(&message.content),
                    &needle,
                )
        })
        .collect();
    prose.sort_by_key(|message| {
        (
            !message.content.contains(&term.correlation_id),
            message.created_ms().unwrap_or(0),
        )
    });
    prose.truncate(3.min(budget.model_calls.saturating_sub(spend.model_calls)));
    let (Some(summarizer), Some(model)) = (
        state.catchup_summarizer.clone(),
        state.catchup_model.clone(),
    ) else {
        return Ok(None);
    };
    for reply in prose {
        let shown: String = reply.content.chars().take(3000).collect();
        let prompt = format!(
            "A coding agent was asked what {:?} means in this channel, and this is one reply \
             from that thread. Report only what the reply itself says. Answer ONLY one JSON \
             object: {{\"verdict\":\"defined\" or \"not_a_term\" or \"unknown\" or \
             \"ambiguous\" or \"none\",\"definition\":\"one sentence in the reply's own \
             words, or null\",\"source_url\":\"the https link the reply cites for the \
             definition, copied exactly, or null\",\"dependencies\":[\"terms the definition \
             leans on\"]}}. Use \"defined\" ONLY where the reply explicitly defines what the \
             term is; a reply that only uses it, reports its status, or mentions it in \
             passing is \"none\". Use \"not_a_term\", \"unknown\" or \"ambiguous\" only where \
             the reply says that about this term. Never invent a definition or a link. \
             Reply: {}",
            term.term, shown
        );
        spend.model_calls += 1;
        let raw = summarizer
            .complete_prompt("You extract glossary definitions.", &prompt)
            .await
            .map_err(|error| error.to_string())?;
        let Some(parsed) = raw
            .find('{')
            .zip(raw.rfind('}'))
            .and_then(|(a, b)| serde_json::from_str::<Value>(&raw[a..=b]).ok())
        else {
            continue;
        };
        let verdict = match parsed.get("verdict").and_then(Value::as_str) {
            Some("defined") => AnswerVerdict::Defined,
            Some("not_a_term") => AnswerVerdict::NotATerm,
            Some("unknown") => AnswerVerdict::Unknown,
            Some("ambiguous") => AnswerVerdict::Ambiguous,
            _ => continue,
        };
        if verdict != AnswerVerdict::Defined {
            return Ok(Some(AcceptedAnswer {
                verdict,
                definition: None,
            }));
        }
        let Some(definition) = parsed
            .get("definition")
            .and_then(Value::as_str)
            .map(|held| held.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|held| {
                !held.is_empty()
                    && held.chars().count() <= crate::glossary_dynamic::MAX_DEFINITION_CHARS
            })
            // Code checks the reply the model was shown, as the manual
            // Ask already does.
            .filter(|held| crate::glossary_resolver::explicit_definition(&term.term, held, &shown))
        else {
            continue;
        };
        // Either way a definition needs a source that links, and in
        // prose that source has to stand in the reply itself.
        let links = prose_links(&shown);
        let Some(href) = parsed
            .get("source_url")
            .and_then(Value::as_str)
            .filter(|held| links.iter().any(|link| link == held))
            .map(str::to_owned)
            .or_else(|| (links.len() == 1).then(|| links[0].clone()))
        else {
            continue;
        };
        let dependencies = parsed
            .get("dependencies")
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        return file_definition(
            state,
            channel,
            term,
            definition,
            GlossarySource::Link {
                href,
                label: "definition site".to_owned(),
            },
            clean_dependencies(&dependencies, &term.normalized),
            None,
            None,
            &model,
        )
        .await
        .map(Some);
    }
    Ok(None)
}

async fn accept_fence(
    state: &AppState,
    channel: &ChannelInfo,
    term: &DefinitionTerm,
    fence: &ResponseFence,
    message: &Message,
) -> Result<Option<AcceptedAnswer>, String> {
    // The correlation id is the identity. A term or scope that
    // disagrees with it means the fence isn't answering this ask, and
    // guessing which half to believe would file one term's definition
    // under another.
    if fence
        .term
        .as_deref()
        .is_some_and(|held| normalize(held) != term.normalized)
    {
        return Ok(None);
    }
    if let Some(scope) = fence
        .scope
        .as_ref()
        .and_then(|scope| scope.get("channel_id"))
        .and_then(Value::as_str)
    {
        if scope != term.scope.channel_id && scope != channel.id.as_str() {
            return Ok(None);
        }
    }
    let date = fence.date.clone().filter(|held| valid_date(held));
    if fence.date.is_some() && date.is_none() {
        return Ok(None);
    }
    if fence.verdict != AnswerVerdict::Defined {
        return Ok(Some(AcceptedAnswer {
            verdict: fence.verdict,
            definition: None,
        }));
    }
    let Some(definition) = fence
        .definition
        .as_deref()
        .map(|held| held.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|held| {
            !held.is_empty()
                && held.chars().count() <= crate::glossary_dynamic::MAX_DEFINITION_CHARS
        })
    else {
        return Ok(None);
    };
    let Some(site) = &fence.definition_site else {
        return Ok(None);
    };
    let Some((source, site_ms)) = site_source(state, channel, site).await else {
        // No source that links, no definition. The prose beside the
        // fence still gets its turn, since it may cite one.
        return Ok(None);
    };
    let _ = message;
    file_definition(
        state,
        channel,
        term,
        definition,
        source,
        clean_dependencies(&fence.dependencies, &term.normalized),
        date,
        site_ms,
        "coding-agent",
    )
    .await
    .map(Some)
}

#[allow(clippy::too_many_arguments)]
async fn file_definition(
    state: &AppState,
    channel: &ChannelInfo,
    term: &DefinitionTerm,
    definition: String,
    source: GlossarySource,
    dependencies: Vec<String>,
    defined_on: Option<String>,
    site_ms: Option<i64>,
    model: &str,
) -> Result<AcceptedAnswer, String> {
    let held = crate::glossary_resolver::snapshot(state, channel.id.as_str()).await;
    let row = crate::glossary_dynamic::DynamicEntry {
        v: 1,
        norm: term.normalized.clone(),
        term: term.term.clone(),
        definition: definition.clone(),
        source: Some(source),
        model: model.to_owned(),
        created: jiff::Timestamp::now().to_string(),
        deleted: false,
        case_sensitive: false,
        channel: Some(channel.id.as_str().to_owned()),
        dependencies,
        defined_on,
    };
    let dir = crate::glossary_dynamic::state_dir_of(state.config.storage.path.as_deref());
    // Reviewed wins, checked again where the definition would land: a
    // person may have reviewed the term while the answer was in flight,
    // and a machine gloss must never shadow that. The answer isn't
    // discarded for losing the race, though (`#3456`): a different
    // meaning stays a proposal with its site, for a person to decide.
    if let Some(entry) = held
        .reviewed
        .iter()
        .find(|entry| normalize(&entry.term) == term.normalized)
    {
        if let Some(dir) = &dir {
            if !crate::glossary_history::same_definition(&entry.definition, &definition) {
                let history = crate::glossary_history::load_history(dir);
                let proposal = crate::glossary_history::ProposalEvent::coding_agent(
                    &row,
                    site_ms,
                    history.standing_id(Some(channel.id.as_str()), &term.normalized),
                    true,
                );
                crate::glossary_history::append_event(
                    &crate::glossary_dynamic::glossary_path(dir),
                    &crate::glossary_history::HistoryEvent::Proposal(proposal),
                )
                .map_err(|error| format!("learned glossary append failed: {error}"))?;
            }
        }
        return Ok(AcceptedAnswer {
            verdict: AnswerVerdict::Defined,
            definition: None,
        });
    }
    if let Some(dir) = &dir {
        // The coding agent that owns a learned term accepts its own
        // redefinition by answering, and the event names the meaning
        // it supersedes rather than overwriting it.
        let history = crate::glossary_history::load_history(dir);
        let standing = history.standing_id(Some(channel.id.as_str()), &term.normalized);
        crate::glossary_history::append_definition(
            &crate::glossary_dynamic::glossary_path(dir),
            &row,
            site_ms,
            standing,
        )
        .map_err(|error| format!("learned glossary append failed: {error}"))?;
    }
    Ok(AcceptedAnswer {
        verdict: AnswerVerdict::Defined,
        definition: Some(definition),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_JSON: &str =
        include_str!("../../rs/agentctl/tests/fixtures/definition-request/valid.json");
    const VALID: &str =
        include_str!("../../rs/agentctl/tests/fixtures/definition-request/valid.txt");
    const HOSTILE_JSON: &str =
        include_str!("../../rs/agentctl/tests/fixtures/definition-request/hostile.json");
    const HOSTILE: &str =
        include_str!("../../rs/agentctl/tests/fixtures/definition-request/hostile.txt");
    const BATCH: &str =
        include_str!("../../rs/agentctl/tests/fixtures/definition-request/batch.json");
    const BATCH_1: &str =
        include_str!("../../rs/agentctl/tests/fixtures/definition-request/batch-1.txt");
    const BATCH_2: &str =
        include_str!("../../rs/agentctl/tests/fixtures/definition-request/batch-2.txt");
    const RESPONSE: &str =
        include_str!("../../rs/agentctl/tests/fixtures/definition-request/response.txt");

    #[test]
    fn the_producer_renders_the_bridges_fixtures_byte_for_byte() {
        // The whole point of sharing them. Canonical JSON, the hash
        // and the fence escaping that keeps Slack from auto-linking a
        // bare domain or expanding a mention inside a code block all
        // stand in these bytes, the hostile excerpt included.
        for (json, post) in [(VALID_JSON, VALID), (HOSTILE_JSON, HOSTILE)] {
            let mut envelope: DefinitionRequest =
                serde_json::from_str(json).expect("the fixture envelope");
            let held = envelope.sha256.clone();
            envelope.sha256.clear();
            envelope.seal();
            assert_eq!(envelope.sha256, held, "the hash the bridge recomputes");
            assert_eq!(format!("{}\n", envelope.render_post()), post);
        }
        assert!(VALID.contains("\\u002e"), "a dot travels escaped: {VALID}");
        assert!(!VALID.contains("www.example.com"), "{VALID}");
        assert!(!VALID.contains("@owner"), "{VALID}");
    }

    #[test]
    fn a_batch_splits_at_the_providers_cap_into_the_shared_posts() {
        let batch: DefinitionRequest = serde_json::from_str(BATCH).expect("the batch");
        let base = BatchBase {
            stem: "def-batch".to_owned(),
            channel_id: batch.channel_id.clone(),
            thread_id: batch.thread_id.clone(),
            week: batch.week.clone(),
            resolver_version: batch.resolver_version.clone(),
            extractor_version: batch.extractor_version.clone(),
        };
        let limit = PostLimit::chars(2_400);
        assert!(!batch.fits(&limit), "the day doesn't fit one post");
        let (posts, too_large) = split_batch(&base, &batch.terms, &limit);
        assert!(too_large.is_empty(), "{too_large:?}");
        assert_eq!(
            posts
                .iter()
                .map(DefinitionRequest::render_post)
                .collect::<Vec<_>>(),
            [BATCH_1.to_owned(), BATCH_2.to_owned()]
        );
        for post in &posts {
            assert!(post.fits(&limit));
            assert_eq!(post.id, post.idempotency_key);
        }
        // Order survives, and a byte cap counts bytes: the accented
        // term's post is longer in bytes than in characters.
        let (posts, _) = split_batch(&base, &batch.terms, &PostLimit::bytes(1_400));
        assert_eq!(
            posts
                .iter()
                .flat_map(|post| post.terms.iter().map(|term| term.term.as_str()))
                .collect::<Vec<_>>(),
            ["gate lease", "moonbase", "réplay note", "quiesce window"]
        );
        assert!(posts.iter().all(|post| post.fits(&PostLimit::bytes(1_400))));
        // A cap nothing can fit asks nothing, rather than posting a
        // fence the provider would cut.
        let (posts, too_large) = split_batch(&base, &batch.terms, &PostLimit::bytes(500));
        assert!(posts.is_empty(), "{posts:?}");
        assert_eq!(too_large.len(), 4);
    }

    #[test]
    fn a_term_sheds_sources_before_it_gives_up_on_a_tight_cap() {
        let batch: DefinitionRequest = serde_json::from_str(BATCH).expect("the batch");
        let base = BatchBase {
            stem: "def-batch".to_owned(),
            channel_id: batch.channel_id.clone(),
            thread_id: batch.thread_id.clone(),
            week: batch.week.clone(),
            resolver_version: batch.resolver_version.clone(),
            extractor_version: batch.extractor_version.clone(),
        };
        let mut term = batch.terms[0].clone();
        term.sources = (0..5)
            .map(|index| {
                let mut source = term.sources[0].clone();
                source.message_id = format!("example/channel/messages/m-{index}");
                source
            })
            .collect();
        let limit = PostLimit::chars(1_200);
        let (posts, too_large) = split_batch(&base, std::slice::from_ref(&term), &limit);
        assert!(too_large.is_empty());
        assert_eq!(posts.len(), 1);
        assert!(posts[0].fits(&limit), "{}", posts[0].render_post().len());
        assert!(posts[0].terms[0].sources.len() < 5, "evidence shed first");
    }

    #[test]
    fn the_response_fixture_reads_with_or_without_its_label() {
        for content in [
            RESPONSE.to_owned(),
            RESPONSE.replacen(RESPONSE_FENCE, "", 1),
            // Slack can keep the fence on the JSON's own line.
            RESPONSE.replace(&format!("```{RESPONSE_FENCE}\n"), "```"),
        ] {
            let fences = response_fences(&content);
            assert_eq!(fences.len(), 1, "{content}");
            let fence = &fences[0];
            assert_eq!(fence.correlation_id, "corr-batch-2");
            assert_eq!(fence.verdict, AnswerVerdict::Defined);
            assert_eq!(fence.dependencies, ["gate"]);
            assert_eq!(fence.date.as_deref(), Some("2026-12-20"));
            assert_eq!(
                fence
                    .definition_site
                    .as_ref()
                    .and_then(|site| site.get("href"))
                    .and_then(Value::as_str),
                Some("https://example.test/moonbase#L12")
            );
        }
        // Prose links come out of the reply itself, punctuation and
        // markdown aside, and nothing but https counts.
        assert_eq!(
            prose_links("see [moonbase](https://example.test/m#L1), or javascript:alert(1) and http://x.test"),
            ["https://example.test/m#L1"]
        );
        assert!(valid_date("2026-12-21"));
        assert!(!valid_date("2026-02-30"));
        assert!(!valid_date("21-12-2026"));
    }

    #[test]
    fn dependencies_are_bounded_deduped_and_never_the_term_itself() {
        let held = clean_dependencies(
            &[
                "Gate".to_owned(),
                "gate".to_owned(),
                "moonbase".to_owned(),
                "  ".to_owned(),
                "one two three four five six seven eight nine".to_owned(),
            ],
            "moonbase",
        );
        assert_eq!(held, ["Gate"]);
    }
}
