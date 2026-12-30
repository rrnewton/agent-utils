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

use std::collections::{BTreeMap, BTreeSet};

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
/// months later included. Retirement also needs a read that proves
/// the thread and holds the envelope itself, so the bound decides
/// when a genuinely unanswered term stops standing.
pub const PENDING_REQUEST_MS: i64 = 28 * 24 * 60 * 60 * 1_000;
/// How long an envelope nobody could post stands before its terms
/// come back with their attempts refunded. A week of provider or
/// store outage is enough: the agent never saw the ask, so it
/// shouldn't spend one of a term's two, and the standing-term check
/// blocks re-asking the terms meanwhile.
pub const UNPOSTED_REQUEST_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
/// How soon after its answer a term an agent already answered
/// `unknown` or `ambiguous` may be asked once more, and only where it
/// recurs in a summary.
/// Without the gap, yesterday's unknown would be today's batch again.
pub const REASK_AFTER_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
/// The longest a posted term stands, whatever its thread or the
/// glossary store does meanwhile. The ordinary bound needs a proven
/// read, which is right for months: a pruned cache shouldn't throw
/// away an answer, and neither should a filing failure or prose the
/// model hasn't reached yet. Nothing may stand forever, though, since
/// a standing term blocks re-asking the whole time and gets re-read on
/// every run. Ninety days gives a slow agent, a down model and a
/// broken store a whole season of retries, and then the term retires
/// with its attempt spent — the agent really did see the ask, as far
/// as this server knows.
pub const ABSOLUTE_REQUEST_MS: i64 = 90 * 24 * 60 * 60 * 1_000;

/// One definition-request envelope, exactly as `#3454` spelled it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DefinitionRequest {
    /// Always [`REQUEST_SCHEMA`].
    pub schema: String,
    /// The request's stable id, admitted at most once.
    pub id: String,
    /// The posting key, also admitted at most once. It doubles as the
    /// provider post's idempotency key, though that alone doesn't stop
    /// a crash retry a day later — the post-key window is a day too —
    /// so a standing envelope is reconciled against its thread first.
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
    /// The channel the message stands in. Always the envelope's
    /// channel: retrieval may cross channels while evidence only
    /// reaches a model, but an excerpt reposted into a readable
    /// weekly thread may not.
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

/// Bullet glyphs [`fence_json`] escapes so a provider cannot rewrite
/// them. Slack turned every U+2022 in a relay fence into `-` (#2160);
/// the others are the same kind of list glyph.
const SLACK_REWRITTEN_GLYPHS: [char; 6] = [
    '\u{2022}', '\u{2023}', '\u{2043}', '\u{25aa}', '\u{25cf}', '\u{25e6}',
];

/// Escape compact JSON so a provider can't rewrite it inside a fence.
///
/// This is the relay's `fence_json`, with the backtick this wire also
/// needs, because the relay learned each rule live and neither side
/// here should have to learn one again. Slack auto-links bare domains
/// and expands mentions even in code blocks, so `.`, `:`, `@`, `<`,
/// `>`, `&`, `|`, and the backtick travel as JSON `\uXXXX` inside
/// strings, while structural characters stay put. Digits and `-` are
/// escaped only in a linkable core, and the code finds those by
/// scanning each whitespace-delimited token for runs made only of
/// digits, hyphens, and slashes. A run counts where its core, with
/// separators at its ends trimmed, carries at least seven digits and
/// no alphanumeric character touches the run itself. Punctuation
/// isn't a list anybody maintains that way, which is the point:
/// stripping a named set from a token's ends left "2026-12-21:",
/// "**2026-12-21**", and "#2026-12-21" bare, since the colon
/// escaping on its own does nothing for the date beside it, and the
/// next mark chat writes would have defeated a longer list just as
/// well. The scan also reaches two dates one token joins with a
/// semicolon and a date written with slashes, where the slashes stay
/// put and the digits go. Letters still keep the rest plain, because
/// a timestamp's `T`, an id like `m-1234567` or `weekly-2026-12-21`,
/// a Slack timestamp inside a namespaced message id, and a hash all
/// touch their digit runs, and escaping every id would grow a fence
/// for no linkable gain (#919). Bullet
/// glyphs go too, after Slack turned every U+2022 inside a relay fence
/// into `-` (#2160). The escaped form parses to the identical JSON, so
/// a request's hash still verifies and an answer needs no reader-side
/// repair. The bridge holds the same algorithm, and the shared fixtures
/// pin the two copies byte for byte.
#[must_use]
pub fn fence_json(json: &str) -> String {
    let chars: Vec<char> = json.chars().collect();
    // Whether each digit/`-` sits in a linkable core, computed in
    // one pass over each JSON string's raw characters. A backslash
    // escape or the closing quote ends a token.
    let mut linkable = vec![false; chars.len()];
    let mut in_string = false;
    let mut escaped = false;
    fn finish_token(
        token_start: &mut Option<usize>,
        end: usize,
        chars: &[char],
        linkable: &mut [bool],
    ) {
        let Some(start) = token_start.take() else {
            return;
        };
        // The bridge's copy scans exactly this way. A run holds the
        // separators beside its digits too, so the letter in front of
        // `weekly-2026-12-21` still touches the run and keeps an id
        // plain, while a dash a person wrote before a date trims off
        // the core instead of disqualifying it.
        let mut at = start;
        while at < end {
            if !chars[at].is_ascii_digit() && !matches!(chars[at], '-' | '/') {
                at += 1;
                continue;
            }
            let run = at;
            while at < end && (chars[at].is_ascii_digit() || matches!(chars[at], '-' | '/')) {
                at += 1;
            }
            let run_end = at;
            let before = (run > start).then(|| chars[run - 1]);
            let after = (run_end < end).then(|| chars[run_end]);
            if before.is_some_and(char::is_alphanumeric) || after.is_some_and(char::is_alphanumeric)
            {
                continue;
            }
            let mut core = run;
            while core < run_end && matches!(chars[core], '-' | '/') {
                core += 1;
            }
            let mut core_end = run_end;
            while core_end > core && matches!(chars[core_end - 1], '-' | '/') {
                core_end -= 1;
            }
            let digits = chars[core..core_end]
                .iter()
                .filter(|ch| ch.is_ascii_digit())
                .count();
            if digits >= 7 {
                for index in core..core_end {
                    if chars[index].is_ascii_digit() || chars[index] == '-' {
                        linkable[index] = true;
                    }
                }
            }
        }
    }
    let mut token_start: Option<usize> = None;
    for (index, &ch) in chars.iter().enumerate() {
        if in_string && !escaped && ch != '"' && ch != '\\' {
            if ch.is_whitespace() {
                finish_token(&mut token_start, index, &chars, &mut linkable);
                continue;
            }
            if token_start.is_none() {
                token_start = Some(index);
            }
            continue;
        }
        finish_token(&mut token_start, index, &chars, &mut linkable);
        if escaped {
            escaped = false;
        } else if in_string && ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            in_string = !in_string;
        }
    }
    finish_token(&mut token_start, chars.len(), &chars, &mut linkable);

    let mut out = String::with_capacity(json.len());
    let mut in_string = false;
    let mut escaped = false;
    for (index, &ch) in chars.iter().enumerate() {
        if in_string && !escaped {
            match ch {
                '"' => {
                    in_string = false;
                    out.push(ch);
                }
                '\\' => {
                    escaped = true;
                    out.push(ch);
                }
                '.' => out.push_str("\\u002e"),
                ':' => out.push_str("\\u003a"),
                '@' => out.push_str("\\u0040"),
                '<' => out.push_str("\\u003c"),
                '>' => out.push_str("\\u003e"),
                '&' => out.push_str("\\u0026"),
                '|' => out.push_str("\\u007c"),
                '`' => out.push_str("\\u0060"),
                '-' if linkable[index] => out.push_str("\\u002d"),
                '0'..='9' if linkable[index] => out.push_str(&format!("\\u003{ch}")),
                glyph if SLACK_REWRITTEN_GLYPHS.contains(&glyph) => {
                    out.push_str(&format!("\\u{:04x}", u32::from(glyph)));
                }
                _ => out.push(ch),
            }
            continue;
        }
        if escaped {
            escaped = false;
            out.push(ch);
            continue;
        }
        if ch == '"' {
            in_string = true;
        }
        out.push(ch);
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

    /// Whether the bridge's `validate()` would admit this envelope.
    ///
    /// The producer checks its own work before posting (`#3455` cold
    /// review), because a tab inside one term used to poison the whole
    /// envelope while the record still said "posted". Cleaning at
    /// every entry is the fix; this is the belt, and it also catches a
    /// standing intent an older build filed with another channel's
    /// excerpt or a thread id no resource rule accepts. The rules
    /// mirror the bridge's field for field, hash included — the two
    /// crates share no dependency, so the shared fixtures and this
    /// comment are what keep the copies honest.
    #[must_use]
    pub fn bridge_admits(&self) -> bool {
        if self.terms.len() > MAX_TERMS
            || self.terms.iter().any(|term| {
                term.sources.len() > MAX_SOURCES
                    || term.dependencies_tried.len() > MAX_DEPENDENCIES
                    || term
                        .sources
                        .iter()
                        .any(|source| source.excerpt.len() > MAX_EXCERPT_BYTES)
            })
        {
            return false;
        }
        let mut sealed = self.clone();
        sealed.sha256.clear();
        sealed.seal();
        if self.schema != REQUEST_SCHEMA
            || !valid_id(&self.id)
            || !valid_id(&self.idempotency_key)
            || !valid_resource(&self.channel_id)
            || !valid_resource(&self.thread_id)
            || !valid_date(&self.week)
            || !valid_version(&self.resolver_version)
            || !valid_version(&self.extractor_version)
            || self.terms.is_empty()
            || self.sha256.len() != 64
            || !self
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || self.sha256 != sealed.sha256
        {
            return false;
        }
        let mut correlations = BTreeSet::new();
        let mut normalized_terms = BTreeSet::new();
        for term in &self.terms {
            let (Some(from), Some(until)) = (
                crate::clock::instant_ms(&term.period.from),
                crate::clock::instant_ms(&term.period.until),
            ) else {
                return false;
            };
            if !term_fits_wire(&term.term)
                || term.normalized != normalize(&term.term)
                || !valid_id(&term.correlation_id)
                || !correlations.insert(term.correlation_id.as_str())
                || !normalized_terms.insert(term.normalized.as_str())
                || !(1..=8).contains(&term.attempt)
                || !valid_date(&term.met_on)
                || from >= until
                || until - from > 366 * 24 * 60 * 60 * 1_000
                || term.scope.channel_id != self.channel_id
                || term
                    .scope
                    .thread_id
                    .as_deref()
                    .is_some_and(|thread| !valid_resource(thread))
            {
                return false;
            }
            let mut dependencies = BTreeSet::new();
            for dependency in &term.dependencies_tried {
                if !term_fits_wire(&dependency.term)
                    || dependency.normalized != normalize(&dependency.term)
                    || !dependencies.insert(dependency.normalized.as_str())
                {
                    return false;
                }
            }
            let mut sources = BTreeSet::new();
            for source in &term.sources {
                // Excerpts don't cross channels, here or at admission.
                if source.channel_id != self.channel_id
                    || !valid_resource(&source.message_id)
                    || !valid_resource(&source.thread_id)
                    || !sources.insert(source.message_id.as_str())
                    || crate::clock::instant_ms(&source.at).is_none()
                    || source
                        .permalink
                        .as_deref()
                        .is_some_and(|link| !crate::glossary_dynamic::valid_link(link))
                    || source.excerpt.trim().is_empty()
                    || source
                        .excerpt
                        .chars()
                        .any(|c| c != '\n' && c != '\t' && c.is_control())
                {
                    return false;
                }
            }
        }
        true
    }
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

fn valid_version(value: &str) -> bool {
    !value.is_empty() && value.len() <= 64 && value.bytes().all(|byte| byte.is_ascii_graphic())
}

/// The bridge's term rule: trimmed, bounded, and control-free. Word
/// count isn't in it, so a nine-word reviewed dependency still
/// travels even though a fresh term couldn't be that long.
fn term_fits_wire(value: &str) -> bool {
    value.trim() == value
        && !value.is_empty()
        && value.chars().count() <= crate::glossary_dynamic::MAX_SELECTION_CHARS
        && !value.chars().any(char::is_control)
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
    /// Whether an attempt that may have put this envelope in front
    /// of the bridge already charged the envelope ledger, in the
    /// same save that filed the charge. Adoption charges only a
    /// copy this record never paid for — the landed post whose
    /// saves all failed — while a copy an uncertain failure already
    /// charged doesn't spend a second slot when the cache finds it.
    /// A fresh attempt always charges again, flag or no flag.
    #[serde(default)]
    pub budget_charged: bool,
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
    /// Prose candidates the model already examined, by correlation
    /// id. Each key carries the message id and its edit time, so an
    /// edited reply is eligible again while the same three passing
    /// mentions don't spend every run's model calls forever. Side
    /// state belongs here rather than on `DefinitionTerm`, which is
    /// the wire envelope struct.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub examined_prose: BTreeMap<String, Vec<String>>,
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
    /// When the agent's answer was posted, in Unix milliseconds.
    /// The re-ask gap measures from here, not from the ask: an
    /// `unknown` read on day 27 has genuinely just been answered,
    /// while one given on day two has had its week. Absent on records
    /// an older build filed, where the ask is the only time known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_answered_ms: Option<i64>,
}

/// Envelopes one channel has put in front of the bridge, by UTC day
/// (`YYYY-MM-DD`). Daily's state file carries it per channel, because
/// the bridge's admission cap is per UTC day while a daily run isn't
/// a day: attempts stand 24 hours apart by their frozen start, so a
/// slow pass that starts before midnight and posts after it can be
/// followed, on that same UTC day, by another attempt. A budget held
/// only in a run's memory gave that second attempt a full budget
/// against a cap the first one had already spent.
pub type EnvelopeLedger = BTreeMap<String, usize>;

/// A pass's clock for the envelope budget alone: the instant the
/// caller supplied, plus the time the pass has really spent since.
///
/// Envelope content keeps the frozen instant — periods, ids and weeks
/// shouldn't move with model latency — but the budget day has to be
/// the day a post really lands on, or the midnight case above stays
/// open. Reading the wall clock outright would break that in the
/// other direction, since a caller-supplied instant in a test or a
/// replay would charge whatever real day the machine is having. The
/// supplied instant plus real elapsed time keeps both honest.
#[derive(Clone, Copy, Debug)]
pub struct PassClock {
    started_ms: i64,
    begun: std::time::Instant,
}

impl PassClock {
    /// A clock for a pass that began now, at the caller's `now_ms`.
    #[must_use]
    pub fn starting_at(now_ms: i64) -> Self {
        Self {
            started_ms: now_ms,
            begun: std::time::Instant::now(),
        }
    }

    /// The caller's instant, moved by the pass's real elapsed time.
    #[must_use]
    pub fn now_ms(&self) -> i64 {
        self.after(self.begun.elapsed())
    }

    fn after(&self, elapsed: std::time::Duration) -> i64 {
        self.started_ms
            .saturating_add(i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
    }
}

/// The UTC calendar day `now_ms` falls on, `YYYY-MM-DD`: the bridge's
/// day, not the operator's, since its cap decides what this budget
/// models.
#[must_use]
pub fn utc_day(now_ms: i64) -> String {
    jiff::Timestamp::from_millisecond(now_ms).map_or_else(
        |_| "1970-01-01".to_owned(),
        |instant| {
            instant
                .to_zoned(jiff::tz::TimeZone::UTC)
                .strftime("%Y-%m-%d")
                .to_string()
        },
    )
}

/// Envelopes `ledger` still allows on the UTC day `now_ms` falls in,
/// under `cap`.
#[must_use]
pub fn envelopes_remaining(ledger: &EnvelopeLedger, cap: usize, now_ms: i64) -> usize {
    cap.saturating_sub(ledger.get(&utc_day(now_ms)).copied().unwrap_or(0))
}

/// Charge `count` envelopes to the UTC day `now_ms` falls in, and
/// forget days before yesterday. The ledger only has to answer for
/// today — yesterday stands beside it so a reader can see what a
/// midnight crossing did — and a map that grew a row a day forever
/// would be a log wearing a budget's clothes.
pub fn charge_envelopes(ledger: &mut EnvelopeLedger, now_ms: i64, count: usize) {
    if count == 0 {
        return;
    }
    *ledger.entry(utc_day(now_ms)).or_default() += count;
    let cutoff = utc_day(now_ms.saturating_sub(24 * 60 * 60 * 1_000));
    ledger.retain(|day, _| *day >= cutoff);
}

/// Whether a posted term has stood past [`ABSOLUTE_REQUEST_MS`].
#[must_use]
pub fn absolute_bound_passed(now_ms: i64, posted_ms: i64) -> bool {
    now_ms.saturating_sub(posted_ms) >= ABSOLUTE_REQUEST_MS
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
/// period usages before the hits a model saw, since any source is
/// worth less than the ask itself — and what still can't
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
    // A source whose excerpt doesn't name the term isn't evidence,
    // whatever an older build filed in a standing intent. New sources
    // are checked where they're made; this keeps the split honest too.
    term.sources
        .retain(|source| mentions_term(&source.excerpt, &term.term));
    // Judged at the widest index a batch can reach, so a term that fits
    // alone in the first post also fits alone in the tenth.
    let fits = |term: &DefinitionTerm| base.envelope(9, vec![term.clone()]).fits(limit);
    // Sources stand in the order they're worth keeping: the hits a
    // model actually saw first, the period's usages after them.
    // Popping from the end therefore drops period usages first.
    // The old order put the reserved evidence last, so a tight cap
    // shed every hit one by one and kept the first period usage —
    // front-clipping, moved one step later than the reservation that
    // was supposed to prevent it.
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
        // Around the term, never from the front: half of a long
        // message's opening can name nothing the source is for.
        source.excerpt = excerpt_around(&source.excerpt, &term.term, room);
        if !mentions_term(&source.excerpt, &term.term) {
            term.sources.clear();
            break;
        }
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

/// What `content` said around `term`, in at most `max` bytes, with the
/// term itself surviving wherever in the message it stood.
///
/// A third of the room the term leaves goes to what came before it and
/// the rest to what followed, which is the shape a definition usually
/// has. Matching folds case, accents and hyphens the way the term
/// check does, so the plain lowercase search is only the fast path: a
/// term it can't find that way — accents dropped, a hyphen where the
/// term has a space — is found by walking windows past it and keeping
/// the last one that still names it, which puts the term at the
/// window's front before the context comes back. Content that doesn't
/// name the term in `max` bytes at all comes back front-clipped, and
/// the callers that care check [`mentions_term`] and drop it.
#[must_use]
pub fn excerpt_around(content: &str, term: &str, max: usize) -> String {
    if content.len() <= max {
        return content.trim().to_owned();
    }
    let before = max.saturating_sub(term.len()) / 3;
    let window = |start: usize| {
        let mut start = start.min(content.len());
        while start > 0 && !content.is_char_boundary(start) {
            start -= 1;
        }
        clip_bytes(&content[start..], max)
    };
    let lower = content.to_lowercase();
    if let Some(at) = lower
        .find(&term.to_lowercase())
        .filter(|at| content.is_char_boundary(*at))
    {
        let held = window(at.saturating_sub(before));
        if mentions_term(&held, term) {
            return held;
        }
    }
    // The last window that still names the term, for the first cluster
    // of windows that do. Starts are character boundaries, so a long
    // message costs a fold per character in the worst case; messages
    // are chat posts, and this runs once per source per daily run.
    let mut found: Option<usize> = None;
    for (start, _) in content.char_indices() {
        if mentions_term(&window(start), term) {
            found = Some(start);
        } else if found.is_some() {
            break;
        }
    }
    match found {
        Some(at) => {
            let held = window(at.saturating_sub(before));
            if mentions_term(&held, term) {
                held
            } else {
                window(at)
            }
        }
        None => clip_bytes(content, max),
    }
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
///
/// The excerpt clips around the term and then has to prove it names
/// the term on word boundaries, after redaction. A caller may hand in
/// a whole long message or a retrieval hit, and neither shape may
/// travel as an opening that doesn't contain the words it's evidence
/// for.
#[must_use]
pub fn source_of(
    state: &AppState,
    message: &Message,
    term: &str,
    excerpt: &str,
) -> Option<DefinitionSource> {
    let channel = state.channel(message.channel_id.as_str())?;
    let kind = bridge_kind(state, &channel)?;
    let excerpt = excerpt_around(
        &crate::diagnostics::redacted(excerpt, state),
        term,
        MAX_EXCERPT_BYTES,
    );
    if !mentions_term(&excerpt, term)
        || excerpt.is_empty()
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
/// later run records it; nothing asks inside it meanwhile. A root
/// whose record and state save both failed can still duplicate on a
/// later run, because `definition_thread` answers own records only
/// and a title search would adopt a thread somebody else posted.
/// That leaves an empty orphan, not a lost answer, and the caller
/// persists the thread id it learned before it returns.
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
    // The envelope names this thread, so it passes the bridge's
    // resource rule here, beside the scope thread that always did.
    if !valid_resource(&bridge_thread(channel.id.as_str(), &thread_id)) {
        return Err(PostRefusal::ThreadNotClassable(
            "the weekly thread's id can't travel in an envelope the bridge would admit".to_owned(),
        ));
    }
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

/// The bodies of every fenced block in `content`, in the order they
/// stand, labels still on. A provider may strip a label and Slack may
/// keep the fence on the same line as its JSON, so callers judge a
/// body by what parses inside it rather than by the label beside it.
fn fence_bodies(content: &str) -> Vec<&str> {
    content.split("```").skip(1).step_by(2).collect()
}

/// The account this server posts as in `channel`, from the channel's
/// own provider. The router's default would name another provider's
/// account for a channel routed elsewhere.
fn own_author(state: &AppState, channel: &ChannelInfo) -> crate::chat::SelfAuthor {
    state
        .providers
        .client_for(&channel.id)
        .map_or(crate::chat::SelfAuthor::Unavailable, |client| {
            client.self_author()
        })
}

/// Copies of one envelope standing in a thread read, earliest first.
///
/// A copy has to be the envelope whole, in its place, from this
/// server. The fence parses and the decoded JSON equals the standing
/// envelope field for field — id, hash and terms included — because
/// substring checks couldn't tell the envelope from a fragment an
/// older build left in the thread, or an edited copy whose fence no
/// longer hashes, and adopting either one marked terms posted that
/// the bridge never admitted. The message also has to stand in the
/// envelope's own channel and thread, and the standing envelope has
/// to be one the bridge would admit in the first place.
///
/// A known own account has to match (`#3470`), since a foreign
/// copy of exact bytes is a post the bridge's system class won't
/// admit, and counting it would mark the terms posted at a request
/// nobody classified. Where the state doesn't know the bot yet — an
/// identity read still on its way, or a provider that names no
/// account at all — the whole-envelope and place checks stand on
/// their own. Waiting there would be worse than the risk it avoids:
/// a copy reconciliation refused to see is a copy the posting path
/// sends again as a duplicate.
fn envelope_copies<'a>(
    post: &PendingPost,
    messages: &'a [Message],
    author: &crate::chat::SelfAuthor,
) -> Vec<&'a Message> {
    if !post.envelope.bridge_admits() {
        return Vec::new();
    }
    let Some(thread_id) = post
        .envelope
        .thread_id
        .strip_prefix(&format!("{}/threads/", post.envelope.channel_id))
    else {
        return Vec::new();
    };
    let standing = serde_json::to_value(&post.envelope).expect("an envelope serializes");
    let mut copies: Vec<&Message> = messages
        .iter()
        .filter(|message| {
            message.channel_id.as_str() == post.envelope.channel_id
                && message
                    .thread
                    .as_ref()
                    .is_some_and(|thread| thread.id == thread_id && !thread.is_root)
                && author
                    .id()
                    .is_none_or(|own| message.author_id.as_str() == own)
                && fence_bodies(&message.content).iter().any(|body| {
                    let body = body.trim();
                    let body = body
                        .strip_prefix(REQUEST_FENCE)
                        .or_else(|| body.strip_prefix("json"))
                        .unwrap_or(body)
                        .trim();
                    serde_json::from_str::<Value>(body).is_ok_and(|held| held == standing)
                })
        })
        .collect();
    copies.sort_by_key(|message| message.created_ms().unwrap_or(i64::MAX));
    copies
}

/// Adopt envelopes the thread already holds, before anything reposts.
///
/// This is what makes a crash retry safe, where the posting key
/// doesn't: `post_keys` keeps a landed post for 24 hours and Daily's
/// retry is a day later by construction, so an envelope that posted
/// while every save after it failed would otherwise go out again as
/// identical bytes — and extraction, anchored on the duplicate, would
/// exclude the real answer for good. Own posts are offered to the
/// cache when they land, so the cached thread usually holds the copy.
/// The earliest copy wins, because it's the one the agent answered.
///
/// An adopted envelope charges today's ledger, unless the attempt
/// that may have landed it already did. A landed post whose saves
/// all failed lost its original charge with them, so nothing on
/// disk counts it, and the bridge may well admit it today if it was
/// down when the copy landed. The price is one slot on a crash day,
/// where the alternative is a full budget posted beside a copy the
/// bridge is about to count. An uncertain failure filed its charge
/// beside the unposted record, though, so its copy doesn't pay
/// twice.
pub fn reconcile_posts(
    state: &AppState,
    channel: &ChannelInfo,
    request: &mut PendingDefinitionRequest,
    messages: &[Message],
    clock: PassClock,
    ledger: &mut EnvelopeLedger,
) -> usize {
    let author = own_author(state, channel);
    let mut adopted = 0;
    let mut charged = 0;
    for post in &mut request.posts {
        if post.posted {
            continue;
        }
        if let Some(copy) = envelope_copies(post, messages, &author).first() {
            post.posted = true;
            post.message_id = Some(copy.id.as_str().to_owned());
            post.posted_ms = copy.created_ms().or(Some(request.asked_ms));
            adopted += 1;
            if !post.budget_charged {
                post.budget_charged = true;
                charged += 1;
            }
        }
    }
    charge_envelopes(ledger, clock.now_ms(), charged);
    adopted
}

/// Why one standing envelope didn't post on this run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PostDeferral {
    /// The provider's cap shrank under the standing envelope, so it
    /// no longer fits whole. Nothing posted and no fragments stand
    /// in the thread; if the cap comes back inside the window, the
    /// original bytes post then.
    TooLarge,
    /// The bridge's `validate()` would refuse it, so the producer
    /// doesn't post it at all.
    InvalidEnvelope,
    /// Today's envelope budget — the producer's model of the
    /// bridge's daily admission cap — was spent on older work.
    EnvelopeBudget,
    /// A provider or save failure stopped the batch first.
    NotPosted,
}

/// What posting one batch did, post by post, so a receipt can name
/// only the terms that didn't land instead of calling a partial
/// batch unposted whole.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PostReport {
    /// Envelopes this call put in the thread. Adopted copies aren't
    /// here, because this run didn't post them.
    pub posted: usize,
    /// Every term still unposted, by correlation id, with its reason.
    pub deferred: Vec<(String, PostDeferral)>,
    /// The provider or disk failure that stopped posting, where one did.
    pub failure: Option<PostRefusal>,
}

/// Whether a failed post may be in the thread anyway. `reply_scoped`
/// reports a provider failure as [`crate::ops::OpError::PartiallyPosted`]
/// even where nothing is known to have landed, with `uncertain` for
/// the part whose answer was lost; anything refused before the
/// provider was asked — an unwritable channel, a reused key — took
/// nothing and charges nothing.
fn failure_may_have_landed(why: &crate::ops::OpError) -> bool {
    match why {
        crate::ops::OpError::PartiallyPosted {
            posted, uncertain, ..
        } => *posted > 0 || *uncertain,
        crate::ops::OpError::Chat(error) => error.may_have_delivered(),
        _ => false,
    }
}

/// Post the envelopes of a batch that haven't posted yet, in order,
/// inside the envelope budget `ledger` still allows today.
///
/// Each post is judged on its own, the budget included: the ledger is
/// asked again before every envelope, on the pass clock, so a batch
/// that crosses UTC midnight charges each day for what landed on it.
/// A shrunk provider cap or an envelope the bridge would refuse
/// defers that post and the rest carry on, because answers to
/// envelopes that did land shouldn't wait on one that can't. Nothing
/// re-splits automatically: `posted: false` can also mean the post
/// landed and the save failed, and re-splitting then mints new
/// envelopes the bridge would admit as new work. A provider failure
/// stops posting rather than skipping ahead, and `persist` runs after
/// every landed envelope, its ledger charge in the same save — a
/// failed save stops the batch too, since posting more would only
/// compound what the state file can't say. The caller reconciles
/// against the thread first and persists between the split and this
/// call, so what retries is the exact envelope.
///
/// What charges the ledger is every attempt that may have put an
/// envelope in front of the bridge: a landed post, a post the
/// provider cut, and a failure whose answer was lost after the
/// provider may have taken it. A certain refusal charges nothing,
/// because the provider said plainly that it took nothing.
#[allow(clippy::too_many_arguments)]
pub async fn post_batch(
    state: &AppState,
    channel: &ChannelInfo,
    request: &mut PendingDefinitionRequest,
    now_ms: i64,
    clock: PassClock,
    cap: usize,
    ledger: &mut EnvelopeLedger,
    persist: &mut (dyn FnMut(&PendingDefinitionRequest, &EnvelopeLedger) -> Result<(), String>
              + Send),
) -> PostReport {
    let mut report = PostReport::default();
    let Some(thread_id) = request.thread_id.clone() else {
        report.failure = Some(PostRefusal::ThreadNotClassable(
            "the batch names no weekly thread".to_owned(),
        ));
        for post in request.posts.iter().filter(|post| !post.posted) {
            report.deferred.extend(
                post.envelope
                    .terms
                    .iter()
                    .map(|term| (term.correlation_id.clone(), PostDeferral::NotPosted)),
            );
        }
        return report;
    };
    let limit = state.chat.post_limit(&channel.id);
    let mut stopped = false;
    for index in 0..request.posts.len() {
        if request.posts[index].posted {
            continue;
        }
        let defer = |report: &mut PostReport, request: &PendingDefinitionRequest, why| {
            report.deferred.extend(
                request.posts[index]
                    .envelope
                    .terms
                    .iter()
                    .map(|term| (term.correlation_id.clone(), why)),
            );
        };
        // The fit is judged before posting, never after. `reply_scoped`
        // cuts an over-cap post into parts and files that outcome under
        // the envelope's key, so noticing the cut afterwards left
        // fragments in the thread and every retry remembering them.
        if !request.posts[index].envelope.fits(&limit) {
            defer(&mut report, request, PostDeferral::TooLarge);
            continue;
        }
        if !request.posts[index].envelope.bridge_admits() {
            defer(&mut report, request, PostDeferral::InvalidEnvelope);
            continue;
        }
        if stopped {
            defer(&mut report, request, PostDeferral::NotPosted);
            continue;
        }
        // Asked again before every envelope, on the pass clock: a
        // batch that crossed UTC midnight charges the new day for
        // what lands on it, and a day an earlier, slow pass already
        // spent into doesn't hand this one a fresh budget.
        if envelopes_remaining(ledger, cap, clock.now_ms()) == 0 {
            defer(&mut report, request, PostDeferral::EnvelopeBudget);
            continue;
        }
        let text = request.posts[index].envelope.render_post();
        let key = request.posts[index].envelope.idempotency_key.clone();
        let answer = crate::ops::reply_scoped(
            state,
            channel.id.as_str(),
            &text,
            None,
            Some(&thread_id),
            false,
            false,
            None,
            Some(&key),
            crate::ops::PostOrigin::System,
        )
        .await;
        let message = match answer {
            Ok((_, message, parts)) if parts.len() == 1 => message,
            Ok(_) => {
                // The preflight judged this post against the provider's
                // cap, so a cut now means the cap moved between the two.
                // The fragments are in the thread either way, so the
                // day pays for the attempt.
                charge_envelopes(ledger, clock.now_ms(), 1);
                request.posts[index].budget_charged = true;
                let _ = persist(request, ledger);
                report.failure = Some(PostRefusal::Failed(
                    "the provider cut a definition request that was split to fit its cap"
                        .to_owned(),
                ));
                defer(&mut report, request, PostDeferral::NotPosted);
                stopped = true;
                continue;
            }
            Err(why) => {
                // A failure that may have landed charges the day and
                // files the charge beside the still-unposted record.
                // The bridge may admit that copy against today's cap,
                // and the flag is what keeps adoption from charging
                // it a second time when the cache finds it. A certain
                // refusal charges nothing: the provider said plainly
                // that it took nothing.
                if failure_may_have_landed(&why) {
                    charge_envelopes(ledger, clock.now_ms(), 1);
                    request.posts[index].budget_charged = true;
                    let _ = persist(request, ledger);
                }
                report.failure = Some(PostRefusal::Failed(why.to_string()));
                defer(&mut report, request, PostDeferral::NotPosted);
                stopped = true;
                continue;
            }
        };
        request.posts[index].posted = true;
        request.posts[index].message_id = Some(message.id.as_str().to_owned());
        request.posts[index].posted_ms = Some(message.created_ms().unwrap_or(now_ms));
        request.posts[index].budget_charged = true;
        report.posted += 1;
        // Charged after the provider answered, on the pass clock, so
        // a post that crossed UTC midnight on its way pays the day it
        // landed on. The charge rides in the landed envelope's own
        // save; a save that fails loses both together, and adoption
        // charges the copy when it finds it.
        charge_envelopes(ledger, clock.now_ms(), 1);
        if let Err(why) = persist(request, ledger) {
            report.failure = Some(PostRefusal::Failed(format!(
                "a posted definition request couldn't be filed, so nothing more posted: {why}"
            )));
            stopped = true;
        }
    }
    report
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
    /// When the meaning began, where the agent's evidence showed it.
    #[serde(default)]
    established_on: Option<String>,
    /// When the agent checked the meaning.
    #[serde(default)]
    verified_on: Option<String>,
    /// The one date the earlier prompt asked for, which let it mean
    /// established or last verified. It can only be read as the
    /// second, so an answer to a prompt an older bridge wrote doesn't
    /// acquire a start date nobody claimed.
    #[serde(default)]
    date: Option<String>,
}

impl ResponseFence {
    /// The established and verified dates, or `None` where a date the
    /// fence named isn't a date that exists. Whether either may bound
    /// an interval is the store's call, since only it knows when the
    /// definition is being recorded.
    fn dates(&self) -> Option<(Option<String>, Option<String>)> {
        for held in [&self.established_on, &self.verified_on, &self.date] {
            if held.as_deref().is_some_and(|date| !valid_date(date)) {
                return None;
            }
        }
        Some((
            self.established_on.clone(),
            self.verified_on.clone().or_else(|| self.date.clone()),
        ))
    }
}

/// An answer this server accepted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AcceptedAnswer {
    /// What the agent said.
    pub verdict: AnswerVerdict,
    /// The definition, where one was filed.
    pub definition: Option<String>,
    /// When the answer message was posted, in Unix milliseconds.
    /// The re-ask gap measures from here. This isn't `site_ms`,
    /// which is when the cited definition site was written.
    pub answered_ms: i64,
}

/// Why extraction failed. Neither kind retires a term inside
/// [`ABSOLUTE_REQUEST_MS`]: the candidate a model error cut short
/// and the one a filing failure handed back both still stand
/// unexamined, and retiring either would discard a reply nobody
/// read whole or a definition the agent actually gave.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExtractError {
    /// The prose model couldn't be reached.
    Model(String),
    /// An accepted definition couldn't be filed.
    File(String),
}

impl std::fmt::Display for ExtractError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Model(why) | Self::File(why) => out.write_str(why),
        }
    }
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

/// `value` as the bridge's term rule accepts it, or nothing.
///
/// Whitespace collapses first — a tab inside a model's term, or the
/// trailing space a backticked term keeps — and then the wire's own
/// bounds apply: non-empty, at most 200 characters, no controls.
/// There's no word count here, because the wire allows any and a
/// nine-word reviewed dependency shouldn't vanish from the evidence.
#[must_use]
pub fn wire_term(value: &str) -> Option<String> {
    let term = value.split_whitespace().collect::<Vec<_>>().join(" ");
    term_fits_wire(&term).then_some(term)
}

/// A fresh term: [`wire_term`] with the lookup's word rule on top.
#[must_use]
pub fn clean_term(value: &str) -> Option<String> {
    wire_term(value)
        .filter(|term| term.split_whitespace().count() <= crate::glossary_dynamic::MAX_TERM_WORDS)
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

/// Whether `content` names `term` as its own words.
fn mentions_term(content: &str, term: &str) -> bool {
    crate::glossary_query::bounded_contains(
        &crate::glossary_query::match_fold(content),
        &crate::glossary_query::match_fold(term),
    )
}

/// The definition site an answer cited, where a reader can still open
/// it and it actually names `term` wherever that's verifiable.
///
/// A cited message has to stand in the cache and mention the term on
/// word boundaries, in a channel that exists — an unknown named
/// channel is refused rather than resolved against the asking one,
/// which could read a Slack timestamp in the wrong conversation. A
/// document has to stand in the index, and a fetched copy has to name
/// the term in its title or body. Links are never fetched by design
/// and an uncached index entry holds no body, so those two stay
/// shape-only, and that's stated trust in the agent rather than a
/// check this server performed.
async fn site_source(
    state: &AppState,
    channel: &ChannelInfo,
    term: &str,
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
            if let Some(fetched) = state.documents.cached(&key) {
                if !mentions_term(&fetched.title, term) && !mentions_term(&fetched.content, term) {
                    return None;
                }
            }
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
            // An absent channel means the asking one; a named channel
            // this server doesn't hold refuses the site outright.
            let held_channel = match site.get("channel_id") {
                None => channel.clone(),
                Some(named) => state.channel(named.as_str()?)?,
            };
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
            if !mentions_term(&message.content, term) {
                return None;
            }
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

/// One thread read, with what its walk proved. A request is read
/// once per run however many terms it carries, which is what makes
/// the deterministic half of extraction cheap enough to run free.
#[derive(Clone, Debug)]
pub struct ThreadRead {
    /// The thread as the cache holds it, oldest first.
    pub messages: Vec<Message>,
    /// What the walk proved about what stands below it.
    pub proof: crate::ops::ThreadProof,
}

/// Read one weekly thread from the cache, charging the walk to `spend`.
pub async fn read_thread(
    state: &AppState,
    channel: &ChannelInfo,
    thread_id: &str,
    spend: &mut crate::glossary_resolver::Spend,
) -> ThreadRead {
    let started = std::time::Instant::now();
    let (messages, proof) = crate::ops::held_thread_read(state, &channel.id, thread_id).await;
    spend.retrieval_ms = spend
        .retrieval_ms
        .saturating_add(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    ThreadRead { messages, proof }
}

/// What the free half of extraction found for one term.
#[derive(Clone, Debug)]
pub enum Extracted {
    /// A fence answered it, and the answer is filed.
    Answered(AcceptedAnswer),
    /// No fence answered. `prose` holds the unexamined candidates in
    /// the order the model should see them, and `envelope_present`
    /// says whether the read even holds the request's own envelope,
    /// without which it has nothing to say about the answer.
    NoAnswer {
        /// Unexamined prose candidates, correlation first.
        prose: Vec<Message>,
        /// Whether the thread read holds this term's envelope post.
        envelope_present: bool,
    },
}

/// Whether a read that found no answer proves there wasn't one to
/// find, as far as the cache can. An unproven or bound walk doesn't,
/// and neither does a read missing the envelope itself: a cache that
/// can't show the question can't judge the answer. An answer newer
/// than the newest cached row stays invisible either way, which
/// belongs to ingestion rather than here — with fences free, a term
/// that stands longer because of it stalls nothing.
#[must_use]
pub fn proves_no_answer(proof: crate::ops::ThreadProof, envelope_present: bool) -> bool {
    proof == crate::ops::ThreadProof::Exhausted && envelope_present
}

/// Whether an unanswered term may retire at `now_ms`.
///
/// Ordinarily the bound has to have passed, the read has to prove
/// the thread, and no prose candidate the model hasn't read may
/// still stand: a term at day 28 whose fourth candidate holds the
/// answer hasn't been read whole, and retiring it there would be
/// the candidate-level version of the stall the examined keys fixed.
/// Read first, retire afterwards either way, so a late answer counts
/// whenever the run that finds it happens.
///
/// [`ABSOLUTE_REQUEST_MS`] is the one way past all of that. An
/// unproven or bound thread, a filing failure that repeats, a down
/// model and candidates arriving faster than three calls a run can
/// read them each keep a term inside a season, and none of them may
/// keep it forever: a standing term blocks re-asking the whole time
/// and gets re-read on every run.
#[must_use]
pub fn may_retire(
    proof: crate::ops::ThreadProof,
    envelope_present: bool,
    now_ms: i64,
    posted_ms: i64,
    unexamined_remaining: bool,
) -> bool {
    absolute_bound_passed(now_ms, posted_ms)
        || (proves_no_answer(proof, envelope_present)
            && !unexamined_remaining
            && now_ms.saturating_sub(posted_ms) >= PENDING_REQUEST_MS)
}

/// One prose candidate's examined key: the message and the edit the
/// model saw, so an edited reply is eligible again.
#[must_use]
pub fn examined_key(message: &Message) -> String {
    format!(
        "{}|{}",
        message.id.as_str(),
        message.edited_timestamp.as_deref().unwrap_or_default()
    )
}

/// Read one term's fence answer out of a thread read, and file what
/// it defines. This half costs no model call, so the caller runs it
/// for every standing term on every run.
///
/// The fence goes first and no model runs where it answers, which is
/// the point of asking for one: a correlation id, a verdict and a
/// site this server can check beat a model reading prose back. The
/// latest valid fence for the term wins, because an agent that
/// corrected itself before the next daily run meant the correction.
/// Where no fence answers, the scan hands back the prose candidates
/// a model hasn't examined yet instead of spending on them itself.
/// A fence or a reply naming the correlation id doesn't have to
/// clear the recorded `posted_ms` — that id didn't exist before the
/// ask, and a duplicate envelope's later time shouldn't exclude the
/// real answer to the first copy. Term-only prose keeps a bound,
/// anchored on the earliest envelope copy the thread holds.
///
/// Reviewed entries win before any of this, and again at filing. A
/// learned row whose closure already grounds settles the term in the
/// caller; one that still dangles may be replaced here, since that
/// dangling row is often why the term was asked.
///
/// # Errors
///
/// [`ExtractError::File`] where an accepted definition couldn't be
/// appended. No answer yet is [`Extracted::NoAnswer`], a different fact.
pub async fn scan_fences(
    state: &AppState,
    channel: &ChannelInfo,
    request: &PendingDefinitionRequest,
    term: &DefinitionTerm,
    read: &ThreadRead,
) -> Result<Extracted, ExtractError> {
    let Some(post) = request
        .post_for(&term.correlation_id)
        .filter(|post| post.posted)
    else {
        return Ok(Extracted::NoAnswer {
            prose: Vec::new(),
            envelope_present: false,
        });
    };
    // The envelope whole, in its place, from this server where the
    // state knows the bot — the same judgement reconciliation makes.
    // The recorded message id standing in the read isn't enough on
    // its own, since an edited copy whose fence no longer hashes
    // keeps its id, and neither is a fragment or a foreign copy:
    // none of them is a request the bridge admitted, so none of them
    // proves the thread well enough to retire or settle a term.
    let copies = envelope_copies(post, &read.messages, &own_author(state, channel));
    let envelope_present = !copies.is_empty();
    // Where the thread holds the envelope, its earliest copy is the
    // true ask time, whatever the state file says after a crash.
    let asked_ms = copies
        .first()
        .and_then(|copy| copy.created_ms())
        .unwrap_or_else(|| post.posted_ms.unwrap_or(request.asked_ms));
    let question_ids: BTreeSet<&str> = request
        .posts
        .iter()
        .filter_map(|post| post.message_id.as_deref())
        .chain(request.root_message_id.as_deref())
        .collect();
    let agents = answering_agents(state, channel);
    let owner = crate::owner::Owner::of(state);
    let mut candidates: Vec<Message> = read
        .messages
        .iter()
        .filter(|message| {
            !question_ids.contains(message.id.as_str())
                && !owner.is_owner(message.author_id.as_str())
                && (agents.is_empty() || agents.iter().any(|id| id == message.author_id.as_str()))
                // Another day's envelope in the same weekly thread is
                // this server asking, never an answer.
                && !message.content.contains(REQUEST_SCHEMA)
        })
        .cloned()
        .collect();
    candidates.sort_by_key(|message| message.created_ms().unwrap_or(0));

    // The fence, latest valid one first.
    for message in candidates.iter().rev() {
        for fence in response_fences(&message.content).into_iter().rev() {
            if fence.correlation_id != term.correlation_id {
                continue;
            }
            if let Some(answer) = accept_fence(state, channel, term, &fence, message).await? {
                return Ok(Extracted::Answered(answer));
            }
        }
    }

    // Prose candidates. A reply naming the correlation id is
    // answering this term whatever words it uses for it, so those go
    // first and clear no time bound; then replies after the ask that
    // name the term as its own words. Candidates the model already
    // examined don't come back, which is what lets a definition
    // sitting fourth reach its turn instead of the same three passing
    // mentions spending every run.
    let examined = request
        .examined_prose
        .get(&term.correlation_id)
        .cloned()
        .unwrap_or_default();
    let mut prose: Vec<Message> = candidates
        .into_iter()
        .filter(|message| {
            (message.content.contains(&term.correlation_id)
                || (message.created_ms().unwrap_or(0) > asked_ms
                    && mentions_term(&message.content, &term.term)))
                && !examined.contains(&examined_key(message))
        })
        .collect();
    prose.sort_by_key(|message| {
        (
            !message.content.contains(&term.correlation_id),
            message.created_ms().unwrap_or(0),
        )
    });
    // No model doesn't erase the candidates either. Extraction
    // reports them unexamined, so the term stands inside a season
    // rather than retiring on a read nobody could make.
    Ok(Extracted::NoAnswer {
        prose,
        envelope_present,
    })
}

/// What one term's prose extraction did: the answer or its failure,
/// and the candidates the model actually examined getting there.
#[derive(Clone, Debug)]
pub struct ProseOutcome {
    /// The definition, where one filed; no definition isn't a failure.
    pub answer: Result<Option<AcceptedAnswer>, ExtractError>,
    /// Examined keys to record on the request. A candidate whose
    /// definition couldn't be filed isn't here, so a later run retries
    /// the filing, and neither is one a transport error cut short or
    /// one the model answered with JSON that wouldn't parse.
    pub examined: Vec<String>,
    /// Whether candidates the model hasn't read still stand — past
    /// this run's three calls, cut short by a failure, or answered
    /// with malformed JSON. The caller can't retire or settle the
    /// term while this is true, reviewed terms included, because a
    /// read that didn't reach every candidate hasn't shown there was
    /// no answer and, for a reviewed term, may not have reached the
    /// proposal `#3456` wants kept.
    pub unexamined_remaining: bool,
}

/// The prose fallback for one term, inside `budget`'s model calls.
///
/// Prose defines or it says nothing. Only `defined` has a code check
/// behind it, so a model calling a passing mention `not_a_term`
/// shouldn't be trusted with a terminal verdict the fence exists to
/// carry deterministically; an agent that meant a verdict had a way
/// to say it. The cost is honest — a prose-only "that's not jargon"
/// stands until expiry and may be asked once more. A definition
/// still files nothing the reply's own words don't explicitly define
/// beside a link the reply itself carries.
pub async fn extract_prose(
    state: &AppState,
    channel: &ChannelInfo,
    term: &DefinitionTerm,
    prose: &[Message],
    budget: crate::glossary_resolver::Budget,
    spend: &mut crate::glossary_resolver::Spend,
) -> ProseOutcome {
    let mut outcome = ProseOutcome {
        answer: Ok(None),
        examined: Vec::new(),
        unexamined_remaining: !prose.is_empty(),
    };
    // Every exit answers the remaining question from the keys it
    // actually examined, so no path can forget a candidate it cut
    // short, couldn't parse, or never reached.
    let finish = |mut outcome: ProseOutcome| {
        outcome.unexamined_remaining = prose
            .iter()
            .any(|held| !outcome.examined.contains(&examined_key(held)));
        outcome
    };
    let Some(summarizer) = state.catchup_summarizer.clone() else {
        return finish(outcome);
    };
    let room = 3.min(budget.model_calls.saturating_sub(spend.model_calls));
    for reply in prose.iter().take(room) {
        let shown: String = reply.content.chars().take(3000).collect();
        let prompt = format!(
            "A coding agent was asked what {:?} means in this channel, and this is one reply \
             from that thread. Report only what the reply itself says. Answer ONLY one JSON \
             object: {{\"verdict\":\"defined\" or \"none\",\"definition\":\"one \
             sentence in the reply's own \
             words, or null\",\"source_url\":\"the https link the reply cites for the \
             definition, copied exactly, or null\",\"dependencies\":[\"terms the definition \
             leans on\"]}}. Use \"defined\" ONLY where the reply explicitly defines what the \
             term is; a reply that only uses it, reports its status, or mentions it in \
             passing is \"none\", and so is a reply that only says the term isn't \
             jargon or can't be defined. Never invent a definition or a link. \
             Reply: {}",
            term.term, shown
        );
        spend.model_calls += 1;
        let (raw, model) = match summarizer
            .complete_prompt_with_meta("You extract glossary definitions.", &prompt)
            .await
        {
            Ok(completion) => {
                spend.winners.push(completion.winner());
                (
                    completion.text,
                    completion.model.clone().unwrap_or_default(),
                )
            }
            Err(error) => {
                // A transport error examined nothing, so this candidate
                // keeps its turn for a later run.
                outcome.answer = Err(ExtractError::Model(error.to_string()));
                return finish(outcome);
            }
        };
        let Some(parsed) = raw
            .find('{')
            .zip(raw.rfind('}'))
            .and_then(|(a, b)| serde_json::from_str::<Value>(&raw[a..=b]).ok())
        else {
            // Malformed JSON isn't a read of this reply. The model
            // may answer properly next run, and marking the candidate
            // examined here discarded it for good on one bad answer.
            // The price is worth naming: nothing counts these, so
            // three candidates whose answers are malformed every time
            // keep their turns on every run, spend three calls a day,
            // and block a fourth candidate until the ninety-day bound
            // retires the term. A per-candidate attempt count in the
            // request's state would close it, and nobody has written
            // one yet.
            continue;
        };
        // The model answered about this reply in a shape code could
        // judge, and the reply hasn't changed. Only a filing failure
        // below takes the key back off.
        outcome.examined.push(examined_key(reply));
        if parsed.get("verdict").and_then(Value::as_str) != Some("defined") {
            continue;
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
        outcome.answer = file_definition(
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
            None,
            reply.created_ms().unwrap_or(0),
            &model,
        )
        .await
        .map(Some);
        if outcome.answer.is_err() {
            outcome.examined.pop();
        }
        return finish(outcome);
    }
    finish(outcome)
}

async fn accept_fence(
    state: &AppState,
    channel: &ChannelInfo,
    term: &DefinitionTerm,
    fence: &ResponseFence,
    message: &Message,
) -> Result<Option<AcceptedAnswer>, ExtractError> {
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
    let Some((established_on, verified_on)) = fence.dates() else {
        return Ok(None);
    };
    if fence.verdict != AnswerVerdict::Defined {
        return Ok(Some(AcceptedAnswer {
            verdict: fence.verdict,
            definition: None,
            answered_ms: message.created_ms().unwrap_or(0),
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
    let Some((source, site_ms)) = site_source(state, channel, &term.term, site).await else {
        // No source that links, no definition. The prose beside the
        // fence still gets its turn, since it may cite one.
        return Ok(None);
    };
    file_definition(
        state,
        channel,
        term,
        definition,
        source,
        clean_dependencies(&fence.dependencies, &term.normalized),
        established_on,
        verified_on,
        site_ms,
        message.created_ms().unwrap_or(0),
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
    verified_on: Option<String>,
    site_ms: Option<i64>,
    answered_ms: i64,
    model: &str,
) -> Result<AcceptedAnswer, ExtractError> {
    let held = crate::glossary_resolver::snapshot(state, channel.id.as_str()).await;
    let row = crate::glossary_dynamic::DynamicEntry {
        v: 1,
        norm: term.normalized.clone(),
        term: term.term.clone(),
        definition: definition.clone(),
        source: Some(source),
        model: model.to_owned(),
        // No stamp here (`#3456`): both branches below file through
        // `append_judged`, which stamps the row behind the store lock
        // with the standing read. A real-looking value the store
        // silently replaced would only invite the next caller to trust
        // it.
        created: String::new(),
        deleted: false,
        case_sensitive: false,
        channel: Some(channel.id.as_str().to_owned()),
        dependencies,
        defined_on,
        verified_on,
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
                // Off the async worker (`#3456`): the append waits for
                // the store lock and syncs the store, and the standing
                // read and the recording stamp ride under that same
                // lock, so a definition another process files can't
                // move the meaning this proposal is judged against, or
                // sort behind it, between the read and the write.
                let (dir, row, channel_id, norm) = (
                    dir.clone(),
                    row.clone(),
                    channel.id.as_str().to_owned(),
                    term.normalized.clone(),
                );
                tokio::task::spawn_blocking(move || {
                    crate::glossary_history::append_judged(
                        &crate::glossary_dynamic::glossary_path(&dir),
                        Some(&channel_id),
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
                .map_err(|error| {
                    ExtractError::File(format!(
                        "learned glossary append task didn't finish: {error}"
                    ))
                })?
                .map_err(|error| {
                    ExtractError::File(format!("learned glossary append failed: {error}"))
                })?;
            }
        }
        return Ok(AcceptedAnswer {
            verdict: AnswerVerdict::Defined,
            definition: None,
            answered_ms,
        });
    }
    if let Some(dir) = &dir {
        // The coding agent that owns a learned term accepts its own
        // redefinition by answering, and the event names the meaning
        // it supersedes rather than overwriting it.
        let (dir, row, channel_id, norm) = (
            dir.clone(),
            row.clone(),
            channel.id.as_str().to_owned(),
            term.normalized.clone(),
        );
        tokio::task::spawn_blocking(move || {
            crate::glossary_history::append_judged(
                &crate::glossary_dynamic::glossary_path(&dir),
                Some(&channel_id),
                &norm,
                &row,
                |row, standing| {
                    crate::glossary_history::HistoryEvent::Definition(
                        crate::glossary_history::DefinitionEvent::from_row(row, site_ms, standing),
                    )
                },
            )
        })
        .await
        .map_err(|error| {
            ExtractError::File(format!(
                "learned glossary append task didn't finish: {error}"
            ))
        })?
        .map_err(|error| ExtractError::File(format!("learned glossary append failed: {error}")))?;
    }
    Ok(AcceptedAnswer {
        verdict: AnswerVerdict::Defined,
        definition: Some(definition),
        answered_ms,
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
        // A date before a colon, and a bold one, in the shared bytes
        // rather than in each crate's own test alone.
        assert!(
            VALID.contains(
                "\\u0032\\u0030\\u0032\\u0036\\u002d\\u0031\\u0032\\u002d\\u0032\\u0031\\u003a landed"
            ) && !VALID.contains("2026-12-21:"),
            "{VALID}"
        );
        assert!(!VALID.contains("**2026-12-24**"), "{VALID}");
    }

    #[test]
    fn a_batch_splits_at_the_providers_cap_into_the_shared_posts() {
        let batch: DefinitionRequest = serde_json::from_str(BATCH).expect("the batch");
        let base = BatchBase {
            // The fixture's own producer-shaped stem, so the ids and
            // keys the split mints are the ones a real run would file.
            stem: "daily-glossary-3667c74019537abd-1797940800000".to_owned(),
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
        assert_eq!(
            posts
                .iter()
                .map(|post| post.terms.len())
                .collect::<Vec<_>>(),
            [2, 2]
        );
        for post in &posts {
            assert!(post.fits(&limit));
            assert!(post.bridge_admits(), "{}", post.render_post());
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
        assert_eq!(posts.len(), 4, "four singles at 1400 bytes");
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
            // And Slack's own reader, label stripped: the bridge
            // escaped the href, the label's dot, the bullet and the
            // bare date at send time, so nothing here was auto-linked
            // into markup the JSON can't hold.
            crate::slack::mrkdwn::to_markdown(&RESPONSE.replacen(RESPONSE_FENCE, "", 1)),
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
            prose_links(
                "see [moonbase](https://example.test/m#L1), or javascript:alert(1) and http://x.test"
            ),
            ["https://example.test/m#L1"]
        );
        assert!(valid_date("2026-12-21"));
        assert!(!valid_date("2026-02-30"));
        assert!(!valid_date("21-12-2026"));
    }

    #[test]
    fn a_fences_dates_say_which_thing_each_one_is() {
        let fence = |extra: &str| {
            serde_json::from_str::<ResponseFence>(&format!(
                r#"{{"schema":"vibe-talk-definition-response/v1","correlation_id":"c","verdict":"defined"{extra}}}"#
            ))
            .unwrap()
        };
        // Both named, and the established date is the only one that may
        // start an interval.
        assert_eq!(
            fence(r#","established_on":"2026-03-15","verified_on":"2026-03-20""#).dates(),
            Some((Some("2026-03-15".to_owned()), Some("2026-03-20".to_owned())))
        );
        // Checked today with no evidence of a beginning.
        assert_eq!(
            fence(r#","verified_on":"2026-03-20""#).dates(),
            Some((None, Some("2026-03-20".to_owned())))
        );
        // An answer to the earlier prompt, whose one date could mean
        // either: a verification, since that's true both ways.
        assert_eq!(
            fence(r#","date":"2026-03-20""#).dates(),
            Some((None, Some("2026-03-20".to_owned())))
        );
        // A date that doesn't exist refuses the fence whole.
        assert_eq!(fence(r#","established_on":"2026-02-30""#).dates(), None);
        assert_eq!(fence(r#","date":"soon""#).dates(), None);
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

    #[test]
    fn terms_clean_to_the_wire_and_the_producer_judges_its_own_envelope() {
        assert_eq!(clean_term("gate\tlease").as_deref(), Some("gate lease"));
        assert_eq!(clean_term("moonbase ").as_deref(), Some("moonbase"));
        assert_eq!(
            clean_term("gate\u{7}lease"),
            None,
            "a control is ineligible"
        );
        // The wire has no word rule, so a reviewed dependency keeps
        // its nine words where a fresh term couldn't.
        let nine = "one two three four five six seven eight nine";
        assert_eq!(wire_term(nine).as_deref(), Some(nine));
        assert_eq!(clean_term(nine), None);

        let valid: DefinitionRequest =
            serde_json::from_str(VALID_JSON).expect("the fixture envelope");
        assert!(valid.bridge_admits(), "the bridge's own fixture");
        let mut tabbed = valid.clone();
        tabbed.terms[0].term = "gate\tlease".to_owned();
        tabbed.seal();
        assert!(!tabbed.bridge_admits(), "one bad term poisons the envelope");
        let mut crossed = valid.clone();
        crossed.terms[0].sources[0].channel_id = "example/other".to_owned();
        crossed.seal();
        assert!(!crossed.bridge_admits(), "excerpts don't cross channels");
        let mut thread = valid.clone();
        thread.thread_id = "example/channel/threads/not a resource".to_owned();
        thread.seal();
        assert!(!thread.bridge_admits());
        let mut duplicate = valid;
        duplicate.terms[1].normalized = duplicate.terms[0].normalized.clone();
        duplicate.terms[1].term = duplicate.terms[0].term.clone();
        duplicate.seal();
        assert!(!duplicate.bridge_admits());
    }

    #[test]
    fn only_a_proven_read_of_the_envelope_retires_a_term_inside_a_season() {
        use crate::ops::ThreadProof;
        let posted = 0;
        let late = PENDING_REQUEST_MS;
        assert!(may_retire(
            ThreadProof::Exhausted,
            true,
            late,
            posted,
            false
        ));
        assert!(!may_retire(
            ThreadProof::Exhausted,
            true,
            late - 1,
            posted,
            false
        ));
        // A proven read that didn't reach every candidate hasn't
        // shown there was no answer, so unread prose keeps the term
        // at the ordinary bound and well past it.
        assert!(!may_retire(
            ThreadProof::Exhausted,
            true,
            late * 3,
            posted,
            true
        ));
        // A cache that can't prove the thread, one a bound cut, and
        // one that can't even show the question all keep the term
        // inside a season.
        for proof in [ThreadProof::Unproven, ThreadProof::Bound] {
            assert!(!may_retire(
                proof,
                true,
                ABSOLUTE_REQUEST_MS - 1,
                posted,
                false
            ));
            assert!(!proves_no_answer(proof, true));
        }
        assert!(!may_retire(
            ThreadProof::Exhausted,
            false,
            ABSOLUTE_REQUEST_MS - 1,
            posted,
            false
        ));
        assert!(!proves_no_answer(ThreadProof::Exhausted, false));
        // Nothing stands forever, though. A pruned thread, a bound
        // walk, unread candidates and a filing failure that repeats
        // all end at ninety days, since a standing term blocks
        // re-asking the whole time.
        for (proof, present, unexamined) in [
            (ThreadProof::Unproven, false, false),
            (ThreadProof::Bound, true, false),
            (ThreadProof::Exhausted, false, false),
            (ThreadProof::Exhausted, true, true),
        ] {
            assert!(may_retire(
                proof,
                present,
                ABSOLUTE_REQUEST_MS,
                posted,
                unexamined
            ));
        }
        assert!(absolute_bound_passed(ABSOLUTE_REQUEST_MS, posted));
        assert!(!absolute_bound_passed(ABSOLUTE_REQUEST_MS - 1, posted));
    }

    fn held_message(id: &str, author: &str, thread: &str, content: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "channel_id": "example/channel",
            "author": "bot",
            "author_id": author,
            "author_is_bot": true,
            "timestamp": "2026-12-22T14:03:00Z",
            "content": content,
            "thread": {"id": thread, "root_message_id": "root", "is_root": false,
                       "reply_count": null, "reply_count_exact": false},
        }))
        .expect("a held message")
    }

    #[test]
    fn a_copy_is_the_envelope_whole_in_its_place_from_this_server() {
        let envelope: DefinitionRequest =
            serde_json::from_str(VALID_JSON).expect("the fixture envelope");
        let post = PendingPost {
            envelope: envelope.clone(),
            posted: false,
            message_id: None,
            posted_ms: None,
            budget_charged: false,
        };
        let rendered = envelope.render_post();
        let own = crate::chat::SelfAuthor::Known("our-bot".to_owned());
        let thread = "weekly-2026-12-21";
        // The envelope whole, escaped as it went out, and again with
        // the label a provider strips.
        for content in [rendered.clone(), rendered.replacen(REQUEST_FENCE, "", 1)] {
            let held = [held_message("m1", "our-bot", thread, &content)];
            assert_eq!(envelope_copies(&post, &held, &own).len(), 1, "{content}");
        }
        // Canonical order puts the id, schema and hash near the
        // front, which is exactly why substring checks adopted a
        // fragment. Each of these holds those strings, and none of
        // them is a request the bridge admitted.
        let fragment: String = rendered
            .chars()
            .take(rendered.chars().count() * 3 / 5)
            .collect();
        assert!(fragment.contains(&envelope.id) && fragment.contains(&envelope.sha256));
        let mut edited = envelope.clone();
        edited.terms[0].sources[0].excerpt = "the gate lease, edited".to_owned();
        let refused = [
            (
                "a fragment",
                held_message("m2", "our-bot", thread, &fragment),
            ),
            (
                "an edited copy whose fence no longer hashes",
                held_message("m3", "our-bot", thread, &edited.render_post()),
            ),
            (
                "a foreign copy of exact bytes",
                held_message("m4", "someone-else", thread, &rendered),
            ),
            (
                "our copy in another thread",
                held_message("m5", "our-bot", "another-thread", &rendered),
            ),
        ];
        for (what, held) in refused {
            assert!(
                envelope_copies(&post, &[held], &own).is_empty(),
                "{what} counted as the request"
            );
        }
        // Where the state doesn't know the bot, the whole-envelope
        // and place checks stand on their own: refusing to see the
        // copy would post a duplicate beside it.
        for author in [
            crate::chat::SelfAuthor::Pending,
            crate::chat::SelfAuthor::Unavailable,
        ] {
            let held = [held_message("m6", "someone-else", thread, &rendered)];
            assert_eq!(envelope_copies(&post, &held, &author).len(), 1);
            let held = [held_message("m7", "someone-else", thread, &fragment)];
            assert!(envelope_copies(&post, &held, &author).is_empty());
        }
    }

    #[test]
    fn the_ledger_charges_utc_days_on_the_pass_clock() {
        // 2026-09-20T23:30:00Z. A pass that starts there and spends
        // an hour of model latency posts on the next UTC day, and
        // the budget has to say so while the envelope's own content
        // keeps the frozen start.
        let started = crate::clock::instant_ms("2026-09-20T23:30:00Z").expect("an instant");
        let clock = PassClock::starting_at(started);
        assert_eq!(
            utc_day(clock.after(std::time::Duration::ZERO)),
            "2026-09-20"
        );
        let landed = clock.after(std::time::Duration::from_secs(3_600));
        assert_eq!(utc_day(landed), "2026-09-21");

        let mut ledger = EnvelopeLedger::new();
        charge_envelopes(&mut ledger, started, 2);
        charge_envelopes(&mut ledger, landed, 1);
        assert_eq!(envelopes_remaining(&ledger, 2, started), 0);
        assert_eq!(envelopes_remaining(&ledger, 2, landed), 1);
        // The next attempt stands 24 hours after the frozen start,
        // on the very day the slow pass already spent into. It
        // doesn't get a fresh budget against a cap that's partly
        // gone.
        let next = started + 24 * 60 * 60 * 1_000;
        assert_eq!(utc_day(next), "2026-09-21");
        assert_eq!(envelopes_remaining(&ledger, 2, next), 1);
        // Old days don't accumulate: yesterday stands beside today
        // so a reader can see the crossing, and nothing older does.
        charge_envelopes(&mut ledger, next + 24 * 60 * 60 * 1_000, 1);
        assert_eq!(
            ledger.keys().collect::<Vec<_>>(),
            ["2026-09-21", "2026-09-22"]
        );
        charge_envelopes(&mut ledger, next, 0);
        assert_eq!(ledger["2026-09-21"], 1, "nothing charges nothing");
    }

    #[test]
    fn fence_escaping_covers_dates_bullets_and_domains() {
        let escaped = fence_json(
            "{\"week\":\"2026-12-21\",\"label\":\"moonbase.rs \u{2022} L12\",\"n\":1234567}",
        );
        assert!(!escaped.contains("2026-12-21"), "{escaped}");
        assert!(!escaped.contains("moonbase.rs"), "{escaped}");
        assert!(!escaped.contains('\u{2022}'), "{escaped}");
        assert!(escaped.contains("1234567"), "numbers stay put: {escaped}");
        let read: Value = serde_json::from_str(&escaped).expect("the same JSON");
        assert_eq!(read["week"], "2026-12-21");
    }

    #[test]
    fn punctuation_around_a_date_or_a_number_doesnt_leave_it_bare() {
        // Chat prose writes "2026-12-21: landed" far more often than
        // a date standing bare. Stripping a named set of marks from a
        // token's ends missed the colon, bold, and the rest, because
        // the test iterated that same set and nothing outside it. The
        // request side has the worse outcome if Slack links one: the
        // fence still parses, the hash doesn't match, and the
        // producer already recorded the post, while the rewritten
        // cache copy no longer proves the envelope stands.
        let excerpt = "2026-12-21: landed 2026-12-22, then **2026-12-23** \
                       _2026-12-24_ #2026-12-25 ~2026-12-26~ =2026-12-27 \
                       2026/12/28 (2027-01-05) 2027-01-01;2027-01-02 \
                       call 415-555-0132: now, or +1-415-555-0133. Not \
                       these: 2026-12-29T14:03:00Z m-1234567 \
                       weekly-2026-12-30 p1766400000 C0000MAIN1/messages/1789992420.000000 \
                       x2027-01-03 2027-01-04x 2027-01,06 12345,67 123-45";
        let json = serde_json::json!({"excerpt": excerpt}).to_string();
        let escaped = fence_json(&json);
        for bare in [
            "2026-12-21",
            "2026-12-22",
            "2026-12-23",
            "2026-12-24",
            "2026-12-25",
            "2026-12-26",
            "2026-12-27",
            "2026/12/28",
            "2027-01-05",
            "2027-01-01",
            "2027-01-02",
            "415-555-0132",
            "415-555-0133",
        ] {
            assert!(!escaped.contains(bare), "{bare} travelled bare: {escaped}");
        }
        // Letters keep an id plain, a Slack timestamp inside a
        // namespaced message id included. Escaping those would grow
        // every fence for nothing, since every source carries them.
        for kept in [
            "2026-12-29T14",
            "m-1234567",
            "weekly-2026-12-30",
            "p1766400000",
            "C0000MAIN1/messages/1789992420\\u002e000000",
            "x2027-01-03",
            "2027-01-04x",
            "2027-01,06",
            "12345,67",
            "123-45",
        ] {
            assert!(escaped.contains(kept), "{kept} didn't stay put: {escaped}");
        }
        // The punctuation itself stays where the prose put it, apart
        // from the characters this wire always escapes, and a slash
        // date keeps its slashes between escaped digits.
        assert!(escaped.contains("\\u003a landed"), "{escaped}");
        assert!(escaped.contains(", then **"), "{escaped}");
        assert!(escaped.contains("\\u0036/\\u0031"), "{escaped}");
        let read: Value = serde_json::from_str(&escaped).expect("the same JSON");
        assert_eq!(read["excerpt"], excerpt);
        assert_eq!(
            fence_json(&escaped),
            escaped,
            "escaping twice changes nothing"
        );
        // Every ASCII mark, on both ends and inside one token, beside
        // the quotes and dashes chat also writes. The loop asks the
        // character class rather than a list copied from the code,
        // because a list copied from the code is how the colon got
        // past the last version of this test.
        let marks = (0u8..=127)
            .map(char::from)
            .filter(char::is_ascii_punctuation)
            .chain(['«', '»', '“', '”', '—', '–', '…', '•']);
        for mark in marks {
            for shape in [
                format!("on {mark}2026-12-21{mark} then"),
                format!("on 2026-12-21{mark}2026-12-22 then"),
            ] {
                let json = serde_json::json!({"x": shape}).to_string();
                let escaped = fence_json(&json);
                assert!(
                    !escaped.contains("2026-12-21") && !escaped.contains("2026-12-22"),
                    "{mark:?}: {escaped}"
                );
            }
        }
    }

    #[test]
    fn an_excerpt_names_its_term_wherever_the_message_put_it() {
        let long = format!(
            "{} moonbase sweeps the idle slots before the first gate. {}",
            "the lane waited on the cache again and nobody said much. ".repeat(30),
            "search improved afterwards and the gate passed. ".repeat(30)
        );
        for max in [600, 200, 80] {
            let held = excerpt_around(&long, "moonbase", max);
            assert!(held.len() <= max, "{max}: {held}");
            assert!(mentions_term(&held, "moonbase"), "{max}: {held}");
        }
        // Halving stays around the term too, which is what shrinking
        // asks of it: front-clipping a long opening names nothing.
        let held = excerpt_around(&excerpt_around(&long, "moonbase", 600), "moonbase", 100);
        assert!(mentions_term(&held, "moonbase"), "{held}");
        // Accents and hyphens fold the way the term check folds them,
        // so the plain lowercase search isn't the only way in.
        let folded = format!(
            "{} the replay-note came up while the lane waited. {}",
            "ordinary work filled the morning and the cache stayed warm. ".repeat(20),
            "nothing else followed it that day. ".repeat(20)
        );
        let held = excerpt_around(&folded, "réplay note", 200);
        assert!(mentions_term(&held, "réplay note"), "{held}");
        // Content that doesn't name the term comes back clipped, and
        // the callers drop it.
        assert!(!mentions_term(
            &excerpt_around(&long, "zephyr", 200),
            "zephyr"
        ));
    }

    #[test]
    fn a_tight_cap_drops_period_usages_before_the_hits_a_model_saw() {
        let batch: DefinitionRequest = serde_json::from_str(BATCH).expect("the batch");
        let base = BatchBase {
            stem: "def-batch".to_owned(),
            channel_id: batch.channel_id.clone(),
            thread_id: batch.thread_id.clone(),
            week: batch.week.clone(),
            resolver_version: batch.resolver_version.clone(),
            extractor_version: batch.extractor_version.clone(),
        };
        let mut term = batch.terms[1].clone();
        assert_eq!(term.term, "moonbase");
        let template = term.sources[0].clone();
        let source = |id: &str, what: &str| {
            let mut held = template.clone();
            held.message_id = format!("example/channel/messages/{id}");
            held.excerpt = format!("moonbase {what} {}", "while the lane waited ".repeat(12));
            held
        };
        // The order `choose_sources` files: three hits, then two
        // period usages, plus a source that doesn't name the term at
        // all and shouldn't travel however much room there is.
        term.sources = vec![
            source("e0", "owns the sweep"),
            source("e1", "runs nightly"),
            source("e2", "clears idle slots"),
            source("p0", "came up again"),
            source("p1", "came up again"),
        ];
        let mut stray = source("x0", "never appears");
        stray.excerpt = "the lane waited on the cache and nobody said much".to_owned();
        term.sources.insert(0, stray);
        for chars in [1_600, 1_300, 1_100, 900] {
            let limit = PostLimit::chars(chars);
            let (posts, too_large) = split_batch(&base, std::slice::from_ref(&term), &limit);
            assert!(too_large.is_empty(), "{chars}");
            let sources = &posts[0].terms[0].sources;
            let ids: Vec<&str> = sources
                .iter()
                .map(|held| held.message_id.rsplit('/').next().expect("an id"))
                .collect();
            assert!(!ids.contains(&"x0"), "{chars}: a stray travelled: {ids:?}");
            // However tight the cap gets, it never keeps a usage
            // beside a hit it dropped.
            let hits = ["e0", "e1", "e2"]
                .iter()
                .filter(|id| ids.contains(id))
                .count();
            let usages = ["p0", "p1"].iter().filter(|id| ids.contains(id)).count();
            assert!(
                usages == 0 || hits == 3,
                "{chars}: {ids:?} undid the evidence reservation"
            );
            for held in sources {
                assert!(
                    mentions_term(&held.excerpt, "moonbase"),
                    "{chars}: {}",
                    held.excerpt
                );
            }
        }
        // At a cap that carries one source, the survivor is the
        // first hit and its excerpt still names the term.
        let one = (700..=1_600)
            .step_by(50)
            .find_map(|chars| {
                let (posts, _) =
                    split_batch(&base, std::slice::from_ref(&term), &PostLimit::chars(chars));
                posts
                    .first()
                    .map(|post| post.terms[0].sources.clone())
                    .filter(|sources| sources.len() == 1)
            })
            .expect("a cap that carries one source");
        assert!(one[0].message_id.ends_with("/e0"), "{one:?}");
        assert!(mentions_term(&one[0].excerpt, "moonbase"), "{one:?}");
    }

    /// The new fence fields whole, rather than `dates()` in isolation: a
    /// dated answer goes through the fence parser, the site check and
    /// `file_definition` into the event store, and the store's own
    /// judgment is what the history then serves. The recorded Daily
    /// answers carry only the old ambiguous date, so nothing drove
    /// `established_on` this far before.
    #[tokio::test]
    async fn a_dated_fence_answer_files_its_dates_into_the_store() {
        let dir = crate::testing::TempDir::new("definition-fence-dates");
        let text = format!(
            "{}\n[storage]\npath = \"{}\"\n",
            crate::testing::config_toml(),
            dir.path().join("store.db").display()
        );
        let (state, _discord, _store, _summarizer) = crate::testing::state_with_summarizer(&text);
        let channel = state
            .channel(crate::testing::WRITE_CHANNEL)
            .expect("the write channel");
        let term = |name: &str| DefinitionTerm {
            term: name.to_owned(),
            normalized: normalize(name),
            correlation_id: format!("c-{name}"),
            attempt: 1,
            met_on: "2026-03-20".to_owned(),
            period: DefinitionPeriod {
                from: "2026-03-19T00:00:00Z".to_owned(),
                until: "2026-03-20T00:00:00Z".to_owned(),
            },
            scope: DefinitionScope {
                channel_id: channel.id.as_str().to_owned(),
                thread_id: None,
            },
            dangling_reason: DanglingReason::NoDefinition,
            dependencies_tried: Vec::new(),
            sources: Vec::new(),
        };
        let message = Message {
            system: None,
            edited_timestamp: None,
            thread: None,
            id: crate::model::MessageId("answer".to_owned()),
            channel_id: channel.id.clone(),
            author: "coding agent".to_owned(),
            author_id: crate::model::UserId("7".to_owned()),
            author_is_bot: true,
            timestamp: "2026-03-21T00:00:00Z".to_owned(),
            spoken_time: String::new(),
            reply_to: None,
            content: String::new(),
            spoken_content: String::new(),
            content_html: String::new(),
            noise: false,
            bridge_warning: false,
            labels: Vec::new(),
            plain_labels: Vec::new(),
            manual_labels: Vec::new(),
            reactions: None,
            heading: None,
            mentions: Vec::new(),
            upstream_url: None,
            upstream_app_url: None,
            op_key: None,
            observed_ms: None,
            sent_refs: Vec::new(),
            sent_vestigial: false,
        };
        let answer = |name: &str, definition: &str, dates: &str| {
            let content = format!(
                "{name} is {definition}.\n\n```vibe-talk-definition-response\n\
                 {{\"schema\":\"{RESPONSE_SCHEMA}\",\"correlation_id\":\"c-{name}\",\
                 \"verdict\":\"defined\",\"term\":\"{name}\",\
                 \"definition\":\"{definition}\",\
                 \"definition_site\":{{\"kind\":\"link\",\"href\":\"https://example.test/{name}\",\
                 \"label\":\"definition site\"}},\"dependencies\":[\"gate\"],{dates}}}\n```"
            );
            let fences = response_fences(&content);
            assert_eq!(fences.len(), 1, "{content}");
            fences.into_iter().next().unwrap()
        };

        let fence = answer(
            "moonbase",
            "the nightly sweep",
            r#""established_on":"2026-03-15","verified_on":"2026-03-20""#,
        );
        let accepted = accept_fence(&state, &channel, &term("moonbase"), &fence, &message)
            .await
            .expect("the answer files")
            .expect("the answer is accepted");
        assert_eq!(accepted.definition.as_deref(), Some("the nightly sweep"));
        // Checked before it began: the fence's dates both exist, so the
        // fence stands, and the store is where the contradiction loses
        // both of them rather than serving one as a known start.
        let fence = answer(
            "zephyr",
            "the runner cache",
            r#""established_on":"2026-03-15","verified_on":"2026-01-01""#,
        );
        accept_fence(&state, &channel, &term("zephyr"), &fence, &message)
            .await
            .expect("the answer files")
            .expect("the answer is accepted");

        let terms =
            crate::glossary_history::load_history(dir.path()).for_channel(channel.id.as_str());
        let moonbase = terms.iter().find(|one| one.norm == "moonbase").unwrap();
        let meaning = moonbase.current().unwrap();
        assert!(meaning.start_known, "{meaning:?}");
        assert_eq!(meaning.from_date.as_deref(), Some("2026-03-15"));
        assert_eq!(meaning.event.verified_on.as_deref(), Some("2026-03-20"));
        assert_eq!(meaning.event.dependencies, ["gate"]);
        assert!(matches!(
            meaning.event.site,
            Some(GlossarySource::Link { .. })
        ));
        let zephyr = terms.iter().find(|one| one.norm == "zephyr").unwrap();
        let meaning = zephyr.current().unwrap();
        assert!(!meaning.start_known, "{meaning:?}");
        assert_eq!(meaning.from_date, None);
        assert_eq!(meaning.event.verified_on, None);
    }
}
