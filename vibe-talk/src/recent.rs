//! Each channel's most recent window, held in memory, so a catch-up can answer inside a voice
//! agent's tool limit while the chat service is slow. `#210 voice-catchup-speed`.
//!
//! # Why this exists
//!
//! `recent_activity` read every listed channel from the chat service on every call. Behind an
//! adapter that runs one provider command at a time, three channels cost three reads in series —
//! about two seconds each — so a catch-up took five to nine seconds, and the one slow command that
//! stalls for a minute takes every tool down with it. The voice runtime gives a tool fifteen
//! seconds, and a call that runs past that is answered with nothing at all. More parallelism is
//! not available: the adapter's single slot is a resource limit, not an oversight.
//!
//! What the server can do on its own is not wait for the slowest read. It keeps the newest window
//! it has read of each channel, keeps that window current from the live feed, and answers a
//! catch-up from it at once, labelled with its age, with the read that brings it up to date
//! running behind the answer. A channel with no window here is answered from the message cache
//! when that holds it (`#649 voice-agent-tools`); only a channel held nowhere is waited for, by a
//! deadline.
//!
//! See also [`crate::read_ahead`], read-aloud's separate 30-second memory of fetched messages.
//!
//! # What is held, and for how long
//!
//! For each channel, the RAW messages of the newest successful read — any
//! [`crate::ops::messages`] read, from a tool or from the page, or a refresh started here — and
//! when that read began. Every create, edit and delete the [`crate::live::LiveHub`] publishes is
//! merged in — including those that arrive while a read of it is running, see below — so a window
//! read a minute ago and fed since is as current as the feed. The
//! spoken forms and the noise marks are NOT held: they are worked out again each time a window is
//! served, exactly as for a fresh read, so a held copy can never carry a stale classification.
//!
//! Memory only. Nothing here is written to disk, it is gone when the process restarts, and it is
//! bounded by the channel allowlist times one read's size and [`JOURNAL`] pushes: every path that
//! records or merges a window is already allowlist-gated. The storage purge empties it: see
//! [`RecentWindows::clear`] and "The purge" below.
//!
//! # One read per channel at a time
//!
//! A refresh is SINGLE-FLIGHT: while one channel is being read, a second caller waits on the same
//! read instead of queueing another behind it, and the read is a detached task, so it finishes —
//! and fills the window — even when the caller that started it has given up. That is what makes
//! the retry after an abandoned call cheap: the read it would have repeated has already landed.
//!
//! # Several channels in one read
//!
//! A catch-up or a warm-up refreshes every channel it needs with [`refresh_all`]. For a provider
//! that reads the newest messages of several channels natively (a bridge configured with
//! `recent_many_reads`, remote-ops-audit W13), every channel of that provider not already being
//! read is claimed, exactly as a refresh claims one, and all of them are ONE read of several
//! channels, holding one of that provider's permits. Each channel's window is kept as its own read
//! would have kept it, with its own mark. What that read does not answer for a channel — a channel
//! it left out or failed, or one it answered from a copy older than now (`as_of`) — is then read on
//! its own, as a refresh would have read it, so an older copy never stands in for the read this
//! server would have made. Every other provider's channels are refreshed one by one, as before.
//!
//! # A read does not undo what arrived while it ran
//!
//! A read takes seconds, and the provider's answer is a picture of the channel at some moment
//! inside them. A message created, edited or deleted after that moment reaches this server as a
//! push, and is merged into the window then held — and a read that landed afterwards and simply
//! replaced the window would throw the push away. The window would then be served as current, from
//! a read that had just finished, while missing exactly the newest change: a created message gone,
//! a deleted one back.
//!
//! So every push is also kept, numbered, in a short per-channel journal ([`JOURNAL`] deep), and
//! every read takes a [`ReadMark`] — the journal's number — before it asks the provider. When the
//! read lands, the pushes numbered after its mark are applied again on top of what it brought. That
//! is safe whether or not the provider's answer already had them: a delete stays deleted, an edit
//! sets the text it carried, and a created message the read already brought is left as the read
//! has it, since the read is at least as new as the creation.
//!
//! # The purge
//!
//! `DELETE /api/v1/storage` erases the store, and a held window and its journal are channel text
//! too, so the purge also calls [`RecentWindows::clear`], which drops every window, every journal
//! and every failure, and forgets every refresh running. That empties THIS copy. It is one of
//! several copies of channel text in memory, and the purge does not empty all of them: the live
//! stream's replay tail and read-aloud tickets, among others, outlive it. `purge_storage` in
//! `crate::http::api` lists what it leaves.
//!
//! A read already running when that happens must not put its result back when it lands: it read
//! the channel before the owner asked for this copy to go. A [`ReadMark`] therefore also carries
//! how many purges there had been when it was taken, and [`RecentWindows::record`] keeps nothing
//! from a read marked before the newest one. That is the cutoff `crate::read_ahead` keeps as a
//! floor instant, counted instead of timed, so a read marked in the same clock tick as a purge is
//! never mistaken for one marked after it. The next catch-up finds nothing held and reads every
//! channel again, as on a fresh start; it does not wait on a refresh begun before the purge.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;

use crate::cache::{FillGrant, ServerFill};
use crate::chat::ChatError;
use crate::live::{LiveKind, LiveMessage};
use crate::model::{ChannelId, Message};
use crate::state::AppState;

/// How long a catch-up waits for a channel this server holds NO copy of (neither here nor in the
/// message cache) while other channels can be answered at once. Measured catch-ups took five to
/// nine seconds against a fifteen-second tool limit; this leaves room for the speech model too.
///
/// A channel it holds a copy of is not waited for at all. `#649 voice-agent-tools`: the owner,
/// 2026-10-28, "I want that to be answered as quickly as possible from our vibe talk server cache
/// and certainly not require any upstream slack operations." Its read runs behind the answer, and
/// the answer says how old the copy is.
pub const ACTIVITY_DEADLINE: Duration = Duration::from_millis(2_500);

/// How long a catch-up waits when NO channel can be answered from a copy, before saying it could
/// not be read in time. Longer, because the alternative is an answer with nothing in it, and still
/// well inside the fifteen-second tool limit.
pub const COLD_DEADLINE: Duration = Duration::from_secs(8);

/// How old a window may be and still be served without reading the channel again, when a live
/// producer is feeding it: every change since the read has been merged in.
pub const REUSE_LIVE_FED: Duration = Duration::from_secs(60);

/// The same, when nothing feeds the window. Long enough that the read started when a call begins
/// is the one its first catch-up uses — measured at five to six seconds apart — and short enough
/// that a second catch-up in the same conversation reads again.
pub const REUSE_UNFED: Duration = Duration::from_secs(15);

/// How many refreshes read at once from each provider. Four, as the catch-up's fan-out always
/// was: enough that three channels cost one round trip against a provider that can take them,
/// few enough that a long channel list does not burst a provider's rate limit.
///
/// Per provider, not across the deployment (remote-ops-audit W12 `#287 bulk-reads`): the limit is
/// there for each provider's rate limit, and one provider's slow channels must not hold up
/// another's reads. A deployment with one provider reads exactly as it did.
pub const REFRESH_CONCURRENCY: usize = 4;

/// How far apart this server's clock and a provider's may be when a head's `unchanged_since` is
/// compared with the moment a held window was read: a change up to this long before the read
/// still sends the channel to be read again. remote-ops-audit W12 `#287 bulk-reads`; two minutes,
/// the margin `#208 persistent-cache` keeps for a moved head.
pub const HEAD_CLOCK_MARGIN: Duration = Duration::from_secs(120);

/// How long a catch-up or a warm-up waits for the heads of the channels it might keep, before
/// reading them as it would have without heads. A head read worth asking is answered from the
/// provider's memory; one that takes longer must not eat the catch-up's own deadline.
/// remote-ops-audit W12 `#287 bulk-reads`.
pub const HEADS_DEADLINE: Duration = Duration::from_secs(1);

/// How long a channel whose read the provider rate-limited is not read again for a catch-up, at
/// least: the provider's own `retry_after` when that is longer. `#649 voice-agent-tools`: on
/// 2026-10-28 a catch-up after a restart asked Slack for every channel's history and replies while
/// Slack was already refusing them, so each read spent its whole retry budget (28 s for one) and
/// the catch-up had nothing to show. A catch-up answers from this server's copy instead, and the
/// read waits until the provider will take it.
pub const RATE_LIMIT_BACKOFF: Duration = Duration::from_secs(30);

/// How many pushes each channel keeps, to apply again to a read that was running when they
/// arrived. The depth the live hub keeps for a page that attaches late, and far more than one
/// channel's pushes during one read: a read whose mark has fallen out of it does not replace a
/// held window at all. See the module documentation.
pub const JOURNAL: usize = crate::live::REPLAY_TAIL;

/// The five durations, gathered so a test can shorten them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    /// See [`ACTIVITY_DEADLINE`].
    pub deadline: Duration,
    /// See [`COLD_DEADLINE`].
    pub cold_deadline: Duration,
    /// See [`REUSE_LIVE_FED`].
    pub reuse_live_fed: Duration,
    /// See [`REUSE_UNFED`].
    pub reuse_unfed: Duration,
    /// See [`RATE_LIMIT_BACKOFF`]: the floor a failed refresh (rate-limited or
    /// otherwise transient) waits out before its retry (`#2280` S3), still under
    /// the provider's own `retry_after` when that is longer.
    pub retry_backoff: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            deadline: ACTIVITY_DEADLINE,
            cold_deadline: COLD_DEADLINE,
            reuse_live_fed: REUSE_LIVE_FED,
            reuse_unfed: REUSE_UNFED,
            retry_backoff: RATE_LIMIT_BACKOFF,
        }
    }
}

/// One channel's held window.
#[derive(Clone, Debug)]
pub struct Held {
    /// Raw messages, oldest first: never stamped, never noise-marked.
    pub messages: Vec<Message>,
    /// The size the read asked for.
    pub limit: u16,
    /// Whether `messages` is the whole channel: the read came back short, and nothing since has
    /// pushed the oldest message out.
    pub whole: bool,
    /// When the read that produced this window began. Its age is counted from here, because
    /// the window says nothing about the channel before that moment.
    ///
    /// Earlier than the read when the provider said its answer was complete only up to an earlier
    /// instant: then that instant. `#208 persistent-cache`; see [`RecentWindows::record_as_of`].
    pub read_started: Instant,
    /// When this server's read began, never moved back: what "this server read it N ago" counts
    /// from. The same as `read_started` unless the provider's `as_of` moved that back.
    pub read_began: Instant,
    /// When that read finished.
    pub read_finished: Instant,
    /// The provider's own `as_of`, RFC 3339, when it moved `read_started` back: what to say when
    /// the window is served. `None` when the provider said its answer was current.
    pub as_of: Option<String>,
}

impl Held {
    /// How old this window's picture of the channel is: since the read that produced it began, or
    /// since the provider's `as_of` when that is earlier. The window may know nothing of the
    /// channel after that moment. How long ago THIS SERVER read it counts from
    /// [`Held::read_began`].
    #[must_use]
    pub fn age(&self) -> Duration {
        self.read_started.elapsed()
    }

    /// How long ago that read finished: the age that decides whether to read again. A read that
    /// waited a minute for the provider's slot is not a minute stale when it lands.
    #[must_use]
    pub fn since_finished(&self) -> Duration {
        self.read_finished.elapsed()
    }
}

/// What this server knows about one channel right now.
#[derive(Debug, Default)]
pub struct Snapshot {
    /// The held window, if any read has succeeded.
    pub held: Option<Held>,
    /// Whether a refresh is running.
    pub refreshing: bool,
    /// Why the newest refresh failed, when it did and no read has succeeded since.
    pub failure: Option<ChatError>,
}

/// Where a read of one channel began: when, how many pushes that channel had had, and how many
/// purges there had been. Taken with [`RecentWindows::mark`] BEFORE the read asks the provider,
/// and handed back to [`RecentWindows::record`] with what it read, so the pushes that arrived
/// meanwhile are applied again rather than lost, and a purge that came meanwhile is not undone.
#[derive(Clone, Copy, Debug)]
pub struct ReadMark {
    started: Instant,
    pushes: u64,
    purges: u64,
}

impl ReadMark {
    /// When the read began.
    #[must_use]
    pub fn started(&self) -> Instant {
        self.started
    }
}

#[derive(Default)]
struct Slot {
    held: Option<Held>,
    /// The running refresh, and its number, so only that refresh can clear it.
    refreshing: Option<(u64, watch::Receiver<bool>)>,
    /// The newest refresh failure and when its read began. Cleared by a later success.
    failure: Option<(ChatError, Instant)>,
    /// Until when a catch-up starts no read of this channel, because the provider rate-limited
    /// the last one: [`RATE_LIMIT_BACKOFF`] or its own `retry_after`, from when that read failed.
    /// Cleared by a later success. `#649 voice-agent-tools`.
    backoff_until: Option<Instant>,
    /// How many pushes this channel has had: the number of the newest one.
    pushes: u64,
    /// The newest [`JOURNAL`] of them, with their numbers, oldest first.
    journal: VecDeque<(u64, LiveMessage)>,
}

impl Slot {
    /// The pushes after `mark`, oldest first, or `None` when some of them are no longer kept.
    fn pushes_since(&self, mark: ReadMark) -> Option<Vec<LiveMessage>> {
        let kept_from = self
            .journal
            .front()
            .map_or(self.pushes + 1, |(number, _)| *number);
        if kept_from > mark.pushes + 1 {
            return None;
        }
        Some(
            self.journal
                .iter()
                .filter(|(number, _)| *number > mark.pushes)
                .map(|(_, live)| live.clone())
                .collect(),
        )
    }
}

/// Everything behind the one lock.
#[derive(Default)]
struct Windows {
    slots: BTreeMap<ChannelId, Slot>,
    /// How many times [`RecentWindows::clear`] has run. A read marked before the newest keeps
    /// nothing.
    purges: u64,
}

/// Every channel's held window, and the refreshes running for them.
pub struct RecentWindows {
    timing: Timing,
    windows: Mutex<Windows>,
    next_refresh: std::sync::atomic::AtomicU64,
    /// [`REFRESH_CONCURRENCY`] permits per provider, by provider key (`None` for a channel no
    /// provider holds); a refresh holds one of its provider's while it reads.
    reading: Mutex<BTreeMap<Option<String>, Arc<tokio::sync::Semaphore>>>,
}

impl Default for RecentWindows {
    fn default() -> Self {
        Self::with_timing(Timing::default())
    }
}

impl RecentWindows {
    /// Nothing held, with the production durations.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Nothing held, with these durations. For tests.
    #[must_use]
    pub fn with_timing(timing: Timing) -> Self {
        Self {
            timing,
            windows: Mutex::new(Windows::default()),
            next_refresh: std::sync::atomic::AtomicU64::new(1),
            reading: Mutex::new(BTreeMap::new()),
        }
    }

    /// The refresh permits of the provider `provider` names: [`REFRESH_CONCURRENCY`] of them,
    /// made the first time that provider reads.
    fn permits(&self, provider: Option<&str>) -> Arc<tokio::sync::Semaphore> {
        let mut reading = self
            .reading
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(
            reading
                .entry(provider.map(str::to_owned))
                .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(REFRESH_CONCURRENCY))),
        )
    }

    /// The durations in force.
    #[must_use]
    pub fn timing(&self) -> Timing {
        self.timing
    }

    fn windows(&self) -> std::sync::MutexGuard<'_, Windows> {
        self.windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Where a read of `channel` that starts now begins. Take it BEFORE asking the provider.
    #[must_use]
    pub fn mark(&self, channel: &ChannelId) -> ReadMark {
        let windows = self.windows();
        ReadMark {
            started: Instant::now(),
            pushes: windows.slots.get(channel).map_or(0, |slot| slot.pushes),
            purges: windows.purges,
        }
    }

    /// Keep the result of a successful read of `channel`, which began at `mark`, with every push
    /// that arrived since applied again on top of it.
    ///
    /// A read marked before the newest purge is dropped: the owner asked for everything read until
    /// then to go, and that includes what this read brought. A read that began before the one
    /// already held is dropped: two reads overlapping, the one that started later saw at least as
    /// much of the channel, whichever finished first. So is a read whose pushes are no longer all
    /// kept, when a window is held: that window has had every push merged as it came, and the read
    /// cannot be made to agree with them.
    pub fn record(&self, channel: &ChannelId, messages: &[Message], limit: u16, mark: ReadMark) {
        self.record_as_of(channel, messages, limit, mark, None);
    }

    /// [`RecentWindows::record`], for a read whose provider said its answer was complete only up
    /// to `as_of`, an RFC 3339 instant. `#208 persistent-cache`, milestone `bridge-recent-flat`.
    ///
    /// The window then knows nothing of the channel after `as_of`, so that is when it starts: its
    /// age is counted from there, and it loses to a window held from a read whose picture is newer,
    /// whichever read began first. A bridge serving a copy it could not bring up to date is the
    /// case. An `as_of` that does not parse, or is no earlier than the read, changes nothing.
    pub fn record_as_of(
        &self,
        channel: &ChannelId,
        messages: &[Message],
        limit: u16,
        mark: ReadMark,
        as_of: Option<&str>,
    ) {
        let started = backdated(mark.started, as_of);
        let mut windows = self.windows();
        if mark.purges != windows.purges {
            return;
        }
        let slot = windows.slots.entry(channel.clone()).or_default();
        // The read succeeded after the failure, however old its picture.
        if slot
            .failure
            .as_ref()
            .is_some_and(|(_, failed)| *failed <= mark.started)
        {
            slot.failure = None;
        }
        // And the provider took it, so a rate limit before it is over.
        slot.backoff_until = None;
        if slot
            .held
            .as_ref()
            .is_some_and(|held| held.read_started > started)
        {
            return;
        }
        let since = slot.pushes_since(mark);
        if since.is_none() && slot.held.is_some() {
            tracing::warn!(
                channel = %channel,
                "a channel read was not kept: more pushes arrived while it ran than are journalled"
            );
            return;
        }
        let mut held = Held {
            messages: messages.to_vec(),
            limit,
            whole: messages.len() < usize::from(limit),
            read_started: started,
            read_began: mark.started,
            read_finished: Instant::now(),
            as_of: as_of.filter(|_| started < mark.started).map(str::to_owned),
        };
        for live in since.unwrap_or_default() {
            apply(&mut held, &live, Applying::AgainOnARead);
        }
        slot.held = Some(held);
    }

    fn note_failure(&self, channel: &ChannelId, error: ChatError, mark: ReadMark) {
        let started = mark.started;
        let mut windows = self.windows();
        if mark.purges != windows.purges {
            return;
        }
        let slot = windows.slots.entry(channel.clone()).or_default();
        // Whatever else was read meanwhile, the provider is refusing reads of this channel now.
        if let Some(after) = error.retry_after() {
            slot.backoff_until = Some(Instant::now() + after.max(self.timing.retry_backoff));
        }
        if slot
            .held
            .as_ref()
            .is_some_and(|held| held.read_started > started)
        {
            return;
        }
        slot.failure = Some((error, started));
    }

    /// Whether a catch-up should leave `channel` unread for now, because the provider rate-limited
    /// its last read and the backoff has not run out. See [`RATE_LIMIT_BACKOFF`].
    #[must_use]
    pub fn backing_off(&self, channel: &ChannelId) -> bool {
        self.windows()
            .slots
            .get(channel)
            .and_then(|slot| slot.backoff_until)
            .is_some_and(|until| Instant::now() < until)
    }

    /// Until when `channel` is backing off, when it is: what a refresh retry waits
    /// out, re-read as it waits like the refresh schedule's due instant.
    pub(crate) fn backoff_until(&self, channel: &ChannelId) -> Option<Instant> {
        self.windows()
            .slots
            .get(channel)
            .and_then(|slot| slot.backoff_until)
            .filter(|until| Instant::now() < *until)
    }

    /// Drop every held window, every journalled push and every failure, and forget every refresh
    /// running. For the storage purge, so that this copy of channel text does not outlive it,
    /// though it is not the only copy held in memory.
    ///
    /// A read marked before this keeps nothing when it lands, so a refresh or a page read already
    /// running cannot put back what it read. A refresh still running is forgotten rather than
    /// joined, so the next catch-up reads afresh instead of waiting on a read whose result will be
    /// dropped. See "The purge" in the module documentation.
    pub fn clear(&self) {
        let mut windows = self.windows();
        windows.slots.clear();
        windows.purges += 1;
    }

    /// Whether no channel text is held at all: no window, and no journalled push. What
    /// [`RecentWindows::clear`] leaves.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.windows()
            .slots
            .values()
            .all(|slot| slot.held.is_none() && slot.journal.is_empty())
    }

    /// Fold one published change into `channel`'s window, when one is held, and journal it for any
    /// read of the channel still running.
    ///
    /// A push never STARTS a window: one message says nothing about what came before it. It is
    /// journalled all the same, so the read that does start one keeps it.
    pub fn merge(&self, channel: &ChannelId, live: &LiveMessage) {
        let mut windows = self.windows();
        let slot = windows.slots.entry(channel.clone()).or_default();
        slot.pushes += 1;
        slot.journal.push_back((slot.pushes, live.clone()));
        while slot.journal.len() > JOURNAL {
            slot.journal.pop_front();
        }
        if let Some(held) = slot.held.as_mut() {
            apply(held, live, Applying::AsItArrives);
        }
    }

    /// What is known about `channel` right now.
    #[must_use]
    pub fn snapshot(&self, channel: &ChannelId) -> Snapshot {
        let windows = self.windows();
        let Some(slot) = windows.slots.get(channel) else {
            return Snapshot::default();
        };
        Snapshot {
            held: slot.held.clone(),
            refreshing: slot.refreshing.is_some(),
            failure: slot.failure.as_ref().map(|(error, _)| error.clone()),
        }
    }

    /// Whether `channel` holds a window at all.
    #[must_use]
    pub fn holds(&self, channel: &ChannelId) -> bool {
        self.windows()
            .slots
            .get(channel)
            .is_some_and(|slot| slot.held.is_some())
    }

    /// Whether the live feed has reported an edit or a delete in `channel` since `mark` was taken,
    /// or more pushes than are journalled, so that it cannot be told. `#208 persistent-cache`:
    /// what may explain two reads of the channel either side of it disagreeing; see
    /// [`crate::recent_view`].
    ///
    /// Across a purge it cannot be told either: [`RecentWindows::clear`] dropped the journal, and
    /// the count of pushes started again from nothing.
    #[must_use]
    pub fn changed_since(&self, channel: &ChannelId, mark: ReadMark) -> bool {
        let windows = self.windows();
        mark.purges != windows.purges
            || windows.slots.get(channel).is_some_and(|slot| {
                slot.pushes_since(mark)
                    .is_none_or(|pushes| pushes.iter().any(|live| live.kind != LiveKind::Create))
            })
    }

    /// Whether `channel` holds a window that reaches as deep as `scan` messages, or the whole
    /// channel, however old it is.
    #[must_use]
    pub fn holds_deep(&self, channel: &ChannelId, scan: u16) -> bool {
        self.windows()
            .slots
            .get(channel)
            .and_then(|slot| slot.held.as_ref())
            .is_some_and(|held| held.limit >= scan || held.whole)
    }

    /// Keep `channel`'s window as current, without reading it again, when `head` proves nothing in
    /// the channel changed since that window's picture of it. remote-ops-audit W12
    /// `#287 bulk-reads`. `mark` was taken before the head was asked for. Whether it kept the
    /// window.
    ///
    /// **Only a proof keeps a window.** The head must be the provider's word for now (no
    /// `as_of`), and must say an instant after which NOTHING in the channel changed
    /// ([`crate::chat::ChannelHead::unchanged_since_ms`]: no message created, edited or deleted)
    /// that is at least [`HEAD_CLOCK_MARGIN`] before the window's picture began. A newest id that
    /// has not moved is not enough, and is not looked at: it says nothing was added, and an edit or
    /// a delete since would then be hidden. The window must also reach as deep as `scan`, and no
    /// purge may have come since `mark`.
    ///
    /// A kept window counts as read now: its read is "finished" again, so it is current to a
    /// catch-up and reusable for the reuse period, and an `as_of` it was read with is dropped,
    /// since the head proves it current. When its picture began is left alone, so the next head
    /// has to prove the channel unchanged since then too.
    pub fn keep_on_head(
        &self,
        channel: &ChannelId,
        mark: ReadMark,
        head: &crate::chat::ChannelHead,
        scan: u16,
    ) -> bool {
        let Some(unchanged_since_ms) = head.unchanged_since_ms.filter(|_| head.is_current()) else {
            return false;
        };
        let mut windows = self.windows();
        if mark.purges != windows.purges {
            return false;
        }
        let Some(slot) = windows.slots.get_mut(channel) else {
            return false;
        };
        let Some(held) = slot.held.as_mut() else {
            return false;
        };
        if held.limit < scan && !held.whole {
            return false;
        }
        let picture_ms = wall_ms_of(held.read_started);
        let margin_ms = i64::try_from(HEAD_CLOCK_MARGIN.as_millis()).unwrap_or(i64::MAX);
        if unchanged_since_ms.saturating_add(margin_ms) > picture_ms {
            return false;
        }
        held.read_finished = Instant::now();
        held.as_of = None;
        if slot
            .failure
            .as_ref()
            .is_some_and(|(_, failed)| *failed <= mark.started)
        {
            slot.failure = None;
        }
        true
    }

    /// Whether `channel`'s window can answer a read of `scan` messages without asking the chat
    /// service: its read finished within `reuse`, and it reaches as deep as asked or holds the
    /// whole channel.
    #[must_use]
    pub fn reusable(&self, channel: &ChannelId, scan: u16, reuse: Duration) -> bool {
        self.windows()
            .slots
            .get(channel)
            .and_then(|slot| slot.held.as_ref())
            .is_some_and(|held| {
                held.since_finished() <= reuse && (held.limit >= scan || held.whole)
            })
    }

    /// Join the refresh running for `channel`, or claim the right to start one.
    ///
    /// The receiver turns `true` when the refresh is over, however it ended. A claim is returned
    /// only to the caller that must run the read, and carries that caller's `grant`; every other
    /// caller is handed the same receiver, and its grant is dropped.
    fn claim(
        self: &Arc<Self>,
        channel: &ChannelId,
        grant: Option<FillGrant>,
    ) -> (watch::Receiver<bool>, Option<Claim>) {
        self.claim_with(channel, grant, false)
    }

    /// As [`RecentWindows::claim`], for a refresh begun behind an answer (see
    /// [`refresh_retrying`]): only such a claim re-reads after a transient failure.
    fn claim_with(
        self: &Arc<Self>,
        channel: &ChannelId,
        grant: Option<FillGrant>,
        retry: bool,
    ) -> (watch::Receiver<bool>, Option<Claim>) {
        let mut windows = self.windows();
        let slot = windows.slots.entry(channel.clone()).or_default();
        if let Some((_, running)) = &slot.refreshing {
            return (running.clone(), None);
        }
        let number = self
            .next_refresh
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (done, running) = watch::channel(false);
        slot.refreshing = Some((number, running.clone()));
        let claim = Claim {
            windows: Arc::clone(self),
            channel: channel.clone(),
            number,
            done: Some(done),
            grant,
            retry,
        };
        (running, Some(claim))
    }

    fn finish_refresh(&self, channel: &ChannelId, number: u64) {
        let mut windows = self.windows();
        if let Some(slot) = windows.slots.get_mut(channel) {
            if slot
                .refreshing
                .as_ref()
                .is_some_and(|(running, _)| *running == number)
            {
                slot.refreshing = None;
            }
        }
    }
}

/// The right, and the duty, to run one channel's refresh. Dropping it unfinished — a task torn
/// down with the runtime — still clears the running mark, so a channel cannot be left waiting on
/// a refresh that will never end.
struct Claim {
    windows: Arc<RecentWindows>,
    channel: ChannelId,
    number: u64,
    done: Option<watch::Sender<bool>>,
    /// The grant of whoever claimed the read: what it reads may be written to the message cache
    /// under this and nothing else, so a write-scope caller who joins a read claimed at read scope
    /// adds no authority to it.
    grant: Option<FillGrant>,
    /// Whether a transient failure of this claim is re-read after its back-off:
    /// only a refresh begun behind an answer (`refresh_retrying`), never a catch-up's
    /// own reads, whose cost is the contract `recent_many` pins.
    retry: bool,
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.windows.finish_refresh(&self.channel, self.number);
        if let Some(done) = self.done.take() {
            let _ = done.send(true);
        }
    }
}

/// Whether a push is being applied as it arrives, or again on top of a read that was running when
/// it arrived.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Applying {
    AsItArrives,
    AgainOnARead,
}

/// When a read that began at `started` saw the channel, given the provider's `as_of`: the earlier
/// of the two. The provider's clock is wall time, so the gap from now to `as_of` is taken off now.
fn backdated(started: Instant, as_of: Option<&str>) -> Instant {
    let Some(as_of_ms) = as_of.and_then(crate::clock::instant_ms) else {
        return started;
    };
    let lag_ms = jiff::Timestamp::now().as_millisecond() - as_of_ms;
    let Ok(lag_ms) = u64::try_from(lag_ms) else {
        return started;
    };
    Instant::now()
        .checked_sub(Duration::from_millis(lag_ms))
        .map_or(started, |at| at.min(started))
}

/// The wall-clock instant, in Unix milliseconds, of a moment this process measured with its
/// monotonic clock: now, less how long ago it was.
fn wall_ms_of(at: Instant) -> i64 {
    let ago = i64::try_from(at.elapsed().as_millis()).unwrap_or(i64::MAX);
    jiff::Timestamp::now().as_millisecond().saturating_sub(ago)
}

/// Fold one push into a window.
fn apply(held: &mut Held, live: &LiveMessage, applying: Applying) {
    match live.kind {
        LiveKind::Delete => held.messages.retain(|m| m.id != live.message.id),
        LiveKind::Update => {
            if let Some(at) = held.messages.iter().position(|m| m.id == live.message.id) {
                held.messages[at] = merged(&held.messages[at], &live.message);
            }
        }
        // The read is at least as new as the creation, so its copy of a message it brought — the
        // text after a later edit whose push is still on its way, say — is the one to keep.
        LiveKind::Create
            if applying == Applying::AgainOnARead
                && held.messages.iter().any(|m| m.id == live.message.id) => {}
        LiveKind::Create => insert(held, &live.message),
    }
}

/// The message a live edit leaves behind: the edit, keeping what an echo cannot see.
///
/// A live copy carries no reactions and may carry no thread; neither absence means "removed", so
/// the held copy's survive. See [`Message::reactions`]. Nor does a copy without an edit time take
/// the held one's away (`#320 slack-edited-mark`, [`crate::model::later_edit`]).
fn merged(held: &Message, edit: &Message) -> Message {
    let mut next = edit.clone();
    if next.reactions.is_none() {
        next.reactions.clone_from(&held.reactions);
    }
    next.edited_timestamp =
        crate::model::later_edit(next.edited_timestamp.take(), held.edited_timestamp.clone());
    if next.thread.is_none() {
        next.thread.clone_from(&held.thread);
    }
    next
}

/// When a message was created, for placing it in a window: from its id where that carries a time,
/// otherwise from its timestamp.
fn created_ms(message: &Message) -> Option<i64> {
    message
        .id
        .created_at_ms()
        .or_else(|| crate::clock::instant_ms(&message.timestamp))
}

/// Place one created message in a window, oldest first.
fn insert(held: &mut Held, message: &Message) {
    if let Some(at) = held.messages.iter().position(|m| m.id == message.id) {
        // An echo of a message the read already brought.
        held.messages[at] = merged(&held.messages[at], message);
        return;
    }
    let position = match created_ms(message) {
        Some(at) => held
            .messages
            .iter()
            .rposition(|m| created_ms(m).is_some_and(|ms| ms <= at))
            .map_or(0, |found| found + 1),
        None => held.messages.len(),
    };
    // Older than the oldest message of a window that is not the whole channel: it belongs to a
    // stretch the window never read, and keeping it would make the window claim that stretch.
    if position == 0 && !held.whole && !held.messages.is_empty() {
        return;
    }
    held.messages.insert(position, message.clone());
    if held.messages.len() > usize::from(held.limit) {
        held.messages.remove(0);
        held.whole = false;
    }
}

/// How young `channel`'s window must be to be served without reading it again.
#[must_use]
pub fn reuse_for(state: &AppState, channel: &ChannelId) -> Duration {
    let timing = state.live.recent().timing();
    if live_fed(state, channel) {
        timing.reuse_live_fed
    } else {
        timing.reuse_unfed
    }
}

/// Whether a live producer feeds `channel`: its provider is polled, or adapters may push changes
/// to this server. Every change since a read of such a channel is merged into what the read saw.
#[must_use]
pub fn live_fed(state: &AppState, channel: &ChannelId) -> bool {
    let polled = state
        .providers
        .key_for(channel)
        .as_deref()
        .and_then(|key| state.providers.entry(key))
        .is_some_and(|entry| entry.live_poll_seconds > 0);
    polled || state.config.ingest.enabled()
}

/// Start reading `channel`'s newest `limit` messages, or join the read already running.
///
/// The read is a detached task: it ends, and records what it read, whatever happens to the
/// caller. The receiver turns `true` when it is over.
///
/// `grant` is the server authority the read fills under, or `None` for
/// a read that fills nothing (the test credential's). Only the grant of the caller that starts the read is kept;
/// one that joins a read already running adds nothing to it.
pub fn refresh(
    state: &AppState,
    channel: &ChannelId,
    limit: u16,
    grant: Option<FillGrant>,
) -> watch::Receiver<bool> {
    let windows = Arc::clone(state.live.recent());
    let (done, claim) = windows.claim(channel, grant);
    if let Some(claim) = claim {
        tokio::spawn(read_alone(state.clone(), claim, limit));
    }
    done
}

/// As [`refresh`], for a read begun behind an answer already given (a digest or
/// tool read answered from the held copy): a transient failure is re-read after
/// its back-off, at most [`MAX_REFRESH_RETRIES`] times, still single-flight under
/// the claim and the provider's permits. A catch-up's own refreshes never retry:
/// their upstream cost is the contract `recent_many` pins. `#2280` S3.
pub fn refresh_retrying(
    state: &AppState,
    channel: &ChannelId,
    limit: u16,
    grant: Option<FillGrant>,
) -> watch::Receiver<bool> {
    let windows = Arc::clone(state.live.recent());
    let (done, claim) = windows.claim_with(channel, grant, true);
    if let Some(claim) = claim {
        tokio::spawn(read_alone(state.clone(), claim, limit));
    }
    done
}

/// Whether a refresh gives up at the provider's first rate limit rather than waiting it out
/// ([`crate::read_reason::hurry`]): when the message cache serves, since a catch-up then answers
/// from the cache in the read's place and does not wait for it. `#649 voice-agent-tools`: on
/// 2026-10-28 one such read held a refresh permit for 28 s waiting out Slack's limits, for a
/// catch-up that had already answered. The failure starts the channel's
/// [`RATE_LIMIT_BACKOFF`].
fn gives_up_early(state: &AppState) -> bool {
    state.message_cache.cache_open()
}

/// How many times one claimed refresh re-reads after a transient failure, each after
/// its back-off, before the failure stands for the next catch-up (`#2280` S3). The
/// read already holding the claim is the retry's single flight, and each attempt
/// still takes one of its provider's [`REFRESH_CONCURRENCY`] permits.
const MAX_REFRESH_RETRIES: u32 = 2;

/// Read one claimed channel's newest `limit` messages on their own, keep what the read brought or
/// its failure, and end the refresh. A transient failure of a grant-bearing claim is
/// retried here, at most [`MAX_REFRESH_RETRIES`] times, waiting out the channel's
/// back-off between attempts: a caller with no fill grant starts no retry read
/// (caller-grant-only, `#2280` S3), and a failure another read has since superseded
/// is not retried either.
async fn read_alone(state: AppState, claim: Claim, limit: u16) {
    let permits = claim
        .windows
        .permits(state.providers.key_for(&claim.channel).as_deref());
    let mut retries = 0u32;
    loop {
        // Begun when asked for, not when a permit came free: the window is no newer than that, and
        // every push from then on is applied to it again. See the module documentation. The message
        // cache's fill is begun then too, under the claimant's grant (`#208 persistent-cache`): what
        // the read saw is no newer than that either.
        let mark = claim.windows.mark(&claim.channel);
        let fill = claim
            .grant
            .and_then(|grant| state.message_cache.begin(&grant, &claim.channel));
        let started = mark.started();
        let permit = permits.acquire().await;
        let read = match &permit {
            // `remote-ops-audit`: counted as the catch-up's, whoever's request queued it.
            Ok(_permit) => {
                crate::read_reason::ReadReason::Recent
                    .scope(crate::read_reason::hurry(
                        gives_up_early(&state),
                        crate::recent_view::read(&state, &claim.channel, limit),
                    ))
                    .await
            }
            Err(_) => Err(ChatError::Refused("the server is shutting down".to_owned())),
        };
        if let (Some(fill), Ok(read)) = (fill, &read) {
            fill.offer_recent_dated(read);
        }
        // Where that read is the channel's own messages only, the window kept is the newest
        // messages of the channel AND its threads, or the read failed: a window without the
        // replies would answer "nothing unread" for a channel whose news is all in threads.
        let read = match read {
            Ok(_) if crate::recent_view::replies_apart(&state, &claim.channel) => {
                let page = crate::read_reason::ReadReason::Recent
                    .scope(crate::read_reason::hurry(
                        gives_up_early(&state),
                        crate::recent_view::read_with_replies(&state, &claim.channel, limit),
                    ))
                    .await;
                page.map(|page| page.into_recent(limit))
            }
            read => read,
        };
        drop(permit);
        let retry_delay = match &read {
            Err(error)
                if claim.retry
                    && claim.grant.is_some()
                    && error.is_transient()
                    && retries < MAX_REFRESH_RETRIES =>
            {
                Some(
                    error
                        .retry_after()
                        .unwrap_or(Duration::ZERO)
                        .max(claim.windows.timing().retry_backoff),
                )
            }
            _ => None,
        };
        keep(&claim, mark, limit, read, started.elapsed().as_millis());
        let Some(retry_delay) = retry_delay else {
            break;
        };
        retries += 1;
        // Wait before the retry. A rate limit has already put its instant on the slot
        // (`note_failure`); another transient failure waits here only. Putting an
        // ordinary failure on the slot too would change whether a catch-up reads the
        // channel again, which is another caller's contract, not this retry's.
        // A success meanwhile (a direct read landing) clears the failure and ends it.
        if claim.windows.backoff_until(&claim.channel).is_some() {
            loop {
                if claim.windows.snapshot(&claim.channel).failure.is_none() {
                    return drop(claim);
                }
                let Some(until) = claim.windows.backoff_until(&claim.channel) else {
                    break;
                };
                let wake = until.min(tokio::time::Instant::now() + Duration::from_secs(1));
                tokio::time::sleep_until(wake).await;
            }
        } else {
            tokio::time::sleep(retry_delay).await;
        }
        if claim.windows.snapshot(&claim.channel).failure.is_none() {
            break;
        }
    }
    drop(claim);
}

/// Keep what a read of a claimed channel that began at `mark` brought, or its failure, and say so.
fn keep(
    claim: &Claim,
    mark: ReadMark,
    limit: u16,
    read: Result<crate::chat::RecentRead, ChatError>,
    millis: u128,
) {
    match read {
        Ok(read) => {
            tracing::info!(
                channel = %claim.channel,
                returned = read.messages.len(),
                millis,
                stale = read.as_of.is_some(),
                "recent window refreshed"
            );
            claim.windows.record_as_of(
                &claim.channel,
                &read.messages,
                limit,
                mark,
                read.as_of.as_deref(),
            );
        }
        Err(error) => {
            tracing::warn!(
                channel = %claim.channel,
                millis,
                %error,
                "recent window refresh failed"
            );
            claim.windows.note_failure(&claim.channel, error, mark);
        }
    }
}

/// Start reading the newest `limit` messages of each of `channels`, or join the reads already
/// running, and return each channel's refresh. remote-ops-audit W13 `#287 bulk-reads`.
///
/// The channels of a provider that reads several channels natively
/// ([`crate::chat::ReadCaps::many_channels`]) are read together: each one not already being read
/// is claimed and marked, as [`refresh`] claims and marks one, and all of a provider's are ONE
/// [`crate::chat::ChatClient::fetch_recent_many`], in the background, holding one of that
/// provider's permits. A channel that read does not answer for, or answers from a copy older than
/// now, is then read on its own (see "Several channels in one read" in the module
/// documentation). Every other channel is [`refresh`]ed on its own, in the order given, exactly as
/// before, so a provider without a read of several channels is asked what it always was.
///
/// `grant` is the authority of whoever asked, as for [`refresh`]: each channel this claims carries
/// it, and a channel whose read is already running keeps the grant of the caller that started it.
pub fn refresh_all(
    state: &AppState,
    channels: &[ChannelId],
    limit: u16,
    grant: Option<FillGrant>,
) -> BTreeMap<ChannelId, watch::Receiver<bool>> {
    let windows = Arc::clone(state.live.recent());
    let mut started = BTreeMap::new();
    let mut together: BTreeMap<Option<String>, Vec<Together>> = BTreeMap::new();
    for channel in channels {
        if started.contains_key(channel) {
            continue;
        }
        if state.chat.read_caps(channel).many_channels != crate::chat::Support::Native {
            started.insert(channel.clone(), refresh(state, channel, limit, grant));
            continue;
        }
        let (done, claim) = windows.claim(channel, grant);
        if let Some(claim) = claim {
            // Begun when asked for, as a refresh's read is, and the message cache's fill with it,
            // under the claimant's grant (`#208 persistent-cache`).
            let mark = windows.mark(channel);
            let fill = claim
                .grant
                .and_then(|grant| state.message_cache.begin(&grant, channel));
            together
                .entry(state.providers.key_for(channel))
                .or_default()
                .push(Together { claim, mark, fill });
        }
        started.insert(channel.clone(), done);
    }
    for (provider, claims) in together {
        tokio::spawn(read_together(state.clone(), provider, claims, limit));
    }
    started
}

/// One channel claimed for a read of several channels: its claim, the mark taken when it was
/// claimed, and the message cache's fill begun then under the claim's grant.
struct Together {
    claim: Claim,
    mark: ReadMark,
    fill: Option<crate::cache::Fill>,
}

/// Read every claimed channel of one provider in one read of several channels, keep each answer
/// that is the provider's word for now, and read every other channel on its own. See
/// [`refresh_all`]. An answer kept is offered to the message cache as a recent read that a read
/// of several channels answered ([`crate::cache::observe::window_among_several`]).
async fn read_together(
    state: AppState,
    provider: Option<String>,
    claims: Vec<Together>,
    limit: u16,
) {
    let windows = Arc::clone(state.live.recent());
    let began = Instant::now();
    let asks: Vec<(ChannelId, crate::chat::RecentAsk)> = claims
        .iter()
        .map(|together| {
            (
                together.claim.channel.clone(),
                crate::chat::RecentAsk::newest(limit),
            )
        })
        .collect();
    let permits = windows.permits(provider.as_deref());
    let answers = match permits.acquire().await {
        // `remote-ops-audit`: counted as the catch-up's, as a channel read on its own is.
        Ok(_permit) => {
            crate::read_reason::ReadReason::Recent
                .scope(crate::read_reason::hurry(
                    gives_up_early(&state),
                    crate::recent_view::read_many(&state, &asks),
                ))
                .await
        }
        // Nothing answered: each channel is read on its own, and meets the same refusal there.
        Err(_) => Vec::new(),
    };
    let millis = began.elapsed().as_millis();
    let asked = claims.len();
    let mut answers = answers.into_iter();
    let mut alone = Vec::new();
    for Together { claim, mark, fill } in claims {
        match answers.next() {
            Some((channel, Ok(read))) if channel == claim.channel && read.as_of.is_none() => {
                // `#208 persistent-cache`. Only an answer kept is offered; a channel read alone
                // instead begins a fill of its own.
                if let Some(fill) = fill {
                    fill.offer_recent_among_several(&read);
                }
                keep(&claim, mark, limit, Ok(read), millis);
                drop(claim);
            }
            Some((channel, answer)) => {
                let why = match answer {
                    Err(error) => error.to_string(),
                    Ok(_) if channel != claim.channel => "answered for another channel".to_owned(),
                    Ok(_) => "answered from a copy older than now".to_owned(),
                };
                tracing::warn!(
                    channel = %claim.channel,
                    why,
                    "a read of several channels did not answer for this one; reading it alone"
                );
                alone.push(claim);
            }
            None => alone.push(claim),
        }
    }
    tracing::info!(
        provider = provider.as_deref().unwrap_or("-"),
        asked,
        kept = asked - alone.len(),
        millis,
        "recent windows read together"
    );
    futures_util::future::join_all(
        alone
            .into_iter()
            .map(|claim| read_alone(state.clone(), claim, limit)),
    )
    .await;
}

/// Of `channels`, each due to be read again, the ones a head could let this server keep instead,
/// and the rest. remote-ops-audit W12 `#287 bulk-reads`.
///
/// A channel can be kept only when its provider reads heads natively AND its heads can vouch for
/// edits and deletes ([`crate::chat::ReadCaps::heads_cover_edits`]), and a window deep enough for
/// `scan` is held to keep. Every other channel is read as it always was, and a provider whose
/// heads cannot vouch for edits (Discord) or are emulated (Slack, a bridge without `head_reads`)
/// is never asked for one here.
#[must_use]
pub fn head_candidates(
    state: &AppState,
    channels: Vec<ChannelId>,
    scan: u16,
) -> (Vec<ChannelId>, Vec<ChannelId>) {
    let recent = state.live.recent();
    channels.into_iter().partition(|channel| {
        let caps = state.chat.read_caps(channel);
        caps.heads == crate::chat::Support::Native
            && caps.heads_cover_edits
            && recent.holds_deep(channel, scan)
    })
}

/// Ask for the heads of `candidates` (see [`head_candidates`]) in one call, keep each held window
/// its head proves unchanged ([`RecentWindows::keep_on_head`]), and start a refresh of every other
/// one, as a catch-up would have without heads ([`refresh_all`], so a provider that reads several
/// channels natively reads them in one call). remote-ops-audit W12 and W13 `#287 bulk-reads`.
///
/// The heads are given [`HEADS_DEADLINE`]; past it, or for a channel whose head failed, the
/// channel is read, under `grant` as [`refresh_all`] reads it. Returns the refreshes started, by
/// channel.
pub async fn keep_or_refresh(
    state: &AppState,
    candidates: &[ChannelId],
    scan: u16,
    grant: Option<FillGrant>,
) -> BTreeMap<ChannelId, watch::Receiver<bool>> {
    if candidates.is_empty() {
        return BTreeMap::new();
    }
    let recent = state.live.recent();
    let marks: Vec<ReadMark> = candidates
        .iter()
        .map(|channel| recent.mark(channel))
        .collect();
    // `remote-ops-audit`: counted as the catch-up's, as the reads it stands in for are, whoever's
    // request asked for the catch-up (`#287 bulk-reads`).
    let heads = crate::read_reason::ReadReason::Recent
        .scope(tokio::time::timeout(
            HEADS_DEADLINE,
            state.chat.channel_heads(candidates),
        ))
        .await
        .unwrap_or_else(|_| {
            tracing::warn!(
                channels = candidates.len(),
                "channel heads did not answer in time; reading those channels instead"
            );
            Vec::new()
        });
    let mut kept = std::collections::BTreeSet::new();
    for ((asked, mark), (channel, head)) in candidates.iter().zip(&marks).zip(&heads) {
        if let (true, Ok(head)) = (asked == channel, head) {
            if recent.keep_on_head(channel, *mark, head, scan) {
                kept.insert(channel.clone());
            }
        }
    }
    let unkept: Vec<ChannelId> = candidates
        .iter()
        .filter(|channel| !kept.contains(*channel))
        .cloned()
        .collect();
    let started = refresh_all(state, &unkept, scan, grant);
    tracing::info!(
        asked = candidates.len(),
        kept = kept.len(),
        "held channel windows kept on their heads; the rest are being read"
    );
    started
}

/// Start reading every listed channel that a catch-up would read again, and return at once with
/// how many are being read or checked.
///
/// For the moment a voice call is being set up: the greeting takes five to six seconds before
/// the agent can ask anything, and that is time for the reads its first catch-up will want.
/// Single-flight like every refresh, and a window young enough to reuse is left alone, so a burst
/// of call starts does not stack reads.
///
/// A channel whose held window a native head may prove unchanged (remote-ops-audit W12, see
/// [`head_candidates`]) is checked in the background instead, all of them in one head read, and
/// read only if its head does not prove it. The channels of a provider that reads several channels
/// natively are read in one call ([`refresh_all`], remote-ops-audit W13).
///
/// The reads are the server's own ([`ServerFill::VoiceWarmup`]): only a write-scope session
/// starts them.
pub fn warm(state: &AppState) -> usize {
    let scan = crate::ops::activity_scan(state, crate::ops::DEFAULT_ACTIVITY_LINES);
    let recent = state.live.recent();
    let grant = Some(FillGrant::server(ServerFill::VoiceWarmup));
    let due: Vec<ChannelId> = state
        .all_channels()
        .into_iter()
        .map(|channel| channel.id)
        .filter(|channel| !recent.reusable(channel, scan, reuse_for(state, channel)))
        .filter(|channel| !recent.backing_off(channel))
        .collect();
    let reading = due.len();
    let (candidates, now) = head_candidates(state, due, scan);
    drop(refresh_all(state, &now, scan, grant));
    if !candidates.is_empty() {
        let state = state.clone();
        tokio::spawn(async move {
            drop(keep_or_refresh(&state, &candidates, scan, grant).await);
        });
    }
    reading
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MessageId, UserId};

    fn message(id: u64, text: &str) -> Message {
        Message {
            system: None,
            edited_timestamp: None,
            thread: None,
            id: MessageId(id.to_string()),
            channel_id: ChannelId("1".to_owned()),
            author: "agent".to_owned(),
            author_id: UserId("9".to_owned()),
            author_is_bot: false,
            timestamp: String::new(),
            spoken_time: String::new(),
            reply_to: None,
            content: text.to_owned(),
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

    fn live(kind: LiveKind, message: Message) -> LiveMessage {
        LiveMessage {
            event_id: message.id.as_str().to_owned(),
            kind,
            historical: false,
            message,
            self_posted: false,
            client_key: None,
        }
    }

    fn ids(windows: &RecentWindows, channel: &ChannelId) -> Vec<String> {
        windows
            .snapshot(channel)
            .held
            .expect("held")
            .messages
            .iter()
            .map(|m| m.id.as_str().to_owned())
            .collect()
    }

    // Snowflake ids a thousand apart in their time bits, so their order is their creation order.
    const BASE: u64 = 1 << 40;
    fn id(n: u64) -> u64 {
        BASE + (n << 22)
    }

    #[tokio::test]
    async fn pushes_keep_a_held_window_current_and_never_start_one() {
        let windows = RecentWindows::new();
        let channel = ChannelId("1".to_owned());
        windows.merge(&channel, &live(LiveKind::Create, message(id(1), "early")));
        assert!(!windows.holds(&channel), "a push started a window");

        let read = [message(id(1), "one"), message(id(2), "two")];
        windows.record(&channel, &read, 3, windows.mark(&channel));
        assert!(windows.snapshot(&channel).held.expect("held").whole);

        windows.merge(&channel, &live(LiveKind::Create, message(id(3), "three")));
        windows.merge(
            &channel,
            &live(LiveKind::Update, message(id(2), "two, edited")),
        );
        windows.merge(&channel, &live(LiveKind::Delete, message(id(1), "")));
        let held = windows.snapshot(&channel).held.expect("held");
        assert_eq!(
            held.messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>(),
            ["two, edited", "three"]
        );

        // Two more push the window past its size: the oldest goes, and it is no longer whole.
        windows.merge(&channel, &live(LiveKind::Create, message(id(4), "four")));
        windows.merge(&channel, &live(LiveKind::Create, message(id(5), "five")));
        assert_eq!(
            ids(&windows, &channel),
            [id(3), id(4), id(5)].map(|n| n.to_string())
        );
        assert!(!windows.snapshot(&channel).held.expect("held").whole);

        // A late message older than a partial window's start is kept out; one inside it is placed.
        windows.merge(&channel, &live(LiveKind::Create, message(id(2), "late")));
        windows.merge(
            &channel,
            &live(LiveKind::Create, message(id(4) + 1, "between")),
        );
        assert_eq!(
            ids(&windows, &channel),
            [id(4), id(4) + 1, id(5)].map(|n| n.to_string())
        );
    }

    #[tokio::test]
    async fn an_echo_keeps_the_reactions_the_read_brought() {
        let windows = RecentWindows::new();
        let channel = ChannelId("1".to_owned());
        let mut read = message(id(1), "one");
        read.reactions = Some(Vec::new());
        windows.record(&channel, &[read], 50, windows.mark(&channel));
        windows.merge(&channel, &live(LiveKind::Create, message(id(1), "one")));
        windows.merge(&channel, &live(LiveKind::Update, message(id(1), "one!")));
        let held = windows.snapshot(&channel).held.expect("held");
        assert_eq!(held.messages.len(), 1);
        assert_eq!(held.messages[0].content, "one!");
        assert_eq!(held.messages[0].reactions, Some(Vec::new()));
    }

    #[tokio::test(start_paused = true)]
    async fn an_older_read_finishing_late_does_not_replace_a_newer_one() {
        let windows = RecentWindows::new();
        let channel = ChannelId("1".to_owned());
        let early = windows.mark(&channel);
        tokio::time::sleep(Duration::from_secs(1)).await;
        windows.record(
            &channel,
            &[message(id(2), "newer")],
            50,
            windows.mark(&channel),
        );
        windows.record(&channel, &[message(id(1), "older")], 50, early);
        assert_eq!(ids(&windows, &channel), [id(2).to_string()]);

        windows.note_failure(&channel, ChatError::Transport("late".to_owned()), early);
        assert!(
            windows.snapshot(&channel).failure.is_none(),
            "a failure of a read older than the held window is not news"
        );
    }

    fn contents(windows: &RecentWindows, channel: &ChannelId) -> Vec<String> {
        windows
            .snapshot(channel)
            .held
            .expect("held")
            .messages
            .iter()
            .map(|m| m.content.clone())
            .collect()
    }

    /// The provider answers with the channel as it stood when the read began; the pushes that
    /// arrived while it ran are applied again, rather than undone by the read landing.
    #[tokio::test]
    async fn the_pushes_that_arrive_while_a_read_runs_are_applied_to_what_it_brings() {
        let windows = RecentWindows::new();
        let channel = ChannelId("1".to_owned());
        let before = [message(id(1), "one"), message(id(2), "about to go")];
        windows.record(&channel, &before, 50, windows.mark(&channel));

        let mark = windows.mark(&channel);
        windows.merge(
            &channel,
            &live(LiveKind::Create, message(id(3), "pushed mid read")),
        );
        windows.merge(&channel, &live(LiveKind::Delete, message(id(2), "")));
        windows.merge(
            &channel,
            &live(LiveKind::Update, message(id(1), "one, edited")),
        );
        windows.merge(&channel, &live(LiveKind::Create, message(id(4), "four")));
        // The read's picture predates three of the pushes, and already has the fourth message
        // with an edit whose push has not arrived yet.
        let read = [
            message(id(1), "one"),
            message(id(2), "about to go"),
            message(id(4), "four, edited"),
        ];
        windows.record(&channel, &read, 50, mark);

        assert_eq!(
            contents(&windows, &channel),
            ["one, edited", "pushed mid read", "four, edited"]
        );
        // And a read whose mark comes after every push applies none of them.
        let later = windows.mark(&channel);
        windows.record(&channel, &read, 50, later);
        assert_eq!(
            contents(&windows, &channel),
            ["one", "about to go", "four, edited"]
        );
    }

    /// A push never starts a window, but the read that does start one keeps a push that arrived
    /// while it ran.
    #[tokio::test]
    async fn the_first_read_of_a_channel_keeps_a_push_that_arrived_while_it_ran() {
        let windows = RecentWindows::new();
        let channel = ChannelId("1".to_owned());
        let mark = windows.mark(&channel);
        windows.merge(&channel, &live(LiveKind::Create, message(id(2), "pushed")));
        assert!(!windows.holds(&channel));
        windows.record(&channel, &[message(id(1), "read")], 50, mark);
        assert_eq!(contents(&windows, &channel), ["read", "pushed"]);
    }

    /// More pushes during one read than the journal keeps: the read cannot be made to agree with
    /// them, so a held window — which had every one merged as it came — is kept instead.
    #[tokio::test]
    async fn a_read_whose_pushes_are_no_longer_all_kept_does_not_replace_a_held_window() {
        let windows = RecentWindows::new();
        let channel = ChannelId("1".to_owned());
        windows.record(
            &channel,
            &[message(id(1), "one")],
            3,
            windows.mark(&channel),
        );
        let mark = windows.mark(&channel);
        let pushed = u64::try_from(JOURNAL).expect("small") + 2;
        for n in 2..=pushed {
            windows.merge(&channel, &live(LiveKind::Create, message(id(n), "pushed")));
        }
        let fed = ids(&windows, &channel);
        windows.record(&channel, &[message(id(1), "stale")], 3, mark);
        assert_eq!(
            ids(&windows, &channel),
            fed,
            "a stale read replaced a fed window"
        );

        // A journal that still reaches back to the mark is applied in full.
        let mark = windows.mark(&channel);
        windows.merge(
            &channel,
            &live(LiveKind::Create, message(id(pushed + 1), "newest")),
        );
        windows.record(&channel, &[message(id(pushed), "read")], 3, mark);
        assert_eq!(contents(&windows, &channel), ["read", "newest"]);
    }

    /// `#208 persistent-cache`. A provider that answered from a copy it could not bring up to
    /// date says when that copy was complete; the window starts then, and loses to a window whose
    /// picture is newer however the reads were ordered.
    #[tokio::test(start_paused = true)]
    async fn a_window_read_from_an_older_copy_starts_when_that_copy_was_complete() {
        let windows = RecentWindows::new();
        let channel = ChannelId("1".to_owned());
        let ten_minutes_ago =
            crate::clock::iso_from_ms(jiff::Timestamp::now().as_millisecond() - 600_000);
        windows.record_as_of(
            &channel,
            &[message(id(1), "copy")],
            50,
            windows.mark(&channel),
            Some(&ten_minutes_ago),
        );
        let held = windows.snapshot(&channel).held.expect("held");
        assert!(held.age() >= Duration::from_secs(590), "{:?}", held.age());
        assert!(held.since_finished() < Duration::from_secs(1));
        // This server read it just now, whatever the copy's age.
        assert!(held.read_began.elapsed() < Duration::from_secs(1));
        assert_eq!(held.as_of.as_deref(), Some(ten_minutes_ago.as_str()));

        // A current read replaces it and says nothing about a copy.
        windows.record(
            &channel,
            &[message(id(2), "current")],
            50,
            windows.mark(&channel),
        );
        let held = windows.snapshot(&channel).held.expect("held");
        assert_eq!(held.as_of, None);
        assert!(held.age() < Duration::from_secs(1));

        // An older copy read afterwards does not replace a window whose picture is newer.
        windows.record_as_of(
            &channel,
            &[message(id(1), "copy")],
            50,
            windows.mark(&channel),
            Some(&ten_minutes_ago),
        );
        assert_eq!(ids(&windows, &channel), [id(2).to_string()]);

        // An as_of no earlier than the read, or one that does not parse, changes nothing.
        let in_a_minute =
            crate::clock::iso_from_ms(jiff::Timestamp::now().as_millisecond() + 60_000);
        for as_of in [in_a_minute.as_str(), "seven"] {
            windows.record_as_of(
                &channel,
                &[message(id(3), "three")],
                50,
                windows.mark(&channel),
                Some(as_of),
            );
            let held = windows.snapshot(&channel).held.expect("held");
            assert_eq!(held.as_of, None, "{as_of}");
            assert!(held.age() < Duration::from_secs(1), "{as_of}");
        }
    }

    /// `#208 persistent-cache`. A read that succeeded after a failure clears it, however old the
    /// copy it brought: the read began after the failure even when its `as_of` is earlier.
    #[tokio::test(start_paused = true)]
    async fn a_read_from_an_older_copy_still_clears_a_failure_before_it() {
        let windows = RecentWindows::new();
        let channel = ChannelId("1".to_owned());
        let failed = windows.mark(&channel);
        windows.note_failure(&channel, ChatError::Transport("down".to_owned()), failed);
        assert!(windows.snapshot(&channel).failure.is_some());
        tokio::time::advance(Duration::from_secs(5)).await;
        let ten_minutes_ago =
            crate::clock::iso_from_ms(jiff::Timestamp::now().as_millisecond() - 600_000);
        windows.record_as_of(
            &channel,
            &[message(id(1), "copy")],
            50,
            windows.mark(&channel),
            Some(&ten_minutes_ago),
        );
        let known = windows.snapshot(&channel);
        let held = known.held.expect("held");
        assert!(
            held.read_started < failed.started(),
            "the copy is older than the failure"
        );
        assert!(known.failure.is_none(), "{:?}", known.failure);
    }

    /// `#208 persistent-cache`. What the recent-view shadow asks of the journal: whether an edit
    /// or a delete came after a mark. A creation does not count; pushes the journal no longer holds
    /// might have been either, so they do.
    #[tokio::test]
    async fn an_edit_or_delete_after_a_mark_is_told_and_a_creation_is_not() {
        let windows = RecentWindows::new();
        let channel = ChannelId("1".to_owned());
        let mark = windows.mark(&channel);
        assert!(!windows.changed_since(&channel, mark));
        windows.merge(&channel, &live(LiveKind::Create, message(id(1), "new")));
        assert!(!windows.changed_since(&channel, mark));
        windows.merge(&channel, &live(LiveKind::Update, message(id(1), "edited")));
        assert!(windows.changed_since(&channel, mark));
        let later = windows.mark(&channel);
        assert!(!windows.changed_since(&channel, later));
        windows.merge(&channel, &live(LiveKind::Delete, message(id(1), "")));
        assert!(windows.changed_since(&channel, later));

        let other = ChannelId("2".to_owned());
        let mark = windows.mark(&other);
        for n in 0..=u64::try_from(JOURNAL).expect("small") {
            windows.merge(&other, &live(LiveKind::Create, message(id(n), "new")));
        }
        assert!(
            windows.changed_since(&other, mark),
            "fell out of the journal"
        );
    }

    /// `#210 voice-catchup-speed`'s purge drops the journal and starts the push count again, so
    /// what came after a mark taken before it cannot be told: it may have been an edit. A mark
    /// taken after it is told as before.
    #[tokio::test]
    async fn what_came_after_a_mark_taken_before_the_purge_cannot_be_told() {
        let windows = RecentWindows::new();
        let channel = ChannelId("1".to_owned());
        windows.merge(&channel, &live(LiveKind::Create, message(id(1), "new")));
        let before = windows.mark(&channel);
        windows.clear();
        assert!(windows.changed_since(&channel, before), "no slot at all");
        windows.merge(&channel, &live(LiveKind::Create, message(id(2), "new")));
        assert!(
            windows.changed_since(&channel, before),
            "a fresh journal counted from nothing"
        );
        let after = windows.mark(&channel);
        assert!(!windows.changed_since(&channel, after));
        windows.merge(&channel, &live(LiveKind::Update, message(id(2), "edited")));
        assert!(windows.changed_since(&channel, after));
    }

    #[tokio::test(start_paused = true)]
    async fn a_window_is_reused_only_while_young_and_deep_enough() {
        let windows = RecentWindows::new();
        let channel = ChannelId("1".to_owned());
        let full: Vec<Message> = (1..=20).map(|n| message(id(n), "m")).collect();
        windows.record(&channel, &full, 20, windows.mark(&channel));
        let reuse = Duration::from_secs(15);
        assert!(windows.reusable(&channel, 20, reuse));
        assert!(
            !windows.reusable(&channel, 50, reuse),
            "a full window of 20 cannot answer a read of 50"
        );
        tokio::time::sleep(Duration::from_secs(16)).await;
        assert!(!windows.reusable(&channel, 20, reuse));
    }

    /// The storage purge leaves no channel text in this memory: no window, no journalled push, no
    /// failure, on any channel.
    #[tokio::test]
    async fn the_purge_drops_every_window_and_every_journalled_push() {
        let windows = RecentWindows::new();
        let one = ChannelId("1".to_owned());
        let two = ChannelId("2".to_owned());
        let three = ChannelId("3".to_owned());
        windows.record(&one, &[message(id(1), "one")], 50, windows.mark(&one));
        windows.merge(&one, &live(LiveKind::Create, message(id(2), "pushed")));
        // Journalled with no window to merge into.
        windows.merge(&two, &live(LiveKind::Create, message(id(3), "journalled")));
        windows.note_failure(
            &three,
            ChatError::Transport("down".to_owned()),
            windows.mark(&three),
        );
        assert!(!windows.is_empty());

        windows.clear();
        assert!(windows.is_empty(), "channel text outlived the purge");
        for channel in [&one, &two, &three] {
            let known = windows.snapshot(channel);
            assert!(known.held.is_none(), "{channel}");
            assert!(known.failure.is_none(), "{channel}");
            assert!(!known.refreshing, "{channel}");
        }

        // A push journalled before the purge is not applied to the first read after it.
        let mark = windows.mark(&two);
        windows.record(&two, &[message(id(1), "read")], 50, mark);
        assert_eq!(contents(&windows, &two), ["read"]);
    }

    /// A read marked before the purge lands after it with what it read then. It keeps nothing,
    /// and nor does its failure; a read marked after the purge, even in the same clock tick, is
    /// kept.
    #[tokio::test(start_paused = true)]
    async fn a_read_marked_before_the_purge_keeps_nothing_when_it_lands() {
        let windows = RecentWindows::new();
        let channel = ChannelId("1".to_owned());
        let before = windows.mark(&channel);
        windows.merge(&channel, &live(LiveKind::Create, message(id(2), "pushed")));
        windows.clear();
        windows.record(&channel, &[message(id(1), "read")], 50, before);
        assert!(windows.is_empty(), "a read begun before the purge undid it");
        windows.note_failure(&channel, ChatError::Transport("late".to_owned()), before);
        assert!(windows.snapshot(&channel).failure.is_none());

        // The paused clock has not moved: same instant as the purge, and still after it.
        let after = windows.mark(&channel);
        assert_eq!(after.started(), before.started());
        windows.record(&channel, &[message(id(1), "read")], 50, after);
        assert_eq!(contents(&windows, &channel), ["read"]);
    }

    /// remote-ops-audit W12 `#287 bulk-reads`: a window is kept on a head only on proof that
    /// nothing in the channel changed since its picture began, by a margin, from a current head,
    /// with no purge since the mark, and only when it is deep enough. A kept window counts as read
    /// now and loses the `as_of` it was read with.
    #[tokio::test(start_paused = true)]
    async fn a_window_is_kept_on_a_head_only_on_proof_that_nothing_changed() {
        let windows = RecentWindows::new();
        let channel = ChannelId("1".to_owned());
        let read: Vec<Message> = (1..=20).map(|n| message(id(n), "m")).collect();
        // Read from a copy five seconds old, so the picture began five seconds before the read.
        let as_of = crate::clock::iso_from_ms(jiff::Timestamp::now().as_millisecond() - 5_000);
        windows.record_as_of(&channel, &read, 20, windows.mark(&channel), Some(&as_of));
        assert!(windows
            .snapshot(&channel)
            .held
            .expect("held")
            .as_of
            .is_some());
        tokio::time::sleep(Duration::from_secs(600)).await;
        let read_at = jiff::Timestamp::now().as_millisecond() - 605_000;
        let margin = i64::try_from(HEAD_CLOCK_MARGIN.as_millis()).expect("small");
        let head =
            |unchanged_since_ms: Option<i64>, as_of: Option<&str>| crate::chat::ChannelHead {
                newest_id: Some(MessageId(id(20).to_string())),
                unchanged_since_ms,
                as_of: as_of.map(str::to_owned),
                ..crate::chat::ChannelHead::default()
            };
        let proof = head(Some(read_at - margin - 1_000), None);
        let mark = windows.mark(&channel);

        assert!(
            !windows.keep_on_head(&channel, mark, &head(None, None), 20),
            "a newest id that has not moved is not a proof"
        );
        assert!(!windows.keep_on_head(
            &channel,
            mark,
            &head(Some(read_at - margin - 1_000), Some("2026-10-13T12:00:00Z")),
            20
        ));
        assert!(
            !windows.keep_on_head(
                &channel,
                mark,
                &head(Some(read_at - margin + 1_000), None),
                20
            ),
            "a change inside the margin before the read"
        );
        assert!(
            !windows.keep_on_head(&channel, mark, &proof, 50),
            "a window of 20 cannot stand in for a read of 50"
        );
        assert!(
            !windows.keep_on_head(&ChannelId("2".to_owned()), mark, &proof, 20),
            "nothing held"
        );
        assert!(!windows.reusable(&channel, 20, Duration::from_secs(60)));

        assert!(windows.keep_on_head(&channel, mark, &proof, 20));
        assert!(
            windows.reusable(&channel, 20, Duration::from_secs(60)),
            "read now"
        );
        let held = windows.snapshot(&channel).held.expect("held");
        assert_eq!(held.as_of, None, "proved current");
        assert_eq!(held.messages.len(), 20);

        let before = windows.mark(&channel);
        windows.clear();
        windows.record(&channel, &read, 20, windows.mark(&channel));
        assert!(
            !windows.keep_on_head(&channel, before, &proof, 20),
            "a head asked for before the purge keeps nothing"
        );
    }
}
