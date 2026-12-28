//! Provider-neutral channel timelines, thread summaries, and pagination.
//!
//! Thread identifiers and cursors are opaque to callers. The backend owns discovery, ordering,
//! and verification that a thread belongs to the configured parent channel.

use serde::{Deserialize, Serialize};

use crate::model::{Message, MessageId};

/// Which HTTP contract provides thread access.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadApi {
    /// The native provider's channel and thread endpoints.
    #[default]
    Native,
    /// The normalized timeline and thread endpoints of a compatible bridge.
    Bridge,
    /// Child-thread discovery and thread-specific posting are disabled.
    ///
    /// A provider-managed source that identifies one upstream conversation may still be exposed
    /// as an ordinary app channel. This setting controls the projection within that channel, not
    /// which sources appear in the channel picker.
    Off,
}

/// A view of one configured channel.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum TimelineView {
    /// Messages posted directly to the channel, including thread roots.
    #[default]
    Main,
    /// Thread summaries, ordered by their latest message activity.
    Threads,
    /// Channel messages and all accessible thread messages in one chronological history.
    Flat,
    /// The history of one explicitly selected thread.
    Thread,
}

impl TimelineView {
    /// The wire spelling used in query strings.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Threads => "threads",
            Self::Flat => "flat",
            Self::Thread => "thread",
        }
    }
}

/// One page request. Every returned page is ordered oldest first.
///
/// Three kinds of read share it: the NEWEST page (neither cursor), a step BACK (`before`), and a
/// step FORWARD from an earlier newest read (`after`), which answers only what changed since then.
/// `#203 incremental-refresh`.
#[derive(Clone, Debug)]
pub struct TimelineRequest {
    /// Which channel view to read.
    pub view: TimelineView,
    /// Required only for the thread view; opaque to callers.
    pub thread_id: Option<String>,
    /// The previous page's opaque backward continuation, or `None` for the newest page.
    pub before: Option<String>,
    /// The backend's OWN forward cursor, from an earlier [`TimelinePage::next_after`] for this
    /// channel, view and thread, or `None`.
    ///
    /// Never vibe-talk's envelope: [`crate::timeline_forward`] removes that before a backend sees
    /// the request, and only ever sets this for a backend that issued the cursor. Mutually
    /// exclusive with `before`; a backend refuses both with [`crate::chat::ChatError::Refused`].
    pub after: Option<String>,
    /// Maximum entries requested. The backend may clamp this to its page ceiling.
    pub limit: u16,
}

impl Default for TimelineRequest {
    fn default() -> Self {
        Self {
            view: TimelineView::Main,
            thread_id: None,
            before: None,
            after: None,
            limit: 50,
        }
    }
}

impl TimelineRequest {
    /// Refuse a request that names both cursors: a step back and a step forward at once means
    /// nothing, and guessing which was meant would answer a question nobody asked.
    ///
    /// # Errors
    ///
    /// [`crate::chat::ChatError::Refused`] when both `before` and `after` are present.
    pub fn one_direction(&self) -> Result<(), crate::chat::ChatError> {
        if self.before.is_some() && self.after.is_some() {
            return Err(crate::chat::ChatError::Refused(
                "before and after cannot both be given".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Thread membership attached to a message without conflating it with a reply reference.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct MessageThread {
    /// This thread's transcript class, when it is an agent transcript
    /// (`#1608 agent-transcripts-timeline`; [`crate::transcripts`]). Formed
    /// by this server from the bridge's trace metadata or the root title,
    /// never trusted from a page. Absent is an ordinary conversation thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<crate::transcripts::ThreadClass>,
    /// This thread's system class, when it's this server's own infrastructure
    /// (`#3453 vibe-talk-system-messages`; [`crate::system_threads`]). Only
    /// this server decides it, from its own record or the root's fixed title:
    /// a bridge's or an adapter's copy is scrubbed on the way in, and the
    /// message cache never holds one, so a stamp here is always current.
    /// Absent is an ordinary thread, a system thread the owner surfaced by
    /// replying in it included. The message carries the same stamp beside
    /// this copy (`#3468`), since an unanswered root may have no thread
    /// record at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<crate::system_threads::SystemThread>,
    /// Opaque thread identifier, scoped to the configured channel.
    pub id: String,
    /// The original channel message, if this provider exposes one.
    pub root_message_id: Option<MessageId>,
    /// Whether this message is the original thread root.
    pub is_root: bool,
    /// Whether this thread reply was also sent to the channel itself — the provider's own
    /// broadcast marker (Slack's `thread_broadcast` subtype). `#1165 reply-count-broadcast-only`:
    /// such a reply appears in both places, in its thread and on the channel, and counts toward
    /// its thread on the page; a reply a backend places only on the channel carries no marker
    /// and does not. Absent on the wire means false, which is also what an older server meant,
    /// and false on a root and on every reply of a backend with no broadcast to mark.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub broadcast: bool,
    /// Number of replies, when the provider can supply it.
    pub reply_count: Option<u64>,
    /// Whether the reply count is exact rather than a provider estimate.
    pub reply_count_exact: bool,
    /// The thread's colour, in whole degrees of hue (`0..360`), as THIS server assigned it.
    /// `#427 server-thread-hues`; see [`crate::thread_hues`].
    ///
    /// FORMED BY THIS SERVER when a message is served to the page (and on the live stream's way
    /// out), from the durable assignment — never trusted from a provider, a bridge or an
    /// adapter, whose copies are overwritten, and absent where no assignment exists for the
    /// thread yet: an older bridge's answer, a read-scope caller meeting a thread the server has
    /// not coloured, a deployment with no store. Absent is the page's cue to fall back to its own
    /// algorithm for that thread, as every page did before `#427`; present, it is the colour on
    /// every device, and the page never recolours it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hue: Option<u16>,
    /// On a thread's ROOT, the thread's name as [`ThreadSummary::display_name`] gives it: what a
    /// summariser filed, served by the same rule (`#484 summary-card-threshold`). `#528
    /// thread-card-markdown-and-cap`: a page that holds a root draws its thread's summary card from
    /// the read that brought the root, and from its saved copy on a reload, rather than waiting for
    /// a read of the thread list. Absent on replies, until named, and from an older server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// On a thread's root, the thread's sentence as [`ThreadSummary::summary`] gives it, under the
    /// same rule as `display_name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// On a thread's ROOT, the serve-time facts of [`ThreadSummary`] for the same thread
    /// (`#1986 vibe-talk-one-page-complete-rows`, slice 2): counted by this server when the
    /// root is served, so a row on the messages page itself is complete from the first answer,
    /// before any thread-list read. Absent on replies, when this server cannot count, and from
    /// an older server. Each field means what [`ThreadSummary`]'s field of the same name means.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread_count: Option<u64>,
    /// See [`ThreadSummary::unread_exact`]. On a root, as `unread_count` is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unread_exact: bool,
    /// See [`ThreadSummary::last_reply_at`]. On a root, as `unread_count` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reply_at: Option<String>,
    /// See [`ThreadSummary::last_reply_author`]. On a root, as `unread_count` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reply_author: Option<String>,
    /// See [`ThreadSummary::last_reply_author_id`]. On a root, as `unread_count` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reply_author_id: Option<crate::model::UserId>,
    /// See [`ThreadSummary::last_reply_excerpt`]. On a root, as `unread_count` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reply_excerpt: Option<String>,
    /// See [`ThreadSummary::participants`]. On a root, as `unread_count` is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub participants: Vec<ThreadParticipant>,
    /// See [`ThreadSummary::participants_more`]. On a root, as `unread_count` is.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub participants_more: u32,
    /// See [`ThreadSummary::pinned`]. On a root, as `unread_count` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    /// See [`ThreadSummary::root_done`]. On a root, as `unread_count` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_done: Option<bool>,
    /// See [`ThreadSummary::replies_done`]. On a root, as `unread_count` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replies_done: Option<u64>,
    /// See [`ThreadSummary::binding`]. On a root, as `unread_count` is — with one difference:
    /// the double option tells "not computed" from "computed, none". Key ABSENT (outer
    /// `None`): this copy came by a path that never computed it (the live stream), and a page
    /// keeps a held value across it. Key `null` (`Some(None)`): the facts pass computed it
    /// and found no binding, clearing a held one. Key object: the state. `#2812`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<Option<ThreadBindingState>>,
}

/// What a thread card says of the thread's binding to an agent (`#2812
/// vibe-talk-thread-card-bound-agent`): formed by THIS server at serve time — from the root's
/// `!@NAME` pin word and the channel's newer pins, and (once bridge stamps land) from the
/// bridge's published state — never trusted from a provider, a bridge or an adapter, whose
/// copies are overwritten at ingest, as [`MessageThread::hue`] is.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ThreadBindingState {
    /// The bound agent's registered name.
    pub agent: String,
    /// The binding's state as this server can prove it.
    pub state: BindingState,
    /// Why the binding ended, when the bridge said so (`owner-end`, `agent-stopped`,
    /// `replaced`, `agent-revived`); opaque to this server. Absent unless ended/superseded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_reason: Option<String>,
    /// The thread that took the binding over, when superseded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    /// What proved this state: the root's pin word, or the bridge's published stamp.
    pub source: BindingSource,
}

/// A thread binding's state (`#2812`). `Pinned` is the root-evidence state: the root's
/// `!@NAME` pinned the thread at its start and no newer pin for the agent is known — it
/// claims nothing about a live connection. `Live` is bridge-confirmed only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BindingState {
    /// Pinned by the root's `!@NAME` word; no newer pin for the agent is known.
    Pinned,
    /// The bridge's stamp says the binding is active.
    Live,
    /// The binding ended (bridge stamp).
    Ended,
    /// A newer thread holds this agent's binding.
    Superseded,
    /// The bridge named the agent but has not confirmed the binding (`opening` stamp).
    Unconfirmed,
}

/// What proved a [`ThreadBindingState`] (`#2812`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BindingSource {
    /// The bridge's published stamp.
    Bridge,
    /// The root's `!@NAME` pin word, read by this server.
    Root,
}

/// The newest root pin for one agent in a channel (`#2812`): carried on a timeline answer so
/// a page can strike held cards the answer itself does not re-serve.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct NewestPin {
    /// The pinned agent's registered name.
    pub agent: String,
    /// The thread the pin opened.
    pub thread_id: String,
    /// The root message that pinned it.
    pub root_message_id: MessageId,
    /// The root's instant, Unix microseconds: the order pins supersede by.
    pub root_micros: i64,
}

/// One thread in the thread list, independent of the underlying provider's channel model.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ThreadSummary {
    /// This thread's transcript class, when it is an agent transcript
    /// (`#1608 agent-transcripts-timeline`). A transcript summary carries a
    /// class and NO display name: transcripts are never given the
    /// `slug: description` thread treatment (design section 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<crate::transcripts::ThreadClass>,
    /// This thread's system class, when it's this server's own infrastructure
    /// (`#3453 vibe-talk-system-messages`). Decided by this server alone, as
    /// [`MessageThread::system`] is, and such a summary carries no display
    /// name or sentence: nobody names the app's own weekly thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<crate::system_threads::SystemThread>,
    /// Opaque identifier used for reading or posting to this thread.
    pub id: String,
    /// The original message, when available and readable.
    pub root: Option<Message>,
    /// Provider-supplied title, or a neutral fallback.
    pub title: String,
    /// Number of replies when known.
    pub reply_count: Option<u64>,
    /// Whether the reported count is exact.
    pub reply_count_exact: bool,
    /// Latest message activity, as an RFC 3339 timestamp.
    pub updated_at: String,
    /// A short hyphenated name for the thread, chosen once by a summariser and then kept even if
    /// the thread drifts, so the reader always finds it under the same name. Absent until named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// One sentence on what the thread is about now, re-summarised as it grows. Absent until
    /// summarised. See [`thread_summary_due`] for when it is refreshed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// The thread's colour, in whole degrees of hue (`0..360`). `#427 server-thread-hues`; the
    /// same value its messages carry in [`MessageThread::hue`], repeated here so a thread card
    /// is coloured even when its root could not be read with it. Absent under the same
    /// conditions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hue: Option<u16>,
    /// Replies in this thread the reader has not marked Done, counted by THIS server at serve
    /// time from its cached copies and the reader's Done marks (`#1986
    /// vibe-talk-one-page-complete-rows`): a page carries the count so a thread row is complete
    /// on first render, without the page counting the replies it happens to hold. Absent when
    /// this server holds no cached replies for the thread and cannot count: an older server, a
    /// thread it has never read, a deployment with no cache. Absent is UNKNOWN, never zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread_count: Option<u64>,
    /// Whether `unread_count` covers every reply (`reply_count_exact` and the cache holds them
    /// all) rather than only the replies this server holds: false is a floor, and a page may
    /// show it with a `+`. Meaningless without `unread_count`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unread_exact: bool,
    /// When the latest reply this server holds was written, RFC 3339. `updated_at` remains the
    /// provider's activity time; this is the cached copy's, and the two agree whenever the cache
    /// holds the newest reply. Absent under the same conditions as `unread_count`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reply_at: Option<String>,
    /// Who wrote that latest reply, as the provider reported them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reply_author: Option<String>,
    /// That author's id, travelling with the name as it does on every message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reply_author_id: Option<crate::model::UserId>,
    /// The latest reply's first line, cut as a title is cut. UNTRUSTED, as all content is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reply_excerpt: Option<String>,
    /// Who has replied in this thread, most replies first, at most
    /// [`crate::ops::MAX_THREAD_PARTICIPANTS`] of them. Empty when this server holds no cached
    /// replies for the thread, which is also what an older server sends.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub participants: Vec<ThreadParticipant>,
    /// How many further distinct authors replied beyond `participants`.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub participants_more: u32,
    /// Whether this thread is effectively pinned for the reader — a bang-bound thread's
    /// default, overridden by an explicit pin or unpin — resolved by this server from its pin
    /// records, so the row needs no second read. Absent when the store cannot say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    /// Whether the reader has marked this thread's ROOT Done. Absent when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_done: Option<bool>,
    /// How many of this thread's cached replies the reader has marked Done. Absent when this
    /// server holds no cached replies for the thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replies_done: Option<u64>,
    /// The thread's binding to an agent (`#2812`), resolved by this server at serve time so
    /// the card needs no second read and no walk to the root. Absent for none (the page
    /// falls back to the root record's binding, which the facts pass always stamps), so
    /// summaries from older producers still decode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<ThreadBindingState>,
}

/// One author in a thread's `participants`, with how many of its replies this server holds.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ThreadParticipant {
    /// The author's display name, as the provider reported them. UNTRUSTED.
    pub author: String,
    /// The author's id, travelling with the name as it does on every message.
    pub author_id: crate::model::UserId,
    /// Replies by this author that this server holds for the thread.
    pub reply_count: u64,
}

/// Zero for `participants_more`'s skip: a serde helper kept beside the structs, not a rule.
fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

/// Registry directory names that are never agents (`RESERVED_NAMES` in the agent registry):
/// a `!@archive` root names no agent the bridge could bind, so it pins nothing.
const RESERVED_AGENT_NAMES: [&str; 9] = [
    "archive",
    "agents",
    "locks",
    "bridges",
    "aliases",
    "turnover-pins",
    "restore",
    "restore-reports",
    "lean-settings",
];

/// Whether `name` is an agent name of the shared registry formats: `[a-z][a-z0-9-]{0,31}`
/// and not a reserved registry name. The same rule the bridge binds by.
#[must_use]
pub fn valid_agent_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !RESERVED_AGENT_NAMES.contains(&name)
}

/// The agent a thread is bang-bound to, from its root's text. `#1550 thread-list-pins`.
///
/// A `!@NAME` post opens a thread bound to that agent (#917
/// chat-bang-commands; the bridge records it in `thread-bindings.json`, whose
/// `thread_id` is the `!@` message's own thread and whose `root_message_id`
/// is that message). The root this server serves IS that message, so the
/// binding is readable from it without coupling this server to the bridge's
/// state directory: the text's first character must be `!` (the bridge's own
/// parse rule — leading whitespace never triggers) and its first word exactly
/// `!@NAME` with `NAME` an agent name ([`valid_agent_name`]).
#[must_use]
pub fn bang_agent_of(root_content: &str) -> Option<&str> {
    if !root_content.starts_with('!') {
        return None;
    }
    let first = root_content.split_whitespace().next()?;
    let name = first.strip_prefix("!@")?;
    valid_agent_name(name).then_some(name)
}

/// Characters of a root's first line used as its thread title.
pub const THREAD_TITLE_CHARS: usize = 80;

/// A thread title from one line of its root: the line trimmed and cut to [`THREAD_TITLE_CHARS`],
/// or a neutral `Thread` for an empty one.
#[must_use]
pub fn title_from_line(line: &str) -> String {
    let line = line.trim();
    if line.is_empty() {
        return "Thread".to_owned();
    }
    if line.chars().count() <= THREAD_TITLE_CHARS {
        return line.to_owned();
    }
    let cut: String = line.chars().take(THREAD_TITLE_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}

/// The line of a root its title is taken from: the first non-empty line that is not part of
/// a leading quote block. `#1814 vibe-talk-thread-card-title-and-summary-due`.
///
/// A root that opens by quoting an earlier message (lines starting with `>`, as Slack writes
/// them and as the markdown the server holds keeps them) and then states its own subject on
/// the next line is titled by that line, not by the quote it opens with: the owner, quoting
/// a thread that began "Not Started: ..." and writing "PROVENANCE THREAD 2026-11-17 TRY2"
/// under it, found the card titled from the quote. A root that is only a quote is titled
/// from its first quoted line, with the quote marks taken off.
#[must_use]
pub fn title_line(text: &str) -> &str {
    let mut first_quoted = "";
    for line in text.lines().map(str::trim) {
        if line.is_empty() {
            continue;
        }
        if line.starts_with('>') {
            if first_quoted.is_empty() {
                first_quoted = line.trim_start_matches('>').trim_start();
            }
            continue;
        }
        return line;
    }
    first_quoted
}

/// A thread's title from its root, as Slack's thread list titles one: the root's first
/// non-empty line that is not a leading quote ([`title_line`]), each mention written as the
/// person's name. For a thread list the message cache puts together (`#614
/// timeline-read-failures`).
#[must_use]
pub fn root_title(root: &Message) -> String {
    let named = crate::model::MentionName::write_names(&root.content, &root.mentions, "@");
    title_from_line(title_line(&named))
}

/// The fewest messages a thread holds before it is named or summarised at all: the root and
/// two replies. `#484 summary-card-threshold`.
///
/// One question and one response needs no summary card: its real words are shorter than any
/// sentence about them, and a model call spent naming it buys nothing. This constant is the
/// one place the threshold is stated: [`thread_summary_due`] never falls due below it, the
/// naming worker spends no model call on a thread its own read finds below it, and
/// [`thread_summary_shown`] keeps a name or sentence filed earlier off a page while its
/// thread is known to be below it.
pub const THREAD_SUMMARY_MIN_MESSAGES: u64 = 3;

/// The fewest messages a thread whose root is too long for its card holds before it is named:
/// the root and one reply. `#522 thread-card-max-lines`.
///
/// The owner, 2026-10-25: "if the message-root is bigger than a certain size ... let's
/// summarize it even with a single-response". A long root's words are no longer shorter than
/// a sentence about them, which is the whole reason [`THREAD_SUMMARY_MIN_MESSAGES`] waits for a
/// third message; so for such a root, and only for it, the wait ends at the first reply. A
/// root with no reply is no thread yet, long or not.
pub const LONG_ROOT_SUMMARY_MIN_MESSAGES: u64 = 2;

/// The fewest messages a thread holds before it is named or summarised, by whether its root is
/// too long for its card ([`root_overflows_card`]).
#[must_use]
pub fn thread_summary_min_messages(long_root: bool) -> u64 {
    if long_root {
        LONG_ROOT_SUMMARY_MIN_MESSAGES
    } else {
        THREAD_SUMMARY_MIN_MESSAGES
    }
}

/// How many characters one line of a thread card is counted at, in [`card_lines`].
/// `#522 thread-card-max-lines`.
///
/// A card's lines are a ROBUST PROXY for the lines it draws, not a measurement: the server
/// decides from it whether to name a thread early, and it has no screen to measure. 36 is what
/// a line of a card on a phone holds, measured in Chromium on 2026-10-25: at 393x852 the card's
/// text is 331px of 16px type, 40.2 characters of English prose on average by glyph width, but
/// wrapped between words its lines held 36 to 38 ("somebody check whether the migration" is
/// 36); 42.5 average at 412x915, 84.5 at a 1280x800 desk's Threads view. At 40 the proxy's five
/// lines drew as six on that phone. So K proxy lines are at most about K lines on a phone and
/// fewer on a desk, erring toward the compact card the owner asked for. The page counts with
/// the same rule (`wrapCardLine` in web/src/present/rows) and splits a card by it.
pub const CARD_LINE_CHARS: usize = 36;

/// The synced setting holding K, the most lines a thread card shows of its root.
/// `#522 thread-card-max-lines`; one of [`crate::client_settings::SYNCED_KEYS`].
pub const CARD_MAX_LINES_KEY: &str = "vibe-talk.voice.thread-card-max-lines";

/// K when the owner has chosen none: five lines, the owner's own figure.
pub const DEFAULT_CARD_MAX_LINES: usize = 5;

/// The fewest lines K may be.
pub const MIN_CARD_MAX_LINES: usize = 1;

/// The most lines K may be.
pub const MAX_CARD_MAX_LINES: usize = 12;

/// K from the synced setting's stored value, read as the page reads it (`clampCardMaxLines` in
/// web/src/core/settings/bounds.ts): absent, blank or not a number is the default; anything else
/// rounded and held to [`MIN_CARD_MAX_LINES`]..=[`MAX_CARD_MAX_LINES`]. The server parses no other synced
/// setting; this one decides when it spends a model call.
#[must_use]
pub fn card_max_lines(value: Option<&str>) -> usize {
    let Some(number) = value
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .and_then(|text| text.parse::<f64>().ok())
        .filter(|number| number.is_finite())
    else {
        return DEFAULT_CARD_MAX_LINES;
    };
    // Rounded half up, as JavaScript's `Math.round` rounds, then held in range. The cast is
    // of a value already clamped to a small positive range.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let lines = (number + 0.5)
        .floor()
        .clamp(MIN_CARD_MAX_LINES as f64, MAX_CARD_MAX_LINES as f64) as usize;
    lines
}

/// How many card lines `text` takes by the proxy: each line of it that is not blank, wrapped
/// word by word at [`CARD_LINE_CHARS`] characters as a card wraps it — a word that does not fit
/// on the line begins the next, and a word longer than a whole line is broken across lines. The
/// lines are the page's card lines (web/src/view/channel's, since #624), which drops blank lines and
/// closes up white space the same way, and the page wraps them by this same rule
/// (`wrapCardLine`) to find where K lines end. Word by word, not one line per so many
/// characters: a browser breaks only between words, and a count that ignored that would say
/// fewer lines than the card draws.
#[must_use]
pub fn card_lines(text: &str) -> usize {
    text.lines()
        .map(|line| {
            let mut lines = 0;
            // Characters on the line being filled; 0 while no line is open.
            let mut filled = 0;
            for word in line.split_whitespace() {
                let mut chars = word.chars().count();
                if filled > 0 && filled + 1 + chars <= CARD_LINE_CHARS {
                    filled += 1 + chars;
                    continue;
                }
                while chars > CARD_LINE_CHARS {
                    lines += 1;
                    chars -= CARD_LINE_CHARS;
                }
                lines += 1;
                filled = chars;
            }
            lines
        })
        .sum()
}

/// Whether a thread's root is too long for its card: more than `max_lines` card lines of its
/// text ([`card_lines`]). `#522 thread-card-max-lines`.
#[must_use]
pub fn root_overflows_card(root: Option<&Message>, max_lines: usize) -> bool {
    root.is_some_and(|root| card_lines(&root.content) > max_lines)
}

/// Whether a thread's filed name and sentence may be shown on a page, by its reported size:
/// `reply_count` replies, the root counted on top. Below [`thread_summary_min_messages`] the
/// card says the thread's real words instead. An unreported or inexact count proves nothing
/// about the thread's size, so what is filed still shows.
#[must_use]
pub fn thread_summary_shown(
    reply_count: Option<u64>,
    reply_count_exact: bool,
    long_root: bool,
) -> bool {
    !reply_count_exact
        || reply_count.is_none_or(|replies| {
            replies.saturating_add(1) >= thread_summary_min_messages(long_root)
        })
}

/// Whether a thread with `messages` messages, last summarised at `last` messages, is due again.
///
/// Nothing below [`thread_summary_min_messages`] (three messages, or two under a root too long
/// for its card); from there, backed off exponentially, then linearly: summarise at 3, 4 and 8
/// messages, then every 10 after that (18, 28, ...). Early on a thread's subject is still
/// settling and each message changes it a lot; later one more message rarely does, and each
/// summary costs a model call.
/// `last` is `None` for a thread never summarised. The display name is chosen at the first
/// summary and never changes; only the sentence follows this schedule.
#[must_use]
pub fn thread_summary_due(messages: u64, last: Option<u64>, long_root: bool) -> bool {
    const LINEAR_AFTER: u64 = 8;
    const LINEAR_STEP: u64 = 10;
    if messages < thread_summary_min_messages(long_root) {
        return false;
    }
    let Some(last) = last else {
        return true;
    };
    if messages <= last {
        return false;
    }
    let next = if last < LINEAR_AFTER {
        // 1 -> 2 -> 4 -> 8: the next power of two above the last summarised count.
        (last + 1).next_power_of_two().min(LINEAR_AFTER)
    } else {
        last + LINEAR_STEP
    };
    messages >= next
}

/// Why a page's `as_of` is old, when this server knows (`#2582 freshness-pill-blames-provider`).
///
/// The page blames the provider only on `provider_timeout` or `provider_refused`; every other
/// value, and the field's absence (an older server, or a copy dated by a bridge this server did
/// not schedule), is said as the plain fact that the copy is old. A value names only what this
/// channel's own last scheduled refresh did (`crate::cache_first::RefreshSchedule::stale_reason`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StaleReason {
    /// A refresh of the view is under way behind this answer.
    Refreshing,
    /// The view's last refresh was sent and did not answer in time.
    ProviderTimeout,
    /// The view's last refresh was waited out on the provider's rate limit.
    ProviderRateLimited,
    /// The provider answered the view's last refresh with a refusal (a 4xx).
    ProviderRefused,
    /// No refresh of the view has been scheduled on this server.
    NotScheduled,
}

/// What an All page left out of the threads rooted on it, by thread where the
/// provider can name one (`#3470`).
///
/// The page's `notice` says this in one formatted sentence, and a sentence
/// can't be recounted once this server hides some of the threads behind it.
/// So the provider also hands over what it counted: the threads whose replies
/// the reply cap cut, the threads it didn't read just now, and how many of
/// each had a root this server can't hold an id for. Those last ones stay
/// counted in any recount, since dropping a thread nobody can name would
/// understate the shortfall; a named thread is whatever the recount's view
/// says it is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct FlatShortfall {
    /// The most replies of one thread the read brought, which the notice
    /// names. Slack reads the newest 50 upstream, while the server's own
    /// copy answers with fewer, so the cap travels with the counts rather
    /// than living in whichever module rebuilds the sentence.
    pub cap: usize,
    /// Thread ids the reply cap cut: the read brought the newest
    /// [`Self::cap`] replies of each, not all of them.
    pub long: Vec<String>,
    /// Thread ids not read just now — past the read's costly-thread bound,
    /// out of its time budget, or failed — so none of their replies came
    /// from this read.
    pub unread: Vec<String>,
    /// Threads the cap cut whose root has no id this server can hold.
    pub long_anonymous: usize,
    /// Threads not read just now whose root has no id this server can hold.
    pub unread_anonymous: usize,
}

impl FlatShortfall {
    /// The notice for the whole shortfall, as the provider counted it.
    #[must_use]
    pub fn notice(&self) -> Option<String> {
        flat_notice(
            self.cap,
            self.long.len() + self.long_anonymous,
            self.unread.len() + self.unread_anonymous,
        )
    }
}

/// The notice of an All page some of whose threads' replies it does not carry: `long` threads with
/// more replies than it brings (the newest `cap` of each), and `unread` threads not read this
/// time (`#611 timeline-read-failures`). In threads, not pages (`#578 search-status-clarity`); its
/// opening words are the ones the page recognises (`BOUNDED_ALL_NOTICE`), which tell it not to
/// take a reply All lacks for deleted.
///
/// One builder for the provider that first counts a shortfall and for this server when it recounts
/// one from [`FlatShortfall`] (`#3470`), so the two can't drift into different sentences.
#[must_use]
pub fn flat_notice(cap: usize, long: usize, unread: usize) -> Option<String> {
    let threads = |n: usize, one: &str, many: &str| {
        if n == 1 {
            format!("1 thread here {one}")
        } else {
            format!("{n} threads here {many}")
        }
    };
    let mut parts = Vec::new();
    if long > 0 {
        parts.push(format!(
            "{} more than {cap} replies, and All brings the newest {cap} of each",
            threads(long, "has", "have")
        ));
    }
    if unread > 0 {
        parts.push(format!(
            "{} not read just now",
            threads(unread, "was", "were")
        ));
    }
    (!parts.is_empty()).then(|| {
        format!(
            "Some threads' replies are not in All: {}; open a thread to read all of it.",
            parts.join("; ")
        )
    })
}

/// One complete page from a channel view, never a silently truncated discovery result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct TimelinePage {
    /// Messages for main, flat, or thread views, ordered oldest first.
    pub messages: Vec<Message>,
    /// Summaries for the threads view, ordered by last activity oldest first.
    pub threads: Vec<ThreadSummary>,
    /// The selected thread, for the thread view. Outside it, the one thread a channel registered as
    /// a single conversation is scoped to: that channel has no child threads (`has_threads` is
    /// false), and its main view carries the conversation's replies as well as its root.
    pub thread: Option<ThreadSummary>,
    /// Whether accessible threads exist in this channel.
    pub has_threads: bool,
    /// Whether another backward page exists.
    pub has_more: bool,
    /// Opaque continuation, present exactly when another page exists.
    pub next_before: Option<String>,
    /// Relevant provider limitation or scope information, if any.
    pub notice: Option<String>,
    /// Forward cursor for this view: what to pass as `after` to learn what changed since this
    /// page. `#203 incremental-refresh`.
    ///
    /// From a backend, present only when that backend answers `after` itself. Above the backend
    /// vibe-talk always fills it on a newest page or a delta — with its own generic cursor when
    /// the backend left it empty — and removes it from a `before` page, which says nothing about
    /// the newest end. Absent from an older bridge's answer, which therefore still parses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_after: Option<String>,
    /// Present exactly on an answer to `after`: the page then carries only what is new or changed
    /// since that cursor, and rows absent from it are UNCHANGED, never deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<TimelineDelta>,
    /// The instant, RFC 3339, up to which the backend knows this page is complete, when it is
    /// serving data it could not bring up to date just now. Absent means now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    /// When the read this page answers began, on this server's clock, in Unix milliseconds — or
    /// the instant it is complete to, when that is earlier (`as_of`). `#473
    /// replication-c7-server-versions`. Every copy it carries is at least this new; a copy a page
    /// holds that was observed before it is older than this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_ms: Option<i64>,
    /// On a newest page only: messages created before this instant, provider time in Unix
    /// milliseconds, were listed by the read if they were there, so one a page holds from before
    /// [`TimelinePage::observed_ms`] that this page lacks is gone. Anything created at or after
    /// it is in the unsettled band: a provider may list a message late, so its absence proves
    /// nothing. The replication model's rule 4. `#473 replication-c7-server-versions`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_below_ms: Option<i64>,
    /// Present when the provider could not be read for this page just now — it failed, or it did
    /// not answer in time — and the page is what this server's own copy holds instead: a short
    /// sentence saying which, for the reader. `as_of` then says how old the copy is, and the page
    /// carries no `settled_below_ms`: absence from it proves nothing. `#611
    /// timeline-read-failures`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_failed: Option<String>,
    /// Why this page's `as_of` is old, when this server knows (`#2582
    /// freshness-pill-blames-provider`): see [`StaleReason`]. Absent from an older server, and
    /// when the copy was dated by a bridge this server did not schedule a refresh behind; the
    /// page then says the copy is old and blames nobody.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_reason: Option<StaleReason>,
    /// When the newest end of this view was last read from the provider, in local milliseconds: sent
    /// beside `refresh_failed` only where nothing failed and the page lacks no more than replies in
    /// threads this server has not read in full. `as_of` is then the oldest such thread's instant,
    /// days old while the newest messages are seconds old, and says nothing of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest_read_ms: Option<i64>,
    /// On a step back (`before`) only: this server is fetching the rows below the cursor from
    /// the chat service right now, in its one walk of the view, and the page is empty for that
    /// reason, not because nothing is older. The page says so, takes no further step on its own,
    /// and steps again when the stream's `older` event says the walk ended (`#2264
    /// vibe-talk-all-view-older-load-stuck`). Absent means false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub older_pending: bool,
    /// Whether this channel contains only threads, so its composer opens one with a title
    /// rather than posting to the channel (`#2858 vibe-talk-discord-bridge-open-threads`).
    /// Stamped by this server when the page is served, from what its reads already learned
    /// ([`crate::chat::ChatClient::thread_container`]), never set by a provider: a cached or
    /// served answer can lose the provider's notice saying so, and the title field must not
    /// depend on that sentence surviving. Absent means false, and from an older server.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub thread_container: bool,
    /// Messages of this page taken from the server's own copy rather than read upstream: the
    /// replies of threads the message cache held whole ([`crate::held_replies`], `#603
    /// server-side-search`). Never sent: it keeps the read from being offered back to the cache
    /// as having seen them.
    #[serde(skip)]
    pub held: Vec<crate::model::MessageId>,
    /// Roots whose replies this read left out — past its costly-thread cap, or stopped by
    /// a rate limit — named so the server's scheduled re-read is aimed work, not only a
    /// count in `notice`. Never sent: the page already says replies are missing there;
    /// this is the server's own list of what it still owes (`#2278`, `#2280` S2).
    #[serde(skip)]
    pub owed_threads: Vec<crate::model::MessageId>,
    /// Which thread each id in `delta.deleted` stood in, captured from
    /// this server's copy before the read was offered to it (`#3470`).
    /// Never sent: the route needs it to drop a hidden thread's deleted
    /// replies, and looking the ids up afterwards is a race with the
    /// writer applying those very deletions.
    #[serde(skip)]
    pub deleted_threads: std::collections::HashMap<String, Option<String>>,
    /// The threads this page's `has_threads` was counted from, as summaries
    /// this server can teach a classification and then filter (`#3470`).
    /// Never sent.
    ///
    /// `Some` is a claim about the whole basis of the count, not about the
    /// channel: a thread list names every thread its scan or inventory
    /// found, past the limit and past its cursor alike, while a thread
    /// detail names the thread it read, which is all that read counted.
    /// `Some` of nothing says the count had no thread behind it, as a
    /// channel narrowed to one conversation has no child threads. A
    /// provider that genuinely can't name what it counted — a bridge, whose
    /// wire carries no counted list, or a forward delta standing on a
    /// cursor's bare bool — answers `None` rather than a partial list that
    /// looks whole, and the recount then falls back to what this server
    /// holds beside the page's own rows.
    ///
    /// Summaries rather than bare ids, because an id on its own teaches
    /// nothing: a sole forum thread sitting past the limit carries its
    /// held name here, and a Slack root carries its words, which may be
    /// older than the page where the client remembered it from an earlier
    /// read. Whoever teaches this list should teach it before the page's
    /// own rows, so a root the page read just now wins over a remembered
    /// copy of itself.
    #[serde(skip)]
    pub counted_threads: Option<Vec<ThreadSummary>>,
    /// What this All page left out of the threads rooted on it, where the
    /// provider counted a shortfall for its `notice` (`#3470`; see
    /// [`FlatShortfall`]). Never sent. Present on a Slack All page even
    /// when nothing was left out, so a recount knows the notice is its to
    /// rebuild; absent where the notice isn't a counted shortfall at all,
    /// as a thread container's statement about its own shape isn't.
    #[serde(skip)]
    pub flat_shortfall: Option<FlatShortfall>,
    /// Messages of this page whose words this server hasn't proven whole:
    /// rows its own copy holds from a push snippet rather than a read
    /// (`#3470`). Never sent, and empty on a provider page, whose rows the
    /// read itself proved. Teaching skips these, since a truncated text
    /// that happens to equal a fixed title shouldn't class a conversation
    /// from words nobody proved whole; the row still stands and counts as
    /// ordinary until a read proves it.
    #[serde(skip)]
    pub partial: Vec<MessageId>,
}

impl TimelinePage {
    /// A newest Flat page as the window a read of a channel's most recent messages answers:
    /// oldest first by id, each message once, at most `limit` of them, the newest kept, with the
    /// page's `as_of`. `#208 persistent-cache`, milestone `bridge-recent-flat`.
    ///
    /// A bridge already pages that way; this holds the shape whatever it sends, so a caller cannot
    /// tell from the shape which endpoint answered. Thread membership is kept: it is true of the
    /// message, and a reader that files messages by thread uses it. Never `exhausted`: a page that
    /// says it has no more is not a proof of a channel's start that any caller relies on yet. The
    /// page's notice is kept: a read the provider says it bounded proves nothing complete.
    #[must_use]
    pub fn into_recent(self, limit: u16) -> crate::chat::RecentRead {
        let mut messages = self.messages;
        crate::model::sort_oldest_first(&mut messages);
        messages.dedup_by(|later, earlier| later.id == earlier.id);
        let excess = messages.len().saturating_sub(usize::from(limit));
        messages.drain(..excess);
        crate::chat::RecentRead {
            messages,
            as_of: self.as_of,
            exhausted: false,
            notice: self.notice,
        }
    }
}

/// What a forward read says about the changes it carries. `#203 incremental-refresh`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct TimelineDelta {
    /// More changes remain past this page: ask again with `next_after` straight away.
    pub more: bool,
    /// True when this delta carries EVERY creation, edit, deletion and summary change in the view
    /// since the cursor. False when it carries additions only: a read filtered by creation time
    /// cannot see an edit or a deletion, which then reach the caller through live events or its
    /// next full read.
    pub complete: bool,
    /// Messages removed since the cursor, channel-wide in every view. Always empty when
    /// `complete` is false.
    #[serde(default)]
    pub deleted: Vec<MessageId>,
    /// Threads that left the thread list since the cursor. Threads view only; empty elsewhere.
    #[serde(default)]
    pub removed_threads: Vec<String>,
}

#[cfg(test)]
mod summary_schedule_tests {
    use super::{
        card_lines, card_max_lines, root_overflows_card, root_title, thread_summary_shown,
        title_line, CARD_LINE_CHARS, DEFAULT_CARD_MAX_LINES, MAX_CARD_MAX_LINES,
        MIN_CARD_MAX_LINES,
    };

    #[test]
    fn a_title_skips_a_leading_quote_block() {
        // `#1814 vibe-talk-thread-card-title-and-summary-due`.
        assert_eq!(
            title_line(
                "> Not Started: the earlier thread about provenance\n\
                 > quoted second line\n\
                 PROVENANCE THREAD 2026-11-17 TRY2"
            ),
            "PROVENANCE THREAD 2026-11-17 TRY2"
        );
        assert_eq!(
            title_line("\n\n  > quoted\n\nActual title\nmore"),
            "Actual title"
        );
        assert_eq!(title_line("Plain title\n> quoted later"), "Plain title");
        // A root that is only a quote is titled from its first quoted line, marks off.
        assert_eq!(title_line("> Only a quote\n> second line"), "Only a quote");
        assert_eq!(title_line(""), "");
        assert_eq!(title_line("\n  \n"), "");
        let root = |content: &str| crate::model::Message {
            system: None,
            edited_timestamp: None,
            thread: None,
            id: crate::model::MessageId("1".to_owned()),
            channel_id: crate::model::ChannelId("c".to_owned()),
            author: "a".to_owned(),
            author_id: crate::model::UserId("7".to_owned()),
            author_is_bot: false,
            timestamp: "t".to_owned(),
            spoken_time: String::new(),
            reply_to: None,
            content: content.to_owned(),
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
        assert_eq!(
            root_title(&root("> Not Started: x\nPROVENANCE THREAD 2026-11-17 TRY2")),
            "PROVENANCE THREAD 2026-11-17 TRY2"
        );
    }

    fn thread_summary_due(messages: u64, last: Option<u64>) -> bool {
        super::thread_summary_due(messages, last, false)
    }

    /// The counts at which a thread growing one message at a time is summarised.
    fn schedule(up_to: u64) -> Vec<u64> {
        schedule_for(up_to, false)
    }

    fn schedule_for(up_to: u64, long_root: bool) -> Vec<u64> {
        let mut last = None;
        let mut at = Vec::new();
        for messages in 0..=up_to {
            if super::thread_summary_due(messages, last, long_root) {
                at.push(messages);
                last = Some(messages);
            }
        }
        at
    }

    #[test]
    fn a_growing_thread_is_summarised_from_its_third_message_then_on_the_backoff() {
        // `#484 summary-card-threshold`: nothing at 1 or 2 messages; the first summary is at 3,
        // and the old powers-of-two backoff runs from there (4, 8, then every 10).
        assert_eq!(schedule(40), [3, 4, 8, 18, 28, 38]);
        assert!(
            !thread_summary_due(1, None),
            "a lone root is not summarised"
        );
        assert!(
            !thread_summary_due(2, None),
            "one question and one response is not summarised"
        );
        assert!(thread_summary_due(3, None), "the third message is");
    }

    #[test]
    fn a_thread_that_jumped_ahead_is_summarised_once_not_once_per_missed_step() {
        assert!(thread_summary_due(30, Some(2)));
        assert!(!thread_summary_due(30, Some(30)));
        assert!(!thread_summary_due(3, Some(2)), "the step after 2 is 4");
        assert!(
            !thread_summary_due(0, None),
            "an empty thread has nothing to summarise"
        );
    }

    #[test]
    fn a_root_too_long_for_its_card_is_summarised_from_its_first_reply() {
        // `#522 thread-card-max-lines`: the one-reply exemption is for short roots only.
        assert_eq!(schedule_for(20, true), [2, 4, 8, 18]);
        assert!(
            !super::thread_summary_due(1, None, true),
            "a long root alone is no thread yet"
        );
        assert!(super::thread_summary_due(2, None, true));
        assert!(
            !super::thread_summary_due(2, None, false),
            "a short root still waits (#484)"
        );
        // And what is filed is served from the same count.
        assert!(thread_summary_shown(Some(1), true, true));
        assert!(!thread_summary_shown(Some(1), true, false));
        assert!(!thread_summary_shown(Some(0), true, true));
        assert!(
            thread_summary_shown(Some(1), false, false),
            "an inexact count proves nothing"
        );
    }

    #[test]
    fn card_lines_count_each_line_by_the_card_width_proxy() {
        assert_eq!(card_lines(""), 0);
        assert_eq!(card_lines("one short line"), 1);
        assert_eq!(
            card_lines("a\n\n\n  \nb"),
            2,
            "blank lines are dropped, as the card drops them"
        );
        assert_eq!(card_lines(&"x".repeat(CARD_LINE_CHARS)), 1);
        assert_eq!(
            card_lines(&"x".repeat(CARD_LINE_CHARS + 1)),
            2,
            "a long word is broken"
        );
        assert_eq!(card_lines(&"x".repeat(2 * CARD_LINE_CHARS + 1)), 3);
        let half = (CARD_LINE_CHARS - 1) / 2;
        let other = CARD_LINE_CHARS - 1 - half;
        assert_eq!(
            card_lines(&format!("{}   {}", "x".repeat(half), "y".repeat(other))),
            1,
            "white space is closed up before wrapping: two words and a space fill one line"
        );
        assert_eq!(
            card_lines(&format!("{} {}", "x".repeat(half + 1), "y".repeat(other))),
            2,
            "a word that does not fit begins the next line: one character over"
        );
        // Words of 13 characters go two to a line (13 + 1 + 13 = 27; a third makes 41): ten of
        // them, 139 characters, are five lines, where one line per 36 characters would say four.
        assert_eq!(card_lines(&["abcdefghijklm"; 10].join(" ")), 5);
        let root = |content: &str| crate::model::Message {
            system: None,
            edited_timestamp: None,
            thread: None,
            id: crate::model::MessageId("1".to_owned()),
            channel_id: crate::model::ChannelId("c".to_owned()),
            author: "a".to_owned(),
            author_id: crate::model::UserId("7".to_owned()),
            author_is_bot: false,
            timestamp: "t".to_owned(),
            spoken_time: String::new(),
            reply_to: None,
            content: content.to_owned(),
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
        assert!(!root_overflows_card(Some(&root("1\n2\n3\n4\n5")), 5));
        assert!(root_overflows_card(Some(&root("1\n2\n3\n4\n5\n6")), 5));
        assert!(
            !root_overflows_card(None, 5),
            "an unknown root is not known to be long"
        );
    }

    #[test]
    fn card_max_lines_reads_the_setting_as_the_page_does() {
        assert_eq!(card_max_lines(None), DEFAULT_CARD_MAX_LINES);
        assert_eq!(card_max_lines(Some("  ")), DEFAULT_CARD_MAX_LINES);
        assert_eq!(card_max_lines(Some("lots")), DEFAULT_CARD_MAX_LINES);
        assert_eq!(card_max_lines(Some("NaN")), DEFAULT_CARD_MAX_LINES);
        assert_eq!(card_max_lines(Some("7")), 7);
        assert_eq!(
            card_max_lines(Some("2.5")),
            3,
            "rounded half up, as Math.round rounds"
        );
        assert_eq!(card_max_lines(Some("0")), MIN_CARD_MAX_LINES);
        assert_eq!(card_max_lines(Some("99")), MAX_CARD_MAX_LINES);
        assert_eq!(card_max_lines(Some("-inf")), DEFAULT_CARD_MAX_LINES);
    }

    /// `#3470`: one sentence for a provider's first count and this server's
    /// recount of it, with the cap travelling in the shortfall; and the
    /// evidence itself never reaches the wire.
    #[test]
    fn an_all_notice_counts_anonymous_threads_and_its_evidence_stays_home() {
        use super::{flat_notice, FlatShortfall, MessageId, TimelinePage};

        let shortfall = FlatShortfall {
            cap: 50,
            long: vec!["t1".to_owned()],
            unread: Vec::new(),
            long_anonymous: 1,
            unread_anonymous: 1,
        };
        assert_eq!(
            shortfall.notice().as_deref(),
            Some(
                "Some threads' replies are not in All: 2 threads here have more than 50 \
                 replies, and All brings the newest 50 of each; 1 thread here was not read \
                 just now; open a thread to read all of it."
            ),
            "a thread nobody can name still counts, or the notice understates the shortfall"
        );
        assert_eq!(
            flat_notice(20, 1, 0).as_deref(),
            Some(
                "Some threads' replies are not in All: 1 thread here has more than 20 \
                 replies, and All brings the newest 20 of each; open a thread to read all \
                 of it."
            ),
            "the same words under another cap"
        );
        assert_eq!(flat_notice(50, 0, 0), None);
        let page = TimelinePage {
            counted_threads: Some(Vec::new()),
            flat_shortfall: Some(shortfall),
            partial: vec![MessageId("1".to_owned())],
            ..TimelinePage::default()
        };
        let wire = serde_json::to_value(&page).expect("a page serialises");
        for field in ["counted_threads", "flat_shortfall", "partial"] {
            assert!(wire.get(field).is_none(), "{field} reached the wire");
        }
    }
}
