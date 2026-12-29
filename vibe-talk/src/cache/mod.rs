//! The message cache: a disposable on-disk copy of channel messages. `#208 persistent-cache`.
//!
//! **Filled, and served from only on request** (milestones `cache-fill` and `cache-serve`,
//! `#384 cache-serve`). A server opens a cache only when its configuration's `[message_cache]`
//! table says `enabled = true` and the owner has not turned it off ([`lifecycle`]); reads are
//! answered from it only when the table also says `serve = true`, and then only the reads and
//! by the rule of [`shadow`]. The cache sits behind the server's one [`Sink`], which fills it from:
//!
//! - what write-scope and server-owned reads see. The read sites offer it under a [`FillGrant`],
//!   which a read-scope caller never has ([`grant`]), and each read claims only what it proves
//!   ([`observe`]);
//! - every change the live feed publishes, and every message the server posts.
//!
//! The sink fills a channel only while it is on the server's list, and sweeps away every channel
//! that is not. It fills a provider only once that provider's own client has said which account it
//! is, and the file agrees. When a provider refuses to let the server read a channel, a thread or
//! anything at all, the sink stops trusting what it holds of it at once, and erases that once the
//! refusal is confirmed ([`access`]). The store's summaries follow what the cache learns
//! ([`orphans`]). The owner's switch, the purge and every erase of the whole file are in
//! [`lifecycle`] and [`marker`].
//!
//! With `serve` off (the default), nothing reads the cache back to answer anyone: what a
//! caller is answered is exactly what it was before the cache existed, and each read serving
//! could answer is shadowed instead ([`shadow`]). With it on, a write-scope newest timeline
//! page or newest window the shadow's rule serves is answered from the cache at once and
//! refreshed upstream in the background; the refresh is compared with what was served and
//! corrects it by live event. Either way, what the cache answers or would have answered is
//! counted in memory beside the upstream answer, and reported in diagnostics. For operators,
//! see the README's section "The message cache".
//!
//! # A separate file, never tables in the store
//!
//! The cache is its own SQLite file beside the durable store, and is never `ATTACH`ed to it: the
//! store has no busy timeout, so a cache connection reading it would make the store's own writes
//! fail. It is disposable: erasing it loses nothing that cannot be read from the provider again,
//! and every erase is a whole-file or whole-channel operation (see [`MessageCache::erase_file`]).
//! Summaries are never in it.
//!
//! # One writer, a sequencer, and readers that check before they serve
//!
//! - Every write is an [`Observation`] offered with a [`Stamp`] taken when its upstream read
//!   STARTED. One thread applies them in the order they were offered: [`MessageCache::offer`]
//!   takes the sequencer, numbers the offer and queues it while holding it, so queue order is
//!   sequence order and the applied sequence is always contiguous.
//! - The queue is bounded by BYTES (32 MB), not by count. An offer that does not fit is dropped,
//!   counted, and marks its channel suspect ([`MessageCache::mark_suspect`]); no producer ever
//!   waits on the cache. An offer queued whose write then fails is left out just as surely, and
//!   the writer records it as a drop the same way. What a drop leaves in doubt is kept in the
//!   file, per channel (written again, once the file takes writes, if that write failed too), and
//!   lifted row by row and head by head as reads that began after it see them again.
//! - The writer commits after about 25 ms of work, or at once when a reader raises the flush flag.
//!   A read that must be current notes the sequence, raises the flag and waits (the barrier).
//! - Readers use two read-only connections. Each re-checks the file generation and the channel's
//!   epoch AFTER its SQL and before handing anything back, so a row read before an erase is never
//!   served after it.
//! - Anything that can take long — the rows of an erased channel, the age and revalidation pass,
//!   eviction, rebuilding the index text, compacting and merging the index, checkpoints — is
//!   background work the writer does in steps of about 25 ms BETWEEN batches. A batch is
//!   published to barrier waiters as soon as it commits, never after an unrelated erase or an
//!   eviction finishes. An erase itself is logical at once: the writer detaches the channel's
//!   rows from its name in one short transaction, so no read can reach them, and deletes them in
//!   later steps.
//!
//! # Calling it from async code
//!
//! Every read ([`MessageCache::newest`] and the rest), [`MessageCache::open`],
//! [`MessageCache::erase_file`] and [`MessageCache::quiesce_blocking`] block the calling thread:
//! a read on SQLite, a file erase on the writer's acknowledgement (up to a minute) and on reads in
//! flight. Call them from `tokio::task::spawn_blocking`, never directly on a runtime worker.
//! [`MessageCache::offer`] never blocks, and [`MessageCache::barrier`] is the async form of the
//! barrier. A read's closure must not do slow work outside SQL: a file erase waits for it.
//!
//! # What can never be written
//!
//! A row for a channel the current route snapshot does not list, a row older than the age limit,
//! coverage below it, an observation whose stamp is older than an erase, and anything at all that a
//! read-scope caller saw: such a caller is never given a stamp to write with, because every fill
//! begins at the [`Sink`] under a [`FillGrant`] and a read-scope caller has none ([`grant`]).
//! A deletion ([`Observation::removes_only`]) is the one observation applied to a channel off the
//! snapshot, and then only to messages the file already holds of it; and the one applied although
//! its read began before an erase of one scope of its channel, whose other scopes keep their rows
//! (anything else such a read saw is recorded as left out, [`MessageCache::mark_suspect`]).
//!
//! Nor does a listing claim an instant whose row it carried and the file does not hold because a
//! tombstone made after the read began held it back: that tombstone may be the cache's own, an
//! erase of another scope the message belongs to, and the message still listed here upstream.
//!
//! # What the durable store must follow
//!
//! Summaries are never in the cache: they stay in the store, keyed by the text they summarise.
//! The cache is where the server learns that such text changed, so once a transaction that
//! deleted a message because it was deleted upstream, replaced a message's text, or erased a
//! channel has COMMITTED, the writer sends a [`WriterEvent`] to whoever subscribed
//! ([`MessageCache::subscribe_events`]), through a bounded queue it never waits on: a full one
//! drops the event and counts it. Rows the cache itself let go of — aged out, evicted, or erased
//! with the whole file — send nothing: they say nothing about the message.
//!
//! # Privacy
//!
//! `secure_delete` on every connection, FTS5 `secure-delete` from creation and on at every commit,
//! no `INSERT OR`-style replacing writes anywhere (a source test enforces it), the write-ahead log
//! truncated after every deletion, and a deleted message leaves only a [tombstone](rows) of ids
//! and times. Logs carry SQLite result codes and counts, never text, ids or hashes.
//!
//! A message deleted upstream, or edited, leaves the full-text index in place, at once. Deleting
//! a row in place rewrites the index page of every trigram it holds, about five milliseconds and
//! hundreds of kilobytes of log a row (measured), so a BULK deletion (a large erase or age pass,
//! eviction, a rebuild of the index text) deletes by marker instead, about a tenth of a
//! millisecond a row, with `secure-delete` switched off and back on inside its own transaction.
//! Until a compaction has rewritten the index, the deleted rows' entries stay in its old pages,
//! unreachable from any query; the compaction is owed in the file from the moment the markers
//! are written, runs in steps between batches, and is over only when FTS5's own structure record
//! says its merge has taken in every segment that existed when it began. A crash before then
//! leaves it owed, and the next open runs it.
//!
//! # Files and threads
//!
//! The writer, a checkpointer that copies the log back into the database concurrently (the
//! writer's commits never checkpoint), and two readers, each with its own connection.

pub mod access;
pub mod around;
pub mod arrivals;
pub mod below;
mod checkpoint;
pub mod coverage;
pub mod file;
pub mod grant;
mod held;
pub mod layout;
pub mod lifecycle;
pub mod marker;
pub mod merge;
pub mod observe;
pub mod orphans;
mod reader;
pub mod rows;
pub mod schema;
pub mod search;
pub mod search_text;
pub mod shadow;
pub mod sink;
pub mod stats;
mod structure;
mod writer;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

pub use file::default_path;
pub use grant::{FillGrant, ServerFill};
pub use layout::{LayoutAnswer, LayoutRead, LayoutSteps, LayoutView};
pub use rows::{CachedMessage, ChanKey, Incoming, Scope};
pub use search_text::{PlainText, Rendered, SearchTextSource};
pub use sink::{
    Fill, HeldShadow, PendingServe, ReadStart, RefreshClaim, RefreshKey, ServeOutcome,
    ServedAnswer, Shadowed, Sink,
};

use crate::classification::Excluded;
use crate::model::{ChannelId, Message, MessageId};

/// The most bytes of queued observations the writer's queue holds before offers are dropped.
pub const QUEUE_BYTES: usize = 32 * 1024 * 1024;
/// How long the writer works before it commits a batch.
pub const BATCH: Duration = Duration::from_millis(25);
/// How long a deleted message's tombstone is kept, so a read that started before the deletion
/// cannot bring it back.
pub const TOMBSTONE_KEEP_MS: i64 = 7 * DAY_MS;
/// A row neither revalidated by an edit-and-delete-aware read nor observed for this long is
/// deleted, whatever else holds: "erased within a week" whatever the refill budget allows.
pub const REVALIDATE_WITHIN_MS: i64 = 7 * DAY_MS;
/// The most rows one eviction step deletes. Steps are bounded by [`STEP`] as well.
pub const DELETE_CHUNK: usize = 1_000;
/// How long one background step of the writer works before it commits and serves the queue.
pub const STEP: Duration = Duration::from_millis(25);
/// How long a file erase lets in-flight reads finish before it interrupts their statements, and
/// how often it interrupts again while one is still running.
pub const ERASE_GRACE: Duration = Duration::from_millis(200);

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// Milliseconds since the Unix epoch, by the system clock.
#[must_use]
pub fn wall_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Local time, as the cache reads it. Injectable so tests can move a week in a line.
pub trait Clock: Send + Sync {
    /// Milliseconds since the Unix epoch.
    fn now_ms(&self) -> i64;
}

/// How many held messages carry each label (`#1825`, `#2279`): hashtag slugs and plain names
/// apart, as [`crate::model::Message::labels`] and [`crate::model::Message::plain_labels`] are.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LabelTally {
    /// Hashtag slug → messages carrying it, typed or menu-added.
    pub hashtags: std::collections::BTreeMap<String, usize>,
    /// Plain name → messages carrying it.
    pub plain: std::collections::BTreeMap<String, usize>,
}

/// One mentionable person the cache knows (`#2870 vibe-talk-mention-people-read`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MentionPerson {
    /// The account a mention names.
    pub id: String,
    /// Its display name at its most recent activity. UNTRUSTED.
    pub name: String,
    /// The provider flagged it a bot where it spoke; a silent person's mark is unknown.
    pub bot: bool,
    /// When it last spoke or was mentioned, provider milliseconds.
    pub last_active_ms: i64,
}

/// The most people one mention-people answer carries (`#2870`).
pub const MENTION_PEOPLE_MAX: usize = 500;

/// The system clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        wall_ms()
    }
}

/// Why a cache could not be opened, or an operation on it failed.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CacheError {
    /// The linked SQLite lacks something the cache needs. The server runs without a cache.
    #[error("the message cache is unavailable: {0}")]
    Unavailable(String),
    /// The file at the path is not one this server made. It is left exactly as it is.
    #[error("the message cache refuses its file: {0}")]
    Foreign(String),
    /// Another open holds the path.
    #[error("{0}")]
    Locked(String),
    /// The directory or file cannot be made private, or created.
    #[error("{0}")]
    Filesystem(String),
    /// SQLite failed; the text is a result code, never a message.
    #[error("the message cache failed: {0}")]
    Sqlite(String),
}

/// The bounds a cache enforces on write, by eviction, and in its hourly pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Oldest message kept, in days.
    pub max_days: u16,
    /// Per-channel age limits by channel id, overriding `max_days`.
    pub channel_days: HashMap<String, u16>,
    /// Ceiling on the database plus `-wal` and `-shm`, in bytes.
    pub max_bytes: u64,
}

impl Limits {
    /// The bounds `[message_cache]` sets.
    #[must_use]
    pub fn from_config(config: &crate::config::MessageCacheConfig) -> Self {
        Self {
            max_days: config.max_days,
            channel_days: config
                .channels
                .iter()
                .map(|limit| (limit.id.0.clone(), limit.max_days))
                .collect(),
            max_bytes: u64::from(config.max_megabytes) * 1024 * 1024,
        }
    }

    /// The age cutoff for one channel at `now_ms`: rows created before it are neither written
    /// nor kept.
    #[must_use]
    pub fn cutoff_ms(&self, channel_id: &str, now_ms: i64) -> i64 {
        let days = self
            .channel_days
            .get(channel_id)
            .copied()
            .unwrap_or(self.max_days);
        now_ms.saturating_sub(i64::from(days) * DAY_MS)
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self::from_config(&crate::config::MessageCacheConfig::default())
    }
}

/// Everything [`MessageCache::open`] needs.
/// What backs a cache: a file, or a shared-cache in-memory database that
/// dies with the process (`#2846 serve-off-upstream-first`).
#[derive(Clone, Debug)]
pub enum Backing {
    /// A cache file at this path.
    File(PathBuf),
    /// A shared-cache in-memory database, forgotten at restart.
    Memory,
}

/// Where a cache is opened, and under what bounds.
pub struct CacheOptions {
    /// What backs the cache (`#2846 serve-off-upstream-first`).
    pub backing: Backing,
    /// The cache file (the nominal path of a memory backing).
    pub path: PathBuf,
    /// The durable store's file, which the cache must never be.
    pub store_path: Option<PathBuf>,
    /// The bounds to enforce.
    pub limits: Limits,
    /// How bodies are rendered for the index.
    pub search_text: Arc<dyn SearchTextSource>,
    /// Local time.
    pub clock: Arc<dyn Clock>,
}

impl CacheOptions {
    /// Options for `path` with the default bounds, the plain-text index and the system clock.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        Self {
            backing: Backing::File(path.clone()),
            path,
            store_path: None,
            limits: Limits::default(),
            search_text: Arc::new(PlainText),
            clock: Arc::new(SystemClock),
        }
    }

    /// Options for an in-memory cache with the default bounds (`#2846`).
    #[must_use]
    pub fn memory() -> Self {
        Self {
            backing: Backing::Memory,
            path: PathBuf::from("message-cache-memory"),
            store_path: None,
            limits: Limits::default(),
            search_text: Arc::new(PlainText),
            clock: Arc::new(SystemClock),
        }
    }
}

impl std::fmt::Debug for CacheOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CacheOptions")
            .field("path", &self.path)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

/// The channels and providers that may hold rows: the route snapshot the writer gates on, and
/// the allowlist [`MessageCache::retain_only`] sweeps to. Hidden channels are not in it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RouteSnapshot {
    channels: HashSet<ChanKey>,
    providers: HashSet<String>,
}

impl RouteSnapshot {
    /// A snapshot of exactly these channels, and these configured provider keys.
    #[must_use]
    pub fn new(
        channels: impl IntoIterator<Item = ChanKey>,
        providers: impl IntoIterator<Item = String>,
    ) -> Self {
        let channels: HashSet<ChanKey> = channels.into_iter().collect();
        let mut providers: HashSet<String> = providers.into_iter().collect();
        providers.extend(channels.iter().map(|c| c.provider_key.clone()));
        Self {
            channels,
            providers,
        }
    }

    /// Whether a channel may hold rows.
    #[must_use]
    pub fn allows(&self, chan: &ChanKey) -> bool {
        self.channels.contains(chan)
    }

    /// Whether a provider key is configured.
    #[must_use]
    pub fn has_provider(&self, provider_key: &str) -> bool {
        self.providers.contains(provider_key)
    }
}

/// Where a write may land, captured when its upstream read started. The writer drops an
/// observation whose stamp is older than an erase of its file or channel.
///
/// An erase of one scope of the channel (a thread whose access is lost) is counted apart, because
/// the channel's other scopes keep their rows: an observation begun before it is dropped too, but
/// a deletion it carries is still applied to what is left, and anything else it carried is
/// recorded as left out ([`MessageCache::mark_suspect`]), as a full queue's drop is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    generation: u64,
    epoch: u64,
    scope_epoch: u64,
}

/// How an observation's stamp stands against the erases since its read began.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Currency {
    /// No erase of its file, its channel, its provider or any scope of its channel came after.
    Current,
    /// Only erases of single scopes of its channel came after: the channel's other scopes kept
    /// their rows.
    ScopeErased,
    /// Its file, its channel or its provider was erased after.
    Stale,
}

/// Where an exhaustive listing begins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListStart {
    /// The provider proved there is nothing older in the scope.
    ScopeStart,
    /// At this provider time, inclusive.
    At(i64),
}

/// Where an exhaustive listing ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListEnd {
    /// At the scope's newest end: the read was of the newest page.
    Newest,
    /// Before this provider time, exclusive.
    Before(i64),
}

/// A provider's proof that a listing holds every message of its scope over a span. "The read
/// came back short" is never one: providers drop rows a client cannot render.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Proof {
    /// Where the proven span begins.
    pub from: ListStart,
    /// Where it ends.
    pub until: ListEnd,
    /// Whether the source could not have omitted rows.
    pub complete: bool,
    /// Whether edits and deletions are reflected too, not only creations.
    pub full: bool,
    /// What kind of read it was.
    pub source: coverage::Source,
}

/// A read of one scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listing {
    /// The scope read.
    pub scope: Scope,
    /// What it returned.
    pub rows: Vec<Incoming>,
    /// Local time the read started; for a snapshot that says how old it is, the earlier of the
    /// two.
    pub observed_ms: i64,
    /// The provider's proof of exhaustion, when there is one. Without one, rows are only upserted.
    pub proof: Option<Proof>,
}

/// One thread record, from a thread list or derived from its messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadRecord {
    /// The opaque thread id.
    pub thread_id: String,
    /// Its root message, when known.
    pub root_id: Option<MessageId>,
    /// Replies, when the provider says.
    pub reply_count: Option<u64>,
    /// Whether that count is exact.
    pub reply_count_exact: bool,
    /// Provider time of the latest activity known.
    pub last_activity_ms: i64,
    /// The name the provider holds separately for this thread — a Discord
    /// forum thread's — where a summary's root couldn't explain it as a
    /// derived title (`#3470`, schema 8). On a record being written this
    /// is only half the claim, and [`Self::held_name_observed`] is the
    /// other half: `None` beside that flag says a summary proved no name
    /// stands apart from the root, while `None` without it is every
    /// record a reply derived, which never erases a name the file already
    /// holds because it never looked at one.
    pub held_name: Option<String>,
    /// Whether the observation behind this record actually answered the
    /// held-name question, so [`Self::held_name`] may replace what the
    /// file holds — clearing it included — and move the name's own
    /// freshness clock (`#3470`, schema 9).
    ///
    /// This is a fact about one observation rather than about the thread,
    /// so the file doesn't keep it and every read answers `false`. Only
    /// the read that held a summary and its root together can set it,
    /// which is the same reason that read is the only one that can tell a
    /// forum name from a title derived out of the root.
    pub held_name_observed: bool,
}

/// A transcript class the copy's own rows carry (`#3470`, schema 9): the
/// thread it names, the class itself, and the root the row that carried
/// it named, where that row named one a reader can take.
///
/// This is the evidence the resolver couldn't see before. Slack forms the
/// class from trace metadata at ingest and the writer keeps it in a row's
/// `extra`, but nothing indexed it, so a trace nobody had recorded yet
/// classed only on a read that happened to meet one of its rows — and the
/// counts beside that read had already been made. Without a store it never
/// healed at all, since nothing remembered the decision between reads and
/// layout holds no rows to be taught by. A partial expression index now
/// answers for the classed rows alone, so an ordinary channel pays
/// nothing for a resolve asking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CarriedTranscript {
    /// The thread the classed row names in its `extra`, rather than in its
    /// thread column: an unanswered trace root hasn't got a column yet,
    /// and it's exactly the row a column-only read would miss.
    pub thread_id: String,
    /// The class as the provider's metadata or the root's title formed it.
    pub class: crate::transcripts::ThreadClass,
    /// The root that row names — itself, where the row is the root, and
    /// the root its thread record points at otherwise. `None` where the
    /// record names no root a reader can take, which leaves the class
    /// standing and only the direct join missing.
    pub root_id: Option<MessageId>,
}

/// [`reader::classification_evidence`]'s answer, before the blocked scopes
/// have had their say: each candidate, held root and carried class carries
/// its home scope key.
pub(crate) struct RawClassificationEvidence {
    pub(crate) candidates: Vec<(CachedMessage, String)>,
    pub(crate) held_names: Vec<reader::HeldNameRow>,
    pub(crate) transcripts: Vec<(CarriedTranscript, String)>,
    pub(crate) joins: Vec<(String, MessageId)>,
}

/// Everything one channel's classification can learn from the copy
/// ([`MessageCache::classification_evidence`], `#3470`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CacheClassificationEvidence {
    /// Whole roots whose text might be the fixed weekly title, and then
    /// the whole roots whose text might be a transcript's. The weekly
    /// roots stand first so a system row lands before a transcript class
    /// for the same thread can be written, and a root both questions
    /// chose travels once.
    pub candidates: Vec<CachedMessage>,
    /// Thread records whose held name might be the weekly title, each with
    /// its root where the copy holds that root whole. The record names the
    /// root id either way, so a rootless summary still joins.
    pub held_names: Vec<(ThreadRecord, Option<CachedMessage>)>,
    /// The transcript classes whole rows carry in their own thread
    /// records, collapsed over the entries that repeat one. A trace root
    /// in Main and its entries in the thread scope still arrive as two of
    /// these, because each answers for its own home and a blocked thread
    /// scope shouldn't take the Main root nobody doubted with it.
    pub transcripts: Vec<CarriedTranscript>,
    /// The `(thread_id, root_id)` joins the records name for the candidates,
    /// the held names, the carried classes, and the threads the caller
    /// already knew, with the pairs the classed rows name directly beside
    /// them: an unanswered trace root has no record to join through, so
    /// its own row is the only thing that places it.
    pub joins: Vec<(String, MessageId)>,
}

/// The oldest cache schema the classification evidence reads whole
/// (`#3468`): schema 8, which added `thread.held_name` beside the two
/// joins a NULL `thread_id` needs.
///
/// That column is the binding one. Everything else the evidence asks for
/// is older — `channel.dropped_ms` is schema 2, the trigram index the
/// title candidates match against is schema 5's shape, and the carried
/// transcript classes read `extra`, which the file has always kept. Schema
/// 9 indexed those classes and gave the held name its own clock, and the
/// queries here name neither, so a schema 8 file answers the same classes
/// more slowly rather than answering wrongly. A reader that can't migrate
/// the file — the cache-only CLI opens it read-only — checks this before
/// it classes anything and says so, instead of degrading into a
/// classification that's quietly missing every forum name.
pub(crate) const CLASSIFICATION_SCHEMA: i64 = 8;

/// A held-name record as the summary a classifier judges, beside the root
/// id the record names (`#3468`). The title is the held name and nothing
/// else: titling from the root here is exactly the shape that couldn't
/// class a forum thread, and the guard in `definition_week_of_summary`
/// needs the name and the root together to tell a held name from a
/// derivation.
///
/// The sink and the offline evidence read both come through here, since
/// this isn't two policies: a second copy could class a forum thread
/// differently depending on which door read it.
fn held_name_summary(
    record: ThreadRecord,
    root: Option<CachedMessage>,
) -> Option<sink::HeldNameSummary> {
    let title = record.held_name.clone()?;
    let (root, root_ms) = match root {
        Some(root) => {
            let mut message = root.message;
            message.observed_ms = Some(root.observed_ms);
            (Some(message), root.created_ms)
        }
        None => (None, record.last_activity_ms),
    };
    Some(sink::HeldNameSummary {
        root_id: record.root_id.clone(),
        summary: crate::threads::ThreadSummary {
            class: None,
            system: None,
            id: record.thread_id,
            title,
            reply_count: record.reply_count,
            reply_count_exact: record.reply_count.is_some() && record.reply_count_exact,
            updated_at: crate::clock::iso_from_ms(record.last_activity_ms.max(root_ms)),
            root,
            display_name: None,
            summary: None,
            hue: None,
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
        },
    })
}

/// Everything `chan`'s classification can learn from a copy read straight
/// off one connection (`#3468`): [`reader::classification_evidence`] in
/// the sink's own shape, for a reader holding no [`MessageCache`].
///
/// The cache-only CLI is that reader, and reusing the server's evidence
/// is the point. Reading the store's rows alone would show a title-only
/// weekly thread nobody has recorded, miss a forum name whole, and
/// disagree with the server about a root whose thread column is still
/// NULL, which are exactly the disagreements a person comparing the two
/// searches would find first.
///
/// What it can't reuse is the blocked scopes. Those are this process's
/// doubt about a scope it's refilling, held in memory beside the file, so
/// a reader of the file alone takes every home as it stands — as the
/// cache commands already took the messages themselves. The caller owes
/// the schema check ([`CLASSIFICATION_SCHEMA`]) and a connection it may
/// only read from. A caller holding a transaction of its own keeps it:
/// the evidence joins that snapshot rather than opening one, which is
/// what lets a cache command class and list from the same moment.
///
/// # Errors
///
/// SQLite's own error, which the caller fails the command on rather than
/// classing from evidence it only partly got.
pub(crate) fn offline_classification_evidence(
    connection: &rusqlite::Connection,
    chan: &ChanKey,
    threads: &[String],
) -> rusqlite::Result<sink::ClassificationEvidence> {
    let raw = reader::classification_evidence(connection, chan, threads)?;
    Ok(sink::ClassificationEvidence {
        candidates: raw
            .candidates
            .into_iter()
            .map(|(row, _)| row.message)
            .collect(),
        held_names: raw
            .held_names
            .into_iter()
            .filter_map(|(record, root)| held_name_summary(record, root.map(|(root, _)| root)))
            .collect(),
        transcripts: raw
            .transcripts
            .into_iter()
            .map(|(carried, _)| carried)
            .collect(),
        joins: raw.joins,
    })
}

/// The replies one connection's file holds for each of `thread_ids`, in
/// one indexed read (`#3468`): [`reader::thread_facts`] for the reader
/// [`offline_classification_evidence`] serves, which re-derives surfacing
/// from the owner's held replies the way the server does. No scope is
/// blocked here, for that function's reason.
///
/// # Errors
///
/// SQLite's own error.
pub(crate) fn offline_thread_facts(
    connection: &rusqlite::Connection,
    chan: &ChanKey,
    thread_ids: &[String],
) -> rusqlite::Result<Vec<ThreadFact>> {
    reader::thread_facts(connection, chan, thread_ids)
}

/// What an around read of Slack's All may carry of one thread rooted in its stretch
/// ([`MessageCache::around_replies`]). `#2426 vibe-talk-sparse-loading-program`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AroundReplies {
    /// The copy holds no reply of the thread, and nothing counts one.
    None,
    /// The thread's newest replies, oldest first, proven every reply of it in their stretch.
    Proven(Vec<CachedMessage>),
    /// Replies the copy cannot prove whole: held with no listing behind them, a text a push
    /// brought, or a count no listing since accounts for. An around answer leaves them out.
    Unproven,
}

/// The replies this file holds for one thread, oldest first: what a serve-time thread summary
/// is counted from (`#1986 vibe-talk-one-page-complete-rows`, [`MessageCache::thread_facts`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadFact {
    /// The thread the replies belong to.
    pub thread_id: String,
    /// Every reply held for it, oldest first. Roots are not replies and are never here.
    pub replies: Vec<ThreadFactReply>,
}

/// One held reply in a [`ThreadFact`]: the least a serve-time summary counts from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadFactReply {
    /// The reply's id.
    pub id: MessageId,
    /// Who wrote it, as the provider reported them.
    pub author: String,
    /// That author's id.
    pub author_id: crate::model::UserId,
    /// Whether the provider flagged the author as a bot. The summary's unread count judges noise
    /// from these rows, and a bridge warning needs its author as well as its shape
    /// (`#3401 bridge-warnings-auto-read`), so the one path that dropped the author now carries
    /// it — the column was in the file all along.
    pub author_is_bot: bool,
    /// Whether the copy holds only a snippet of the text, which the count must not judge whole.
    pub content_partial: bool,
    /// When it was written, in Unix milliseconds (provider time).
    pub created_ms: i64,
    /// Its raw body. UNTRUSTED.
    pub content: String,
}

/// One held root pin (`#2812`): a human-authored top-level root whose first word is
/// `!@NAME`, as the bounded pin scan ([`MessageCache::bang_pins`]) found it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BangPin {
    /// The thread the pin opened.
    pub thread_id: String,
    /// The root message that pinned it.
    pub root_message_id: MessageId,
    /// The pinned agent's name.
    pub agent: String,
    /// When the root was written, Unix milliseconds (provider time).
    pub created_ms: i64,
    /// The id's numeric part: the same-millisecond tie-break.
    pub numeric_id: i64,
}

/// The most rows one pin scan examines (`#2812`): the scan is newest-first over
/// `message_by_time`, so the newest pins are found first; a superseder past the cap leaves
/// its card muted pinned (stale, never falsely live).
pub const MAX_PIN_SCAN_ROWS: usize = 2000;

/// A channel's thread list as the file holds it ([`MessageCache::thread_list`]). `#614
/// timeline-read-failures`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadList {
    /// The threads with the latest activity this view may list, newest first, each with its
    /// root: at most the asked limit whose root the file holds whole, plus every one whose root
    /// is a partial text, which the caller counts as unlisted rather than lists.
    pub threads: Vec<(ThreadRecord, CachedMessage)>,
    /// Whether the file holds a further thread this view could list past the limit. The list
    /// carries no cursor, so this is the only honest way it can say more remain (`#3470`).
    pub has_more: bool,
    /// When the latest read of Main's newest end the file records began, local time.
    pub main_checked_ms: Option<i64>,
}

/// One effectively pinned thread as the file holds it ([`MessageCache::pinned_threads`]).
/// `#2919 thread-picker-pinned-paging`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedThreadRow {
    /// The thread.
    pub thread_id: String,
    /// Its thread record, when the file holds one.
    pub record: Option<ThreadRecord>,
    /// Its root as the file holds it; `None` when the root is not held, or held only
    /// in part (a partial text is never handed out).
    pub root: Option<CachedMessage>,
    /// Latest activity the file can name for it, provider milliseconds: its record's,
    /// its held messages', else the pin's own time.
    pub activity_ms: i64,
    /// When the owner pinned it (an explicit record's time; a bang-bound default's
    /// root time), Unix milliseconds.
    pub pin_ms: i64,
}

/// One keyset page of a channel's effectively pinned threads, newest activity first
/// ([`MessageCache::pinned_threads`]). `#2919 thread-picker-pinned-paging`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PinnedThreads {
    /// The page's threads, newest activity first (id descending on a tie).
    pub rows: Vec<PinnedThreadRow>,
    /// How many effectively pinned threads the answer's set holds.
    pub total: u64,
    /// Whether an older page exists.
    pub has_more: bool,
    /// The keyset continuation for the older page, when one exists.
    pub next_before: Option<String>,
    /// Whether the set may be short of the truth (a bang scan cut short, a partial
    /// root, a blocked scope, a channel the file does not hold).
    pub complete: bool,
}

/// The most `!@` roots one pinned-threads read examines for bang-bound defaults
/// (`#2919`): the SQL prefilter bounds the scan to roots that can pin, and past this
/// many the answer says it may be short rather than silently omitting one.
pub const MAX_PINNED_BANG_CANDIDATES: usize = 4096;

/// Where the full-history walk of one channel stands: the `backfill` table's row
/// (`#595 cache-full-history`, schema 4). Times are local unless they say provider time.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Frontier {
    /// The provider's own continuation the walk reads next; `None` once it reached the beginning.
    pub cursor: Option<String>,
    /// Provider time of the oldest message the walk has proven.
    pub below_ms: i64,
    /// When the walk under way began.
    pub cycle_started_ms: i64,
    /// The channel's pages it has read.
    pub cycle_pages: i64,
    /// Its reads that proved nothing or were given up: a walk with any reaches the beginning
    /// without making the channel complete.
    pub cycle_gaps: i64,
    /// When the latest walk that reached the channel's beginning ended.
    pub complete_ms: Option<i64>,
    /// When that walk began.
    pub complete_started_ms: Option<i64>,
    /// How many of the channel's pages it read.
    pub complete_pages: Option<i64>,
    /// When this record was written.
    pub updated_ms: i64,
    /// Local time the walk last proved a page or thread page; `0` when none is recorded
    /// (a row written before schema 6).
    pub last_progress_ms: i64,
}

impl Frontier {
    /// The walk's last proven progress: `last_progress_ms`, or `updated_ms` for a record
    /// written before progress was kept apart.
    #[must_use]
    pub fn effective_progress_ms(&self) -> i64 {
        self.last_progress_ms.max(self.updated_ms)
    }
}

/// What the file holds of one channel. `#595 cache-full-history`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelStats {
    /// The channel.
    pub chan: ChanKey,
    /// Messages held.
    pub messages: u64,
    /// Bytes of their text, as stored.
    pub content_bytes: u64,
    /// Provider time of the oldest and newest held, when any is.
    pub oldest_ms: Option<i64>,
    /// See `oldest_ms`.
    pub newest_ms: Option<i64>,
}

/// A change from the live feed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Push {
    /// A message created or edited.
    Upsert {
        /// The message.
        message: Box<Incoming>,
        /// Whether it was an edit rather than a creation.
        update: bool,
        /// Whether the sender marked the body as possibly a snippet.
        partial: bool,
    },
    /// A message deleted.
    Delete {
        /// Its id.
        id: MessageId,
        /// Its creation time, when the feed says.
        created_ms: Option<i64>,
    },
}

/// Something a read or the feed saw, offered to the writer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Observation {
    /// A read of one scope, possibly exhaustive.
    Listing(Listing),
    /// Messages from a read that is not a listing of a scope: a delta, a posted message.
    Rows {
        /// The messages.
        rows: Vec<Incoming>,
        /// A scope they are listed in, beyond their home.
        scope: Option<Scope>,
        /// Local time the read started.
        observed_ms: i64,
    },
    /// Ids a complete delta reported deleted.
    Deleted {
        /// The ids.
        ids: Vec<MessageId>,
        /// Local time the read started.
        observed_ms: i64,
    },
    /// One live change, observed at `observed_ms` (local).
    Push {
        /// The change.
        push: Push,
        /// Local time it was published.
        observed_ms: i64,
    },
    /// Thread records.
    Threads {
        /// The records; one with a known count of zero replies is not a thread and is skipped.
        threads: Vec<ThreadRecord>,
        /// Local time the read started.
        observed_ms: i64,
    },
    /// Where the full-history walk of the channel now stands, offered after the reads it rests on
    /// so that it lands no earlier than they do, and under their stamp, so that an erase since
    /// they began drops it with them. Nothing an account could have read: times, a count and the
    /// provider's own continuation.
    Frontier(Frontier),
    /// The walk's last proven-page time (local), offered under the stamp of the read that
    /// proved it, as [`Observation::Frontier`] is: an erase since that read began drops it.
    Progress {
        /// Local time the walk last proved a page or thread page.
        ms: i64,
    },
}

impl Observation {
    /// Whether this only takes messages out: a pushed deletion, or the ids a complete delta
    /// reports deleted. It writes nothing a provider's account could have read, so it may be
    /// applied whatever is known of that account, and to a channel the route snapshot does not
    /// name, as far as the file already holds it.
    #[must_use]
    pub fn removes_only(&self) -> bool {
        matches!(
            self,
            Self::Deleted { .. }
                | Self::Push {
                    push: Push::Delete { .. },
                    ..
                }
        )
    }

    /// Roughly how many bytes this holds while queued: every string a message carries, derived
    /// ones included, because an [`Incoming`] built field by field may still hold them.
    fn estimated_bytes(&self) -> usize {
        fn row(incoming: &Incoming) -> usize {
            let m = &incoming.message;
            let thread = m.thread.as_ref().map_or(0, |t| {
                64 + t.id.len() + t.root_message_id.as_ref().map_or(0, |r| r.0.len())
            });
            let reactions = m.reactions.as_ref().map_or(0, |list| {
                list.iter()
                    .map(|r| 48 + r.emoji.len() + r.custom_id.as_ref().map_or(0, String::len))
                    .sum()
            });
            let heading = m.heading.as_ref().map_or(0, |h| {
                [&h.tag, &h.time, &h.title]
                    .iter()
                    .map(|part| part.as_ref().map_or(0, String::len))
                    .sum::<usize>()
                    + 64
            });
            256 + m.content.len() * 2
                + m.author.len()
                + m.author_id.0.len()
                + m.id.0.len()
                + m.channel_id.0.len()
                + m.timestamp.len()
                + m.spoken_time.len()
                + m.edited_timestamp.as_ref().map_or(0, String::len)
                + m.spoken_content.len()
                + m.content_html.len()
                + m.reply_to.as_ref().map_or(0, |r| r.0.len())
                + thread
                + reactions
                + heading
        }
        match self {
            Self::Listing(listing) => 128 + listing.rows.iter().map(row).sum::<usize>(),
            Self::Rows { rows, .. } => 128 + rows.iter().map(row).sum::<usize>(),
            Self::Deleted { ids, .. } => 128 + ids.iter().map(|id| 64 + id.0.len()).sum::<usize>(),
            Self::Push { push, .. } => match push {
                Push::Upsert { message, .. } => 128 + row(message),
                Push::Delete { id, .. } => 128 + id.0.len(),
            },
            Self::Threads { threads, .. } => 128 + threads.len() * 128,
            Self::Frontier(frontier) => 128 + frontier.cursor.as_ref().map_or(0, String::len),
            Self::Progress { .. } => 128,
        }
    }
}

/// Something the writer did that the durable store's summaries must follow, sent once the
/// transaction that did it has committed. See the module documentation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriterEvent {
    /// A message was deleted because it was deleted upstream (`live_hash` is `None`), or its text
    /// was replaced by newer text (`live_hash` is that text's [`crate::summarize::content_hash`]):
    /// a summary of any other text is of words the message no longer says.
    SummaryOrphan {
        /// The channel, by its own id: the store keys summaries without a provider.
        channel_id: ChannelId,
        /// The message.
        message_id: MessageId,
        /// The hash of the text the message says now, if it still exists.
        live_hash: Option<u64>,
    },
    /// A channel was erased from the file: swept off the route snapshot, or erased by name.
    ChannelErased {
        /// The channel, by its own id. The same id may still be listed under another provider.
        channel_id: ChannelId,
    },
}

/// The account a provider's rows were read as, as the file records it: what a later start compares
/// the provider's answer to, so that rows read as one account are never served as another's.
#[derive(Clone, PartialEq, Eq)]
pub struct Account {
    /// The provider's own id for the account.
    pub account_id: String,
    /// The workspace the account belongs to, where the provider has workspaces.
    pub workspace_id: Option<String>,
    /// Local time the row was written, by the cache's clock.
    pub verified_ms: i64,
    /// A salted HMAC fingerprint of everything the provider's identity answer depends
    /// on, recorded when the account was verified (`#2962`): a later start recomputes
    /// it from the running credential, and a match proves same-account without the
    /// network. `None` when none is recorded. Never the credential itself, and never
    /// shown in `Debug` output.
    pub credential_fingerprint: Option<String>,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account")
            .field("account_id", &self.account_id)
            .field("workspace_id", &self.workspace_id)
            .field("verified_ms", &self.verified_ms)
            .field(
                "credential_fingerprint",
                &self.credential_fingerprint.as_ref().map(|_| "<recorded>"),
            )
            .finish()
    }
}

impl Account {
    /// Whether this is the account `account_id` in `workspace_id`: both must match.
    #[must_use]
    pub fn is(&self, account_id: &str, workspace_id: Option<&str>) -> bool {
        self.account_id == account_id && self.workspace_id.as_deref() == workspace_id
    }
}

/// What happened to an offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offered {
    /// Queued with this sequence number.
    Queued(u64),
    /// Dropped: the queue was full or closed. The channel is now suspect.
    Dropped,
    /// No cache file is open.
    Off,
}

/// The answer of a read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Read<T> {
    /// What the cache holds, checked against erases after the SQL ran.
    Served(T),
    /// No cache file is open.
    Off,
    /// An erase happened while the read ran: nothing it found may be served.
    Moved,
    /// The channel (or the scope) may not be read from the cache: it is off the route snapshot,
    /// an erase of it is waiting to be applied, access to it is in doubt, or its provider is
    /// suspended.
    Blocked,
    /// SQLite failed; a result code.
    Failed(String),
}

impl<T> Read<T> {
    /// The served value, if any.
    pub fn served(self) -> Option<T> {
        match self {
            Self::Served(value) => Some(value),
            _ => None,
        }
    }

    /// The same answer, with a served value turned into another.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Read<U> {
        match self {
            Self::Served(value) => Read::Served(f(value)),
            Self::Off => Read::Off,
            Self::Moved => Read::Moved,
            Self::Blocked => Read::Blocked,
            Self::Failed(code) => Read::Failed(code),
        }
    }
}

/// Counts of what the cache holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Messages held.
    pub messages: u64,
    /// Channels with anything held.
    pub channels: u64,
    /// Tombstones held.
    pub tombstones: u64,
    /// Coverage intervals held.
    pub intervals: u64,
}

/// What a file erase removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EraseReport {
    /// Bytes the deleted files held.
    pub bytes: u64,
    /// Whether a fresh file was opened in its place.
    pub reopened: bool,
}

/// Powers of two above one microsecond that [`BatchDurations`] spans: 2^27 µs, about 134 s.
const BATCH_OCTAVES: u32 = 27;

/// How long the writer's batches took, each from its first observation to its commit, in
/// microseconds: counts in powers of two from one microsecond, each split into equal steps as the
/// upstream profile's are ([`crate::upstream_profile::Histogram`]), so a percentile read off it is
/// within about 6 % of the true value. Numbers only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchDurations(crate::upstream_profile::Histogram);

impl Default for BatchDurations {
    fn default() -> Self {
        Self(crate::upstream_profile::Histogram::new(1, BATCH_OCTAVES))
    }
}

impl BatchDurations {
    /// How many batches were counted.
    #[must_use]
    pub fn count(&self) -> u64 {
        self.0.count()
    }

    /// The duration, in microseconds, below which a fraction `q` of the batches fall. 0 when none
    /// has been counted.
    #[must_use]
    pub fn quantile_us(&self, q: f64) -> u64 {
        // A histogram's quantile is a non-negative bucket midpoint, kept within what was seen.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let us = self.0.quantile(q).round() as u64;
        us
    }

    /// The histogram itself.
    #[must_use]
    pub fn histogram(&self) -> &crate::upstream_profile::Histogram {
        &self.0
    }

    pub(crate) fn record(&mut self, us: u64) {
        self.0.record(us);
    }
}

impl serde::Serialize for BatchDurations {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct as _;
        let mut out = serializer.serialize_struct("BatchDurations", 5)?;
        out.serialize_field("count", &self.count())?;
        out.serialize_field("p50_us", &self.quantile_us(0.5))?;
        out.serialize_field("p99_us", &self.quantile_us(0.99))?;
        out.serialize_field("max_us", &self.0.max())?;
        out.serialize_field("octaves_us", &self.0.octaves())?;
        out.end()
    }
}

/// Numbers only: what the writer has done since the handle opened.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct CacheStats {
    /// Observations and control operations applied.
    pub ops_applied: u64,
    /// Offers dropped because the queue was full or closed.
    pub ops_dropped: u64,
    /// Bytes of those offers.
    pub bytes_dropped: u64,
    /// Observations dropped because an erase came after their read started.
    pub ops_stale: u64,
    /// Observations dropped because their channel is not in the route snapshot.
    pub ops_unrouted: u64,
    /// Observations that failed in SQLite and were rolled back alone.
    pub ops_failed: u64,
    /// Batches of observations committed.
    pub batches: u64,
    /// The longest batch, from its first observation to its commit, in microseconds.
    pub batch_max_us: u64,
    /// Background steps run between batches: deletions, compaction, merges, checkpoints.
    pub steps: u64,
    /// The longest background step, in microseconds: what a barrier can wait behind.
    pub step_max_us: u64,
    /// Steps that merged the full-text index's segments (it never merges inside a batch).
    pub merge_steps: u64,
    /// The longest checkpoint on the checkpointer's own thread, in microseconds.
    pub checkpoint_max_us: u64,
    /// The longest checkpoint the writer ran itself, in microseconds: a step, which a barrier
    /// can wait behind.
    pub writer_checkpoint_max_us: u64,
    /// Message rows inserted or changed.
    pub rows_written: u64,
    /// Message rows offered that changed nothing and were not written.
    pub rows_unchanged: u64,
    /// Message rows refused for being older than the age limit.
    pub rows_too_old: u64,
    /// Message rows refused because a later deletion holds the id: its tombstone, or, for a
    /// message the file does not hold, its absence from a listing of its scope that began after
    /// the copy was seen (which leaves a tombstone too).
    pub rows_held_by_tombstone: u64,
    /// Messages deleted and tombstoned.
    pub tombstoned: u64,
    /// Rows deleted to stay under the size limit.
    pub evicted_rows: u64,
    /// Eviction steps (one transaction each).
    pub eviction_chunks: u64,
    /// The longest eviction step, in microseconds.
    pub eviction_chunk_max_us: u64,
    /// Rows deleted by the age limit or for want of revalidation.
    pub expired_rows: u64,
    /// Channels erased (detached from their names; their rows go in later steps).
    pub erased_channels: u64,
    /// Message rows those erases have deleted so far.
    pub erased_rows: u64,
    /// Full-text index compactions: after deletions by marker (a large erase or age pass,
    /// eviction, a rebuild of the index text).
    pub compactions: u64,
    /// Steps those compactions took.
    pub compaction_steps: u64,
    /// The longest compaction, start to finish, in microseconds.
    pub compaction_max_us: u64,
    /// The longest single compaction slice (one transaction), in microseconds.
    pub compaction_slice_max_us: u64,
    /// FTS integrity checks that failed (and were repaired by a rebuild).
    pub integrity_failures: u64,
    /// `TRUNCATE` checkpoints that emptied the write-ahead log.
    pub checkpoints_truncated: u64,
    /// [`WriterEvent`]s sent to their subscriber.
    pub orphans_sent: u64,
    /// [`WriterEvent`]s dropped because their subscriber's queue was full or gone.
    pub orphans_dropped: u64,
    /// How long each batch took, as [`CacheStats::batch_max_us`] measures it: its p50 and p99.
    pub batch_us: BatchDurations,
}

macro_rules! counters {
    ($($name:ident),* $(,)?) => {
        #[derive(Debug, Default)]
        pub(crate) struct Stats {
            $(pub(crate) $name: AtomicU64,)*
            /// Every batch's duration, in microseconds. Locked by the writer once per batch, and
            /// by whoever reads the stats.
            pub(crate) batch_us: Mutex<BatchDurations>,
        }
        impl Stats {
            fn snapshot(&self) -> CacheStats {
                CacheStats {
                    $($name: self.$name.load(Ordering::Relaxed),)*
                    batch_us: lock(&self.batch_us).clone(),
                }
            }
        }
    };
}

counters!(
    ops_applied,
    ops_dropped,
    bytes_dropped,
    ops_stale,
    ops_unrouted,
    ops_failed,
    batches,
    batch_max_us,
    steps,
    step_max_us,
    merge_steps,
    checkpoint_max_us,
    writer_checkpoint_max_us,
    rows_written,
    rows_unchanged,
    rows_too_old,
    rows_held_by_tombstone,
    tombstoned,
    evicted_rows,
    eviction_chunks,
    eviction_chunk_max_us,
    expired_rows,
    erased_channels,
    erased_rows,
    compactions,
    compaction_steps,
    compaction_max_us,
    compaction_slice_max_us,
    integrity_failures,
    checkpoints_truncated,
    orphans_sent,
    orphans_dropped,
);

impl Stats {
    pub(crate) fn add(counter: &AtomicU64, n: u64) {
        counter.fetch_add(n, Ordering::Relaxed);
    }

    pub(crate) fn max(counter: &AtomicU64, value: u64) {
        counter.fetch_max(value, Ordering::Relaxed);
    }

    /// Count one committed batch that took `us` microseconds.
    pub(crate) fn batch(&self, us: u64) {
        Self::add(&self.batches, 1);
        Self::max(&self.batch_max_us, us);
        lock(&self.batch_us).record(us);
    }
}

/// File generation and per-channel epochs. A stamp holds them; an erase bumps one.
#[derive(Debug, Default)]
pub(crate) struct Epochs {
    generation: AtomicU64,
    channels: Mutex<HashMap<ChanKey, u64>>,
    providers: Mutex<HashMap<String, u64>>,
    /// Erases of single scopes, per channel.
    scopes: Mutex<HashMap<ChanKey, u64>>,
}

impl Epochs {
    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    fn bump_generation(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    /// What the erases of the whole channel have counted: its own count plus its provider's, so
    /// bumping either moves it.
    fn channel_epoch(&self, chan: &ChanKey) -> u64 {
        let own = lock(&self.channels).get(chan).copied().unwrap_or(0);
        let provider = lock(&self.providers)
            .get(&chan.provider_key)
            .copied()
            .unwrap_or(0);
        own.wrapping_add(provider)
    }

    /// What the erases of single scopes of the channel have counted.
    fn scope_epoch(&self, chan: &ChanKey) -> u64 {
        lock(&self.scopes).get(chan).copied().unwrap_or(0)
    }

    /// A channel's epoch as a read checks it: every erase of the channel, its provider or any of
    /// its scopes moves it, so a read that ran across any of them is not served.
    pub(crate) fn epoch(&self, chan: &ChanKey) -> u64 {
        self.channel_epoch(chan)
            .wrapping_add(self.scope_epoch(chan))
    }

    pub(crate) fn bump_channel(&self, chan: &ChanKey) {
        *lock(&self.channels).entry(chan.clone()).or_insert(0) += 1;
    }

    pub(crate) fn bump_scope(&self, chan: &ChanKey) {
        *lock(&self.scopes).entry(chan.clone()).or_insert(0) += 1;
    }

    pub(crate) fn bump_provider(&self, provider_key: &str) {
        *lock(&self.providers)
            .entry(provider_key.to_owned())
            .or_insert(0) += 1;
    }

    /// A provider's own count: it moves on every erase of the provider.
    pub(crate) fn provider_epoch(&self, provider_key: &str) -> u64 {
        lock(&self.providers)
            .get(provider_key)
            .copied()
            .unwrap_or(0)
    }

    pub(crate) fn stamp(&self, chan: &ChanKey) -> Stamp {
        Stamp {
            generation: self.generation(),
            epoch: self.channel_epoch(chan),
            scope_epoch: self.scope_epoch(chan),
        }
    }

    /// How `stamp` stands against the erases since it was taken.
    pub(crate) fn currency(&self, chan: &ChanKey, stamp: Stamp) -> Currency {
        if stamp.generation != self.generation() || stamp.epoch != self.channel_epoch(chan) {
            Currency::Stale
        } else if stamp.scope_epoch != self.scope_epoch(chan) {
            Currency::ScopeErased
        } else {
            Currency::Current
        }
    }
}

/// The sequencer and the applied mark the barrier waits on.
#[derive(Debug)]
pub(crate) struct Sequencer {
    /// The last sequence number handed out. Held while queueing, so queue order is sequence order.
    enqueued: Mutex<u64>,
    applied: Mutex<u64>,
    applied_changed: Condvar,
    applied_watch: tokio::sync::watch::Sender<u64>,
    pub(crate) flush: AtomicBool,
    /// Whether the writer has background work left. Published before the applied mark moves past
    /// the operation that made the work, so a waiter that saw the mark sees the work too.
    busy: Mutex<bool>,
    busy_changed: Condvar,
}

impl Default for Sequencer {
    fn default() -> Self {
        Self {
            enqueued: Mutex::new(0),
            applied: Mutex::new(0),
            applied_changed: Condvar::new(),
            applied_watch: tokio::sync::watch::Sender::new(0),
            flush: AtomicBool::new(false),
            busy: Mutex::new(false),
            busy_changed: Condvar::new(),
        }
    }
}

impl Sequencer {
    pub(crate) fn set_busy(&self, busy: bool) {
        let mut held = lock(&self.busy);
        if *held != busy {
            *held = busy;
            self.busy_changed.notify_all();
        }
    }

    /// Wait until the writer has no background work left, or `deadline`.
    fn wait_idle(&self, deadline: Instant) -> bool {
        let mut busy = lock(&self.busy);
        while *busy {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            busy = self
                .busy_changed
                .wait_timeout(busy, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }

    pub(crate) fn mark_applied(&self, seq: u64) {
        let mut applied = lock(&self.applied);
        if seq > *applied {
            *applied = seq;
            self.applied_watch.send_replace(seq);
            self.applied_changed.notify_all();
        }
    }

    fn applied(&self) -> u64 {
        *lock(&self.applied)
    }

    /// Everything queued so far has been applied or discarded: after the writer of an erased
    /// file has gone, nothing it held will ever be applied.
    fn catch_up(&self) {
        let enqueued = *lock(&self.enqueued);
        self.mark_applied(enqueued);
    }
}

/// The byte budget of the queue.
#[derive(Debug, Default)]
pub(crate) struct ByteBudget {
    used: AtomicUsize,
}

impl ByteBudget {
    fn try_take(&self, bytes: usize) -> bool {
        let mut used = self.used.load(Ordering::SeqCst);
        loop {
            let Some(total) = used.checked_add(bytes).filter(|&t| t <= QUEUE_BYTES) else {
                return false;
            };
            match self
                .used
                .compare_exchange_weak(used, total, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return true,
                Err(actual) => used = actual,
            }
        }
    }

    pub(crate) fn release(&self, bytes: usize) {
        let mut used = self.used.load(Ordering::SeqCst);
        loop {
            match self.used.compare_exchange_weak(
                used,
                used.saturating_sub(bytes),
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return,
                Err(actual) => used = actual,
            }
        }
    }
}

/// What the handle and the writer share.
pub(crate) struct Shared {
    /// Whether the backing is a shared-cache in-memory database (`#2846`).
    pub(crate) memory: bool,
    pub(crate) epochs: Epochs,
    pub(crate) seq: Sequencer,
    pub(crate) budget: ByteBudget,
    pub(crate) routes: RwLock<Option<Arc<RouteSnapshot>>>,
    /// The latest local time an offer for each channel was dropped in this process, and whether a
    /// [`Op::Dropped`] that will write it to the file is queued. Never cleared by a read: what a
    /// drop leaves in doubt is lifted row by row and head by head, as reads that began after it
    /// land ([`MessageCache::is_suspect`]).
    pub(crate) drops: Mutex<HashMap<ChanKey, DropRecord>>,
    pub(crate) stats: Stats,
    pub(crate) limits: Limits,
    pub(crate) search_text: Arc<dyn SearchTextSource>,
    pub(crate) clock: Arc<dyn Clock>,
    /// Whether every row's `search_text` was built by the current [`SearchTextSource::version`].
    pub(crate) search_text_current: AtomicBool,
    /// Reads running now. A `TRUNCATE` checkpoint is attempted only at zero.
    pub(crate) readers_in_use: AtomicUsize,
    /// Frames of the write-ahead log the checkpointer had not copied back when its last pass
    /// ended: the writer checkpoints the log itself when this is small, so that its own copy,
    /// and its sync, are cheap.
    pub(crate) log_backlog: AtomicI64,
    /// Local time, by [`Shared::clock`], since which every change the live feed offered for a
    /// channel on the route list was written to the file now open or recorded as left out
    /// ([`MessageCache::fed_since_ms`]): the later of when that file could first be offered
    /// anything in this process and when the first route snapshot reached this cache. What
    /// happened before (while the server was down, the cache off, the file being replaced, or the
    /// list not yet known) never reached the file.
    pub(crate) fed_since_ms: AtomicI64,
    /// Erases asked for and not yet applied, with the sequence number that applies them
    /// (`u64::MAX` when the writer could not be asked). An erase holds this lock from before its
    /// epochs move until its record is written ([`MessageCache::queue_erase`]).
    pub(crate) erasing: Mutex<HashMap<Erasing, u64>>,
    /// The latest sweep: until the writer has applied it, only channels routed continuously since
    /// before the oldest sweep still pending may be read.
    pub(crate) sweep: Mutex<Option<Sweep>>,
    /// Erases the writer could not carry out. What they cover stays blocked until a later try
    /// carries them out, or the file is erased: a cache that cannot forget a channel must not serve
    /// it either. Written by the writer alone, from the erases it still owes.
    pub(crate) erase_failed: Mutex<Refused>,
    /// What may not be served while access to it is in doubt: see [`MessageCache::block_channel`].
    pub(crate) blocks: Mutex<Blocks>,
    /// Providers already told of in the log as kept though the latest route snapshot does not
    /// name them (`#1070 cache-account-mismatch-guard`): each is warned of once, until a
    /// snapshot names it again.
    pub(crate) unnamed_kept: Mutex<HashSet<String>>,
    /// Where the writer sends its [`WriterEvent`]s, once something has subscribed. Bounded, and
    /// only ever `try_send`: the writer never waits on it.
    pub(crate) events: Mutex<Option<tokio::sync::mpsc::Sender<WriterEvent>>>,
    /// A test's hook into [`MessageCache::read`], run at each [`ReadPoint`].
    #[cfg(test)]
    pub(crate) read_hook: Mutex<Option<ReadHook>>,
}

/// When an offer for one channel was last dropped, in this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DropRecord {
    /// Local time, by the cache's clock.
    pub(crate) at_ms: i64,
    /// Why the latest drop was recorded (`#1533 vibe-talk-record-completeness`): a mark that
    /// names no cause cannot be told from a queue overflow, so every path that marks a channel
    /// says which it was — `queue_or_budget`, `fill_writes_no_rows`, `channel_relisted`,
    /// `writer_lost`, or `unspecified` from a caller that has not been taught one.
    pub(crate) reason: &'static str,
    /// An [`Op::Dropped`] for the channel is queued and not yet applied: the writer reads `at_ms`
    /// when it applies it, so a later drop needs no op of its own.
    pub(crate) queued: bool,
}

/// Channels, scopes and providers whose rows are kept but not served: access to them is in
/// doubt. In memory only.
#[derive(Debug, Default)]
pub(crate) struct Blocks {
    channels: HashSet<ChanKey>,
    /// By channel and `scope_key`.
    scopes: HashSet<(ChanKey, String)>,
    providers: HashSet<String>,
}

/// What an erase waiting to be applied covers.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Erasing {
    Channel(ChanKey),
    Provider(String),
}

/// What the erases the file refused cover, each blocked until the writer carries it out
/// ([`Shared::erase_failed`]).
#[derive(Clone, Debug, Default)]
pub(crate) struct Refused {
    /// The channels and providers erased, a scope erase blocking its whole channel.
    pub(crate) erasing: HashSet<Erasing>,
    /// The route snapshots of the sweeps refused: every channel one of them leaves out. Such a
    /// channel's epoch has moved, so what was on its way to the file for it from before the sweep
    /// was dropped unwritten, and it stays blocked until the sweep's erase of it is carried out,
    /// whatever a later snapshot says of it.
    pub(crate) sweeps: Vec<Arc<RouteSnapshot>>,
}

impl Refused {
    /// Whether `chan` is among what they cover.
    fn covers(&self, chan: &ChanKey) -> bool {
        self.erasing.contains(&Erasing::Channel(chan.clone()))
            || self
                .erasing
                .contains(&Erasing::Provider(chan.provider_key.clone()))
            || self.sweeps.iter().any(|routes| !routes.allows(chan))
    }
}

/// A sweep waiting to be applied.
#[derive(Clone, Debug)]
pub(crate) struct Sweep {
    /// The sequence number that applies it (`u64::MAX` until known).
    seq: u64,
    /// The channels routed both before and after every sweep still pending: the only ones whose
    /// rows no pending sweep can be about to erase.
    stable: HashSet<ChanKey>,
}

/// Where in [`MessageCache::read`] a test's hook runs.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadPoint {
    /// Before anything is checked.
    Start,
    /// The channel's epoch has been noted.
    EpochTaken,
    /// The channel was not blocked, and the SQL is about to run.
    Checked,
    /// The SQL has run; nothing has been checked since.
    SqlDone,
}

#[cfg(test)]
pub(crate) type ReadHook = Box<dyn FnMut(ReadPoint, &MessageCache) + Send>;

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An envelope on the writer's queue.
pub(crate) struct Envelope {
    pub(crate) seq: u64,
    pub(crate) bytes: usize,
    pub(crate) op: Op,
}

/// What the writer can be asked to do.
pub(crate) enum Op {
    Observe {
        chan: ChanKey,
        stamp: Stamp,
        observation: Box<Observation>,
    },
    Erase {
        chans: Vec<ChanKey>,
    },
    EraseProvider {
        provider_key: String,
    },
    EraseScope {
        chan: ChanKey,
        scope_key: String,
    },
    RetainOnly {
        routes: Arc<RouteSnapshot>,
    },
    SetAccount {
        provider_key: String,
        account_id: String,
        workspace_id: Option<String>,
        /// The credential fingerprint recorded with the account (`#2962`): `Some`
        /// records (or replaces) it atomically with the account; `None` keeps the
        /// recorded one.
        credential_fingerprint: Option<String>,
    },
    /// Clear the provider's recorded credential fingerprint (`#2962`): a refused
    /// credential keeps none. The account row itself stands.
    ClearFingerprint {
        provider_key: String,
    },
    /// Write the channel's latest drop ([`Shared::drops`]) into the file, where it holds a row.
    /// Times only: nothing an account could have read.
    Dropped {
        chan: ChanKey,
    },
    Maintain {
        kind: Maintenance,
    },
    Close {
        ack: mpsc::Sender<()>,
    },
    /// Report the writer connection's pragmas, for the per-open assertion.
    #[cfg(test)]
    Probe {
        reply: mpsc::Sender<Vec<Vec<(String, String)>>>,
    },
    /// Hold the writer still until `resume` answers or is dropped: a test's way to order an erase
    /// against a read exactly.
    #[cfg(test)]
    Pause {
        paused: mpsc::Sender<()>,
        resume: mpsc::Receiver<()>,
    },
}

/// The pragmas the per-open assertion reads on every connection.
#[cfg(test)]
pub(crate) const PROBED: &[&str] = &[
    "secure_delete",
    "synchronous",
    "journal_size_limit",
    "busy_timeout",
    "temp_store",
    "foreign_keys",
    "journal_mode",
    "application_id",
    "auto_vacuum",
];

#[cfg(test)]
pub(crate) fn probe(connection: &rusqlite::Connection) -> Vec<(String, String)> {
    PROBED
        .iter()
        .map(|name| {
            (
                (*name).to_owned(),
                schema::pragma_text(connection, name).unwrap_or_else(|e| schema::sqlite_code(&e)),
            )
        })
        .collect()
}

/// Housekeeping the writer runs on a timer, or when asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Maintenance {
    /// The hourly pass: the age limit, expired tombstones, rows not revalidated within a week
    /// with the claims and heads that were not either, the FTS integrity check, a bounded
    /// incremental vacuum, and a checkpoint.
    Hourly,
    /// The weekly bounded FTS merge.
    Weekly,
    /// Rebuild `search_text` for every row now, rather than in idle moments.
    RebuildSearchText,
    /// Check the size limit now.
    Bounds,
}

/// One open file: its writer thread and its two readers.
struct Inner {
    generation: u64,
    tx: Mutex<Option<mpsc::Sender<Envelope>>>,
    readers: reader::Readers,
    writer: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// The connection keeping a shared-cache in-memory database alive
    /// (`#2846` D1): dropped last, after the writer has joined.
    _anchor: Option<Mutex<rusqlite::Connection>>,
}

impl Inner {
    /// Queue an envelope. `false` when the writer has gone.
    fn send(&self, envelope: Envelope) -> bool {
        lock(&self.tx)
            .as_ref()
            .is_some_and(|tx| tx.send(envelope).is_ok())
    }

    fn join_writer(&self) {
        drop(lock(&self.tx).take());
        if let Some(handle) = lock(&self.writer).take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.join_writer();
    }
}

/// The cache: one per process, for one file.
pub struct MessageCache {
    shared: Arc<Shared>,
    inner: RwLock<Option<Arc<Inner>>>,
    path: PathBuf,
    /// Held across the whole of a file erase, reopening included: two at once (the owner's
    /// "off" racing a purge) must not unlink the file the other has just opened.
    erase_lock: Mutex<()>,
    _lock: Mutex<Option<file::PathLock>>,
}

impl std::fmt::Debug for MessageCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MessageCache")
            .field("path", &self.path)
            .field("open", &self.is_open())
            .finish_non_exhaustive()
    }
}

impl MessageCache {
    /// Open — creating if absent — the cache at `options.path`.
    ///
    /// Checks the linked SQLite, refuses the store's own file, makes or checks the directory,
    /// takes the path's lock, and recognises the file: one of ours is migrated, a half-created
    /// one is initialised, an unusable one of ours is rebuilt, and anything else is refused and
    /// left alone.
    ///
    /// # Errors
    ///
    /// [`CacheError`], saying which of those failed.
    pub fn open(options: CacheOptions) -> Result<Self, CacheError> {
        schema::capability_check().map_err(CacheError::Unavailable)?;
        let memory = matches!(options.backing, Backing::Memory);
        let path = options.path;
        let refuse_store =
            || CacheError::Filesystem("the message cache path is the store's own file".to_owned());
        if options
            .store_path
            .as_deref()
            .is_some_and(|store| file::same_file(store, &path))
        {
            return Err(refuse_store());
        }
        if !memory {
            if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                file::ensure_private_dir(dir).map_err(CacheError::Filesystem)?;
            }
        }
        // Again, now that the directory exists and a symbolic link in it can be resolved.
        if options
            .store_path
            .as_deref()
            .is_some_and(|store| file::same_file(store, &path))
        {
            return Err(refuse_store());
        }
        let lock = if memory {
            None
        } else {
            Some(file::PathLock::acquire(&path).map_err(|error| match error {
                file::LockError::Held(message) => CacheError::Locked(message),
                file::LockError::Io(message) => CacheError::Filesystem(message),
            })?)
        };
        let shared = Arc::new(Shared {
            memory,
            epochs: Epochs::default(),
            seq: Sequencer::default(),
            budget: ByteBudget::default(),
            routes: RwLock::new(None),
            drops: Mutex::new(HashMap::new()),
            stats: Stats::default(),
            limits: options.limits,
            search_text: options.search_text,
            clock: options.clock,
            search_text_current: AtomicBool::new(true),
            readers_in_use: AtomicUsize::new(0),
            log_backlog: AtomicI64::new(i64::MAX),
            fed_since_ms: AtomicI64::new(i64::MAX),
            erasing: Mutex::new(HashMap::new()),
            sweep: Mutex::new(None),
            erase_failed: Mutex::new(Refused::default()),
            blocks: Mutex::new(Blocks::default()),
            unnamed_kept: Mutex::new(HashSet::new()),
            events: Mutex::new(None),
            #[cfg(test)]
            read_hook: Mutex::new(None),
        });
        let inner = if memory {
            open_inner_memory(&shared)?
        } else {
            open_inner(&path, &shared)?
        };
        // Nothing can be offered before the handle exists; the first route snapshot moves this on.
        shared
            .fed_since_ms
            .store(shared.clock.now_ms(), Ordering::SeqCst);
        Ok(Self {
            shared,
            inner: RwLock::new(Some(Arc::new(inner))),
            path,
            erase_lock: Mutex::new(()),
            _lock: Mutex::new(lock),
        })
    }

    /// The cache file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether a file is open.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    fn current(&self) -> Option<Arc<Inner>> {
        self.inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Take a stamp for a read of `chan` that is about to start.
    #[must_use]
    pub fn stamp(&self, chan: &ChanKey) -> Stamp {
        self.shared.epochs.stamp(chan)
    }

    /// Local time by the cache's own clock, in milliseconds since the Unix epoch: what a read
    /// that is about to start notes as its observation time, so that the times it offers and the
    /// writer's own cutoffs are read from one clock.
    #[must_use]
    pub fn now_ms(&self) -> i64 {
        self.shared.clock.now_ms()
    }

    /// Since when, by [`MessageCache::now_ms`]'s clock, every change the live feed has offered for
    /// a channel on the route list was written to the file or recorded as left out
    /// ([`MessageCache::mark_suspect`]): the later of when the file now open could first be offered
    /// anything in this process (once it is installed: a file erased and replaced answers `Off`
    /// until then) and when the first route snapshot reached this cache ([`Sink::install`] hands
    /// one over at once, or arming does). A change made before then, while the server was down,
    /// the cache off, or the server not yet answering for the channel, never reached the file, so
    /// the feed vouches for nothing seen before it.
    ///
    /// A channel the route list names afresh later (put back on it, added to it, or now under
    /// another provider key) is recorded as left out when it comes ([`MessageCache::retain_only`]):
    /// whatever the feed delivered for it while it was off the list was refused. And an erase of
    /// a whole channel forgets, with its rows, the changes the feed delivered for it, and so
    /// records a drop of the channel once it is carried out ([`MessageCache::last_drop_ms`]), as
    /// does a change such an erase discards on its way to the file. So does a pushed edit whose
    /// text the file keeps out (merge rule 5's snippet of the text a read brought, which may as
    /// well be the whole of an edit that cut the end off; a copy of an earlier version by its edit
    /// time; or one seen no later than the read that brought the text held), and a pushed edit of
    /// a message the file still holds though it is past the channel's age cutoff, which the file
    /// does not keep. Either way nothing of the channel seen by then is vouched for until a read
    /// begun afterwards has seen it again.
    ///
    /// The feed vouches for what it could have contradicted, and no more: that a message exists
    /// and its text has not changed since. It never makes a text whole. Whatever text a push
    /// brought may be a snippet, and is never served until a read proves it whole (merge rule 5,
    /// and [`shadow`]'s `gap`). Nor does a push ever lift a drop: it says nothing of whether the
    /// change left out came before it. So a pushed copy of the text a row in doubt holds never
    /// moves the row's time past the drop, and a pushed text that a read begun no later than the
    /// drop proves whole takes that read's time.
    #[must_use]
    pub fn fed_since_ms(&self) -> i64 {
        self.shared.fed_since_ms.load(Ordering::SeqCst)
    }

    /// Tell of each provider `routes` does not name that the file holds an account record and
    /// rows for: the sweep keeps those rows (`#1070 cache-account-mismatch-guard`), and keeping
    /// them silently would be its own surprise. Each provider is told of once, until a snapshot
    /// names it again. The writer makes the same reckoning from the account table when it
    /// applies the sweep; this reckoning, read as the snapshot arrives, is only the telling.
    fn note_unnamed_kept(&self, routes: &RouteSnapshot) {
        let known = self
            .read(None, reader::known_providers)
            .served()
            .unwrap_or_default();
        let mut warned = lock(&self.shared.unnamed_kept);
        warned.retain(|key| !routes.has_provider(key));
        for (key, channels, messages) in known {
            if routes.has_provider(&key) || channels == 0 || !warned.insert(key.clone()) {
                continue;
            }
            tracing::warn!(
                provider = key.as_str(),
                channels,
                messages,
                "the route snapshot does not name a provider the message cache holds an \
                 account and saved messages for; keeping them, unserved and unfilled, until \
                 it is named again or the file is erased"
            );
        }
    }

    /// Replace the route snapshot the writer gates on, and sweep every channel and provider not
    /// in it out of the file — with one exception (`#1070 cache-account-mismatch-guard`): a
    /// provider the snapshot does not name at all, but the file holds an account record for,
    /// keeps its rows and its account, unserved and unfilled while unnamed, until a snapshot
    /// names it again or the file is erased. A missing key is as often a renamed key or a
    /// foreign configuration pointed at this file as a provider truly retired, and a sweep
    /// cannot tell those apart; a channel removed under a provider the snapshot does name is
    /// swept exactly as before.
    ///
    /// Every channel leaving the snapshot has its epoch bumped at once, so a fill already running
    /// for it is dropped. Until the writer has applied the sweep, a channel is readable only if it
    /// was routed before it too: one removed and added back before the sweep lands still has rows
    /// the sweep is about to erase, and they must not be served in between. Before the first
    /// sweep of a process has landed, no channel is readable at all. A sweep the file refuses
    /// still erases, once the file takes it, every channel it left out, even one a later snapshot
    /// names again, and blocks each until then ([`Refused::sweeps`]) — the unnamed-provider
    /// exception above aside, whose rows no sweep erases, refused or not.
    ///
    /// The live feed's changes for a channel off the list reach nothing: the sink offers nothing
    /// for it, and the ingest route refuses an adapter's pushes for it. So every channel this
    /// snapshot names that the one before it did not (put back, added, or now under another
    /// provider key) is recorded as left out, before any read can find it on the list
    /// ([`MessageCache::mark_suspect`]): nothing of it seen by then is vouched for, by the feed or
    /// by a claim, until a read begun afterwards has seen it again. The first snapshot instead
    /// starts the feed's vouching window ([`MessageCache::fed_since_ms`]).
    pub fn retain_only(&self, routes: RouteSnapshot) {
        let routes = Arc::new(routes);
        self.note_unnamed_kept(&routes);
        let previous = self
            .shared
            .routes
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        match &previous {
            None => {
                self.shared
                    .fed_since_ms
                    .fetch_max(self.shared.clock.now_ms(), Ordering::SeqCst);
            }
            Some(previous) => {
                for chan in routes.channels.iter().filter(|chan| !previous.allows(chan)) {
                    self.mark_suspect_reason(chan, "channel_relisted");
                }
            }
        }
        let mut removed: HashSet<ChanKey> = lock(&self.shared.epochs.channels)
            .keys()
            .filter(|chan| !routes.allows(chan))
            .cloned()
            .collect();
        if let Some(previous) = &previous {
            removed.extend(
                previous
                    .channels
                    .iter()
                    .filter(|chan| !routes.allows(chan))
                    .cloned(),
            );
        }
        for chan in &removed {
            self.shared.epochs.bump_channel(chan);
        }
        let applied = self.shared.seq.applied();
        // Held to the end, so two sweeps cannot interleave. Recorded before the new snapshot is
        // installed, so no read can see the new routes without the sweep that goes with them.
        let mut sweep = lock(&self.shared.sweep);
        let stable: HashSet<ChanKey> = match sweep.as_ref() {
            Some(pending) if pending.seq > applied => pending
                .stable
                .iter()
                .filter(|chan| routes.allows(chan))
                .cloned()
                .collect(),
            _ => previous.as_ref().map_or_else(HashSet::new, |previous| {
                previous
                    .channels
                    .iter()
                    .filter(|chan| routes.allows(chan))
                    .cloned()
                    .collect()
            }),
        };
        *sweep = Some(Sweep {
            seq: u64::MAX,
            stable,
        });
        *self
            .shared
            .routes
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&routes));
        let seq = self.control(Op::RetainOnly { routes });
        if let Some(sweep) = sweep.as_mut() {
            sweep.seq = seq.unwrap_or(u64::MAX);
        }
    }

    /// Offer an observation. Never waits: a full queue drops it and marks the channel suspect.
    pub fn offer(&self, chan: ChanKey, stamp: Stamp, observation: Observation) -> Offered {
        let bytes = observation.estimated_bytes();
        // The open file is let go of before a drop is recorded: recording one queues an op, and
        // takes the file again.
        let queued = {
            let guard = self.inner.read().unwrap_or_else(PoisonError::into_inner);
            let Some(inner) = guard.as_ref() else {
                return Offered::Off;
            };
            let mut enqueued = lock(&self.shared.seq.enqueued);
            if self.shared.budget.try_take(bytes) {
                let seq = *enqueued + 1;
                let envelope = Envelope {
                    seq,
                    bytes,
                    op: Op::Observe {
                        chan: chan.clone(),
                        stamp,
                        observation: Box::new(observation),
                    },
                };
                if inner.send(envelope) {
                    *enqueued = seq;
                    Some(seq)
                } else {
                    self.shared.budget.release(bytes);
                    None
                }
            } else {
                None
            }
        };
        if let Some(seq) = queued {
            Offered::Queued(seq)
        } else {
            self.dropped(&chan, bytes);
            Offered::Dropped
        }
    }

    fn dropped(&self, chan: &ChanKey, bytes: usize) {
        Stats::add(&self.shared.stats.ops_dropped, 1);
        Stats::add(
            &self.shared.stats.bytes_dropped,
            u64::try_from(bytes).unwrap_or(u64::MAX),
        );
        self.mark_suspect_reason(chan, "queue_or_budget");
    }

    /// Something seen of `chan` was not offered, now: it may have been an edit, a deletion or a
    /// creation the file lacks. From now on, until a read that began after now has seen it again,
    /// no row of the channel observed no later is vouched for, and no head of its scopes listed no
    /// later is trusted ([`MessageCache::is_suspect`]).
    ///
    /// Recorded in memory at once, and in the file through the writer ([`Op::Dropped`], a control
    /// operation, so a full queue never drops it), so that the next start remembers it too. One
    /// such operation per channel is queued at a time; it writes the latest drop when it is
    /// applied. A channel the file holds nothing of yet takes the time when its first row is
    /// written.
    pub fn mark_suspect(&self, chan: &ChanKey) {
        self.mark_suspect_reason(chan, "unspecified");
    }

    /// [`MessageCache::mark_suspect`], naming why: the reason is kept on the record and logged
    /// when it changes, so the next mark can be told from a queue overflow without reading the
    /// file (`#1533 vibe-talk-record-completeness`). The log line names no channel, message or
    /// text, as every cache line but the shadow's one comparison line must not.
    pub fn mark_suspect_reason(&self, chan: &ChanKey, reason: &'static str) {
        let now = self.shared.clock.now_ms();
        let mut drops = lock(&self.shared.drops);
        let fresh = !drops.contains_key(chan);
        let record = drops.entry(chan.clone()).or_insert(DropRecord {
            at_ms: now,
            reason,
            queued: false,
        });
        let changed = fresh || record.reason != reason;
        record.at_ms = record.at_ms.max(now);
        record.reason = reason;
        if !record.queued {
            record.queued = self.control(Op::Dropped { chan: chan.clone() }).is_some();
        }
        drop(drops);
        if changed {
            tracing::warn!(
                reason,
                "a message cache offer was left out; its channel is in doubt until re-read"
            );
        }
    }

    /// Why the latest offer for `chan` was dropped in this process, if one was.
    #[must_use]
    pub fn last_drop_reason(&self, chan: &ChanKey) -> Option<&'static str> {
        lock(&self.shared.drops)
            .get(chan)
            .map(|record| record.reason)
    }

    /// The latest local time an offer for `chan` was dropped in this process, if one was. The file
    /// may record a later one from an earlier process; [`MessageCache::is_suspect`] reads both.
    #[must_use]
    pub fn last_drop_ms(&self, chan: &ChanKey) -> Option<i64> {
        lock(&self.shared.drops)
            .get(chan)
            .map(|record| record.at_ms)
    }

    /// Queue a control operation: exempt from the byte budget, because an erase must never be
    /// the thing a full queue drops. `None` when no file is open or its writer has gone.
    fn control(&self, op: Op) -> Option<u64> {
        let inner = self.current()?;
        self.control_on(&inner, op)
    }

    fn control_on(&self, inner: &Inner, op: Op) -> Option<u64> {
        let mut enqueued = lock(&self.shared.seq.enqueued);
        let seq = *enqueued + 1;
        if inner.send(Envelope { seq, bytes: 0, op }) {
            *enqueued = seq;
            Some(seq)
        } else {
            None
        }
    }

    /// Queue an erase, and record in `pending` which operation applies it. Called with the lock
    /// on [`Shared::erasing`] held from before the erase's epochs moved, which every read's check
    /// takes too ([`MessageCache::blocked`]): so a read that starts in between waits for the
    /// record, and two erases of one thing, made at once, are recorded in the order they were
    /// queued, a later one's sequence never lowered by an earlier one's.
    ///
    /// - Queued: blocked until the writer has applied that operation.
    /// - No file open: nothing is recorded, and any record of the same erase goes. The file it
    ///   would have erased is gone, or going: a file erase is under way, and the one it opens, if
    ///   any, holds nothing.
    /// - The writer gone: it never applies the erase, so what it covers stays blocked until the
    ///   file is erased (`u64::MAX`).
    fn queue_erase(&self, pending: &mut HashMap<Erasing, u64>, keys: &[Erasing], op: Op) {
        let Some(inner) = self.current() else {
            for key in keys {
                pending.remove(key);
            }
            return;
        };
        let seq = self.control_on(&inner, op).unwrap_or(u64::MAX);
        for key in keys {
            let held = pending.entry(key.clone()).or_insert(seq);
            *held = (*held).max(seq);
        }
    }

    /// Erase channels: bump their epochs, so new reads skip them and fills already running are
    /// dropped, then queue the erase. A channel with nothing held costs nothing.
    ///
    /// The writer applies an erase as soon as it reaches it, in one short transaction that
    /// detaches the channel's rows from its name, so no read can reach them; it deletes the rows
    /// themselves in later steps, between batches.
    pub fn erase_channels(&self, chans: &[ChanKey]) {
        if chans.is_empty() {
            return;
        }
        // Blocked for reads from before the epoch moves until the writer has applied the erase:
        // a read that starts in between must not find the rows still there and serve them.
        let mut pending = lock(&self.shared.erasing);
        for chan in chans {
            self.shared.epochs.bump_channel(chan);
        }
        let keys: Vec<Erasing> = chans.iter().cloned().map(Erasing::Channel).collect();
        self.queue_erase(
            &mut pending,
            &keys,
            Op::Erase {
                chans: chans.to_vec(),
            },
        );
    }

    /// Erase everything one provider's channels hold, and its account row.
    pub fn erase_provider(&self, provider_key: &str) {
        let mut pending = lock(&self.shared.erasing);
        self.shared.epochs.bump_provider(provider_key);
        self.queue_erase(
            &mut pending,
            &[Erasing::Provider(provider_key.to_owned())],
            Op::EraseProvider {
                provider_key: provider_key.to_owned(),
            },
        );
    }

    /// Erase one scope of a channel, such as a thread whose access is lost: each message whose
    /// home is the scope is deleted as a deletion upstream would delete it (a tombstone stays, and
    /// the store's summaries of it follow), and the scope's memberships, coverage, head and thread
    /// record are dropped. The channel's other scopes keep what they hold.
    ///
    /// The channel is blocked for reads until the writer has applied it, and its scope epoch moves:
    /// a fill of the channel already running is dropped, though a deletion it carries is applied
    /// and anything else it carried recorded as left out, since the channel's other scopes keep
    /// their rows ([`Stamp`]).
    pub fn erase_scope(&self, chan: &ChanKey, scope: &Scope) {
        let mut pending = lock(&self.shared.erasing);
        self.shared.epochs.bump_scope(chan);
        self.queue_erase(
            &mut pending,
            &[Erasing::Channel(chan.clone())],
            Op::EraseScope {
                chan: chan.clone(),
                scope_key: scope.key(),
            },
        );
    }

    /// Serve nothing of `chan` until [`MessageCache::unblock`]: access to it is in doubt. Its rows
    /// are kept, and observations of it are still applied: a successful read of it is what lifts
    /// a doubt. In memory only.
    pub fn block_channel(&self, chan: &ChanKey) {
        lock(&self.shared.blocks).channels.insert(chan.clone());
    }

    /// Serve nothing of one scope of `chan`, such as a thread, until [`MessageCache::unblock`];
    /// its other scopes are served as before. As [`MessageCache::block_channel`] otherwise.
    pub fn block_scope(&self, chan: &ChanKey, scope: &Scope) {
        lock(&self.shared.blocks)
            .scopes
            .insert((chan.clone(), scope.key()));
    }

    /// Lift a block: of the whole channel when `scope` is `None`, or of that one scope.
    pub fn unblock(&self, chan: &ChanKey, scope: Option<&Scope>) {
        let mut blocks = lock(&self.shared.blocks);
        match scope {
            None => {
                blocks.channels.remove(chan);
            }
            Some(scope) => {
                blocks.scopes.remove(&(chan.clone(), scope.key()));
            }
        }
    }

    /// Serve nothing of any of `provider_key`'s channels until [`MessageCache::resume_provider`]:
    /// the provider refused the credential. In memory only.
    pub fn suspend_provider(&self, provider_key: &str) {
        lock(&self.shared.blocks)
            .providers
            .insert(provider_key.to_owned());
    }

    /// Serve `provider_key`'s channels again, blocks of single channels and scopes aside.
    pub fn resume_provider(&self, provider_key: &str) {
        lock(&self.shared.blocks).providers.remove(provider_key);
    }

    /// Whether a scope of `chan` is blocked on its own. The channel's own blocks are
    /// [`MessageCache::blocked`]'s.
    fn scope_blocked(&self, chan: &ChanKey, scope_key: &str) -> bool {
        lock(&self.shared.blocks)
            .scopes
            .contains(&(chan.clone(), scope_key.to_owned()))
    }

    /// The threads of `chan` whose own scope is blocked, for a read that has
    /// to leave them out in SQL rather than after its limit.
    fn blocked_threads(&self, chan: &ChanKey) -> std::collections::HashSet<String> {
        lock(&self.shared.blocks)
            .scopes
            .iter()
            .filter(|(held, _)| held == chan)
            .filter_map(|(_, key)| key.strip_prefix("thread:").map(str::to_owned))
            .collect()
    }

    /// Record that `provider_key`'s rows are read as the account `account_id`, in `workspace_id`
    /// where the provider has workspaces. A control operation, so a full queue never drops it; the
    /// writer applies it only while the route snapshot names the provider, as it does rows. The
    /// sequence number that applies it, or `None` when no file is open or its writer has gone.
    pub fn set_account(
        &self,
        provider_key: &str,
        account_id: &str,
        workspace_id: Option<&str>,
        credential_fingerprint: Option<&str>,
    ) -> Option<u64> {
        self.control(Op::SetAccount {
            provider_key: provider_key.to_owned(),
            account_id: account_id.to_owned(),
            workspace_id: workspace_id.map(str::to_owned),
            credential_fingerprint: credential_fingerprint.map(str::to_owned),
        })
    }

    /// The account the file says `provider_key`'s rows were read as, if it says one.
    ///
    /// [`Read::Blocked`] while an erase of the provider is waiting to be applied, or failed: the
    /// row it would find is the one the erase is about to delete. [`Read::Moved`] when the
    /// provider or the file was erased while the read ran.
    #[must_use]
    pub fn account(&self, provider_key: &str) -> Read<Option<Account>> {
        let epoch = self.shared.epochs.provider_epoch(provider_key);
        if self.provider_erasing(provider_key) {
            return Read::Blocked;
        }
        let read = self.read(None, |connection| reader::account(connection, provider_key));
        if self.shared.epochs.provider_epoch(provider_key) != epoch {
            return Read::Moved;
        }
        if self.provider_erasing(provider_key) {
            return Read::Blocked;
        }
        read
    }

    /// The file generation now. It moves on every file erase, so whatever was checked against
    /// one generation is known to be about a file that is gone once it has moved.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.shared.epochs.generation()
    }

    /// A provider's own erase count: it moves on every erase of the provider, so a
    /// fingerprint match made before one is known stale (`#2962`).
    #[must_use]
    pub fn provider_epoch(&self, provider_key: &str) -> u64 {
        self.shared.epochs.provider_epoch(provider_key)
    }

    /// Clear `provider_key`'s recorded credential fingerprint, if it has one: the
    /// next start then has nothing to stale-serve with (`#2962`). A control
    /// operation, applied in queue order with the account writes around it.
    pub fn clear_fingerprint(&self, provider_key: &str) -> Option<u64> {
        self.control(Op::ClearFingerprint {
            provider_key: provider_key.to_owned(),
        })
    }

    /// Whether an erase of `chan` or its provider is waiting to be applied, or failed: the
    /// distinction a dated empty answer names (`#2847 held-gates-dated-answer`).
    pub fn erasing(&self, chan: &ChanKey) -> bool {
        if lock(&self.shared.erase_failed).covers(chan) {
            return true;
        }
        let applied = self.shared.seq.applied();
        let mut pending = lock(&self.shared.erasing);
        pending.retain(|_, seq| *seq > applied);
        pending.contains_key(&Erasing::Channel(chan.clone()))
            || pending.contains_key(&Erasing::Provider(chan.provider_key.clone()))
    }

    /// Whether an erase of `provider_key` is waiting to be applied, or failed.
    fn provider_erasing(&self, provider_key: &str) -> bool {
        let key = Erasing::Provider(provider_key.to_owned());
        if lock(&self.shared.erase_failed).erasing.contains(&key) {
            return true;
        }
        let applied = self.shared.seq.applied();
        let mut pending = lock(&self.shared.erasing);
        pending.retain(|_, seq| *seq > applied);
        pending.contains_key(&key)
    }

    /// Whether reads of a channel are blocked: it is off the route snapshot (or there is none
    /// yet); a sweep that may erase it is pending; an erase of it or its provider has been asked
    /// for and not yet applied; or one the file refused, a sweep that left it out included, is
    /// still owed; or access to it is in doubt, or its provider is suspended.
    fn blocked(&self, chan: &ChanKey) -> bool {
        {
            let blocks = lock(&self.shared.blocks);
            if blocks.channels.contains(chan) || blocks.providers.contains(&chan.provider_key) {
                return true;
            }
        }
        let routed = self
            .shared
            .routes
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|routes| routes.allows(chan));
        if !routed {
            return true;
        }
        let applied = self.shared.seq.applied();
        if lock(&self.shared.erase_failed).covers(chan) {
            return true;
        }
        if let Some(sweep) = lock(&self.shared.sweep).as_ref() {
            if sweep.seq > applied && !sweep.stable.contains(chan) {
                return true;
            }
        }
        let channel = Erasing::Channel(chan.clone());
        let provider = Erasing::Provider(chan.provider_key.clone());
        let mut pending = lock(&self.shared.erasing);
        pending.retain(|_, seq| *seq > applied);
        pending.contains_key(&channel) || pending.contains_key(&provider)
    }

    /// Ask the writer for a maintenance pass now.
    pub fn maintain(&self, kind: Maintenance) {
        self.control(Op::Maintain { kind });
    }

    /// Wait until everything offered so far has been applied, up to `timeout`. Raises the flush
    /// flag, only when there is something to wait for, so a long batch commits at once. `false`
    /// on timeout, or when no file is open.
    ///
    /// This waits for operations, not for the background work they leave: an erase is applied
    /// (its rows unreachable) before its rows are deleted, and an offer is applied before the
    /// eviction it may set off. [`MessageCache::quiesce_blocking`] waits for that work too.
    pub fn barrier_blocking(&self, timeout: Duration) -> bool {
        self.barrier_to_blocking(self.enqueued_seq(), timeout)
    }

    /// [`MessageCache::barrier_blocking`] for what was offered up to the sequence number `target`,
    /// noted earlier with [`MessageCache::enqueued_seq`]: what a read that must be current as of
    /// that moment waits for, and nothing offered since.
    pub fn barrier_to_blocking(&self, target: u64, timeout: Duration) -> bool {
        if !self.is_open() {
            return false;
        }
        let deadline = Instant::now() + timeout;
        let mut applied = lock(&self.shared.seq.applied);
        if *applied < target {
            self.shared.seq.flush.store(true, Ordering::SeqCst);
        }
        while *applied < target {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            applied = self
                .shared
                .seq
                .applied_changed
                .wait_timeout(applied, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }

    /// [`MessageCache::barrier_blocking`] for async callers.
    pub async fn barrier(&self, timeout: Duration) -> bool {
        if !self.is_open() {
            return false;
        }
        let target = *lock(&self.shared.seq.enqueued);
        if self.shared.seq.applied() >= target {
            return true;
        }
        self.shared.seq.flush.store(true, Ordering::SeqCst);
        let mut watch = self.shared.seq.applied_watch.subscribe();
        tokio::time::timeout(timeout, watch.wait_for(|applied| *applied >= target))
            .await
            .is_ok_and(|seen| seen.is_ok())
    }

    /// Wait until everything offered so far has been applied AND the writer has finished the
    /// background work it left: the rows of erased channels deleted, eviction and compaction
    /// done, the index merged, deleted text checkpointed out of the write-ahead log. For tests,
    /// benchmarks and an orderly shutdown; never on a request's path. `false` on timeout, or
    /// when no file is open.
    pub fn quiesce_blocking(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        self.barrier_blocking(timeout) && self.shared.seq.wait_idle(deadline)
    }

    /// Whether the writer has background work left.
    #[must_use]
    pub fn background_busy(&self) -> bool {
        *lock(&self.shared.seq.busy)
    }

    /// The highest sequence number applied.
    #[must_use]
    pub fn applied_seq(&self) -> u64 {
        self.shared.seq.applied()
    }

    /// The last sequence number handed out: everything offered so far has it or a lower one.
    #[must_use]
    pub fn enqueued_seq(&self) -> u64 {
        *lock(&self.shared.seq.enqueued)
    }

    /// Have the writer send its [`WriterEvent`]s to the returned receiver from now on, through a
    /// queue of `capacity` events; a full one drops what does not fit, and counts it
    /// ([`CacheStats::orphans_dropped`]). A later subscription takes the place of this one.
    #[must_use]
    pub fn subscribe_events(&self, capacity: usize) -> tokio::sync::mpsc::Receiver<WriterEvent> {
        let (sender, receiver) = tokio::sync::mpsc::channel(capacity.max(1));
        *lock(&self.shared.events) = Some(sender);
        receiver
    }

    /// Whether something the cache holds of `chan` is in doubt because an offer for it was dropped
    /// ([`MessageCache::mark_suspect`]), in this process or, as the file records, an earlier one: a
    /// row no read that began after the latest drop has seen since, or a scope's head no read of
    /// that scope's newest end that began after it has listed since. A read of one scope, or of
    /// its newest few rows, lifts the doubt about exactly what it saw, and nothing else.
    ///
    /// Reads the file, so it blocks as every read does; nothing on a request's path calls it (the
    /// shadow decides on what it reads itself). When the file cannot be read, any drop counts.
    #[must_use]
    pub fn is_suspect(&self, chan: &ChanKey) -> bool {
        let memory = self.last_drop_ms(chan);
        match self.read(Some(chan), |connection| {
            reader::in_doubt(connection, chan, memory)
        }) {
            Read::Served(doubt) => doubt,
            Read::Off | Read::Moved | Read::Blocked | Read::Failed(_) => memory.is_some(),
        }
    }

    /// Whether every row's `search_text` was built by the current rendering rules. A search
    /// over a file that is still being rebuilt is partial.
    #[must_use]
    pub fn search_text_current(&self) -> bool {
        self.shared.search_text_current.load(Ordering::SeqCst)
    }

    /// What the writer has done, in numbers.
    #[must_use]
    pub fn stats(&self) -> CacheStats {
        self.shared.stats.snapshot()
    }

    /// The bytes the cache occupies on disk, its working files included.
    #[must_use]
    pub fn bytes_on_disk(&self) -> u64 {
        if self.shared.memory {
            // Occupied bytes: page_count × page_size (`#2846` D1).
            return self
                .current()
                .map_or(0, |inner| inner.readers.occupied_bytes());
        }
        file::bytes_on_disk(&self.path)
    }

    /// Whether this cache is the in-memory backing (`#2846`).
    #[must_use]
    pub fn is_ephemeral(&self) -> bool {
        self.shared.memory
    }

    /// Erase the whole file, then open a fresh one if `reopen`.
    ///
    /// 1. Uninstall the open file and bump the generation: new reads go upstream at once, and
    ///    every queued observation is stale.
    /// 2. Ask the writer to close. It discards what is queued, finishes its transaction, and
    ///    closes its connection.
    /// 3. Wait for reads in flight; after [`ERASE_GRACE`], interrupt their statements, and again
    ///    every [`ERASE_GRACE`] while one is still running.
    /// 4. Close both readers, then unlink the database and its working files and fsync the
    ///    directory.
    /// 5. If `reopen`, create and install a fresh file.
    ///
    /// The whole of it, reopening included, holds one lock: a second erase waits for the first
    /// to finish, and then erases whatever the first left.
    ///
    /// # Errors
    ///
    /// Only from reopening; the erase itself always completes.
    pub fn erase_file(&self, reopen: bool) -> Result<EraseReport, CacheError> {
        let _serial = lock(&self.erase_lock);
        let memory_bytes = if self.shared.memory {
            self.bytes_on_disk()
        } else {
            0
        };
        let taken = {
            let mut guard = self.inner.write().unwrap_or_else(PoisonError::into_inner);
            let taken = guard.take();
            self.shared.epochs.bump_generation();
            taken
        };
        if let Some(inner) = taken {
            let (ack, acked) = mpsc::channel();
            if self.control_on(&inner, Op::Close { ack }).is_some() {
                let _ = acked.recv_timeout(Duration::from_secs(60));
            }
            inner.join_writer();
            let mut last_interrupt = Instant::now();
            while Arc::strong_count(&inner) > 1 {
                if last_interrupt.elapsed() >= ERASE_GRACE {
                    inner.readers.interrupt_all();
                    last_interrupt = Instant::now();
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            drop(inner);
        }
        self.shared.seq.catch_up();
        self.shared.seq.set_busy(false);
        self.shared.budget.used.store(0, Ordering::SeqCst);
        // What the old writer had queued is gone, its drop records with it. The times stay in
        // memory, where they still judge what this process reads back, and a channel's first row
        // in the fresh file takes its time with it.
        for record in lock(&self.shared.drops).values_mut() {
            record.queued = false;
        }
        // A memory backing has no family to unlink: dropping the inner
        // above was the erase, and its bytes are the occupied measure.
        let bytes = if self.shared.memory {
            memory_bytes
        } else {
            file::unlink_family(&self.path)
        };
        // Nothing in the old file can be served any more, and a fresh one holds nothing: what
        // was waiting to be erased, or could not be, is moot.
        lock(&self.shared.erasing).clear();
        *lock(&self.shared.erase_failed) = Refused::default();
        if let Some(sweep) = lock(&self.shared.sweep).as_mut() {
            sweep.seq = 0;
        }
        if reopen {
            let fresh = if self.shared.memory {
                open_inner_memory(&self.shared)?
            } else {
                open_inner(&self.path, &self.shared)?
            };
            *self.inner.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(fresh));
            // Only now can the fresh file be offered anything: until it was installed, every offer
            // came back `Off`, recorded nowhere, and the feed vouches for nothing seen before.
            self.shared
                .fed_since_ms
                .store(self.shared.clock.now_ms(), Ordering::SeqCst);
        }
        Ok(EraseReport {
            bytes,
            reopened: reopen,
        })
    }

    #[cfg(test)]
    fn hook(&self, point: ReadPoint) {
        let taken = lock(&self.shared.read_hook).take();
        if let Some(mut hook) = taken {
            hook(point, self);
            let mut slot = lock(&self.shared.read_hook);
            if slot.is_none() {
                *slot = Some(hook);
            }
        }
    }

    /// Run a read against one of the reader connections, and serve its result only if no erase
    /// of the file (or of `chan`, when given) happened while it ran.
    ///
    /// The order matters. The channel's epoch is noted FIRST and only then is the channel checked
    /// for a pending erase: an erase holds the lock that check takes from before it bumps the
    /// epoch until it has recorded itself pending, so whatever moment it lands at, either the
    /// check sees it pending, or the epoch noted here is older than the one the read finds when
    /// its SQL is done. Checked the other way round, an erase landing between the two would leave
    /// a stale read looking current once the writer had applied it.
    pub(crate) fn read<T>(
        &self,
        chan: Option<&ChanKey>,
        work: impl FnMut(&rusqlite::Connection) -> rusqlite::Result<T>,
    ) -> Read<T> {
        #[cfg(test)]
        self.hook(ReadPoint::Start);
        let Some(inner) = self.current() else {
            return Read::Off;
        };
        let generation = inner.generation;
        let epoch = chan.map(|c| self.shared.epochs.epoch(c));
        #[cfg(test)]
        self.hook(ReadPoint::EpochTaken);
        if chan.is_some_and(|c| self.blocked(c)) {
            return Read::Blocked;
        }
        if self.shared.epochs.generation() != generation {
            return Read::Moved;
        }
        #[cfg(test)]
        self.hook(ReadPoint::Checked);
        self.shared.readers_in_use.fetch_add(1, Ordering::SeqCst);
        let result = inner.readers.with(work);
        self.shared.readers_in_use.fetch_sub(1, Ordering::SeqCst);
        drop(inner);
        #[cfg(test)]
        self.hook(ReadPoint::SqlDone);
        let moved = self.shared.epochs.generation() != generation
            || chan.is_some_and(|c| Some(self.shared.epochs.epoch(c)) != epoch);
        if moved {
            return Read::Moved;
        }
        if chan.is_some_and(|c| self.blocked(c)) {
            return Read::Blocked;
        }
        match result {
            Ok(value) => Read::Served(value),
            Err(error) => Read::Failed(schema::sqlite_code(&error)),
        }
    }

    /// [`MessageCache::read`] of one scope of `chan`, blocked as well while that scope is, before
    /// the SQL and after it.
    fn read_scope<T>(
        &self,
        chan: &ChanKey,
        scope_key: &str,
        work: impl FnMut(&rusqlite::Connection) -> rusqlite::Result<T>,
    ) -> Read<T> {
        if self.scope_blocked(chan, scope_key) {
            return Read::Blocked;
        }
        let read = self.read(Some(chan), work);
        if self.scope_blocked(chan, scope_key) {
            return Read::Blocked;
        }
        read
    }

    /// A scope's newest `limit` messages, oldest first.
    #[must_use]
    pub fn newest(&self, chan: &ChanKey, scope: &Scope, limit: usize) -> Read<Vec<CachedMessage>> {
        let scope_key = scope.key();
        self.read_scope(chan, &scope_key, |connection| {
            reader::newest(connection, chan, &scope_key, limit)
        })
    }

    /// One view's layout chunk (`#2426` R5a, [`crate::channel_layout`]): up to `limit` messages
    /// older than `before` (the newest when `None`), newest first, with the view's counts, in one
    /// snapshot; `excluded` left out of rows and counts alike, roots included (`#3453`). Blocked while
    /// the view's scope is (Main's, for [`layout::LayoutView::AllRows`]).
    #[must_use]
    pub fn layout(
        &self,
        chan: &ChanKey,
        view: &layout::LayoutView,
        before: Option<&str>,
        limit: usize,
        excluded: &Excluded,
    ) -> Read<layout::LayoutAnswer> {
        let scope_key = match view {
            layout::LayoutView::Scope(scope) => scope.key(),
            layout::LayoutView::AllRows => Scope::Main.key(),
        };
        self.read_scope(chan, &scope_key, |connection| {
            layout::read(connection, chan, view, before, limit, excluded)
        })
    }

    /// One message, if the cache holds it. Blocked while the scope it belongs to is.
    #[must_use]
    pub fn message(&self, chan: &ChanKey, id: &MessageId) -> Read<Option<CachedMessage>> {
        let read = self.read(Some(chan), |connection| {
            reader::message_and_home(connection, chan, id)
        });
        if let Read::Served(Some((_, home))) = &read {
            if self.scope_blocked(chan, home) {
                return Read::Blocked;
            }
        }
        read.map(|found| found.map(|(message, _)| message))
    }

    /// Which thread each of `ids` stands in, for the rows the cache holds
    /// (`#3453`). A row whose home scope is blocked is left out rather than
    /// blocking the whole answer, as [`Self::message`] refuses that one
    /// message: the caller treats an absent id as one the cache can't
    /// place, which is exactly what a blocked row is.
    #[must_use]
    pub fn threads_of(
        &self,
        chan: &ChanKey,
        ids: &[String],
    ) -> Read<HashMap<String, Option<String>>> {
        let read = self.read(Some(chan), |connection| {
            reader::threads_of(connection, chan, ids)
        });
        read.map(|rows| {
            rows.into_iter()
                .filter(|(_, _, home)| !self.scope_blocked(chan, home))
                .map(|(id, thread, _)| (id, thread))
                .collect()
        })
    }

    /// Which of `ids` the cache holds whole in `chan` (`#3462`), for a
    /// caller asking whether sources still link rather than reading
    /// them. A row whose home scope is blocked is left out rather than
    /// blocking the whole answer, as [`Self::message`] refuses that one
    /// message and [`Self::threads_of`] leaves its row out: a glossary
    /// source in a doubted thread dangles, and the rest of the snapshot
    /// still answers.
    #[must_use]
    pub fn held_whole_ids(&self, chan: &ChanKey, ids: &[String]) -> Read<HashSet<String>> {
        let read = self.read(Some(chan), |connection| {
            reader::held_whole_ids(connection, chan, ids)
        });
        read.map(|rows| {
            rows.into_iter()
                .filter(|(_, home)| !self.scope_blocked(chan, home))
                .map(|(id, _)| id)
                .collect()
        })
    }

    /// Held rows that might carry the fixed weekly title
    /// ([`reader::definition_title_candidates`], `#3470`). A row whose home
    /// scope is blocked is left out, as [`Self::threads_of`] leaves one out:
    /// the candidates aren't Main's alone, so blocking the whole read while
    /// Main is in doubt would discard a thread's rows nobody doubted, and
    /// a doubted thread's row would class its thread all the same.
    #[must_use]
    pub fn definition_title_candidates(&self, chan: &ChanKey) -> Read<Vec<CachedMessage>> {
        let read = self.read(Some(chan), |connection| {
            reader::definition_title_candidates(connection, chan)
        });
        read.map(|rows| {
            rows.into_iter()
                .filter(|(_, home)| !self.scope_blocked(chan, home))
                .map(|(row, _)| row)
                .collect()
        })
    }

    /// Everything `chan`'s classification can learn from the copy, in one
    /// snapshot ([`reader::classification_evidence`], `#3470`): title
    /// candidates, plausible held names, the transcript classes whole rows
    /// carry, and the joins for any of them plus the `threads` the caller
    /// already knew from the store.
    ///
    /// Blocked scopes take rows, never the records that class them
    /// (`#3468`). A row whose home is in doubt goes without discarding the
    /// rest — candidates and carried classes alike, so a blocked thread
    /// scope takes the trace entries that live there while the trace root
    /// standing in Main, which nobody doubted, still classes its thread —
    /// and a held root in a blocked home leaves its name rootless rather
    /// than taking the record with it. The name and its join stand even
    /// where the thread's own scope is blocked, though, because serving
    /// that thread's root as a Main row is deliberate: search withholds
    /// only the replies in doubt, and dropping the one piece of evidence
    /// that classes a forum root put it back into unasked search unmarked,
    /// on the index and the scan alike, while the trace root beside it
    /// stayed hidden through its carried class. Keeping the name classes
    /// the root and unblocks nothing. A classification only excludes rows
    /// and stamps the ones a read already handed it, while the reads that
    /// guard a thread scope — search's replies, the thread list and pins,
    /// [`Self::thread_facts`], [`Self::thread`] and
    /// [`Self::held_root_for_thread`] — check the blocks for themselves
    /// whatever a view knows, which is also why a blocked thread can't
    /// surface from a held owner reply here. A blocked forum trace does
    /// join the Transcripts index, as a trace whose Main root carries its
    /// class already did; the index names the thread, and opening it still
    /// goes through the blocked scope's own read. A blocked channel still
    /// refuses the read whole, erase and suspension included, so this is
    /// a doubted thread scope alone.
    #[must_use]
    pub fn classification_evidence(
        &self,
        chan: &ChanKey,
        threads: &[String],
    ) -> Read<CacheClassificationEvidence> {
        let read = self.read(Some(chan), |connection| {
            reader::classification_evidence(connection, chan, threads)
        });
        read.map(|raw| CacheClassificationEvidence {
            candidates: raw
                .candidates
                .into_iter()
                .filter(|(_, home)| !self.scope_blocked(chan, home))
                .map(|(row, _)| row)
                .collect(),
            held_names: self.kept_held_names(chan, raw.held_names),
            transcripts: raw
                .transcripts
                .into_iter()
                .filter(|(_, home)| !self.scope_blocked(chan, home))
                .map(|(carried, _)| carried)
                .collect(),
            joins: raw.joins,
        })
    }

    /// Held-name records with the blocked scopes applied to their roots
    /// alone, as [`Self::classification_evidence`] states them: the record
    /// classes a root Main still serves, while a root whose own home is in
    /// doubt shouldn't travel with it.
    fn kept_held_names(
        &self,
        chan: &ChanKey,
        records: Vec<reader::HeldNameRow>,
    ) -> Vec<(ThreadRecord, Option<CachedMessage>)> {
        records
            .into_iter()
            .map(|(record, root)| {
                let root = root
                    .filter(|(_, home)| !self.scope_blocked(chan, home))
                    .map(|(root, _)| root);
                (record, root)
            })
            .collect()
    }

    /// Plausible held names for `chan`, or for one thread of it
    /// ([`reader::held_name_records`], `#3470`), under
    /// [`Self::classification_evidence`]'s gates. The one-thread form is
    /// what live egress asks, where the whole channel's evidence is more
    /// than a frame should pay for.
    #[must_use]
    pub fn held_name_records(
        &self,
        chan: &ChanKey,
        thread: Option<&str>,
    ) -> Read<Vec<(ThreadRecord, Option<CachedMessage>)>> {
        let read = self.read(Some(chan), |connection| {
            reader::held_name_records(connection, chan, thread)
        });
        read.map(|records| self.kept_held_names(chan, records))
    }

    /// The `(thread_id, root_id)` joins the records name for `threads` and
    /// for `roots` ([`reader::thread_joins`], `#3470`). Classification
    /// alone, so a thread whose scope is blocked keeps its join, as
    /// [`Self::classification_evidence`]'s joins stand: a join places a
    /// root Main still serves, and it hands out no row of the thread.
    #[must_use]
    pub fn thread_joins(
        &self,
        chan: &ChanKey,
        threads: &[String],
        roots: &[MessageId],
    ) -> Read<Vec<(String, MessageId)>> {
        self.read(Some(chan), |connection| {
            reader::thread_joins(connection, chan, threads, roots)
        })
    }

    /// The thread record naming `root` as its root
    /// ([`reader::thread_by_root`], `#3470`): what live egress asks for a
    /// threadless root, and classification alone. A blocked thread scope
    /// therefore doesn't refuse it, where [`Self::thread`] still does,
    /// because this record is how egress learns the name that classes a
    /// root nobody doubted. The replies behind it aren't blocked in
    /// every read that could hand them out, much as that would be the
    /// tidier claim: a read of the thread's own scope refuses them, but
    /// layout guards `AllRows` with Main's block alone, a bridge reads
    /// its Flat scope whole, and label counts have no blocked-thread
    /// filter. Callers take the thread and root ids
    /// from it and serve none of it.
    #[must_use]
    pub fn thread_by_root(&self, chan: &ChanKey, root: &MessageId) -> Read<Option<ThreadRecord>> {
        self.read(Some(chan), |connection| {
            reader::thread_by_root(connection, chan, root)
        })
    }

    /// The whole root the file holds for `thread`, where the root row itself
    /// names it ([`reader::held_root_for_thread`], `#3470`). Blocked while
    /// the thread's scope is, or the root's home is.
    #[must_use]
    pub fn held_root_for_thread(
        &self,
        chan: &ChanKey,
        thread: &str,
    ) -> Read<Option<CachedMessage>> {
        let scope_key = Scope::Thread(thread.to_owned()).key();
        let read = self.read_scope(chan, &scope_key, |connection| {
            reader::held_root_for_thread(connection, chan, thread)
        });
        if let Read::Served(Some((_, home))) = &read {
            if self.scope_blocked(chan, home) {
                return Read::Blocked;
            }
        }
        read.map(|found| found.map(|(root, _)| root))
    }

    /// Whether the cache holds a tombstone for a message.
    #[must_use]
    pub fn tombstoned(&self, chan: &ChanKey, id: &MessageId) -> Read<bool> {
        self.read(Some(chan), |connection| {
            reader::tombstoned(connection, chan, id)
        })
    }

    /// The coverage intervals of one scope, oldest first.
    #[must_use]
    pub fn coverage(&self, chan: &ChanKey, scope: &Scope) -> Read<Vec<coverage::Interval>> {
        let scope_key = scope.key();
        self.read_scope(chan, &scope_key, |connection| {
            reader::coverage(connection, chan, &scope_key)
        })
    }

    /// Search what the cache holds of `chan`, newest first, and say how far back that proves
    /// anything: the view's [`coverage::Horizon`] at the channel's age limit, read in the same
    /// snapshot as the rows. `#521 server-side-search`. No route calls this yet; a route must
    /// first apply the serving rules [`sink::Sink::try_serve`] applies (the account the rows were
    /// read with, a suspended provider, a channel in doubt).
    #[must_use]
    pub fn search(
        &self,
        chan: &ChanKey,
        request: &search::SearchRequest<'_>,
    ) -> Read<search::SearchOutcome> {
        let cutoff_ms = self
            .shared
            .limits
            .cutoff_ms(&chan.channel_id, self.now_ms());
        let scope_key = request.view.horizon_scope().key();
        let memory_dropped_ms = self.last_drop_ms(chan);
        // The blocks as the read begins, so `test_rows` can withhold a
        // blocked reply without spending a slot on it (`#3468`). The map
        // below asks again, since a thread can fall into doubt while the
        // rows are being tested and safety outranks a full answer there.
        let blocked_threads = self.blocked_threads(chan);
        // `#604 server-side-search`: the index drives only while every row's text is folded as the
        // query is, and only for terms every match must hold that are rare in the channel.
        let required = if self.search_text_current() && !request.query.is_empty() {
            search::required_terms(request.query)
        } else {
            Vec::new()
        };
        self.read_scope(chan, &scope_key, |connection| {
            let snapshot = connection.unchecked_transaction()?;
            let indexed = match reader::chan_id(&snapshot, chan)? {
                Some(id) if !required.is_empty() => {
                    search::choose(&snapshot, id, &required)? == search::Path::Index
                }
                _ => false,
            };
            let (rows, more) = if indexed {
                let patterns: Vec<String> = required
                    .iter()
                    .map(|term| search::like_pattern(term))
                    .collect();
                reader::search_candidates(
                    &snapshot,
                    chan,
                    request.view.scope_sql(),
                    (request.from_ms, request.below_ms),
                    &patterns,
                    request.budget,
                    request.excluded,
                    request.transcripts,
                )?
            } else {
                reader::search_rows(
                    &snapshot,
                    chan,
                    request.view.scope_sql(),
                    (request.from_ms, request.below_ms),
                    request.budget,
                    request.excluded,
                    request.transcripts,
                )?
            };
            let intervals = reader::coverage(&snapshot, chan, &scope_key)?;
            let head = reader::head(&snapshot, chan, &scope_key)?;
            let dropped_ms = reader::dropped_ms(&snapshot, chan)?.max(memory_dropped_ms);
            let mut outcome = search::test_rows(rows, more, request, &blocked_threads);
            if indexed {
                // The index offered no row whose term lies past the cap, so the rows it may have
                // missed one in are counted over the whole stretch searched, not only those tested.
                outcome.capped = reader::capped_rows(
                    &snapshot,
                    chan,
                    request.view.scope_sql(),
                    outcome.resume_below_ms.unwrap_or(request.from_ms),
                    request.below_ms,
                    request.excluded,
                )?;
            }
            snapshot.finish()?;
            outcome.horizon = coverage::horizon(&intervals, head.as_ref(), cutoff_ms);
            outcome.indexed = indexed;
            Ok((outcome, dropped_ms))
        })
        .map(|(mut outcome, dropped_ms)| {
            // What a serve would not hand out is mostly not handed out here either (`#605
            // server-side-search`): a reply whose own thread is in doubt or being erased (the
            // scope read above is the view's, and a thread's block is its own), and a text only
            // a push brought, which may be a snippet. `test_rows` decided
            // both before the limit (`#3468`); this second look catches
            // only a thread that fell into doubt while the read ran, where
            // a short answer is the right price for not handing the reply
            // out. A row not seen since the latest offer
            // dropped for the channel is handed out and flagged instead (`#1533
            // vibe-talk-record-completeness`): the drop was channel-wide and names no row, so
            // withholding every older row hides the owner's own prompts indefinitely (thread
            // scopes are re-read only when opened or backfilled), while the flag keeps the
            // staleness honest — the dropped offer may have been this row's edit or deletion.
            let clear = |hit: &CachedMessage| {
                hit.message
                    .thread
                    .as_ref()
                    .filter(|thread| !thread.is_root)
                    .is_none_or(|thread| {
                        !self.scope_blocked(chan, &Scope::Thread(thread.id.clone()).key())
                    })
            };
            let before = outcome.hits.len() + outcome.transcript_hits.len();
            outcome.hits.retain(&clear);
            outcome.transcript_hits.retain(&clear);
            outcome.withheld += before - outcome.hits.len() - outcome.transcript_hits.len();
            outcome.dropped_ms = dropped_ms;
            outcome.stale = outcome
                .hits
                .iter()
                .chain(&outcome.transcript_hits)
                .filter(|hit| dropped_ms.is_some_and(|dropped| hit.observed_ms <= dropped))
                .count();
            outcome
        })
    }

    /// Every hashtag label the cache holds of `chan` in `view`, with how many messages
    /// carry it (`#1825 vibe-talk-hashtag-labels`). Derived from the held texts in one
    /// scan, like a search with no term; bounded by `budget` rows so a huge cache
    /// cannot make the Settings browse unbounded. Counts cover the held copy only —
    /// the page says "in loaded history", never all-time. `excluded`
    /// stands in the scan's SQL before its budget (`#3467`), typed and
    /// menu labels alike, since a menu label only ever counts through
    /// the row it was added to.
    #[must_use]
    pub fn label_counts(
        &self,
        chan: &ChanKey,
        view: search::SearchView,
        budget: usize,
        manual: &std::collections::HashMap<String, Vec<String>>,
        excluded: &Excluded,
    ) -> Read<LabelTally> {
        let scope_key = view.horizon_scope().key();
        self.read_scope(chan, &scope_key, |connection| {
            let snapshot = connection.unchecked_transaction()?;
            let (rows, _more) = reader::search_rows(
                &snapshot,
                chan,
                view.scope_sql(),
                (i64::MIN, i64::MAX),
                budget,
                excluded,
                &Excluded::default(),
            )?;
            snapshot.finish()?;
            // `#2279`: the menu-added labels merged in as serving merges them, so a message
            // carrying `#kvm` both typed and added counts once.
            let mut counts = LabelTally::default();
            let groups = crate::labels::GroupIndex::default();
            for row in &rows {
                let message = &row.message.message;
                let merged = crate::labels::merge(
                    &groups,
                    &message.content,
                    manual
                        .get(message.id.as_str())
                        .map_or(&[][..], Vec::as_slice),
                );
                for label in merged.labels {
                    *counts.hashtags.entry(label).or_insert(0) += 1;
                }
                for label in merged.plain {
                    *counts.plain.entry(label).or_insert(0) += 1;
                }
            }
            Ok(counts)
        })
    }

    /// Everyone who authored a held message of `chan` in `view`, plus everyone a
    /// held mention names (`#2870`), most recently active first and bounded to
    /// [`MENTION_PEOPLE_MAX`]. The scan is bounded by `budget` newest rows, as
    /// [`Self::label_counts`] is; a blocked thread's replies and partial push
    /// texts hand out nobody, as search withholds them.
    #[must_use]
    pub fn mention_people(
        &self,
        chan: &ChanKey,
        view: search::SearchView,
        budget: usize,
        excluded: &std::collections::HashSet<String>,
    ) -> Read<Vec<MentionPerson>> {
        let scope_key = view.horizon_scope().key();
        self.read_scope(chan, &scope_key, |connection| {
            let snapshot = connection.unchecked_transaction()?;
            let (rows, _more) = reader::search_rows(
                &snapshot,
                chan,
                view.scope_sql(),
                (i64::MIN, i64::MAX),
                budget,
                &Excluded::default(),
                &Excluded::default(),
            )?;
            snapshot.finish()?;
            Ok(rows)
        })
        .map(|rows| {
            let mut by_id: std::collections::HashMap<String, MentionPerson> =
                std::collections::HashMap::new();
            let mut name_at: std::collections::HashMap<String, i64> =
                std::collections::HashMap::new();
            for row in rows {
                if row.message.content_partial {
                    continue;
                }
                let message = &row.message.message;
                let thread_clear = message
                    .thread
                    .as_ref()
                    .filter(|t| !t.is_root)
                    .is_none_or(|t| !self.scope_blocked(chan, &Scope::Thread(t.id.clone()).key()));
                if !thread_clear {
                    continue;
                }
                let at = row.message.created_ms;
                let see =
                    |id: &str,
                     name: &str,
                     bot: bool,
                     by_id: &mut std::collections::HashMap<String, MentionPerson>,
                     name_at: &mut std::collections::HashMap<String, i64>| {
                        if id.is_empty() || name.is_empty() || excluded.contains(id) {
                            return;
                        }
                        let person = by_id.entry(id.to_owned()).or_insert_with(|| MentionPerson {
                            id: id.to_owned(),
                            name: name.to_owned(),
                            bot,
                            last_active_ms: at,
                        });
                        person.bot |= bot;
                        person.last_active_ms = person.last_active_ms.max(at);
                        if name_at.get(id).is_none_or(|seen| at >= *seen) {
                            person.name = name.to_owned();
                            name_at.insert(id.to_owned(), at);
                        }
                    };
                see(
                    message.author_id.as_str(),
                    &message.author,
                    message.author_is_bot,
                    &mut by_id,
                    &mut name_at,
                );
                for mention in &message.mentions {
                    see(&mention.id, &mention.name, false, &mut by_id, &mut name_at);
                }
            }
            let mut people: Vec<MentionPerson> = by_id.into_values().collect();
            people.sort_by(|a, b| {
                b.last_active_ms
                    .cmp(&a.last_active_ms)
                    .then_with(|| a.name.cmp(&b.name))
                    .then_with(|| a.id.cmp(&b.id))
            });
            people.truncate(MENTION_PEOPLE_MAX);
            people
        })
    }

    /// The replies of one thread, oldest first, when the copy held is the thread `root` (just read
    /// upstream) describes, and its claims were listed within `fresh_ms` and after the latest
    /// offer dropped for the channel, this process's or one the file records: see [`held`].
    /// `Served(None)` when it is not. Blocked while the thread's scope is. `#603
    /// server-side-search`.
    #[must_use]
    pub fn whole_thread(
        &self,
        chan: &ChanKey,
        root: &crate::held_replies::RootSays,
        fresh_ms: i64,
    ) -> Read<Option<Vec<Message>>> {
        let now_ms = self.now_ms();
        let cutoff_ms = self.shared.limits.cutoff_ms(&chan.channel_id, now_ms);
        let memory_dropped_ms = self.last_drop_ms(chan);
        let scope_key = Scope::Thread(root.thread_id.clone()).key();
        let want = usize::try_from(root.reply_count)
            .unwrap_or(usize::MAX)
            .saturating_add(2);
        self.read_scope(chan, &scope_key, |connection| {
            let snapshot = connection.unchecked_transaction()?;
            let rows = reader::newest(&snapshot, chan, &scope_key, want)?;
            let intervals = reader::coverage(&snapshot, chan, &scope_key)?;
            let head = reader::head_record(&snapshot, chan, &scope_key)?;
            let dropped_ms = reader::dropped_ms(&snapshot, chan)?.max(memory_dropped_ms);
            snapshot.finish()?;
            Ok(held::whole(
                held::Snapshot {
                    rows,
                    intervals: &intervals,
                    head,
                    cutoff_ms,
                    dropped_ms,
                    fresh_after_ms: now_ms.saturating_sub(fresh_ms),
                },
                root,
            ))
        })
    }

    /// What an around read of Slack's All may carry of the thread `thread_id`, whose root
    /// `root_id`, written at `root_ms`, is in its stretch (`#2426 vibe-talk-sparse-loading-program`):
    /// the thread's newest `limit` replies, as All's pages from the copy carry a thread, when reads
    /// listed every reply of it in their stretch ([`held::listed`], with no freshness asked: an
    /// around answer is as old as the claims it rests on, as a step back from the copy is). From
    /// the root up when that is all of them, and from the oldest of the `limit` up when the thread
    /// is longer. Not when a text a push brought is among them, nor when the thread's record counts
    /// more replies than are held and no listing of the whole thread since the count was learned
    /// accounts for the difference (the rule [`Self::thread_shortfall`] keeps). Blocked while the
    /// thread's scope is.
    #[must_use]
    pub fn around_replies(
        &self,
        chan: &ChanKey,
        thread_id: &str,
        (root_id, root_ms, root_counts): (&MessageId, i64, Option<u64>),
        limit: usize,
    ) -> Read<AroundReplies> {
        use rusqlite::OptionalExtension as _;
        let now_ms = self.now_ms();
        let cutoff_ms = self.shared.limits.cutoff_ms(&chan.channel_id, now_ms);
        let memory_dropped_ms = self.last_drop_ms(chan);
        let scope_key = Scope::Thread(thread_id.to_owned()).key();
        self.read_scope(chan, &scope_key, |connection| {
            let snapshot = connection.unchecked_transaction()?;
            // The root, and one more than the limit: the row that says the thread is longer.
            let rows = reader::newest(&snapshot, chan, &scope_key, limit.saturating_add(2))?;
            let intervals = reader::coverage(&snapshot, chan, &scope_key)?;
            let head = reader::head_record(&snapshot, chan, &scope_key)?;
            let dropped_ms = reader::dropped_ms(&snapshot, chan)?.max(memory_dropped_ms);
            let record = reader::thread(&snapshot, chan, thread_id)?;
            let counted_at: Option<i64> = match reader::chan_id(&snapshot, chan)? {
                Some(id) => snapshot
                    .query_row(
                        "SELECT verified_ms FROM thread WHERE chan = ?1 AND thread_id = ?2",
                        rusqlite::params![id, thread_id],
                        |row| row.get::<_, Option<i64>>(0),
                    )
                    .optional()?
                    .flatten(),
                None => None,
            };
            snapshot.finish()?;
            let mut replies: Vec<CachedMessage> = rows
                .into_iter()
                .filter(|row| {
                    row.message.id != *root_id
                        && row
                            .message
                            .thread
                            .as_ref()
                            .is_none_or(|thread| !thread.is_root)
                })
                .collect();
            let counted = record
                .and_then(|record| record.reply_count)
                .max(root_counts)
                .filter(|count| *count > 0);
            if replies.is_empty() {
                return Ok(if counted.is_some() {
                    AroundReplies::Unproven
                } else {
                    AroundReplies::None
                });
            }
            let longer = replies.len() > limit;
            if longer {
                replies.drain(..replies.len() - limit);
            }
            if replies.iter().any(|row| row.content_partial)
                || replies.first().is_some_and(|row| row.created_ms < root_ms)
            {
                return Ok(AroundReplies::Unproven);
            }
            let short = !longer
                && counted.is_some_and(|count| count > u64::try_from(replies.len()).unwrap_or(0));
            let from_ms = if longer {
                replies.first().map_or(root_ms, |row| row.created_ms)
            } else {
                root_ms
            };
            let proven = held::listed(
                &held::Snapshot {
                    rows: Vec::new(),
                    intervals: &intervals,
                    head,
                    cutoff_ms,
                    dropped_ms,
                    // A count no listing since accounts for leaves the thread unproven.
                    fresh_after_ms: if short {
                        counted_at.unwrap_or(i64::MAX)
                    } else {
                        i64::MIN
                    },
                },
                &replies,
                from_ms,
            );
            Ok(if proven {
                AroundReplies::Proven(replies)
            } else {
                AroundReplies::Unproven
            })
        })
    }

    /// Whether `thread_id`'s root counts more replies than the file holds, with the counts and
    /// the root's time, provider time, when the file holds it: `Some` only when it does and no
    /// listing proves the thread whole since the count was learned. `#708 vt-live-push`.
    ///
    /// A provider may count replies the file never keeps (a system event, a message with no
    /// author): a listing of the whole thread, from its root, that began after the count was last
    /// set therefore stands for the thread whatever the count says, so such a thread is not short
    /// for ever.
    #[must_use]
    pub fn thread_shortfall(
        &self,
        chan: &ChanKey,
        thread_id: &str,
    ) -> Read<Option<(u64, u64, Option<i64>)>> {
        let now_ms = self.now_ms();
        let cutoff_ms = self.shared.limits.cutoff_ms(&chan.channel_id, now_ms);
        let scope_key = Scope::Thread(thread_id.to_owned()).key();
        self.read_scope(chan, &scope_key, |connection| {
            let snapshot = connection.unchecked_transaction()?;
            let found = (|| -> rusqlite::Result<Option<(u64, u64, Option<i64>)>> {
                let Some(id) = reader::chan_id(&snapshot, chan)? else {
                    return Ok(None);
                };
                let Some(record) = reader::thread(&snapshot, chan, thread_id)? else {
                    return Ok(None);
                };
                let Some(counted) = record.reply_count.filter(|count| *count > 0) else {
                    return Ok(None);
                };
                let want = usize::try_from(counted)
                    .unwrap_or(usize::MAX)
                    .saturating_add(2);
                let rows = reader::newest(&snapshot, chan, &scope_key, want)?;
                let root_ms = record
                    .root_id
                    .as_ref()
                    .and_then(|root| rows.iter().find(|row| row.message.id == *root))
                    .map(|row| row.created_ms)
                    .or_else(|| {
                        crate::slack::ids::ts_micros(thread_id).map(|micros| micros / 1000)
                    });
                let held = rows
                    .iter()
                    .filter(|row| {
                        row.message
                            .thread
                            .as_ref()
                            .is_none_or(|thread| !thread.is_root)
                    })
                    .count();
                let held = u64::try_from(held).unwrap_or(u64::MAX);
                if held >= counted {
                    return Ok(None);
                }
                let counted_at: Option<i64> = snapshot
                    .query_row(
                        "SELECT verified_ms FROM thread WHERE chan = ?1 AND thread_id = ?2",
                        rusqlite::params![id, thread_id],
                        |row| row.get(0),
                    )
                    .ok();
                let intervals = reader::coverage(&snapshot, chan, &scope_key)?;
                let head = reader::head_record(&snapshot, chan, &scope_key)?;
                // As a held thread is proven whole (`held::whole`): below the head's settled top
                // by claims reaching down to the root, and in the unsettled band above it by the
                // latest read of the newest end, its listing begun at or below where the thread
                // enters the band; each since the count was learned.
                let whole_since = match (head, root_ms, counted_at) {
                    (Some(record), Some(root_ms), Some(counted_at)) => {
                        let top = record.head.settled_top();
                        let below = root_ms >= top
                            || coverage::horizon(&intervals, Some(&record.head), cutoff_ms)
                                .is_some_and(|horizon| {
                                    horizon.from_ms <= root_ms && horizon.as_of_ms >= counted_at
                                });
                        let band = record
                            .checked_from_ms
                            .is_some_and(|from| from <= root_ms.max(top));
                        below && band && record.checked_ms >= counted_at
                    }
                    _ => false,
                };
                Ok((!whole_since).then_some((held, counted, root_ms)))
            })()?;
            snapshot.finish()?;
            Ok(found)
        })
    }

    /// The head of one scope, if a read of its newest end has landed.
    #[must_use]
    pub fn head(&self, chan: &ChanKey, scope: &Scope) -> Read<Option<coverage::Head>> {
        let scope_key = scope.key();
        self.read_scope(chan, &scope_key, |connection| {
            reader::head(connection, chan, &scope_key)
        })
    }

    /// The scopes a message is listed in. Blocked while any of them is.
    #[must_use]
    pub fn memberships(&self, chan: &ChanKey, id: &MessageId) -> Read<Vec<Scope>> {
        let read = self.read(Some(chan), |connection| {
            reader::memberships(connection, chan, id)
        });
        if let Read::Served(scopes) = &read {
            if scopes
                .iter()
                .any(|scope| self.scope_blocked(chan, &scope.key()))
            {
                return Read::Blocked;
            }
        }
        read
    }

    /// A thread record. Blocked while the thread's scope is.
    #[must_use]
    pub fn thread(&self, chan: &ChanKey, thread_id: &str) -> Read<Option<ThreadRecord>> {
        let scope_key = Scope::Thread(thread_id.to_owned()).key();
        self.read_scope(chan, &scope_key, |connection| {
            reader::thread(connection, chan, thread_id)
        })
    }

    /// The `limit` threads of a channel with the latest activity this view may list, each with
    /// its held root, newest first: what a thread list put together from the file lists.
    /// `excluded` and a blocked thread scope leave the SQL before the limit does, and
    /// [`ThreadList::has_more`] says whether a further listable thread remains (`#3470`): the
    /// list has no cursor, so a limit a hidden thread filled used to strand everything under
    /// it. Blocked while Main is (the roots are Main's). `#614 timeline-read-failures`.
    #[must_use]
    pub fn thread_list(
        &self,
        chan: &ChanKey,
        limit: usize,
        excluded: &Excluded,
    ) -> Read<ThreadList> {
        let blocked = self.blocked_threads(chan);
        self.read_scope(chan, &Scope::Main.key(), |connection| {
            reader::thread_list(connection, chan, limit, excluded, &blocked)
        })
    }

    /// One keyset page of `chan`'s effectively pinned threads, newest activity first:
    /// explicit pin records (`explicit`, as `(thread_id, pinned, updated_ms)`) plus
    /// bang-bound defaults resolved against held roots, minus recorded unpins and
    /// `excluded` (the view's set, `#3453`); `no_bang` threads get no bang default
    /// whatever the view shows. Every pin
    /// is listed at the best level the file supports — record and root, root only,
    /// record only, or bare by its pin time — and `complete` says when the set may
    /// be short. Blocked while Main is; a thread whose own scope is blocked is left
    /// out and the answer marked incomplete. `#2919 thread-picker-pinned-paging`.
    #[must_use]
    pub fn pinned_threads(
        &self,
        chan: &ChanKey,
        explicit: &[(String, bool, i64)],
        excluded: &Excluded,
        no_bang: &Excluded,
        limit: usize,
        before: Option<(i64, &str)>,
    ) -> Read<PinnedThreads> {
        let blocked = self.blocked_threads(chan);
        self.read_scope(chan, &Scope::Main.key(), |connection| {
            reader::pinned_threads(
                connection, chan, explicit, excluded, no_bang, &blocked, limit, before,
            )
        })
    }

    /// The replies this file holds for each of `thread_ids`, in ONE indexed read
    /// (`message_by_thread`): what a serve-time thread summary is counted from (`#1986
    /// vibe-talk-one-page-complete-rows`). A thread whose scope is blocked contributes no
    /// fact, as a blocked thread is left out of the list itself. Threads the file holds no
    /// replies for are absent, never present-and-empty.
    #[must_use]
    pub fn thread_facts(&self, chan: &ChanKey, thread_ids: &[String]) -> Read<Vec<ThreadFact>> {
        let ids: Vec<String> = thread_ids
            .iter()
            .filter(|id| !self.scope_blocked(chan, &Scope::Thread((*id).clone()).key()))
            .cloned()
            .collect();
        self.read_scope(chan, &Scope::Main.key(), |connection| {
            reader::thread_facts(connection, chan, &ids)
        })
    }

    /// Held root pins for `agents` newer than `after_ms`, newest first, from one bounded
    /// scan ([`reader::bang_pins`]): what a serve-time binding is superseded by (`#2812`).
    /// Also how many rows the scan examined, at most [`MAX_PIN_SCAN_ROWS`]. A pin in a
    /// blocked thread scope contributes nothing, as a blocked thread is left out of the list
    /// itself.
    #[must_use]
    pub fn bang_pins(
        &self,
        chan: &ChanKey,
        after_ms: i64,
        agents: &std::collections::HashSet<String>,
        excluded: &Excluded,
    ) -> Read<(Vec<BangPin>, usize)> {
        let read = self.read_scope(chan, &Scope::Main.key(), |connection| {
            reader::bang_pins(connection, chan, after_ms, agents, excluded)
        });
        read.map(|(pins, examined)| {
            (
                pins.into_iter()
                    .filter(|pin| {
                        !self.scope_blocked(chan, &Scope::Thread(pin.thread_id.clone()).key())
                    })
                    .collect(),
                examined,
            )
        })
    }

    /// How many threads this file holds for `chan`, and the latest activity among them: see
    /// [`reader::thread_totals`], leaving `excluded` threads out. Blocked while Main is,
    /// as the thread list is.
    #[must_use]
    pub fn thread_totals(&self, chan: &ChanKey, excluded: &Excluded) -> Read<(u64, Option<i64>)> {
        self.read_scope(chan, &Scope::Main.key(), |connection| {
            reader::thread_totals(connection, chan, excluded)
        })
    }

    /// Thread records [`Self::thread_list`] cannot list: rootless, and rooted ones counted at
    /// no replies with none held for them either, under the list's own held-reply rescue
    /// ([`reader::thread_unlisted`]), with `excluded` threads in neither count. `#2845
    /// discord-all-cache-answer`.
    #[must_use]
    pub fn thread_unlisted(&self, chan: &ChanKey, excluded: &Excluded) -> Read<(u64, u64)> {
        self.read_scope(chan, &Scope::Main.key(), |connection| {
            reader::thread_unlisted(connection, chan, excluded)
        })
    }

    /// Whether `thread`'s scope is blocked. `#614 timeline-read-failures`.
    #[must_use]
    pub fn thread_blocked(&self, chan: &ChanKey, thread: &str) -> bool {
        self.scope_blocked(chan, &Scope::Thread(thread.to_owned()).key())
    }

    /// The writer connection's pragmas, the checkpointer's, then each reader's.
    #[cfg(test)]
    pub(crate) fn probe_pragmas(&self) -> Vec<Vec<(String, String)>> {
        let mut all = Vec::new();
        let (reply, answer) = mpsc::channel();
        self.control(Op::Probe { reply });
        all.extend(
            answer
                .recv_timeout(Duration::from_secs(10))
                .expect("writer answered"),
        );
        if let Some(inner) = self.current() {
            all.extend(inner.readers.each(|c| Ok(probe(c))).expect("readers"));
        }
        all
    }

    /// Hold the writer still until the returned sender is dropped or sent to. Returns once the
    /// writer has stopped.
    #[cfg(test)]
    pub(crate) fn pause_writer(&self) -> mpsc::Sender<()> {
        let (paused, stopped) = mpsc::channel();
        let (resume, resumed) = mpsc::channel();
        self.control(Op::Pause {
            paused,
            resume: resumed,
        })
        .expect("a writer to pause");
        stopped
            .recv_timeout(Duration::from_secs(10))
            .expect("the writer paused");
        resume
    }

    /// Stop the writer as if it had died: the file stays open for reading, and nothing offered or
    /// asked for is applied any more.
    #[cfg(test)]
    pub(crate) fn stop_writer(&self) {
        if let Some(inner) = self.current() {
            let (ack, acked) = mpsc::channel();
            if self.control_on(&inner, Op::Close { ack }).is_some() {
                let _ = acked.recv_timeout(Duration::from_secs(10));
            }
            inner.join_writer();
        }
    }

    /// Run `hook` at every [`ReadPoint`] of every read, until replaced.
    #[cfg(test)]
    pub(crate) fn set_read_hook(&self, hook: Option<ReadHook>) {
        *lock(&self.shared.read_hook) = hook;
    }

    /// The bytes the queue's budget holds now.
    #[cfg(test)]
    pub(crate) fn queued_bytes(&self) -> usize {
        self.shared.budget.used.load(Ordering::SeqCst)
    }

    /// What the whole file holds, in counts.
    #[must_use]
    pub fn counts(&self) -> Read<Counts> {
        self.read(None, reader::counts)
    }

    /// Where the full-history walk of one channel stands, if it has begun. `#595
    /// cache-full-history`.
    #[must_use]
    pub fn frontier(&self, chan: &ChanKey) -> Read<Option<Frontier>> {
        self.read(Some(chan), |connection| reader::frontier(connection, chan))
    }

    /// What the file holds of each channel. `#595 cache-full-history`.
    #[must_use]
    pub fn channel_stats(&self) -> Read<Vec<ChannelStats>> {
        self.read(None, reader::channel_stats)
    }

    /// What the file holds of one channel, through its time index alone. `#602
    /// history-settings-and-limits`.
    #[must_use]
    pub fn channel_stats_of(&self, chan: &ChanKey) -> Read<Option<ChannelStats>> {
        self.read(Some(chan), |connection| {
            reader::channel_stats_of(connection, chan)
        })
    }

    /// What a shadow evaluation reads of `chan` ([`shadow::Query`]), all of it in one snapshot of
    /// the file, so that a batch committed while it runs is either wholly in it or not at all.
    /// Checked as every read is, and [`Read::Blocked`] while the scope it reads, or the scope the
    /// message it found belongs to, is. `excluded` decides `has_threads` alone
    /// ([`reader::shadow_view`]); the rows stay raw.
    #[must_use]
    pub fn shadow_view(
        &self,
        chan: &ChanKey,
        query: &shadow::Query,
        excluded: &Excluded,
    ) -> Read<shadow::View> {
        let work = |connection: &rusqlite::Connection| {
            reader::shadow_view(connection, chan, query, excluded)
        };
        let read = match query.scope() {
            Some(scope) => self.read_scope(chan, &scope.key(), work),
            None => self.read(Some(chan), work),
        };
        if let Read::Served(view) = &read {
            if view
                .home
                .as_ref()
                .is_some_and(|home| self.scope_blocked(chan, &home.key()))
            {
                return Read::Blocked;
            }
        }
        read
    }

    /// The milliseconds of message time the coverage of every listed channel's own timeline (its
    /// `main` and `flat` scopes, not its threads) spans, summed over the channels: how much
    /// history the file has proven it holds whole. For the diagnostics report.
    #[must_use]
    pub fn covered_ms(&self) -> Read<i64> {
        self.read(None, reader::covered_ms)
    }

    /// How many channels and scopes are blocked now, access to them in doubt. Suspended
    /// providers are not counted here.
    #[must_use]
    pub fn blocks(&self) -> usize {
        let blocks = lock(&self.shared.blocks);
        blocks.channels.len() + blocks.scopes.len()
    }

    /// The earliest message time any scope's coverage starts at, across the whole file, in
    /// milliseconds since the Unix epoch: for the status Settings shows. `None` with no coverage.
    #[must_use]
    pub fn oldest_covered(&self) -> Read<Option<i64>> {
        self.read(None, reader::oldest_covered)
    }
}

/// How long [`MessageCache::close`] waits for handles on the writer to go away before it
/// fails loudly instead of waiting for ever: the host's shared hang backstop (120 s, as in
/// `browser_waits.py`'s `HANG_BACKSTOP_MS`). A hang backstop only: the wait itself is on the
/// handles reaching none, never on this duration, and on a hot host a legitimate in-flight
/// read gets the whole of it.
const CLOSE_BACKSTOP: Duration = Duration::from_secs(120);

impl MessageCache {
    /// Close this cache: stop its writer and release the file lock, before returning.
    ///
    /// Reads in flight are interrupted at once and again every [`ERASE_GRACE`] while one is
    /// still running, as in [`MessageCache::erase_file`]; the wait is then on every handle
    /// taken from `current()` being dropped, however long the holders take. No handle from
    /// `current()` escapes a public call — each is held only for the length of that call — so
    /// a caller never waits on itself; a holder on another thread ends its read (served or
    /// interrupted) and drops its handle, and the close completes. If a handle is still held
    /// after [`CLOSE_BACKSTOP`], the close fails naming how many, and this cache still holds
    /// its file lock: no reopen can slip in beside the still-running writer. Dropping the
    /// cache then is the one release on that path, and it is never silent (see
    /// [`Drop for MessageCache`]).
    ///
    /// Closing is idempotent, and a closed cache serves nothing: its other handles read as
    /// off. Dropping a cache closes it the same way.
    ///
    /// # Errors
    ///
    /// [`CacheError::Filesystem`] when a writer handle outlives the backstop.
    pub fn close(&self) -> Result<(), CacheError> {
        self.close_within(CLOSE_BACKSTOP)
    }

    /// [`MessageCache::close`] with a caller-chosen backstop, so a test can hold a handle
    /// past a short backstop instead of waiting out the shared one.
    fn close_within(&self, backstop: Duration) -> Result<(), CacheError> {
        let taken = self
            .inner
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(inner) = taken {
            inner.readers.interrupt_all();
            let started = Instant::now();
            let mut last_interrupt = Instant::now();
            while Arc::strong_count(&inner) > 1 {
                if started.elapsed() >= backstop {
                    return Err(CacheError::Filesystem(format!(
                        "the message cache at {} did not close: {} handle(s) still hold \
                         its writer after {}s",
                        self.path.display(),
                        Arc::strong_count(&inner) - 1,
                        backstop.as_secs(),
                    )));
                }
                if last_interrupt.elapsed() >= ERASE_GRACE {
                    inner.readers.interrupt_all();
                    last_interrupt = Instant::now();
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            drop(inner);
        }
        drop(lock(&self._lock).take());
        Ok(())
    }
}

impl Drop for MessageCache {
    fn drop(&mut self) {
        // On a failed close the writer is still running (its last handle joins it when that
        // handle drops). The drop still releases the file lock as the fields drop — a dead
        // cache must not hold a path hostage for the process's life — and says so in one
        // line naming how many handles kept the writer alive, never silently.
        if let Err(error) = self.close() {
            tracing::warn!(
                "{error}; the dropped cache releases its file lock and its writer stops \
                 when the last handle on it drops"
            );
        }
    }
}

/// Open the file at `path` for `shared`: create it `0600` if absent, recognise it, rebuild one of
/// ours that cannot be used, start its writer, and open its readers.
fn open_inner(path: &Path, shared: &Arc<Shared>) -> Result<Inner, CacheError> {
    let mut rebuilt = false;
    let connection = loop {
        file::create_if_absent(path).map_err(CacheError::Filesystem)?;
        let header = schema::read_header(path).map_err(|e| {
            CacheError::Filesystem(format!("cannot read {}: {}", path.display(), e.kind()))
        })?;
        let connection = writer::open_connection(path)?;
        match schema::prepare_writer(&connection, header, schema::STEPS) {
            Ok(()) => break connection,
            Err(schema::Refusal::Foreign(reason)) => return Err(CacheError::Foreign(reason)),
            Err(schema::Refusal::Sqlite(code)) => return Err(CacheError::Sqlite(code)),
            Err(schema::Refusal::Rebuild(reason)) => {
                drop(connection);
                if rebuilt {
                    return Err(CacheError::Sqlite(reason));
                }
                tracing::warn!(
                    reason = reason.as_str(),
                    "the message cache file cannot be used by this build; erasing and rebuilding it"
                );
                file::unlink_family(path);
                rebuilt = true;
            }
        }
    };
    for member in file::family(path).iter().take(3) {
        file::restrict(member);
    }
    let current = writer::search_text_version(&connection)
        .is_some_and(|version| version == search_text::stored_version(shared.search_text.as_ref()));
    shared.search_text_current.store(current, Ordering::SeqCst);
    let readers = reader::Readers::open(path)?;
    spawn_inner(connection, readers, path, shared, None)
}

/// Open a fresh shared-cache in-memory database (`#2846` D1): the anchor
/// connection is opened first and held by the inner for its whole lifetime,
/// so the database survives the writer thread and dies with the inner.
fn open_inner_memory(shared: &Arc<Shared>) -> Result<Inner, CacheError> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let serial = NEXT.fetch_add(1, Ordering::SeqCst);
    let uri = format!(
        "file:vtmc-{}-{serial}?mode=memory&cache=shared",
        std::process::id()
    );
    let anchor = rusqlite::Connection::open_with_flags(
        &uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
            | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX
            | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| CacheError::Sqlite(schema::sqlite_code(&e)))?;
    schema::prepare_memory(&anchor, schema::STEPS).map_err(|refusal| match refusal {
        schema::Refusal::Sqlite(code) => CacheError::Sqlite(code),
        schema::Refusal::Foreign(reason) => CacheError::Foreign(reason),
        schema::Refusal::Rebuild(reason) => CacheError::Sqlite(reason),
    })?;
    shared.search_text_current.store(true, Ordering::SeqCst);
    let connection = writer::open_connection_uri(&uri)?;
    let readers = reader::Readers::open_uri(&uri)?;
    spawn_inner(
        connection,
        readers,
        Path::new("message-cache-memory"),
        shared,
        Some(anchor),
    )
}

/// Start the writer thread over prepared connections and build the inner.
fn spawn_inner(
    connection: rusqlite::Connection,
    readers: reader::Readers,
    path: &Path,
    shared: &Arc<Shared>,
    anchor: Option<rusqlite::Connection>,
) -> Result<Inner, CacheError> {
    let (tx, rx) = mpsc::channel::<Envelope>();
    let generation = shared.epochs.generation();
    let thread_shared = Arc::clone(shared);
    let thread_path = path.to_owned();
    let (started, ready) = mpsc::channel::<()>();
    let handle = std::thread::Builder::new()
        .name("message-cache-writer".to_owned())
        .spawn(move || {
            writer::run(
                connection,
                &rx,
                &thread_shared,
                &thread_path,
                generation,
                &started,
            );
        })
        .map_err(|e| {
            CacheError::Filesystem(format!("cannot start the cache writer: {}", e.kind()))
        })?;
    // The writer's first steps (turning FTS secure-delete back on, finding work a crash left)
    // are done before anything can be offered.
    let _ = ready.recv_timeout(Duration::from_secs(30));
    Ok(Inner {
        generation,
        tx: Mutex::new(Some(tx)),
        readers,
        writer: Mutex::new(Some(handle)),
        _anchor: anchor.map(Mutex::new),
    })
}

#[cfg(test)]
mod coverage_race_tests;
#[cfg(test)]
pub(crate) mod fixtures;
#[cfg(test)]
mod model_tests;
#[cfg(test)]
mod privacy_tests;
#[cfg(test)]
mod race_tests;
#[cfg(test)]
mod shadow_tests;
#[cfg(test)]
mod tests;
