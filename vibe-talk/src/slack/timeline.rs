//! Pages, timeline views, posting, registration and discovery, on top of the bounded walks.
//!
//! # The four timeline views
//!
//! * **Main** — a whole conversation's own timeline, thread roots included, newest page first.
//!   For a channel narrowed to one thread it is that thread, root and replies, and the page names
//!   the thread in [`TimelinePage::thread`] with `has_threads` false.
//! * **Threads** — roots with replies, found by scanning the newest
//!   [`THREAD_SCAN_PAGES`] pages of history, ordered by their latest reply. A scan that stops on
//!   that bound says so in the page's notice.
//! * **Thread** — one thread's messages, after `conversations.replies` has confirmed the thread
//!   exists in this conversation.
//! * **Flat** — the Main page plus the replies of every thread rooted on it, merged oldest
//!   first: a thread the server's own copy holds whole ([`crate::held_replies`], `#603
//!   server-side-search`) costs no call, and every other is read upstream, the newest
//!   [`FLAT_MAX_REPLIES`] replies of it. A notice says how many threads that bound left replies
//!   out of. Only the threads whose root moved since the last Flat read are read again, and only
//!   from their newest reply held; every thread is read in full at least every
//!   [`FLAT_RECONCILE`] (`HttpSlackClient::flat_replies`).
//!
//! Cursors are opaque, bound to the channel, view and thread they were issued for, and carry a
//! Slack `ts` (or, for the thread list, an activity instant and a root) as their boundary.

use std::time::Instant;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use futures_util::{stream, StreamExt as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::client::{refused, rfc3339, shape, HttpSlackClient, Raw};
use super::history::{Feed, SCAN_PAGE_LIMIT};
use super::ids::{self, ChannelRef};
use crate::chat::{ChatError, RegisteredChannel};
use crate::directory::{DirectoryEntry, DirectoryPage, DirectoryRequest, MAX_NAME_CHARS};
use crate::model::{ChannelId, MentionName, Message, MessageId};
use crate::read_reason::ReadReason;
use crate::threads::{ThreadSummary, TimelineDelta, TimelinePage, TimelineRequest, TimelineView};

/// The most entries one timeline page returns.
pub const MAX_TIMELINE_LIMIT: u16 = 100;
/// Pages of history the thread list scans for roots.
pub const THREAD_SCAN_PAGES: usize = 10;
/// Threads whose replies the window of a conversation's newest messages reads
/// (`HttpSlackClient::recent`). A Flat page reads every thread rooted on it.
pub const RECENT_MAX_THREADS: usize = 10;
/// Newest replies of each thread one Flat page reads upstream. A thread the server's own copy
/// holds whole is brought entire.
pub const FLAT_MAX_REPLIES: usize = 50;
/// How long the replies a Flat read remembers for a thread are trusted before the thread is read
/// in full again, unless the client was built with another period: the page's
/// `TIMELINE_RECONCILE_MS`. `#282 slack-flat-skip`.
pub const FLAT_RECONCILE: std::time::Duration = std::time::Duration::from_secs(15 * 60);
/// Most threads whose Flat replies are remembered at once.
const FLAT_REMEMBERED_MAX: usize = 256;
/// How long a thread root is taken to be there without reading it first, once the first part of a
/// long post went into or started it (`#448 send-dedupe`) or a read returned it (`#699
/// vt-send-priority`): long enough for the rest of that post, parts and a retry of the rest, and
/// for a reply to a thread the page has just read; short enough that a thread removed meanwhile is
/// soon read again.
pub const ROOTS_KEEP: std::time::Duration = std::time::Duration::from_secs(2 * 60);
/// Pages of `users.conversations` one discovery request may read while filtering.
pub const DISCOVERY_PAGES: usize = 10;
/// The page size asked of `users.conversations`: the most it gives, so a listing
/// walk is half the calls the hundred-wide page made it. `#2949
/// vibe-talk-channel-add-slow-slack-timeout`.
const DISCOVERY_PAGE_LIMIT: u16 = 200;
/// Pages one background listing refresh may fetch while warming the kept pages.
const DIRECTORY_REFRESH_PAGES: usize = 25;
/// How many directory entries name themselves at once (a group DM's members, a
/// DM's person): naming serialized behind one another made a first search pay
/// every lookup end to end. `#2949 vibe-talk-channel-add-slow-slack-timeout`.
const DIRECTORY_NAMING_CONCURRENCY: usize = 8;
/// The longest one timeline request may take, all of its requests together. For a timeline read
/// it is the budget ([`super::budget::within`]): past it, no request waits for room and a Flat
/// read starts no costly thread read, and the read answers with what it has. `#2433`.
pub(super) const TIMELINE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);
/// How many request timeouts past [`TIMELINE_TIMEOUT`] a timeline read may run before it is
/// stopped: room for the requests already sent when the budget ran out, and one more of the few
/// that need no wait (a history page, an author). Only a read that stopped making progress
/// reaches it. `#2433 slack-timeline-budget-drops-reads`.
const TIMELINE_BACKSTOP_REQUESTS: u32 = 2;
/// The conversation kinds the channel browser lists.
const DISCOVERY_TYPES: &str = "public_channel,private_channel,mpim,im";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    channel: String,
    view: TimelineView,
    thread_id: Option<String>,
    boundary: String,
}

impl Cursor {
    fn encode(&self) -> Result<String, ChatError> {
        serde_json::to_vec(self)
            .map(|bytes| URL_SAFE_NO_PAD.encode(bytes))
            .map_err(|_| shape("could not encode the timeline continuation"))
    }

    fn decode(
        raw: &str,
        channel: &ChannelId,
        request: &TimelineRequest,
    ) -> Result<Self, ChatError> {
        let cursor: Self = URL_SAFE_NO_PAD
            .decode(raw)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .ok_or_else(|| refused("invalid timeline cursor; refresh this view"))?;
        if cursor.channel != channel.as_str()
            || cursor.view != request.view
            || cursor.thread_id != request.thread_id
        {
            return Err(refused(
                "the timeline cursor belongs to a different channel or view",
            ));
        }
        Ok(cursor)
    }

    /// The boundary as an instant, for every view but the thread list.
    fn instant(&self) -> Result<i64, ChatError> {
        ids::ts_micros(&self.boundary).ok_or_else(|| refused("invalid timeline cursor boundary"))
    }

    /// The boundary as `(activity, root)` instants, for the thread list.
    fn activity(&self) -> Result<(i64, i64), ChatError> {
        self.boundary
            .split_once(':')
            .and_then(|(activity, root)| Some((activity.parse().ok()?, root.parse().ok()?)))
            .ok_or_else(|| refused("invalid thread-list cursor"))
    }
}

/// A forward cursor: the newest `ts` a newest read or delta of this view delivered.
/// `#203 incremental-refresh`. A separate shape from the backward [`Cursor`], so neither can be
/// handed back as the other.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Forward {
    channel: String,
    view: TimelineView,
    thread_id: Option<String>,
    after: String,
}

impl Forward {
    fn encode(&self) -> Result<String, ChatError> {
        serde_json::to_vec(self)
            .map(|bytes| URL_SAFE_NO_PAD.encode(bytes))
            .map_err(|_| shape("could not encode the forward cursor"))
    }

    /// The cursor's `ts` as an instant, after checking it was issued for this very read.
    ///
    /// Anything else is [`ChatError::CursorExpired`], never a refusal: vibe-talk's envelope has
    /// already checked the channel, view and thread, so a cursor that does not fit here was issued
    /// before the channel's configuration changed, and the caller's answer is a newest read, which
    /// issues one that fits. `#203 incremental-refresh`.
    fn decode(raw: &str, channel: &ChannelId, request: &TimelineRequest) -> Result<i64, ChatError> {
        let gone = |detail: &str| ChatError::CursorExpired(detail.to_owned());
        let cursor: Self = URL_SAFE_NO_PAD
            .decode(raw)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .ok_or_else(|| gone("this backend did not issue that forward cursor"))?;
        if cursor.channel != channel.as_str()
            || cursor.view != request.view
            || cursor.thread_id != request.thread_id
        {
            return Err(gone(
                "the forward cursor belongs to a different channel or view",
            ));
        }
        ids::ts_micros(&cursor.after).ok_or_else(|| gone("the forward cursor names no message"))
    }
}

/// Whether this view of this channel is read forward natively: one conversation's own timeline,
/// with `conversations.history oldest=`, and one thread, with `conversations.replies oldest=`.
/// `#203 incremental-refresh`. The thread list is not — a reply never moves an old root into
/// `history oldest=` — nor Flat, nor a channel narrowed to one thread; those are caught up by
/// vibe-talk's generic reader.
fn forward_native(target: &ChannelRef, view: TimelineView) -> bool {
    target.thread_ts.is_none() && matches!(view, TimelineView::Main | TimelineView::Thread)
}

fn validate_request(request: &TimelineRequest) -> Result<(), ChatError> {
    request.one_direction()?;
    if request.limit == 0
        || [&request.before, &request.after]
            .into_iter()
            .flatten()
            .any(|cursor| cursor.len() > 8192)
    {
        return Err(refused(
            "timeline page size must be positive and its cursor at most 8192 bytes",
        ));
    }
    let thread = request.thread_id.as_deref();
    if (request.view == TimelineView::Thread) != thread.is_some() {
        return Err(refused(
            "supply a thread id only when reading the thread view",
        ));
    }
    Ok(())
}

/// A thread id from a caller, as a canonical root `ts`.
pub(super) fn thread_ts(thread_id: &str) -> Result<String, ChatError> {
    ids::canonical_ts(thread_id)
        .filter(|canonical| canonical == thread_id)
        .ok_or_else(|| refused("a Slack thread id is its root ts, such as 1700000000.000100"))
}

/// A cursor id from a caller, as an instant.
pub(super) fn cursor_micros(id: &MessageId) -> Result<i64, ChatError> {
    ids::message_id_micros(id).ok_or_else(|| {
        refused(&format!(
            "{id} is not a message id this Slack backend issued"
        ))
    })
}

/// The first line of a root, trimmed to [`crate::threads::THREAD_TITLE_CHARS`], skipping a
/// leading quote block ([`crate::threads::title_line`], `#1814`); for a root that is
/// only files, its first file's name and kind as text (`#313 slack-file-posts`), since a file
/// line's Markdown would show its address. A mention in it is written as the person's name, `@Ada
/// Lovelace`, where the read could name it (`#318 slack-mention-names`).
fn title(raw: &Raw, root: Option<&Message>) -> String {
    let files = super::files::plain_title(&raw.value);
    let named = root.map(|root| MentionName::write_names(&root.content, &root.mentions, "@"));
    let line = files
        .as_deref()
        .or_else(|| named.as_deref().map(crate::threads::title_line))
        .unwrap_or("");
    crate::threads::title_from_line(line)
}

/// A display name the directory contract accepts: no control characters, bounded length.
fn directory_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let clean = clean.trim();
    if clean.chars().count() <= MAX_NAME_CHARS {
        clean.to_owned()
    } else {
        clean.chars().take(MAX_NAME_CHARS).collect()
    }
}

/// One kept `users.conversations` page, named once behind the answer (`#3201
/// vibe-talk-directory-pending-first`): `None` keeps an unusable id's raw
/// offset, so a `{c, o}` cursor means exactly what it always did.
#[derive(Clone, Debug)]
pub(super) struct ListingPage {
    pub(super) entries: Vec<Option<DirectoryEntry>>,
    pub(super) next: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectoryCursor {
    /// Slack's cursor for the page to read; empty for the first page.
    c: String,
    /// Conversations of that page already consumed.
    o: usize,
}

/// The replies a Flat read last held for one thread, and what its root said when they were read.
/// `#282 slack-flat-skip`.
#[derive(Clone, Debug)]
pub(super) struct FlatThread {
    /// The root's `latest_reply` then, as an instant.
    latest_reply: i64,
    /// The root's `reply_count` then.
    reply_count: u64,
    /// The thread's newest real replies, oldest first, root excluded, at most
    /// [`FLAT_MAX_REPLIES`].
    replies: Vec<Raw>,
    /// When the Flat read that last read the thread in full began, so the reconcile period is
    /// counted from before anything it read: an edit made after this instant is not in it.
    full_at: std::time::Instant,
}

/// What Flat remembers between reads: the replies it holds for each thread, and when a read of
/// each thread last finished. `#282 slack-flat-skip`, remote-ops audit W8 review.
///
/// What is held for a thread is never older, reply by reply, than what any finished read of that
/// thread showed, so no read can take back an edit another has already shown. A Flat read stores
/// what it read only when no read of the thread finished after it began; a read that cannot store
/// drops what is held unless the two agree; and the thread view drops what is held when it shows
/// otherwise (`HttpSlackClient::settle_flat`, `HttpSlackClient::check_flat_against_thread`).
#[derive(Debug, Default)]
pub(super) struct FlatMemory {
    /// The replies held, by conversation and root `ts`.
    threads: std::collections::HashMap<(String, String), FlatThread>,
    /// When a read of each thread last finished, by conversation and root `ts`: a Flat read,
    /// whether it held what it read or not, or the thread view. Everything that read showed had
    /// been read by then.
    finished: std::collections::HashMap<(String, String), std::time::Instant>,
    /// The latest instant dropped from `finished` to keep it to [`FLAT_REMEMBERED_MAX`] threads,
    /// so it stands for every thread: a Flat read that began before it holds nothing it read.
    finished_floor: Option<std::time::Instant>,
}

impl FlatMemory {
    /// When a read of `key` last finished, as far as is remembered: never earlier than it did.
    fn finished_at(&self, key: &(String, String)) -> Option<std::time::Instant> {
        self.finished.get(key).copied().max(self.finished_floor)
    }

    /// Note that a read of `key` finished `now`, dropping the oldest note past
    /// [`FLAT_REMEMBERED_MAX`] threads into the floor that stands for every thread.
    fn note_finished(&mut self, key: &(String, String), now: std::time::Instant) {
        while self.finished.len() >= FLAT_REMEMBERED_MAX && !self.finished.contains_key(key) {
            let Some((oldest, at)) = self
                .finished
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(key, at)| (key.clone(), *at))
            else {
                break;
            };
            self.finished.remove(&oldest);
            self.finished_floor = self.finished_floor.max(Some(at));
        }
        self.finished.insert(key.clone(), now);
    }
}

/// Whether thread root `root` says a reply was posted after the instant `after` (microseconds):
/// `Some(true)` or `Some(false)` when it can say, `None` when it cannot, because it counts replies
/// but names no `latest_reply`. A root with no replies says none was.
///
/// The one rule by which a Slack read leaves a thread's replies unread on the word of its root:
/// Flat's skip-list, against the newest reply it holds for the thread (`#282 slack-flat-skip`,
/// `HttpSlackClient::flat_replies`), and a read of several threads after an instant (`#287
/// bulk-reads`, `super::threads`). Each reads a thread whose root cannot say. Slack moves
/// `latest_reply` only when a reply is added, so a root that says none was added vouches for
/// additions only: an edit or a deletion is left to what each read does about those.
pub(super) fn root_says_replies_after(root: &Raw, after: i64) -> Option<bool> {
    match root.latest_reply_micros() {
        Some(latest) => Some(latest > after),
        None if root.reply_count() == 0 => Some(false),
        None => None,
    }
}

/// Whether two gap-free stretches of one thread's replies, root excluded, oldest first, say the
/// same wherever they overlap, message by message as Slack sent them. Two that do not overlap
/// agree: neither says anything about the other's replies.
fn agree_where_they_overlap(held: &[Raw], read: &[&Raw]) -> bool {
    let (Some(first_read), Some(last_read)) = (read.first(), read.last()) else {
        return true;
    };
    let (Some(first_held), Some(last_held)) = (held.first(), held.last()) else {
        return true;
    };
    let overlap = first_read.micros.max(first_held.micros)..=last_read.micros.min(last_held.micros);
    let shown = read
        .iter()
        .filter(|raw| overlap.contains(&raw.micros))
        .map(|raw| (raw.micros, &raw.value));
    let kept = held
        .iter()
        .filter(|raw| overlap.contains(&raw.micros))
        .map(|raw| (raw.micros, &raw.value));
    shown.eq(kept)
}

/// One backward page of messages, before conversion.
struct RawPage {
    raws: Vec<Raw>,
    has_more: bool,
    next_before: Option<String>,
}

/// One Flat root as the page's evidence names it (`#3470`): the thread id
/// where this server can hold an id for the root, and that id itself where
/// the thread is owed a later read. A root with no such id is anonymous in
/// the shortfall rather than named by a `ts` nothing else here can place.
struct CountedRoot {
    thread: Option<String>,
    root_id: Option<MessageId>,
}

impl CountedRoot {
    fn of(root: &Raw) -> Self {
        let root_id = ids::message_id_from_ts(&root.ts);
        Self {
            thread: root_id.as_ref().map(|_| root.ts.clone()),
            root_id,
        }
    }
}

/// Where one thread's replies on a Flat page came from.
enum Replies {
    /// The server's own copy, whole: messages, not yet in the page.
    Held(Vec<Message>),
    /// Read upstream: which thread, what its root counts, and the newest
    /// replies read.
    Upstream(CountedRoot, u64, Vec<Raw>),
    /// Not read: past [`FLAT_UPSTREAM_THREADS`], or after a rate limit stopped this read's
    /// reads. The root (when it names one) is owed a later read (`#2278`).
    Skipped(CountedRoot),
    /// The read failed; the thread is left out of the page rather than failing it, and
    /// owed a later read (`#2278`).
    Failed(CountedRoot, ChatError),
}

/// How many threads one All read may read upstream that cost a call — a thread its memory cannot
/// answer from ([`HttpSlackClient::flat_free`]) and the server's copy does not hold whole — the most
/// recently active first. `#611 timeline-read-failures`: `#603 server-side-search` lifted the old
/// bound of ten threads, and every thread the copy did not hold became a read of its own on every
/// All read, its counts read and its catch-ups. A thread past the bound is read by a later All read,
/// once the ones before it cost nothing; until then the page is told its replies are not all in All.
pub const FLAT_UPSTREAM_THREADS: usize = 10;

/// How many threads one Flat read for the page's background poll or thread pane
/// (`poll`, `side`) may read upstream that cost a call (`#1682
/// slack-rate-limit-budget`). A poll repeats every few seconds and the cache
/// stands in for it, so it reads the most recently active few and leaves the
/// rest — the page says they were not read just now — for the next poll, once
/// the ones it did read cost nothing (`flat_free`). A read a person is waiting
/// on, and every server read, keeps [`FLAT_UPSTREAM_THREADS`].
pub const FLAT_PAGE_UPSTREAM_THREADS: usize = 3;

/// The page cap stays below the whole cap, or it would cap nothing.
const _: () = assert!(FLAT_PAGE_UPSTREAM_THREADS < FLAT_UPSTREAM_THREADS);

/// How many threads one Flat read for the cache-first background refresh
/// (`refresh`) may read upstream that cost a call. `#1847
/// vibe-talk-slack-communication-audit`: the live tally showed one refresh
/// spending the whole configured `conversations.replies` ceiling (20/min);
/// a refresh is answered-from-cache work nobody is waiting on, so it reads the
/// most recently active few (roots are sorted that way in `flat`) and leaves
/// the rest for the next pass, which the incremental skip-list makes cheap.
pub const FLAT_REFRESH_UPSTREAM_THREADS: usize = 8;

/// The costly-thread cap of one Flat read made for `reason`.
pub fn flat_upstream_cap(reason: ReadReason) -> usize {
    match super::budget::Priority::of(reason) {
        super::budget::Priority::Page => FLAT_PAGE_UPSTREAM_THREADS,
        super::budget::Priority::Refresh => FLAT_REFRESH_UPSTREAM_THREADS,
        _ => FLAT_UPSTREAM_THREADS,
    }
}

/// How long the thread list's scan of a conversation's newest history answers its steps back
/// ("Older threads…"): a minute. `#611 timeline-read-failures`: the scan is up to
/// [`THREAD_SCAN_PAGES`] requests, and every step back made it again. Only steps back: a newest
/// list always scans, because the page replaces the summaries it holds with a list's, and a kept
/// scan would put back counts and an order that a reply since has changed. Forgotten when this
/// client posts into the conversation, and never kept from a scan such a post overtook.
pub const THREAD_SCAN_KEEP: std::time::Duration = std::time::Duration::from_secs(60);

/// One scan of a conversation's newest history for thread roots, kept for [`THREAD_SCAN_KEEP`].
#[derive(Clone, Debug)]
pub(super) struct ThreadScan {
    at: Instant,
    /// [`HttpSlackClient::thread_scan_epoch`] when the scan began.
    epoch: u64,
    roots: Vec<Raw>,
    scanned: usize,
    complete: bool,
}

/// What a root just read from history says of its thread, for the server's own copy to be
/// judged against; `None` for a root that names no latest reply, whose count alone is never
/// trusted (`HttpSlackClient::flat_replies` holds nothing for it either).
fn root_says(root: &Raw) -> Option<crate::held_replies::RootSays> {
    Some(crate::held_replies::RootSays {
        thread_id: root.ts.clone(),
        root_id: ids::micros_message_id(root.micros)?,
        root_ms: root.micros.div_euclid(1_000),
        reply_count: root.reply_count(),
        latest_reply: ids::micros_message_id(root.latest_reply_micros()?)?,
    })
}

impl HttpSlackClient {
    /// [`crate::chat::ChatClient::fetch_page`], without the provider label.
    pub(super) async fn read_page(
        &self,
        channel: &ChannelId,
        limit: u16,
        before: Option<&MessageId>,
        after: Option<&MessageId>,
    ) -> Result<Vec<Message>, ChatError> {
        if before.is_some() && after.is_some() {
            return Err(refused(
                "before and after cannot both be given: the chat API does not define what that means",
            ));
        }
        let target = Self::channel_ref(channel)?;
        let want = usize::from(limit.max(1));
        let before = before.map(cursor_micros).transpose()?;
        let after = after.map(cursor_micros).transpose()?;
        let conversation = target.conversation.as_str();
        let raws = match (&target.thread_ts, after) {
            (Some(thread), Some(after)) => {
                self.replies_oldest_after(conversation, thread, Some(after), want)
                    .await?
            }
            (Some(thread), None) => {
                self.replies_newest_before(conversation, thread, before, want)
                    .await?
            }
            (None, Some(after)) => self.history_oldest_after(conversation, after, want).await?,
            (None, None) => self.history_newest(conversation, before, want).await?.real,
        };
        self.note_thread_roots(conversation, raws.iter().filter(|raw| raw.is_thread_root()));
        Ok(self.messages(channel, &raws).await)
    }

    /// [`crate::chat::ChatClient::fetch_timeline`], without the provider label.
    pub(super) async fn timeline(
        &self,
        channel: &ChannelId,
        request: &TimelineRequest,
    ) -> Result<TimelinePage, ChatError> {
        // `#2433 slack-timeline-budget-drops-reads`: the budget ends the read by what it would
        // start next (`budget::within`), never by cancelling a request in flight, which threw the
        // whole page away. The backstop behind it waits out the requests already sent, so it
        // stops only a read that made no progress, and that stop is transient: never a refusal
        // kept as the view's next answer.
        let deadline = tokio::time::Instant::now() + TIMELINE_TIMEOUT;
        let backstop = TIMELINE_TIMEOUT + self.request_timeout * TIMELINE_BACKSTOP_REQUESTS;
        let read = super::budget::within(deadline, self.timeline_inner(channel, request));
        tokio::time::timeout(backstop, read).await.map_err(|_| {
            tracing::warn!(
                view = ?request.view,
                reason = ?crate::read_reason::ReadReason::current(),
                backstop_s = backstop.as_secs(),
                "a Slack timeline read made no progress past its budget and the requests it had \
                 sent; it was stopped"
            );
            ChatError::time_budget_spent("the timeline")
        })?
    }

    async fn timeline_inner(
        &self,
        channel: &ChannelId,
        request: &TimelineRequest,
    ) -> Result<TimelinePage, ChatError> {
        validate_request(request)?;
        let target = Self::channel_ref(channel)?;
        let cursor = request
            .before
            .as_deref()
            .map(|raw| Cursor::decode(raw, channel, request))
            .transpose()?;
        let limit = usize::from(request.limit.clamp(1, MAX_TIMELINE_LIMIT));
        let conversation = target.conversation.as_str();
        if let Some(after) = &request.after {
            // Only issued where it is answered, so a cursor here for any other view predates a
            // change to the channel — narrowed to one thread since, say: gone, as in
            // `Forward::decode`, and the page reads the newest page instead.
            if !forward_native(&target, request.view) {
                return Err(ChatError::CursorExpired(
                    "this view is not read forward by the Slack backend".to_owned(),
                ));
            }
            let after = Forward::decode(after, channel, request)?;
            return self
                .forward(channel, conversation, request, after, limit)
                .await;
        }
        if let Some(scope) = &target.thread_ts {
            return self
                .scoped_timeline(channel, conversation, scope, request, cursor, limit)
                .await;
        }
        let mut page = self
            .newest_or_older(channel, conversation, request, cursor, limit)
            .await?;
        if request.before.is_none() && forward_native(&target, request.view) {
            // The newest real message delivered, or the beginning of the conversation when there
            // is none: a forward read from there returns what came after it.
            let newest = page
                .messages
                .last()
                .and_then(|message| super::ts_from_message_id(&message.id))
                .unwrap_or_else(|| ids::micros_ts(0));
            page.next_after = Some(self.forward_cursor(channel, request, newest)?);
        }
        Ok(page)
    }

    pub(super) fn forward_cursor(
        &self,
        channel: &ChannelId,
        request: &TimelineRequest,
        after: String,
    ) -> Result<String, ChatError> {
        Forward {
            channel: channel.0.clone(),
            view: request.view,
            thread_id: request.thread_id.clone(),
            after,
        }
        .encode()
    }

    /// What was posted in Main or one thread after `after`, oldest first, as a delta. `#203
    /// incremental-refresh`. Filtered by creation, so it carries no edit or deletion and says so
    /// with `complete: false`; the page then keeps its full poll for this channel.
    async fn forward(
        &self,
        channel: &ChannelId,
        conversation: &str,
        request: &TimelineRequest,
        after: i64,
        limit: usize,
    ) -> Result<TimelinePage, ChatError> {
        let (mut raws, thread) = if request.view == TimelineView::Thread {
            let thread = thread_ts(request.thread_id.as_deref().unwrap_or_default())?;
            let root = self.thread_root(conversation, &thread).await?;
            self.note_thread_roots(conversation, std::iter::once(&root));
            let raws = self
                .replies_oldest_after(conversation, &thread, Some(after), limit + 1)
                .await?;
            (raws, Some(self.summary(channel, &root).await))
        } else {
            let raws = self
                .history_oldest_after(conversation, after, limit + 1)
                .await?;
            (raws, None)
        };
        // A server may repeat a thread's root on every replies page; it is not news.
        raws.retain(|raw| raw.micros > after);
        raws.sort_by_key(|raw| raw.micros);
        raws.dedup_by_key(|raw| raw.micros);
        let more = raws.len() > limit;
        // Before the cut, so a root in the one row past the limit is a
        // thread this read saw rather than one it threw away (`#3470`).
        self.note_thread_roots(conversation, raws.iter().filter(|raw| raw.is_thread_root()));
        raws.truncate(limit);
        let next = raws
            .last()
            .map_or_else(|| ids::micros_ts(after), |raw| raw.ts.clone());
        let messages = self.messages(channel, &raws).await;
        // A delta's rows are only what changed, so the count needs its own
        // basis (`#3470`): the verified thread for a thread delta, and
        // every remembered root for Main, whose bool is the sticky one.
        // The bool comes from the evidence itself, since a read running
        // beside this one could otherwise clear the memory between the
        // two questions and leave them disagreeing.
        let counted = match &thread {
            Some(summary) => vec![summary.clone()],
            None => self.sticky_summaries(channel, conversation),
        };
        Ok(TimelinePage {
            messages,
            has_threads: !counted.is_empty(),
            counted_threads: Some(counted),
            thread,
            next_after: Some(self.forward_cursor(channel, request, next)?),
            delta: Some(TimelineDelta {
                more,
                complete: false,
                deleted: Vec::new(),
                removed_threads: Vec::new(),
            }),
            ..TimelinePage::default()
        })
    }

    /// A newest or older page of an unscoped conversation's view.
    async fn newest_or_older(
        &self,
        channel: &ChannelId,
        conversation: &str,
        request: &TimelineRequest,
        cursor: Option<Cursor>,
        limit: usize,
    ) -> Result<TimelinePage, ChatError> {
        match request.view {
            TimelineView::Main => {
                let page = self
                    .main_raw(channel, conversation, request, cursor.as_ref(), limit)
                    .await?;
                let messages = self.messages(channel, &page.raws).await;
                let counted = self.sticky_summaries(channel, conversation);
                Ok(TimelinePage {
                    messages,
                    has_threads: !counted.is_empty(),
                    counted_threads: Some(counted),
                    has_more: page.has_more,
                    next_before: page.next_before,
                    ..TimelinePage::default()
                })
            }
            TimelineView::Flat => {
                self.flat(channel, conversation, request, cursor.as_ref(), limit)
                    .await
            }
            TimelineView::Threads => {
                self.thread_list(channel, conversation, request, cursor.as_ref(), limit)
                    .await
            }
            TimelineView::Thread => {
                let thread = thread_ts(request.thread_id.as_deref().unwrap_or_default())?;
                let root = self.thread_root(conversation, &thread).await?;
                self.note_thread_roots(conversation, std::iter::once(&root));
                let page = self
                    .thread_raw(
                        channel,
                        conversation,
                        &thread,
                        request,
                        cursor.as_ref(),
                        limit,
                    )
                    .await?;
                let summary = self.summary(channel, &root).await;
                Ok(TimelinePage {
                    messages: self.messages(channel, &page.raws).await,
                    counted_threads: Some(vec![summary.clone()]),
                    thread: Some(summary),
                    has_threads: true,
                    has_more: page.has_more,
                    next_before: page.next_before,
                    ..TimelinePage::default()
                })
            }
        }
    }

    /// A channel narrowed to one thread: its Main is the whole thread, and it has no children.
    async fn scoped_timeline(
        &self,
        channel: &ChannelId,
        conversation: &str,
        scope: &str,
        request: &TimelineRequest,
        cursor: Option<Cursor>,
        limit: usize,
    ) -> Result<TimelinePage, ChatError> {
        if request
            .thread_id
            .as_deref()
            .is_some_and(|thread| thread != scope)
        {
            return Err(refused(
                "that thread does not belong to the configured channel",
            ));
        }
        let root = self.thread_root(conversation, scope).await?;
        let summary = self.summary(channel, &root).await;
        if request.view == TimelineView::Threads {
            return Ok(TimelinePage {
                thread: Some(summary),
                // No child threads is a counted fact here, not an unknown
                // (`#3470`): the scope stands beside it in `thread`.
                counted_threads: Some(Vec::new()),
                ..TimelinePage::default()
            });
        }
        let page = self
            .thread_raw(
                channel,
                conversation,
                scope,
                request,
                cursor.as_ref(),
                limit,
            )
            .await?;
        Ok(TimelinePage {
            messages: self.messages(channel, &page.raws).await,
            thread: Some(summary),
            has_threads: false,
            counted_threads: Some(Vec::new()),
            has_more: page.has_more,
            next_before: page.next_before,
            ..TimelinePage::default()
        })
    }

    /// One backward page of a conversation's own timeline.
    async fn main_raw(
        &self,
        channel: &ChannelId,
        conversation: &str,
        request: &TimelineRequest,
        cursor: Option<&Cursor>,
        limit: usize,
    ) -> Result<RawPage, ChatError> {
        let before = cursor.map(Cursor::instant).transpose()?;
        let run = self.history_newest(conversation, before, limit + 1).await?;
        let mut raws = run.real;
        let overflow = raws.len() > limit;
        // Before the overflow goes, for the forward read's reason.
        self.note_thread_roots(conversation, raws.iter().filter(|raw| raw.is_thread_root()));
        if overflow {
            raws.drain(..raws.len() - limit);
        }
        // On its page budget the walk stopped short, not at the end: continue from where it
        // stopped, which is at or before the oldest message returned.
        let boundary = if overflow {
            raws.first().map(|raw| raw.micros)
        } else {
            run.exhausted_at
        };
        let next_before = boundary
            .map(|micros| self.cursor(channel, request, ids::micros_ts(micros)))
            .transpose()?;
        Ok(RawPage {
            raws,
            has_more: next_before.is_some(),
            next_before,
        })
    }

    /// One backward page of one thread, root included on its oldest page.
    async fn thread_raw(
        &self,
        channel: &ChannelId,
        conversation: &str,
        thread: &str,
        request: &TimelineRequest,
        cursor: Option<&Cursor>,
        limit: usize,
    ) -> Result<RawPage, ChatError> {
        let before = cursor.map(Cursor::instant).transpose()?;
        let mut raws = self
            .replies_newest_before(conversation, thread, before, limit + 1)
            .await?;
        let has_more = raws.len() > limit;
        if has_more {
            raws.drain(..raws.len() - limit);
        }
        self.check_flat_against_thread(conversation, thread, &raws);
        let next_before = if has_more {
            Some(self.cursor(channel, request, raws[0].ts.clone())?)
        } else {
            None
        };
        Ok(RawPage {
            raws,
            has_more,
            next_before,
        })
    }

    pub(super) fn cursor(
        &self,
        channel: &ChannelId,
        request: &TimelineRequest,
        boundary: String,
    ) -> Result<String, ChatError> {
        Cursor {
            channel: channel.0.clone(),
            view: request.view,
            thread_id: request.thread_id.clone(),
            boundary,
        }
        .encode()
    }

    /// The Main page plus the replies of every thread rooted on it (`#603 server-side-search`):
    /// Slack's history lists top-level messages only, and each thread's replies are a read of
    /// their own, so a thread the server's own copy holds whole as its root describes it is taken
    /// from there ([`crate::held_replies`]) and named in the page's `held`, and every other is read
    /// upstream, at most four at once.
    async fn flat(
        &self,
        channel: &ChannelId,
        conversation: &str,
        request: &TimelineRequest,
        cursor: Option<&Cursor>,
        limit: usize,
    ) -> Result<TimelinePage, ChatError> {
        let page = self
            .main_raw(channel, conversation, request, cursor, limit)
            .await?;
        let mut roots: Vec<&Raw> = page
            .raws
            .iter()
            .filter(|raw| raw.is_thread_root())
            .collect();
        roots.sort_by_key(|root| std::cmp::Reverse(root.activity_micros()));
        let source = crate::held_replies::current();
        // `#611 timeline-read-failures`. A thread whose replies cannot be read is left out, not the
        // whole page failed; after a rate limit no further thread of this read is asked for; and at
        // most `FLAT_UPSTREAM_THREADS` threads that cost a call are read — fewer for the page's
        // background reads (`flat_upstream_cap`, `#1682 slack-rate-limit-budget`).
        let upstream_cap = flat_upstream_cap(ReadReason::current());
        let stopped = std::sync::atomic::AtomicBool::new(false);
        let costly = std::sync::atomic::AtomicUsize::new(0);
        // `#2433`: threads not begun because the read's time budget ran out (`budget::within`).
        let out_of_time = std::sync::atomic::AtomicUsize::new(0);
        let reads: Vec<_> = roots
            .iter()
            .map(|root| {
                let source = source.clone();
                let (stopped, costly, out_of_time) = (&stopped, &costly, &out_of_time);
                async move {
                    // A thread longer than an upstream read brings is read upstream too, so that
                    // All holds the same newest replies of it whichever way they come.
                    let says = (root.reply_count() <= FLAT_MAX_REPLIES as u64)
                        .then(|| root_says(root))
                        .flatten();
                    if let (Some(source), Some(says)) = (source, says) {
                        if let Some(held) = source.whole(channel, &says).await {
                            return Replies::Held(held);
                        }
                    }
                    let ordering = std::sync::atomic::Ordering::SeqCst;
                    // A root parsed from Slack always converts; without an id there is
                    // nothing to name as owed, and the shortfall counts it anonymously.
                    let counted = CountedRoot::of(root);
                    if !self.flat_free(conversation, root) {
                        // Past the budget a costly thread is owed, not begun: every thread already
                        // being read still runs to its answer and is kept (`#2433`).
                        if super::budget::past_deadline(tokio::time::Instant::now()) {
                            out_of_time.fetch_add(1, ordering);
                            return Replies::Skipped(counted);
                        }
                        if stopped.load(ordering) || costly.fetch_add(1, ordering) >= upstream_cap {
                            return Replies::Skipped(counted);
                        }
                    }
                    match self.flat_replies(conversation, root).await {
                        Ok(read) => Replies::Upstream(counted, root.reply_count(), read),
                        Err(error) => {
                            if matches!(error.cause(), ChatError::RateLimited(_)) {
                                stopped.store(true, ordering);
                            }
                            Replies::Failed(counted, error)
                        }
                    }
                }
            })
            .collect();
        let replies: Vec<Replies> = stream::iter(reads).buffered(4).collect().await;
        let mut raws = page.raws;
        let mut held = Vec::new();
        let mut owed_threads = Vec::new();
        // The notice's counts with the threads behind them (`#3470`). A
        // thread the copy held whole is in neither list: it's only offered
        // where its root counts no more than the cap, and all of it came.
        let mut shortfall = crate::threads::FlatShortfall {
            cap: FLAT_MAX_REPLIES,
            ..crate::threads::FlatShortfall::default()
        };
        let (mut skipped, mut failed) = (0_usize, 0_usize);
        let mut upstream = 0_usize;
        let mut failure = None;
        for read in replies {
            match read {
                Replies::Held(messages) => held.extend(messages),
                Replies::Upstream(counted, count, read) => {
                    upstream += 1;
                    if count > FLAT_MAX_REPLIES as u64 {
                        match counted.thread {
                            Some(thread) => shortfall.long.push(thread),
                            None => shortfall.long_anonymous += 1,
                        }
                    }
                    raws.extend(read);
                }
                Replies::Skipped(counted) => {
                    skipped += 1;
                    match counted.thread {
                        Some(thread) => shortfall.unread.push(thread),
                        None => shortfall.unread_anonymous += 1,
                    }
                    owed_threads.extend(counted.root_id);
                }
                Replies::Failed(counted, error) => {
                    failed += 1;
                    match counted.thread {
                        Some(thread) => shortfall.unread.push(thread),
                        None => shortfall.unread_anonymous += 1,
                    }
                    owed_threads.extend(counted.root_id);
                    failure.get_or_insert(error);
                }
            }
        }
        if let Some(error) = &failure {
            // Counts only: which threads, never what they say.
            tracing::warn!(
                conversation,
                failed,
                skipped,
                %error,
                "a Slack All read left some threads' replies out: they could not be read"
            );
        }
        let out_of_time = out_of_time.into_inner();
        if out_of_time > 0 {
            // Counts only. `#2433`: the read answers with what it has; the owed threads are
            // read again on the refresh schedule (`#2278`).
            tracing::info!(
                conversation,
                read = upstream,
                owed = skipped + failed,
                out_of_time,
                "a Slack All read reached its time budget; it answers with the threads it read and \
                 owes the rest to the next read"
            );
        }
        raws.sort_by_key(|raw| raw.micros);
        raws.dedup_by_key(|raw| raw.micros);
        let mut messages = self.messages(channel, &raws).await;
        let read: std::collections::HashSet<MessageId> =
            messages.iter().map(|message| message.id.clone()).collect();
        held.retain(|message| !read.contains(&message.id));
        let held_ids: Vec<MessageId> = held.iter().map(|message| message.id.clone()).collect();
        messages.extend(held);
        // Every Slack message id is its own `ts` in microseconds, so ids sort as times do.
        messages.sort_by_key(|message| {
            ids::ts_from_message_id(&message.id).and_then(|ts| ids::ts_micros(&ts))
        });
        let counted = self.sticky_summaries(channel, conversation);
        Ok(TimelinePage {
            messages,
            has_threads: !counted.is_empty(),
            counted_threads: Some(counted),
            has_more: page.has_more,
            next_before: page.next_before,
            // The shortfall's own sentence, so the words and the evidence
            // can't disagree about what was counted (`#3470`).
            notice: shortfall.notice(),
            flat_shortfall: Some(shortfall),
            held: held_ids,
            owed_threads,
            ..TimelinePage::default()
        })
    }

    /// Whether one All read can answer `root`'s thread from what it remembers, at no call: its
    /// root says what it said when its replies were last read in full, within the reconcile period
    /// (`flat_replies`). `#611 timeline-read-failures`.
    fn flat_free(&self, conversation: &str, root: &Raw) -> bool {
        self.remembered_flat(&(conversation.to_owned(), root.ts.clone()))
            .is_some_and(|held| {
                held.latest_reply == root.activity_micros()
                    && held.reply_count == root.reply_count()
            })
    }

    /// [`crate::chat::ChatClient::fetch_recent`], without the provider label: the newest `limit`
    /// messages of `channel`, thread replies included. `#307 slack-reply-live`.
    ///
    /// The conversation's newest `limit` messages from history, as before, and the replies Flat
    /// holds ([`Self::flat_replies`]) for the threads rooted on them whose latest reply falls inside
    /// that stretch, at most [`RECENT_MAX_THREADS`] of them, the most recently active first, merged
    /// and cut to the newest `limit`. A thread whose latest reply is older than the oldest message
    /// read has no reply in the window and costs nothing; one whose root has not changed since Flat
    /// last read it costs no call either, one with new replies one call, and one Flat holds nothing
    /// for is read in full, as a Flat read does. So the window the voice tools and `/messages` read
    /// sees a thread reply as Flat does: posted ones at once, an edit within [`FLAT_RECONCILE`].
    ///
    /// A thread rooted before the stretch read is not looked at, so its newest replies are not in
    /// the window: as in Flat, the newest messages are those of the threads that start in it. A
    /// thread whose replies cannot be read is left out of this answer rather than failing it,
    /// which is what every read answered before replies were read for it. A channel narrowed to
    /// one thread is that thread's newest messages, root and replies.
    pub(super) async fn recent(
        &self,
        channel: &ChannelId,
        limit: u16,
    ) -> Result<Vec<Message>, ChatError> {
        let target = Self::channel_ref(channel)?;
        if target.thread_ts.is_some() {
            return self.read_page(channel, limit, None, None).await;
        }
        let conversation = target.conversation.as_str();
        let want = usize::from(limit.max(1));
        let run = self.history_newest(conversation, None, want).await?;
        let mut raws = run.real;
        self.note_thread_roots(conversation, raws.iter().filter(|raw| raw.is_thread_root()));
        // How far back the window reaches: to its oldest message when it is full, to where a walk
        // that ran out of pages stopped, and otherwise to the beginning of the conversation.
        let reach = if raws.len() >= want {
            raws.first().map_or(i64::MIN, |raw| raw.micros)
        } else {
            run.exhausted_at.unwrap_or(i64::MIN)
        };
        let mut roots: Vec<&Raw> = raws
            .iter()
            .filter(|raw| raw.is_thread_root() && raw.activity_micros() >= reach)
            .collect();
        roots.sort_by_key(|root| std::cmp::Reverse(root.activity_micros()));
        let reads: Vec<_> =
            roots
                .iter()
                .take(RECENT_MAX_THREADS)
                .map(|root| async move {
                    (root.ts.clone(), self.flat_replies(conversation, root).await)
                })
                .collect();
        let replies: Vec<(String, Result<Vec<Raw>, ChatError>)> =
            stream::iter(reads).buffered(4).collect().await;
        for (root, read) in replies {
            match read {
                Ok(read) => raws.extend(read),
                Err(error) => tracing::warn!(
                    conversation,
                    thread = %root,
                    %error,
                    "a Slack thread's replies were left out of the newest messages: they could not \
                     be read"
                ),
            }
        }
        raws.sort_by_key(|raw| raw.micros);
        raws.dedup_by_key(|raw| raw.micros);
        raws.drain(..raws.len().saturating_sub(want));
        Ok(self.messages(channel, &raws).await)
    }

    /// The newest replies of one thread on a Flat page, read only as far as they changed. `#282
    /// slack-flat-skip`, remote-ops audit W8.
    ///
    /// The Flat read has just fetched `root` from history, and a root reports its `reply_count`
    /// and `latest_reply`. So a thread whose root says what it said when its replies were last
    /// read has nothing new: the replies held are reused, at no call. A thread whose root names a
    /// newer latest reply ([`root_says_replies_after`], the rule a read of several threads after an
    /// instant reads a root by too) and a higher count is read forward from the newest reply held
    /// (`conversations.replies oldest=`), one call for up to a page of new replies, and kept only
    /// when exactly as many messages came back as the count grew by, every one of them a real
    /// reply, the last at the latest the root names. Every message newer than the newest held is
    /// new, so when the count grew by exactly that many, nothing older was deleted: a deletion
    /// lowers the count, and so would need more new messages than came back to hide. That holds
    /// only because system events are counted too (`replies_all_after`): one posted alongside a
    /// real reply, while an older reply was deleted, would otherwise make up the difference.
    /// Anything else reads the thread's newest replies in full, as every Flat read
    /// used to: a count that fell or did not add up (a deletion), more new replies than a Flat page
    /// shows of a thread, a thread never read, or one last read in full [`FLAT_RECONCILE`] ago or
    /// longer. A full read is held only when it agrees with the root: see the comment at the end.
    /// So a root that names no `latest_reply` is read in full on every Flat read, as it was before
    /// any of this, and so is a thread too long to count in one window (more than
    /// [`super::history::MAX_WINDOW_PAGES`] pages of replies); the saving depends on the server
    /// reporting `latest_reply`, and on the thread being short enough to count.
    ///
    /// An edit to a reply changes nothing on its root, so Flat shows it when that period runs out;
    /// the thread view, which reads the thread itself, shows it at once, and once it has, the next
    /// Flat read reads that thread in full (`check_flat_against_thread`). A Flat read of a thread
    /// that was already under way then, which may have read the thread before the edit, holds
    /// nothing it read, and so for a Flat read under way when another Flat read of the thread
    /// finishes: whichever finishes last, it cannot put back a copy older than an edit the other
    /// has already shown (`settle_flat`). The reconcile period is counted from the instant the
    /// full read began, so an edit made at any moment reaches Flat within one period of it.
    ///
    /// What a count cannot show is left to the reconcile: two lags in the server's replies feed
    /// that cancel out, a deletion it still lists and a new reply, not the newest, it does not yet
    /// show, leave the count and the latest reply as the root reports them.
    async fn flat_replies(&self, conversation: &str, root: &Raw) -> Result<Vec<Raw>, ChatError> {
        // Before anything is read or recalled: what this call holds can be no newer than this.
        let began = std::time::Instant::now();
        let key = (conversation.to_owned(), root.ts.clone());
        let latest = root.activity_micros();
        let count = root.reply_count();
        if let Some(held) = self.remembered_flat(&key) {
            if held.latest_reply == latest && held.reply_count == count {
                return Ok(held.replies);
            }
            let grew = usize::try_from(count.saturating_sub(held.reply_count))
                .ok()
                .filter(|grew| {
                    (1..=FLAT_MAX_REPLIES).contains(grew)
                        && root_says_replies_after(root, held.latest_reply) == Some(true)
                });
            if let Some(grew) = grew {
                let fresh = self
                    .replies_all_after(conversation, &root.ts, held.latest_reply, grew)
                    .await?
                    .filter(|fresh| {
                        fresh.len() == grew
                            && fresh.iter().all(Raw::is_real)
                            && fresh.last().is_some_and(|raw| raw.micros == latest)
                    });
                if let Some(fresh) = fresh {
                    let mut replies = held.replies;
                    replies.extend(fresh);
                    replies.sort_by_key(|raw| raw.micros);
                    replies.dedup_by_key(|raw| raw.micros);
                    replies.drain(..replies.len().saturating_sub(FLAT_MAX_REPLIES));
                    let hold = FlatThread {
                        latest_reply: latest,
                        reply_count: count,
                        replies: replies.clone(),
                        full_at: held.full_at,
                    };
                    self.settle_flat(key, &replies, Some(hold), began);
                    return Ok(replies);
                }
            }
        }
        let (mut replies, whole) = self
            .replies_newest_counted(conversation, &root.ts, FLAT_MAX_REPLIES)
            .await?;
        replies.retain(|raw| raw.micros != root.micros);
        // Held only when the read agrees with the root this Flat read fetched: it ends at the
        // latest reply the root names, and the whole thread, counted from the same calls, holds
        // exactly as many replies as the root counts. Counting the whole thread rather than the
        // newest FLAT_MAX_REPLIES kept makes the count mean as much for a thread of eighty
        // replies as for one of eight. A feed that lagged the root leaves a reply out, or still
        // lists one the root no longer counts; a reply posted after history was read, and perhaps
        // deleted before the next read, ends past the root's latest. A root that names no latest
        // reply is never held, since its `latest` is the root itself and the root is not among
        // `replies`: its count alone, which one reply deleted and another added leave unchanged,
        // is never trusted. Nor is a thread that could not be counted (`replies_newest_counted`:
        // too long to read in one window, or a walk resumed past a run of system events, which
        // may have returned nothing at all), or one whose count includes replies that are not
        // kept, system events in the thread. Each is read in full again on the next Flat read,
        // as before W8: no saving for it, and nothing stale.
        let agrees = replies.last().is_some_and(|raw| raw.micros == latest) && whole == Some(count);
        let hold = agrees.then(|| FlatThread {
            latest_reply: latest,
            reply_count: count,
            replies: replies.clone(),
            full_at: began,
        });
        self.settle_flat(key, &replies, hold, began);
        Ok(replies)
    }

    /// Forget the replies a Flat read holds for `thread` when a read of the thread itself shows
    /// them otherwise, so the next Flat read reads that thread in full and shows what the thread
    /// view just showed: an edited reply above all, which changes nothing on its root. Costs no
    /// call. `#282 slack-flat-skip`, remote-ops audit W8 review.
    ///
    /// `raws` is one gap-free stretch of the thread, root included when it reached that far, and
    /// what is held is another. Only where the two overlap are they compared, message by message
    /// as Slack sent them, so a thread view of the newest replies says nothing about older ones,
    /// and a reply newer than what is held is left to the root's count.
    ///
    /// Every such read is also noted as finished, whatever it found, so that a Flat read of the
    /// thread already under way, which may have read it before an edit this read shows, holds
    /// nothing (`settle_flat`). Nothing else could tell: such a Flat read may have nothing held to
    /// compare with yet, or be about to put back the very replies this drops.
    pub(super) fn check_flat_against_thread(&self, conversation: &str, thread: &str, raws: &[Raw]) {
        let key = (conversation.to_owned(), thread.to_owned());
        let mut memory = self
            .flat_memory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        memory.note_finished(&key, std::time::Instant::now());
        let read: Vec<&Raw> = raws.iter().filter(|raw| raw.ts != thread).collect();
        if memory
            .threads
            .get(&key)
            .is_some_and(|entry| !agree_where_they_overlap(&entry.replies, &read))
        {
            memory.threads.remove(&key);
        }
    }

    /// The replies held for a thread, unless they were read in full a reconcile period ago.
    fn remembered_flat(&self, key: &(String, String)) -> Option<FlatThread> {
        self.flat_memory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .threads
            .get(key)
            .filter(|held| held.full_at.elapsed() < self.flat_reconcile)
            .cloned()
    }

    /// Settle what one Flat read of a thread leaves held for the next: `hold`, what it read, when
    /// that agrees with its root, else nothing. `read` is what it returns, and `began` when it
    /// began, before it recalled or read anything. `#282 slack-flat-skip`, remote-ops audit W8
    /// review.
    ///
    /// `hold` is stored only when no read of the thread finished after `began`, another Flat read
    /// or the thread view. Then everything this read fetched was fetched after every reply any
    /// finished read showed, and for a forward read, the replies it built on were held when it
    /// recalled them and nothing has replaced them since. Stored, it drops what a reconcile would
    /// reread anyway and, past [`FLAT_REMEMBERED_MAX`] threads, the one read in full longest ago.
    ///
    /// Otherwise nothing the client sees orders the two reads: one that began first may have read
    /// the thread last, held back by a rate limit, say, and an answer that arrives last may have
    /// been read first. So `hold` is not stored, and what is held is dropped too unless it agrees
    /// with `read` wherever the two overlap, since it may be older than what this read returns:
    /// the next Flat read then reads the thread in full. Two reads that read a thread alike, as
    /// overlapping polls usually do, keep their saving. A read that does not agree with its
    /// root drops what is held either way, as it always has.
    ///
    /// Either way the read is noted as finished, so that a read still under way that began before
    /// now can neither put its copy back over what this one left nor fill the place it emptied.
    /// The note, the check and the change happen under one lock, as do the note and the drop in
    /// `check_flat_against_thread`, so none of them interleave.
    fn settle_flat(
        &self,
        key: (String, String),
        read: &[Raw],
        hold: Option<FlatThread>,
        began: std::time::Instant,
    ) {
        let mut memory = self
            .flat_memory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let finished = memory.finished_at(&key);
        memory.note_finished(&key, std::time::Instant::now());
        let held = &mut memory.threads;
        match hold {
            Some(thread) if finished.is_none_or(|at| at < began) => {
                held.retain(|_, entry| entry.full_at.elapsed() < self.flat_reconcile);
                while held.len() >= FLAT_REMEMBERED_MAX && !held.contains_key(&key) {
                    let Some(oldest) = held
                        .iter()
                        .min_by_key(|(_, entry)| entry.full_at)
                        .map(|(key, _)| key.clone())
                    else {
                        break;
                    };
                    held.remove(&oldest);
                }
                held.insert(key, thread);
            }
            Some(_) => {
                let read: Vec<&Raw> = read.iter().collect();
                if held
                    .get(&key)
                    .is_some_and(|entry| !agree_where_they_overlap(&entry.replies, &read))
                {
                    held.remove(&key);
                }
            }
            None => {
                held.remove(&key);
            }
        }
    }

    /// Thread roots with replies, from a bounded scan of recent history, by latest activity.
    async fn thread_list(
        &self,
        channel: &ChannelId,
        conversation: &str,
        request: &TimelineRequest,
        cursor: Option<&Cursor>,
        limit: usize,
    ) -> Result<TimelinePage, ChatError> {
        let boundary = cursor.map(Cursor::activity).transpose()?;
        let ThreadScan {
            mut roots,
            scanned,
            complete,
            ..
        } = match cursor
            .is_some()
            .then(|| self.kept_thread_scan(conversation))
            .flatten()
        {
            Some(scan) => scan,
            None => {
                let scan = self.scan_threads(conversation).await?;
                self.keep_thread_scan(conversation, &scan);
                scan
            }
        };
        self.note_thread_roots(conversation, roots.iter());
        let has_threads = !roots.is_empty();
        // The scan whole, before the cursor and the limit below cut it to
        // a page (`#3470`): `has_threads` is the scan's, and a sole hidden
        // thread past the limit has to be in the evidence for a recount to
        // know the bool rested on it. Not the sticky memory, which may
        // hold older threads this scan didn't reach and didn't count.
        let scanned_roots = roots.clone();
        let key = |raw: &Raw| (raw.activity_micros(), raw.micros);
        roots.retain(|raw| boundary.is_none_or(|boundary| key(raw) < boundary));
        let has_more = roots.len() > limit;
        if has_more {
            roots.drain(..roots.len() - limit);
        }
        let next_before = if has_more {
            let (activity, root) = key(&roots[0]);
            Some(self.cursor(channel, request, format!("{activity}:{root}"))?)
        } else {
            None
        };
        let mut threads = Vec::with_capacity(roots.len());
        for root in &roots {
            threads.push(self.summary(channel, root).await);
        }
        Ok(TimelinePage {
            threads,
            has_threads,
            counted_threads: Some(self.counted_summaries(channel, &scanned_roots)),
            has_more,
            next_before,
            notice: (!complete).then(|| {
                format!(
                    "Threads are found among the newest {scanned} messages of this conversation; \
                     older threads are not listed."
                )
            }),
            ..TimelinePage::default()
        })
    }

    /// The thread list's scan of `conversation`, when one was made within [`THREAD_SCAN_KEEP`].
    fn kept_thread_scan(&self, conversation: &str) -> Option<ThreadScan> {
        self.thread_scans
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(conversation)
            .filter(|scan| scan.at.elapsed() < THREAD_SCAN_KEEP)
            .cloned()
    }

    fn keep_thread_scan(&self, conversation: &str, scan: &ThreadScan) {
        let mut scans = self
            .thread_scans
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        scans.retain(|_, kept| kept.at.elapsed() < THREAD_SCAN_KEEP);
        // A post since the scan began may be missing from it.
        if self
            .thread_scan_epoch
            .load(std::sync::atomic::Ordering::SeqCst)
            == scan.epoch
        {
            scans.insert(conversation.to_owned(), scan.clone());
        }
    }

    /// Forget the thread list's scan of `conversation`: this client has just posted into it.
    pub(super) fn forget_thread_scan(&self, conversation: &str) {
        let mut scans = self
            .thread_scans
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.thread_scan_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        scans.remove(conversation);
    }

    /// Thread roots with replies among a conversation's newest history, oldest activity first,
    /// each once, from at most [`THREAD_SCAN_PAGES`] pages.
    async fn scan_threads(&self, conversation: &str) -> Result<ThreadScan, ChatError> {
        let at = Instant::now();
        let epoch = self
            .thread_scan_epoch
            .load(std::sync::atomic::Ordering::SeqCst);
        let mut roots: Vec<Raw> = Vec::new();
        let mut scanned = 0_usize;
        let mut complete = false;
        let mut page_cursor: Option<String> = None;
        for _ in 0..THREAD_SCAN_PAGES {
            let page = self
                .page(
                    Feed::History(conversation),
                    None,
                    None,
                    false,
                    SCAN_PAGE_LIMIT,
                    page_cursor.as_deref(),
                )
                .await?;
            scanned += page.raws.len();
            roots.extend(
                page.raws
                    .into_iter()
                    .filter(|raw| raw.is_real() && raw.is_thread_root()),
            );
            if !page.has_more {
                complete = true;
                break;
            }
            if page.next_cursor == page_cursor {
                return Err(shape("a paging cursor did not advance"));
            }
            page_cursor = page.next_cursor;
        }
        roots.sort_by_key(|raw| (raw.activity_micros(), raw.micros));
        roots.dedup_by_key(|raw| raw.micros);
        Ok(ThreadScan {
            at,
            epoch,
            roots,
            scanned,
            complete,
        })
    }

    /// The root of `thread` in `conversation`, which also proves the thread is there.
    ///
    /// Slack answers `thread_not_found` (HTTP 404 here) for a thread that is not in the
    /// conversation. A `ts` that names a reply is refused: a thread is identified by its root.
    pub(super) async fn thread_root(
        &self,
        conversation: &str,
        thread: &str,
    ) -> Result<Raw, ChatError> {
        let page = self
            .page(
                Feed::Replies(conversation, thread),
                None,
                None,
                false,
                1,
                None,
            )
            .await?;
        let root = page
            .raws
            .into_iter()
            .next()
            .ok_or_else(|| ChatError::Status {
                status: 404,
                body: "conversations.replies answered with no root message".to_owned(),
            })?;
        if root.ts != thread {
            return Err(refused(
                "that ts is not the root of a thread in the configured channel",
            ));
        }
        Ok(root)
    }

    pub(super) async fn summary(&self, channel: &ChannelId, root: &Raw) -> ThreadSummary {
        let message = self
            .messages(channel, std::slice::from_ref(root))
            .await
            .into_iter()
            .next();
        Self::summary_of(root, message)
    }

    /// The threads a page counted, as summaries of `roots` (`#3470`).
    ///
    /// Roots convert from what the client already holds
    /// ([`HttpSlackClient::remembered_messages`]), so evidence costs no
    /// provider call however many threads a scan or the sticky memory
    /// names. A root that won't convert — no author of any kind, or an
    /// instant this server can't hold an id for — still names its thread,
    /// with no root and the neutral title [`title`] gives it (a shared
    /// file's name where the root said nothing at all), never a title
    /// derived from words the summary withholds.
    pub(super) fn counted_summaries(
        &self,
        channel: &ChannelId,
        roots: &[Raw],
    ) -> Vec<ThreadSummary> {
        roots
            .iter()
            .zip(self.remembered_messages(channel, roots))
            .map(|(root, message)| Self::summary_of(root, message))
            .collect()
    }

    /// What `conversation`'s sticky `has_threads` was counted from: every
    /// root this client has seen there (`#3470`).
    pub(super) fn sticky_summaries(
        &self,
        channel: &ChannelId,
        conversation: &str,
    ) -> Vec<ThreadSummary> {
        let roots = self.thread_roots(conversation);
        self.counted_summaries(channel, &roots)
    }

    fn summary_of(root: &Raw, message: Option<Message>) -> ThreadSummary {
        ThreadSummary {
            class: message
                .as_ref()
                .and_then(|root_message| root_message.thread.as_ref())
                .and_then(|thread| thread.class.clone()),
            system: None,
            hue: None,
            id: root.ts.clone(),
            title: title(root, message.as_ref()),
            root: message,
            reply_count: Some(root.reply_count()),
            reply_count_exact: true,
            updated_at: rfc3339(root.activity_micros()),
            display_name: None,
            summary: None,
            unread_count: None,
            unread_exact: false,
            last_reply_at: None,
            last_reply_author: None,
            last_reply_author_id: None,
            last_reply_excerpt: None,
            participants: Vec::new(),
            participants_more: 0,
            pinned: None,
            root_done: None,
            replies_done: None,
            binding: None,
        }
    }

    /// [`crate::chat::ChatClient::post_message`], without the provider label.
    ///
    /// Slack has no reply pointer: its only reply is a thread reply. So `reply_to` on a whole
    /// conversation posts into that message's thread — starting one when it has none — and a
    /// channel narrowed to one thread always posts into that thread.
    ///
    /// A post, with the read that places it, goes ahead of every other request (`#699
    /// vt-send-priority`, [`super::budget`]).
    pub(super) async fn post(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
        key: Option<&str>,
        raw: bool,
    ) -> Result<Message, ChatError> {
        let _in_flight = self.write_in_flight();
        ReadReason::Write
            .scope(async {
                let target = Self::channel_ref(channel)?;
                let conversation = target.conversation.as_str();
                let thread = match (&target.thread_ts, reply_to) {
                    (Some(scope), _) => Some(scope.clone()),
                    (None, Some(id)) => Some(self.reply_thread(conversation, id).await?),
                    (None, None) => None,
                };
                self.post_raw(
                    channel,
                    conversation,
                    content,
                    thread.as_deref(),
                    reply_to,
                    key,
                    raw,
                )
                .await
            })
            .await
    }

    /// [`crate::chat::ChatClient::post_message_top_level_keyed`], without the provider label
    /// (`#1052 post-to-main`): no `thread_ts` is sent, even on a channel narrowed to one
    /// thread, so the post lands on the conversation itself and starts its own thread.
    /// `reply_to` travels only in the post's metadata, as `thread_post` already carries it,
    /// and no read places it first: the answered message may live in a thread, where
    /// [`Self::reply_thread`] would refuse it as a destination, which is exactly the post
    /// this one is not.
    pub(super) async fn post_top_level(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
        key: Option<&str>,
        raw: bool,
    ) -> Result<Message, ChatError> {
        let _in_flight = self.write_in_flight();
        ReadReason::Write
            .scope(async {
                let target = Self::channel_ref(channel)?;
                self.post_raw(
                    channel,
                    target.conversation.as_str(),
                    content,
                    None,
                    reply_to,
                    key,
                    raw,
                )
                .await
            })
            .await
    }

    /// The thread a reply to `id` belongs in: its own, or the one it roots.
    async fn reply_thread(&self, conversation: &str, id: &MessageId) -> Result<String, ChatError> {
        let micros = cursor_micros(id)?;
        let page = self
            .page(
                Feed::History(conversation),
                Some(micros),
                Some(micros),
                true,
                1,
                None,
            )
            .await?;
        let target = page
            .raws
            .into_iter()
            .find(|raw| raw.micros == micros)
            .ok_or_else(|| {
                refused(
                    "that message is not in this conversation's own timeline; if it is a thread \
                     reply, reply in its thread instead",
                )
            })?;
        Ok(target.thread_ts().unwrap_or(target.ts))
    }

    #[allow(clippy::too_many_arguments)]
    async fn post_raw(
        &self,
        channel: &ChannelId,
        conversation: &str,
        content: &str,
        thread: Option<&str>,
        reply_to: Option<&MessageId>,
        key: Option<&str>,
        raw: bool,
    ) -> Result<Message, ChatError> {
        if content.trim().is_empty() {
            return Err(refused("message content is empty"));
        }
        // Measured as Slack is sent it, escapes and all: Slack truncates past its ceiling rather
        // than refusing, and a bridge in front of it may refuse sooner. `#263
        // post-split-per-provider`; the reply path has already cut a long post to fit.
        if let Some(refusal) = self.post_limit.refusal(content) {
            return Err(ChatError::Refused(refusal));
        }
        let mut params = vec![
            ("channel", conversation.to_owned()),
            ("text", super::mrkdwn::escape_outgoing(content)),
        ];
        if let Some(thread) = thread {
            params.push(("thread_ts", thread.to_owned()));
        }
        // The operation key, where the caller gave one, as message metadata: invisible in every
        // Slack client, and returned to reads that ask for it. `#465 replication-c6-op-key-marker`.
        // With it, for a reply, the message it answers, which Slack has no pointer for: kept in
        // Slack itself, so a read anywhere that returns metadata draws it as a reply. `#934
        // voice-page-reply-parent-arrow`.
        if let Some(metadata) = super::client::post_metadata(key, reply_to, raw) {
            params.push(("metadata", metadata));
        }
        let value = self.call("chat.postMessage", &params).await?;
        // What the thread list scanned of the conversation no longer holds this post.
        self.forget_thread_scan(conversation);
        if value.get("channel").and_then(Value::as_str) != Some(conversation) {
            return Err(shape("chat.postMessage answered for a different channel"));
        }
        let mut message = value
            .get("message")
            .filter(|message| message.is_object())
            .cloned()
            .ok_or_else(|| shape("chat.postMessage answer has no \"message\" object"))?;
        if message.get("ts").is_none() {
            message["ts"] = value.get("ts").cloned().unwrap_or(Value::Null);
        }
        let raw = Raw::parse(message)?;
        if let Some(user) = raw.value.get("user").and_then(Value::as_str) {
            self.learn_self(user);
        }
        self.messages(channel, std::slice::from_ref(&raw))
            .await
            .into_iter()
            .next()
            .ok_or_else(|| shape("chat.postMessage answered with a message that has no author"))
    }

    /// [`crate::chat::ChatClient::post_in_thread`], without the provider label.
    ///
    /// The destination is the thread; `reply_to` names the message it answers in our metadata
    /// (`#934 voice-page-reply-parent-arrow`), as Slack has no pointer of its own.
    ///
    /// A post, with the read that proves its thread, goes ahead of every other request (`#699
    /// vt-send-priority`, [`super::budget`]).
    pub(super) async fn thread_post(
        &self,
        channel: &ChannelId,
        thread_id: &str,
        content: &str,
        reply_to: Option<&MessageId>,
        key: Option<&str>,
        raw: bool,
    ) -> Result<Message, ChatError> {
        let _in_flight = self.write_in_flight();
        ReadReason::Write
            .scope(async {
                let target = Self::channel_ref(channel)?;
                let thread = self.member_thread(&target, thread_id)?;
                // `#448 send-dedupe`. The second and third parts of a long post went in only after
                // a read of the thread their own first part had just started — a round trip each,
                // one after another, on a post the owner was already waiting seconds for. That
                // thread is proven there by the first part's own answer, and a thread a read has
                // just returned by that read (`note_known_root`, `#699 vt-send-priority`: the
                // read before a reply was 30 s of a 35 s send while Slack was limiting); any other
                // is read first, so a reply to a root removed meanwhile is still refused (`#315
                // removed-reply-target`).
                if !self.root_known(&target.conversation, &thread) {
                    self.thread_root(&target.conversation, &thread).await?;
                }
                self.post_raw(
                    channel,
                    &target.conversation,
                    content,
                    Some(&thread),
                    reply_to,
                    key,
                    raw,
                )
                .await
            })
            .await
    }

    /// Remember that `thread` in `conversation` is there: the thread the first part of a long post
    /// just went into or started, where the rest of it goes next, or a root a read just returned.
    pub(super) fn note_known_root(&self, conversation: &str, thread: &str) {
        self.note_known_roots(conversation, std::iter::once(thread));
    }

    /// [`Self::note_known_root`] for several roots of one conversation at once.
    pub(super) fn note_known_roots<'t>(
        &self,
        conversation: &str,
        threads: impl IntoIterator<Item = &'t str>,
    ) {
        let mut threads = threads.into_iter().peekable();
        if threads.peek().is_none() {
            return;
        }
        let mut roots = self
            .known_roots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        roots.retain(|_, at| now.duration_since(*at) < ROOTS_KEEP);
        for thread in threads {
            roots.insert((conversation.to_owned(), thread.to_owned()), now);
        }
    }

    /// Whether this client posted into `thread` in `conversation`, posted its root, or read it,
    /// within [`ROOTS_KEEP`].
    fn root_known(&self, conversation: &str, thread: &str) -> bool {
        self.known_roots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&(conversation.to_owned(), thread.to_owned()))
            .is_some_and(|at| at.elapsed() < ROOTS_KEEP)
    }

    /// [`crate::chat::ChatClient::fetch_thread_message`], without the provider label.
    pub(super) async fn thread_message(
        &self,
        channel: &ChannelId,
        thread_id: &str,
        message_id: &MessageId,
    ) -> Result<Message, ChatError> {
        let target = Self::channel_ref(channel)?;
        let thread = self.member_thread(&target, thread_id)?;
        let micros = cursor_micros(message_id)?;
        let page = self
            .page(
                Feed::Replies(&target.conversation, &thread),
                Some(micros),
                Some(micros),
                true,
                5,
                None,
            )
            .await?;
        let raw = page
            .raws
            .into_iter()
            .find(|raw| raw.micros == micros)
            .ok_or_else(|| ChatError::Status {
                status: 404,
                body: "conversations.replies has no such message in that thread".to_owned(),
            })?;
        if raw.ts != thread && raw.thread_ts().as_deref() != Some(thread.as_str()) {
            return Err(refused(
                "that message does not belong to the selected thread",
            ));
        }
        self.messages(channel, std::slice::from_ref(&raw))
            .await
            .into_iter()
            .next()
            .ok_or_else(|| shape("the message has no author"))
    }

    /// A caller's thread id, checked against a thread-scoped channel's own thread.
    pub(super) fn member_thread(
        &self,
        target: &ChannelRef,
        thread_id: &str,
    ) -> Result<String, ChatError> {
        let thread = thread_ts(thread_id)?;
        if target
            .thread_ts
            .as_deref()
            .is_some_and(|scope| scope != thread)
        {
            return Err(refused(
                "that thread does not belong to the configured channel",
            ));
        }
        Ok(thread)
    }

    /// [`crate::chat::ChatClient::register_channel`], without the provider label.
    pub(super) async fn register(
        &self,
        source: &str,
        _label: &str,
    ) -> Result<RegisteredChannel, ChatError> {
        if !self.channel_registration {
            return Err(refused(
                "channel registration is disabled; ask the deployment operator to enable it for this backend",
            ));
        }
        let (conversation, thread) = ids::parse_source(source).ok_or_else(|| {
            refused(
                "not a Slack conversation: paste a conversation id such as C0123ABCD, a link copied \
                 from Slack (https://<workspace>.slack.com/archives/…), or an app.slack.com/client link",
            )
        })?;
        let info = self
            .call("conversations.info", &[("channel", conversation.clone())])
            .await?;
        if info
            .get("channel")
            .and_then(|channel| channel.get("id"))
            .and_then(Value::as_str)
            != Some(conversation.as_str())
        {
            return Err(shape(
                "conversations.info answered for a different conversation",
            ));
        }
        if let Some(thread) = &thread {
            self.thread_root(&conversation, thread).await?;
        }
        Ok(RegisteredChannel {
            id: ChannelId(
                ChannelRef {
                    conversation,
                    thread_ts: thread,
                }
                .channel_id(),
            ),
            // Nothing upstream was created, so vibe-talk never issues a compensating removal.
            created: false,
            writable: self.registered_writable,
        })
    }

    /// [`crate::chat::ChatClient::discover_channels`], without the provider label.
    ///
    /// Local state only (`#3201 vibe-talk-directory-pending-first`): kept named
    /// pages, fresh or dated at any age, never upstream and never naming.
    /// Filtering by name can leave a Slack page with fewer matches than were
    /// asked for, so kept pages are walked to fill one answer, up to
    /// [`DISCOVERY_PAGES`]; a page not kept records its exact cursor (and the
    /// chain) for the refresh behind the answer and answers the held prefix
    /// `pending`, unless that cursor's behind failure is stored, which is the
    /// error, consumed so a retry re-queues it. The answer never exceeds the
    /// requested limit: when it fills part-way through a Slack page, the
    /// continuation records how far into that page it got.
    pub(super) async fn discover(
        &self,
        request: &DirectoryRequest,
    ) -> Result<DirectoryPage, ChatError> {
        if !self.channel_discovery {
            return Err(refused(
                "channel discovery is disabled for this backend; ask the deployment operator to enable it",
            ));
        }
        let mut position = match request.cursor.as_deref() {
            Some(raw) => URL_SAFE_NO_PAD
                .decode(raw)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<DirectoryCursor>(&bytes).ok())
                .ok_or_else(|| refused("invalid channel-directory cursor; start the list again"))?,
            None => DirectoryCursor {
                c: String::new(),
                o: 0,
            },
        };
        // Every name here is written `#name` (or `DM: …`); a search's own `#` is optional.
        let query = request
            .query
            .as_deref()
            .and_then(crate::directory::name_filter)
            .map(|query| query.to_lowercase());
        let limit = usize::from(request.limit.max(1));
        let mut entries = Vec::new();
        // The oldest stale page this answer rests on, for dating it.
        let mut stale_age: Option<std::time::Duration> = None;
        let dated = |stale_age: Option<std::time::Duration>| {
            stale_age.map(|age| {
                crate::ops::now_ms()
                    .saturating_sub(i64::try_from(age.as_millis()).unwrap_or(i64::MAX))
            })
        };
        for _ in 0..DISCOVERY_PAGES {
            let Some((page, age)) = self.directory_pages.get_kept(&position.c) else {
                if let Some(error) = self.directory_pages.take_failure(&position.c) {
                    return Err(error);
                }
                self.directory_pages.want(position.c.clone());
                self.directory_pages.want_walk();
                return Ok(DirectoryPage {
                    entries,
                    next_cursor: None,
                    truncated: false,
                    partial: true,
                    pending: true,
                    as_of_ms: dated(stale_age),
                });
            };
            if age >= self.directory_pages.keep() {
                self.directory_pages.want_walk();
                stale_age = Some(stale_age.map_or(age, |oldest| oldest.max(age)));
            }
            for (index, entry) in page.entries.iter().enumerate().skip(position.o) {
                let Some(entry) = entry else {
                    continue;
                };
                if query
                    .as_deref()
                    .is_some_and(|query| !entry.name.to_lowercase().contains(query))
                {
                    continue;
                }
                entries.push(entry.clone());
                if entries.len() == limit {
                    let resume = if index + 1 < page.entries.len() {
                        Some(DirectoryCursor {
                            c: position.c.clone(),
                            o: index + 1,
                        })
                    } else {
                        page.next.clone().map(|c| DirectoryCursor { c, o: 0 })
                    };
                    return Ok(DirectoryPage {
                        entries,
                        next_cursor: resume.map(|cursor| encode_directory(&cursor)).transpose()?,
                        truncated: false,
                        partial: false,
                        pending: false,
                        as_of_ms: dated(stale_age),
                    });
                }
            }
            match page.next {
                Some(c) if c != position.c => position = DirectoryCursor { c, o: 0 },
                // Validated behind, so a kept page cannot name itself; refusing
                // beats walking it for ever if one ever does.
                Some(_) => return Err(shape("a paging cursor did not advance")),
                None => {
                    return Ok(DirectoryPage {
                        entries,
                        next_cursor: None,
                        truncated: false,
                        partial: false,
                        pending: false,
                        as_of_ms: dated(stale_age),
                    });
                }
            }
        }
        Ok(DirectoryPage {
            entries,
            next_cursor: Some(encode_directory(&position)?),
            truncated: false,
            // The kept-page budget ran out with listing still behind the answer.
            partial: true,
            pending: false,
            as_of_ms: dated(stale_age),
        })
    }

    /// Fetch and name one listing page, behind an answer: validated, its
    /// cursor proven advancing, every entry named once (`#3201
    /// vibe-talk-directory-pending-first`). Naming degrades to ids and
    /// handles, never errors.
    async fn fetch_listing_page(&self, cursor: &str) -> Result<ListingPage, ChatError> {
        let mut params = vec![
            ("types", DISCOVERY_TYPES.to_owned()),
            ("limit", DISCOVERY_PAGE_LIMIT.to_string()),
            ("exclude_archived", "true".to_owned()),
        ];
        if !cursor.is_empty() {
            params.push(("cursor", cursor.to_owned()));
        }
        let value = self.call("users.conversations", &params).await?;
        let channels = value
            .get("channels")
            .and_then(Value::as_array)
            .ok_or_else(|| shape("users.conversations answer has no \"channels\" array"))?;
        let next = value
            .get("response_metadata")
            .and_then(|metadata| metadata.get("next_cursor"))
            .and_then(Value::as_str)
            .filter(|next| !next.is_empty())
            .map(str::to_owned);
        if next.as_deref() == Some(cursor) {
            return Err(shape("a paging cursor did not advance"));
        }
        // Named concurrently, applied in order, offsets preserved.
        let naming: Vec<_> = channels
            .iter()
            .map(|channel| self.directory_entry(channel))
            .collect();
        let entries = stream::iter(naming)
            .buffered(DIRECTORY_NAMING_CONCURRENCY)
            .collect()
            .await;
        Ok(ListingPage { entries, next })
    }

    /// The refresh behind a directory answer (`#3201
    /// vibe-talk-directory-pending-first`): the exact cursors reads recorded,
    /// newest first — load-bearing when a refetched chain no longer reaches an
    /// old gap cursor — then one chain walk if wanted, then whatever arrived
    /// meanwhile. Each page is filed the moment it lands, so a poller sees
    /// progress and a later failure loses nothing; a fetch error is stored by
    /// cursor and stops that chain, never re-wanting it (the next read does).
    pub(super) async fn refresh_directory_pages(&self) {
        if !self.directory_pages.claim_refresh() {
            return;
        }
        // A cursor that failed or landed this pass is not fetched again by
        // its chain (a ZERO keep is never fresh, yet just filed is just filed).
        let mut failed = std::collections::HashSet::new();
        let mut landed: std::collections::HashMap<String, ListingPage> =
            std::collections::HashMap::new();
        let mut pass_generation = self.directory_pages.generation();
        loop {
            // A forget mid-pass ends what this pass filed in memory too.
            if self.directory_pages.generation() != pass_generation {
                pass_generation = self.directory_pages.generation();
                landed.clear();
                failed.clear();
            }
            while let Some(cursor) = self.directory_pages.take_wanted() {
                if landed.contains_key(&cursor) || self.directory_pages.get(&cursor).is_some() {
                    self.directory_pages.done(&cursor);
                    continue;
                }
                let generation = self.directory_pages.generation();
                let result = self.fetch_listing_page(&cursor).await;
                match &result {
                    Ok(page) if self.directory_pages.generation() == generation => {
                        landed.insert(cursor.clone(), page.clone());
                    }
                    Ok(_) => {}
                    Err(_) => {
                        failed.insert(cursor.clone());
                    }
                }
                self.directory_pages.finish(&cursor, generation, result);
            }
            if self.directory_pages.generation() != pass_generation {
                pass_generation = self.directory_pages.generation();
                landed.clear();
                failed.clear();
            }
            if self.directory_pages.take_walk() {
                let mut cursor = String::new();
                for _ in 0..DIRECTORY_REFRESH_PAGES {
                    if failed.contains(&cursor) {
                        break;
                    }
                    let page = match landed
                        .get(&cursor)
                        .cloned()
                        .or_else(|| self.directory_pages.get(&cursor))
                    {
                        Some(fresh) => fresh,
                        None => {
                            self.directory_pages.begin(&cursor);
                            let generation = self.directory_pages.generation();
                            let result = self.fetch_listing_page(&cursor).await;
                            let fetched = result.as_ref().ok().cloned();
                            if let Some(page) = &fetched {
                                if self.directory_pages.generation() == generation {
                                    landed.insert(cursor.clone(), page.clone());
                                }
                            }
                            self.directory_pages.finish(&cursor, generation, result);
                            match fetched {
                                Some(page) if self.directory_pages.generation() == generation => {
                                    page
                                }
                                // A failure cannot advance the chain; a forget
                                // mid-fetch ends this walk (new work is picked
                                // up by the pass check below).
                                _ => break,
                            }
                        }
                    };
                    match page.next {
                        Some(next) => cursor = next,
                        None => break,
                    }
                }
            }
            if !self.directory_pages.refresh_done() {
                break;
            }
        }
    }

    /// One `users.conversations` entry as a directory entry; `None` when it has no usable id.
    async fn directory_entry(&self, channel: &Value) -> Option<DirectoryEntry> {
        let id = channel
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| ids::is_conversation_id(id))?;
        let flag = |key: &str| channel.get(key).and_then(Value::as_bool).unwrap_or(false);
        let name = channel
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty());
        let display = if flag("is_im") {
            let person = match channel.get("user").and_then(Value::as_str) {
                Some(user) => self
                    .user(user)
                    .await
                    .map_or_else(|| user.to_owned(), |(name, _)| name),
                None => id.to_owned(),
            };
            format!("DM: {person}")
        } else if flag("is_mpim") {
            // By the people in it, not by its handles. `#317 slack-group-dm-names`.
            self.group_name(id, name).await
        } else {
            format!("#{}", name.unwrap_or(id))
        };
        Some(DirectoryEntry {
            source: id.to_owned(),
            name: directory_name(&display),
            registered_channel_id: None,
        })
    }
}

fn encode_directory(cursor: &DirectoryCursor) -> Result<String, ChatError> {
    serde_json::to_vec(cursor)
        .map(|bytes| URL_SAFE_NO_PAD.encode(bytes))
        .map_err(|_| shape("could not encode the channel-directory continuation"))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::http::Uri;
    use axum::response::IntoResponse as _;
    use axum::{Json, Router};
    use serde_json::json;

    use super::{flat_upstream_cap, root_says_replies_after, Raw, FLAT_MAX_REPLIES};
    use crate::chat::ChatClient as _;
    use crate::model::ChannelId;
    use crate::slack::{HttpSlackClient, SlackConfig};
    use crate::threads::{TimelineRequest, TimelineView};

    fn root(fields: serde_json::Value) -> Raw {
        let mut value = json!({"type": "message", "ts": "1700000000.000100", "text": "root"});
        for (key, field) in fields.as_object().expect("fields") {
            value[key] = field.clone();
        }
        Raw::parse(value).expect("a root")
    }

    /// The one rule both Slack skip-lists read a root by (`#282 slack-flat-skip`, `#287
    /// bulk-reads`): a root that names its latest reply says whether one came after an instant; one
    /// with no replies says none did; one that counts replies but names no latest says nothing.
    #[test]
    fn a_root_says_whether_a_reply_came_after_an_instant_only_when_it_names_its_latest() {
        let named = root(json!({"reply_count": 2, "latest_reply": "1700000060.000000"}));
        assert_eq!(
            root_says_replies_after(&named, 1_700_000_059_999_999),
            Some(true)
        );
        assert_eq!(
            root_says_replies_after(&named, 1_700_000_060_000_000),
            Some(false)
        );
        let empty = root(json!({}));
        assert_eq!(root_says_replies_after(&empty, 0), Some(false));
        let unnamed = root(json!({"reply_count": 3}));
        assert_eq!(root_says_replies_after(&unnamed, i64::MAX), None);
        let blank = root(json!({"reply_count": 3, "latest_reply": ""}));
        assert_eq!(root_says_replies_after(&blank, i64::MAX), None);
    }

    /// `#1682 slack-rate-limit-budget`: a page-poll Flat read fans out to fewer
    /// costly threads than a read a person is waiting on; the threads it skips
    /// are picked up by the next poll, once the ones it read cost nothing.
    #[test]
    fn a_page_poll_flat_read_fans_out_to_fewer_threads_than_a_person_s_read() {
        use super::{FLAT_PAGE_UPSTREAM_THREADS, FLAT_UPSTREAM_THREADS};
        use crate::read_reason::ReadReason;
        assert_eq!(
            flat_upstream_cap(ReadReason::Poll),
            FLAT_PAGE_UPSTREAM_THREADS
        );
        assert_eq!(
            flat_upstream_cap(ReadReason::Side),
            FLAT_PAGE_UPSTREAM_THREADS
        );
        assert_eq!(
            flat_upstream_cap(ReadReason::Refresh),
            super::FLAT_REFRESH_UPSTREAM_THREADS
        );
        for reason in [
            ReadReason::Enter,
            ReadReason::Live,
            ReadReason::Untagged,
            ReadReason::LivePoll,
            ReadReason::Relist,
        ] {
            assert_eq!(flat_upstream_cap(reason), FLAT_UPSTREAM_THREADS, "{reason}");
        }
    }

    /// Five roots, the most recently active of them longer than an All read
    /// brings, answered whole by history and one reply at a time by
    /// `conversations.replies`. Returns the client, the roots' `ts` oldest
    /// activity first, and the server to keep alive.
    async fn five_threads() -> (HttpSlackClient, Vec<String>, tokio::task::JoinHandle<()>) {
        let roots: Vec<serde_json::Value> = (0..5_i64)
            .map(|i| {
                let ts = format!("{}.000100", 1_700_000_000 + i * 10);
                json!({"type":"message","ts":ts,"thread_ts":ts,"user":"UADA00001",
                    "user_profile":{"display_name":"Ada"},
                    "text":format!("root {i}"),
                    "reply_count":if i == 4 { 80 } else { 1 },
                    "latest_reply":format!("{}.000200", 1_700_001_000 + i * 10)})
            })
            .collect();
        let ids: Vec<String> = roots
            .iter()
            .map(|root| root["ts"].as_str().expect("ts").to_owned())
            .collect();
        let held = Arc::new(roots);
        let app = Router::new().fallback(move |uri: Uri, body: axum::body::Bytes| {
            let held = Arc::clone(&held);
            async move {
                let answer = if uri.path().ends_with("conversations.history") {
                    json!({"ok":true,"messages":held.iter().rev().collect::<Vec<_>>(),
                        "has_more":false})
                } else if uri.path().ends_with("conversations.replies") {
                    let body = String::from_utf8_lossy(&body);
                    let root = held
                        .iter()
                        .find(|root| {
                            body.split('&').any(|pair| {
                                pair == format!("ts={}", root["ts"].as_str().expect("ts"))
                            })
                        })
                        .expect("a thread this fake holds")
                        .clone();
                    let reply = json!({"type":"message","ts":root["latest_reply"],
                        "thread_ts":root["ts"],"user":"UREPLIER1",
                        "user_profile":{"display_name":"Replier"},"text":"a reply"});
                    json!({"ok":true,"messages":[root, reply],"has_more":false})
                } else {
                    json!({"ok":false,"error":"unknown_method"})
                };
                Json(answer).into_response()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("server");
        });
        let client = HttpSlackClient::new(&SlackConfig {
            provider_name: "Slack".to_owned(),
            api_base: format!("http://{address}/api/"),
            token: crate::config::Secret::new("test-token"),
            owner_user_id: None,
            request_timeout_seconds: 5,
            channel_registration: false,
            registered_channels_writable: false,
            channel_discovery: false,
            upstream_clear: false,
            max_post_chars: None,
            max_post_bytes: None,
            workspace_url: None,
        })
        .expect("client");
        (client, ids, server)
    }

    /// `#3470`: every Slack page names what its count rested on. The list
    /// names its whole scan past the limit, a Main page holding one row
    /// names every root the client remembers, and an All notice comes with
    /// the long and unread threads behind its sentence.
    #[tokio::test]
    async fn slack_pages_name_the_threads_they_counted() {
        use crate::read_reason::ReadReason;

        let (client, ids, _server) = five_threads().await;
        let channel = ChannelId("C0123ABCD".to_owned());
        let read = |view, limit| {
            let (client, channel) = (&client, &channel);
            async move {
                client
                    .fetch_timeline(
                        channel,
                        &TimelineRequest {
                            view,
                            limit,
                            ..TimelineRequest::default()
                        },
                    )
                    .await
            }
        };
        let counted = |page: &crate::threads::TimelinePage| {
            page.counted_threads
                .as_deref()
                .expect("evidence")
                .iter()
                .map(|thread| thread.id.clone())
                .collect::<Vec<_>>()
        };

        let list = read(TimelineView::Threads, 2).await.expect("the list");
        assert_eq!(list.threads.len(), 2, "the limit cut the list itself");
        assert_eq!(counted(&list), ids, "the scan whole, past the limit");
        assert_eq!(
            list.counted_threads.as_deref().expect("evidence")[0]
                .root
                .as_ref()
                .map(|root| root.content.as_str()),
            Some("root 0"),
            "a root carries its words, which is where its title lives"
        );

        let main = read(TimelineView::Main, 1).await.expect("Main");
        assert_eq!(main.messages.len(), 1);
        assert!(main.has_threads);
        assert_eq!(
            counted(&main),
            ids,
            "the sticky bool names every root behind it, not the page's one row"
        );

        // A page poll reads three threads that cost a call, so the two least
        // recently active go unread and the long one is among those read.
        let flat = ReadReason::Poll
            .scope(read(TimelineView::Flat, 10))
            .await
            .expect("All");
        assert_eq!(counted(&flat), ids);
        let shortfall = flat.flat_shortfall.as_ref().expect("the shortfall");
        assert_eq!(shortfall.cap, FLAT_MAX_REPLIES);
        assert_eq!(shortfall.long, [ids[4].clone()]);
        assert_eq!(
            shortfall.unread,
            [ids[1].clone(), ids[0].clone()],
            "the threads the costly bound left, most recently active first"
        );
        assert_eq!(
            (shortfall.long_anonymous, shortfall.unread_anonymous),
            (0, 0)
        );
        assert_eq!(flat.owed_threads.len(), 2);
        assert_eq!(
            flat.notice.as_deref(),
            Some(
                "Some threads' replies are not in All: 1 thread here has more than 50 \
                 replies, and All brings the newest 50 of each; 2 threads here were not \
                 read just now; open a thread to read all of it."
            ),
            "the sentence and the evidence count the same threads"
        );
        assert_eq!(shortfall.notice(), flat.notice);
    }
}
