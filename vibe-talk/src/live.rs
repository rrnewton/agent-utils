//! Inbound chat ingestion, and the fan-out that lets a page be TOLD rather than have to ask.
//!
//! Native Discord uses its Gateway for new messages in configured channels and their visible
//! threads. Slack can receive its own stream records through `/api/v1/live/tail`. Both use the
//! same [`LiveHub`] as the REST poller and the authenticated `/api/v1/live/events` adapter. A
//! create from a Gateway or stream record and a later poll of it publish once, with an update
//! only when the polled copy adds something. Content-free `/api/v1/live/hints` wake the poller's
//! cursor, which remains available for recovery.
//!
//! ## What polling costs, stated plainly
//!
//! It multiplies this server's Discord request volume by one request per channel per interval,
//! forever, whether or not anybody is listening. (A provider that reads channel heads natively,
//! Discord itself among them, spends one head read per tick on its quiet channels instead, and
//! pages only the channels that moved: remote-ops-audit W12, see `quiet_channels`.) A 429 is no
//! longer simply passed on: the client obeys Discord's `Retry-After` within a bounded budget, and
//! only a limit it could not clear reaches this loop — see [`crate::discord::ratelimit`]. That
//! makes a tick cheaper to get wrong, not free. So polling is still **off unless configured**
//! (`discord.live_poll_seconds`, default 0), the interval still has a floor the configuration
//! refuses to go below, and a failing channel still backs off rather than hammering — see
//! [`backoff`]. Adapter authentication is separately opt-in with `ingest.token`; full pushed
//! events remain refused for a provider this server polls, while content-free hints safely wake
//! that poller without bypassing its backoff.
//!
//! A rate limit and any other failure slow down differently, and each slows only its own channel
//! (`#3215 delivery-latency`): a rate-limited channel is due again one second after the
//! `Retry-After` the provider named, never an exponential multiple of the poll interval, while
//! any other failure takes [`backoff`]'s capped doubling for that channel alone. Healthy channels
//! keep the configured cadence and hints for them are not held behind a failing neighbour.
//!
//! **The backoff is not decoration, and it is not left to be read.** [`poll_forever`] sleeping longer
//! after a failure is pinned by a test that measures the loop's own elapsed time against a healthy
//! control, because deleting the one line that applies it changes no other assertion in this
//! suite: a hammering loop still fetches, still publishes and still recovers.
//!
//! ## What a busy channel costs, also stated plainly
//!
//! A tick walks FORWARD from its cursor with Discord's `after` parameter rather than re-reading
//! the most recent window, which is the difference between "at most `limit` messages per tick get
//! through" and "nothing is ever skipped". Reading the newest `limit` messages and then moving the
//! cursor to the newest of them SILENTLY DROPS everything in between when a channel produces more
//! than `limit` in one interval — no gap, no warning, and a page and an agent that are simply
//! missing lines.
//!
//! Forward paging cannot lose them: whatever is not read this tick is still after the cursor on
//! the next one. What it can do is fall behind, so the work per tick is bounded at
//! [`MAX_PAGES_PER_TICK`] pages and [`Tick::backlog`] says when that bound is what stopped it. The
//! loop logs that, once, on the way into it.
//!
//! # Decision two: the PAGE keeps the ElevenLabs conversation socket
//!
//! A message arriving in Discord should be able to reach a live voice conversation. Someone has to
//! hold the socket that carries it, and today that is the browser: this server only mints a signed
//! URL (`GET /api/v1/signed-url`) and holds no per-conversation vendor state at all. The page
//! decides what to do with the arrival — say nothing, summarise it, or read it out — and sends the
//! turn itself; nothing about that choice is known here.
//!
//! It stays that way. Moving the socket server-side would turn vibe-talk into an always-connected,
//! BILLED conversation holder — a process whose cost accrues while nobody is in the car — and it
//! would put third-party channel text on a vendor socket that no human is currently looking at.
//!
//! **The cost of that decision, said out loud: an arriving message reaches the agent only while
//! the page is open.** Close the tab and the channel keeps moving, this server keeps ingesting,
//! and the agent hears nothing until somebody opens the app again and asks. That is a real
//! limitation, and the page says so rather than implying a relay that is not running.
//!
//! # Self-posted messages
//!
//! [`crate::ops::reply`] posts as the bot, and the poller then reads that post back like any
//! other message. Relaying it into the conversation would let the agent hear its own reply and
//! answer it, which is a feedback loop that spends money. So every id this server itself posted
//! is recorded here ([`LiveHub::note_self_posted`]) and travels with the published message as
//! [`LiveMessage::self_posted`]. It is deliberately NOT an author comparison: this server does
//! not know its own bot's user id — [`crate::discord::http::HttpDiscordClient`] never calls
//! `/users/@me` — so an author check would be a guess.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

use tokio::sync::{broadcast, watch};

use crate::chat::{ChatClient, ChatError, LiveRead};
use crate::contract::{LiveDeleteEvent, LiveMessageEvent, LiveResetEvent};
use crate::model::{sort_oldest_first, ChannelId, ChannelInfo, Message, MessageId, Reaction};
use crate::state::AppState;

/// How many published messages each channel keeps for replay after a dropped connection.
///
/// A bound rather than a history: this is a RECONNECTION aid, not storage. A page that has been
/// away longer than this re-reads the channel through `/messages` instead, which is why the
/// stream ends with `event: reset` rather than quietly resuming short.
pub const REPLAY_TAIL: usize = 200;

/// How many real surfacings this process remembers (`#3470`). Weekly
/// threads and the owner's replies in them, so this is years of them; the
/// bound only keeps a long-lived process honest.
const SURFACED_MEMORY: usize = 2_048;

/// How many joined threads this process remembers, ordinary ones included
/// (`#3470`). Far wider than [`SURFACED_MEMORY`] and separate from it,
/// because every landed post notes one and none of them may evict a real
/// surfacing.
const JOINED_MEMORY: usize = 8_192;

/// How far behind a subscriber may fall before it is told to re-read.
///
/// Small on purpose. A subscriber this far behind is not going to catch up by being given more
/// buffer, and silently dropping messages into a gap is the one outcome this stream must not
/// produce.
pub const BROADCAST_CAPACITY: usize = 64;

/// How many published events the stream of every channel keeps for a page that reconnects.
///
/// `#337 voice-relay-silent`. More than one channel's [`REPLAY_TAIL`] would need, because every
/// channel's events share it: a call whose stream dropped for a few seconds should get back what
/// it missed in all of them, and a cursor that has fallen out of this is answered with a reset,
/// never a short replay.
pub const ALL_TAIL: usize = 512;

/// How far behind a subscriber to the stream of every channel may fall before it is told so.
///
/// Larger than [`BROADCAST_CAPACITY`] for the reason [`ALL_TAIL`] is: one poll tick of one busy
/// channel can publish a few hundred messages at once, and every channel's arrive here.
pub const ALL_BROADCAST_CAPACITY: usize = 256;

/// How many self-posted ids are remembered, across all channels.
///
/// Bounded because it is a de-duplication window, not a record: the only thing that ever consults
/// it is a message arriving from a poll seconds after this server posted it.
pub const SELF_POSTED_MEMORY: usize = 256;

/// How many adapter event ids are remembered per channel for retry de-duplication.
///
/// This is deliberately larger than [`REPLAY_TAIL`]: an adapter may retry an acknowledged event
/// after it has fallen out of a reconnecting browser's tail, and that retry must still be a no-op.
/// It is nevertheless a bound rather than durable storage. Adapters must give every distinct
/// create, update, and delete its own stable id and retry the same id only for the same event.
pub const INGEST_DEDUPE_MEMORY: usize = 1_024;

/// Largest accepted adapter event id, in bytes.
pub const MAX_EVENT_ID_BYTES: usize = 256;

/// Namespace that keeps an adapter's numeric event id from being mistaken for a message cursor.
const INGEST_EVENT_PREFIX: &str = "push:";

/// How many created messages per channel the hub remembers, with the copy each was published
/// with. `#452 slack-live-ingest`.
///
/// Two producers may now publish the same new message: a provider's event stream pushes it with
/// its text, and the poller's walk forward reads it again moments later. Whichever comes second
/// finds it here and publishes nothing new: the poller's copy goes out as an update only when it
/// says something the pushed one did not (a file, a reaction, a name the stream did not carry).
/// A window over the recently created messages, not a record: the poller follows the stream by
/// one poll interval, and a channel creates far fewer than this many messages in one.
pub const CREATED_MEMORY: usize = 512;

/// How many publishes the hub holds while the state store can't answer the
/// classification that would tell a vetoed trace reply from a real
/// transcript (`#3470`). The same bound `own_read::Sightings` keeps, and
/// for the same reason: a brief outage is the case being covered, while
/// one long enough to fill this has stopped being a queue's problem. The
/// total is the only thing that's global, though. One entry stands for
/// each waiting message, and the bound takes from the channel holding the
/// most and then from that channel's largest thread
/// ([`HeldPublishes::bound`]), which protects an answer from concentrated
/// transcript traffic rather than from every shape of it. Thousands of
/// entries in one trace thread, and a quiet channel beside a busy one,
/// both keep their answer, since the traffic that filled the queue is the
/// traffic that pays. Ties are where it stops helping: singleton threads
/// or singleton channels all tie at one and the oldest entry goes, which
/// is the answer where it came first, and an answer whose own thread is
/// the largest can go the same way. Real trace traffic grows its threads,
/// so neither shape looks likely, and neither is promised away here. The
/// channel of anything it does let go is marked unreconciled, so a page
/// hears that its copy may be missing messages rather than reading a
/// short channel as a whole one.
const HELD_PUBLISH_MEMORY: usize = 4_096;

/// Why a channel the held-publish bound dropped something from isn't
/// presented as complete. The sentence carries its own expiry, because
/// nothing this process does later proves the recovery: the poller's
/// cursor and its thread places have already moved past what the queue let
/// go, a relist reads the newest page and recently active threads alone,
/// and an ingest channel has no read at all. A hot walk is asked for when
/// the bound drops something, and it may well refill the copy, but no
/// completion signal reaches the hub to say so.
const HELD_PUBLISH_DROPPED: &str = "Some messages could not be kept while the state store was unavailable. Later ordinary reads don't prove they were recovered, so this channel stays marked until this server restarts.";

/// How old a pushed message may be, by its own id, and still be published as news before the
/// poller has seeded the channel. `#452 slack-live-ingest`.
///
/// After the seed, the poller's cursor decides first: anything at or behind it is history the
/// page already read or the poller already published. Before it, nothing says what a page has
/// read, so only a message this recent is news; an older one is a stream replaying its history
/// after a restart, and is left to reads.
pub const PUSH_NEWS_MS: i64 = 2 * 60 * 1000;

/// How old a pushed message may be, by its own id, and still be published as news at all.
/// `#452 slack-live-ingest`.
///
/// A stream resuming from a position an hour back replays messages newer than the poller's
/// cursor only if the poller has not walked that far, and older than the hub's memory of what it
/// created: without this bound they would go out again as news. A record this late is left to
/// the poller, whose walk publishes what it never saw.
pub const PUSH_STALE_MS: i64 = 15 * 60 * 1000;
/// How long a stream may send nothing before its next record is taken as the stream coming back,
/// and its channels' hot walks are asked for (`#595 cache-full-history`). A quiet workspace and an
/// adapter that lost its connection look the same from here; a quiet one costs a hot walk.
pub const STREAM_SILENCE_MS: i64 = 30 * 60 * 1000;

/// How many threads per channel the relist remembers as recently active. `#452
/// slack-live-ingest`.
pub const ACTIVE_THREAD_MEMORY: usize = 32;

/// How many messages per channel the hub remembers reaction sets for. `#378 live-reactions`.
///
/// The diff memory behind the poller's reaction refresh: a window over the recently visible
/// messages, not a record. A message that fell out is re-learned silently by the next refresh
/// rather than announced, exactly as one first seen is.
pub const REACTION_MEMORY: usize = 512;

/// How many of a watched channel's newest messages one tick re-reads to diff their reactions
/// against the hub's memory, at least. `#378 live-reactions`.
///
/// The refresh actually asks for the poll limit or this, whichever is larger, so its window is
/// never smaller than the page a reader has open (the page reads the same limit). Spent only on
/// a channel somebody is watching ([`LiveHub::is_watched`]): an unwatched channel costs no
/// refresh read at all. A provider that reads its newest page on every live read anyway (Slack,
/// through [`crate::chat::ChatClient::fetch_live`]) reports its changes in
/// [`crate::chat::LiveRead::changed`] and pays nothing extra.
pub const REACTION_REFRESH_MESSAGES: u16 = 50;

/// The smallest polling interval the configuration will accept, in seconds.
///
/// Not a preference. One request per channel per interval goes against a rate limit this server
/// does not yet handle, so an operator who types `1` should be refused with a reason rather than
/// quietly given a request storm.
pub const MIN_POLL_SECONDS: u64 = 5;

/// How briefly a change-hint wake-up waits for the rest of the same upstream burst.
///
/// Provider event streams commonly replay several records together after connecting. A hint is
/// deliberately content-free, so polling once for the burst is both cheaper and just as current
/// as polling once per record. The first wake-up waits only one tenth of a second; sustained
/// hint-driven reads are separately spaced by [`MIN_POLL_SECONDS`] so this fast path cannot bypass
/// the configured polling safety floor.
pub const HINT_COALESCE_MILLIS: u64 = 100;

/// What happened to the message carried by a live event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveKind {
    /// A message appeared for the first time.
    Create,
    /// The provider changed an existing message.
    Update,
    /// The provider removed an existing message.
    Delete,
}

/// One provider-neutral event, as it is published to live subscribers.
///
/// Deletes carry a private tombstone in `message`: only its channel and message ids are rendered
/// on the wire. Keeping one envelope type lets polling retain its small `LiveMessage` interface
/// while typed adapter events share the same ordered broadcast and replay tail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveMessage {
    /// Stable id of this provider event. Retries reuse it; distinct changes must not.
    pub event_id: String,
    /// Create, update, or delete.
    pub kind: LiveKind,
    /// Whether the adapter classified this as catch-up/history rather than a new live event.
    pub historical: bool,
    /// The message itself. UNTRUSTED: written by whoever is in the channel.
    pub message: Message,
    /// Whether THIS SERVER posted it, through [`crate::ops::reply`].
    ///
    /// The page must not relay these into a live conversation; see the module documentation.
    pub self_posted: bool,
    /// The idempotency key of the request this server posted it for, when it had one. `#468
    /// send-dedupe`: the page that sent it settles its outbox entry by it, as from the post's own
    /// answer, when that answer was lost.
    pub client_key: Option<String>,
}

/// The messages this server posted, in the order it posted them, each with the key of the request
/// it posted it for, when that had one (`#468 send-dedupe`).
type SelfPosted = (VecDeque<MessageId>, BTreeMap<MessageId, Option<String>>);

/// Since when a channel may be missing messages, and why ([`LiveHub::note_unreconciled`]).
/// `#708 vt-live-push`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unreconciled {
    /// From when, on the hub's clock ([`LiveHub::now_ms`]); `None` for from before anything this
    /// process read, which no live read that ended well has covered yet.
    pub since_ms: Option<i64>,
    /// When the latest mark was made, on the hub's clock: only a live read begun after it clears
    /// the channel.
    pub noted_ms: i64,
    /// Whether it also waits for a relist of the channel ([`LiveHub::note_relisted`]).
    pub needs_relist: bool,
    /// Whether the held-publish bound let something go (`#3470`). No live
    /// read and no relist clears this half, because neither revisits what
    /// the cursor already passed; the mark stands for this process's life,
    /// and `why` says so.
    pub held_dropped: bool,
    /// Why, as a sentence for the reader.
    pub why: &'static str,
}

/// One channel's remembered reaction sets: the order they were first noted in, and the set each
/// message was last seen with (`None` for a known message no copy has reported one for).
type ReactionSets = (
    VecDeque<MessageId>,
    BTreeMap<MessageId, Option<Vec<Reaction>>>,
);

/// What a subscriber gets when it attaches.
pub struct Subscription {
    /// Messages already published that are newer than the caller's cursor, oldest first.
    pub replay: Vec<LiveMessage>,
    /// Everything published from the instant of attachment onwards.
    pub receiver: broadcast::Receiver<LiveMessage>,
    /// Whether the requested opaque cursor has fallen out of the bounded tail.
    pub reset_on_attach: bool,
}

struct Feed {
    sender: broadcast::Sender<LiveMessage>,
    tail: VecDeque<LiveMessage>,
    dedupe_order: VecDeque<String>,
    dedupe: BTreeSet<String>,
    /// The recently created messages, oldest first, with the copy each was last published with,
    /// or `None` once its deletion was ([`CREATED_MEMORY`]). `#452 slack-live-ingest`. A deleted
    /// one is remembered too, so a late copy of it is never published as news again.
    created_order: VecDeque<MessageId>,
    created: BTreeMap<MessageId, Option<Message>>,
}

/// Where the poller stands in one channel. `#452 slack-live-ingest`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PollerCursor {
    /// What it seeded from: everything at or behind it, thread replies included, is history.
    seed: u64,
    /// The newest of the channel's own messages it has walked to. A thread reply is placed by
    /// its own thread, not by this: one behind it may not have been published yet.
    walked: u64,
}

/// What became of a create a producer offered the hub. `#452 slack-live-ingest`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Published {
    /// It went out as a new message.
    New,
    /// The message was already out; this copy said something more, and went out as an update.
    Updated,
    /// The message was already out, and this copy said nothing new: nothing was published.
    Known,
    /// A pushed message at or behind the poller's cursor, or too old to be news: history a page
    /// reads, never announced.
    History,
    /// The producer couldn't class it and the funnel would have dropped it,
    /// so the hub kept it for the drain instead (`#3470`). A caller whose
    /// record a later read can find again may move its cursor past one of
    /// these. An adapter may not be told so, since its event has no other
    /// source and the queue is only in memory; the ingest route answers a
    /// retryable refusal for one of these instead of an acknowledgement.
    Held,
}

/// How one publish stands with the classification its producer owed it
/// (`#3470`).
///
/// Only the middle answer may queue anything. A classed publish that the
/// funnel drops is a transcript, and it should go on being dropped, while
/// a drained one has just been classed by the drain itself and queueing it
/// again would never let the queue empty. The drained answer carries one
/// extra duty besides: what the hub learned about the same message while
/// the publish waited must not be undone by it, which the funnel decides
/// from the tracked fate of exactly the held ids ([`HeldFate`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Classing {
    /// The producer classed it, or never owed it a classification.
    Done,
    /// The producer tried and the store wouldn't answer.
    Failed,
    /// The drain has classed it now, after the store answered again. `seq`
    /// is the waiting entry's own place in the held queue's order, so a
    /// fate recorded before this copy was held doesn't answer for it, and
    /// `merged` says more than one waiting copy folded into the entry,
    /// which is what lets a pushed create carrying a later update still go
    /// out as that update where the create alone was already known.
    Drained { seq: u64, merged: bool },
}

impl Classing {
    fn of(unclassed: bool) -> Self {
        if unclassed {
            Self::Failed
        } else {
            Self::Done
        }
    }
}

/// One publish the funnel would have dropped while nobody could class it,
/// kept whole for `ops::drain_held_publishes` (`#3470`). One entry stands
/// for each waiting message: a copy held later folds into it
/// ([`merge_held`]) rather than spending the bound again on retries and
/// edits of a message already waiting.
///
/// Whole is the point. The drain puts it back through the funnel as its
/// producers offered it, so the read that found the newest copy still
/// dates the cache offer, a correction is still checked against the copy
/// readers were shown, an adapter's retry still deduplicates, and a create
/// that would have been offered for clearing unread still is, once it goes
/// out.
pub(crate) struct HeldPublish {
    pub(crate) channel: ChannelId,
    pub(crate) live: LiveMessage,
    /// This entry's place in the held order, moved to the newest copy that
    /// folded into it. The queue's own order keeps the entry where its
    /// first copy stood; this is only what a recorded fate is weighed
    /// against.
    seq: u64,
    merged: bool,
    deduplicate: bool,
    read: Option<crate::cache::ReadStart>,
    offer_to_cache: bool,
    replaces: Option<Message>,
    check: CreatedCheck,
    clear_upstream: bool,
}

/// What the hub did with a message while a publish of it waited (`#3470`).
///
/// The held set is bounded and known, so this needs no bounded memory to
/// answer for it, and that's the whole fix for a drain that used to publish
/// what it had held stale. Created memory keeps 512 messages and a burst
/// evicts a deletion from it; the newest edit may stand in no memory at
/// all, since an update for a message with no created entry leaves none.
/// A funnel that records what happens to held ids, and only held ids,
/// forgets neither.
#[derive(Clone)]
enum HeldFate {
    /// A deletion went out. An update after it doesn't revive the waiting
    /// copy; a create after it does stand, and replaces this.
    Deleted,
    /// A newer copy went out normally — an edit, a reaction set, a
    /// `changed` copy, a relist update, a correction, or a create of its
    /// own, since every producer funnels through the one publish that
    /// records this. `created` says subscribers already stand a create
    /// for the message, because this publish was one or created memory
    /// still held an earlier one when it ran.
    Published { created: bool, newest: Box<Message> },
}

/// One tracked message: how many held entries still wait for it, in the
/// queue or in a drain's hands, the newest held copy, and what the hub did
/// with it meanwhile. The copy is kept here as well as in the queue so a
/// relist can see a message a drain is classing right now, not only one
/// still queued.
struct HeldTracking {
    unresolved: usize,
    copy: Message,
    copy_seq: u64,
    fate: Option<(u64, HeldFate)>,
}

/// The held queue and the fate of every message waiting in it or in a
/// drain's hands, under one lock (`#3470`).
///
/// Tracking outlives the queue entry on purpose. A drain takes the queue
/// whole and classes it channel by channel, so a store that returns inside
/// that window is exactly when a poller publishes the newer edit — the
/// window the stale drain lived in. A copy held during the drain queues
/// beside the in-flight one, which is why a message counts its unresolved
/// entries rather than standing a boolean.
///
/// Lock order: the funnel takes this under the feed lock, for the drained
/// decision and for recording a fate, so nothing may take the feed lock
/// while holding this one. Holding, taking and restoring touch this alone,
/// and the relist and the drain's deleted check read the feeds and this one
/// after the other.
#[derive(Default)]
struct HeldPublishes {
    queue: VecDeque<HeldPublish>,
    tracked: BTreeMap<(ChannelId, MessageId), HeldTracking>,
    next_seq: u64,
}

/// Fold `newer` into the entry already waiting for its message. The newest
/// copy wins, keeping what it says nothing about — reactions and a thread
/// record, as the held window's own merge keeps them — and a create either
/// copy owed stays owed, under that create's event identity and check, so
/// the drain still creates the message rather than updating one nobody has.
/// The newest copy's read dates the cache offer, since it's the sighting
/// being offered.
fn merge_held(older: &mut HeldPublish, newer: HeldPublish) {
    let create = if older.live.kind == LiveKind::Create {
        Some((
            older.live.event_id.clone(),
            older.live.historical,
            older.live.self_posted,
            older.live.client_key.clone(),
            older.deduplicate,
            older.check,
        ))
    } else if newer.live.kind == LiveKind::Create {
        Some((
            newer.live.event_id.clone(),
            newer.live.historical,
            newer.live.self_posted,
            newer.live.client_key.clone(),
            newer.deduplicate,
            newer.check,
        ))
    } else {
        None
    };
    older.seq = newer.seq;
    older.merged = true;
    older.read = newer.read;
    older.offer_to_cache = newer.offer_to_cache;
    older.clear_upstream |= newer.clear_upstream;
    // A create replaces nothing readers were shown, so the correction check
    // a newer update carried would only refuse a message still owed its
    // creation. Between updates the newest check is the one that matters.
    older.replaces = if create.is_some() {
        None
    } else {
        newer.replaces
    };
    let mut message = newer.live.message;
    if message.reactions.is_none() {
        message.reactions.clone_from(&older.live.message.reactions);
    }
    if message.thread.is_none() {
        message.thread.clone_from(&older.live.message.thread);
    }
    match create {
        Some((event_id, historical, self_posted, client_key, deduplicate, check)) => {
            older.live = LiveMessage {
                event_id,
                kind: LiveKind::Create,
                historical,
                message,
                self_posted,
                client_key,
            };
            older.deduplicate = deduplicate;
            older.check = check;
        }
        None => {
            older.live = LiveMessage {
                message,
                ..newer.live
            };
            older.deduplicate = newer.deduplicate;
            older.check = newer.check;
        }
    }
}

impl HeldPublishes {
    fn next_seq(&mut self) -> u64 {
        self.next_seq += 1;
        self.next_seq
    }

    /// Put `held` in the queue, folding it into the entry its message
    /// already has there. Answers whether it folded, since a folded copy
    /// leaves no extra entry to resolve. `held` is the newer copy wherever
    /// the two meet: a hold is newer than the queue, and a restore puts its
    /// own entries down before what arrived while the drain ran.
    fn absorb(&mut self, held: HeldPublish) -> bool {
        let key = (held.channel.clone(), held.live.message.id.clone());
        let Some(existing) = self.queue.iter_mut().find(|waiting| {
            waiting.channel == held.channel && waiting.live.message.id == held.live.message.id
        }) else {
            self.queue.push_back(held);
            return false;
        };
        merge_held(existing, held);
        if let Some(tracking) = self.tracked.get_mut(&key) {
            tracking.copy = existing.live.message.clone();
            tracking.copy_seq = existing.seq;
        }
        true
    }

    /// One held entry is resolved, drained or dropped by the bound. The
    /// tracking goes with the last of them, so a fate never outlives the
    /// messages it answers for.
    fn finish(&mut self, channel: &ChannelId, id: &MessageId) {
        let key = (channel.clone(), id.clone());
        if let Some(tracking) = self.tracked.get_mut(&key) {
            tracking.unresolved = tracking.unresolved.saturating_sub(1);
            if tracking.unresolved == 0 {
                self.tracked.remove(&key);
            }
        }
    }

    fn hold(&mut self, mut held: HeldPublish) -> BTreeSet<ChannelId> {
        held.seq = self.next_seq();
        let key = (held.channel.clone(), held.live.message.id.clone());
        let tracking = self.tracked.entry(key.clone()).or_insert(HeldTracking {
            unresolved: 0,
            copy: held.live.message.clone(),
            copy_seq: held.seq,
            fate: None,
        });
        tracking.copy = held.live.message.clone();
        tracking.copy_seq = held.seq;
        // A copy held after a drain took the queue is a second unresolved
        // entry; one that folded into the queue isn't.
        if !self.absorb(held) {
            if let Some(tracking) = self.tracked.get_mut(&key) {
                tracking.unresolved += 1;
            }
        }
        self.bound()
    }

    fn restore(&mut self, items: Vec<HeldPublish>) -> BTreeSet<ChannelId> {
        let waiting = std::mem::take(&mut self.queue);
        for held in items.into_iter().chain(waiting) {
            let key = (held.channel.clone(), held.live.message.id.clone());
            if self.absorb(held) {
                // Two unresolved entries became one.
                self.finish(&key.0, &key.1);
            }
        }
        self.bound()
    }

    /// Record what a normal publish did with a tracked message, under the
    /// feed lock and only where the funnel is really publishing it, so a
    /// refused copy — a duplicate, an overtaken correction, a create
    /// already known — answers for nothing. `created_standing` is read
    /// before this publish touches created memory.
    fn record(&mut self, channel: &ChannelId, live: &LiveMessage, created_standing: bool) {
        let key = (channel.clone(), live.message.id.clone());
        if !self.tracked.contains_key(&key) {
            return;
        }
        let seq = self.next_seq();
        let Some(tracking) = self.tracked.get_mut(&key) else {
            return;
        };
        match live.kind {
            LiveKind::Delete => tracking.fate = Some((seq, HeldFate::Deleted)),
            LiveKind::Create => {
                tracking.fate = Some((
                    seq,
                    HeldFate::Published {
                        created: true,
                        newest: Box::new(live.message.clone()),
                    },
                ));
            }
            LiveKind::Update => {
                if matches!(tracking.fate, Some((_, HeldFate::Deleted))) {
                    return;
                }
                let created = created_standing
                    || matches!(
                        tracking.fate,
                        Some((_, HeldFate::Published { created: true, .. }))
                    );
                tracking.fate = Some((
                    seq,
                    HeldFate::Published {
                        created,
                        newest: Box::new(live.message.clone()),
                    },
                ));
            }
        }
    }

    /// Let publishes go until the queue is inside [`HELD_PUBLISH_MEMORY`],
    /// answering the channels that lost one.
    ///
    /// Fairly, rather than oldest first across everything. The channel
    /// holding the most pays, and inside it the largest thread pays, oldest
    /// entry of that thread first. Genuine transcripts are what fills this
    /// queue — thousands of entries in one thread of one channel, all of
    /// them about to drop at the drain — so oldest-out evicted precisely
    /// the definition answer the queue exists for, in its own channel and
    /// in every quieter one too. Ties go to the oldest entry among the
    /// groups that tied, which is the sighting queue's own rule where
    /// nothing distinguishes them.
    fn bound(&mut self) -> BTreeSet<ChannelId> {
        let mut dropped = BTreeSet::new();
        while self.queue.len() > HELD_PUBLISH_MEMORY {
            let mut channels: BTreeMap<&ChannelId, usize> = BTreeMap::new();
            for held in &self.queue {
                *channels.entry(&held.channel).or_default() += 1;
            }
            let most_channel = channels.values().copied().max().unwrap_or(0);
            // Every held message has a thread, since a transcript class
            // needs one; a threadless copy would count under its own id.
            let thread_of = |held: &HeldPublish| {
                held.live.message.thread.as_ref().map_or_else(
                    || held.live.message.id.0.clone(),
                    |thread| thread.id.clone(),
                )
            };
            let mut threads: BTreeMap<(&ChannelId, String), usize> = BTreeMap::new();
            for held in &self.queue {
                if channels.get(&held.channel) == Some(&most_channel) {
                    *threads.entry((&held.channel, thread_of(held))).or_default() += 1;
                }
            }
            let most_thread = threads.values().copied().max().unwrap_or(0);
            let at = self
                .queue
                .iter()
                .position(|held| {
                    threads.get(&(&held.channel, thread_of(held))) == Some(&most_thread)
                })
                .unwrap_or(0);
            let Some(held) = self.queue.remove(at) else {
                break;
            };
            self.finish(&held.channel, &held.live.message.id);
            dropped.insert(held.channel);
        }
        dropped
    }
}

/// How a create is checked against the messages already created. `#452 slack-live-ingest`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CreatedCheck {
    /// Not checked: the producer is the only one that can publish it (an adapter's typed event,
    /// a correction, an update). A create is still remembered.
    Unchecked,
    /// A provider's event stream pushed it: a message already out is not published again.
    Pushed(crate::cache::ServerFill),
    /// A read found it: a message already out is published again only as an update, and only
    /// when this copy differs.
    Read,
}

/// Whether two copies of one message say the same thing to a reader. `#452 slack-live-ingest`.
///
/// What only this server adds is left out: the spoken forms, the rendered body, a thread's
/// colour and a link, which every copy is given on its way to a reader anyway. So is a root's
/// reply count, which different reads of one root report differently and every new reply moves:
/// comparing it would publish an update per reply, and could go back and forth between reads. A
/// copy that says nothing about reactions (a pushed one) agrees with any set, since absent is
/// "not seen".
fn same_to_a_reader(held: &Message, read: &Message) -> bool {
    let thread = |message: &Message| {
        message
            .thread
            .as_ref()
            .map(|thread| (thread.id.clone(), thread.is_root))
    };
    held.content == read.content
        && held.author == read.author
        && held.author_id == read.author_id
        && held.author_is_bot == read.author_is_bot
        && held.edited_timestamp == read.edited_timestamp
        && held.mentions == read.mentions
        && thread(held) == thread(read)
        && (read.reactions.is_none() || held.reactions == read.reactions)
}

/// One event as the stream of every channel carries it: its place in the hub's single order of
/// everything published, and the channel it was published to. `#337 voice-relay-silent`.
#[derive(Clone, Debug)]
pub struct Arrival {
    /// Its place in the order: 1 for the first event this hub published, counting every channel.
    pub seq: u64,
    /// The channel it was published to.
    pub channel: ChannelId,
    /// The event.
    pub live: LiveMessage,
}

/// What a subscriber to the stream of every channel gets when it attaches.
pub struct AllSubscription {
    /// On a fresh attach, the newest [`Arrival::seq`] published when it attached (`0` before any):
    /// where it starts. `None` on an attach that resumed from a cursor, or that is to be reset.
    pub start: Option<u64>,
    /// What was published after the caller's cursor, oldest first. Empty on a fresh attach: the
    /// stream of every channel carries what arrives from now on, never the history before it.
    pub replay: Vec<Arrival>,
    /// Everything published from the instant of attachment onwards.
    pub receiver: broadcast::Receiver<Arrival>,
    /// Whether the caller's cursor cannot be resumed from: another process's, or fallen out of
    /// [`ALL_TAIL`].
    pub reset_on_attach: bool,
}

/// `#3236`: what Settings' push doctor can honestly say about the tail.
#[derive(Clone, Debug, Default)]
pub struct PushDoctor {
    /// The tail child's pid while one runs.
    pub pid: Option<u32>,
    /// Its saved stream position.
    pub cursor: Option<u64>,
    /// How many times supervision restarted it, across restarts.
    pub restarts: u64,
    /// Why its last stream ended, in bounded words.
    pub last_error: Option<String>,
    /// Conversations it tails.
    pub conversations: usize,
}

struct AllFeed {
    sender: broadcast::Sender<Arrival>,
    tail: VecDeque<Arrival>,
    published: u64,
}

/// The fan-out: one publisher per channel, each with a bounded replay tail.
///
/// Feeds are created on first use rather than from the configured channel list, and the map is
/// still bounded, because **every path into this type is already allowlist-gated**:
/// [`crate::ops::watch`] resolves the channel against the configuration before subscribing, and
/// the poll loop only ever visits the configured channels. A hub that carried its own copy of the
/// allowlist would be a second definition of "which channels exist" — and two of those is how one
/// of them goes stale.
pub struct LiveHub {
    feeds: Mutex<BTreeMap<ChannelId, Feed>>,
    /// The poller's cursor in each channel, from its seed on: every message at or behind it is
    /// history a page has read or the poller has published. `#452 slack-live-ingest`; see
    /// [`LiveHub::publish_pushed`].
    seeded: Mutex<BTreeMap<ChannelId, PollerCursor>>,
    /// Channels whose next relist was asked for early: a stream that lost records. `#452
    /// slack-live-ingest`; see [`crate::relist`].
    relist_wanted: Mutex<BTreeSet<ChannelId>>,
    /// Channels whose hot walk was asked for early: a stream that lost records, or came back
    /// after a silence. `#595 cache-full-history`; see [`crate::backfill`].
    rewalk_wanted: Mutex<BTreeSet<ChannelId>>,
    /// When the last stream record of any kind arrived, local time: what tells a stream that came
    /// back after a silence ([`LiveHub::note_stream_record`]).
    last_stream_record_ms: Mutex<Option<i64>>,
    /// `#3226`: when a chat bridge's sink last delivered a record, and whether
    /// this server's own tail child is running. Push delivery has two halves —
    /// a stream tailed as a person carries that person's own messages, and
    /// bridge replies arrive only through each bridge's sink — so one live
    /// half must never read as healthy delivery.
    last_bridge_record_ms: Mutex<Option<i64>>,
    /// `#3236`: the tail child's pid, cursor, restarts and last error, plus
    /// where delivery evidence persists across restarts.
    pub push_doctor: Mutex<PushDoctor>,
    /// `#3236`: a reader asked supervision to restart its own tail.
    pub tail_restart_wanted: std::sync::atomic::AtomicBool,
    evidence_file: std::sync::OnceLock<std::path::PathBuf>,
    tail_running: std::sync::atomic::AtomicBool,
    /// Since when each channel may be missing messages nobody has read yet, and why. `#708
    /// vt-live-push`; see [`LiveHub::note_unreconciled`].
    unreconciled: Mutex<BTreeMap<ChannelId, Unreconciled>>,
    /// Each channel's latest live read that ended well: when it began. What an unreconciled
    /// channel is complete as of.
    reconciled_ms: Mutex<BTreeMap<ChannelId, i64>>,
    /// Whether the relist runs ([`crate::relist::relist_forever`]): then a mark the event stream
    /// made waits for a relist of its channel too ([`LiveHub::note_relisted`]).
    relist_running: std::sync::atomic::AtomicBool,
    /// Each channel's replies a seed asked to be read again that the message cache already held:
    /// read again, they are not news. `#708 vt-live-push`; see [`LiveHub::note_reread_held`].
    reread_held: Mutex<BTreeMap<ChannelId, BTreeSet<MessageId>>>,
    /// The threads each channel's stream recently pushed a reply in, newest last, with when.
    /// `#452 slack-live-ingest`: what the relist reads besides each channel's newest page.
    active_threads: Mutex<BTreeMap<ChannelId, VecDeque<(String, i64)>>>,
    /// Every channel's events in the one order they were published, for a page in a call. `#337
    /// voice-relay-silent`. Taken only while `feeds` is held, so that order is the feeds' order.
    all: Mutex<AllFeed>,
    /// This process's name in the cursors of [`LiveHub::subscribe_all`], so a cursor handed out
    /// before a restart is told apart from one of this process's and answered with a reset.
    epoch: String,
    self_posted: Mutex<SelfPosted>,
    /// System threads this process knows surfaced, by channel (`#3470`):
    /// a landed owner or voice post, or an inbound reply a classifier met.
    /// With a store the row carries it; without one nothing else can,
    /// since a post went out as the bot and the strict inbound test
    /// rightly rejects its copy. A restart loses it for the same reason.
    /// Bounded, oldest out first.
    surfaced: Mutex<VecDeque<(ChannelId, String, i64)>>,
    /// Every thread a landed post joined in this process, system or not
    /// (`#3470`), in a deque of its own. A forum thread nobody's summary
    /// read has recorded isn't system to the post hook yet, so the note
    /// has to stand before the class does — and ordinary traffic mustn't
    /// evict a real surfacing on a busy server, which is why the two facts
    /// don't share a bound. Bounded far wider, oldest out first.
    joined: Mutex<VecDeque<(ChannelId, String, i64)>>,
    hinted: Mutex<BTreeMap<Option<String>, BTreeSet<ChannelId>>>,
    hint_generation: watch::Sender<u64>,
    /// The newest created message per channel the owner set to clear unread at its provider.
    /// `#232 upstream-mark-read`. Fed on every publish, never waited on: see
    /// [`crate::upstream_clear`].
    upstream_clear: std::sync::Arc<crate::upstream_clear::Candidates>,
    /// The owner's per-channel say over the backfill: each channel's own history mode, and the
    /// channels to read next. `#602 history-settings-and-limits`; see
    /// [`crate::history_control`]. Here beside `rewalk_wanted`, the backfill's other input.
    history: std::sync::Arc<crate::history_control::HistoryControl>,
    /// Every message published for the first time, for its first read state to be decided. `#549
    /// own-read-stored`. Fed under the feed lock, never waited on: see [`crate::own_read`].
    own_sightings: std::sync::Arc<crate::own_read::Sightings>,
    /// The publishes the funnel held because their producers couldn't class
    /// them, what happened to their messages while they waited, and the
    /// wake the drain sleeps on (`#3470`). The funnel takes it under the
    /// feed lock and nothing takes the feed lock under it; see
    /// [`HeldPublishes`].
    held_publishes: Mutex<HeldPublishes>,
    held_wake: tokio::sync::Notify,
    /// Each channel's newest window, kept current by every publish. `#210 voice-catchup-speed`.
    /// Here for the reason `upstream_clear` is: both producers reach the hub, and only the hub,
    /// so this is the one place a change cannot bypass. See [`crate::recent`].
    recent: std::sync::Arc<crate::recent::RecentWindows>,
    /// The server's message-cache handle, offered every change under the feed lock. `#208
    /// persistent-cache`; see [`crate::cache::sink`]. Attached once, by whoever builds the server
    /// ([`LiveHub::attach_cache`]); a hub with none attached offers nothing.
    cache: std::sync::OnceLock<std::sync::Arc<crate::cache::Sink>>,
    /// The durable store, for the colours of threads the poller is the first to meet. `#427
    /// server-thread-hues`. Attached once like the cache ([`LiveHub::attach_store`]); a hub with
    /// none attached colours nothing itself, and the stream's way out and the next write-scope
    /// read colour its threads instead.
    store: std::sync::OnceLock<std::sync::Arc<dyn crate::store::StateStore>>,
    /// The reaction set last seen for each recent message, per channel, oldest-noted first: an
    /// entry of `None` is a KNOWN message no copy has reported reactions for yet, which is what
    /// tells its first reaction apart from a message never seen. `#378 live-reactions`; see
    /// [`LiveHub::reactions_changed`]. Taken only under the feed lock or on its own, never the
    /// other way round.
    reaction_memory: Mutex<BTreeMap<ChannelId, ReactionSets>>,
    /// Synced client settings changed by some page, for every other open page.
    /// `#457 settings-server-side`. Carried on the same streams as messages — a second
    /// connection per page is what `#226 page-energy-profile` keeps the page from
    /// holding — as an event of their own name, never as a message. No replay tail:
    /// a page that reconnects re-reads the whole document, which is one small GET,
    /// so a change missed here is a delay and never a divergence.
    settings: broadcast::Sender<Vec<crate::client_settings::SyncedSetting>>,
    /// The end of this server's walk of a view's older history, begun for a step back it could
    /// not answer from its copy (`#2264 vibe-talk-all-view-older-load-stuck`): carried on the
    /// same streams as messages, as an event of its own name, so the page that asked steps again
    /// at once. No replay tail: a page that reconnects takes the step again itself.
    older: broadcast::Sender<crate::contract::LiveOlderEvent>,
    /// A document fetch flight ended (`#2852 documents-held-first-paint`):
    /// its outcome, carried on the same streams as messages so an open
    /// reader swaps in the fresh copy (or the failure said in place)
    /// once it lands. No replay tail: a page that reconnects
    /// reads the document state from GET, which then answers it.
    documents: broadcast::Sender<crate::contract::LiveDocumentEvent>,
    /// A thread-list read begun behind a dated answer landed (`#2848 cache-miss-at-once`):
    /// its summaries and way back, carried on the channel's stream as an event of its own
    /// name so the page folds them into its list with no further request. No replay tail:
    /// a page that reconnects reads the list from the copy the read filled.
    threads: broadcast::Sender<crate::contract::LiveThreadsEvent>,
    /// A message's labels changed from a message menu (`#2279 vibe-talk-post-facto-labels`):
    /// carried on the same streams, as an event of its own name with no cursor. No replay tail:
    /// a page that missed one reads the labels with the message next time, merged at serve time.
    labels: broadcast::Sender<crate::contract::LiveLabelsEvent>,
    /// Summariser-health changes, for every open page (`#2722
    /// vibe-talk-summaries-health-live-push`): carried on the same streams as
    /// messages, as an event of their own name, never as a message. No replay
    /// tail: a page that reconnects re-reads client-config, which carries the
    /// same standing, so a change missed here is a delay and never a divergence.
    summaries_health: broadcast::Sender<crate::contract::LiveSummariesHealthEvent>,
    /// The key of the last summaries-health standing this hub published, so a
    /// standing is pushed once, when its class appears or clears, and not on
    /// every outcome or count behind it.
    summaries_last: Mutex<Option<String>>,
    /// The last summaries-health standing published, kept for a stream that
    /// attaches after it changed: the hub has no replay tail for these, so
    /// the attach itself must carry the current standing or a page that
    /// subscribed a moment late would miss it until the next change.
    summaries_event: Mutex<Option<crate::contract::LiveSummariesHealthEvent>>,
    /// The generation of the last summaries-health publish, so a standing
    /// computed before a recovery can never be published after it.
    summaries_generation: Mutex<u64>,
    /// The generation counter diagnostics takes before computing a standing.
    summaries_counter: std::sync::atomic::AtomicU64,
    /// How many reaction updates and corrections this hub has published: the uniqueness of
    /// their event ids. A subscriber resumes after the LAST event of the id it names, so an
    /// update or correction reusing its message's create id would silently swallow everything
    /// between the two (`#384 cache-serve`).
    updates: std::sync::atomic::AtomicU64,
}

impl Default for LiveHub {
    fn default() -> Self {
        Self::with_recent(std::sync::Arc::new(crate::recent::RecentWindows::new()))
    }
}

impl LiveHub {
    /// An empty hub.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty hub keeping its channel windows in `recent`. For a test that shortens the
    /// catch-up's durations; see [`crate::recent::Timing`].
    #[must_use]
    pub fn with_recent(recent: std::sync::Arc<crate::recent::RecentWindows>) -> Self {
        let (hint_generation, _receiver) = watch::channel(0);
        let (all_sender, _) = broadcast::channel(ALL_BROADCAST_CAPACITY);
        let (settings_sender, _) = broadcast::channel(16);
        let (summaries_sender, _) = broadcast::channel(16);
        let mut epoch = [0_u8; 8];
        getrandom::fill(&mut epoch)
            .expect("the system CSPRNG must be available to name a live hub");
        Self {
            feeds: Mutex::new(BTreeMap::new()),
            seeded: Mutex::new(BTreeMap::new()),
            relist_wanted: Mutex::new(BTreeSet::new()),
            rewalk_wanted: Mutex::new(BTreeSet::new()),
            last_stream_record_ms: Mutex::new(None),
            last_bridge_record_ms: Mutex::new(None),
            push_doctor: Mutex::new(PushDoctor::default()),
            tail_restart_wanted: std::sync::atomic::AtomicBool::new(false),
            evidence_file: std::sync::OnceLock::new(),
            tail_running: std::sync::atomic::AtomicBool::new(false),
            unreconciled: Mutex::new(BTreeMap::new()),
            reconciled_ms: Mutex::new(BTreeMap::new()),
            relist_running: std::sync::atomic::AtomicBool::new(false),
            reread_held: Mutex::new(BTreeMap::new()),
            active_threads: Mutex::new(BTreeMap::new()),
            all: Mutex::new(AllFeed {
                sender: all_sender,
                tail: VecDeque::new(),
                published: 0,
            }),
            epoch: epoch.iter().map(|byte| format!("{byte:02x}")).collect(),
            self_posted: Mutex::new((VecDeque::new(), BTreeMap::new())),
            surfaced: Mutex::new(VecDeque::new()),
            joined: Mutex::new(VecDeque::new()),
            hinted: Mutex::new(BTreeMap::new()),
            hint_generation,
            upstream_clear: std::sync::Arc::new(crate::upstream_clear::Candidates::new()),
            history: std::sync::Arc::default(),
            own_sightings: std::sync::Arc::default(),
            held_publishes: Mutex::default(),
            held_wake: tokio::sync::Notify::new(),
            recent,
            cache: std::sync::OnceLock::new(),
            store: std::sync::OnceLock::new(),
            settings: settings_sender,
            older: broadcast::channel(OLDER_CAPACITY).0,
            documents: broadcast::channel(OLDER_CAPACITY).0,
            threads: broadcast::channel(OLDER_CAPACITY).0,
            labels: broadcast::channel(LABELS_CAPACITY).0,
            summaries_health: summaries_sender,
            summaries_last: Mutex::new(None),
            summaries_event: Mutex::new(None),
            summaries_generation: Mutex::new(0),
            summaries_counter: std::sync::atomic::AtomicU64::new(0),
            reaction_memory: Mutex::new(BTreeMap::new()),
            updates: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Offer every change this hub publishes to `sink` from now on. `#208 persistent-cache`.
    ///
    /// Once per hub: a second sink is ignored, so nothing can swap the cache a running hub feeds.
    /// The server attaches its one sink before anything is published.
    pub fn attach_cache(&self, sink: std::sync::Arc<crate::cache::Sink>) {
        let _ = self.cache.set(sink);
    }

    /// The message-cache handle this hub offers its changes to, if one is attached.
    #[must_use]
    pub fn message_cache(&self) -> Option<&std::sync::Arc<crate::cache::Sink>> {
        self.cache.get()
    }

    /// File this hub's thread colours in `store` from now on. `#427 server-thread-hues`.
    ///
    /// Once per hub, like the cache: a second store is ignored. The server attaches its one
    /// store before anything is published, so the poller colours a thread in the tick it first
    /// reads a message of it — a server act, under the poller's own standing, as its message
    /// cache fills are.
    pub fn attach_store(&self, store: std::sync::Arc<dyn crate::store::StateStore>) {
        let _ = self.store.set(store);
    }

    /// The store this hub colours threads in, if one is attached.
    #[must_use]
    pub fn store(&self) -> Option<&std::sync::Arc<dyn crate::store::StateStore>> {
        self.store.get()
    }

    /// Tell every open page that these synced settings changed. `#457
    /// settings-server-side`. Called after the store has taken the write, with the
    /// entries as stored (their server stamps included); a page applies an entry only
    /// when its stamp is newer than the one it last agreed with the server, so the
    /// writing page hearing its own change back is a no-op.
    pub fn publish_settings(&self, changed: Vec<crate::client_settings::SyncedSetting>) {
        if changed.is_empty() {
            return;
        }
        // No subscriber is not an error: nobody is open to tell.
        let _ = self.settings.send(changed);
    }

    /// Tell every open page that a walk of `event`'s view's older history ended. `#2264
    /// vibe-talk-all-view-older-load-stuck`.
    pub fn publish_older(&self, event: crate::contract::LiveOlderEvent) {
        // No subscriber is not an error: nobody is open to tell.
        let _ = self.older.send(event);
    }

    /// Tell every open page that a document fetch flight ended (`#2852`).
    pub fn publish_document(&self, event: crate::contract::LiveDocumentEvent) {
        // No subscriber is not an error: nobody is open to tell.
        let _ = self.documents.send(event);
    }

    /// Document flight outcomes from now on, for one stream to carry.
    #[must_use]
    pub fn subscribe_documents(&self) -> broadcast::Receiver<crate::contract::LiveDocumentEvent> {
        self.documents.subscribe()
    }

    /// Tell every open page that one message's labels changed (`#2279`).
    pub fn publish_labels(&self, event: crate::contract::LiveLabelsEvent) {
        // No subscriber is not an error: nobody is open to tell.
        let _ = self.labels.send(event);
    }

    /// Label changes from now on, for one stream to carry (`#2279`).
    #[must_use]
    pub fn subscribe_labels(&self) -> broadcast::Receiver<crate::contract::LiveLabelsEvent> {
        self.labels.subscribe()
    }

    /// The generation for one summaries-health computation, taken before it
    /// starts: a publish made with an older generation than the last one is
    /// dropped, so a slow health read can never re-raise a cleared banner.
    #[must_use]
    pub fn next_summaries_generation(&self) -> u64 {
        self.summaries_counter
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1
    }

    /// Tell every open page that the summariser-health standing changed
    /// (`#2722 vibe-talk-summaries-health-live-push`). A standing this hub
    /// already published is not pushed again: the event is for a class
    /// appearing or clearing, not for every outcome behind it, and a publish
    /// older than the last one is dropped. Returns whether an event went out.
    pub fn publish_summaries_health(
        &self,
        event: crate::contract::LiveSummariesHealthEvent,
        generation: u64,
    ) -> bool {
        {
            let mut published = lock(&self.summaries_generation);
            if generation <= *published {
                return false;
            }
            // Record the generation BEFORE the standing comparison: a publish
            // that is deduped still proves computations up to it are done, and
            // a slower older one behind it must not publish over it.
            *published = generation;
            *lock(&self.summaries_event) = Some(event.clone());
            let mut last = lock(&self.summaries_last);
            let key = standing_key(&event);
            if last.as_ref() == Some(&key) {
                return false;
            }
            *last = Some(key);
            // Sent under the generation lock (`broadcast::send` never blocks):
            // released first, two concurrent publishes could deliver out of
            // order and leave the page showing a standing the hub dedups away.
            // No subscriber is not an error: nobody is open to tell.
            let _ = self.summaries_health.send(event);
        }
        true
    }

    /// The summaries-health standing as last published, for a stream
    /// attaching after it changed.
    #[must_use]
    pub fn current_summaries_health(&self) -> Option<crate::contract::LiveSummariesHealthEvent> {
        lock(&self.summaries_event).clone()
    }

    /// Summariser-health changes from now on, for one stream to carry (`#2722`).
    #[must_use]
    pub fn subscribe_summaries_health(
        &self,
    ) -> broadcast::Receiver<crate::contract::LiveSummariesHealthEvent> {
        self.summaries_health.subscribe()
    }

    /// Ends of older-history walks from now on, for one stream to carry.
    #[must_use]
    pub fn subscribe_older(&self) -> broadcast::Receiver<crate::contract::LiveOlderEvent> {
        self.older.subscribe()
    }

    /// Tell every open page that a thread-list read begun behind a dated answer landed,
    /// with the summaries and way back it brought (`#2848 cache-miss-at-once`).
    pub fn publish_threads(&self, event: crate::contract::LiveThreadsEvent) {
        // No subscriber is not an error: nobody is open to tell.
        let _ = self.threads.send(event);
    }

    /// Landed thread lists from now on, for one stream to carry.
    #[must_use]
    pub fn subscribe_threads(&self) -> broadcast::Receiver<crate::contract::LiveThreadsEvent> {
        self.threads.subscribe()
    }

    /// Settings changes from now on, for one stream to carry.
    #[must_use]
    pub fn subscribe_settings(
        &self,
    ) -> broadcast::Receiver<Vec<crate::client_settings::SyncedSetting>> {
        self.settings.subscribe()
    }

    /// Each channel's held window. `#210 voice-catchup-speed`.
    #[must_use]
    pub fn recent(&self) -> &std::sync::Arc<crate::recent::RecentWindows> {
        &self.recent
    }

    /// The messages waiting to be cleared at their provider. `#232 upstream-mark-read`.
    #[must_use]
    pub fn upstream_clear(&self) -> &std::sync::Arc<crate::upstream_clear::Candidates> {
        &self.upstream_clear
    }

    /// The owner's per-channel say over the backfill. `#602 history-settings-and-limits`.
    #[must_use]
    pub fn history(&self) -> &std::sync::Arc<crate::history_control::HistoryControl> {
        &self.history
    }

    /// The messages waiting for their first read state. `#549 own-read-stored`.
    #[must_use]
    pub fn own_sightings(&self) -> &std::sync::Arc<crate::own_read::Sightings> {
        &self.own_sightings
    }

    /// Keep `held` for the drain and wake it (`#3470`). One brief lock, as
    /// a sighting takes, because a producer that has just been refused by
    /// the store shouldn't wait on anything else here.
    fn hold_publish(&self, held: HeldPublish) {
        let dropped = lock(&self.held_publishes).hold(held);
        self.note_held_dropped(dropped);
        self.held_wake.notify_one();
    }

    /// Bring the copies a drain is about to class up to what the hub
    /// learned while they waited (`#3470`), so stale text doesn't teach the
    /// classification either — the drain leaves the hub's own copies of
    /// these ids out of its evidence, which is where the newer edit stood.
    /// The funnel decides again under the feed lock, since more can arrive
    /// while the drain classes another channel.
    ///
    /// A newest copy that names no thread keeps the held one's record, as
    /// [`merge_held`] and the funnel's own reconciliation already have it
    /// (`#3468`). That record is why the entry waited at all, since a
    /// transcript class needs a thread, and taking the newest copy whole
    /// left the drain classing a bare reply: a system row keyed on its
    /// thread couldn't answer for it, the drain didn't even ask the hub
    /// what that thread held, and a threaded copy arriving while the
    /// channel classed then met a stamp that had never seen its thread.
    pub(crate) fn refresh_held_publishes(&self, items: &mut [HeldPublish]) {
        let held = lock(&self.held_publishes);
        for item in items {
            if let Some((_, HeldFate::Published { newest, .. })) = held
                .tracked
                .get(&(item.channel.clone(), item.live.message.id.clone()))
                .and_then(|tracking| tracking.fate.as_ref())
                .filter(|(seq, _)| *seq > item.seq)
            {
                let mut message = (**newest).clone();
                if message.thread.is_none() {
                    message.thread.clone_from(&item.live.message.thread);
                }
                item.live.message = message;
            }
        }
    }

    /// Which of `items` the hub knows as deleted (`#3470`): a deletion
    /// recorded against the waiting message itself, however much traffic
    /// followed it, or one created memory still remembers. The drain keeps
    /// those copies out of its evidence, as a replay keeps deletes out of
    /// its own: an owner's reply deleted while it waited shouldn't surface
    /// its thread on its way to being refused by the funnel.
    pub(crate) fn deleted_among(
        &self,
        channel: &ChannelId,
        items: &[HeldPublish],
    ) -> BTreeSet<MessageId> {
        // One lock after the other, never nested this way round; see
        // [`HeldPublishes`].
        let mut deleted: BTreeSet<MessageId> = lock(&self.feeds)
            .get(channel)
            .map(|feed| {
                items
                    .iter()
                    .filter(|item| feed.created.get(&item.live.message.id) == Some(&None))
                    .map(|item| item.live.message.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let held = lock(&self.held_publishes);
        deleted.extend(
            items
                .iter()
                .filter(|item| {
                    matches!(
                        held.tracked
                            .get(&(channel.clone(), item.live.message.id.clone()))
                            .and_then(|tracking| tracking.fate.as_ref()),
                        Some((_, HeldFate::Deleted))
                    )
                })
                .map(|item| item.live.message.id.clone()),
        );
        deleted
    }

    /// What a relist has to see of `channel`'s waiting messages (`#3470`):
    /// the newest copy known for each one, queued or in a drain's hands,
    /// and the ones a deletion already answered for. A held create was
    /// never given to readers, so the diff used to produce neither the
    /// upstream edit nor the upstream deletion and the drain then published
    /// the stale copy, or the deleted one. Seen here, the edit goes through
    /// the funnel as any relist update does — recorded against the waiting
    /// message, or folded into its entry where the relist couldn't class
    /// it either — and the deletion goes out whole.
    fn held_for_relist(
        &self,
        channel: &ChannelId,
    ) -> (BTreeMap<MessageId, Message>, BTreeSet<MessageId>) {
        let held = lock(&self.held_publishes);
        let mut copies = BTreeMap::new();
        let mut deleted = BTreeSet::new();
        for ((held_channel, id), tracking) in &held.tracked {
            if held_channel != channel {
                continue;
            }
            match &tracking.fate {
                Some((_, HeldFate::Deleted)) => {
                    deleted.insert(id.clone());
                }
                Some((seq, HeldFate::Published { newest, .. })) if *seq > tracking.copy_seq => {
                    copies.insert(id.clone(), (**newest).clone());
                }
                _ => {
                    copies.insert(id.clone(), tracking.copy.clone());
                }
            }
        }
        (copies, deleted)
    }

    /// Everything the funnel has held, oldest first, for one drain pass.
    /// The tracking stays behind, so what arrives while the pass classes
    /// its channels is still recorded against these messages.
    pub(crate) fn take_held_publishes(&self) -> Vec<HeldPublish> {
        lock(&self.held_publishes).queue.drain(..).collect()
    }

    /// Put back publishes a drain pass couldn't class, ahead of anything
    /// that arrived while it ran. A copy of the same message held meanwhile
    /// folds into the restored entry rather than standing beside it.
    ///
    /// This deliberately doesn't wake the drain. The pass that put them
    /// back is the one that knows the store has just refused, so it sleeps
    /// before it asks again; a wake here would have it ask at once, and
    /// then again, for as long as the store stayed away.
    pub(crate) fn restore_held_publishes(&self, items: Vec<HeldPublish>) {
        if items.is_empty() {
            return;
        }
        let dropped = lock(&self.held_publishes).restore(items);
        self.note_held_dropped(dropped);
    }

    /// The wake the held-publish drain sleeps on, notified by every hold.
    pub(crate) fn held_publish_wake(&self) -> &tokio::sync::Notify {
        &self.held_wake
    }

    /// Say that the bound let something go, in the log and on the channel
    /// itself. A store outage long enough to fill the queue is one the page
    /// should hear about. A hot walk is asked for, since re-reading the
    /// stretch is the one thing that may refill the copy, but the mark
    /// doesn't wait on it and no ordinary read clears it: the cursor is
    /// already past what was let go, and the walk reports no completion
    /// here to prove otherwise.
    fn note_held_dropped(&self, dropped: BTreeSet<ChannelId>) {
        for channel in dropped {
            tracing::warn!(
                %channel,
                "the held-publish queue filled while the state store was unavailable; \
                 a held publish of this channel was let go"
            );
            self.request_rewalk(&channel);
            self.mark(
                &channel,
                self.reconciled_ms(&channel),
                HELD_PUBLISH_DROPPED,
                false,
                true,
            );
        }
    }

    /// Queue one content-free request to poll `channel` now.
    ///
    /// The provider key is `None` for a single-provider deployment, matching the poll task's own
    /// key, and `Some` in a multi-provider deployment. Repeated hints coalesce until that task
    /// takes the channel. The periodic poll remains the recovery path, so a full notification
    /// buffer, process restart, or event-stream gap can delay a read but cannot make the hint the
    /// only record that a message existed.
    #[must_use]
    pub fn queue_hint(&self, provider_key: Option<&str>, channel: &ChannelId) -> bool {
        let inserted = lock(&self.hinted)
            .entry(provider_key.map(str::to_owned))
            .or_default()
            .insert(channel.clone());
        if inserted {
            let next = (*self.hint_generation.borrow()).wrapping_add(1);
            self.hint_generation.send_replace(next);
        }
        inserted
    }

    fn subscribe_hints(&self) -> watch::Receiver<u64> {
        self.hint_generation.subscribe()
    }

    fn take_hints(&self, provider_key: Option<&str>) -> BTreeSet<ChannelId> {
        lock(&self.hinted)
            .remove(&provider_key.map(str::to_owned))
            .unwrap_or_default()
    }

    /// Remember that this server posted `id`, for a request keyed `key` or none, so the poll that
    /// reads it back can say so, and name the key (`#468 send-dedupe`).
    ///
    /// Bounded to [`SELF_POSTED_MEMORY`] ids, oldest evicted first.
    pub fn note_self_posted(&self, id: &MessageId, key: Option<&str>) {
        let mut guard = lock(&self.self_posted);
        let (order, held) = &mut *guard;
        if held.insert(id.clone(), key.map(str::to_owned)).is_some() {
            return;
        }
        order.push_back(id.clone());
        while order.len() > SELF_POSTED_MEMORY {
            if let Some(evicted) = order.pop_front() {
                held.remove(&evicted);
            }
        }
    }

    /// Whether `id` is one this server posted.
    #[must_use]
    pub fn is_self_posted(&self, id: &MessageId) -> bool {
        lock(&self.self_posted).1.contains_key(id)
    }

    /// Remember that `thread` in `channel` surfaced at `at_ms` (`#3470`).
    ///
    /// A later note for the same thread wins, and that's deliberate: the
    /// post hook notes a joined thread before it knows the class, then
    /// surfaces the row and re-notes at the row's own `surfaced_ms`, which
    /// is the instant timed marks are judged against. Returning early for
    /// a thread already held would leave the earlier guess standing. The
    /// entry moves to the back too, so a thread still being surfaced isn't
    /// the one a busy server evicts.
    pub fn note_surfaced(&self, channel: &ChannelId, thread: &str, at_ms: i64) {
        let mut held = lock(&self.surfaced);
        held.retain(|(c, t, _)| c != channel || t != thread);
        held.push_back((channel.clone(), thread.to_owned(), at_ms));
        while held.len() > SURFACED_MEMORY {
            held.pop_front();
        }
    }

    /// Remember that a landed post joined `thread` in `channel` at
    /// `at_ms`, whatever it classes as now (`#3470`).
    ///
    /// The first note stands, unlike [`Self::note_surfaced`]: the owner
    /// joined the thread when the first post landed, and a later post in
    /// the same thread mustn't move the instant a later classification
    /// will surface it at. A real surfacing still wins over this note in
    /// [`Self::surfaced_in_process`], since a row's instant is the one
    /// timed marks know.
    pub fn note_joined(&self, channel: &ChannelId, thread: &str, at_ms: i64) {
        let mut held = lock(&self.joined);
        if held.iter().any(|(c, t, _)| c == channel && t == thread) {
            return;
        }
        held.push_back((channel.clone(), thread.to_owned(), at_ms));
        while held.len() > JOINED_MEMORY {
            held.pop_front();
        }
    }

    /// The threads this process knows the owner stands in, in `channel`,
    /// with when (`#3470`): joined threads, with a real surfacing's instant
    /// standing over a joined note for the same thread.
    /// `surface_in_memory` only files a thread a view already holds as
    /// system, so an ordinary thread here costs a lookup and nothing else.
    #[must_use]
    pub fn surfaced_in_process(&self, channel: &ChannelId) -> Vec<(String, i64)> {
        let mut known: BTreeMap<String, i64> = lock(&self.joined)
            .iter()
            .filter(|(c, _, _)| c == channel)
            .map(|(_, t, at)| (t.clone(), *at))
            .collect();
        for (_, thread, at) in lock(&self.surfaced).iter().filter(|(c, _, _)| c == channel) {
            known.insert(thread.clone(), *at);
        }
        known.into_iter().collect()
    }

    /// Whether `id` is one this server posted, and the key of the request it was posted for.
    fn self_posted_of(&self, id: &MessageId) -> (bool, Option<String>) {
        match lock(&self.self_posted).1.get(id) {
            Some(key) => (true, key.clone()),
            None => (false, None),
        }
    }

    /// Whether anybody is listening for `channel` right now: a subscriber to its own stream, or
    /// to the stream of every channel. `#378 live-reactions`: what the reaction refresh is spent
    /// on — a channel nobody is watching shows its reactions at its next read, as it always did.
    #[must_use]
    pub fn is_watched(&self, channel: &ChannelId) -> bool {
        if lock(&self.all).sender.receiver_count() > 0 {
            return true;
        }
        lock(&self.feeds)
            .get(channel)
            .is_some_and(|feed| feed.sender.receiver_count() > 0)
    }

    /// Remember `message`'s reaction set where this copy reports one, and remember the message
    /// itself either way. `#378 live-reactions`.
    ///
    /// A copy that says nothing about reactions never downgrades a known set: absent is "not
    /// seen", never "none" ([`crate::model::Message::reactions`]). It still marks the message
    /// known, so the first set a later read reports for it reads as a change, not a first sight.
    pub fn note_reactions(&self, channel: &ChannelId, message: &Message) {
        let mut memory = lock(&self.reaction_memory);
        let (order, sets) = memory.entry(channel.clone()).or_default();
        match &message.reactions {
            Some(reactions) => {
                if sets
                    .insert(message.id.clone(), Some(reactions.clone()))
                    .is_none()
                {
                    order.push_back(message.id.clone());
                }
            }
            None => {
                if let std::collections::btree_map::Entry::Vacant(slot) =
                    sets.entry(message.id.clone())
                {
                    slot.insert(None);
                    order.push_back(message.id.clone());
                }
            }
        }
        while order.len() > REACTION_MEMORY {
            if let Some(evicted) = order.pop_front() {
                sets.remove(&evicted);
            }
        }
    }

    /// Whether a READ copy of `message` carries a different reaction set than the remembered
    /// one, remembering the copy's either way — decided and recorded under one lock, so a push
    /// landing meanwhile is never overwritten by this older copy. `#378 live-reactions`.
    ///
    /// A message never seen before is learned silently (`false`): its set reaches the page with
    /// the read that brought it, and announcing it would burst an update per message after every
    /// restart. A KNOWN message is the live case: its first reported set, or a set that moved.
    ///
    /// The last case is gated on `absent_means_none`. Both wire formats drop the field when the
    /// last reaction goes, but absent equally means "this endpoint cannot say"
    /// ([`crate::model::Message::reactions`]) — a bridge may carry reactions on one read path
    /// and not another. So a copy reporting nothing reads as the removal ONLY where the caller
    /// knows this read reports reactions where they exist: some message in the same read carried
    /// a set. Without that, the remembered set stands. For the removal the copy is stamped with
    /// the empty set it means, so what is published says "none" outright.
    #[must_use]
    pub fn reactions_changed(
        &self,
        channel: &ChannelId,
        message: &mut Message,
        absent_means_none: bool,
    ) -> bool {
        let mut memory = lock(&self.reaction_memory);
        let (order, sets) = memory.entry(channel.clone()).or_default();
        let held = sets.get(&message.id).cloned();
        let fresh_slot = held.is_none();
        let changed = match (&held, &message.reactions) {
            (Some(Some(set)), None) if absent_means_none && !set.is_empty() => {
                message.reactions = Some(Vec::new());
                true
            }
            (Some(before), Some(_)) => before != &message.reactions,
            _ => false,
        };
        match &message.reactions {
            Some(reactions) => {
                sets.insert(message.id.clone(), Some(reactions.clone()));
            }
            None => {
                if fresh_slot {
                    sets.insert(message.id.clone(), None);
                }
            }
        }
        if fresh_slot {
            order.push_back(message.id.clone());
            while order.len() > REACTION_MEMORY {
                if let Some(evicted) = order.pop_front() {
                    sets.remove(&evicted);
                }
            }
        }
        changed
    }

    /// Forget `id`'s reaction set: the message is gone, and a reused id must be learned afresh.
    fn forget_reactions(&self, channel: &ChannelId, id: &MessageId) {
        let mut memory = lock(&self.reaction_memory);
        if let Some((order, sets)) = memory.get_mut(channel) {
            sets.remove(id);
            order.retain(|held| held != id);
        }
    }

    /// The newest copy of message `id` of `channel` readers were given, when the hub still
    /// remembers it: the copy it published or updated last, or the one the channel's held window
    /// keeps. `#708 vt-live-push`.
    #[must_use]
    pub fn known_copy(&self, channel: &ChannelId, id: &MessageId) -> Option<Message> {
        self.known_copies(channel, std::slice::from_ref(id))
            .remove(id)
    }

    /// [`LiveHub::known_copy`] for a list of ids, by id (`#3470`).
    ///
    /// A page may name dozens of roots the hub alone holds, and asking one
    /// at a time cloned the channel's held window on every miss. The feed
    /// answers under one lock here, and the window is read once, only for
    /// what the feed couldn't say. The replay tail's copy still wins where
    /// both have one: it carries the version it went out as
    /// (`observed_ms`), which a caller weighs against the message cache's.
    /// A message the hub remembers as deleted answers nothing, whatever
    /// an older window may still be holding.
    pub(crate) fn known_copies(
        &self,
        channel: &ChannelId,
        ids: &[MessageId],
    ) -> BTreeMap<MessageId, Message> {
        let mut found = BTreeMap::new();
        let mut deleted = BTreeSet::new();
        if let Some(feed) = lock(&self.feeds).get(channel) {
            for id in ids {
                match feed.created.get(id) {
                    Some(None) => {
                        deleted.insert(id.clone());
                    }
                    held => {
                        if let Some(message) = feed
                            .tail
                            .iter()
                            .rev()
                            .find(|live| live.message.id == *id && live.kind != LiveKind::Delete)
                            .map(|live| live.message.clone())
                            .or_else(|| held.cloned().flatten())
                        {
                            found.insert(id.clone(), message);
                        }
                    }
                }
            }
        }
        let missing: BTreeSet<&MessageId> = ids
            .iter()
            .filter(|id| !found.contains_key(*id) && !deleted.contains(*id))
            .collect();
        if !missing.is_empty() {
            if let Some(held) = self.recent.snapshot(channel).held {
                for message in held.messages {
                    if missing.contains(&message.id) {
                        found.insert(message.id.clone(), message);
                    }
                }
            }
        }
        found
    }

    /// The newest copy the hub holds of each message of `thread`, oldest
    /// first, with the root its replies name beside them (`#3470`).
    ///
    /// What a decision about a thread the copy can't answer for asks: an
    /// older walk naming only a thread id, a labels event whose message
    /// stands in one. The root rides along even where it arrived without
    /// a thread record, since that's exactly the copy whose title classes
    /// the thread, and a root whose own membership names another thread
    /// proves nothing here, as it doesn't in `ops::observe_held_roots`.
    /// Messages the hub remembers as deleted stay out, so a deleted
    /// owner's reply can't surface a thread from this window.
    pub(crate) fn known_thread(&self, channel: &ChannelId, thread: &str) -> Vec<Message> {
        let in_thread = |message: &Message| match &message.thread {
            Some(held) => held.id == thread,
            None => message.id.as_str() == thread,
        };
        let mut copies: BTreeMap<MessageId, Message> = BTreeMap::new();
        let mut deleted = BTreeSet::new();
        if let Some(feed) = lock(&self.feeds).get(channel) {
            deleted = feed
                .created
                .iter()
                .filter(|(_, held)| held.is_none())
                .map(|(id, _)| id.clone())
                .collect();
            // Created memory first, then the tail over it in publish
            // order, so the copy that went out last is the one standing.
            for message in feed.created.values().filter_map(Option::as_ref) {
                if in_thread(message) {
                    copies.insert(message.id.clone(), message.clone());
                }
            }
            for live in &feed.tail {
                if live.kind != LiveKind::Delete
                    && !deleted.contains(&live.message.id)
                    && in_thread(&live.message)
                {
                    copies.insert(live.message.id.clone(), live.message.clone());
                }
            }
        }
        if let Some(held) = self.recent.snapshot(channel).held {
            for message in held.messages {
                if in_thread(&message) && !deleted.contains(&message.id) {
                    copies.entry(message.id.clone()).or_insert(message);
                }
            }
        }
        let mut roots: Vec<MessageId> = copies
            .values()
            .filter_map(|message| message.thread.as_ref()?.root_message_id.clone())
            .filter(|root| !copies.contains_key(root) && !deleted.contains(root))
            .collect();
        roots.sort();
        roots.dedup();
        for (id, root) in self.known_copies(channel, &roots) {
            if root
                .thread
                .as_ref()
                .is_none_or(|held| held.id == thread && held.is_root)
            {
                copies.insert(id, root);
            }
        }
        let mut messages: Vec<Message> = copies.into_values().collect();
        sort_oldest_first(&mut messages);
        messages
    }

    /// Publish one already-known message whose reactions changed, as a live update carrying its
    /// full current copy. `#378 live-reactions`.
    ///
    /// Through the feed exactly as an ingested update goes — held window, message cache, replay
    /// tail and all — except that nothing is offered for clearing unread: the message is not new.
    pub fn publish_update(&self, channel: &ChannelId, message: Message) {
        self.publish_update_read(channel, message, None, false);
    }

    /// [`LiveHub::publish_update`] for a copy a read that began at `read`
    /// found, as [`LiveHub::publish_read`] publishes a new message.
    /// `unclassed` says the store wouldn't answer the classification, so
    /// the funnel holds an update it would otherwise drop (`#3470`).
    pub(crate) fn publish_update_read(
        &self,
        channel: &ChannelId,
        message: Message,
        read: Option<crate::cache::ReadStart>,
        unclassed: bool,
    ) -> Published {
        let at = self
            .updates
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        // The hub's epoch is in the id, as it is in the all-stream's cursors: a page reconnecting
        // across a restart with a stale update cursor must get a reset, never a coincidental
        // match against this process's same-numbered update for the same message.
        let live = LiveMessage {
            event_id: format!("{}~u{}-{at}", message.id.as_str(), self.epoch),
            kind: LiveKind::Update,
            historical: false,
            message,
            self_posted: false,
            client_key: None,
        };
        self.publish_to_feed(channel, live, false, read, Classing::of(unclassed))
    }

    /// Publish one message to `channel`, and remember it for replay.
    ///
    /// A publish with no subscribers is NOT a failure: the tail is what a page attaching a moment
    /// later reads, so the message is kept either way.
    pub fn publish(&self, channel: &ChannelId, message: Message) {
        self.publish_read(channel, message, None, false);
    }

    /// [`LiveHub::publish`] a message a read found, the read having begun at `read` (its time by
    /// the message cache's clock, and its stamp): the cache is offered it as of then, not as of
    /// now, so an edit or a deletion the cache learned of while the read was on its way back is not
    /// undone by it, and an erase made meanwhile drops it as it drops the read's own offers.
    /// `#208 persistent-cache`.
    ///
    /// A message a provider's event stream already pushed is not published again (`#452
    /// slack-live-ingest`): this copy goes out as an update only when it says more.
    pub(crate) fn publish_read(
        &self,
        channel: &ChannelId,
        message: Message,
        read: Option<crate::cache::ReadStart>,
        unclassed: bool,
    ) -> Published {
        let (self_posted, client_key) = self.self_posted_of(&message.id);
        let live = LiveMessage {
            event_id: message.id.as_str().to_owned(),
            kind: LiveKind::Create,
            historical: false,
            message,
            self_posted,
            client_key,
        };
        self.publish_inner(
            channel,
            live,
            false,
            read,
            CreatedCheck::Read,
            Classing::of(unclassed),
        )
    }

    /// Publish one thread reply a provider read apart from the channel's own timeline, and
    /// remember it for replay. `#307 slack-reply-live`; see
    /// [`crate::chat::ChatClient::fetch_live`].
    ///
    /// Exactly [`LiveHub::publish`], held windows included, except that the reply is not offered
    /// for clearing unread at the provider ([`crate::upstream_clear`]). It was read out of step
    /// with the channel's own messages, so the poller may not yet have every one of those up to
    /// its instant, and a clear through it could mark read a message vibe-talk never received. The
    /// next message of the channel's own is offered as ever.
    pub fn publish_reply(&self, channel: &ChannelId, message: Message) {
        self.publish_reply_read(channel, message, None, false);
    }

    /// [`LiveHub::publish_reply`] a reply a read found, the read having begun at `read`, as
    /// [`LiveHub::publish_read`] publishes a message of the channel's own: the cache is offered it
    /// as of then. `#208 persistent-cache`.
    pub(crate) fn publish_reply_read(
        &self,
        channel: &ChannelId,
        message: Message,
        read: Option<crate::cache::ReadStart>,
        unclassed: bool,
    ) -> Published {
        let (self_posted, client_key) = self.self_posted_of(&message.id);
        let live = LiveMessage {
            event_id: message.id.as_str().to_owned(),
            kind: LiveKind::Create,
            historical: false,
            message,
            self_posted,
            client_key,
        };
        self.publish_checked(
            channel,
            live,
            false,
            read,
            CreatedCheck::Read,
            Classing::of(unclassed),
            false,
        )
    }

    /// Publish one new message a provider's own event stream pushed with its text, without
    /// reading it again. `#452 slack-live-ingest`.
    ///
    /// Published as the poller would publish the same message — its id as its event id, a thread
    /// reply (`reply`) not offered for clearing unread, as [`LiveHub::publish_reply`] — so that a
    /// page cannot tell the two producers apart, and the poller's later read of it publishes
    /// nothing new ([`CREATED_MEMORY`]). Offered to the message cache as an adapter's push, whose
    /// text a later read proves whole (merge rule 5), under [`crate::cache::ServerFill::Stream`],
    /// which never lets the provider's feed vouch for what the stream did not carry.
    ///
    /// Not published at all when the message is already out ([`Published::Known`]), or is
    /// history ([`Published::History`], [`LiveHub::is_history`]): at or behind the poller's
    /// cursor, older than [`PUSH_STALE_MS`], or, before any seed, older than [`PUSH_NEWS_MS`] at
    /// `now_ms`. A stream replays its
    /// recent history when it resumes, and a page has already read that history; announcing it
    /// again would relay old words into a live conversation as news.
    pub fn publish_pushed(
        &self,
        channel: &ChannelId,
        message: Message,
        reply: bool,
        now_ms: i64,
    ) -> Published {
        self.publish_pushed_inner(channel, message, reply, now_ms, false)
    }

    /// [`LiveHub::publish_pushed`] where `unclassed` says the store
    /// wouldn't answer the classification, so the funnel holds a create
    /// it would otherwise drop and the stream's cursor may move past it
    /// (`#3470`).
    pub(crate) fn publish_pushed_inner(
        &self,
        channel: &ChannelId,
        message: Message,
        reply: bool,
        now_ms: i64,
        unclassed: bool,
    ) -> Published {
        self.publish_stream_create(
            channel,
            message,
            reply,
            now_ms,
            crate::cache::ServerFill::Stream,
            Classing::of(unclassed),
        )
    }

    pub(crate) fn publish_gateway_create(
        &self,
        channel: &ChannelId,
        message: Message,
        reply: bool,
        now_ms: i64,
        unclassed: bool,
    ) -> Published {
        self.publish_stream_create(
            channel,
            message,
            reply,
            now_ms,
            crate::cache::ServerFill::Gateway,
            Classing::of(unclassed),
        )
    }

    fn publish_stream_create(
        &self,
        channel: &ChannelId,
        message: Message,
        reply: bool,
        now_ms: i64,
        source: crate::cache::ServerFill,
        classing: Classing,
    ) -> Published {
        if self.is_history(channel, &message.id, reply, now_ms) {
            return Published::History;
        }
        if reply {
            if let Some(thread) = message.thread.as_ref() {
                self.note_thread_activity(channel, &thread.id, now_ms);
            }
        }
        let (self_posted, client_key) = self.self_posted_of(&message.id);
        let live = LiveMessage {
            event_id: message.id.as_str().to_owned(),
            kind: LiveKind::Create,
            historical: false,
            message,
            self_posted,
            client_key,
        };
        if reply {
            self.publish_checked(
                channel,
                live,
                true,
                None,
                CreatedCheck::Pushed(source),
                classing,
                false,
            )
        } else {
            self.publish_inner(
                channel,
                live,
                true,
                None,
                CreatedCheck::Pushed(source),
                classing,
            )
        }
    }

    /// Publish what a relist of one scope of `channel` found changed: each message readers were
    /// given that the listing holds differently, as an update, and each that lies inside the
    /// listing's span and is gone from it, as a deletion. `#452 slack-live-ingest`; see
    /// [`crate::relist`].
    ///
    /// `thread` is the thread the listing read, or `None` for the channel's own timeline, which
    /// lists thread roots and the messages nobody answered, never a reply: only those can be
    /// missing from it. What readers were given is the hub's own: the copies it published
    /// ([`CREATED_MEMORY`]), the channel's held window, and the messages still waiting for
    /// the store (`#3470`), which readers haven't been given yet and which the diff has to
    /// see anyway — otherwise an upstream edit or deletion of a held create produces
    /// neither, and the drain publishes the stale or deleted copy. The span runs from the listing's
    /// oldest message up to `proven_until_ms` (provider time), or to its newest message when
    /// that is later: a newest page lists everything from its oldest message to the instant its
    /// read began, and the caller holds that instant back by a settling margin, so a message
    /// created just before the read, which the provider may not list yet, is never taken for a
    /// deleted one. A message the provider leaves out of every read (one with no author) is never
    /// one readers were given. An empty listing proves nothing, and deletes nothing.
    ///
    /// An update is not offered to the message cache, which the relist's own read already
    /// offered whole; a deletion is, as a push, since a listing that may leave messages out is
    /// no proof of a deletion to the cache. Each is checked under the feed lock against the copy
    /// it replaces, as a correction is, so a newer copy is never put back.
    pub fn publish_relisted(
        &self,
        channel: &ChannelId,
        listed: &[Message],
        thread: Option<&str>,
        proven_until_ms: i64,
    ) -> (usize, usize) {
        self.publish_relisted_inner(channel, listed, thread, proven_until_ms, false)
    }

    /// [`LiveHub::publish_relisted`] where `unclassed` says the store
    /// wouldn't answer the classification, so the funnel holds an update
    /// it would otherwise drop (`#3470`). A held update counts as neither
    /// an update nor a deletion, because it hasn't gone out yet; the
    /// deletes beside it still do, as a deletion always may.
    pub(crate) fn publish_relisted_inner(
        &self,
        channel: &ChannelId,
        listed: &[Message],
        thread: Option<&str>,
        proven_until_ms: i64,
        unclassed: bool,
    ) -> (usize, usize) {
        let in_scope = |message: &Message| match thread {
            None => message.thread.as_ref().is_none_or(|held| held.is_root),
            Some(thread) => message
                .thread
                .as_ref()
                .is_some_and(|held| held.id == thread),
        };
        let span = listed
            .iter()
            .filter(|message| in_scope(message))
            .filter_map(|message| message.id.numeric())
            .fold(None, |span: Option<(u64, u64)>, id| match span {
                None => Some((id, id)),
                Some((low, high)) => Some((low.min(id), high.max(id))),
            })
            .map(|(low, high)| {
                let proven = MessageId::at_time_ms(proven_until_ms)
                    .numeric()
                    .unwrap_or(0);
                (low, high.max(proven))
            });
        // The held window's copy wins where both have one: it is the copy a correction is
        // checked against below.
        let (mut given, deleted): (BTreeMap<MessageId, Message>, BTreeSet<MessageId>) =
            lock(&self.feeds)
                .get(channel)
                .map(|feed| {
                    let given = feed
                        .created
                        .iter()
                        .filter_map(|(id, held)| Some((id.clone(), held.clone()?)))
                        .collect();
                    let deleted = feed
                        .created
                        .iter()
                        .filter(|(_, held)| held.is_none())
                        .map(|(id, _)| id.clone())
                        .collect();
                    (given, deleted)
                })
                .unwrap_or_default();
        for message in self
            .recent
            .snapshot(channel)
            .held
            .map(|held| held.messages)
            .unwrap_or_default()
        {
            if !deleted.contains(&message.id) {
                given.insert(message.id.clone(), message);
            }
        }
        // Waiting messages last (`#3470`), since the copy kept for each
        // one is already the newest the hub knows — the held copy, or the
        // newer one that went out while it waited, which an orphan update
        // leaves in neither created memory nor the held window. One a
        // deletion already answered for stays out however the bounded
        // memories have moved since.
        let (waiting, waiting_deleted) = self.held_for_relist(channel);
        for id in &waiting_deleted {
            given.remove(id);
        }
        for (id, message) in waiting {
            if !deleted.contains(&id) {
                given.insert(id, message);
            }
        }
        let listed_ids: BTreeSet<&MessageId> = listed.iter().map(|message| &message.id).collect();
        let mut changes: Vec<(LiveKind, Message, Message)> = Vec::new();
        for message in listed {
            if let Some(held) = given.get(&message.id) {
                if !same_to_a_reader(held, message) {
                    changes.push((LiveKind::Update, message.clone(), held.clone()));
                }
            }
        }
        if let Some((low, high)) = span {
            for (id, held) in &given {
                let inside = id.numeric().is_some_and(|id| id >= low && id <= high);
                if inside && in_scope(held) && !listed_ids.contains(id) {
                    changes.push((LiveKind::Delete, held.clone(), held.clone()));
                }
            }
        }
        let (mut updates, mut deletes) = (0, 0);
        for (kind, message, held) in changes {
            let (self_posted, client_key) = if kind == LiveKind::Delete {
                (false, None)
            } else {
                self.self_posted_of(&message.id)
            };
            let at = self
                .updates
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                + 1;
            let live = LiveMessage {
                event_id: format!("{}~r{}-{at}", message.id.as_str(), self.epoch),
                kind,
                historical: false,
                message,
                self_posted,
                client_key,
            };
            let offer = kind == LiveKind::Delete;
            let published = self.publish_to_feed_offering(
                channel,
                live,
                false,
                None,
                offer,
                Some(&held),
                CreatedCheck::Unchecked,
                Classing::of(unclassed),
                false,
            );
            if published == Published::New {
                match kind {
                    LiveKind::Delete => deletes += 1,
                    _ => updates += 1,
                }
            }
        }
        (updates, deletes)
    }

    /// Whether a pushed message `id` of `channel` is history rather than news at `now_ms`: at or
    /// behind the poller's cursor, older than [`PUSH_STALE_MS`], or, before the poller has seeded
    /// the channel, older than [`PUSH_NEWS_MS`]. `#452 slack-live-ingest`; see
    /// [`LiveHub::publish_pushed`]. An id that does not order is never news.
    ///
    /// For a thread reply (`reply`) only the seed counts, not how far the poller has walked the
    /// channel's own messages since: a reply posted just before a message the poller has
    /// already walked past may still be unpublished, and in a thread rooted beyond the newest page
    /// the poller would never publish it.
    #[must_use]
    pub fn is_history(
        &self,
        channel: &ChannelId,
        id: &MessageId,
        reply: bool,
        now_ms: i64,
    ) -> bool {
        let Some(age) = id.created_at_ms().map(|at| now_ms.saturating_sub(at)) else {
            return true;
        };
        match (lock(&self.seeded).get(channel).copied(), id.numeric()) {
            (_, None) => true,
            (Some(cursor), Some(numeric)) => {
                let behind = if reply { cursor.seed } else { cursor.walked };
                numeric <= behind || age > PUSH_STALE_MS
            }
            (None, Some(_)) => age > PUSH_NEWS_MS,
        }
    }

    /// Record the cursor the poller seeded `channel` from, or has walked forward to since: it
    /// only ever moves forward. `#452 slack-live-ingest`.
    pub fn note_poller_cursor(&self, channel: &ChannelId, cursor: u64) {
        let mut cursors = lock(&self.seeded);
        let held = cursors.entry(channel.clone()).or_insert(PollerCursor {
            seed: cursor,
            walked: cursor,
        });
        held.walked = held.walked.max(cursor);
    }

    /// The newest of `channel`'s own messages the poller has walked to, once it has seeded the
    /// channel.
    #[must_use]
    pub fn poller_cursor(&self, channel: &ChannelId) -> Option<u64> {
        lock(&self.seeded).get(channel).map(|cursor| cursor.walked)
    }

    /// Forget the poller's cursor in `channel`: it is off the list, and seeds again if it comes
    /// back.
    pub fn forget_seeded(&self, channel: &ChannelId) {
        lock(&self.seeded).remove(channel);
        // `#708 vt-live-push`: no poller is left to clear them. A mark the
        // held bound made stays (`#3470`), since a poller wasn't going to
        // clear that one either and a channel that comes back seeds from
        // its newest page, not from what the queue let go.
        let mut marks = lock(&self.unreconciled);
        if marks.get(channel).is_some_and(|held| !held.held_dropped) {
            marks.remove(channel);
        }
        drop(marks);
        lock(&self.reread_held).remove(channel);
    }

    /// Ask for `channel`'s next relist now rather than at its interval. `#452 slack-live-ingest`.
    pub fn request_relist(&self, channel: &ChannelId) {
        lock(&self.relist_wanted).insert(channel.clone());
    }

    /// Take every channel whose relist was asked for early.
    #[must_use]
    pub fn take_relist_requests(&self) -> BTreeSet<ChannelId> {
        std::mem::take(&mut *lock(&self.relist_wanted))
    }

    /// Ask for `channel`'s hot walk now rather than at its interval: the stream may have missed
    /// something. `#595 cache-full-history`.
    pub fn request_rewalk(&self, channel: &ChannelId) {
        lock(&self.rewalk_wanted).insert(channel.clone());
    }

    /// Take every channel whose hot walk was asked for early.
    #[must_use]
    pub fn take_rewalk_requests(&self) -> BTreeSet<ChannelId> {
        std::mem::take(&mut *lock(&self.rewalk_wanted))
    }

    /// Note that a stream record arrived at `now_ms`, and say whether it ends a silence of at least
    /// [`STREAM_SILENCE_MS`]: the adapter may have reconnected, and what the stream carried while it
    /// was away is not known. The first record since the server started ends none: the walks a
    /// start begins cover what happened while the server was down. `#595 cache-full-history`.
    pub fn note_stream_record(&self, now_ms: i64) -> bool {
        let mut last = lock(&self.last_stream_record_ms);
        let silent = last.is_some_and(|last| now_ms.saturating_sub(last) >= STREAM_SILENCE_MS);
        *last = Some(now_ms);
        silent
    }

    /// When the last stream record arrived, local time, if one has since the server started.
    #[must_use]
    pub fn last_stream_record_ms(&self) -> Option<i64> {
        *lock(&self.last_stream_record_ms)
    }

    /// Note a chat bridge's sink record (`#3226`), persisting the evidence.
    pub fn note_bridge_record(&self, now_ms: i64) {
        *lock(&self.last_bridge_record_ms) = Some(now_ms);
        self.save_evidence();
    }

    /// Load persisted delivery evidence (`#3236`): a restart with nothing
    /// posted yet isn't an outage, and memory alone called it one.
    pub fn attach_evidence(&self, path: std::path::PathBuf) {
        if let Ok(raw) = std::fs::read(&path) {
            if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&raw) {
                *lock(&self.last_bridge_record_ms) = value
                    .get("last_bridge_record_ms")
                    .and_then(serde_json::Value::as_i64);
                *lock(&self.last_stream_record_ms) = value
                    .get("last_stream_record_ms")
                    .and_then(serde_json::Value::as_i64);
                lock(&self.push_doctor).restarts = value
                    .get("tail_restarts")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
            }
        }
        let _ = self.evidence_file.set(path);
    }

    /// Save delivery evidence atomically, when a file is attached.
    pub fn save_evidence(&self) {
        let Some(path) = self.evidence_file.get() else {
            return;
        };
        let body = serde_json::json!({
            "last_bridge_record_ms": self.last_bridge_record_ms(),
            "last_stream_record_ms": self.last_stream_record_ms(),
            "tail_restarts": lock(&self.push_doctor).restarts,
        })
        .to_string();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
            let beside = dir.join(format!(".push-evidence-{}.tmp", std::process::id()));
            if std::fs::write(&beside, body).is_ok() {
                let _ = std::fs::rename(&beside, path);
            }
        }
    }

    /// When a bridge sink last delivered, if one has since the server started.
    #[must_use]
    pub fn last_bridge_record_ms(&self) -> Option<i64> {
        *lock(&self.last_bridge_record_ms)
    }

    /// Say whether this server's tail child is running (`#3226`).
    pub fn set_tail_running(&self, running: bool) {
        self.tail_running
            .store(running, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether the tail child is running now.
    #[must_use]
    pub fn tail_running(&self) -> bool {
        self.tail_running.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether push delivery is whole (`#3226`): the tail child running and a
    /// bridge sink having delivered. Either half alone is degraded, because a
    /// stream tailed as a person carries none of the bridges' replies.
    #[must_use]
    pub fn push_live(&self) -> bool {
        self.tail_running() && self.last_bridge_record_ms().is_some()
    }

    /// The channels a page is watching now (`#3226`): what degraded polling
    /// spends its budget on first.
    #[must_use]
    pub fn watched_channels(&self) -> BTreeSet<ChannelId> {
        lock(&self.feeds)
            .iter()
            .filter(|(_, feed)| feed.sender.receiver_count() > 0)
            .map(|(channel, _)| channel.clone())
            .collect()
    }

    /// Now, on the clock that dates the message cache's copies, when one is attached; otherwise
    /// the wall clock. `#708 vt-live-push`.
    #[must_use]
    pub fn now_ms(&self) -> i64 {
        self.cache
            .get()
            .and_then(|sink| sink.cache())
            .map_or_else(crate::store::now_ms, |cache| cache.now_ms())
    }

    /// Note that `channel` may be missing messages from `since_ms` (this hub's clock) on, or from
    /// before anything this process read (`None`), for `why`: its live read failed, left thread replies unread, or its event stream lost or could
    /// not apply records. `#708 vt-live-push`. The owner's rule: the server never presents a view as
    /// complete when it cannot rule out that messages are missing. An answer from this server's
    /// copy says so until a live read that began at or after `since_ms` ends well
    /// ([`LiveHub::note_reconciled`]). An earlier mark stands: the channel is complete only as of
    /// the earliest.
    pub fn note_unreconciled(&self, channel: &ChannelId, since_ms: Option<i64>, why: &'static str) {
        self.mark(channel, since_ms, why, false, false);
    }

    /// [`LiveHub::note_unreconciled`] for what the provider's event stream lost or could not
    /// apply: while the relist runs, cleared only once a relist of the channel begun after it has
    /// read it too ([`LiveHub::note_relisted`]), since the poller's read reaches only the newest
    /// page and the threads whose roots moved.
    pub fn note_stream_unreconciled(
        &self,
        channel: &ChannelId,
        since_ms: Option<i64>,
        why: &'static str,
    ) {
        let relisted = self
            .relist_running
            .load(std::sync::atomic::Ordering::Relaxed);
        self.mark(channel, since_ms, why, relisted, false);
    }

    fn mark(
        &self,
        channel: &ChannelId,
        since_ms: Option<i64>,
        why: &'static str,
        relist: bool,
        held_dropped: bool,
    ) {
        let noted_ms = self.now_ms();
        let mut marks = lock(&self.unreconciled);
        match marks.get_mut(channel) {
            Some(held) => {
                held.noted_ms = held.noted_ms.max(noted_ms);
                held.needs_relist |= relist;
                if since_ms < held.since_ms {
                    held.since_ms = since_ms;
                    // The dropped half keeps its sentence, since it's the
                    // one that says when the mark ends.
                    if !held.held_dropped {
                        held.why = why;
                    }
                }
                if held_dropped {
                    held.held_dropped = true;
                    held.why = why;
                }
            }
            None => {
                marks.insert(
                    channel.clone(),
                    Unreconciled {
                        since_ms,
                        noted_ms,
                        why,
                        needs_relist: relist,
                        held_dropped,
                    },
                );
            }
        }
    }

    /// Note that the relist runs, so marks the event stream makes wait for it. Called once, by
    /// [`crate::relist::relist_forever`].
    pub fn note_relist_running(&self) {
        self.relist_running
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Note that a relist of `channel` begun at `began_ms` (this hub's clock) read every scope it
    /// meant to: a mark made before it began no longer waits for a relist. `#708 vt-live-push`.
    pub fn note_relisted(&self, channel: &ChannelId, began_ms: i64) {
        if let Some(held) = lock(&self.unreconciled).get_mut(channel) {
            if held.noted_ms < began_ms {
                held.needs_relist = false;
            }
        }
    }

    /// Remember `held`, replies of `channel` the message cache holds whose thread a seed asked to
    /// be read again (`#708 vt-live-push`): the read brings them back, and they are not news. A
    /// set with no bound, unlike the hub's memory of what it published, so a long thread cannot
    /// push its own oldest replies out of it and have them announced again.
    pub fn note_reread_held(&self, channel: &ChannelId, held: impl IntoIterator<Item = MessageId>) {
        lock(&self.reread_held)
            .entry(channel.clone())
            .or_default()
            .extend(held);
    }

    /// Whether `id` is one of `channel`'s replies a re-read brought back that the cache held,
    /// forgetting it.
    fn take_reread_held(&self, channel: &ChannelId, id: &MessageId) -> bool {
        let mut held = lock(&self.reread_held);
        let Some(ids) = held.get_mut(channel) else {
            return false;
        };
        let found = ids.remove(id);
        if ids.is_empty() {
            held.remove(channel);
        }
        found
    }

    /// Note that a live read of `channel` that began at `began_ms` ended well, having read every
    /// thread it had to: a mark made before that read began is now read; one made while it ran
    /// stands. `#708 vt-live-push`. A mark the held-publish bound made stands either way
    /// (`#3470`), because an ordinary tick reads forward from a cursor that's already past
    /// what the queue let go, and the thread places moved with it.
    pub fn note_reconciled(&self, channel: &ChannelId, began_ms: i64) {
        lock(&self.reconciled_ms)
            .entry(channel.clone())
            .and_modify(|held| *held = (*held).max(began_ms))
            .or_insert(began_ms);
        let mut marks = lock(&self.unreconciled);
        if marks.get(channel).is_some_and(|held| {
            held.noted_ms < began_ms && !held.needs_relist && !held.held_dropped
        }) {
            marks.remove(channel);
        }
    }

    /// When a live read of `channel` that ended well last began, if one has since this process
    /// started: what a mark made now dates the channel's completeness to. `#708 vt-live-push`.
    #[must_use]
    pub fn reconciled_ms(&self, channel: &ChannelId) -> Option<i64> {
        lock(&self.reconciled_ms).get(channel).copied()
    }

    /// Since when `channel` may be missing messages, and why, when it may be. `#708
    /// vt-live-push`.
    #[must_use]
    pub fn unreconciled(&self, channel: &ChannelId) -> Option<Unreconciled> {
        lock(&self.unreconciled).get(channel).copied()
    }

    /// Remember that a reply was just pushed in `thread` of `channel`, at `now_ms`.
    pub fn note_thread_activity(&self, channel: &ChannelId, thread: &str, now_ms: i64) {
        let mut active = lock(&self.active_threads);
        let threads = active.entry(channel.clone()).or_default();
        threads.retain(|(held, _)| held != thread);
        threads.push_back((thread.to_owned(), now_ms));
        while threads.len() > ACTIVE_THREAD_MEMORY {
            threads.pop_front();
        }
    }

    /// The threads of `channel` a reply was pushed in at or after `since_ms`, most recent first.
    #[must_use]
    pub fn active_threads(&self, channel: &ChannelId, since_ms: i64) -> Vec<String> {
        lock(&self.active_threads)
            .get(channel)
            .map(|threads| {
                threads
                    .iter()
                    .rev()
                    .filter(|(_, at)| *at >= since_ms)
                    .map(|(thread, _)| thread.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Publish one event delivered by an external adapter.
    ///
    /// Returns `false` when this channel has already accepted `event_id` inside the bounded
    /// de-duplication window. The duplicate is not broadcast or added to the replay tail.
    pub fn publish_ingested(
        &self,
        event_id: String,
        kind: LiveKind,
        historical: bool,
        channel: &ChannelId,
        message: Message,
    ) -> bool {
        self.publish_ingested_inner(event_id, kind, historical, channel, message, false)
            == Published::New
    }

    /// [`LiveHub::publish_ingested`] where `unclassed` says the store
    /// wouldn't answer the classification (`#3470`), answering what became
    /// of the event rather than a boolean. [`Published::Held`] is neither
    /// an acknowledgement nor a duplicate, and the route has to tell it
    /// from both: calling it a duplicate is what told an adapter never to
    /// send a definition answer again, while acknowledging it would take
    /// the one message nothing can read again into memory alone, where a
    /// restart loses it. The copy still waits here, so a drain may well
    /// publish it first; the adapter's retry then folds into the waiting
    /// entry, publishes normally, or deduplicates against the event id the
    /// drain already sent.
    pub(crate) fn publish_ingested_inner(
        &self,
        event_id: String,
        kind: LiveKind,
        historical: bool,
        channel: &ChannelId,
        message: Message,
        unclassed: bool,
    ) -> Published {
        let (self_posted, client_key) = if kind == LiveKind::Delete {
            (false, None)
        } else {
            self.self_posted_of(&message.id)
        };
        let live = LiveMessage {
            event_id: format!("{INGEST_EVENT_PREFIX}{event_id}"),
            kind,
            historical,
            message,
            self_posted,
            client_key,
        };
        self.publish_inner(
            channel,
            live,
            true,
            None,
            CreatedCheck::Unchecked,
            Classing::of(unclassed),
        )
    }

    fn publish_inner(
        &self,
        channel: &ChannelId,
        live: LiveMessage,
        deduplicate: bool,
        read: Option<crate::cache::ReadStart>,
        check: CreatedCheck,
        classing: Classing,
    ) -> Published {
        // Both producers reach this, so it is where a created message is noted for clearing at
        // its provider: one map update and a wake-up, after the feed lock is released. A held
        // create carries that duty with it, since only this function knows it had one.
        let created = (live.kind == LiveKind::Create)
            .then(|| (live.message.id.clone(), live.message.timestamp.clone()));
        let published =
            self.publish_checked(channel, live, deduplicate, read, check, classing, true);
        if published == Published::New {
            if let Some((id, timestamp)) = created {
                self.upstream_clear.offer_parts(channel, &id, &timestamp);
            }
        }
        published
    }

    /// Publish a correction of a message a reader may already have been shown: an edit or a
    /// deletion a background refresh found after the message cache answered a newest page
    /// from what it held (`#384 cache-serve`). Broadcast, replayed and merged into the held
    /// windows like any event, so a page showing the served copy is put right where it stands.
    ///
    /// Unlike every other publish, nothing is offered to the message cache: the refresh's own
    /// read has already offered what it saw, whole, under its fill, and offering the same
    /// message again as a push would hold its text as possibly a snippet. Nor is a correction
    /// offered for clearing unread at the provider: it is not a message that just arrived.
    ///
    /// `message` replaces the copy `served_as` — what the reader was shown — and the publish
    /// checks, under the feed lock, that the channel's held window still holds that copy (or
    /// the correction itself already): a newer copy that arrived since the refresh checked
    /// the cache is never overwritten backwards by its correction. A held window that never
    /// held the message proves nothing, and the correction goes out.
    pub fn publish_correction(
        &self,
        channel: &ChannelId,
        kind: LiveKind,
        message: Message,
        served_as: &Message,
    ) {
        self.publish_correction_inner(channel, kind, message, served_as, false);
    }

    /// [`LiveHub::publish_correction`] where `unclassed` says the store
    /// wouldn't answer the classification, so the funnel holds a correction
    /// it would otherwise drop (`#3470`). The copy readers were shown rides
    /// along, which is what stops the drain putting an older text back over
    /// a newer sighting that landed while the correction waited.
    pub(crate) fn publish_correction_inner(
        &self,
        channel: &ChannelId,
        kind: LiveKind,
        message: Message,
        served_as: &Message,
        unclassed: bool,
    ) -> Published {
        let (self_posted, client_key) = if kind == LiveKind::Delete {
            (false, None)
        } else {
            self.self_posted_of(&message.id)
        };
        let at = self
            .updates
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        let live = LiveMessage {
            // Never the message's own id: a create already carries it, and a subscriber
            // resuming after the last event of a named id would skip all between the two.
            // The hub's epoch and counter make it this publish's alone, as a reaction
            // update's id is (`#378 live-reactions`).
            event_id: format!("{}~c{}-{at}", message.id.as_str(), self.epoch),
            kind,
            historical: false,
            message,
            self_posted,
            client_key,
        };
        self.publish_to_feed_offering(
            channel,
            live,
            false,
            None,
            false,
            Some(served_as),
            CreatedCheck::Unchecked,
            Classing::of(unclassed),
            false,
        )
    }

    /// Put one held publish back through the funnel, now that the drain has
    /// classed it (`#3470`).
    ///
    /// A real transcript drops here as it always has, and a definition
    /// answer goes out under its original `ReadStart`, so an edit or a
    /// deletion the cache learned of during the outage isn't undone by the
    /// recovery. What the hub itself learned meanwhile decides the rest,
    /// under the feed lock: a message deleted while it waited doesn't come
    /// back however much traffic evicted the deletion from created memory,
    /// a newer copy that went out with a create makes this one nothing, and
    /// a newer copy that went out as an update alone goes out once here as
    /// the create still owed. A create that would have been offered for
    /// clearing unread is offered now that it's really out.
    ///
    /// Every entry the drain took comes through here, refusals included,
    /// since this is where its tracking is resolved.
    pub(crate) fn publish_held(&self, held: HeldPublish) -> Published {
        let created = (held.clear_upstream && held.live.kind == LiveKind::Create).then(|| {
            (
                held.live.message.id.clone(),
                held.live.message.timestamp.clone(),
            )
        });
        let channel = held.channel.clone();
        let id = held.live.message.id.clone();
        let kind = held.live.kind;
        let published = self.publish_to_feed_offering(
            &held.channel,
            held.live,
            held.deduplicate,
            held.read,
            held.offer_to_cache,
            held.replaces.as_ref(),
            held.check,
            Classing::Drained {
                seq: held.seq,
                merged: held.merged,
            },
            held.clear_upstream,
        );
        {
            let mut state = lock(&self.held_publishes);
            // A create this drain stood for a message whose newer copy had
            // gone out as an update alone stands for any other entry still
            // waiting for it, so the newest copy isn't created twice. A
            // copy held after that update isn't answered for here: its own
            // place in the held order is later than the fate, and the funnel
            // weighs the two.
            if kind == LiveKind::Create && matches!(published, Published::New | Published::Updated)
            {
                if let Some((seq, HeldFate::Published { created, .. })) = state
                    .tracked
                    .get_mut(&(channel.clone(), id.clone()))
                    .and_then(|tracking| tracking.fate.as_mut())
                {
                    if *seq > held.seq {
                        *created = true;
                    }
                }
            }
            state.finish(&channel, &id);
        }
        if published == Published::New {
            if let Some((id, timestamp)) = created {
                self.upstream_clear.offer_parts(&channel, &id, &timestamp);
            }
        }
        published
    }

    fn publish_to_feed(
        &self,
        channel: &ChannelId,
        live: LiveMessage,
        deduplicate: bool,
        read: Option<crate::cache::ReadStart>,
        classing: Classing,
    ) -> Published {
        self.publish_to_feed_offering(
            channel,
            live,
            deduplicate,
            read,
            true,
            None,
            CreatedCheck::Unchecked,
            classing,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn publish_checked(
        &self,
        channel: &ChannelId,
        live: LiveMessage,
        deduplicate: bool,
        read: Option<crate::cache::ReadStart>,
        check: CreatedCheck,
        classing: Classing,
        clear_upstream: bool,
    ) -> Published {
        self.publish_to_feed_offering(
            channel,
            live,
            deduplicate,
            read,
            true,
            None,
            check,
            classing,
            clear_upstream,
        )
    }

    /// `replaces`, for a correction, is the copy readers were shown: when the held window has
    /// since taken a different copy of the message, the correction publishes nothing, rather
    /// than putting an older text back over it.
    ///
    /// `check` says how a create is held against the messages already created (`#452
    /// slack-live-ingest`), under the feed lock, so a push and a read of the same message racing
    /// each other publish it once. `classing` says whether the producer could class it at
    /// all, and `clear_upstream` whether a new create is offered for clearing unread, which
    /// only the caller above this funnel knows.
    #[allow(clippy::too_many_arguments)]
    fn publish_to_feed_offering(
        &self,
        channel: &ChannelId,
        mut live: LiveMessage,
        deduplicate: bool,
        read: Option<crate::cache::ReadStart>,
        offer_to_cache: bool,
        replaces: Option<&Message>,
        check: CreatedCheck,
        classing: Classing,
        clear_upstream: bool,
    ) -> Published {
        // `#1886 vibe-talk-transcripts-view` (part A): an agent transcript
        // message is never live news. Every producer funnels through here,
        // so this one check keeps trace roots and entries out of every
        // page's stream, replay tail, held windows and call relay — the
        // paths the timeline route's exclusion cannot reach, which is how
        // a fresh daily root still reached Main on a reload. A deletion is
        // still published, so a copy a page saved before this rule is
        // taken out. The class is the one the timeline reads use: the
        // thread record's, or the fixed root title's. A copy this server
        // stamped as system stands, whatever trace class or title it also
        // carries (`#3453`): the system row vetoes the transcript class,
        // the cache has to hold the exchange for the week someone unhides
        // it, and egress still decides who sees it. Only this server stamps
        // system, since ingest scrubs a carried stamp before it classes.
        if live.kind != LiveKind::Delete
            && live.message.system.is_none()
            && live
                .message
                .thread
                .as_ref()
                .is_none_or(|thread| thread.system.is_none())
            && transcript_class(&live.message).is_some()
        {
            // Nobody could class this one (`#3470`), so the funnel can't
            // tell a real transcript from a definition answer whose system
            // row only the store holds, and dropping it here is what lost
            // the answer: this check stands ahead of dedupe, created
            // memory, the held window, the cache offer and both tails,
            // while the producer's cursor, its thread places and its
            // reaction sets had already moved. The queue is at the funnel
            // rather than in each caller for that reason, since most
            // callers can't rewind what they moved and one of them, adapter
            // ingest, is the only source its channel will ever have.
            // Everything carrying a trace class waits, legitimate
            // transcripts included, and safe traffic may overtake what
            // waited in publish order. That's the honest cost of an outage
            // path, where the alternative was loss; what it may not do is
            // be undone by the drain, which the tracked fate below decides.
            if classing == Classing::Failed {
                self.hold_publish(HeldPublish {
                    channel: channel.clone(),
                    live,
                    seq: 0,
                    merged: false,
                    deduplicate,
                    read,
                    offer_to_cache,
                    replaces: replaces.cloned(),
                    check,
                    clear_upstream,
                });
                return Published::Held;
            }
            return Published::Known;
        }
        let mut feeds = lock(&self.feeds);
        let mut read = read;
        let mut offer_to_cache = offer_to_cache;
        let mut replaces = replaces;
        // What the hub learned about this message while it waited
        // (`#3470`), decided here because the funnel is where every newer
        // copy went out — an edit from the poller's `changed`, a reaction
        // set, a relist update, a correction, a create of its own, a
        // deletion — so no producer needs its own overtaken check. Under
        // the feed lock, which is also where those publishes recorded the
        // fate, so one racing the drain can't slip between the decision
        // and the send.
        if let Classing::Drained { seq, .. } = classing {
            let fate = lock(&self.held_publishes)
                .tracked
                .get(&(channel.clone(), live.message.id.clone()))
                .and_then(|tracking| tracking.fate.clone())
                // A deletion is terminal, so it answers for a copy held
                // after it too — a stale read that began before it landed.
                // A published copy only answers for entries held before it,
                // since this orders copies by arrival and compares no read
                // time, so one held later is taken for the newer sighting
                // even where its read began first.
                .filter(|(at, fate)| *at > seq || matches!(fate, HeldFate::Deleted))
                .map(|(_, fate)| fate);
            match fate {
                Some(HeldFate::Deleted) => return Published::Known,
                Some(HeldFate::Published { created, newest }) => {
                    if live.kind != LiveKind::Create || created {
                        return Published::Known;
                    }
                    // The newer copy went out as an update alone, and an
                    // update inserts nothing: the held window folds one in
                    // only where it already holds the message, and the page
                    // does the same before asking for a re-read, which may
                    // not cover a hidden thread's row at all. So the create
                    // this entry owed still goes out, once, carrying the
                    // newest copy rather than the stale one. The drain's own
                    // classification stands over the copy's stamps, since
                    // it classed the channel after that update went out,
                    // and what the newer copy says nothing about survives
                    // from the held one. Nothing is offered to the cache:
                    // the read or push that published the newer copy offered
                    // it already, under its own fill.
                    //
                    // The stamp stands whole, a held copy with no thread
                    // included (`#3468`). The refresh keeps the record
                    // now, so that shape shouldn't reach here, but the
                    // funnel shouldn't depend on it: the message's own
                    // system stamp is the drain's decision, so a thread
                    // only the newer copy brought takes that stamp, and no
                    // transcript class rides along beside it. The newest
                    // copy only got through the guard above carrying a
                    // class because a system stamp stood beside it, and
                    // the drain either vetoes the class with a system
                    // decision of its own or clears the stamp — where a
                    // cleared stamp doesn't say whether a surfaced row
                    // vetoed the class or the thread was ordinary all
                    // along, so there's no reading of it that keeps the
                    // class safely. Leaving the copy's thread stamps
                    // instead left the message and its thread disagreeing,
                    // and `observe_hub_stamp` reads the thread's where
                    // the message's is `None`, so the decision the drain
                    // had just replaced taught itself straight back.
                    let (system, class) = live.message.thread.as_ref().map_or_else(
                        || (live.message.system.clone(), None),
                        |thread| (thread.system.clone(), thread.class.clone()),
                    );
                    let mut message = *newest;
                    if message.reactions.is_none() {
                        message.reactions.clone_from(&live.message.reactions);
                    }
                    message.system.clone_from(&live.message.system);
                    match &mut message.thread {
                        Some(thread) => {
                            thread.system = system;
                            thread.class = class;
                        }
                        None => message.thread.clone_from(&live.message.thread),
                    }
                    live.message = message;
                    read = None;
                    offer_to_cache = false;
                    replaces = None;
                }
                None => {}
            }
        }
        // This copy's version on this server's clock: when the read that found it began, or now
        // for a change pushed to this server. `#473 replication-c7-server-versions`.
        let observed_ms = read
            .as_ref()
            .map_or_else(crate::store::now_ms, crate::cache::ReadStart::observed_ms);
        // A correction overtaken under this lock publishes nothing: the held window — raw
        // copies, as a serve hands back — now holds a copy of the message that is neither
        // what was served nor the correction, so a newer sighting of it has landed since.
        if let Some(replaces) = replaces {
            let held = self.recent.snapshot(channel).held;
            let overtaken = held
                .as_ref()
                .and_then(|held| {
                    held.messages
                        .iter()
                        .find(|message| message.id == live.message.id)
                })
                .is_some_and(|now| {
                    // Classification stamps don't count as a newer sighting
                    // (`#3470`): a correction now arrives stamped, the cache
                    // scrubbed the copy it came from, and the held window may
                    // hold either form. Comparing them whole would read a
                    // stamp as somebody else's edit and drop the correction.
                    let now = without_classification_stamp(now);
                    now != without_classification_stamp(replaces)
                        && now != without_classification_stamp(&live.message)
                });
            if overtaken {
                return Published::Known;
            }
        }
        let feed = feeds.entry(channel.clone()).or_insert_with(new_feed);
        // Deleted before it waited, where created memory still says so
        // (`#3470`): the drain mustn't bring it back either, and the fate
        // above answers for a deletion that arrived while it waited,
        // however much traffic evicted that one from this memory. The
        // checked creates below already refused a late
        // copy, but an adapter's create, a correction and a reaction update
        // are all unchecked, and they would have gone out over the top of a
        // deletion everybody had already been told about. Under the feed
        // lock, so a deletion racing the drain can't slip between the check
        // and the send.
        if matches!(classing, Classing::Drained { .. })
            && live.kind != LiveKind::Delete
            && feed.created.get(&live.message.id) == Some(&None)
        {
            return Published::Known;
        }
        let created_standing = matches!(feed.created.get(&live.message.id), Some(Some(_)));
        if deduplicate {
            if !feed.dedupe.insert(live.event_id.clone()) {
                return Published::Known;
            }
            feed.dedupe_order.push_back(live.event_id.clone());
            while feed.dedupe_order.len() > INGEST_DEDUPE_MEMORY {
                if let Some(evicted) = feed.dedupe_order.pop_front() {
                    feed.dedupe.remove(&evicted);
                }
            }
        }
        let mut outcome = Published::New;
        // An entry more than one waiting copy folded into is checked as a
        // read's create is, whatever its create arrived as (`#3470`): the
        // create alone may already be known, which a pushed check would
        // refuse whole, while the update it now carries still deserves to
        // go out. The check itself stands, so the cache offer below keeps
        // the fill the copy really came from.
        let merged = matches!(classing, Classing::Drained { merged: true, .. });
        if live.kind == LiveKind::Create && (check != CreatedCheck::Unchecked || merged) {
            if let Some(held) = feed.created.get(&live.message.id) {
                let Some(held) = held else {
                    // Deleted since: a late copy brings nothing back.
                    return Published::Known;
                };
                if (matches!(check, CreatedCheck::Pushed(_)) && !merged)
                    || same_to_a_reader(held, &live.message)
                {
                    return Published::Known;
                }
                // A read's copy of a message a push already put out, saying more than the push
                // did: an update, under an id of its own, as a reaction update is.
                let at = self
                    .updates
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    + 1;
                live.event_id = format!("{}~u{}-{at}", live.message.id.as_str(), self.epoch);
                live.kind = LiveKind::Update;
                outcome = Published::Updated;
            }
        }
        // This publish is going out, so it answers for a message still
        // waiting for the store (`#3470`). Only tracked ids are recorded,
        // and a drained publish records nothing: a copy held after it is
        // newer than the one draining, and must still get its own turn.
        if !matches!(classing, Classing::Drained { .. }) {
            lock(&self.held_publishes).record(channel, &live, created_standing);
        }
        let remembered = match live.kind {
            LiveKind::Delete => Some(None),
            LiveKind::Create => Some(Some(live.message.clone())),
            LiveKind::Update => None,
        };
        // `#549 own-read-stored`. A message out for the first time is a first sight: noted for its
        // read state to be decided, in the background. One brief lock, never a wait.
        if live.kind == LiveKind::Create && outcome == Published::New {
            self.own_sightings
                .note(channel, &live.message, live.self_posted);
        }
        if let Some(held) = feed.created.get_mut(&live.message.id) {
            if live.kind == LiveKind::Delete {
                *held = None;
            } else if held.is_some() {
                *held = Some(live.message.clone());
            }
        } else if let Some(remembered) = remembered {
            feed.created.insert(live.message.id.clone(), remembered);
            feed.created_order.push_back(live.message.id.clone());
            while feed.created_order.len() > CREATED_MEMORY {
                if let Some(evicted) = feed.created_order.pop_front() {
                    feed.created.remove(&evicted);
                }
            }
        }
        // `#378 live-reactions`. Every producer teaches the reaction memory here, so a set a
        // push or a read already brought is never re-announced by the poller's refresh.
        if live.kind == LiveKind::Delete {
            self.forget_reactions(channel, &live.message.id);
        } else {
            self.note_reactions(channel, &live.message);
        }
        self.recent.merge(channel, &live);
        // `#208 persistent-cache`. Queued for the message cache here, under the feed lock and
        // before the send below, so every change a subscriber can have seen is already in the
        // cache's queue by the time it could read the cache. Never waits; see `Sink::offer_push`.
        // A correction (`#384 cache-serve`) is the one publish offered nothing: the read that
        // found the change offered it already, whole. Its subscribers see no less for that:
        // what a correction says was in the cache's queue before the correction was checked.
        if offer_to_cache {
            if let Some(sink) = self.cache.get() {
                // `#452 slack-live-ingest`: a stream's push vouches for no feed, since the stream
                // carries no edits or deletions.
                let producer = if let CreatedCheck::Pushed(source) = check {
                    source
                } else if deduplicate {
                    crate::cache::ServerFill::Ingest
                } else {
                    crate::cache::ServerFill::Poller
                };
                sink.offer_push(channel, &live, producer, read);
            }
        }
        // Stamped for readers only, after the cache and the held window took the copy as found.
        live.message.observed_ms.get_or_insert(observed_ms);
        feed.tail.push_back(live.clone());
        while feed.tail.len() > REPLAY_TAIL {
            feed.tail.pop_front();
        }
        // `#337 voice-relay-silent`. And into the stream of every channel, still under the feed
        // lock, so its order is the order every channel's own stream saw.
        {
            let mut all = lock(&self.all);
            all.published += 1;
            let arrival = Arrival {
                seq: all.published,
                channel: channel.clone(),
                live: live.clone(),
            };
            all.tail.push_back(arrival.clone());
            while all.tail.len() > ALL_TAIL {
                all.tail.pop_front();
            }
            let _ = all.sender.send(arrival);
        }
        let _ = feed.sender.send(live);
        outcome
    }

    /// Attach to a channel, replaying what was published after `after`.
    ///
    /// **The receiver is created BEFORE the tail is read, under the same lock.** That ordering is
    /// the whole correctness of this function: attaching afterwards leaves a window in which a
    /// message is published after the tail was copied and before the receiver exists, and it is
    /// gone — the one outcome the recovery story is supposed to rule out. Holding the lock across
    /// both is what makes it atomic with respect to [`LiveHub::publish`].
    ///
    /// `after` is an event id the caller has already seen. When it is still in the tail, exactly
    /// what follows it is replayed. Every missing id forces a reset, including a numeric id from the
    /// polling producer: once the bounded tail has evicted the cursor, numeric ordering can identify
    /// newer retained creates but cannot prove that nothing was lost before them. It also cannot
    /// place push updates and deletes. Replaying either a partial tail or nothing would therefore
    /// hide a gap.
    #[must_use]
    pub fn subscribe(&self, channel: &ChannelId, after: Option<&MessageId>) -> Subscription {
        let mut feeds = lock(&self.feeds);
        let feed = feeds.entry(channel.clone()).or_insert_with(new_feed);
        let receiver = feed.sender.subscribe();
        let (replay, reset_on_attach) = match after {
            None => (feed.tail.iter().cloned().collect(), false),
            Some(after) => {
                if let Some(position) = feed
                    .tail
                    .iter()
                    .rposition(|held| held.event_id == after.as_str())
                {
                    (
                        feed.tail.iter().skip(position + 1).cloned().collect(),
                        false,
                    )
                } else {
                    (Vec::new(), true)
                }
            }
        };
        Subscription {
            replay,
            receiver,
            reset_on_attach,
        }
    }

    /// Attach to every channel at once, from `after` — a cursor this hub handed out — or, with
    /// none, from now. `#337 voice-relay-silent`.
    ///
    /// The receiver is created before the tail is read, under one lock, for the reason
    /// [`LiveHub::subscribe`] gives. A fresh attach replays NOTHING: a page in a call wants what
    /// arrives during it, and every channel's history is not that. A cursor of this process's
    /// still covered by [`ALL_TAIL`] replays exactly what followed it; any other cursor — another
    /// process's, one past what was published, one whose successors fell out of the tail — is a
    /// gap this stream cannot fill, and is answered with a reset.
    #[must_use]
    pub fn subscribe_all(&self, after: Option<&str>) -> AllSubscription {
        let all = lock(&self.all);
        let receiver = all.sender.subscribe();
        let position = all.published;
        let resumable = |seq: u64| {
            let oldest = all.tail.front().map_or(position + 1, |held| held.seq);
            seq <= position && seq + 1 >= oldest
        };
        let (replay, reset_on_attach) = match after.map(|cursor| self.all_seq(cursor)) {
            None => (Vec::new(), false),
            Some(Some(seq)) if resumable(seq) => (
                all.tail
                    .iter()
                    .filter(|held| held.seq > seq)
                    .cloned()
                    .collect(),
                false,
            ),
            Some(_) => (Vec::new(), true),
        };
        AllSubscription {
            start: after.is_none().then_some(position),
            replay,
            receiver,
            reset_on_attach,
        }
    }

    /// The cursor naming [`Arrival::seq`] `seq` in this process: what the stream of every
    /// channel sends as each event's `id`, and a page sends back as `Last-Event-ID`.
    #[must_use]
    pub fn all_cursor(&self, seq: u64) -> String {
        format!("{}.{seq}", self.epoch)
    }

    /// The `seq` a cursor names, or `None` for one this process did not hand out.
    fn all_seq(&self, cursor: &str) -> Option<u64> {
        let (epoch, seq) = cursor.trim().split_once('.')?;
        if epoch != self.epoch {
            return None;
        }
        seq.parse().ok()
    }
}

/// `message` with everything a classification stamp writes cleared, for
/// the funnel's overtaken comparison (`#3470`).
///
/// The class and the system stamp go, and so do the name, the sentence and
/// the reading facts a system stamp clears, plus the noise flags beside
/// them. What's left is what a provider said, which is the only half that
/// can say whether a newer sighting landed. A correction whose whole
/// change was a name or an unread count therefore still publishes, since
/// nothing here reads as overtaken.
fn without_classification_stamp(message: &Message) -> Message {
    let mut message = message.clone();
    message.noise = false;
    message.bridge_warning = false;
    message.system = None;
    if let Some(thread) = &mut message.thread {
        thread.class = None;
        thread.system = None;
        thread.display_name = None;
        thread.summary = None;
        thread.unread_count = None;
        thread.unread_exact = false;
        thread.root_done = None;
        thread.replies_done = None;
        thread.binding = None;
    }
    message
}

fn new_feed() -> Feed {
    let (sender, _) = broadcast::channel(BROADCAST_CAPACITY);
    Feed {
        sender,
        tail: VecDeque::new(),
        dedupe_order: VecDeque::new(),
        dedupe: BTreeSet::new(),
        created_order: VecDeque::new(),
        created: BTreeMap::new(),
    }
}

/// The SSE event name every arriving message carries.
pub const EVENT_MESSAGE: &str = "message";
/// The SSE event name for a changed message.
pub const EVENT_MESSAGE_UPDATE: &str = "message_update";
/// The SSE event name for a removed message.
pub const EVENT_MESSAGE_DELETE: &str = "message_delete";

/// The SSE event name that ends a stream a subscriber fell too far behind on.
///
/// A page that receives this must RE-READ the channel through `/messages`. It is deliberately not
/// a resumption: the messages that fell out of the broadcast buffer are gone from this stream, and
/// resuming short would be the silent drop this whole design exists to rule out.
pub const EVENT_RESET: &str = "reset";

/// The SSE event name a synced-settings change carries, on both streams.
/// `#457 settings-server-side`. Its data is a `ClientSettings` holding only the
/// entries that changed. It carries no stream `id`: it is not part of either
/// stream's message order, and a cursor must never be moved by it.
pub const EVENT_SETTINGS: &str = "settings";

/// The SSE event name for the end of a walk of a view's older history. `#2264
/// vibe-talk-all-view-older-load-stuck`.
pub const EVENT_OLDER: &str = "older";
/// A document fetch flight ended (`#2852`).
pub const EVENT_DOCUMENT: &str = "document";

/// The SSE event name for a landed thread list (`#2848 cache-miss-at-once`): a
/// thread-list read begun behind a dated answer, carrying its summaries and way back.
pub const EVENT_THREADS: &str = "threads";

/// How many `older` events one slow subscriber may fall behind before it skips some: each is
/// one walk's end, at most one per channel view at a time.
const OLDER_CAPACITY: usize = 64;

/// The SSE event name for a message's labels changed from a menu. `#2279
/// vibe-talk-post-facto-labels`.
pub const EVENT_LABELS: &str = "labels";

/// The SSE event name for a summariser-health change. `#2722
/// vibe-talk-summaries-health-live-push`.
pub const EVENT_SUMMARIES_HEALTH: &str = "summaries_health";

/// How many `labels` events one slow subscriber may fall behind before it skips some: each is
/// one owner tap, so a page this far behind is reading a fresh copy anyway.
const LABELS_CAPACITY: usize = 256;

/// Turn one [`Subscription`] into the body of a Server-Sent Events response.
///
/// The replay tail goes out first, oldest first, then everything live. Each event carries an
/// `id:` cursor so a reconnecting browser's `Last-Event-ID` has something to send back, and a
/// typed event name so the page does not have to guess create/update/delete from payload shape.
///
/// **Every event says whether it came out of the tail (`replayed: true`) or arrived live
/// (`replayed: false`).** Without that the two are indistinguishable on the wire, and a page that
/// attaches with no `Last-Event-ID` — a fresh sign-in, a channel change, the reconnect after an
/// `event: reset` — is handed up to [`REPLAY_TAIL`] messages it must render but must NOT announce.
/// Announcing them means relaying stale channel text into a live, BILLED conversation as "a
/// message was just posted", which is the same "existing history labelled as new" failure that
/// [`poll_once`]'s seeding tick exists to prevent, arriving through the other door.
///
/// A subscriber that falls further behind than [`BROADCAST_CAPACITY`] gets one
/// [`EVENT_RESET`] and the stream ENDS. See its documentation for why that is better than
/// resuming.
///
/// **Every message is judged against the owner's noise rules on its way OUT**, not when it was
/// published. `#196 auto-read-noise`: a rule is evaluated on the message's current text each time
/// it is served, and the tail can be minutes old — a rule added or a message rescued since then
/// has to be reflected in what a page attaching now is told. `app` and `channel` are what that
/// needs; the replay burst shares one reading of the rules, and each live event takes a fresh one.
///
/// `show_system` is this subscription's own (`#3453 vibe-talk-system-messages`). The hub keeps
/// system traffic whole — cache, recent windows and replay tails included, because an answer
/// nobody looks at for a week still has to be there when someone unhides it — and [`stream_egress`]
/// decides per subscriber on the way out, which is also why toggling it means reconnecting.
pub fn events(
    subscription: Subscription,
    app: AppState,
    channel: ChannelInfo,
    caller: crate::auth::Scope,
    show_system: bool,
) -> impl futures_util::Stream<Item = Result<axum::response::sse::Event, std::convert::Infallible>>
{
    struct State {
        replay: VecDeque<LiveMessage>,
        receiver: broadcast::Receiver<LiveMessage>,
        reset_on_attach: bool,
        done: bool,
        app: AppState,
        channel: ChannelId,
        /// How the channel's provider writes, for the rendered body each message event carries.
        /// `#217 markdown-blocks`.
        markup: crate::render::Markup,
        /// The origin mention profiles link to for this channel, when one can be derived
        /// (`#1722 vibe-talk-mention-link-not-clickable`, [`crate::render::profile_base_for`]).
        profiles: Option<String>,
        /// The rules as they stood when the replay burst began. Up to [`REPLAY_TAIL`] events go
        /// out back to back on attach, and two store reads for each would be the attach's whole
        /// cost for no change in the answer.
        replay_noise: Option<crate::noise::NoiseFilter>,
        /// Who is listening, for the colours of threads met on the way out (`#427
        /// server-thread-hues`): a write-scope subscriber's stream colours a thread nobody has
        /// coloured yet — one that arrived by a path that does not colour, or before a store was
        /// attached — and a read-scope one only carries colours already assigned, as every read
        /// does. Polled and ingested arrivals are coloured before they are published, so this
        /// is the backstop, not the usual path.
        caller: crate::auth::Scope,
        /// Whether this subscriber asked to see system messages (`#3453`), captured at attach:
        /// the flag belongs to the connection, and the page reconnects when it toggles.
        show_system: bool,
        /// The burst's colours, decided once for the whole tail, as `replay_noise` is.
        replay_hues: Option<std::collections::BTreeMap<String, u16>>,
        /// The whole replay tail's classification, built before its first
        /// frame (`#3470`): an owner's reply in the tail surfaces its
        /// thread before the rows ahead of it are decided, so a reconnect
        /// gets the exchange whole rather than the reply alone. The bool
        /// says the build happened; a tail of deletes alone needs no view.
        replay_classed: bool,
        replay_classification: Option<crate::classification::Classification>,
        /// System traffic this connection has suppressed, so a thread that
        /// surfaces live can end it with a reset instead of leaving the
        /// page holding a reply without the rows before it.
        suppressed: SuppressedSystem,
        /// Synced-settings changes to carry between messages (`#457
        /// settings-server-side`): the other thing every open page must hear.
        settings_receiver: broadcast::Receiver<Vec<crate::client_settings::SyncedSetting>>,
        /// Ends of older-history walks, this channel's carried (`#2264`).
        older_receiver: broadcast::Receiver<crate::contract::LiveOlderEvent>,
        documents_receiver: broadcast::Receiver<crate::contract::LiveDocumentEvent>,
        /// Landed thread lists, this channel's carried (`#2848`).
        threads_receiver: broadcast::Receiver<crate::contract::LiveThreadsEvent>,
        /// Label changes, this channel's carried (`#2279`).
        labels_receiver: broadcast::Receiver<crate::contract::LiveLabelsEvent>,
        summaries_receiver: broadcast::Receiver<crate::contract::LiveSummariesHealthEvent>,
        /// The standing at attach, sent once before anything live: a page
        /// whose own first summary requests beat its subscription must still
        /// learn the banner state it missed.
        summaries_initial: Option<crate::contract::LiveSummariesHealthEvent>,
    }
    let (summaries_receiver, summaries_initial) = attach_summaries(&app);
    let markup = crate::render::markup_for(&app.config, &channel);
    let profiles = crate::render::profile_base_for(&app.config, &channel);
    let settings_receiver = app.live.subscribe_settings();
    let older_receiver = app.live.subscribe_older();
    let documents_receiver = app.live.subscribe_documents();
    let threads_receiver = app.live.subscribe_threads();
    let labels_receiver = app.live.subscribe_labels();
    let start = State {
        replay: subscription.replay.into_iter().collect(),
        receiver: subscription.receiver,
        reset_on_attach: subscription.reset_on_attach,
        done: false,
        app,
        channel: channel.id,
        markup,
        profiles,
        replay_noise: None,
        caller,
        show_system,
        replay_hues: None,
        replay_classed: false,
        replay_classification: None,
        suppressed: SuppressedSystem::default(),
        settings_receiver,
        older_receiver,
        documents_receiver,
        threads_receiver,
        labels_receiver,
        summaries_receiver,
        // A reset stream ends at its reset frame: no attach standing after it.
        summaries_initial: summaries_initial.filter(|_| !subscription.reset_on_attach),
    };
    futures_util::stream::unfold(start, |mut state| async move {
        if state.reset_on_attach {
            state.reset_on_attach = false;
            state.done = true;
            return Some((Ok(reset_event(0)), state));
        }
        // Before the replay, and that's the point (`#3470`): a reset sent
        // for a replayed frame ends the stream, so the next call mustn't
        // carry on with the tail behind it, skipping the frame that failed.
        if state.done {
            return None;
        }
        if let Some(event) = state.summaries_initial.take() {
            return Some((Ok(summaries_health_event(&event)), state));
        }
        if !state.replay_classed && !state.replay.is_empty() {
            state.replay_classed = true;
            match replay_classification(
                &state.app,
                &state.channel.clone(),
                state.replay.iter(),
                crate::ops::Writes::for_caller(state.caller),
            )
            .await
            {
                Ok(classification) => state.replay_classification = classification,
                Err(_) => {
                    state.done = true;
                    return Some((Ok(reset_event(0)), state));
                }
            }
        }
        while let Some(mut held) = state.replay.pop_front() {
            // `#1886` part A and `#3453`: a transcript in the tail isn't
            // replayed to a page, and neither is system traffic this
            // subscriber didn't ask for. Skipping one here sends no id, so
            // a reconnect re-skips it. A thread the tail itself surfaces
            // isn't skipped at all, since the whole tail was classed above
            // before this loop decided anything.
            let egress = match &state.replay_classification {
                Some(classification) => egress_classed(
                    classification,
                    &state.channel.clone(),
                    &mut held,
                    state.show_system,
                    &mut state.suppressed,
                ),
                // A tail of deletes alone built no view, and a delete needs
                // none. Anything else here would be a frame nobody classed,
                // which a reset answers honestly.
                None if held.kind == LiveKind::Delete => Egress::Emit,
                None => Egress::Reset,
            };
            match egress {
                Egress::Emit => {}
                Egress::Suppress => continue,
                Egress::Reset => {
                    state.done = true;
                    return Some((Ok(reset_event(0)), state));
                }
            }
            if state.replay_noise.is_none() {
                state.replay_noise =
                    Some(crate::noise::filter_for(&state.app, &state.channel).await);
                // The whole burst's colours in one deciding, this first event included.
                let refs = crate::ops::hue_refs_of(
                    std::iter::once(&held.message)
                        .chain(state.replay.iter().map(|live| &live.message)),
                    &[],
                    None,
                );
                state.replay_hues = Some(
                    crate::ops::hues_for(&state.app, state.caller, &state.channel, &refs).await,
                );
            }
            if let Some(hues) = &state.replay_hues {
                if held.kind != LiveKind::Delete {
                    crate::ops::stamp_hues(std::slice::from_mut(&mut held.message), hues);
                }
            }
            if let Some(noise) = &state.replay_noise {
                judge(
                    noise,
                    &state.app,
                    &state.channel,
                    state.markup,
                    state.profiles.as_deref(),
                    &mut held,
                );
            }
            return Some((Ok(message_event(&held, true)), state));
        }
        // Messages and settings changes, whichever comes first. A settings receiver
        // that fell behind loses only settings frames — the page re-reads the whole
        // document when it reconnects or refocuses — so lag there is skipped, never
        // the reset a lagged message receiver earns. A suppressed message
        // (`#1886` part A, `#3453`) is skipped the same way: wait for the
        // next event, and send no id for the one that went by.
        let live = loop {
            let next = loop {
                tokio::select! {
                    message = state.receiver.recv() => break message,
                    settings = state.settings_receiver.recv() => {
                        match settings {
                            Ok(changed) => return Some((Ok(settings_event(changed)), state)),
                            Err(broadcast::error::RecvError::Lagged(_))
                            | Err(broadcast::error::RecvError::Closed) => {
                                state.settings_receiver = state.app.live.subscribe_settings();
                            }
                        }
                    }
                    older = state.older_receiver.recv() => {
                        match older {
                            Ok(event) if event.channel_id == state.channel => {
                                match older_egress(
                                    &state.app,
                                    &event,
                                    state.show_system,
                                    crate::ops::Writes::in_memory_for(state.caller),
                                )
                                .await
                                {
                                    Egress::Emit => return Some((Ok(older_event(&event)), state)),
                                    Egress::Suppress => {}
                                    Egress::Reset => {
                                        state.done = true;
                                        return Some((Ok(reset_event(0)), state));
                                    }
                                }
                            }
                            Ok(_) => {}
                            Err(broadcast::error::RecvError::Lagged(_))
                            | Err(broadcast::error::RecvError::Closed) => {
                                state.older_receiver = state.app.live.subscribe_older();
                            }
                        }
                    }
                    document = state.documents_receiver.recv() => {
                        match document {
                            Ok(event) => {
                                return Some((Ok(document_event(&event)), state));
                            }
                            Err(broadcast::error::RecvError::Lagged(_))
                            | Err(broadcast::error::RecvError::Closed) => {
                                state.documents_receiver =
                                    state.app.live.subscribe_documents();
                            }
                        }
                    }
                    threads = state.threads_receiver.recv() => {
                        match threads {
                            Ok(event) if event.channel_id == state.channel => {
                                // `#3453`: the broadcast is shared, so this
                                // subscriber's flag is applied here, the only
                                // place this receiver exists. The event has no
                                // id, so dropping summaries can't disturb a
                                // cursor, and its way back stays the raw one.
                                match threads_for_subscriber(
                                    &state.app,
                                    event,
                                    state.show_system,
                                    crate::ops::Writes::for_caller(state.caller),
                                )
                                .await
                                {
                                    Some(event) => return Some((Ok(threads_event(&event)), state)),
                                    None => {
                                        state.done = true;
                                        return Some((Ok(reset_event(0)), state));
                                    }
                                }
                            }
                            Ok(_) => {}
                            Err(broadcast::error::RecvError::Lagged(_))
                            | Err(broadcast::error::RecvError::Closed) => {
                                state.threads_receiver = state.app.live.subscribe_threads();
                            }
                        }
                    }
                    labels = state.labels_receiver.recv() => {
                        match labels {
                            Ok(event) if event.channel_id == state.channel => {
                                match labels_egress(
                                    &state.app,
                                    &event,
                                    state.show_system,
                                    crate::ops::Writes::in_memory_for(state.caller),
                                )
                                .await
                                {
                                    Egress::Emit => return Some((Ok(labels_event(&event)), state)),
                                    Egress::Suppress => {}
                                    Egress::Reset => {
                                        state.done = true;
                                        return Some((Ok(reset_event(0)), state));
                                    }
                                }
                            }
                            Ok(_) => {}
                            Err(broadcast::error::RecvError::Lagged(_))
                            | Err(broadcast::error::RecvError::Closed) => {
                                state.labels_receiver = state.app.live.subscribe_labels();
                            }
                        }
                    }
                    summaries = state.summaries_receiver.recv() => {
                        match summaries {
                            Ok(event) => {
                                return Some((Ok(summaries_health_event(&event)), state));
                            }
                            Err(broadcast::error::RecvError::Lagged(_))
                            | Err(broadcast::error::RecvError::Closed) => {
                                state.summaries_receiver =
                                    state.app.live.subscribe_summaries_health();
                            }
                        }
                    }
                }
            };
            match next {
                Ok(mut held) => {
                    match stream_egress(
                        &state.app,
                        &state.channel.clone(),
                        &mut held,
                        state.show_system,
                        crate::ops::Writes::for_caller(state.caller),
                        &mut state.suppressed,
                    )
                    .await
                    {
                        Egress::Emit => break Ok(held),
                        Egress::Suppress => continue,
                        Egress::Reset => {
                            state.done = true;
                            return Some((Ok(reset_event(0)), state));
                        }
                    }
                }
                other => break other,
            }
        };
        match live {
            Ok(mut live) => {
                if live.kind != LiveKind::Delete {
                    crate::ops::attach_message_hues(
                        &state.app,
                        state.caller,
                        &state.channel,
                        std::slice::from_mut(&mut live.message),
                    )
                    .await;
                }
                let noise = crate::noise::filter_for(&state.app, &state.channel).await;
                judge(
                    &noise,
                    &state.app,
                    &state.channel,
                    state.markup,
                    state.profiles.as_deref(),
                    &mut live,
                );
                Some((Ok(message_event(&live, false)), state))
            }
            Err(broadcast::error::RecvError::Lagged(missed)) => {
                state.done = true;
                Some((Ok(reset_event(missed)), state))
            }
            Err(broadcast::error::RecvError::Closed) => None,
        }
    })
}

/// Turn one [`AllSubscription`] into the body of the stream of every channel: `GET
/// /api/v1/live/stream`. `#337 voice-relay-silent`.
///
/// A page in a call reads it so that a message in ANY channel on the owner's list reaches the
/// call, not only one in the channel on screen, whose stream ([`events`]) was the only one it had.
/// Each event is the one that channel's own stream sends — the same payload, judged against the
/// noise rules and rendered the same way on its way out — under this stream's own cursor as its
/// `id`, so one `Last-Event-ID` resumes every channel at once.
///
/// * A fresh attach first sends one event with an `id` and nothing else: where it starts. A page
///   that drops before any message arrives still has a cursor to resume from.
/// * Resumed, it replays what followed the cursor, as `replayed` and `from_tail`, as a
///   channel's stream replays its tail; the page tells those apart from a fresh attach's history
///   by having sent the cursor.
/// * A channel off the list — the owner took it off, or it was never on it — is not watched: its
///   event goes out as a bare `id`, which moves the cursor past it and carries nothing.
/// * A cursor it cannot resume from, or a subscriber further behind than
///   [`ALL_BROADCAST_CAPACITY`], gets one [`EVENT_RESET`] and the stream ends, as [`events`] does.
pub fn all_events(
    subscription: AllSubscription,
    app: AppState,
    caller: crate::auth::Scope,
    show_system: bool,
) -> impl futures_util::Stream<Item = Result<axum::response::sse::Event, std::convert::Infallible>>
{
    struct State {
        start: Option<u64>,
        replay: VecDeque<Arrival>,
        receiver: broadcast::Receiver<Arrival>,
        reset_on_attach: bool,
        done: bool,
        app: AppState,
        caller: crate::auth::Scope,
        /// Whether this subscriber asked to see system messages (`#3453`), as in [`events`].
        show_system: bool,
        /// Each replayed channel's whole-tail classification, as in
        /// [`events`]: built before the tail's first frame, so a bare
        /// cursor never moves this resume point past rows an owner's reply
        /// later in the same tail would have surfaced.
        replay_classed: bool,
        replay_classifications: BTreeMap<ChannelId, crate::classification::Classification>,
        suppressed: SuppressedSystem,
        settings_receiver: broadcast::Receiver<Vec<crate::client_settings::SyncedSetting>>,
        /// Ends of older-history walks, for listed channels (`#2264`).
        older_receiver: broadcast::Receiver<crate::contract::LiveOlderEvent>,
        documents_receiver: broadcast::Receiver<crate::contract::LiveDocumentEvent>,
        /// Label changes, for listed channels (`#2279`).
        labels_receiver: broadcast::Receiver<crate::contract::LiveLabelsEvent>,
        summaries_receiver: broadcast::Receiver<crate::contract::LiveSummariesHealthEvent>,
        summaries_initial: Option<crate::contract::LiveSummariesHealthEvent>,
    }
    let (summaries_receiver, summaries_initial) = attach_summaries(&app);
    let settings_receiver = app.live.subscribe_settings();
    let older_receiver = app.live.subscribe_older();
    let documents_receiver = app.live.subscribe_documents();
    let labels_receiver = app.live.subscribe_labels();
    let start = State {
        start: subscription.start,
        replay: subscription.replay.into_iter().collect(),
        receiver: subscription.receiver,
        reset_on_attach: subscription.reset_on_attach,
        done: false,
        app,
        caller,
        show_system,
        replay_classed: false,
        replay_classifications: BTreeMap::new(),
        suppressed: SuppressedSystem::default(),
        settings_receiver,
        older_receiver,
        documents_receiver,
        labels_receiver,
        summaries_receiver,
        summaries_initial: summaries_initial.filter(|_| !subscription.reset_on_attach),
    };
    futures_util::stream::unfold(start, |mut state| async move {
        if state.reset_on_attach {
            state.reset_on_attach = false;
            state.done = true;
            return Some((Ok(reset_event(0)), state));
        }
        // Before the replay, as in `events`: a reset for a replayed frame
        // ends this stream too, rather than resuming behind the frame that
        // failed under a fresh cursor.
        if state.done {
            return None;
        }
        if let Some(position) = state.start.take() {
            let cursor = state.app.live.all_cursor(position);
            return Some((Ok(axum::response::sse::Event::default().id(cursor)), state));
        }
        if let Some(event) = state.summaries_initial.take() {
            return Some((Ok(summaries_health_event(&event)), state));
        }
        if !state.replay_classed && !state.replay.is_empty() {
            state.replay_classed = true;
            let channels: BTreeSet<ChannelId> = state
                .replay
                .iter()
                .map(|arrival| arrival.channel.clone())
                .filter(|channel| state.app.channel(channel.as_str()).is_some())
                .collect();
            for channel in channels {
                match replay_classification(
                    &state.app,
                    &channel,
                    state
                        .replay
                        .iter()
                        .filter(|arrival| arrival.channel == channel)
                        .map(|arrival| &arrival.live),
                    crate::ops::Writes::for_caller(state.caller),
                )
                .await
                {
                    Ok(Some(classification)) => {
                        state.replay_classifications.insert(channel, classification);
                    }
                    Ok(None) => {}
                    Err(_) => {
                        state.done = true;
                        return Some((Ok(reset_event(0)), state));
                    }
                }
            }
        }
        let (mut arrival, from_tail) = if let Some(held) = state.replay.pop_front() {
            (held, true)
        } else {
            // As in `events`: settings changes ride this stream too, and lag on
            // their receiver is skipped rather than reset.
            let next = loop {
                tokio::select! {
                    arrival = state.receiver.recv() => break arrival,
                    settings = state.settings_receiver.recv() => {
                        match settings {
                            Ok(changed) => return Some((Ok(settings_event(changed)), state)),
                            Err(broadcast::error::RecvError::Lagged(_))
                            | Err(broadcast::error::RecvError::Closed) => {
                                state.settings_receiver =
                                    state.app.live.subscribe_settings();
                            }
                        }
                    }
                    older = state.older_receiver.recv() => {
                        match older {
                            Ok(event) if state.app.channel(event.channel_id.as_str()).is_some() => {
                                match older_egress(
                                    &state.app,
                                    &event,
                                    state.show_system,
                                    crate::ops::Writes::in_memory_for(state.caller),
                                )
                                .await
                                {
                                    Egress::Emit => return Some((Ok(older_event(&event)), state)),
                                    Egress::Suppress => {}
                                    Egress::Reset => {
                                        state.done = true;
                                        return Some((Ok(reset_event(0)), state));
                                    }
                                }
                            }
                            Ok(_) => {}
                            Err(broadcast::error::RecvError::Lagged(_))
                            | Err(broadcast::error::RecvError::Closed) => {
                                state.older_receiver = state.app.live.subscribe_older();
                            }
                        }
                    }
                    document = state.documents_receiver.recv() => {
                        match document {
                            Ok(event) => {
                                return Some((Ok(document_event(&event)), state));
                            }
                            Err(broadcast::error::RecvError::Lagged(_))
                            | Err(broadcast::error::RecvError::Closed) => {
                                state.documents_receiver =
                                    state.app.live.subscribe_documents();
                            }
                        }
                    }
                    labels = state.labels_receiver.recv() => {
                        match labels {
                            Ok(event) if state.app.channel(event.channel_id.as_str()).is_some() => {
                                match labels_egress(
                                    &state.app,
                                    &event,
                                    state.show_system,
                                    crate::ops::Writes::in_memory_for(state.caller),
                                )
                                .await
                                {
                                    Egress::Emit => return Some((Ok(labels_event(&event)), state)),
                                    Egress::Suppress => {}
                                    Egress::Reset => {
                                        state.done = true;
                                        return Some((Ok(reset_event(0)), state));
                                    }
                                }
                            }
                            Ok(_) => {}
                            Err(broadcast::error::RecvError::Lagged(_))
                            | Err(broadcast::error::RecvError::Closed) => {
                                state.labels_receiver = state.app.live.subscribe_labels();
                            }
                        }
                    }
                    summaries = state.summaries_receiver.recv() => {
                        match summaries {
                            Ok(event) => {
                                return Some((Ok(summaries_health_event(&event)), state));
                            }
                            Err(broadcast::error::RecvError::Lagged(_))
                            | Err(broadcast::error::RecvError::Closed) => {
                                state.summaries_receiver =
                                    state.app.live.subscribe_summaries_health();
                            }
                        }
                    }
                }
            };
            match next {
                Ok(arrival) => (arrival, false),
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    state.done = true;
                    return Some((Ok(reset_event(missed)), state));
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        };
        let cursor = state.app.live.all_cursor(arrival.seq);
        let Some(channel) = state.app.channel(arrival.channel.as_str()) else {
            return Some((Ok(axum::response::sse::Event::default().id(cursor)), state));
        };
        // `#1886` part A and `#3453`: a suppressed message goes out as a
        // bare cursor, as a message for a channel off the list does. That
        // cursor is why the gate surfaces the owner's reply inline rather
        // than leaving it to a background task — it advances the resume
        // point past whatever it covers, for good. A replayed frame is
        // decided by its channel's whole-tail view, so no bare cursor
        // covers rows the same tail surfaces; a live frame that surfaces
        // a thread this connection already suppressed resets it, and the
        // page re-reads the exchange whole.
        let egress = if from_tail {
            match state.replay_classifications.get(&channel.id) {
                Some(classification) => egress_classed(
                    classification,
                    &channel.id.clone(),
                    &mut arrival.live,
                    state.show_system,
                    &mut state.suppressed,
                ),
                None if arrival.live.kind == LiveKind::Delete => Egress::Emit,
                None => Egress::Reset,
            }
        } else {
            stream_egress(
                &state.app,
                &channel.id.clone(),
                &mut arrival.live,
                state.show_system,
                crate::ops::Writes::for_caller(state.caller),
                &mut state.suppressed,
            )
            .await
        };
        match egress {
            Egress::Emit => {}
            Egress::Suppress => {
                return Some((Ok(axum::response::sse::Event::default().id(cursor)), state));
            }
            Egress::Reset => {
                state.done = true;
                return Some((Ok(reset_event(0)), state));
            }
        }
        let mut live = arrival.live;
        if live.kind != LiveKind::Delete {
            crate::ops::attach_message_hues(
                &state.app,
                state.caller,
                &channel.id,
                std::slice::from_mut(&mut live.message),
            )
            .await;
        }
        let noise = crate::noise::filter_for(&state.app, &channel.id).await;
        let markup = crate::render::markup_for(&state.app.config, &channel);
        let profiles = crate::render::profile_base_for(&state.app.config, &channel);
        judge(
            &noise,
            &state.app,
            &channel.id,
            markup,
            profiles.as_deref(),
            &mut live,
        );
        Some((Ok(message_event_as(&live, from_tail, &cursor)), state))
    })
}

/// Decide whether one outgoing event's message is noise, and render its body and find its heading
/// for the page. A delete carries no text to judge.
///
/// Rendered on the way OUT, like the noise verdict, rather than when it was published: the tail is
/// shared by every subscriber, and only this stream's reader is the page. Its paren tag is recorded
/// first, as a read records a window's (`#242 rich-headers`): the stream is how a new message
/// reaches the page, and the next one from the same agent should not wait for a re-read.
fn judge(
    noise: &crate::noise::NoiseFilter,
    app: &AppState,
    channel: &ChannelId,
    markup: crate::render::Markup,
    profiles: Option<&str>,
    live: &mut LiveMessage,
) {
    if live.kind != LiveKind::Delete {
        noise.mark(std::slice::from_mut(&mut live.message));
        // `#934 voice-page-reply-parent-arrow`. A reply this server posted, sent to every reader as
        // one, whichever way it arrived — the poller's read, a pushed record, the replay — as
        // `ops::stamp` gives it on a read.
        app.reply_pointers
            .fill(std::slice::from_mut(&mut live.message));
        let message = &mut live.message;
        if let Some(tag) = crate::heading::paren_candidate(&message.content, message.author_is_bot)
        {
            app.headings
                .record(channel, &message.author_id, &message.id, tag);
        }
        let confirmed = |tag: &str| app.headings.confirmed(channel, &message.author_id, tag);
        (message.content_html, message.heading) = crate::render::headed_body_in(
            &message.content,
            markup,
            message.author_is_bot,
            &confirmed,
            &message.mentions,
            profiles,
            Some(message.channel_id.as_str()),
        );
        // `#408 copy-upstream-link`: as `ops::stamp` forms it on a read, so a message that
        // arrived live offers its link like one a read brought — and never the one an adapter
        // put there, which is overwritten here as the rendered body is. Routed by the channel
        // the event is for, which a thread message's own channel need not be.
        message.upstream_url = app.providers.client_for(channel).and_then(|client| {
            client.upstream_url(&message.channel_id, &message.id, message.thread.as_ref())
        });
        message.upstream_app_url = app.providers.client_for(channel).and_then(|client| {
            client.upstream_app_url(&message.channel_id, &message.id, message.thread.as_ref())
        });
    }
}

/// The transcript class of `message`, when it belongs to an agent
/// transcript thread (`#1886 vibe-talk-transcripts-view`, `#1608
/// agent-transcripts-timeline`): the class its thread record carries, or,
/// for a root a path brought without one, the class of its fixed title.
fn transcript_class(message: &Message) -> Option<crate::transcripts::ThreadClass> {
    let thread = message.thread.as_ref()?;
    if let Some(class) = &thread.class {
        return Some(class.clone());
    }
    if thread.is_root {
        return crate::transcripts::class_of_title(&message.content);
    }
    None
}

/// What one stream does with one message on its way out (`#3453`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Egress {
    /// Send it, stamped.
    Emit,
    /// A transcript, or system traffic this subscriber didn't ask for.
    Suppress,
    /// The store couldn't say, or a thread this connection suppressed has
    /// since surfaced. The stream ends with a reset rather than guessing
    /// in either direction or sending a reply without its exchange.
    Reset,
}

/// The system threads and roots one connection has suppressed (`#3470`).
///
/// A replay doesn't need this to deliver an exchange whole, because the
/// tail is classed before its first frame. Live traffic does: once a root
/// and an answer have gone by hidden, no later frame can put them back in
/// front of the owner's reply, and a bare cursor on the all-channel
/// stream has already moved the resume point past them. Ending that
/// connection with a reset makes the page re-read, which is safer than
/// inventing a republication order the cursors don't have. Roots stand
/// beside threads for a root a provider brought without a thread record.
#[derive(Default)]
struct SuppressedSystem {
    threads: BTreeSet<(ChannelId, String)>,
    roots: BTreeSet<(ChannelId, String)>,
}

impl SuppressedSystem {
    /// Note one suppressed frame under every name `classification` knows
    /// its thread by, and answer later frames from their own view in
    /// [`Self::covers`]. The two views stand at different moments — the
    /// root may go by before anything joined it, while the reply's view
    /// holds the join — so each side asks the classification it has.
    fn note(
        &mut self,
        classification: &crate::classification::Classification,
        channel: &ChannelId,
        message: &Message,
    ) {
        let (thread, roots) = classification.system_identity(message);
        if let Some(thread) = thread {
            self.threads.insert((channel.clone(), thread));
        }
        for root in roots {
            self.roots.insert((channel.clone(), root));
        }
    }

    fn covers(
        &self,
        classification: &crate::classification::Classification,
        channel: &ChannelId,
        message: &Message,
    ) -> bool {
        let (thread, roots) = classification.system_identity(message);
        thread.is_some_and(|thread| self.threads.contains(&(channel.clone(), thread)))
            || roots
                .iter()
                .any(|root| self.roots.contains(&(channel.clone(), root.clone())))
    }
}

/// Decide one frame from a classification already resolved for its
/// connection, stamping the copy it may send.
///
/// Transcripts always go, and hidden system traffic goes with a note of
/// what was suppressed. That note is what turns a later surfaced frame
/// into a reset: the page re-reads the exchange whole instead of holding
/// the owner's reply without the rows ahead of it. A shown subscriber
/// suppresses no system traffic, so it never earns that reset, and a
/// thread that had already surfaced when this connection attached doesn't
/// either, since nothing of it went by hidden here.
fn egress_classed(
    classification: &crate::classification::Classification,
    channel: &ChannelId,
    live: &mut LiveMessage,
    show_system: bool,
    suppressed: &mut SuppressedSystem,
) -> Egress {
    if live.kind == LiveKind::Delete {
        return Egress::Emit;
    }
    classification.stamp_message(&mut live.message);
    if classification.is_transcript_message(&live.message) {
        return Egress::Suppress;
    }
    if !show_system && classification.is_system_message(&live.message) {
        suppressed.note(classification, channel, &live.message);
        return Egress::Suppress;
    }
    if !show_system
        && classification.is_surfaced_row(
            live.message
                .thread
                .as_ref()
                .map(|thread| thread.id.as_str()),
            live.message.id.as_str(),
        )
        && suppressed.covers(classification, channel, &live.message)
    {
        return Egress::Reset;
    }
    Egress::Emit
}

/// The classification of one channel's whole replay tail, before any of it
/// is decided (`#3470`), or `None` for a tail of deletes alone.
///
/// Classing the tail together is what delivers an exchange whole on a
/// reconnect. Frame by frame, a root and an answer published while nobody
/// was attached are suppressed before the owner's reply later in the same
/// tail surfaces their thread, and the cursor then stands on that reply,
/// so no resume can reach back for them. Together, the held roots, the
/// tail's own titles, the stamps this server put on its copies and its
/// owner replies all teach one view, with a cold cache and without a store
/// included, since the view stands in memory for the burst. The stamps are
/// what a forum thread needs here, since its root's text isn't the title
/// and the copy's offer may still be queued. Deletes teach it nothing: a
/// deleted copy's text shouldn't class or surface anything, and its frame
/// carries only ids.
async fn replay_classification<'a>(
    app: &AppState,
    channel: &ChannelId,
    tail: impl Iterator<Item = &'a LiveMessage>,
    writes: crate::ops::Writes,
) -> Result<Option<crate::classification::Classification>, crate::ops::OpError> {
    let mut evidence: Vec<Message> = tail
        .filter(|live| live.kind != LiveKind::Delete)
        .map(|live| live.message.clone())
        .collect();
    if evidence.is_empty() {
        return Ok(None);
    }
    match crate::ops::classify_hub_messages_with_held_roots(app, channel, &mut evidence, writes)
        .await
    {
        Ok(classification) => Ok(Some(classification)),
        Err(error) => {
            tracing::warn!(%error, %channel, "a replay tail could not be classed; ending the stream with a reset");
            Err(error)
        }
    }
}

/// Decide whether `live` goes out to a subscriber who asked for system
/// messages or didn't, stamping the copy it sends (`#1886
/// vibe-talk-transcripts-view` part A, `#3453
/// vibe-talk-system-messages`).
///
/// The hub still knows nothing about system threads beyond the stamp its
/// producers classed before the funnel, on purpose. That funnel still
/// drops an unmarked message carrying a transcript class or a transcript
/// title before the cache and the tails, and it keeps system traffic
/// whole, because a definition answer nobody looks at for a week still
/// has to be in the cache when someone unhides it. It's synchronous
/// besides, so it couldn't consult the store even if we wanted it to. The
/// display decision therefore lives here, per subscription, by point
/// lookup: a snapshot taken at attach would go stale the moment this
/// server creates a weekly thread or an owner reply surfaces one
/// mid-connection. A replayed frame doesn't come through here, since its
/// whole tail was classed together before the burst
/// ([`replay_classification`]).
///
/// The order inside matters as much as the answer. A delete goes out at
/// once, since its frame carries only ids and a page that saved a copy
/// still has to hear it's gone. Everything else is classed from the store
/// and from what the message proves itself — a carried transcript class, a
/// root title of either kind, a system root known by its own id — and a
/// class learned here is recorded, so later reads know the thread even if
/// no timeline read has carried it yet. The stamp on the frame, and on a
/// root the hub supplied, teaches it too, in memory alone (`#3470`): only
/// this server stamps system, so a stamped forum copy is its own decision
/// coming back, where an ordinary read goes on following the copy's
/// evidence and a rename therefore still works there. A strict-owner reply then surfaces
/// its thread before anything is suppressed, because the all-channels
/// stream answers a suppressed message with a bare cursor and a race with
/// the own-read task would lose the owner's own reply from a call for
/// good. Where this connection already suppressed rows of that thread,
/// [`egress_classed`] answers the surfaced frame with a reset instead, so
/// the page re-reads the exchange whole. Stamping before [`judge`] is
/// what lets the noise judge see the system stamp. Only then do
/// transcripts go always, and system only while it's hidden.
///
/// A store that can't answer ends the stream. Emitting would show
/// infrastructure exactly when something's already wrong, and suppressing
/// would move a cursor past ordinary messages we merely couldn't class;
/// a reset tells the page to re-read, which is the honest answer the
/// routes give as a 500.
async fn stream_egress(
    app: &AppState,
    channel: &ChannelId,
    live: &mut LiveMessage,
    show_system: bool,
    writes: crate::ops::Writes,
    suppressed: &mut SuppressedSystem,
) -> Egress {
    if live.kind == LiveKind::Delete {
        return Egress::Emit;
    }
    let classification = match crate::ops::classification_for_hub_message(
        app,
        channel,
        &live.message,
        writes,
        !live.self_posted,
    )
    .await
    {
        Ok(classification) => classification,
        Err(error) => {
            tracing::warn!(%error, channel = %channel, "a live message could not be classed; ending the stream with a reset");
            return Egress::Reset;
        }
    };
    egress_classed(&classification, channel, live, show_system, suppressed)
}

/// Whether a labels event goes out to this subscriber (`#3470`). The event
/// carries no class on purpose, so egress looks its message id up in the
/// channel's resolved classification itself, as the message-labels list
/// does. A store that can't answer resets the stream, for
/// [`stream_egress`]'s reason.
///
/// An id nobody can place doesn't go to a hidden subscriber. The dismissal
/// analogy doesn't hold at egress: a dismissal whose id is unknown writes
/// a mark a later read drops once the copy can place it, while a labels
/// frame that fails open has already sent the owner's label names, plus
/// hashtags derived from the text. Deletion reaches that case easily,
/// since the hub answers no copy for a message it remembers as gone, and
/// `set_message_label` accepts any id in a configured channel. A shown
/// subscriber still gets it, and a message the copy or the hub holds
/// without a thread is placed — nobody needs to guess where it stands.
async fn labels_egress(
    app: &AppState,
    event: &crate::contract::LiveLabelsEvent,
    show_system: bool,
    writes: crate::ops::Writes,
) -> Egress {
    // The store isn't written here, as it wasn't before, but a surfacing
    // this event derives is noted unless the subscriber is the test
    // credential (`#3470`). The stream knows its caller, so that defence
    // doesn't have to rest on which routes admit it.
    let mut classification = match crate::ops::resolved_classification(
        app,
        &event.channel_id,
        writes,
    )
    .await
    {
        Ok(classification) => classification,
        Err(error) => {
            tracing::warn!(%error, channel = %event.channel_id, "a labels event could not be classed; ending the stream with a reset");
            return Egress::Reset;
        }
    };
    let placed = crate::ops::placed_threads(
        app,
        &event.channel_id,
        std::slice::from_ref(&event.message_id),
    )
    .await;
    // A cache row that names no thread counts as present in
    // `placed_threads`, so a fresher hub copy that does name one is asked
    // here rather than read as threadless. A root the store or a title
    // candidate names is placed by its own id, whatever the copy holds.
    let copy = app.live.known_copy(&event.channel_id, &event.message_id);
    let thread = placed
        .get(event.message_id.as_str())
        .cloned()
        .flatten()
        .or_else(|| {
            copy.as_ref()
                .and_then(|message| message.thread.as_ref().map(|thread| thread.id.clone()))
        })
        .or_else(|| classification.thread_of_root(event.message_id.as_str()));
    // What the hub holds of that thread, before anything is decided
    // (`#3470`): a root only the hub knows classes the labels, and an
    // owner's reply only the hub holds surfaces the thread they stand in.
    // Deciding from the resolved view first would have suppressed both.
    //
    // A copy nobody could name a thread for takes the same teaching,
    // keyed on its own id (`#3468`). That arm holds a threadless copy by
    // construction, and `known_thread` places exactly such a copy in the
    // thread of its own id, its rootless replies beside it. Observing the
    // copy's text alone threw the stamp away, since a forum root's text
    // isn't its title and `observe_messages` deliberately doesn't read a
    // system stamp, while the copy's presence defeated the unknown-id
    // check below. A hidden subscriber got the label names for a root
    // the message stream was suppressing in the same moment. The stamp
    // is this server's own decision here, as it is at message egress:
    // every arrival scrubs a carried one, and this copy came from the
    // hub rather than the cache.
    //
    // The threadless arm then gives the held replies their say over
    // everything that classes as system, as a landed thread list does.
    // A record may have joined this root to a thread named nothing like
    // it, and that thread's held owner reply shouldn't stay unasked
    // because the copy in hand couldn't name it.
    let taught = match (&thread, &copy) {
        (Some(thread), _) => {
            crate::ops::teach_hub_thread(
                app,
                &event.channel_id,
                &mut classification,
                thread,
                writes,
            )
            .await
        }
        (None, Some(copy)) => {
            match crate::ops::teach_hub_thread(
                app,
                &event.channel_id,
                &mut classification,
                copy.id.as_str(),
                writes,
            )
            .await
            {
                Ok(()) => {
                    let threads: Vec<String> =
                        classification.system_thread_ids().into_iter().collect();
                    crate::ops::surface_held_owner_replies(
                        app,
                        &event.channel_id,
                        &mut classification,
                        &threads,
                        writes,
                    )
                    .await
                    .map(|_| ())
                }
                Err(error) => Err(error),
            }
        }
        (None, None) => Ok(()),
    };
    if let Err(error) = taught {
        tracing::warn!(%error, channel = %event.channel_id, "a labels event could not be classed; ending the stream with a reset");
        return Egress::Reset;
    }
    // System only (`#3470`): a menu label is a record the owner made, not
    // a view of the channel, so a transcript's labels arrive whatever its
    // class says and only hidden system traffic follows the flag.
    let excluded = classification.excluded_system(show_system);
    if excluded.covers(thread.as_deref(), event.message_id.as_str()) {
        return Egress::Suppress;
    }
    if classification.is_surfaced_row(thread.as_deref(), event.message_id.as_str()) {
        return Egress::Emit;
    }
    if !placed.contains_key(event.message_id.as_str()) && copy.is_none() {
        return if show_system {
            Egress::Emit
        } else {
            Egress::Suppress
        };
    }
    Egress::Emit
}

/// Whether the end of an older-history walk goes out to this subscriber
/// (`#3470`).
///
/// It carries no text, so what an unfiltered frame leaked was a system
/// thread's existence, its activity and its cursor rather than its rows.
/// A walk that names a thread is decided by that thread's fresh
/// classification, transcripts included, with what the hub holds of the
/// thread teaching it beside the store and the copy (`#3470`): a thread
/// only the hub knows used to leak its existence and its cursor here. A
/// walk of the channel's own views names none and goes out as it always
/// has. A store that can't
/// answer resets the stream, for [`stream_egress`]'s reason, and a thread
/// nothing classes stays ordinary here, which is the unknown-root
/// residual the message path carries too.
async fn older_egress(
    app: &AppState,
    event: &crate::contract::LiveOlderEvent,
    show_system: bool,
    writes: crate::ops::Writes,
) -> Egress {
    let Some(thread) = &event.thread_id else {
        return Egress::Emit;
    };
    let classed = async {
        let mut classification =
            crate::ops::resolved_classification(app, &event.channel_id, writes).await?;
        crate::ops::teach_hub_thread(app, &event.channel_id, &mut classification, thread, writes)
            .await?;
        Ok::<_, crate::ops::OpError>(classification)
    }
    .await;
    let classification = match classed {
        Ok(classification) => classification,
        Err(error) => {
            tracing::warn!(%error, channel = %event.channel_id, "an older event could not be classed; ending the stream with a reset");
            return Egress::Reset;
        }
    };
    if classification.excluded(show_system).contains_thread(thread) {
        Egress::Suppress
    } else {
        Egress::Emit
    }
}

/// One landed thread list as this subscriber may see it (`#3453`), or
/// `None` when the store couldn't say and the stream must reset.
///
/// The summaries are reclassed here, per subscriber, rather than trusted
/// as `publish_behind_page` stamped them (`#3470`). A publish-time stamp
/// goes stale in both directions while a frame waits behind a long replay:
/// a summary classed a moment later reached hidden subscribers whole, and
/// one surfaced after the behind read stayed dropped until another read
/// listed it. The event's own summaries teach the fresh view too, since a
/// name a provider holds separately — a Discord forum thread's — may
/// stand nowhere else this server can look. What the hub holds of every
/// thread the event names teaches it too, unconditionally, as older and
/// labels already ask: filtering to the threads the view already knew
/// were system left a neutral, rootless summary of a thread only the hub
/// held — its title root and answer published a moment ago, in no copy
/// yet — going to a hidden subscriber whole, excerpt included. An owner's
/// reply published a moment ago may stand in no copy yet either, and the held replies
/// then get their say over anything that classes as system. Stamping before the
/// retain is what clears a stale stamp and the reading facts beside it,
/// whichever way the answer moved.
///
/// Transcripts drop out beside hidden system threads. The way back and
/// `has_more` stay raw, as a timeline's cursors do, so an event whose
/// summaries all dropped still carries where the list continues.
async fn threads_for_subscriber(
    app: &AppState,
    mut event: crate::contract::LiveThreadsEvent,
    show_system: bool,
    writes: crate::ops::Writes,
) -> Option<crate::contract::LiveThreadsEvent> {
    let classed = async {
        let mut classification =
            crate::ops::resolved_classification(app, &event.channel_id, writes).await?;
        classification
            .observe_summaries(&*app.store, &event.threads, writes.store())
            .await?;
        let mut named: Vec<String> = event
            .threads
            .iter()
            .map(|summary| summary.id.clone())
            .collect();
        named.sort();
        named.dedup();
        for thread in &named {
            crate::ops::teach_hub_thread(
                app,
                &event.channel_id,
                &mut classification,
                thread,
                writes,
            )
            .await?;
        }
        let threads: Vec<String> = classification.system_thread_ids().into_iter().collect();
        crate::ops::surface_held_owner_replies(
            app,
            &event.channel_id,
            &mut classification,
            &threads,
            writes,
        )
        .await?;
        Ok::<_, crate::ops::OpError>(classification)
    }
    .await;
    let classification = match classed {
        Ok(classification) => classification,
        Err(error) => {
            tracing::warn!(%error, channel = %event.channel_id, "a threads event could not be classed; ending the stream with a reset");
            return None;
        }
    };
    classification.stamp_summaries(&mut event.threads);
    event
        .threads
        .retain(|summary| summary.class.is_none() && (show_system || summary.system.is_none()));
    Some(event)
}

fn message_event(live: &LiveMessage, from_tail: bool) -> axum::response::sse::Event {
    message_event_as(live, from_tail, &live.event_id)
}

/// [`message_event`] under another `id`: the stream of every channel's cursor, rather than the
/// channel's own event id. `#337 voice-relay-silent`.
fn message_event_as(live: &LiveMessage, from_tail: bool, id: &str) -> axum::response::sse::Event {
    let event = axum::response::sse::Event::default()
        .id(id)
        .event(match live.kind {
            LiveKind::Create => EVENT_MESSAGE,
            LiveKind::Update => EVENT_MESSAGE_UPDATE,
            LiveKind::Delete => EVENT_MESSAGE_DELETE,
        });
    // A catch-up event is history even on its first trip through this process. Folding the
    // adapter's classification into the wire's existing `replayed` flag ensures the browser may
    // render it but never announce it to a live voice conversation as something that just
    // happened.
    // `from_tail` keeps the other half apart, because the page's reads depend on it: only an event
    // from the tail is one every read begun after the attach has already seen.
    let replayed = from_tail || live.historical;
    let encoded = match live.kind {
        LiveKind::Create | LiveKind::Update => event.json_data(LiveMessageEvent {
            message: &live.message,
            self_posted: live.self_posted,
            client_key: live.client_key.as_deref(),
            replayed,
            from_tail,
            untrusted_content_notice: crate::untrusted::NOTICE,
        }),
        LiveKind::Delete => event.json_data(LiveDeleteEvent {
            channel_id: live.message.channel_id.clone(),
            message_id: live.message.id.clone(),
            replayed,
            from_tail,
            observed_ms: live.message.observed_ms,
        }),
    };
    // A `Message` is plain data and cannot fail to serialize. If that ever stops being true,
    // ending the stream with a reset is the honest answer: the page re-reads and sees the
    // message, rather than being handed a frame it cannot parse.
    encoded.unwrap_or_else(|_| reset_event(0))
}

fn reset_event(missed: u64) -> axum::response::sse::Event {
    let data = serde_json::to_string(&LiveResetEvent {
        missed,
        detail: "this subscriber fell behind; re-read the channel rather than resuming",
    })
    .unwrap_or_else(|_| format!("{{\"missed\":{missed}}}"));
    axum::response::sse::Event::default()
        .event(EVENT_RESET)
        .data(data)
}

/// A live stream `older` event (`#2264 vibe-talk-all-view-older-load-stuck`): no `id`, as a
/// settings event has none, so it never moves a subscriber's resume cursor.
fn threads_event(event: &crate::contract::LiveThreadsEvent) -> axum::response::sse::Event {
    axum::response::sse::Event::default()
        .event(EVENT_THREADS)
        .json_data(event)
        // Summaries serialize as every timeline page's do; if it ever could fail, the
        // page's next list read answers from the copy the read filled.
        .unwrap_or_else(|_| {
            axum::response::sse::Event::default()
                .event(EVENT_THREADS)
                .data("{}")
        })
}

fn document_event(event: &crate::contract::LiveDocumentEvent) -> axum::response::sse::Event {
    axum::response::sse::Event::default()
        .event(EVENT_DOCUMENT)
        .json_data(event)
        // Plain strings, a bool and integers: serialization cannot fail. If it ever could, the
        // reader's next document read says the same outcome; nothing here is worth ending the
        // stream for.
        .unwrap_or_else(|_| {
            axum::response::sse::Event::default()
                .event(EVENT_DOCUMENT)
                .data("{}")
        })
}

fn older_event(event: &crate::contract::LiveOlderEvent) -> axum::response::sse::Event {
    axum::response::sse::Event::default()
        .event(EVENT_OLDER)
        .json_data(event)
        // Plain strings and a bool: serialization cannot fail. If it ever could, the page's
        // own tap takes the step again; nothing here is worth ending the stream for.
        .unwrap_or_else(|_| {
            axum::response::sse::Event::default()
                .event(EVENT_OLDER)
                .data("{}")
        })
}

/// A live stream `labels` event (`#2279 vibe-talk-post-facto-labels`): no `id`, as a settings
/// event has none, so it never moves a subscriber's resume cursor.
fn labels_event(event: &crate::contract::LiveLabelsEvent) -> axum::response::sse::Event {
    axum::response::sse::Event::default()
        .event(EVENT_LABELS)
        .json_data(event)
        // Plain strings, a bool and an integer: serialization cannot fail. If it ever could, the
        // page reads the labels with the message next time; nothing here ends the stream.
        .unwrap_or_else(|_| {
            axum::response::sse::Event::default()
                .event(EVENT_LABELS)
                .data("{}")
        })
}

/// The standing a stream carries at attach, whatever it is: a page reads
/// client-config only at sign-in, so a recovery published while it was away
/// would otherwise leave a stale banner up until the next change. An `ok`
/// standing changes nothing on a page whose banner is already down.
fn summaries_initial_event(
    report: crate::summarize::health::SummarizerHealthReport,
) -> crate::contract::LiveSummariesHealthEvent {
    crate::contract::LiveSummariesHealthEvent {
        overall: report.overall,
        headline: report.headline,
    }
}

/// Subscribe, then read the standing, then say it: a publish between the two
/// is queued in the receiver and drained here (it is no newer than the
/// standing just read), so the stream's first summaries frame is the current
/// standing and nothing older can follow it.
fn attach_summaries(
    app: &AppState,
) -> (
    broadcast::Receiver<crate::contract::LiveSummariesHealthEvent>,
    Option<crate::contract::LiveSummariesHealthEvent>,
) {
    let mut receiver = app.live.subscribe_summaries_health();
    let report = crate::diagnostics::summarizer_health(app);
    while receiver.try_recv().is_ok() {}
    // Whatever the standing is, the stream carries it: a page that saw
    // degraded from one server process and reconnects to a fresh healthy
    // one must still hear the recovery, or its banner stays stale.
    let initial = app
        .live
        .current_summaries_health()
        .unwrap_or_else(|| summaries_initial_event(report));
    (receiver, Some(initial))
}

/// What identifies a summaries-health standing for pushing: its overall word
/// and its headline with every number folded out, so a thread-naming count that
/// moves inside one standing is not a new event for every open page.
fn standing_key(event: &crate::contract::LiveSummariesHealthEvent) -> String {
    // Only the thread-naming headline carries volatile numbers (its counts);
    // folding digits anywhere else would merge standings that differ only by
    // a model whose name holds a digit.
    let raw = event.headline.as_deref().unwrap_or_default();
    let headline: String = if raw.starts_with("thread names delayed") {
        raw.chars()
            .map(|c| if c.is_ascii_digit() { '#' } else { c })
            .collect()
    } else {
        raw.to_owned()
    };
    format!("{}|{headline}", event.overall)
}

/// A live stream `summaries_health` event (`#2722`): no `id`, as a settings
/// event has none, so it never moves a subscriber's resume cursor.
fn summaries_health_event(
    event: &crate::contract::LiveSummariesHealthEvent,
) -> axum::response::sse::Event {
    axum::response::sse::Event::default()
        .event(EVENT_SUMMARIES_HEALTH)
        .json_data(event)
        .unwrap_or_else(|_| {
            axum::response::sse::Event::default()
                .event(EVENT_SUMMARIES_HEALTH)
                .data("{\"overall\":\"ok\"}")
        })
}

fn settings_event(
    changed: Vec<crate::client_settings::SyncedSetting>,
) -> axum::response::sse::Event {
    axum::response::sse::Event::default()
        .event(EVENT_SETTINGS)
        .json_data(crate::contract::ClientSettings { settings: changed })
        // Plain strings and one integer per entry: serialization cannot fail. If it
        // ever could, a page re-reads the document on its next focus or reconnect,
        // so a reset — which would end the message stream too — is far too much;
        // an empty change list is the honest nothing.
        .unwrap_or_else(|_| {
            axum::response::sse::Event::default()
                .event(EVENT_SETTINGS)
                .data("{\"settings\":[]}")
        })
}

fn lock<T>(cell: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    cell.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// How many pages one tick will walk forward before leaving the rest for the next tick.
///
/// The bound exists because "catch up completely, whatever that costs" is a request storm against
/// a rate limit this server does not handle: a channel that has been busy for an hour would be
/// fetched a hundred times in one tick. Four pages of `discord.default_fetch_limit` is 200
/// messages per channel per interval at the default, which is far more than a human channel
/// produces and still a fixed ceiling on the damage.
///
/// Being stopped by it loses NOTHING — the cursor only ever moves past what was actually published
/// — it just means the next tick continues. [`Tick::backlog`] says when that happened.
pub const MAX_PAGES_PER_TICK: usize = 4;

/// What one call to [`poll_once`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tick {
    /// How many messages were published to the hub.
    pub published: usize,
    /// Whether [`MAX_PAGES_PER_TICK`] is what stopped this tick rather than running out of
    /// messages.
    ///
    /// **Not a gap.** Everything unread is still after the cursor and is published by a later
    /// tick; this says the channel is arriving faster than one tick reads it, which is a latency
    /// fact worth a log line and not a loss.
    pub backlog: bool,
    /// Whether the provider left thread replies for the next tick ([`crate::chat::LiveRead`]).
    /// `#307 slack-reply-live`. Not a gap either: a later tick publishes them.
    pub replies_behind: bool,
    /// How many reaction updates were published: already-known messages whose reaction set
    /// moved. `#378 live-reactions`. Counted apart from `published`, which stays "new messages
    /// a page may relay": an update must never be relayed as news.
    pub changed: usize,
}

/// Class one producer's batch before anything in it reaches the hub funnel
/// (`#3470`), stamping the copies the hub will keep.
///
/// Only adapter ingest and the Slack tail did this, through
/// `ops::prepare_arrival`, so a trace-classed reply in the weekly thread
/// arrived through the poller with a transcript class and no system stamp,
/// and the funnel dropped it before the cache offer and both tails. A
/// shown subscriber never saw it live, and unhiding a week later depended
/// on some other read having filled the cache. The batch goes through the
/// same resolver a read uses, held roots and all, because a root and its
/// replies often arrive in one page and neither the cache nor the hub
/// holds the root yet; a message at a time couldn't join them without a
/// store. What the batch proves gets recorded, and an owner's reply in it
/// surfaces its thread at publish time.
///
/// The stamp is the hub's own, as `stamp_page_for_hub` has it: a message
/// keeps the transcript class it arrived with, so adding a store-known
/// class here doesn't change what the funnel drops, unless a system row
/// vetoes that class. A carried system stamp is scrubbed first, since
/// only this server decides system. A store that can't answer doesn't
/// lose the batch, though not for the reason this comment used to give:
/// the hub doesn't take a trace-classed reply at all, and a cache offer
/// beside the walk only sometimes saves a copy, since the `changed`
/// copies and the reaction refresh have no offer of their own and a later
/// page's error returns before the walk's offer runs. This answers
/// whether classing failed instead, and every publish of the batch
/// carries that bool to the funnel, which holds what it would drop.
/// Refusing to advance the cursor wouldn't have done it — Slack's thread
/// places and reaction sets already moved inside `fetch_live`, so the
/// replies wouldn't come back. Single arrivals still go through
/// `prepare_arrival` itself, which also prepares the spoken forms and the
/// colour a batch producer handles its own way.
pub(crate) async fn class_messages_for_hub(
    state: &AppState,
    channel: &ChannelId,
    messages: &mut [Message],
) -> bool {
    if messages.is_empty() {
        return false;
    }
    let mut arrived = Vec::with_capacity(messages.len());
    for message in messages.iter_mut() {
        arrived.push(message.thread.as_ref().map(|thread| thread.class.clone()));
        message.system = None;
        if let Some(thread) = &mut message.thread {
            thread.system = None;
        }
    }
    let classification = match crate::ops::classify_messages_with_held_roots(
        state,
        channel,
        messages,
        None,
        crate::ops::Writes::Store,
    )
    .await
    {
        Ok(classification) => classification,
        Err(error) => {
            tracing::warn!(%error, %channel, "a live batch could not be classed; the funnel holds what it would drop");
            return true;
        }
    };
    for (message, arrived) in messages.iter_mut().zip(arrived) {
        if classification.has_system_row_for(message) {
            continue;
        }
        if let (Some(class), Some(thread)) = (arrived, &mut message.thread) {
            thread.class = class;
        }
    }
    false
}

/// Colour the threads `messages` belong to, in the hub's store, and stamp the colours on.
/// `#427 server-thread-hues`.
///
/// The poller is one of the ways this server first learns of a thread, so the assignment is made
/// here, as a message arrives — the poller's own server act, like its message-cache fills — and
/// what is published then already carries the colour. Soft, like every other colouring: a hub
/// with no store attached, or a store that refuses, publishes the messages uncoloured, and the
/// stream's way out or the next write-scope read colours their threads then.
async fn colour_threads(hub: &LiveHub, channel: &ChannelId, messages: &mut [Message]) {
    let Some(store) = hub.store() else { return };
    let refs = crate::ops::hue_refs_of(&*messages, &[], None);
    if refs.is_empty() {
        return;
    }
    // The common tick colours nothing new, and it stays a read — as `ops::hues_for` keeps a
    // settled read one — rather than a write transaction per poll page to say "unchanged".
    if let Ok(held) = store.thread_hues(channel).await {
        let settled = refs.iter().all(|wanted| {
            held.iter().any(|row| {
                row.thread_id == wanted.thread_id
                    && (wanted.root_at_ms.is_none() || row.root_at_ms.is_some())
            })
        });
        if settled {
            let hues: std::collections::BTreeMap<String, u16> = held
                .into_iter()
                .map(|row| (row.thread_id, row.hue))
                .collect();
            crate::ops::stamp_hues(messages, &hues);
            return;
        }
    }
    match store.ensure_thread_hues(channel, &refs).await {
        Ok(rows) => {
            let hues: std::collections::BTreeMap<String, u16> = rows
                .into_iter()
                .map(|row| (row.thread_id, row.hue))
                .collect();
            crate::ops::stamp_hues(messages, &hues);
        }
        Err(crate::store::StoreError::Unavailable(_)) => {}
        Err(error) => {
            tracing::warn!(%error, "could not colour the threads a live read met");
        }
    }
}

/// Read one channel once, publishing whatever is newer than `cursor`.
///
/// **The first tick seeds and publishes nothing.** `cursor` starts as `None`, and on that tick
/// this function records the newest id it saw and returns 0. Without that, the first poll after a
/// restart would republish the whole recent window, and a page that attached a second later would
/// be shown existing history labelled as newly arrived — messages the reader had already read,
/// announced as though they had just been said, and relayed into a paid conversation as news.
///
/// **Every tick after that walks FORWARD from the cursor**, with Discord's `after`, and keeps
/// walking while pages come back full — up to [`MAX_PAGES_PER_TICK`]. Reading the most recent
/// `limit` messages instead would silently drop everything between the cursor and that window the
/// moment a channel produced more than `limit` in one interval: the cursor would jump to the
/// newest id and the messages in between would never be published, never be relayed, and never be
/// reported. `after` walks the OLDEST messages newer than the cursor, so the worst a burst can do
/// is take several ticks.
///
/// Messages whose id does not parse as a snowflake are skipped rather than guessed at: there is no
/// honest way to place them relative to the cursor, and publishing them on every tick would be a
/// permanent duplicate.
///
/// **Thread replies a provider reads apart are published as well.** `#307 slack-reply-live`. A
/// channel whose provider [`ChatClient::polls_thread_replies`] is seeded and stepped with
/// [`ChatClient::fetch_live`] instead, and the first page of each tick then also carries the thread
/// replies posted since the provider's previous read ([`crate::chat::LiveRead`]). They are
/// published in time order among that page's messages, through [`LiveHub::publish_reply`], and
/// they never move the cursor: a reply read a tick late may be older than a message already
/// published, and a cursor moved past a message that page did not hold would skip it. The provider
/// keeps its own place in each thread and reports each reply once; one that is also among the
/// page's messages (a reply sent to the channel too, say) is published once, as a message.
///
/// **What it reads is offered to the message cache** (`#208 persistent-cache`), under the poller's
/// own grant, when the hub has a cache attached: the seeding read as a recent window, which never
/// says where the channel starts however short it came back, read then through
/// [`ChatClient::fetch_recent_dated`] so that a copy the provider keeps is offered as of when it
/// was taken; and the walk as a listing of what lay
/// between the cursor and the newest message it saw, but only when the walk ran out of messages
/// rather than into [`MAX_PAGES_PER_TICK`]. See [`crate::cache::observe::forward`]. What it
/// publishes reaches the cache through the hub as well, as every published change does, as of when
/// the tick's read began rather than when it is published.
///
/// Through [`ChatClient::fetch_live`] (`#307 slack-reply-live`), the seed is the conversation's
/// own newest messages, offered as a recent window as well, though from no copy, so as of the
/// read's start; the walk's listing holds the conversation's own messages and nothing else; and
/// the thread replies read apart are offered as rows only, never as part of that listing nor as
/// a claim on their thread: the provider read each thread from where it last stood in it.
///
/// # Errors
///
/// [`ChatError`] from the fetch. **The cursor is not advanced past anything that was not
/// published**, so the next successful tick publishes everything that arrived in the meantime
/// rather than skipping it. It IS advanced past what this tick already published before the
/// failure, because republishing that would relay the same message into a paid conversation twice.
pub async fn poll_once(
    chat: &dyn ChatClient,
    hub: &LiveHub,
    channel: &ChannelId,
    limit: u16,
    cursor: &mut Option<u64>,
) -> Result<Tick, ChatError> {
    // A hub on its own can't class what it publishes: the store rows, the
    // copy's held roots and the owner's accounts all live on the app. The
    // running server therefore polls through [`poll_once_for_state`], and
    // this entry stays for a caller that has only a hub and a provider.
    poll_tick(None, chat, hub, channel, limit, cursor).await
}

/// [`poll_once`] as the running server runs it (`#3470`): every batch is
/// classed through `state` before it reaches the hub funnel, so a
/// trace-classed reply in a system thread isn't dropped ahead of the
/// cache, a weekly root is recorded in the tick that first meets it, and
/// an owner's reply surfaces its thread at publish time. See
/// `class_messages_for_hub`.
///
/// # Errors
///
/// As [`poll_once`].
pub async fn poll_once_for_state(
    state: &AppState,
    chat: &dyn ChatClient,
    channel: &ChannelId,
    limit: u16,
    cursor: &mut Option<u64>,
) -> Result<Tick, ChatError> {
    poll_tick(Some(state), chat, &state.live, channel, limit, cursor).await
}

async fn poll_tick(
    state: Option<&AppState>,
    chat: &dyn ChatClient,
    hub: &LiveHub,
    channel: &ChannelId,
    limit: u16,
    cursor: &mut Option<u64>,
) -> Result<Tick, ChatError> {
    let apart = chat.polls_thread_replies(channel);
    // Begun before the read, as every fill is: see `crate::cache::sink`. What the walk publishes
    // is offered to the cache as of then too: see `LiveHub::publish_read`.
    let fill = hub.message_cache().and_then(|sink| {
        sink.begin(
            &crate::cache::FillGrant::server(crate::cache::ServerFill::Poller),
            channel,
        )
    });
    let read_start = fill.as_ref().map(crate::cache::Fill::read_start);
    let Some(seen) = *cursor else {
        let mut messages = match fill {
            // `#307 slack-reply-live`: the provider's own seed, which also notes where each thread
            // stands. It reads the conversation's own newest messages, no reply among them, as a
            // recent read did before replies were read for it, and from no copy, so nothing dates
            // it but the read's start.
            Some(fill) if apart => {
                let messages = chat.fetch_live(channel, limit, None).await?.messages;
                fill.offer_recent_dated(&crate::chat::RecentRead {
                    messages: messages.clone(),
                    ..crate::chat::RecentRead::default()
                });
                messages
            }
            None if apart => chat.fetch_live(channel, limit, None).await?.messages,
            // Dated when the cache is offered it, as every recent read the cache is offered is:
            // a copy the provider keeps is offered as of when it was taken.
            Some(fill) => {
                let read = chat.fetch_recent_dated(channel, limit).await?;
                fill.offer_recent_dated(&read);
                read.messages
            }
            None => chat.fetch_recent(channel, limit).await?,
        };
        // `#427 server-thread-hues`. The seed deliberately colours NOTHING: it is existing
        // history, exactly what it must not present as newly arrived, and a browser may still
        // hold the colours those threads were drawn in before the server decided them — its
        // one seeding offer, made before its first read, has to be able to win for them. They
        // are coloured by that first write-scope read, or by the walk when they next arrive.
        // `#378 live-reactions`. The seed learns where reactions stand, so the first refresh
        // after it can tell a set that moved from one never seen.
        // `#3470`: it classes what it met, though. Colouring is a browser's
        // seeding offer to win, while a weekly root nobody records leaves
        // the replies behind it unknown to the funnel and to layout. A
        // failure here holds nothing, since the seed publishes nothing and
        // offered its read to the cache before it classed anything.
        if let Some(state) = state {
            class_messages_for_hub(state, channel, &mut messages).await;
        }
        for message in &messages {
            hub.note_reactions(channel, message);
        }
        let reread = if apart {
            reread_unheld_threads(chat, hub, channel, &messages).await
        } else {
            0
        };
        // Seed. `unwrap_or(0)` rather than leaving the cursor unset: an EMPTY channel is a
        // perfectly good starting point, and leaving it `None` would make the next tick seed
        // again and publish nothing for as long as the channel stayed quiet.
        let seed = messages
            .iter()
            .filter_map(|m| m.id.numeric())
            .max()
            .unwrap_or(0);
        *cursor = Some(seed);
        // `#452 slack-live-ingest`: what a provider's event stream pushes at or behind this is
        // history this read has just seen, and never news.
        hub.note_poller_cursor(channel, seed);
        // `#708 vt-live-push`: threads asked to be read again are replies still to come.
        return Ok(Tick {
            replies_behind: reread > 0,
            ..Tick::default()
        });
    };

    let page_size = usize::from(limit.max(1));
    let mut published = 0;
    let mut updated = 0_usize;
    let mut at = seen;
    let mut backlog = false;
    let mut replies_behind = false;
    // Every message the walk's pages returned, for the cache, and whether the walk ran out of
    // messages: a page shorter than asked for, rather than the page bound or a page it could not
    // move past.
    let mut walked: Vec<Message> = Vec::new();
    // The thread replies the provider read apart, for the cache too: rows only.
    let mut walked_replies: Vec<Message> = Vec::new();
    // `#378 live-reactions`. What the provider says changed, and what this tick published new,
    // so a changed copy of a message already published here is never announced twice.
    // Each with whether its own page could be classed: pages of one tick
    // can stand either side of the store coming back.
    let mut reported_changed: Vec<(Message, bool)> = Vec::new();
    let mut published_ids: BTreeSet<MessageId> = BTreeSet::new();
    let mut ran_out = false;
    for page in 0..MAX_PAGES_PER_TICK {
        let after = MessageId(at.to_string());
        let read = if apart && page == 0 {
            chat.fetch_live(channel, limit, Some(&after)).await
        } else {
            chat.fetch_page(channel, limit, None, Some(&after))
                .await
                .map(|messages| LiveRead {
                    messages,
                    ..LiveRead::default()
                })
        };
        let LiveRead {
            mut messages,
            replies,
            replies_behind: behind,
            changed,
        } = match read {
            Ok(read) => read,
            Err(error) => {
                // Whatever went out in an earlier page of this tick really went out. Rewinding to
                // where the tick started would republish it, and the page cannot tell a
                // republished message from a new one once it has scrolled away.
                *cursor = Some(at);
                hub.note_poller_cursor(channel, at);
                // `#378 live-reactions`. So did the reaction changes an earlier page reported:
                // the provider already advanced its own memory past them, so leaving them
                // unpublished here would lose them until the set moved again.
                for (message, unclassed) in reported_changed.drain(..) {
                    if !published_ids.contains(&message.id) {
                        hub.publish_update_read(channel, message, read_start.clone(), unclassed);
                    }
                }
                return Err(error);
            }
        };
        replies_behind |= behind;
        sort_oldest_first(&mut messages);
        let mut replies = replies;
        // `#3470`: one batch for the page, its replies and the changes it
        // reported, classed before any of them is published. Apart, a
        // trace-classed reply whose root stands in this same page would
        // meet the funnel with no stamp whenever the store or the cache
        // couldn't join them first.
        let unclassed = if let Some(state) = state {
            let message_count = messages.len();
            let reply_count = replies.len();
            let mut batch = std::mem::take(&mut messages);
            batch.append(&mut replies);
            batch.extend(changed);
            let unclassed = class_messages_for_hub(state, channel, &mut batch).await;
            let mut rest = batch.split_off(message_count);
            messages = batch;
            let changed = rest.split_off(reply_count);
            replies = rest;
            reported_changed.extend(changed.into_iter().map(|message| (message, unclassed)));
            unclassed
        } else {
            reported_changed.extend(changed.into_iter().map(|message| (message, false)));
            false
        };
        // `#427 server-thread-hues`: colour their threads before anything is published, so what
        // goes out already carries its colour and the hub's tail keeps it.
        colour_threads(hub, channel, &mut messages).await;
        colour_threads(hub, channel, &mut replies).await;
        let full = messages.len() >= page_size;
        let before = at;
        if fill.is_some() {
            walked.extend(messages.iter().cloned());
            walked_replies.extend(replies.iter().cloned());
        }
        // Each arrival with its id, and whether it is a reply read apart.
        let mut arrivals: Vec<(u64, Message, bool)> = Vec::new();
        for message in messages {
            let Some(id) = message.id.numeric() else {
                continue;
            };
            if id <= at {
                continue;
            }
            at = id;
            arrivals.push((id, message, false));
        }
        for reply in replies {
            let Some(id) = reply.id.numeric() else {
                continue;
            };
            if arrivals.iter().any(|(held, _, _)| *held == id) {
                continue;
            }
            arrivals.push((id, reply, true));
        }
        arrivals.sort_by_key(|(id, _, _)| *id);
        for (_, message, reply) in arrivals {
            // `#708 vt-live-push`: a reply the cache held, back because its thread was read again
            // from its root after a seed, is not news; the cache is offered it with the walk.
            if reply && hub.take_reread_held(channel, &message.id) {
                continue;
            }
            let id = message.id.clone();
            let outcome = if reply {
                hub.publish_reply_read(channel, message, read_start.clone(), unclassed)
            } else {
                hub.publish_read(channel, message, read_start.clone(), unclassed)
            };
            // A held create hasn't been published here, so a changed copy
            // of it in this same tick still has something to say: it queues
            // behind the create and the drain sends them in that order.
            if outcome != Published::Held {
                published_ids.insert(id);
            }
            // `#452 slack-live-ingest`. A message the provider's event stream already pushed is
            // not news a second time; a copy of it that says more went out as an update. A held
            // message counts as neither, which is true at the moment the tick says so.
            match outcome {
                Published::New => published += 1,
                Published::Updated => updated += 1,
                Published::Known | Published::History | Published::Held => {}
            }
        }
        // `at == before` means the page held nothing this cursor can move past — an empty answer,
        // or one made entirely of ids that do not parse. Walking again would fetch the same page
        // forever.
        if !full || at == before {
            ran_out = !full;
            break;
        }
        if page + 1 == MAX_PAGES_PER_TICK {
            backlog = true;
        }
    }
    *cursor = Some(at);
    hub.note_poller_cursor(channel, at);
    if let Some(fill) = fill {
        let after_ms = MessageId(seen.to_string()).created_at_ms();
        fill.offer_forward(
            &walked,
            &walked_replies,
            after_ms.unwrap_or(i64::MAX),
            ran_out && after_ms.is_some(),
        );
    }
    // `#378 live-reactions`. Reaction changes to messages at or behind the cursor, which the
    // forward walk by construction never republishes. A provider whose live read already holds
    // its newest page reports them ([`LiveRead::changed`]); any other provider is diffed here
    // against the hub's memory over one bounded re-read of its newest messages — and only while
    // somebody is watching the channel, since an unwatched channel's next ordinary read brings
    // the same sets. A refresh that fails loses nothing and fails nothing: the cursor already
    // stands where the walk put it, and the next tick diffs again.
    let mut changed = updated;
    // A provider's own report is trusted outright: it diffed against ITS memory, which may hold
    // messages (a full newest page, pre-seed thread replies) the hub's smaller window never
    // learned. Gating it on the hub's memory would drop exactly those updates, permanently:
    // the provider already stands past them.
    for (message, unclassed) in reported_changed {
        if published_ids.contains(&message.id) {
            continue;
        }
        // Counted only where it went out: a held update hasn't yet, and a
        // transcript the funnel dropped was never a change a reader saw.
        if hub.publish_update_read(channel, message, read_start.clone(), unclassed)
            == Published::New
        {
            changed += 1;
        }
    }
    if !apart && hub.is_watched(channel) {
        match chat
            .fetch_recent(channel, limit.max(REACTION_REFRESH_MESSAGES))
            .await
        {
            Ok(recent) => {
                // Whether THIS read reports reactions at all: the gate under which an absent
                // field may read as "the last one was removed" (`LiveHub::reactions_changed`).
                let reports = recent.iter().any(|message| message.reactions.is_some());
                let mut refreshed = Vec::new();
                for mut message in recent {
                    if published_ids.contains(&message.id) {
                        continue;
                    }
                    // Only what the cursor already stood past when this tick began: anything
                    // newer is news the walk (or the next tick) publishes as a create.
                    if message.id.numeric().is_none_or(|id| id > seen) {
                        hub.note_reactions(channel, &message);
                        continue;
                    }
                    if hub.reactions_changed(channel, &mut message, reports) {
                        refreshed.push(message);
                    }
                }
                // `#3470`: a reaction refresh is a producer like any other,
                // so a trace-classed system reply whose set moved keeps its
                // update instead of vanishing at the funnel.
                let unclassed = match state {
                    Some(state) => class_messages_for_hub(state, channel, &mut refreshed).await,
                    None => false,
                };
                for message in refreshed {
                    // Dated now, not at the tick's start: this copy was read after the
                    // whole walk, and an older stamp would lose the cache's dating race
                    // to a read that began while the tick ran and still holds the old set.
                    // `reactions_changed` has already updated the hub's memory above, so
                    // nothing would re-diff a set the funnel dropped here.
                    if hub.publish_update_read(channel, message, None, unclassed) == Published::New
                    {
                        changed += 1;
                    }
                }
            }
            Err(error) => {
                tracing::debug!(
                    channel = %channel,
                    %error,
                    "the reaction refresh is left for the next tick"
                );
            }
        }
    }
    Ok(Tick {
        published,
        backlog,
        replies_behind,
        changed,
    })
}

/// Ask the provider to read, on the poller's next tick, the replies of every thread rooted in
/// `seed` whose root counts more replies than the message cache holds. `#708 vt-live-push`.
///
/// A seed takes each thread as read to where its root stands. Replies posted before it that no
/// read brought (the server was restarting, or the provider refused every read meanwhile) were
/// then never read by the poller at all: a reply posted after the seed reached the page while the
/// ones before it stayed missing, until something else happened to read the thread. Each read
/// asked for here costs one call on a later tick, and only for a thread the cache is short of.
async fn reread_unheld_threads(
    chat: &dyn ChatClient,
    hub: &LiveHub,
    channel: &ChannelId,
    seed: &[Message],
) -> usize {
    let Some(sink) = hub.message_cache() else {
        return 0;
    };
    let mut asked = 0_usize;
    for message in seed {
        let Some(thread) = message.thread.as_ref().filter(|thread| thread.is_root) else {
            continue;
        };
        let Some(count) = thread.reply_count.filter(|count| *count > 0) else {
            continue;
        };
        let Some(held) = sink.held_replies(channel, &thread.id, count).await else {
            continue;
        };
        if u64::try_from(held.replies.len()).unwrap_or(u64::MAX) >= count {
            continue;
        }
        // From the root: the replies missing may lie between ones the cache holds. Those it
        // holds come back as known, never as news a second time.
        if chat.reread_thread(channel, &thread.id, None) {
            hub.note_reread_held(channel, held.replies.into_iter().map(|reply| reply.id));
            asked += 1;
        }
    }
    if asked > 0 {
        tracing::info!(
            channel = %channel,
            threads = asked,
            "the live poller's seed found threads whose roots count more replies than the cache \
             holds; their replies are read on the next ticks"
        );
    }
    asked
}

/// How long to wait after `failures` consecutive failures on a channel.
///
/// Doubling, capped. The cap matters more than the growth: an unbounded backoff means a channel
/// that failed once at three in the morning is still not being read at nine, which reads on screen
/// as a dead bridge rather than as a recovered one.
#[must_use]
pub fn backoff(interval: Duration, failures: u32, max: Duration) -> Duration {
    if failures == 0 {
        return interval;
    }
    let shift = failures.min(6);
    interval
        .saturating_mul(1_u32 << shift)
        .min(max)
        .max(interval)
}

/// The ceiling [`backoff`] doubles up to, as a multiple of the configured interval.
///
/// Sixteen intervals: long enough that a channel that has been unreachable all night is not being
/// hammered, short enough that a five-minute outage costs at most a couple of extra minutes of
/// staleness once it clears.
pub const MAX_BACKOFF_INTERVALS: u32 = 16;

/// Poll every currently allowed channel of one provider forever, publishing into `state.live`.
///
/// Never returns and never gives up. A channel that fails backs off and is tried again; it does
/// not take the loop down with it, and it does not advance its own cursor, so nothing is skipped
/// once it recovers. The allowlist is read from [`AppState::all_channels`] on every tick so a
/// channel added in the app starts being polled without restarting the server. Cursor and backoff
/// state for a removed channel is discarded before the next fetch. Spawned by `main`, once per
/// polled provider, and cancelled only by the process exiting.
///
/// `provider_key` limits the loop to that provider's channels and `chat` is that provider's own
/// client; `None` polls every channel, which is what a single-provider deployment does.
pub async fn poll_forever(
    state: AppState,
    provider_key: Option<String>,
    chat: std::sync::Arc<dyn ChatClient>,
    limit: u16,
    interval: Duration,
) {
    let mut cursors = BTreeMap::new();
    poll_state_loop(
        &state,
        provider_key.as_deref(),
        chat.as_ref(),
        limit,
        interval,
        &mut cursors,
        None,
    )
    .await;
}

async fn poll_state_loop(
    state: &AppState,
    provider_key: Option<&str>,
    chat: &dyn ChatClient,
    limit: u16,
    interval: Duration,
    cursors: &mut BTreeMap<ChannelId, Option<u64>>,
    ticks: Option<u32>,
) {
    // `#614 timeline-read-failures`: its reads say what they are for, so the minute's Slack call
    // line and the upstream profile can tell them apart, and Slack's shared budget gives them
    // live work's place.
    let polling = poll_loop_with_channels(
        chat,
        state.live.as_ref(),
        || {
            state
                .all_channels()
                .into_iter()
                .filter(|channel| {
                    provider_key.is_none_or(|key| channel.provider.as_deref() == Some(key))
                })
                .map(|channel| channel.id)
                .collect()
        },
        cursors,
        LoopConfig {
            limit,
            interval,
            ticks,
            hints: Some((state.live.as_ref(), provider_key)),
            app: Some(state),
        },
    );
    crate::read_reason::ReadReason::LivePoll
        .scope(polling)
        .await;
}

/// The body of the static-channel polling tests, with the cursors handed in and a tick budget.
///
/// `ticks: None` is the production case and never returns. The cursors are the caller's so that a
/// test can stop the loop, change the channel underneath it, and start it again WHERE IT LEFT OFF
/// — which is the only way to state "an error did not lose the cursor" as an assertion rather than
/// as a comment.
#[cfg(test)]
async fn poll_loop(
    chat: &dyn ChatClient,
    hub: &LiveHub,
    channels: &[ChannelId],
    limit: u16,
    interval: Duration,
    cursors: &mut BTreeMap<ChannelId, Option<u64>>,
    ticks: Option<u32>,
) {
    let channels = channels.to_vec();
    poll_loop_with_channels(
        chat,
        hub,
        || channels.clone(),
        cursors,
        LoopConfig {
            limit,
            interval,
            ticks,
            hints: None,
            app: None,
        },
    )
    .await;
}

/// One pass of the poll loop (`#3215 delivery-latency`): the periodic read of every channel not
/// in backoff, a hinted read of healthy channels, or the retries whose per-channel due instants
/// arrived before the next periodic pass. A retry or hint moves neither the periodic deadline
/// nor another channel's due instant.
enum PollPass {
    Full,
    Hinted,
    Retry,
}

struct LoopConfig<'a> {
    limit: u16,
    interval: Duration,
    ticks: Option<u32>,
    hints: Option<(&'a LiveHub, Option<&'a str>)>,
    /// The running server, when there is one: what each tick classes its
    /// batches through (`#3470`). A hub-only loop has none.
    app: Option<&'a AppState>,
}

async fn poll_loop_with_channels(
    chat: &dyn ChatClient,
    hub: &LiveHub,
    mut channels: impl FnMut() -> Vec<ChannelId>,
    cursors: &mut BTreeMap<ChannelId, Option<u64>>,
    config: LoopConfig<'_>,
) {
    let LoopConfig {
        limit,
        interval,
        ticks,
        hints,
        app,
    } = config;
    let (hint_hub, hint_provider_key) =
        hints.map_or((None, None), |(hub, provider)| (Some(hub), provider));
    let max_backoff = interval.saturating_mul(MAX_BACKOFF_INTERVALS);
    let mut failures: BTreeMap<ChannelId, u32> = BTreeMap::new();
    // `#3215 delivery-latency`: the instant each failing channel may be read again. Only that
    // channel waits for it; the loop wakes for the earliest of these, the periodic pass and any
    // hint a healthy channel is owed.
    let mut dues: BTreeMap<ChannelId, tokio::time::Instant> = BTreeMap::new();
    let mut behind: BTreeMap<ChannelId, bool> = BTreeMap::new();
    let mut replies_behind: BTreeMap<ChannelId, bool> = BTreeMap::new();
    let mut heads_failing = false;
    let mut remaining = ticks;
    let mut pending_hints: BTreeSet<ChannelId> = BTreeSet::new();
    let mut hint_generation = hint_hub.map(LiveHub::subscribe_hints);
    // Hinted and retry reads must not move this deadline. Otherwise a busy or failing channel
    // can keep resetting an interval-shaped sleep and starve reconciliation for every quieter
    // channel on its provider.
    let mut next_reconciliation = tokio::time::Instant::now();
    // The first hint is latency-sensitive and may run immediately. Once it does, subsequent
    // hint-driven reads respect the same five-second floor as configured polling.
    let mut next_hint_read = tokio::time::Instant::now();
    let mut full_passes: u64 = 0;
    loop {
        // Choose the next pass, waiting until one is due. The allowlist is re-read at every
        // wake, so removal discards a channel's state before any pass could read it again.
        let (pass, channels) = loop {
            let all_channels = channels();
            let current: BTreeSet<_> = all_channels.iter().cloned().collect();
            // Removal is durable state, not a pause. If the same channel is added later it must
            // seed from Discord again instead of resuming an old cursor and publishing the
            // intervening history as if it had just arrived.
            cursors.retain(|channel, _| {
                let kept = current.contains(channel);
                if !kept {
                    hub.forget_seeded(channel);
                }
                kept
            });
            failures.retain(|channel, _| current.contains(channel));
            dues.retain(|channel, _| current.contains(channel));
            behind.retain(|channel, _| current.contains(channel));
            replies_behind.retain(|channel, _| current.contains(channel));
            pending_hints.retain(|channel| current.contains(channel));
            let now = tokio::time::Instant::now();
            let eligible: Vec<_> = all_channels
                .iter()
                .filter(|channel| dues.get(*channel).is_none_or(|due| *due <= now))
                .cloned()
                .collect();
            if now >= next_reconciliation && (!eligible.is_empty() || all_channels.is_empty()) {
                // A full reconciliation already reads every channel not in backoff, and a
                // backed-off channel is read at its own due instant. Discard hints queued
                // before it began; anything queued after this take remains pending and wakes
                // the next read, closing the fetch race without paying for every replayed
                // event individually.
                pending_hints.clear();
                if let Some(hint_hub) = hint_hub {
                    hint_hub.take_hints(hint_provider_key);
                }
                break (PollPass::Full, eligible);
            }
            if now >= next_reconciliation {
                // Every channel is in backoff: no pass to run, but look at the allowlist again
                // an interval on, so a channel added meanwhile is not held for a whole backoff.
                next_reconciliation = now + interval;
            }
            let due_now: BTreeSet<_> = dues
                .iter()
                .filter(|(_, due)| **due <= now)
                .map(|(channel, _)| channel.clone())
                .collect();
            if !due_now.is_empty() {
                let retry = all_channels
                    .into_iter()
                    .filter(|channel| due_now.contains(channel))
                    .collect();
                break (PollPass::Retry, retry);
            }
            // A hint never shortens a channel's backoff, and needs no keeping: that channel is
            // read at its due instant anyway.
            pending_hints.retain(|channel| eligible.contains(channel));
            if !pending_hints.is_empty() && now >= next_hint_read {
                let hinted = std::mem::take(&mut pending_hints);
                let read = all_channels
                    .into_iter()
                    .filter(|channel| hinted.contains(channel))
                    .collect();
                break (PollPass::Hinted, read);
            }
            let mut wake = next_reconciliation;
            if let Some(due) = dues.values().min() {
                wake = wake.min(*due);
            }
            if !pending_hints.is_empty() {
                wake = wake.min(next_hint_read);
            }
            match (hint_hub, hint_generation.as_mut()) {
                (Some(hint_hub), Some(hint_generation)) => {
                    if let Some(hinted) =
                        wait_for_hints(hint_hub, hint_provider_key, hint_generation, wake).await
                    {
                        tokio::time::sleep(Duration::from_millis(HINT_COALESCE_MILLIS)).await;
                        pending_hints.extend(hinted);
                        pending_hints.extend(hint_hub.take_hints(hint_provider_key));
                    }
                }
                _ => tokio::time::sleep_until(wake).await,
            }
        };
        let full_reconciliation = matches!(pass, PollPass::Full);
        // `#3226 vibe-talk-push-delivery-banner`: degraded polling targets what
        // the reader is looking at. While push isn't whole, a full pass reads
        // the watched channels every time and the rest every fourth pass, so
        // eight channels don't spend the whole history allowance evenly and
        // back off together — measured 2026-12-16, that left a reply 56s late
        // and others at 186s and 210s. Watched channels also go first, since a
        // pass that runs out of budget should run out on a channel nobody has
        // open. With push live the poller is only reconciliation, and every
        // channel keeps its interval.
        let channels = if full_reconciliation {
            full_passes += 1;
            if hub.push_live() {
                channels
            } else {
                let watched = hub.watched_channels();
                let mut first: Vec<_> = channels
                    .iter()
                    .filter(|channel| watched.contains(*channel))
                    .cloned()
                    .collect();
                if watched.is_empty() || full_passes % 4 == 0 {
                    first.extend(
                        channels
                            .into_iter()
                            .filter(|channel| !watched.contains(channel)),
                    );
                }
                first
            }
        } else {
            channels
        };
        // remote-ops-audit W12 `#287 bulk-reads`. Only on a full pass: a hinted read was asked for
        // because something changed, so it reads.
        let quiet = if full_reconciliation {
            quiet_channels(
                chat,
                hub,
                &channels,
                cursors,
                &failures,
                &behind,
                &mut heads_failing,
            )
            .await
        } else {
            BTreeSet::new()
        };
        for channel in &channels {
            if quiet.contains(channel) {
                continue;
            }
            let cursor = cursors.entry(channel.clone()).or_default();
            let failed = failures.entry(channel.clone()).or_insert(0);
            let began_ms = hub.now_ms();
            let polled = poll_tick(app, chat, hub, channel, limit, cursor).await;
            // `#708 vt-live-push`. What the channel is complete as of, for every answer from this
            // server's copy: a read that ended well, every thread read, reconciles it; one that
            // failed, or left replies unread, leaves it complete only as of the last that did.
            match &polled {
                Ok(tick) if !tick.replies_behind => hub.note_reconciled(channel, began_ms),
                Ok(_) => hub.note_unreconciled(
                    channel,
                    hub.reconciled_ms(channel),
                    "Some thread replies have not been read from the chat service yet.",
                ),
                Err(_) => hub.note_unreconciled(
                    channel,
                    hub.reconciled_ms(channel),
                    "The chat service refused or failed the latest read of this channel.",
                ),
            }
            match polled {
                Ok(tick) => {
                    dues.remove(channel);
                    if *failed > 0 {
                        tracing::info!(
                            channel = %channel,
                            after_failures = *failed,
                            "live ingestion recovered for this channel"
                        );
                        *failed = 0;
                    }
                    if tick.published > 0 {
                        tracing::debug!(
                            channel = %channel,
                            published = tick.published,
                            "published live messages"
                        );
                    }
                    // Said out loud, and said once — on the transition, exactly as a failure is.
                    // A channel arriving faster than one tick reads it is not losing anything, but
                    // it IS delivering late, and a reader who cannot see that will read the delay
                    // as the bridge being broken.
                    let was_behind = behind.entry(channel.clone()).or_insert(false);
                    if tick.backlog && !*was_behind {
                        tracing::warn!(
                            channel = %channel,
                            pages = MAX_PAGES_PER_TICK,
                            limit,
                            "live ingestion is BEHIND this channel: one tick read its {} page \
                             ceiling and more was still waiting. Nothing is skipped — the cursor \
                             only moved past what was published — but delivery is running late \
                             until it catches up.",
                            MAX_PAGES_PER_TICK
                        );
                    } else if !tick.backlog && *was_behind {
                        tracing::info!(
                            channel = %channel,
                            "live ingestion caught up with this channel"
                        );
                    }
                    *was_behind = tick.backlog;
                    // `#307 slack-reply-live`. Thread replies left for the next tick, said once on
                    // the way in and once on the way out, as the page ceiling is.
                    let replies_were_behind =
                        replies_behind.entry(channel.clone()).or_insert(false);
                    if tick.replies_behind && !*replies_were_behind {
                        tracing::info!(
                            channel = %channel,
                            "live ingestion left thread replies in this channel for the next tick: \
                             more threads moved than one tick reads, or a read of one failed. They \
                             are published by a later tick; a thread whose reads keep failing is \
                             given up with a warning of its own."
                        );
                    } else if !tick.replies_behind && *replies_were_behind {
                        tracing::info!(
                            channel = %channel,
                            "live ingestion caught up with the thread replies in this channel"
                        );
                    }
                    *replies_were_behind = tick.replies_behind;
                }
                Err(error) => {
                    // ONCE at WARN, on the transition into failure. A channel that has been
                    // failing for an hour would otherwise write a line every interval, and a log
                    // that repeats itself is a log nobody reads the rest of.
                    if *failed == 0 {
                        tracing::warn!(
                            channel = %channel,
                            %error,
                            "live ingestion failed for this channel; backing off and retrying. \
                             The cursor is NOT advanced, so nothing is skipped once it recovers."
                        );
                    } else {
                        tracing::debug!(
                            channel = %channel,
                            %error,
                            failures = *failed,
                            "live ingestion still failing"
                        );
                    }
                    *failed = failed.saturating_add(1);
                    // `#3215 delivery-latency`: only this channel waits, until its own due
                    // instant. A rate limit already names that instant -- the client waited
                    // out what it could afford, and what reaches here is the provider's
                    // outstanding `Retry-After` -- so the channel is due one second after it,
                    // never the interval doubled per failure: a twelve-second limit at a
                    // two-minute interval used to silence every channel for eight minutes.
                    // Any other failure keeps the capped doubling, for this channel alone.
                    let wait = match error.retry_after() {
                        Some(asked_for) => asked_for + Duration::from_secs(1),
                        None => backoff(interval, *failed, max_backoff),
                    };
                    dues.insert(channel.clone(), tokio::time::Instant::now() + wait);
                }
            }
        }
        if let Some(left) = remaining.as_mut() {
            *left = left.saturating_sub(1);
            if *left == 0 {
                return;
            }
        }
        match pass {
            PollPass::Full => next_reconciliation = tokio::time::Instant::now() + interval,
            PollPass::Hinted => {
                next_hint_read =
                    tokio::time::Instant::now() + Duration::from_secs(MIN_POLL_SECONDS);
            }
            PollPass::Retry => {}
        }
    }
}

/// The channels of this pass whose page can be skipped, because their provider read their heads
/// natively and the newest message of each is not newer than its cursor. remote-ops-audit W12
/// `#287 bulk-reads`.
///
/// **Asked only of a provider that reads heads natively** ([`crate::chat::ReadCaps::heads`]): an
/// emulated head is a read of the channel, no cheaper than the page it would replace, so such a
/// provider is never asked and its channels are polled exactly as before. Of those channels, only
/// ones with a cursor (seeded), not failing (a failing channel keeps being read, so its recovery
/// and its backoff stay what they were), not behind its page ceiling and not one whose thread
/// replies its provider reads apart ([`ChatClient::polls_thread_replies`]) are asked about, all in
/// one call.
///
/// **What a skip can hide: nothing this loop would have seen.** A tick reads only what is NEWER
/// than the cursor, never an edit or a delete, and a head whose newest message is not newer than
/// the cursor proves nothing newer was added: a message created after it would have taken its
/// place. A head that cannot prove that is read as before: one that failed, one from a copy older
/// than now (`as_of`), and one whose id this loop cannot compare (not a snowflake). A head that
/// does not say the channel's newest message at all never gets here: the provider refuses that
/// channel's head instead (fix round 3 of remote-ops-audit W12 `#287 bulk-reads`), so `None` is
/// only ever the provider's word that the channel has no messages.
async fn quiet_channels(
    chat: &dyn ChatClient,
    hub: &LiveHub,
    channels: &[ChannelId],
    cursors: &BTreeMap<ChannelId, Option<u64>>,
    failures: &BTreeMap<ChannelId, u32>,
    behind: &BTreeMap<ChannelId, bool>,
    heads_failing: &mut bool,
) -> BTreeSet<ChannelId> {
    let candidates: Vec<ChannelId> = channels
        .iter()
        .filter(|channel| {
            chat.read_caps(channel).heads == crate::chat::Support::Native
                // `#307 slack-reply-live`: a head names the newest of the channel's own messages,
                // and says nothing of a reply this channel's provider reads apart.
                && !chat.polls_thread_replies(channel)
                // `#378 live-reactions`: a head says nothing of a reaction either, and a watched
                // channel is exactly where one must appear within seconds, so it is read.
                && !hub.is_watched(channel)
                && cursors.get(*channel).copied().flatten().is_some()
                && failures.get(*channel).copied().unwrap_or(0) == 0
                && !behind.get(*channel).copied().unwrap_or(false)
        })
        .cloned()
        .collect();
    if candidates.is_empty() {
        return BTreeSet::new();
    }
    let heads = chat.channel_heads(&candidates).await;
    let answered = heads.iter().filter(|(_, head)| head.is_ok()).count();
    if answered == 0 && !*heads_failing {
        if let Some((_, Err(error))) = heads.first() {
            tracing::warn!(
                %error,
                "channel heads failed for this provider; every channel is read as it was before \
                 heads until they answer again"
            );
        }
        *heads_failing = true;
    } else if answered > 0 && *heads_failing {
        tracing::info!("channel heads answer again for this provider");
        *heads_failing = false;
    }
    heads
        .into_iter()
        .filter_map(|(channel, head)| {
            let head = head.ok()?;
            let cursor = cursors.get(&channel).copied().flatten()?;
            let nothing_newer = match &head.newest_id {
                None => true,
                Some(id) => id.numeric().is_some_and(|newest| newest <= cursor),
            };
            (head.is_current() && nothing_newer).then_some(channel)
        })
        .collect()
}

/// Wait for either the ordinary reconciliation tick or at least one queued change hint.
///
/// The synchronous `take_hints` before `changed` closes both startup races: a hint queued before
/// this receiver existed is still found, and one queued between the take and the await changes
/// the generation and wakes it immediately. A stale generation with an already-drained set is a
/// harmless loop, not an extra provider read.
async fn wait_for_hints(
    hub: &LiveHub,
    provider_key: Option<&str>,
    generation: &mut watch::Receiver<u64>,
    reconciliation_deadline: tokio::time::Instant,
) -> Option<BTreeSet<ChannelId>> {
    let hinted = async {
        loop {
            let pending = hub.take_hints(provider_key);
            if !pending.is_empty() {
                return pending;
            }
            if generation.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    };
    tokio::select! {
        // When both become ready together, reconciliation wins. Random branch choice here would
        // put the non-starvation guarantee at the mercy of a hot hint stream.
        biased;
        () = tokio::time::sleep_until(reconciliation_deadline) => None,
        pending = hinted => Some(pending),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discord::fake::FakeDiscord;
    use crate::ops::Writes;
    use std::sync::Arc;

    fn hub_for(_channel: &ChannelId) -> LiveHub {
        LiveHub::new()
    }

    /// `#934 voice-page-reply-parent-arrow`. Every event a reader is sent says what a reply this
    /// server posted answers, whichever way it arrived, as a read does.
    #[test]
    fn a_live_event_carries_the_reply_pointer_this_server_kept() {
        let (state, _fake) = crate::testing::state();
        let channel = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
        let parent = crate::model::MessageId("100".to_owned());
        let mut message = crate::cache::fixtures::message("101", "vibe-talk", "the answer", 1);
        state.reply_pointers.note(&message.id, &parent);
        message.reply_to = None;
        let mut live = LiveMessage {
            event_id: "e1".to_owned(),
            kind: LiveKind::Create,
            historical: false,
            message,
            self_posted: true,
            client_key: None,
        };
        let noise = crate::noise::NoiseFilter::nothing();
        judge(
            &noise,
            &state,
            &channel,
            crate::render::Markup::default(),
            None,
            &mut live,
        );
        assert_eq!(
            live.message.reply_to,
            Some(parent),
            "a live event of the reply lost what it answers"
        );
    }

    #[test]
    fn a_summaries_health_change_is_pushed_once_when_it_appears_and_once_when_it_clears() {
        // `#2722 vibe-talk-summaries-health-live-push`.
        let hub = LiveHub::new();
        let mut heard = hub.subscribe_summaries_health();
        let degraded = crate::contract::LiveSummariesHealthEvent {
            overall: "degraded".to_owned(),
            headline: Some("summaries degraded for message: primary failed: boom".to_owned()),
        };
        let ok = crate::contract::LiveSummariesHealthEvent {
            overall: "ok".to_owned(),
            headline: None,
        };
        assert!(hub.publish_summaries_health(degraded.clone(), 1));
        assert!(
            !hub.publish_summaries_health(degraded.clone(), 1),
            "the same standing again is not a change to push"
        );
        assert_eq!(heard.try_recv(), Ok(degraded));
        assert!(heard.try_recv().is_err(), "no second event for one change");
        // A count moving inside one standing is not a new push (review MUST 4).
        let counted = |n: u64| crate::contract::LiveSummariesHealthEvent {
            overall: "degraded".to_owned(),
            headline: Some(format!(
                "thread names delayed: {n} threads unnamed, naming paused on 3 channels"
            )),
        };
        assert!(hub.publish_summaries_health(counted(4), 3));
        assert!(
            !hub.publish_summaries_health(counted(9), 4),
            "a changed count inside one class pushed again"
        );
        assert_eq!(heard.try_recv(), Ok(counted(4)));
        assert!(hub.publish_summaries_health(ok.clone(), 5));
        assert_eq!(heard.try_recv(), Ok(ok));
        // A slower computation's older generation never republishes (liaison
        // 1756): the recovery at generation 5 stands over this stale degraded.
        let stale = crate::contract::LiveSummariesHealthEvent {
            overall: "degraded".to_owned(),
            headline: Some("summaries degraded for message: primary failed: boom".to_owned()),
        };
        assert!(
            !hub.publish_summaries_health(stale, 2),
            "a stale generation published"
        );
        // Reversed order (delta review): the recovery's publish is deduped
        // against the standing already published, and the slower block
        // computation behind it must still be dropped by its generation.
        let hub2 = LiveHub::new();
        let mut heard2 = hub2.subscribe_summaries_health();
        let ok2 = crate::contract::LiveSummariesHealthEvent {
            overall: "ok".to_owned(),
            headline: None,
        };
        let degraded2 = crate::contract::LiveSummariesHealthEvent {
            overall: "degraded".to_owned(),
            headline: Some(
                "summaries blocked: the AI gateway requires an agent identity for this request"
                    .to_owned(),
            ),
        };
        assert!(hub2.publish_summaries_health(ok2.clone(), 1));
        assert_eq!(heard2.try_recv(), Ok(ok2.clone()));
        // The recovery computation (gen 3) finds the same standing: deduped,
        // but its generation is recorded.
        assert!(!hub2.publish_summaries_health(ok2.clone(), 3));
        // The slower block computation (gen 2) now arrives: stale, dropped.
        assert!(
            !hub2.publish_summaries_health(degraded2, 2),
            "a stale blocked standing republished"
        );
        assert!(
            heard2.try_recv().is_err(),
            "the banner would have come back"
        );
        // Models differing only by a digit are different standings to push.
        let model = |name: &str| crate::contract::LiveSummariesHealthEvent {
            overall: "degraded".to_owned(),
            headline: Some(format!(
                "using {name} for message: other failed: the gateway is unavailable (HTTP 500)"
            )),
        };
        assert!(hub.publish_summaries_health(model("small-elk-1"), 6));
        assert!(hub.publish_summaries_health(model("small-elk-2"), 7));
        assert_eq!(
            hub.current_summaries_health(),
            Some(model("small-elk-2")),
            "the hub keeps the last standing for a late stream"
        );
        let degraded_report = crate::summarize::health::SummarizerHealthReport {
            overall: "degraded".to_owned(),
            headline: Some("summaries blocked".to_owned()),
            per_kind: Vec::new(),
            thread_naming: crate::summarize::health::ThreadNamingHealth {
                state: "ok".to_owned(),
                ..Default::default()
            },
            exhausted_backends: Vec::new(),
        };
        assert_eq!(
            summaries_initial_event(degraded_report),
            crate::contract::LiveSummariesHealthEvent {
                overall: "degraded".to_owned(),
                headline: Some("summaries blocked".to_owned()),
            },
            "a stream attaching to a degraded standing carries it at once"
        );
        let ok_report = crate::summarize::health::SummarizerHealthReport {
            overall: "ok".to_owned(),
            headline: None,
            per_kind: Vec::new(),
            thread_naming: crate::summarize::health::ThreadNamingHealth {
                state: "ok".to_owned(),
                ..Default::default()
            },
            exhausted_backends: Vec::new(),
        };
        assert_eq!(
            summaries_initial_event(ok_report).overall,
            "ok",
            "a reattaching page hears the recovery it missed"
        );
        // The SSE form names the event and carries no stream id.
        let frame = summaries_health_event(&crate::contract::LiveSummariesHealthEvent {
            overall: "degraded".to_owned(),
            headline: None,
        });
        let rendered = format!("{frame:?}");
        assert!(rendered.contains(EVENT_SUMMARIES_HEALTH), "{rendered}");
    }

    #[test]
    fn a_transcript_message_is_never_published_but_its_deletion_is() {
        // `#1886 vibe-talk-transcripts-view` part A: the hub is the one
        // funnel every live producer reaches, so a classed entry, a
        // classed root and a title-only fresh daily root publish
        // nothing — no stream event, no replay-tail copy, no held
        // window — while an ordinary message beside them goes out.
        let hub = LiveHub::new();
        let channel = ChannelId("1111".to_owned());
        let class = crate::transcripts::ThreadClass {
            agent: "liaison".to_owned(),
            team: None,
            day: "2026-11-19".to_owned(),
            source: crate::transcripts::ClassSource::Metadata,
        };
        let traced = |id: &str, content: &str, root: bool, classed: bool| {
            let mut message = crate::cache::fixtures::message(id, "liaison", content, 1_000);
            message.thread = Some(crate::threads::MessageThread {
                class: classed.then(|| class.clone()),
                system: None,
                hue: None,
                display_name: None,
                summary: None,
                id: "1700.0001".to_owned(),
                root_message_id: None,
                is_root: root,
                broadcast: false,
                reply_count: Some(2),
                reply_count_exact: true,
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
            });
            message
        };
        hub.publish(
            &channel,
            traced("1", "liaison main session trace, 2026-11-19 ET", true, true),
        );
        hub.publish(&channel, traced("2", "thinking", false, true));
        hub.publish(
            &channel,
            traced(
                "3",
                "liaison main session trace, 2026-11-19 ET",
                true,
                false,
            ),
        );
        hub.publish(
            &channel,
            crate::cache::fixtures::message("4", "owner", "hello", 1_000),
        );
        let subscription = hub.subscribe(&channel, None);
        let contents: Vec<&str> = subscription
            .replay
            .iter()
            .map(|live| live.message.content.as_str())
            .collect();
        assert_eq!(
            contents,
            ["hello"],
            "a transcript message reached the replay tail"
        );
        // A deletion of a transcript message is still published, so a
        // page that saved a copy before this rule is told it is gone.
        let mut gone = traced("1", "liaison main session trace, 2026-11-19 ET", true, true);
        gone.content = String::new();
        let published =
            hub.publish_ingested("gone-1".to_owned(), LiveKind::Delete, false, &channel, gone);
        assert!(published, "a transcript deletion was not published");
    }

    /// One message in `thread`, as a producer hands it to the hub.
    fn in_thread(id: &str, author_id: &str, content: &str, thread: &str, is_root: bool) -> Message {
        let mut message = crate::cache::fixtures::message(id, "someone", content, 1_000);
        message.author_id = crate::model::UserId(author_id.to_owned());
        message.thread = Some(crate::threads::MessageThread {
            class: None,
            system: None,
            hue: None,
            display_name: None,
            summary: None,
            id: thread.to_owned(),
            root_message_id: Some(crate::model::MessageId("100".to_owned())),
            is_root,
            broadcast: false,
            reply_count: Some(2),
            reply_count_exact: true,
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
        });
        message
    }

    fn live_of(message: Message) -> LiveMessage {
        LiveMessage {
            event_id: message.id.0.clone(),
            kind: LiveKind::Create,
            historical: false,
            message,
            self_posted: false,
            client_key: None,
        }
    }

    /// `message` carrying Slack's trace metadata, as a definition answer
    /// and a real trace entry both arrive.
    fn trace_classed(mut message: Message) -> Message {
        message.thread.as_mut().expect("a thread").class = Some(crate::transcripts::ThreadClass {
            agent: "liaison".to_owned(),
            team: None,
            day: "2026-12-21".to_owned(),
            source: crate::transcripts::ClassSource::Metadata,
        });
        message
    }

    /// `message` with this server's own system stamp on it, as a producer
    /// that could class it hands it to the hub.
    fn system_stamped(mut message: Message) -> Message {
        message.thread.as_mut().expect("a thread").system =
            Some(crate::system_threads::SystemThread {
                kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                source: crate::system_threads::SOURCE_TITLE.to_owned(),
            });
        message
    }

    fn tail_contents(hub: &LiveHub, channel: &ChannelId) -> Vec<String> {
        hub.subscribe(channel, None)
            .replay
            .iter()
            .map(|live| live.message.content.clone())
            .collect()
    }

    #[test]
    fn a_system_reply_does_reach_the_replay_tail() {
        // `#3453`, and the inverse of the transcript funnel test above. A
        // reader who copies that shape for system would lose a definition
        // answer nobody looks at for a week, so the hub knowing nothing
        // about system threads is worth asserting outright: root, request
        // and answer all stand in the tail, and egress decides who sees
        // them.
        let hub = LiveHub::new();
        let channel = ChannelId("1111".to_owned());
        let title = crate::system_threads::glossary_definition_title("2026-12-21");
        hub.publish(&channel, in_thread("100", "bot", &title, "weekly", true));
        hub.publish_reply(
            &channel,
            in_thread("101", "bot", "definition request", "weekly", false),
        );
        hub.publish_reply(
            &channel,
            in_thread("102", "agent", "definition answer", "weekly", false),
        );
        let contents: Vec<String> = hub
            .subscribe(&channel, None)
            .replay
            .iter()
            .map(|live| live.message.content.clone())
            .collect();
        assert_eq!(
            contents,
            [
                title,
                "definition request".to_owned(),
                "definition answer".to_owned()
            ],
            "the hub funnel learned about system threads"
        );
    }

    /// A weekly row only the store holds, with no root anywhere: an own
    /// record whose root was edited away from its title.
    async fn record_weekly(store: &crate::store::fake::FakeStore, channel: &ChannelId) {
        use crate::store::StateStore as _;
        store
            .record_system_thread(
                channel,
                &crate::store::SystemThreadRecord {
                    thread_id: "weekly".to_owned(),
                    system: crate::system_threads::SystemThread {
                        kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                        source: crate::system_threads::SOURCE_OWN_RECORD.to_owned(),
                    },
                    week: Some("2026-12-21".to_owned()),
                    root_message_id: Some(crate::model::MessageId("100".to_owned())),
                },
            )
            .await
            .expect("this server's own root");
    }

    #[tokio::test]
    async fn a_held_answer_classes_from_a_system_row_only_the_store_holds() {
        // `#3470`: the case a fallback view built during the outage would
        // still lose, since nothing in the copy, the hub or the batch names
        // this thread. The event answers held rather than duplicate, a
        // retry while it waits folds into the entry already there, and the
        // drain sends the answer once, marked.
        let (state, _fake, store) = crate::testing::state_with_store();
        let channel = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
        record_weekly(&store, &channel).await;
        let mut answer = trace_classed(in_thread(
            "102",
            "agent",
            "the definition answer",
            "weekly",
            false,
        ));
        store.fail_next("the store is gone");
        let unclassed =
            crate::ops::prepare_arrival(&state, crate::auth::Scope::Write, &channel, &mut answer)
                .await;
        assert!(unclassed, "the arrival hid the store's refusal");
        for _ in 0..2 {
            assert_eq!(
                state.live.publish_ingested_inner(
                    "answer-1".to_owned(),
                    LiveKind::Create,
                    false,
                    &channel,
                    answer.clone(),
                    unclassed,
                ),
                Published::Held,
                "a held event read as a duplicate or an acknowledgement"
            );
        }
        assert!(
            tail_contents(&state.live, &channel).is_empty(),
            "an unclassed answer went out during the outage"
        );

        // Still away: the queue keeps what it took, at the front.
        store.fail_next("still gone");
        assert!(!crate::ops::drain_held_publishes(&state).await);
        assert!(tail_contents(&state.live, &channel).is_empty());

        assert!(crate::ops::drain_held_publishes(&state).await);
        let tail = state.live.subscribe(&channel, None).replay;
        assert_eq!(
            tail.len(),
            1,
            "the retry didn't fold into the waiting entry"
        );
        assert_eq!(tail[0].message.content, "the definition answer");
        let thread = tail[0].message.thread.as_ref().expect("a thread");
        assert!(
            thread.system.is_some() && thread.class.is_none(),
            "the store's row didn't veto the trace class: {thread:?}"
        );
        let mut hidden = tail[0].clone();
        let mut suppressed = SuppressedSystem::default();
        assert_eq!(
            stream_egress(
                &state,
                &channel,
                &mut hidden,
                false,
                Writes::Store,
                &mut suppressed
            )
            .await,
            Egress::Suppress,
            "a hidden subscriber got the recovered answer"
        );
        let mut shown = tail[0].clone();
        assert_eq!(
            stream_egress(
                &state,
                &channel,
                &mut shown,
                true,
                Writes::Store,
                &mut SuppressedSystem::default()
            )
            .await,
            Egress::Emit
        );
    }

    #[tokio::test]
    async fn a_real_transcript_is_held_during_an_outage_and_dropped_at_the_drain() {
        // `#3470`: everything carrying a trace class waits, since nothing
        // can tell a trace entry from a vetoed reply until the store
        // answers. The drain is where it goes, exactly as the funnel would
        // have dropped it with the store healthy.
        let (state, _fake, store) = crate::testing::state_with_store();
        let channel = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
        let mut entry = trace_classed(in_thread("102", "liaison", "thinking", "trace", false));
        store.fail_next("the store is gone");
        let unclassed =
            crate::ops::prepare_arrival(&state, crate::auth::Scope::Write, &channel, &mut entry)
                .await;
        assert_eq!(
            state
                .live
                .publish_reply_read(&channel, entry, None, unclassed),
            Published::Held
        );
        assert!(crate::ops::drain_held_publishes(&state).await);
        assert!(
            tail_contents(&state.live, &channel).is_empty(),
            "a transcript reached the tail by waiting out an outage"
        );
        // And the queue is really empty, rather than holding it for a
        // second attempt that would drop it again.
        assert!(crate::ops::drain_held_publishes(&state).await);
        assert!(tail_contents(&state.live, &channel).is_empty());
    }

    #[tokio::test]
    async fn a_delete_that_arrives_while_a_create_is_held_isnt_undone_by_it() {
        // `#3470`: deletes always go through, so everybody has already
        // been told this message is gone by the time the store answers. An
        // adapter's create is unchecked, which is why the guard has to sit
        // in the funnel rather than in the checks a read or a push takes.
        let (state, _fake, store) = crate::testing::state_with_store();
        let channel = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
        record_weekly(&store, &channel).await;
        let answer = trace_classed(in_thread(
            "102",
            "agent",
            "the definition answer",
            "weekly",
            false,
        ));
        assert_eq!(
            state.live.publish_ingested_inner(
                "answer-1".to_owned(),
                LiveKind::Create,
                false,
                &channel,
                answer.clone(),
                true,
            ),
            Published::Held
        );
        let mut gone = answer;
        gone.content = String::new();
        assert!(state.live.publish_ingested(
            "gone-1".to_owned(),
            LiveKind::Delete,
            false,
            &channel,
            gone,
        ));
        assert!(crate::ops::drain_held_publishes(&state).await);
        let tail = state.live.subscribe(&channel, None).replay;
        assert_eq!(
            tail.iter().map(|live| live.kind).collect::<Vec<_>>(),
            [LiveKind::Delete],
            "the drain resurrected a message deleted while it waited"
        );
    }

    #[tokio::test]
    async fn a_forum_stamps_hub_copies_hide_the_thread_and_the_owner_still_brings_it_back() {
        // `#3470`: no store and no cache, which is a queued cache offer
        // taken to its limit. A forum root's text isn't its title, so the
        // stamp the producer put on these copies is the only evidence
        // there is, and egress used to stamp it straight back off. The
        // owner's reply is what stops the fix being a simple one: nothing
        // in that copy says the thread was ever infrastructure, so the
        // root the hub supplies has to teach the view before surfacing.
        let text = crate::testing::config_toml() + "\n[owner]\nuser_ids = [\"U0OWNER\"]\n";
        let (mut state, _fake, _store) = crate::testing::state_with_store_from_toml(&text);
        state.store = std::sync::Arc::new(crate::store::disabled::DisabledStore);
        let channel = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
        state.live.publish(
            &channel,
            system_stamped(in_thread("100", "bot", "what does kvm mean", "forum", true)),
        );
        state.live.publish_reply(
            &channel,
            system_stamped(in_thread("102", "agent", "the answer", "forum", false)),
        );
        let tail = state.live.subscribe(&channel, None).replay;
        assert_eq!(tail.len(), 2);

        // A replay decides the tail whole, and a live frame decides itself.
        let classification = replay_classification(&state, &channel, tail.iter(), Writes::Store)
            .await
            .expect("classes")
            .expect("evidence");
        for live in &tail {
            let mut hidden = live.clone();
            assert_eq!(
                egress_classed(
                    &classification,
                    &channel,
                    &mut hidden,
                    false,
                    &mut SuppressedSystem::default()
                ),
                Egress::Suppress,
                "a replay leaked a forum thread the hub had stamped"
            );
            let mut shown = live.clone();
            assert_eq!(
                egress_classed(
                    &classification,
                    &channel,
                    &mut shown,
                    true,
                    &mut SuppressedSystem::default()
                ),
                Egress::Emit
            );
            assert!(
                shown
                    .message
                    .thread
                    .as_ref()
                    .is_some_and(|thread| thread.system.is_some()),
                "the shown copy lost its mark"
            );
        }
        let mut suppressed = SuppressedSystem::default();
        let mut answer = tail[1].clone();
        assert_eq!(
            stream_egress(
                &state,
                &channel,
                &mut answer,
                false,
                Writes::Store,
                &mut suppressed
            )
            .await,
            Egress::Suppress,
            "a live frame leaked a forum thread the hub had stamped"
        );

        // The owner joins it. Surfacing runs after the stamps in the same
        // view, so the stream ends with the reset that makes a page read
        // the exchange whole, and the answer is ordinary from then on.
        let owner_reply = in_thread("103", "U0OWNER", "thank you", "forum", false);
        state.live.publish_reply(&channel, owner_reply.clone());
        let mut reply = live_of(owner_reply);
        assert_eq!(
            stream_egress(
                &state,
                &channel,
                &mut reply,
                false,
                Writes::Store,
                &mut suppressed
            )
            .await,
            Egress::Reset,
            "the owner's reply didn't surface a thread only a stamp named"
        );
        assert!(
            reply
                .message
                .thread
                .as_ref()
                .is_some_and(|thread| thread.system.is_none()),
            "a surfaced reply still carried a system mark"
        );
        let mut answer = tail[1].clone();
        assert_eq!(
            stream_egress(
                &state,
                &channel,
                &mut answer,
                false,
                Writes::Store,
                &mut SuppressedSystem::default()
            )
            .await,
            Egress::Emit,
            "the answer stayed hidden after the owner joined"
        );
    }

    #[tokio::test]
    async fn a_threadless_hub_stamp_hides_a_forum_root_at_egress() {
        // `#3468`: the threadless half of the forum-stamp test above. A
        // behind-page read can class a forum weekly root from the name the
        // provider holds separately and stamp `Message.system` on its way
        // into the hub, while the copy still carries no thread record and
        // its text isn't the title. With no store and no cache that stamp
        // is the only evidence egress ever gets, and asking for a thread
        // first threw it away before the stamp pass cleared the mark. The
        // control keeps the same threadless shape and swaps only the
        // evidence: an unstamped root whose whole text is the weekly
        // title, which the view re-derives by its own id.
        let (mut state, _fake, _store) = crate::testing::state_with_store();
        state.store = std::sync::Arc::new(crate::store::disabled::DisabledStore);
        let channel = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
        let mut stamped =
            crate::cache::fixtures::message("400", "bot", "what does kvm mean", 1_000);
        stamped.system = Some(crate::system_threads::SystemThread {
            kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
            source: crate::system_threads::SOURCE_TITLE.to_owned(),
        });
        let stamp = stamped.system.clone();
        let title = crate::system_threads::glossary_definition_title("2026-12-21");
        state.live.publish(&channel, stamped);
        state.live.publish(
            &channel,
            crate::cache::fixtures::message("500", "bot", &title, 2_000),
        );
        let tail = state.live.subscribe(&channel, None).replay;
        assert_eq!(tail.len(), 2, "the funnel dropped a threadless root");

        let classification = replay_classification(&state, &channel, tail.iter(), Writes::Store)
            .await
            .expect("classes")
            .expect("evidence");
        // Every decision first, control ahead of the stamped copy, so a
        // failure on the stamped copy can't be a broken fixture.
        let mut decisions: Vec<(
            &str,
            &str,
            bool,
            Egress,
            Option<crate::system_threads::SystemThread>,
        )> = Vec::new();
        for (name, id) in [("title-control", "500"), ("stamped-threadless", "400")] {
            let live = tail
                .iter()
                .find(|live| live.message.id.as_str() == id)
                .expect("the published root")
                .clone();
            for show_system in [false, true] {
                let mut replay = live.clone();
                let decision = egress_classed(
                    &classification,
                    &channel,
                    &mut replay,
                    show_system,
                    &mut SuppressedSystem::default(),
                );
                decisions.push((name, "replay", show_system, decision, replay.message.system));
                let mut stream = live.clone();
                let decision = stream_egress(
                    &state,
                    &channel,
                    &mut stream,
                    show_system,
                    Writes::Store,
                    &mut SuppressedSystem::default(),
                )
                .await;
                decisions.push((name, "stream", show_system, decision, stream.message.system));
            }
        }
        for (name, path, show_system, decision, system) in &decisions {
            if *show_system {
                assert_eq!(
                    *decision,
                    Egress::Emit,
                    "{name} didn't reach a shown subscriber by {path}"
                );
                assert_eq!(
                    system, &stamp,
                    "{name} reached a shown subscriber by {path} without its mark intact"
                );
            } else {
                assert_eq!(
                    *decision,
                    Egress::Suppress,
                    "{name} leaked to a hidden subscriber by {path}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_replay_tail_joins_a_stamped_root_to_a_reply_naming_no_root() {
        // `#3468` review, the replay shape whole: a stamped threadless
        // forum root beside an unstamped owner reply whose bridge copy
        // names the thread and no root. Discord's thread id is the
        // starter's id, so the thread the reply names is the link;
        // without it egress emitted the reply and suppressed the root
        // of an exchange the owner had joined. The control keeps the
        // same copies and swaps only the reply's author, so a root
        // emitting everywhere can't pass as surfacing.
        let build = |reply_author: &str| {
            let text = crate::testing::config_toml() + "\n[owner]\nuser_ids = [\"U0OWNER\"]\n";
            let (mut state, _fake, _store) = crate::testing::state_with_store_from_toml(&text);
            state.store = std::sync::Arc::new(crate::store::disabled::DisabledStore);
            let channel = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
            let mut root =
                crate::cache::fixtures::message("400", "bot", "what does kvm mean", 1_000);
            root.system = Some(crate::system_threads::SystemThread {
                kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                source: crate::system_threads::SOURCE_TITLE.to_owned(),
            });
            let mut reply = in_thread("401", reply_author, "thank you", "400", false);
            reply.thread.as_mut().expect("thread").root_message_id = None;
            reply.timestamp = crate::clock::iso_from_ms(2_000);
            state.live.publish(&channel, root);
            state.live.publish_reply(&channel, reply);
            (state, channel)
        };

        for (author, joined) in [("agent", false), ("U0OWNER", true)] {
            let (state, channel) = build(author);
            let tail = state.live.subscribe(&channel, None).replay;
            assert_eq!(tail.len(), 2, "{author}: the funnel dropped a copy");
            let classification =
                replay_classification(&state, &channel, tail.iter(), Writes::Store)
                    .await
                    .expect("classes")
                    .expect("evidence");
            for live in &tail {
                let mut hidden = live.clone();
                let decision = egress_classed(
                    &classification,
                    &channel,
                    &mut hidden,
                    false,
                    &mut SuppressedSystem::default(),
                );
                if joined {
                    assert_eq!(
                        decision,
                        Egress::Emit,
                        "{} stayed hidden after the owner joined its thread",
                        live.message.id.as_str()
                    );
                    assert_eq!(
                        hidden.message.system,
                        None,
                        "{} kept its mark after surfacing",
                        live.message.id.as_str()
                    );
                } else {
                    // The reply hides with the root now that the two are
                    // joined, where it emitted as ordinary work before.
                    assert_eq!(
                        decision,
                        Egress::Suppress,
                        "{} leaked from a thread nobody joined",
                        live.message.id.as_str()
                    );
                    let mut shown = live.clone();
                    assert_eq!(
                        egress_classed(
                            &classification,
                            &channel,
                            &mut shown,
                            true,
                            &mut SuppressedSystem::default()
                        ),
                        Egress::Emit
                    );
                    assert!(
                        shown.message.system.is_some(),
                        "{} reached a shown subscriber unmarked",
                        live.message.id.as_str()
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn a_stamped_threadless_roots_labels_hide_and_its_rootless_reply_resets() {
        // `#3468` review: labels were the live consumer that still
        // ignored the stamp. A behind-page read can class a forum root
        // from the name the provider holds separately and publish it
        // stamped with no thread record, while its text isn't the title
        // and no store or cache holds anything else. The message stream
        // trusted that stamp and suppressed the root, where labels
        // observed the copy's text alone and sent a hidden subscriber
        // the label names, text-derived hashtags included, because the
        // copy's presence defeated the unknown-id check. The same
        // connection then missed its reset: the root was noted under its
        // own id, and the owner's reply named the thread and no root.
        let text = crate::testing::config_toml() + "\n[owner]\nuser_ids = [\"U0OWNER\"]\n";
        let (mut state, _fake, _store) = crate::testing::state_with_store_from_toml(&text);
        state.store = std::sync::Arc::new(crate::store::disabled::DisabledStore);
        let channel = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
        let mut stamped =
            crate::cache::fixtures::message("400", "bot", "what does kvm mean #glossary", 1_000);
        stamped.system = Some(crate::system_threads::SystemThread {
            kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
            source: crate::system_threads::SOURCE_TITLE.to_owned(),
        });
        state.live.publish(&channel, stamped);
        let labels = crate::contract::LiveLabelsEvent {
            channel_id: channel.clone(),
            message_id: crate::model::MessageId("400".to_owned()),
            labels: vec!["glossary".to_owned()],
            plain_labels: Vec::new(),
            manual_labels: Vec::new(),
            derived: true,
            revision: 1,
        };
        assert_eq!(
            labels_egress(&state, &labels, false, Writes::Memory).await,
            Egress::Suppress,
            "labels of a stamped threadless root leaked to a hidden subscriber"
        );
        assert_eq!(
            labels_egress(&state, &labels, true, Writes::Memory).await,
            Egress::Emit,
            "a shown subscriber didn't get the labels"
        );

        // The root suppressing on the message stream is the control, so
        // neither answer above can be a fixture that classed nothing.
        let tail = state.live.subscribe(&channel, None).replay;
        let mut root = tail
            .iter()
            .find(|live| live.message.id.as_str() == "400")
            .expect("the published root")
            .clone();
        let mut suppressed = SuppressedSystem::default();
        assert_eq!(
            stream_egress(
                &state,
                &channel,
                &mut root,
                false,
                Writes::Memory,
                &mut suppressed
            )
            .await,
            Egress::Suppress,
            "the message stream leaked the stamped root"
        );

        // The owner joins it, in a copy that names the thread and no
        // root. Labels asked about now come back, which is what stops
        // the fix being the stamp alone: nothing in the root's own copy
        // says anyone joined, so what the hub holds beside it has to
        // teach the view. The stream that already suppressed the root
        // ends with a reset instead, since no later frame can put the
        // root back in front of the reply.
        let mut reply = in_thread("401", "U0OWNER", "thank you", "400", false);
        reply.thread.as_mut().expect("thread").root_message_id = None;
        reply.timestamp = crate::clock::iso_from_ms(2_000);
        state.live.publish_reply(&channel, reply);
        assert_eq!(
            labels_egress(&state, &labels, false, Writes::Memory).await,
            Egress::Emit,
            "an owner's reply only the hub holds didn't surface the labels"
        );
        let tail = state.live.subscribe(&channel, None).replay;
        let mut reply = tail
            .iter()
            .find(|live| live.message.id.as_str() == "401")
            .expect("the published reply")
            .clone();
        assert_eq!(
            stream_egress(
                &state,
                &channel,
                &mut reply,
                false,
                Writes::Memory,
                &mut suppressed
            )
            .await,
            Egress::Reset,
            "a surfaced rootless reply went out without the suppressed root"
        );
        assert_eq!(
            reply.message.system, None,
            "a surfaced reply still carried a system mark"
        );
    }

    #[tokio::test]
    async fn a_reset_follows_a_join_a_record_names_not_the_copys_own_ids() {
        // `#3468`: the reset above can't rest on a thread id happening
        // to equal a root id. Here the later view holds the join a thread
        // record teaches it, threadless root `400` in a thread called
        // `forum`, and the owner's reply still names no root. Keys taken from each
        // copy, or a cross-check between thread ids and root ids, would
        // both miss it; the classification knows the join, so the
        // connection asks it.
        let store = crate::store::disabled::DisabledStore;
        let channel = ChannelId("C1".to_owned());
        let mut root = crate::cache::fixtures::message("400", "bot", "what does kvm mean", 1_000);
        root.system = Some(crate::system_threads::SystemThread {
            kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
            source: crate::system_threads::SOURCE_TITLE.to_owned(),
        });

        // The root goes by first, before anything has joined it.
        let mut suppressed = SuppressedSystem::default();
        let mut before = crate::classification::Classification::empty(&channel);
        before
            .observe_hub_stamp(&store, &root)
            .await
            .expect("the stamp alone");
        assert_eq!(
            egress_classed(
                &before,
                &channel,
                &mut live_of(root.clone()),
                false,
                &mut suppressed
            ),
            Egress::Suppress,
            "the threadless root didn't go by hidden"
        );

        // A later view holds the record's join and the owner's reply has
        // surfaced the thread it names.
        let mut after = crate::classification::Classification::empty(&channel);
        after
            .observe_thread_root(
                &store,
                "forum",
                &crate::model::MessageId("400".to_owned()),
                false,
            )
            .await
            .expect("the record's join");
        after
            .observe_hub_stamp(&store, &root)
            .await
            .expect("the stamped root, joined");
        assert!(
            after
                .surface_thread(&store, "forum", false)
                .await
                .expect("the owner joined"),
            "the joined thread wasn't system to surface"
        );
        let mut reply = in_thread("401", "U0OWNER", "thank you", "forum", false);
        reply.thread.as_mut().expect("thread").root_message_id = None;
        assert_eq!(
            egress_classed(
                &after,
                &channel,
                &mut live_of(reply),
                false,
                &mut suppressed
            ),
            Egress::Reset,
            "a reply in a differently named thread went out without its root"
        );
    }

    #[tokio::test]
    async fn older_and_labels_consult_a_thread_only_the_hub_knows() {
        // `#3470`: neither event carries a row of its own, and both used
        // to decide from the store and the copy alone. A walk in a thread
        // published a moment ago named that thread and its cursor to a
        // hidden subscriber, while labels were saved only by the placement
        // lookup finding no row — which a hub copy defeated.
        let text = crate::testing::config_toml() + "\n[owner]\nuser_ids = [\"U0OWNER\"]\n";
        let (state, _fake, _store) = crate::testing::state_with_store_from_toml(&text);
        let channel = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
        let title = crate::system_threads::glossary_definition_title("2026-12-21");
        state
            .live
            .publish(&channel, in_thread("100", "bot", &title, "weekly", true));
        state.live.publish_reply(
            &channel,
            in_thread("102", "agent", "the definition answer", "weekly", false),
        );
        let older = crate::contract::LiveOlderEvent {
            channel_id: channel.clone(),
            view: crate::threads::TimelineView::Thread,
            thread_id: Some("weekly".to_owned()),
            before: "102".to_owned(),
            ok: true,
        };
        let labels = crate::contract::LiveLabelsEvent {
            channel_id: channel.clone(),
            message_id: crate::model::MessageId("102".to_owned()),
            labels: vec!["glossary".to_owned()],
            plain_labels: Vec::new(),
            manual_labels: Vec::new(),
            derived: true,
            revision: 1,
        };
        assert_eq!(
            older_egress(&state, &older, false, Writes::Memory).await,
            Egress::Suppress,
            "an older walk leaked a hub-only weekly thread"
        );
        assert_eq!(
            older_egress(&state, &older, true, Writes::Memory).await,
            Egress::Emit
        );
        assert_eq!(
            labels_egress(&state, &labels, false, Writes::Memory).await,
            Egress::Suppress,
            "labels leaked a hub-only weekly answer"
        );
        assert_eq!(
            labels_egress(&state, &labels, true, Writes::Memory).await,
            Egress::Emit
        );

        // An owner's reply only the hub holds counts in both, so neither
        // goes on hiding an exchange the owner has joined.
        state.live.publish_reply(
            &channel,
            in_thread("103", "U0OWNER", "thank you", "weekly", false),
        );
        // The test credential reads the same answer and leaves nothing
        // behind, which is the one caller these events still refuse a
        // note to.
        assert_eq!(
            older_egress(&state, &older, false, Writes::Nothing).await,
            Egress::Emit,
            "the test credential didn't get the answer an ordinary caller would"
        );
        assert!(
            state.live.surfaced_in_process(&channel).is_empty(),
            "the test credential noted a surfacing"
        );
        assert_eq!(
            older_egress(&state, &older, false, Writes::Memory).await,
            Egress::Emit,
            "a hub-only owner reply didn't surface the walk"
        );
        assert_eq!(
            state
                .live
                .surfaced_in_process(&channel)
                .iter()
                .map(|(thread, _)| thread.as_str())
                .collect::<Vec<_>>(),
            ["weekly"],
            "an event that doesn't record left its surfacing unnoted"
        );
        assert_eq!(
            labels_egress(&state, &labels, false, Writes::Memory).await,
            Egress::Emit,
            "a hub-only owner reply didn't surface the labels"
        );
    }

    #[test]
    fn an_outage_that_fills_the_held_queue_marks_the_channel_unreconciled() {
        // `#3470`: a brief outage is what the queue covers. One long enough
        // to fill it lets a publish go, and the channel says so rather than
        // reading short and whole at once.
        let hub = LiveHub::new();
        let channel = ChannelId("1111".to_owned());
        for n in 0..=HELD_PUBLISH_MEMORY {
            let id = (1_000 + n).to_string();
            assert_eq!(
                hub.publish_reply_read(
                    &channel,
                    trace_classed(in_thread(&id, "agent", "thinking", "trace", false)),
                    None,
                    true,
                ),
                Published::Held
            );
        }
        assert_eq!(hub.take_held_publishes().len(), HELD_PUBLISH_MEMORY);
        assert!(
            hub.unreconciled(&channel).is_some(),
            "the bound let a publish go without saying so"
        );
    }

    /// A provider that reads replies apart, holding one seed and then the
    /// pages its ticks report, replies and changes included.
    struct ApartProvider {
        seed: Vec<Message>,
        pages: Mutex<VecDeque<crate::chat::LiveRead>>,
    }

    #[async_trait::async_trait]
    impl ChatClient for ApartProvider {
        async fn identity(&self) -> Result<crate::chat::ChatIdentity, ChatError> {
            Err(ChatError::Refused("stub".to_owned()))
        }
        async fn fetch_page(
            &self,
            _channel: &ChannelId,
            _limit: u16,
            _before: Option<&MessageId>,
            _after: Option<&MessageId>,
        ) -> Result<Vec<Message>, ChatError> {
            Ok(Vec::new())
        }
        async fn fetch_recent(
            &self,
            _channel: &ChannelId,
            _limit: u16,
        ) -> Result<Vec<Message>, ChatError> {
            Ok(self.seed.clone())
        }
        async fn post_message(
            &self,
            _channel: &ChannelId,
            _content: &str,
            _reply_to: Option<&MessageId>,
        ) -> Result<Message, ChatError> {
            Err(ChatError::Refused("stub".to_owned()))
        }
        fn polls_thread_replies(&self, _channel: &ChannelId) -> bool {
            true
        }
        async fn fetch_live(
            &self,
            _channel: &ChannelId,
            _limit: u16,
            after: Option<&MessageId>,
        ) -> Result<crate::chat::LiveRead, ChatError> {
            Ok(match after {
                None => crate::chat::LiveRead {
                    messages: self.seed.clone(),
                    ..crate::chat::LiveRead::default()
                },
                Some(_) => lock(&self.pages).pop_front().unwrap_or_default(),
            })
        }
    }

    #[tokio::test]
    async fn the_poller_holds_what_it_couldnt_class_and_the_drain_publishes_it() {
        // `#3470`, through the real tick with the store refusing the
        // batch's load. Slack's thread places and reaction sets have
        // already moved inside `fetch_live` by then, so refusing to
        // advance a cursor couldn't have brought either the answer or the
        // changed copy back, and the changed copy has no cache offer of
        // its own to be saved by. Safe traffic overtakes what waited,
        // which the tail below says plainly.
        let (state, _fake, store) = crate::testing::state_with_store();
        let channel = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
        let here = |mut message: Message| {
            message.channel_id = channel.clone();
            message
        };
        let title = crate::system_threads::glossary_definition_title("2026-12-21");
        let provider = ApartProvider {
            seed: vec![here(crate::cache::fixtures::message(
                "99",
                "someone",
                "already here",
                1_000,
            ))],
            pages: Mutex::new(VecDeque::from([crate::chat::LiveRead {
                messages: vec![
                    here(in_thread("100", "bot", &title, "weekly", true)),
                    here(crate::cache::fixtures::message(
                        "101",
                        "someone",
                        "ordinary work",
                        2_000,
                    )),
                ],
                replies: vec![here(trace_classed(in_thread(
                    "102",
                    "agent",
                    "the definition answer",
                    "weekly",
                    false,
                )))],
                replies_behind: false,
                changed: vec![here(trace_classed(in_thread(
                    "90",
                    "agent",
                    "an older answer, reacted to",
                    "weekly",
                    false,
                )))],
            }])),
        };
        let mut cursor = None;
        poll_once_for_state(&state, &provider, &channel, 50, &mut cursor)
            .await
            .expect("the seed reads");
        store.fail_next("the store is gone");
        let tick = poll_once_for_state(&state, &provider, &channel, 50, &mut cursor)
            .await
            .expect("the walk reads");
        assert_eq!(
            (tick.published, tick.changed),
            (2, 0),
            "a held message counted as published or changed"
        );
        assert_eq!(cursor, Some(101), "the cursor didn't move past the page");
        assert_eq!(
            tail_contents(&state.live, &channel),
            [title.clone(), "ordinary work".to_owned()],
            "something unclassed went out during the outage"
        );

        assert!(crate::ops::drain_held_publishes(&state).await);
        assert_eq!(
            tail_contents(&state.live, &channel),
            [
                title,
                "ordinary work".to_owned(),
                "the definition answer".to_owned(),
                "an older answer, reacted to".to_owned()
            ],
            "the drain didn't recover both the answer and the changed copy"
        );
        for live in state.live.subscribe(&channel, None).replay.iter().skip(2) {
            let thread = live.message.thread.as_ref().expect("a thread");
            assert!(
                thread.system.is_some() && thread.class.is_none(),
                "a recovered copy arrived unmarked: {thread:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_newer_copy_published_while_a_create_waited_isnt_overtaken_by_it() {
        // `#3470`, through the real tick and the window the review found:
        // the store returns inside the drain's retry interval, the next
        // tick's reported `changed` copy classes normally and goes out as
        // an update, and the drain used to put the held create back last
        // with the old text. Dropping the held copy instead wouldn't do
        // either, since an update inserts nothing into the held window or
        // the page. The create still owed carries the newest copy, its
        // reactions included, exactly once.
        let (state, _fake, store) = crate::testing::state_with_store();
        let channel = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
        let here = |mut message: Message| {
            message.channel_id = channel.clone();
            message
        };
        let title = crate::system_threads::glossary_definition_title("2026-12-21");
        let answer = here(trace_classed(in_thread(
            "102",
            "agent",
            "answer v1",
            "weekly",
            false,
        )));
        let mut edited = answer.clone();
        edited.content = "answer v2 edited".to_owned();
        edited.reactions = Some(vec![Reaction {
            emoji: "\u{1f44d}".to_owned(),
            custom: false,
            custom_id: None,
            count: 1,
            owner_reacted: false,
        }]);
        let provider = ApartProvider {
            seed: vec![here(crate::cache::fixtures::message(
                "99",
                "someone",
                "already here",
                1_000,
            ))],
            pages: Mutex::new(VecDeque::from([
                crate::chat::LiveRead {
                    messages: vec![here(in_thread("100", "bot", &title, "weekly", true))],
                    replies: vec![answer],
                    ..crate::chat::LiveRead::default()
                },
                crate::chat::LiveRead {
                    messages: vec![here(crate::cache::fixtures::message(
                        "103",
                        "someone",
                        "newer ordinary",
                        3_000,
                    ))],
                    changed: vec![edited],
                    ..crate::chat::LiveRead::default()
                },
            ])),
        };
        let mut cursor = None;
        poll_once_for_state(&state, &provider, &channel, 50, &mut cursor)
            .await
            .expect("the seed reads");
        store.fail_next("the store is gone");
        poll_once_for_state(&state, &provider, &channel, 50, &mut cursor)
            .await
            .expect("the walk reads");
        // The store is back and the drain hasn't run yet.
        poll_once_for_state(&state, &provider, &channel, 50, &mut cursor)
            .await
            .expect("the next tick reads");
        let tail = state.live.subscribe(&channel, None).replay;
        assert_eq!(
            tail.iter()
                .map(|live| (live.kind, live.message.content.as_str()))
                .collect::<Vec<_>>(),
            [
                (LiveKind::Create, title.as_str()),
                (LiveKind::Create, "newer ordinary"),
                (LiveKind::Update, "answer v2 edited"),
            ],
            "the newer copy didn't go out as an update alone"
        );

        assert!(crate::ops::drain_held_publishes(&state).await);
        let tail = state.live.subscribe(&channel, None).replay;
        assert_eq!(
            tail.iter()
                .map(|live| (live.kind, live.message.content.as_str()))
                .collect::<Vec<_>>(),
            [
                (LiveKind::Create, title.as_str()),
                (LiveKind::Create, "newer ordinary"),
                (LiveKind::Update, "answer v2 edited"),
                (LiveKind::Create, "answer v2 edited"),
            ],
            "the drain published the stale held copy, or no create at all"
        );
        let created = &tail[3].message;
        assert_eq!(
            created.reactions.as_ref().map(|reactions| reactions.len()),
            Some(1),
            "the create lost the reaction set the update carried"
        );
        let thread = created.thread.as_ref().expect("a thread");
        assert!(
            thread.system.is_some() && thread.class.is_none(),
            "the recovered create arrived unmarked: {thread:?}"
        );
        assert_eq!(
            state
                .live
                .known_copy(&channel, &MessageId("102".to_owned()))
                .map(|message| message.content),
            Some("answer v2 edited".to_owned()),
            "the hub's own copy went backwards"
        );
    }

    #[tokio::test]
    async fn a_create_or_a_deletion_while_a_publish_waited_answers_for_it_whole() {
        // `#3470`: the other two fates. A create that went out normally
        // already stands for subscribers, so the held copy is nothing; a
        // deletion answers for the waiting message itself rather than
        // through created memory, which the burst below evicts it from.
        for deleted in [false, true] {
            let (state, _fake, store) = crate::testing::state_with_store();
            let channel = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
            record_weekly(&store, &channel).await;
            let answer = trace_classed(in_thread(
                "102",
                "agent",
                "the definition answer",
                "weekly",
                false,
            ));
            assert_eq!(
                state.live.publish_ingested_inner(
                    "answer-1".to_owned(),
                    LiveKind::Create,
                    false,
                    &channel,
                    answer.clone(),
                    true,
                ),
                Published::Held
            );
            if deleted {
                let mut gone = answer.clone();
                gone.content = String::new();
                assert!(state.live.publish_ingested(
                    "gone-1".to_owned(),
                    LiveKind::Delete,
                    false,
                    &channel,
                    gone,
                ));
                // Past every bounded memory that remembered the deletion.
                for n in 0..CREATED_MEMORY {
                    state.live.publish(
                        &channel,
                        in_thread(&(1_000 + n).to_string(), "ada", "burst", "ordinary", false),
                    );
                }
            } else {
                let mut newer = system_stamped(answer.clone());
                newer.content = "the answer, created normally".to_owned();
                state.live.publish_reply(&channel, newer);
            }
            assert!(crate::ops::drain_held_publishes(&state).await);
            let tail = tail_contents(&state.live, &channel);
            assert!(
                !tail.iter().any(|text| text == "the definition answer"),
                "the drain resurrected or duplicated a message already answered for: {tail:?}"
            );
            if !deleted {
                assert_eq!(tail, ["the answer, created normally".to_owned()]);
            }
        }
    }

    #[test]
    fn a_copy_that_arrives_while_the_drain_classes_still_answers_for_the_entry() {
        // `#3470`: tracking outlives the queue entry, since a drain takes
        // the queue whole and classes it channel by channel. A store that
        // returns inside that window is when the newer edit arrives.
        let hub = LiveHub::new();
        let channel = ChannelId("1111".to_owned());
        assert_eq!(
            hub.publish_reply_read(
                &channel,
                trace_classed(in_thread("102", "agent", "answer v1", "weekly", false)),
                None,
                true,
            ),
            Published::Held
        );
        let mut items = hub.take_held_publishes();
        assert_eq!(items.len(), 1);
        let mut edited = system_stamped(trace_classed(in_thread(
            "102",
            "agent",
            "answer v2",
            "weekly",
            false,
        )));
        edited.thread.as_mut().expect("a thread").class = None;
        assert_eq!(
            hub.publish_update_read(&channel, edited, None, false),
            Published::New
        );
        // What the drain does with the item once its channel classes.
        hub.refresh_held_publishes(&mut items);
        let mut item = items.pop().expect("the entry");
        item.live.message = system_stamped(item.live.message);
        item.live.message.thread.as_mut().expect("a thread").class = None;
        assert_eq!(hub.publish_held(item), Published::New);
        assert_eq!(
            hub.subscribe(&channel, None)
                .replay
                .iter()
                .map(|live| (live.kind, live.message.content.as_str()))
                .collect::<Vec<_>>(),
            [
                (LiveKind::Update, "answer v2"),
                (LiveKind::Create, "answer v2"),
            ]
        );
    }

    #[tokio::test]
    async fn a_threadless_update_doesnt_take_the_thread_off_a_held_create() {
        // `#3468`: the refresh took the newest copy whole, so an update
        // that named no thread left the drain classing a bare reply. The
        // weekly row only the store holds is keyed on that thread, so
        // nothing could answer for the answer and its create went out
        // ordinary and threadless — or, where a threaded copy arrived
        // while the channel classed, carrying that copy's older stamps.
        let (state, _fake, store) = crate::testing::state_with_store();
        let channel = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
        record_weekly(&store, &channel).await;
        assert_eq!(
            state.live.publish_reply_read(
                &channel,
                trace_classed(in_thread("102", "agent", "answer v1", "weekly", false)),
                None,
                true,
            ),
            Published::Held
        );
        let mut edited = in_thread("102", "agent", "answer v2", "weekly", false);
        edited.thread = None;
        assert_eq!(
            state
                .live
                .publish_update_read(&channel, edited, None, false),
            Published::New
        );

        assert!(crate::ops::drain_held_publishes(&state).await);
        let tail = state.live.subscribe(&channel, None).replay;
        assert_eq!(
            tail.iter()
                .map(|live| (live.kind, live.message.content.as_str()))
                .collect::<Vec<_>>(),
            [
                (LiveKind::Update, "answer v2"),
                (LiveKind::Create, "answer v2"),
            ]
        );
        let created = &tail[1].message;
        let thread = created.thread.as_ref().expect("the thread it waited in");
        assert_eq!(thread.id, "weekly");
        assert!(
            created.system.is_some() && created.system == thread.system && thread.class.is_none(),
            "the drain's stamp didn't stand whole: {created:?}"
        );
    }

    #[tokio::test]
    async fn a_drained_create_with_no_thread_stamps_the_thread_its_update_brought() {
        // `#3468`: the funnel's half, in the shape the refresh no longer
        // produces. A drained copy carrying no thread still carries the
        // drain's decision on the message itself, so the thread a newer
        // update brought takes that stamp whole, cleared included, and
        // keeps neither the system stamp nor the transcript class it
        // arrived with. `observe_hub_stamp` is why it matters where the
        // drain cleared it: that reads the thread's stamp where the
        // message's is `None`, which is how the replaced decision used
        // to teach itself back.
        let stamp = |source: &str| crate::system_threads::SystemThread {
            kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
            source: source.to_owned(),
        };
        for drained in [Some(stamp(crate::system_threads::SOURCE_OWN_RECORD)), None] {
            let hub = LiveHub::new();
            let channel = ChannelId("1111".to_owned());
            assert_eq!(
                hub.publish_reply_read(
                    &channel,
                    trace_classed(in_thread("102", "agent", "answer v1", "weekly", false)),
                    None,
                    true,
                ),
                Published::Held
            );
            let mut items = hub.take_held_publishes();
            // Stale on both stamps, and still carrying the trace class:
            // the guard let it through only because a system stamp stood
            // beside that class.
            let stale = stamp(crate::system_threads::SOURCE_TITLE);
            let mut edited = trace_classed(in_thread("102", "agent", "answer v2", "weekly", false));
            edited.system = Some(stale.clone());
            edited.thread.as_mut().expect("a thread").system = Some(stale);
            assert_eq!(
                hub.publish_update_read(&channel, edited, None, false),
                Published::New
            );
            let mut item = items.pop().expect("the entry");
            item.live.message.thread = None;
            item.live.message.system.clone_from(&drained);
            assert_eq!(hub.publish_held(item), Published::New);

            let tail = hub.subscribe(&channel, None).replay;
            assert_eq!(tail[1].kind, LiveKind::Create);
            let created = &tail[1].message;
            assert_eq!(created.content, "answer v2");
            assert_eq!(created.system, drained);
            let thread = created.thread.as_ref().expect("the update's thread");
            assert_eq!(
                (thread.system.clone(), thread.class.clone()),
                (drained.clone(), None),
                "the update's stamps stood over the drain's: {thread:?}"
            );
            let store = crate::store::fake::FakeStore::new();
            let mut view = crate::classification::Classification::empty(&channel);
            view.observe_hub_stamp(&store, created)
                .await
                .expect("a stamp in memory");
            assert_eq!(
                view.is_system_message(created),
                drained.is_some(),
                "the hub copy taught a stamp the drain didn't decide"
            );
        }
    }

    #[tokio::test]
    async fn a_relist_sees_a_held_create_and_publishes_its_edit_or_deletion() {
        // `#3470`: a held create was never given to readers, so the relist
        // diff produced neither the upstream edit nor the upstream
        // deletion, and the drain then taught and published the stale or
        // deleted copy. The diff sees waiting messages now, and both
        // changes go through the funnel as any relist change does.
        for deleted in [false, true] {
            let (state, _fake, store) = crate::testing::state_with_store();
            let channel = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
            record_weekly(&store, &channel).await;
            assert_eq!(
                state.live.publish_reply_read(
                    &channel,
                    trace_classed(in_thread("102", "agent", "answer v1", "weekly", false)),
                    None,
                    true,
                ),
                Published::Held
            );
            let (updates, deletes) = if deleted {
                // The listing spans the held reply and hasn't got it.
                state.live.publish_relisted(
                    &channel,
                    &[
                        in_thread("100", "bot", "the root", "weekly", true),
                        in_thread("103", "ada", "later reply", "weekly", false),
                    ],
                    Some("weekly"),
                    i64::MAX / 2,
                )
            } else {
                let mut edited = system_stamped(trace_classed(in_thread(
                    "102",
                    "agent",
                    "answer v2 relisted",
                    "weekly",
                    false,
                )));
                edited.thread.as_mut().expect("a thread").class = None;
                state
                    .live
                    .publish_relisted(&channel, &[edited], Some("weekly"), i64::MAX / 2)
            };
            assert_eq!(
                (updates, deletes),
                if deleted { (0, 1) } else { (1, 0) },
                "the relist couldn't see the held create"
            );
            assert!(crate::ops::drain_held_publishes(&state).await);
            let tail = state.live.subscribe(&channel, None).replay;
            // A deletion's tombstone carries the copy internally; the wire
            // renders only its ids.
            assert!(
                !tail.iter().any(
                    |live| live.kind != LiveKind::Delete && live.message.content == "answer v1"
                ),
                "the drain published what the relist had already answered for: {tail:?}"
            );
            if deleted {
                assert_eq!(
                    tail.iter().map(|live| live.kind).collect::<Vec<_>>(),
                    [LiveKind::Delete]
                );
            } else {
                assert_eq!(
                    tail.iter()
                        .map(|live| (live.kind, live.message.content.as_str()))
                        .collect::<Vec<_>>(),
                    [
                        (LiveKind::Update, "answer v2 relisted"),
                        (LiveKind::Create, "answer v2 relisted"),
                    ]
                );
            }
        }
    }

    #[tokio::test]
    async fn an_unclassed_relist_edit_folds_into_the_held_create() {
        // `#3470`: the relist can run inside the same outage. Its update
        // can't class either, so the funnel holds it — into the entry the
        // create already has, rather than beside a stale copy of it.
        let (state, _fake, store) = crate::testing::state_with_store();
        let channel = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
        record_weekly(&store, &channel).await;
        assert_eq!(
            state.live.publish_reply_read(
                &channel,
                trace_classed(in_thread("102", "agent", "answer v1", "weekly", false)),
                None,
                true,
            ),
            Published::Held
        );
        assert_eq!(
            state.live.publish_relisted_inner(
                &channel,
                &[trace_classed(in_thread(
                    "102",
                    "agent",
                    "answer v2 relisted",
                    "weekly",
                    false,
                ))],
                Some("weekly"),
                i64::MAX / 2,
                true,
            ),
            (0, 0),
            "a held relist update counted as gone out"
        );
        assert!(crate::ops::drain_held_publishes(&state).await);
        assert_eq!(
            state
                .live
                .subscribe(&channel, None)
                .replay
                .iter()
                .map(|live| (live.kind, live.message.content.as_str()))
                .collect::<Vec<_>>(),
            [(LiveKind::Create, "answer v2 relisted")]
        );
    }

    #[test]
    fn transcript_traffic_cant_spend_the_held_bound_for_another_thread_or_channel() {
        // `#3470`: one global oldest-out pool meant genuine trace entries,
        // which is what fills this queue, evicted the definition answer
        // ahead of them. The bound takes from the channel holding the most
        // and then from its largest thread instead, and one entry stands
        // for each waiting message however often it's held.
        let hub = LiveHub::new();
        let busy = ChannelId("1111".to_owned());
        let quiet = ChannelId("2222".to_owned());
        let hold = |channel: &ChannelId, id: &str, thread: &str| {
            assert_eq!(
                hub.publish_reply_read(
                    channel,
                    trace_classed(in_thread(id, "agent", "waiting", thread, false)),
                    None,
                    true,
                ),
                Published::Held
            );
        };
        // The answer first, in the busy channel, then a trace thread's
        // worth of entries behind it.
        hold(&busy, "102", "weekly");
        for n in 0..HELD_PUBLISH_MEMORY {
            hold(&busy, &(1_000 + n).to_string(), "trace");
        }
        // And one in a quiet channel, while the busy one holds everything.
        hold(&quiet, "102", "weekly");
        {
            let state = lock(&hub.held_publishes);
            assert_eq!(state.queue.len(), HELD_PUBLISH_MEMORY);
            assert_eq!(
                state
                    .queue
                    .iter()
                    .filter(|held| held.live.message.id.as_str() == "102")
                    .count(),
                2,
                "trace traffic evicted a system answer"
            );
            assert_eq!(
                state
                    .queue
                    .iter()
                    .filter(|held| held.channel == busy)
                    .count(),
                HELD_PUBLISH_MEMORY - 1,
                "the quiet channel paid for the busy one's transcripts"
            );
        }
        assert!(hub.unreconciled(&busy).is_some());
        assert!(
            hub.unreconciled(&quiet).is_none(),
            "a channel that lost nothing was marked"
        );

        // Retries and an edit of one waiting message spend one entry, and
        // the create it was owed carries the newest copy.
        let hub = LiveHub::new();
        for _ in 0..10 {
            assert_eq!(
                hub.publish_reply_read(
                    &busy,
                    trace_classed(in_thread("102", "agent", "waiting", "weekly", false)),
                    None,
                    true,
                ),
                Published::Held
            );
        }
        assert_eq!(
            hub.publish_update_read(
                &busy,
                trace_classed(in_thread(
                    "102",
                    "agent",
                    "edited while held",
                    "weekly",
                    false
                )),
                None,
                true,
            ),
            Published::Held
        );
        let state = lock(&hub.held_publishes);
        assert_eq!(state.queue.len(), 1, "one message spent the bound often");
        let entry = &state.queue[0];
        assert_eq!(entry.live.kind, LiveKind::Create);
        assert_eq!(entry.live.message.content, "edited while held");
    }

    #[test]
    fn an_ordinary_tick_doesnt_clear_what_the_held_bound_let_go() {
        // `#3470`: `note_reconciled` used to clear the channel after any
        // later live read that ended well, though the cursor and Slack's
        // thread places had already moved past what the queue dropped, and
        // a relist reads the newest page and recently active threads alone.
        // The mark stands for this process's life and says so.
        let hub = LiveHub::new();
        let channel = ChannelId("1111".to_owned());
        for n in 0..=HELD_PUBLISH_MEMORY {
            assert_eq!(
                hub.publish_reply_read(
                    &channel,
                    trace_classed(in_thread(
                        &(1_000 + n).to_string(),
                        "agent",
                        "thinking",
                        "trace",
                        false,
                    )),
                    None,
                    true,
                ),
                Published::Held
            );
        }
        let mark = hub.unreconciled(&channel).expect("the bound marked it");
        assert!(mark.held_dropped);
        assert!(
            mark.why.contains("until this server restarts"),
            "the mark doesn't state its own expiry: {}",
            mark.why
        );
        hub.note_relisted(&channel, mark.noted_ms + 1);
        hub.note_reconciled(&channel, mark.noted_ms + 2);
        hub.forget_seeded(&channel);
        assert_eq!(
            hub.unreconciled(&channel).map(|mark| mark.why),
            Some(mark.why),
            "an ordinary read presented the channel as complete again"
        );
        // The hot walk that may refill the copy was asked for, even though
        // nothing reports its completion here.
        assert!(hub.take_rewalk_requests().contains(&channel));
    }

    #[tokio::test]
    async fn threads_egress_asks_the_hub_about_a_thread_it_doesnt_know_yet() {
        // `#3470`: threads egress taught the hub only for threads the view
        // already knew were system, where older and labels ask
        // unconditionally. With no store — a queued cache offer taken to
        // its limit — a title root and its answer in the hub and a neutral,
        // rootless summary went to a hidden subscriber whole.
        let (mut state, _fake, _store) = crate::testing::state_with_store();
        state.store = std::sync::Arc::new(crate::store::disabled::DisabledStore);
        let channel = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
        let title = crate::system_threads::glossary_definition_title("2026-12-21");
        state
            .live
            .publish(&channel, in_thread("100", "bot", &title, "weekly", true));
        state.live.publish_reply(
            &channel,
            in_thread("102", "agent", "the definition answer", "weekly", false),
        );
        let summary = |id: &str, title: &str| crate::threads::ThreadSummary {
            class: None,
            system: None,
            id: id.to_owned(),
            root: None,
            title: title.to_owned(),
            reply_count: Some(1),
            reply_count_exact: true,
            updated_at: "2026-12-21T12:00:00Z".to_owned(),
            display_name: None,
            summary: None,
            hue: None,
            unread_count: Some(3),
            unread_exact: true,
            last_reply_at: None,
            last_reply_author: None,
            last_reply_author_id: None,
            last_reply_excerpt: Some("excerpt of the answer".to_owned()),
            participants: Vec::new(),
            participants_more: 0,
            pinned: None,
            root_done: None,
            replies_done: None,
            binding: None,
        };
        let event = crate::contract::LiveThreadsEvent {
            channel_id: channel.clone(),
            threads: vec![summary("weekly", "Weekly"), summary("ordinary", "Ordinary")],
            next_before: Some("way-back".to_owned()),
            has_more: true,
            observed_ms: 7,
        };
        let hidden = threads_for_subscriber(&state, event.clone(), false, Writes::Store)
            .await
            .expect("no store still answers");
        assert_eq!(
            hidden
                .threads
                .iter()
                .map(|thread| thread.id.as_str())
                .collect::<Vec<_>>(),
            ["ordinary"],
            "a hub-only weekly summary reached a hidden subscriber"
        );
        let shown = threads_for_subscriber(&state, event, true, Writes::Store)
            .await
            .expect("no store still answers");
        assert!(
            shown
                .threads
                .iter()
                .any(|thread| thread.id == "weekly" && thread.system.is_some()),
            "the shown summary lost its mark: {:?}",
            shown.threads
        );
    }

    #[tokio::test]
    async fn egress_hides_system_shows_it_marked_and_surfaces_the_owners_reply_inline() {
        use crate::store::StateStore as _;

        let text = crate::testing::config_toml() + "\n[owner]\nuser_ids = [\"U0OWNER\"]\n";
        let (state, _fake, store) = crate::testing::state_with_store_from_toml(&text);
        let channel = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
        let title = crate::system_threads::glossary_definition_title("2026-12-21");
        let mut suppressed = SuppressedSystem::default();

        // The root derives and records its own class here, so a reply that
        // follows is known by its thread alone.
        let mut root = live_of(in_thread("100", "bot", &title, "weekly", true));
        assert_eq!(
            stream_egress(
                &state,
                &channel,
                &mut root,
                false,
                Writes::Store,
                &mut suppressed
            )
            .await,
            Egress::Suppress
        );
        assert!(
            store
                .system_thread(&channel, "weekly")
                .await
                .expect("reads")
                .is_some(),
            "a title learned at egress wasn't recorded"
        );
        let mut answer = live_of(in_thread("102", "agent", "Working…", "weekly", false));
        answer.message.noise = true;
        assert_eq!(
            stream_egress(
                &state,
                &channel,
                &mut answer,
                false,
                Writes::Store,
                &mut suppressed
            )
            .await,
            Egress::Suppress
        );
        assert_eq!(
            stream_egress(
                &state,
                &channel,
                &mut answer,
                true,
                Writes::Store,
                &mut suppressed
            )
            .await,
            Egress::Emit,
            "a subscriber who asked for system didn't get it"
        );
        assert!(
            answer
                .message
                .thread
                .as_ref()
                .is_some_and(|thread| thread.system.is_some()),
            "a shown envelope went out unmarked"
        );
        assert!(!answer.message.noise, "system traffic carried a noise mark");

        // A delete always goes out, hidden or not.
        let mut gone = live_of(in_thread("102", "agent", "", "weekly", false));
        gone.kind = LiveKind::Delete;
        assert_eq!(
            stream_egress(
                &state,
                &channel,
                &mut gone,
                false,
                Writes::Store,
                &mut suppressed
            )
            .await,
            Egress::Emit
        );

        // This server's own echo surfaces nothing, and the owner's reply
        // surfaces before suppression. The all-channels stream would answer
        // a suppressed reply with a bare cursor, so this ordering is the
        // whole reason the gate doesn't leave it to a background task.
        let mut echo = live_of(in_thread("103", "U0OWNER", "typed here", "weekly", false));
        echo.self_posted = true;
        assert_eq!(
            stream_egress(
                &state,
                &channel,
                &mut echo,
                false,
                Writes::Store,
                &mut suppressed
            )
            .await,
            Egress::Suppress,
            "an echo of this server's own post read the owner into the bot account"
        );
        let mut joined = live_of(in_thread("104", "U0OWNER", "thanks", "weekly", false));
        assert_eq!(
            stream_egress(
                &state,
                &channel,
                &mut joined,
                false,
                Writes::Store,
                &mut suppressed
            )
            .await,
            Egress::Reset,
            "a connection that suppressed the root and the answer sent the owner's reply alone"
        );
        assert!(
            joined
                .message
                .thread
                .as_ref()
                .is_some_and(|thread| thread.system.is_none()),
            "a surfaced thread is ordinary, stamp included"
        );
        assert!(
            store
                .system_thread(&channel, "weekly")
                .await
                .expect("reads")
                .is_some_and(|row| row.surfaced_ms.is_some()),
            "the surfacing didn't reach the store"
        );
        // A fresh connection, which is what that reset earns, gets the
        // answer as ordinary work with the flag off.
        let mut suppressed = SuppressedSystem::default();
        assert_eq!(
            stream_egress(
                &state,
                &channel,
                &mut answer,
                false,
                Writes::Store,
                &mut suppressed
            )
            .await,
            Egress::Emit
        );
    }

    #[tokio::test]
    async fn egress_ends_the_stream_rather_than_guessing_when_the_store_cant_say() {
        let (state, _fake, store) = crate::testing::state_with_store();
        let channel = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
        store.fail_next("the store is gone");
        let mut ordinary = live_of(in_thread("100", "ada", "hello", "t1", true));
        let mut suppressed = SuppressedSystem::default();
        assert_eq!(
            stream_egress(
                &state,
                &channel,
                &mut ordinary,
                false,
                Writes::Store,
                &mut suppressed
            )
            .await,
            Egress::Reset,
            "an unclassable message was emitted or suppressed on a guess"
        );
    }

    #[tokio::test]
    async fn a_landed_thread_list_drops_transcripts_and_hidden_system_but_keeps_its_way_back() {
        // The weekly summary carries no stamp at all: its fixed title is
        // what classes it here, since nothing in this slice records an
        // own record and a publish-time stamp is exactly what goes stale.
        let (state, _fake) = crate::testing::state();
        let summary = |id: &str| crate::threads::ThreadSummary {
            class: None,
            system: None,
            id: id.to_owned(),
            root: None,
            title: id.to_owned(),
            reply_count: Some(1),
            reply_count_exact: true,
            updated_at: "2026-12-21T12:00:00Z".to_owned(),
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
        };
        let mut weekly = summary("weekly");
        weekly.title = crate::system_threads::glossary_definition_title("2026-12-21");
        let mut traced = summary("trace");
        traced.class = Some(crate::transcripts::ThreadClass {
            agent: "liaison".to_owned(),
            team: None,
            day: "2026-12-21".to_owned(),
            source: crate::transcripts::ClassSource::Metadata,
        });
        let event = crate::contract::LiveThreadsEvent {
            channel_id: ChannelId(crate::testing::WRITE_CHANNEL.to_owned()),
            threads: vec![summary("ordinary"), weekly, traced],
            next_before: Some("cursor".to_owned()),
            has_more: true,
            observed_ms: 7,
        };
        let ids = |event: &crate::contract::LiveThreadsEvent| -> Vec<String> {
            event.threads.iter().map(|t| t.id.clone()).collect()
        };
        let hidden = threads_for_subscriber(&state, event.clone(), false, Writes::Store)
            .await
            .expect("the store answers");
        assert_eq!(ids(&hidden), ["ordinary"]);
        assert_eq!(hidden.next_before.as_deref(), Some("cursor"));
        assert!(hidden.has_more);
        let shown = threads_for_subscriber(&state, event, true, Writes::Store)
            .await
            .expect("the store answers");
        assert_eq!(
            ids(&shown),
            ["ordinary", "weekly"],
            "a transcript rode along with shown system traffic"
        );
    }

    #[test]
    fn joined_threads_cant_evict_a_real_surfacing_and_a_rows_instant_wins() {
        // `#3470`: the post hook notes every joined thread, so ordinary
        // traffic needs a bound of its own, and the instant timed marks
        // know is the row's rather than the guess that preceded it.
        let hub = LiveHub::new();
        let channel = ChannelId("1111".to_owned());
        hub.note_surfaced(&channel, "weekly", 1_000);
        for at in 0..(SURFACED_MEMORY + 10) {
            hub.note_joined(&channel, &format!("ordinary-{at}"), 2_000);
        }
        assert!(
            hub.surfaced_in_process(&channel)
                .contains(&("weekly".to_owned(), 1_000)),
            "ordinary joined threads evicted a real surfacing"
        );

        // The first joined note stands, and a real surfacing then wins.
        hub.note_joined(&channel, "forum", 3_000);
        hub.note_joined(&channel, "forum", 9_000);
        assert!(
            hub.surfaced_in_process(&channel)
                .contains(&("forum".to_owned(), 3_000)),
            "a later post moved when the owner joined"
        );
        hub.note_surfaced(&channel, "forum", 3_500);
        hub.note_surfaced(&channel, "forum", 3_700);
        assert!(
            hub.surfaced_in_process(&channel)
                .contains(&("forum".to_owned(), 3_700)),
            "a row's instant didn't stand over the note before it"
        );
    }

    #[test]
    fn a_classification_stamp_isnt_a_newer_sighting_of_a_correction() {
        // `#3470`: corrections arrive stamped now, while the held window
        // may hold the raw copy a poller put there. Reading that stamp as
        // somebody else's edit would drop corrections that used to land.
        let hub = LiveHub::new();
        let channel = ChannelId("1111".to_owned());
        let before = in_thread("100", "ada", "before", "weekly", false);
        let after = in_thread("100", "ada", "after", "weekly", false);
        hub.publish(&channel, before.clone());
        hub.publish_update(&channel, after.clone());
        let mut correction = after;
        correction.thread.as_mut().expect("a thread").system =
            Some(crate::system_threads::SystemThread {
                kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                source: crate::system_threads::SOURCE_TITLE.to_owned(),
            });
        hub.publish_correction(&channel, LiveKind::Update, correction, &before);
        let tail = hub.subscribe(&channel, None).replay;
        assert_eq!(tail.len(), 3, "the stamped correction read as overtaken");
    }

    fn fake_with(channel: &ChannelId) -> Arc<FakeDiscord> {
        let fake = Arc::new(FakeDiscord::new());
        fake.register_channel(channel);
        fake
    }

    #[test]
    fn change_hints_coalesce_only_within_their_provider_partition() {
        let hub = LiveHub::new();
        let channel = ChannelId("1111".to_owned());
        let other = ChannelId("2222".to_owned());

        assert!(hub.queue_hint(Some("slack"), &channel));
        assert!(!hub.queue_hint(Some("slack"), &channel));
        assert!(hub.queue_hint(Some("other"), &channel));
        assert!(hub.queue_hint(None, &other));

        assert_eq!(
            hub.take_hints(Some("slack")),
            BTreeSet::from([channel.clone()])
        );
        assert!(hub.take_hints(Some("slack")).is_empty());
        assert_eq!(hub.take_hints(Some("other")), BTreeSet::from([channel]));
        assert_eq!(hub.take_hints(None), BTreeSet::from([other]));
    }

    #[tokio::test(start_paused = true)]
    async fn an_expired_reconciliation_deadline_wins_over_a_pending_hint() {
        let hub = LiveHub::new();
        let channel = ChannelId("1111".to_owned());
        let mut generation = hub.subscribe_hints();
        assert!(hub.queue_hint(None, &channel));

        assert!(
            wait_for_hints(&hub, None, &mut generation, tokio::time::Instant::now())
                .await
                .is_none(),
            "a ready hint won after the full reconciliation deadline was already due"
        );
        assert_eq!(
            hub.take_hints(None),
            BTreeSet::from([channel]),
            "the deadline path should leave the hint for the full pass to consume"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn sustained_hints_cannot_bypass_the_polling_rate_floor() {
        let interval = Duration::from_secs(3_600);
        let channel = ChannelId("1111".to_owned());
        let fake = fake_with(&channel);
        let hub = Arc::new(LiveHub::new());
        let task_fake = Arc::clone(&fake);
        let task_hub = Arc::clone(&hub);
        let task_channel = channel.clone();
        let poller = tokio::spawn(async move {
            let mut cursors = BTreeMap::new();
            poll_loop_with_channels(
                task_fake.as_ref(),
                task_hub.as_ref(),
                || vec![task_channel.clone()],
                &mut cursors,
                LoopConfig {
                    limit: 50,
                    interval,
                    ticks: Some(3),
                    hints: Some((task_hub.as_ref(), None)),
                    app: None,
                },
            )
            .await;
        });

        while fake.fetch_count() < 1 {
            tokio::task::yield_now().await;
        }
        tokio::task::yield_now().await;
        assert!(hub.queue_hint(None, &channel));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(HINT_COALESCE_MILLIS)).await;
        while fake.fetch_count() < 2 {
            tokio::task::yield_now().await;
        }
        let first_hint_read = tokio::time::Instant::now();
        tokio::task::yield_now().await;

        assert!(hub.queue_hint(None, &channel));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(HINT_COALESCE_MILLIS)).await;
        let just_before_floor =
            first_hint_read + Duration::from_secs(MIN_POLL_SECONDS) - Duration::from_millis(1);
        tokio::time::advance(
            just_before_floor.saturating_duration_since(tokio::time::Instant::now()),
        )
        .await;
        tokio::task::yield_now().await;
        assert_eq!(
            fake.fetch_count(),
            2,
            "a sustained hint stream bypassed the configured polling rate floor"
        );
        tokio::time::advance(Duration::from_millis(1)).await;
        poller.await.expect("poll task");
        assert_eq!(fake.fetch_count(), 3, "the deferred hint was never read");
    }

    #[tokio::test(start_paused = true)]
    async fn a_hint_cannot_shorten_failure_backoff() {
        let interval = Duration::from_secs(10);
        let channel = ChannelId("1111".to_owned());
        // An unregistered channel fails every authoritative read.
        let fake = Arc::new(FakeDiscord::new());
        let hub = Arc::new(LiveHub::new());
        let task_fake = Arc::clone(&fake);
        let task_hub = Arc::clone(&hub);
        let task_channel = channel.clone();
        let poller = tokio::spawn(async move {
            let mut cursors = BTreeMap::new();
            poll_loop_with_channels(
                task_fake.as_ref(),
                task_hub.as_ref(),
                || vec![task_channel.clone()],
                &mut cursors,
                LoopConfig {
                    limit: 50,
                    interval,
                    ticks: Some(2),
                    hints: Some((task_hub.as_ref(), None)),
                    app: None,
                },
            )
            .await;
        });

        while fake.fetch_count() < 1 {
            tokio::task::yield_now().await;
        }
        tokio::task::yield_now().await;
        assert!(hub.queue_hint(None, &channel));
        tokio::time::advance(Duration::from_secs(19)).await;
        tokio::task::yield_now().await;
        assert_eq!(
            fake.fetch_count(),
            1,
            "a hint retried a failing provider before its doubled backoff elapsed"
        );
        tokio::time::advance(Duration::from_secs(1)).await;
        poller.await.expect("poll task");
        assert_eq!(fake.fetch_count(), 2, "the provider was not retried");
    }

    #[tokio::test(start_paused = true)]
    async fn steady_hints_cannot_starve_periodic_reconciliation() {
        let interval = Duration::from_secs(10);
        let noisy = ChannelId("1111".to_owned());
        let quiet = ChannelId("2222".to_owned());
        let fake = Arc::new(FakeDiscord::new());
        fake.register_channel(&noisy);
        fake.register_channel(&quiet);
        let hub = Arc::new(LiveHub::new());
        let task_fake = Arc::clone(&fake);
        let task_hub = Arc::clone(&hub);
        let task_noisy = noisy.clone();
        let task_quiet = quiet.clone();
        let poller = tokio::spawn(async move {
            let mut cursors = BTreeMap::new();
            poll_loop_with_channels(
                task_fake.as_ref(),
                task_hub.as_ref(),
                || vec![task_noisy.clone(), task_quiet.clone()],
                &mut cursors,
                LoopConfig {
                    limit: 50,
                    interval,
                    ticks: Some(3),
                    hints: Some((task_hub.as_ref(), None)),
                    app: None,
                },
            )
            .await;
        });

        while fake.fetch_count() < 2 {
            tokio::task::yield_now().await;
        }
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(9)).await;
        assert!(hub.queue_hint(None, &noisy));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(HINT_COALESCE_MILLIS)).await;
        while fake.fetch_count() < 3 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            fake.fetch_count(),
            3,
            "the hint should read only its noisy channel"
        );
        tokio::task::yield_now().await;

        // The original reconciliation deadline is still ten seconds after the startup pass,
        // not ten seconds after the hinted pass at 9.1 seconds. It must read BOTH channels now.
        tokio::time::advance(Duration::from_millis(900)).await;
        for _ in 0..100 {
            if poller.is_finished() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            poller.is_finished(),
            "the hint moved the reconciliation deadline and starved the quiet channel"
        );
        poller.await.expect("poll task");
        assert_eq!(
            fake.fetch_count(),
            5,
            "the full pass did not read both channels"
        );
    }

    #[tokio::test]
    async fn the_first_tick_seeds_the_cursor_and_publishes_nothing() {
        let channel = ChannelId("1111".to_owned());
        let fake = fake_with(&channel);
        fake.seed(&channel, "codex", "said before anyone was listening");
        fake.seed(&channel, "codex", "and this too");
        let hub = hub_for(&channel);
        let mut cursor = None;

        let tick = poll_once(fake.as_ref(), &hub, &channel, 50, &mut cursor)
            .await
            .expect("poll");

        assert_eq!(
            tick.published, 0,
            "the first tick must publish nothing: existing history is not news"
        );
        assert!(cursor.is_some(), "the first tick must SEED the cursor");
        let subscription = hub.subscribe(&channel, None);
        assert!(
            subscription.replay.is_empty(),
            "a page attaching after the first tick must not be shown existing history as new"
        );
    }

    #[tokio::test]
    async fn a_message_seeded_between_ticks_is_published_exactly_once() {
        let channel = ChannelId("1111".to_owned());
        let fake = fake_with(&channel);
        fake.seed(&channel, "codex", "old");
        let hub = hub_for(&channel);
        let mut cursor = None;
        poll_once(fake.as_ref(), &hub, &channel, 50, &mut cursor)
            .await
            .expect("seed tick");

        fake.seed(&channel, "codex", "arrived");
        assert_eq!(
            poll_once(fake.as_ref(), &hub, &channel, 50, &mut cursor)
                .await
                .expect("poll")
                .published,
            1
        );
        assert_eq!(
            poll_once(fake.as_ref(), &hub, &channel, 50, &mut cursor)
                .await
                .expect("poll")
                .published,
            0,
            "a second tick with nothing new must publish nothing"
        );

        let subscription = hub.subscribe(&channel, None);
        assert_eq!(subscription.replay.len(), 1);
        assert_eq!(subscription.replay[0].message.content, "arrived");
    }

    #[tokio::test]
    async fn a_lower_snowflake_is_never_republished() {
        // The trap the cursor exists for: ordering must be NUMERIC. These two ids differ in
        // LENGTH, so the newer one is lexically SMALLER — a cursor comparison written on strings
        // publishes the old message forever and never publishes the new one.
        let channel = ChannelId("1111".to_owned());
        let fake = fake_with(&channel);
        let hub = hub_for(&channel);
        let older = fake.seed_at(&channel, "codex", "older", 1_420_070_400_001);
        let newer = fake.seed_at(&channel, "codex", "newer", 1_420_070_400_003);
        assert!(
            newer.as_str() < older.as_str() && newer.numeric() > older.numeric(),
            "this fixture is only a trap if the newer id is lexically smaller: {older} vs {newer}"
        );
        let mut cursor = older.numeric();

        let tick = poll_once(fake.as_ref(), &hub, &channel, 50, &mut cursor)
            .await
            .expect("poll");

        assert_eq!(
            tick.published, 1,
            "only the numerically newer message is new"
        );
        let subscription = hub.subscribe(&channel, None);
        assert_eq!(subscription.replay.len(), 1);
        assert_eq!(subscription.replay[0].message.content, "newer");
        assert_eq!(cursor, newer.numeric());
    }

    #[tokio::test]
    async fn a_failed_fetch_leaves_the_cursor_where_it_was() {
        let channel = ChannelId("1111".to_owned());
        let fake = fake_with(&channel);
        fake.seed(&channel, "codex", "old");
        let hub = hub_for(&channel);
        let mut cursor = None;
        poll_once(fake.as_ref(), &hub, &channel, 50, &mut cursor)
            .await
            .expect("seed tick");
        let seeded = cursor;

        fake.seed(&channel, "codex", "arrived while Discord was down");
        fake.fail_next("network down");
        assert!(poll_once(fake.as_ref(), &hub, &channel, 50, &mut cursor)
            .await
            .is_err());
        assert_eq!(cursor, seeded, "a failure must not advance the cursor");

        assert_eq!(
            poll_once(fake.as_ref(), &hub, &channel, 50, &mut cursor)
                .await
                .expect("recovered")
                .published,
            1,
            "what arrived during the failure must be published once it recovers, not skipped"
        );
    }

    #[tokio::test]
    async fn the_loop_survives_a_failure_and_keeps_polling() {
        let channel = ChannelId("1111".to_owned());
        let fake = fake_with(&channel);
        let hub = hub_for(&channel);
        fake.seed(&channel, "codex", "old");
        let mut receiver = hub.subscribe(&channel, None).receiver;
        let mut cursors = BTreeMap::new();
        let interval = Duration::from_millis(0);
        let channels = std::slice::from_ref(&channel);

        // One tick to seed the cursor.
        poll_loop(
            fake.as_ref(),
            &hub,
            channels,
            50,
            interval,
            &mut cursors,
            Some(1),
        )
        .await;
        let fetches_after_seed = fake.fetch_count();

        // Now something arrives WHILE Discord is failing, and the loop takes two more ticks: the
        // first fails, the second must still happen and must still publish. A loop that returned
        // on the error would leave the message undelivered forever.
        fake.seed(&channel, "codex", "after recovery");
        fake.fail_next("network down");
        poll_loop(
            fake.as_ref(),
            &hub,
            channels,
            50,
            interval,
            &mut cursors,
            Some(2),
        )
        .await;

        // Three fetches: the failed read, the recovered read, and that tick's reaction refresh
        // (`#378 live-reactions`) — this channel is watched (the receiver above), so it pays one.
        assert_eq!(
            fake.fetch_count() - fetches_after_seed,
            3,
            "the loop stopped fetching after the failure"
        );
        let got = receiver
            .try_recv()
            .expect("the message that arrived during the failure was never published");
        assert_eq!(got.message.content, "after recovery");
        assert!(
            receiver.try_recv().is_err(),
            "and it must be published ONCE, not once per tick"
        );
    }

    #[tokio::test]
    async fn removing_a_channel_discards_its_cursor_before_it_is_added_again() {
        let (state, fake) = crate::testing::state();
        let channel = ChannelId("3333333333333333333".to_owned());
        fake.seed(&channel, "codex", "present before the first poll");
        state
            .added_channels
            .write()
            .expect("added-channel allowlist")
            .push(crate::store::AddedChannel {
                channel: channel.clone(),
                label: "temporary".to_owned(),
                writable: false,
                registration_provider: None,
                added_at_ms: 1,
            });
        let mut cursors = BTreeMap::new();
        poll_state_loop(
            &state,
            None,
            state.chat.as_ref(),
            50,
            Duration::ZERO,
            &mut cursors,
            Some(1),
        )
        .await;
        assert!(
            cursors.contains_key(&channel),
            "the channel was never polled"
        );

        state
            .added_channels
            .write()
            .expect("added-channel allowlist")
            .clear();
        poll_state_loop(
            &state,
            None,
            state.chat.as_ref(),
            50,
            Duration::ZERO,
            &mut cursors,
            Some(1),
        )
        .await;
        assert!(
            !cursors.contains_key(&channel),
            "a removed channel kept its cursor"
        );

        fake.seed(&channel, "codex", "arrived while removed");
        state
            .added_channels
            .write()
            .expect("added-channel allowlist")
            .push(crate::store::AddedChannel {
                channel: channel.clone(),
                label: "temporary again".to_owned(),
                writable: false,
                registration_provider: None,
                added_at_ms: 2,
            });
        poll_state_loop(
            &state,
            None,
            state.chat.as_ref(),
            50,
            Duration::ZERO,
            &mut cursors,
            Some(1),
        )
        .await;
        assert!(
            state.live.subscribe(&channel, None).replay.is_empty(),
            "re-adding a channel published messages from while it was removed"
        );
    }

    #[tokio::test]
    async fn a_configured_channel_the_owner_hid_is_not_polled() {
        // `#199 removable-config-channels`. Hidden means off the list everywhere, and a poller
        // that kept reading the channel would still be spending the shared rate limit on it and
        // publishing to anyone who had a stream open.
        let (state, fake) = crate::testing::state();
        let hidden = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
        fake.seed(&hidden, "codex", "present before the first poll");
        state
            .hidden_channels
            .write()
            .expect("hidden-channel list")
            .insert(hidden.clone());
        let mut cursors = BTreeMap::new();
        poll_state_loop(
            &state,
            None,
            state.chat.as_ref(),
            50,
            Duration::ZERO,
            &mut cursors,
            Some(1),
        )
        .await;
        assert!(
            !cursors.contains_key(&hidden),
            "a hidden configured channel was polled"
        );
        assert!(
            cursors.contains_key(&ChannelId(crate::testing::READ_CHANNEL.to_owned())),
            "the channel still on the list was not polled"
        );
    }

    /// Run `ticks` ticks of the loop against `channel` and answer how long the loop WAITED.
    ///
    /// The clock is paused by the caller, so this is exact rather than approximate: tokio advances
    /// virtual time to the next timer deadline whenever everything is idle, and nothing here is
    /// idle for any other reason.
    async fn elapsed_over(
        fake: &FakeDiscord,
        hub: &LiveHub,
        channel: &ChannelId,
        interval: Duration,
        ticks: u32,
    ) -> Duration {
        let mut cursors = BTreeMap::new();
        let started = tokio::time::Instant::now();
        poll_loop(
            fake,
            hub,
            std::slice::from_ref(channel),
            50,
            interval,
            &mut cursors,
            Some(ticks),
        )
        .await;
        started.elapsed()
    }

    #[tokio::test(start_paused = true)]
    async fn a_failing_channel_really_backs_off_and_a_healthy_one_is_not_slowed_down() {
        // THE HEADLINE SAFETY CLAIM OF `#44 live-push`, and the one that had no test: the module
        // doc, the README and the commit body all say a failing channel backs off rather than
        // hammering a rate limit this server does not handle. Deleting the single line in
        // `poll_loop` that applies `backoff` changed NOTHING else in this suite — the loop still
        // fetched, still published, still recovered, still logged. So the assertion has to be
        // about the one observable that changes: how long the loop actually waited.
        let interval = Duration::from_secs(10);

        let healthy = ChannelId("1111".to_owned());
        let good = fake_with(&healthy);
        let hub = LiveHub::new();
        let quiet = elapsed_over(good.as_ref(), &hub, &healthy, interval, 3).await;
        assert_eq!(
            quiet,
            interval * 2,
            "three ticks of a healthy channel are two ordinary sleeps and nothing else"
        );

        // Never registered, so every fetch answers Discord's own 404 — a channel that keeps
        // failing rather than one that fails once.
        let broken = ChannelId("2222".to_owned());
        let bad = Arc::new(FakeDiscord::new());
        let noisy = elapsed_over(bad.as_ref(), &hub, &broken, interval, 3).await;

        // 20s after the first failure and 40s after the second: doubling, as `backoff` says.
        assert_eq!(
            noisy,
            Duration::from_secs(60),
            "a channel that keeps failing must be retried FURTHER apart each time; polling on the \
             ordinary interval through an outage is the request storm the interval floor and this \
             backoff exist together to prevent"
        );
        assert!(
            noisy > quiet,
            "a failing channel waited no longer than a healthy one: the backoff is not applied"
        );
        assert!(
            bad.fetch_count() >= 3,
            "and it must still be RETRIED — backing off is not giving up"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_rate_limit_the_client_could_not_clear_slows_this_loop_by_what_discord_asked_for() {
        // The seam that keeps this loop's backoff and the client's `Retry-After` from being two
        // rival notions of "slow down". The client waits out what it can afford; what arrives
        // here is a limit it could NOT clear, still carrying Discord's outstanding request. This
        // loop comes back one second after that (`#3215 delivery-latency`) — not its own doubling,
        // which says 20s after one failure and is less than Discord asked for here, and far more
        // than a short limit asks for.
        //
        // Coming back early is not merely impolite. The client refuses to SEND before the window
        // opens, so an early tick does not become a request; it becomes a tick that accomplishes
        // nothing and fails again, and the channel stays dark until some later tick happens to
        // land after the window. Waiting the time Discord actually named is what makes the very
        // next tick the one that recovers.
        let interval = Duration::from_secs(10);
        assert_eq!(
            backoff(interval, 1, interval * MAX_BACKOFF_INTERVALS),
            Duration::from_secs(20),
            "the doubling backoff alone would come back well before Discord is ready"
        );

        let channel = ChannelId("3333".to_owned());
        // One attempt and almost no waiting budget, so the 429 surfaces here with its wait intact
        // rather than being slept out inside the client. This is the shape of a real long limit:
        // longer than any one caller should be held for.
        let fake = Arc::new(FakeDiscord::with_retry_policy(
            crate::discord::ratelimit::RetryPolicy {
                max_attempts: 1,
                max_total_wait: Duration::from_secs(1),
            },
        ));
        fake.register_channel(&channel);
        fake.seed(&channel, "codex", "said before anyone was listening");
        fake.rate_limit_next(1, Duration::from_secs(45), false);

        let hub = LiveHub::new();
        let elapsed = elapsed_over(fake.as_ref(), &hub, &channel, interval, 2).await;
        assert_eq!(
            elapsed,
            Duration::from_secs(46),
            "the loop came back before Discord said it could: the two waits are fighting rather \
             than nesting"
        );
        assert_eq!(
            fake.fetch_count(),
            2,
            "and the tick after the wait must actually READ — a loop that wakes early is held by \
             the client and recovers nothing"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_rate_limited_channel_waits_only_its_retry_after_while_the_rest_keep_polling() {
        // `#3215 delivery-latency`, the measured case in miniature: the provider asked one
        // channel for twelve seconds, twice, and the old loop-wide wait took the interval doubled
        // per failure over every channel. The clock is paused, so the schedule is exact whatever
        // the machine's load: full passes at 0/10/20/30s for the healthy channel, and the
        // limited one retried at 13s and 26s (each `Retry-After` plus one second), never at the
        // 20s/40s doubling, and read again by the full pass at 30s.
        let interval = Duration::from_secs(10);
        let limited = ChannelId("1111".to_owned());
        let healthy = ChannelId("2222".to_owned());
        let fake = Arc::new(FakeDiscord::with_retry_policy(
            crate::discord::ratelimit::RetryPolicy {
                max_attempts: 1,
                max_total_wait: Duration::from_secs(1),
            },
        ));
        fake.register_channel(&limited);
        fake.register_channel(&healthy);
        fake.rate_limit_channel_next(&limited, 2, Duration::from_secs(12));
        let hub = LiveHub::new();
        let mut cursors = BTreeMap::new();
        let started = tokio::time::Instant::now();
        // Six passes: full, full, retry, full, retry, full.
        poll_loop(
            fake.as_ref(),
            &hub,
            &[limited.clone(), healthy.clone()],
            50,
            interval,
            &mut cursors,
            Some(6),
        )
        .await;
        assert_eq!(
            started.elapsed(),
            Duration::from_secs(30),
            "a twelve-second limit stretched the loop past its ordinary cadence"
        );
        assert_eq!(
            fake.fetch_count_for(&healthy),
            4,
            "the healthy channel missed a periodic pass behind its neighbour's limit"
        );
        assert_eq!(
            fake.fetch_count_for(&limited),
            4,
            "the limited channel was not retried at each Retry-After and then read as usual"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_hint_for_a_healthy_channel_is_not_held_behind_a_failing_one() {
        // `#3215 delivery-latency`: hints used to be refused for the whole loop-wide backoff.
        let failing = ChannelId("1111".to_owned());
        let healthy = ChannelId("2222".to_owned());
        // Only the healthy channel is registered, so the other fails its read outright.
        let fake = fake_with(&healthy);
        let hub = Arc::new(LiveHub::new());
        let task_fake = Arc::clone(&fake);
        let task_hub = Arc::clone(&hub);
        let task_channels = [failing.clone(), healthy.clone()];
        let poller = tokio::spawn(async move {
            let mut cursors = BTreeMap::new();
            poll_loop_with_channels(
                task_fake.as_ref(),
                task_hub.as_ref(),
                || task_channels.to_vec(),
                &mut cursors,
                LoopConfig {
                    limit: 50,
                    interval: Duration::from_secs(3_600),
                    ticks: Some(2),
                    hints: Some((task_hub.as_ref(), None)),
                    app: None,
                },
            )
            .await;
        });
        while fake.fetch_count() < 2 {
            tokio::task::yield_now().await;
        }
        tokio::task::yield_now().await;
        assert!(hub.queue_hint(None, &healthy));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(HINT_COALESCE_MILLIS)).await;
        poller.await.expect("poll task");
        assert_eq!(fake.fetch_count_for(&healthy), 2, "the hint was not read");
        assert_eq!(
            fake.fetch_count_for(&failing),
            1,
            "the failing channel was retried before its own backoff"
        );
    }

    #[tokio::test]
    async fn a_burst_larger_than_one_page_is_published_in_full_rather_than_silently_dropped() {
        // The silent-loss bug this walk exists to rule out. Reading the most recent `limit`
        // messages and then moving the cursor to the newest of them drops everything in between
        // whenever a channel produces more than `limit` between two ticks: no gap event, no WARN,
        // and a page and an agent quietly missing lines while the README says nothing is skipped.
        let channel = ChannelId("1111".to_owned());
        let fake = fake_with(&channel);
        let hub = hub_for(&channel);
        let mut cursor = None;
        fake.seed(&channel, "codex", "before anyone was listening");
        poll_once(fake.as_ref(), &hub, &channel, 5, &mut cursor)
            .await
            .expect("seed tick");

        // Twelve messages, a page of five: two and a bit pages, well inside the tick ceiling.
        for n in 0..12 {
            fake.seed(&channel, "codex", &format!("burst {n}"));
        }
        let tick = poll_once(fake.as_ref(), &hub, &channel, 5, &mut cursor)
            .await
            .expect("poll");

        assert_eq!(
            tick.published, 12,
            "everything that arrived between two ticks must be published, not just the last page"
        );
        assert!(
            !tick.backlog,
            "twelve messages is not a backlog at four pages"
        );
        let replay = hub.subscribe(&channel, None).replay;
        assert_eq!(
            replay
                .iter()
                .map(|m| m.message.content.clone())
                .collect::<Vec<_>>(),
            (0..12).map(|n| format!("burst {n}")).collect::<Vec<_>>(),
            "and in order, oldest first, with none missing from the middle"
        );
        assert_eq!(
            poll_once(fake.as_ref(), &hub, &channel, 5, &mut cursor)
                .await
                .expect("poll")
                .published,
            0,
            "walking forward must not leave the cursor behind and republish the burst"
        );
    }

    #[tokio::test]
    async fn a_tick_stopped_by_its_page_ceiling_says_so_and_the_next_tick_continues() {
        // The honest bound. The walk is capped so that catching up cannot become a request storm,
        // and being capped has to be VISIBLE — otherwise "nothing is skipped" and "delivery is an
        // interval late" are the same silence.
        let channel = ChannelId("1111".to_owned());
        let fake = fake_with(&channel);
        let hub = hub_for(&channel);
        let mut cursor = None;
        poll_once(fake.as_ref(), &hub, &channel, 2, &mut cursor)
            .await
            .expect("seed tick");

        let ceiling = MAX_PAGES_PER_TICK * 2;
        for n in 0..(ceiling + 3) {
            fake.seed(&channel, "codex", &format!("m{n}"));
        }
        let first = poll_once(fake.as_ref(), &hub, &channel, 2, &mut cursor)
            .await
            .expect("poll");
        assert_eq!(first.published, ceiling, "the tick is bounded at {ceiling}");
        assert!(
            first.backlog,
            "a tick that stopped at its ceiling with more waiting must SAY it is behind"
        );

        let second = poll_once(fake.as_ref(), &hub, &channel, 2, &mut cursor)
            .await
            .expect("poll");
        assert_eq!(
            second.published, 3,
            "and the next tick continues from the cursor rather than skipping the remainder"
        );
        assert!(!second.backlog, "which is then no longer behind");
    }

    #[test]
    fn the_backoff_grows_and_then_stops_growing() {
        let interval = Duration::from_secs(10);
        let max = Duration::from_secs(160);
        assert_eq!(backoff(interval, 0, max), interval, "no failures, no delay");
        assert_eq!(backoff(interval, 1, max), Duration::from_secs(20));
        assert_eq!(backoff(interval, 2, max), Duration::from_secs(40));
        assert_eq!(
            backoff(interval, 30, max),
            max,
            "a channel that has been down all night must still be retried every {max:?}"
        );
    }

    #[test]
    fn the_replay_tail_is_bounded() {
        let channel = ChannelId("1111".to_owned());
        let hub = hub_for(&channel);
        for n in 0..(REPLAY_TAIL + 20) {
            hub.publish(&channel, message(&channel, 1_000 + n as u64, "spam"));
        }
        let subscription = hub.subscribe(&channel, None);
        assert_eq!(subscription.replay.len(), REPLAY_TAIL);
        assert_eq!(
            subscription.replay[0].message.id.as_str(),
            (1_000 + 20).to_string(),
            "the OLDEST entries are the ones dropped"
        );
    }

    #[test]
    fn adapter_retry_deduplication_is_bounded_and_evicts_oldest_first() {
        let channel = ChannelId("1111".to_owned());
        let hub = hub_for(&channel);
        for n in 0..=INGEST_DEDUPE_MEMORY {
            assert!(hub.publish_ingested(
                format!("event-{n}"),
                LiveKind::Create,
                false,
                &channel,
                message(&channel, n as u64 + 1, "m"),
            ));
        }
        assert!(
            hub.publish_ingested(
                "event-0".to_owned(),
                LiveKind::Create,
                false,
                &channel,
                message(&channel, 1, "retried after the window"),
            ),
            "the oldest id must eventually leave the bounded de-duplication window"
        );
        assert!(
            !hub.publish_ingested(
                format!("event-{INGEST_DEDUPE_MEMORY}"),
                LiveKind::Create,
                false,
                &channel,
                message(&channel, INGEST_DEDUPE_MEMORY as u64 + 1, "recent retry"),
            ),
            "a recent retry must still be suppressed"
        );
    }

    #[test]
    fn subscribing_after_an_id_replays_only_what_is_strictly_newer() {
        let channel = ChannelId("1111".to_owned());
        let hub = hub_for(&channel);
        for id in [10_u64, 20, 30] {
            hub.publish(&channel, message(&channel, id, "m"));
        }
        let subscription = hub.subscribe(&channel, Some(&MessageId("20".to_owned())));
        assert_eq!(
            subscription
                .replay
                .iter()
                .map(|m| m.message.id.as_str())
                .collect::<Vec<_>>(),
            vec!["30"],
            "the message the caller already has must not come back"
        );
    }

    #[test]
    fn a_published_copy_carries_its_version_for_readers() {
        // `#473 replication-c7-server-versions`.
        let channel = ChannelId("1111".to_owned());
        let hub = hub_for(&channel);
        let before = crate::store::now_ms();
        hub.publish(&channel, message(&channel, 10, "m"));
        let replay = hub.subscribe(&channel, None).replay;
        let observed = replay
            .last()
            .and_then(|live| live.message.observed_ms)
            .expect("a version");
        assert!(observed >= before);
    }

    #[test]
    fn any_cursor_missing_from_the_tail_forces_a_reset_instead_of_resuming_over_a_gap() {
        let channel = ChannelId("1111".to_owned());
        let hub = hub_for(&channel);
        hub.publish(&channel, message(&channel, 10, "m"));
        for missing in ["garbage", "9", "11"] {
            let subscription = hub.subscribe(&channel, Some(&MessageId(missing.to_owned())));
            assert!(
                subscription.replay.is_empty(),
                "missing cursor {missing:?} cannot identify a safe replay boundary"
            );
            assert!(
                subscription.reset_on_attach,
                "missing cursor {missing:?} must force an authoritative re-read"
            );
        }
    }

    #[test]
    fn an_evicted_numeric_cursor_resets_instead_of_replaying_a_partial_tail() {
        let channel = ChannelId("1111".to_owned());
        let hub = hub_for(&channel);
        for id in 1..=(REPLAY_TAIL as u64 + 1) {
            hub.publish(&channel, message(&channel, id, "m"));
        }

        let subscription = hub.subscribe(&channel, Some(&MessageId("1".to_owned())));
        assert!(subscription.replay.is_empty());
        assert!(
            subscription.reset_on_attach,
            "the numeric comparison cannot reveal the event evicted between the cursor and tail"
        );
    }

    #[test]
    fn one_channels_messages_never_reach_another_channels_subscriber() {
        // The hub is keyed by channel, and it has to STAY keyed: a single shared feed would
        // deliver a private channel's text to a page watching a different one, and every other
        // test here would still pass.
        let hub = LiveHub::new();
        let watched = ChannelId("1111".to_owned());
        let other = ChannelId("2222".to_owned());
        let mut receiver = hub.subscribe(&watched, None).receiver;
        hub.publish(&other, message(&other, 10, "somewhere else"));
        assert!(
            receiver.try_recv().is_err(),
            "a message published to another channel reached this subscriber"
        );
        assert!(
            hub.subscribe(&watched, None).replay.is_empty(),
            "and it must not be in this channel's replay tail either"
        );
    }

    #[test]
    fn a_message_this_server_posted_is_published_marked_as_such() {
        let channel = ChannelId("1111".to_owned());
        let hub = hub_for(&channel);
        hub.note_self_posted(&MessageId("10".to_owned()), None);
        hub.publish(&channel, message(&channel, 10, "our own reply"));
        hub.publish(&channel, message(&channel, 11, "somebody else"));
        let subscription = hub.subscribe(&channel, None);
        assert_eq!(
            subscription
                .replay
                .iter()
                .map(|m| m.self_posted)
                .collect::<Vec<_>>(),
            vec![true, false],
            "without this flag the agent hears its own reply and answers it"
        );
    }

    #[test]
    fn the_self_posted_memory_is_bounded_and_forgets_the_oldest_first() {
        let hub = LiveHub::new();
        for n in 0..(SELF_POSTED_MEMORY + 5) {
            hub.note_self_posted(&MessageId(n.to_string()), None);
        }
        assert!(!hub.is_self_posted(&MessageId("0".to_owned())));
        assert!(hub.is_self_posted(&MessageId((SELF_POSTED_MEMORY + 4).to_string())));
    }

    #[test]
    fn the_stream_of_every_channel_resumes_only_from_a_cursor_the_tail_still_covers() {
        // `#337 voice-relay-silent`. The boundaries of `subscribe_all`, every channel in one order.
        let hub = LiveHub::new();
        let one = ChannelId("1111".to_owned());
        let two = ChannelId("2222".to_owned());
        let fresh = hub.subscribe_all(None);
        assert_eq!(fresh.start, Some(0));
        assert!(fresh.replay.is_empty() && !fresh.reset_on_attach);
        let total = ALL_TAIL as u64 + 3;
        for n in 1..=total {
            let channel = if n % 2 == 0 { &one } else { &two };
            hub.publish(channel, message(channel, n, &format!("m{n}")));
        }
        let fresh = hub.subscribe_all(None);
        assert_eq!(
            fresh.start,
            Some(total),
            "a fresh attach starts at the newest event"
        );
        assert!(fresh.replay.is_empty(), "and replays none of the past");

        // The oldest event still held is `total - ALL_TAIL + 1`: a cursor just before it resumes.
        let oldest = total - ALL_TAIL as u64 + 1;
        let resumed = hub.subscribe_all(Some(&hub.all_cursor(oldest - 1)));
        assert!(!resumed.reset_on_attach);
        assert_eq!(resumed.start, None);
        assert_eq!(resumed.replay.len(), ALL_TAIL);
        assert_eq!(resumed.replay.first().map(|a| a.seq), Some(oldest));
        let channels: BTreeSet<_> = resumed.replay.iter().map(|a| a.channel.clone()).collect();
        assert_eq!(channels, BTreeSet::from([one.clone(), two.clone()]));
        // One before that, and its successor is gone: a gap, said as a reset.
        assert!(
            hub.subscribe_all(Some(&hub.all_cursor(oldest - 2)))
                .reset_on_attach
        );
        // The newest cursor resumes with nothing to replay; one past it is not this hub's to resume.
        let newest = hub.subscribe_all(Some(&hub.all_cursor(total)));
        assert!(!newest.reset_on_attach && newest.replay.is_empty());
        assert!(
            hub.subscribe_all(Some(&hub.all_cursor(total + 1)))
                .reset_on_attach
        );
        // Another process's cursor, or one that is not a cursor at all, is reset too.
        for foreign in ["0.1", "not a cursor", "", "."] {
            assert!(
                hub.subscribe_all(Some(foreign)).reset_on_attach,
                "{foreign:?}"
            );
        }
        assert_ne!(
            LiveHub::new().all_cursor(1),
            hub.all_cursor(1),
            "two hubs name their cursors apart"
        );
    }

    #[test]
    fn the_reaction_memory_tells_a_first_reaction_from_a_first_sight() {
        // `#378 live-reactions`. The owner's case is the FIRST reaction on a message already
        // read, and the removal of the last one: both must read as changes, while a message
        // never seen before is learned silently.
        let channel = ChannelId("1111".to_owned());
        let hub = LiveHub::new();
        let thumbs = |count: u32| {
            Some(vec![Reaction {
                emoji: "👍".to_owned(),
                custom: false,
                custom_id: None,
                count,
                owner_reacted: false,
            }])
        };
        // Never seen: learned, not announced, whatever it carries.
        let mut fresh = message(&channel, 9, "new");
        fresh.reactions = thumbs(1);
        assert!(!hub.reactions_changed(&channel, &mut fresh, true));
        // Seen with no answer, as every seeded message is: its first set is a change.
        let mut known = message(&channel, 5, "ship it");
        hub.note_reactions(&channel, &known);
        known.reactions = thumbs(1);
        assert!(hub.reactions_changed(&channel, &mut known.clone(), true));
        // The same set again is not.
        assert!(!hub.reactions_changed(&channel, &mut known.clone(), true));
        // A copy that cannot see reactions neither announces nor downgrades…
        let mut echo = message(&channel, 5, "ship it");
        hub.note_reactions(&channel, &echo);
        assert!(!hub.reactions_changed(&channel, &mut known.clone(), true));
        // …but a READ copy reporting nothing, from a read that reports reactions where they
        // exist, is the removal, stamped empty. From a read that cannot say, it is nothing.
        assert!(!hub.reactions_changed(&channel, &mut echo.clone(), false));
        assert!(hub.reactions_changed(&channel, &mut echo, true));
        assert_eq!(echo.reactions, Some(Vec::new()));
        assert!(!hub.reactions_changed(&channel, &mut echo.clone(), true));
    }

    /// A provider that reads replies apart, reports one reaction change on its live read, and
    /// fails every plain page: the burst-then-failure shape of `#378 live-reactions`.
    struct ApartStub {
        channel: ChannelId,
    }

    #[async_trait::async_trait]
    impl ChatClient for ApartStub {
        async fn identity(&self) -> Result<crate::chat::ChatIdentity, ChatError> {
            Err(ChatError::Refused("stub".to_owned()))
        }
        async fn fetch_page(
            &self,
            _channel: &ChannelId,
            _limit: u16,
            _before: Option<&MessageId>,
            _after: Option<&MessageId>,
        ) -> Result<Vec<Message>, ChatError> {
            Err(ChatError::Refused("page down".to_owned()))
        }
        async fn fetch_recent(
            &self,
            _channel: &ChannelId,
            _limit: u16,
        ) -> Result<Vec<Message>, ChatError> {
            Ok(vec![message(&self.channel, 5, "ship it")])
        }
        async fn post_message(
            &self,
            _channel: &ChannelId,
            _content: &str,
            _reply_to: Option<&MessageId>,
        ) -> Result<Message, ChatError> {
            Err(ChatError::Refused("stub".to_owned()))
        }
        fn polls_thread_replies(&self, _channel: &ChannelId) -> bool {
            true
        }
        async fn fetch_live(
            &self,
            _channel: &ChannelId,
            limit: u16,
            after: Option<&MessageId>,
        ) -> Result<LiveRead, ChatError> {
            let first = message(&self.channel, 5, "ship it");
            match after {
                None => Ok(LiveRead {
                    messages: vec![first],
                    ..LiveRead::default()
                }),
                Some(_) => {
                    let mut reacted = first.clone();
                    reacted.reactions = Some(vec![Reaction {
                        emoji: "👍".to_owned(),
                        custom: false,
                        custom_id: None,
                        count: 1,
                        owner_reacted: false,
                    }]);
                    Ok(LiveRead {
                        // A full page, so the tick walks on to the page that fails.
                        messages: (0..u64::from(limit))
                            .map(|i| message(&self.channel, 6 + i, "burst"))
                            .collect(),
                        changed: vec![reacted],
                        ..LiveRead::default()
                    })
                }
            }
        }
    }

    #[tokio::test]
    async fn a_page_failure_after_a_live_read_still_publishes_its_reaction_changes() {
        // `#378 live-reactions`. The provider advanced its own memory when it reported the
        // change, so a tick that then fails must not take the update down with it.
        let channel = ChannelId("1111".to_owned());
        let stub = ApartStub {
            channel: channel.clone(),
        };
        let hub = LiveHub::new();
        let mut receiver = hub.subscribe(&channel, None).receiver;
        let mut cursor = None;
        poll_once(&stub, &hub, &channel, 2, &mut cursor)
            .await
            .expect("the seed reads");
        let failed = poll_once(&stub, &hub, &channel, 2, &mut cursor).await;
        assert!(failed.is_err(), "the second page fails the tick");
        let mut kinds = Vec::new();
        while let Ok(live) = receiver.try_recv() {
            kinds.push((live.kind, live.message.id.as_str().to_owned()));
        }
        assert!(
            kinds.contains(&(LiveKind::Update, "5".to_owned())),
            "the reaction update went out before the error: {kinds:?}"
        );
    }

    fn message(channel: &ChannelId, id: u64, content: &str) -> Message {
        Message {
            system: None,
            edited_timestamp: None,
            thread: None,
            id: MessageId(id.to_string()),
            channel_id: channel.clone(),
            author: "codex".to_owned(),
            author_id: crate::model::UserId("7".to_owned()),
            author_is_bot: false,
            timestamp: "2026-08-20T10:00:00+00:00".to_owned(),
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
        }
    }
}
