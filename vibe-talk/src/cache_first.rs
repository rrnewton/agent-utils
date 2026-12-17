//! A page's reads answered from this server's own copy first, with the provider read behind the
//! answer. `#622 cache-first-reads`.
//!
//! # Why this exists
//!
//! The owner, 2026-10-28: "I expect that there's really no situation where my client directly
//! cares about upstream slack at all. I just get a fast view of the server. The server worries
//! about pulling eagerly or lazily information from upstream." Until then a timeline read the
//! message cache's serve rule could not prove current went to the provider first, and the cache
//! answered only once the provider had failed it or kept it waiting: 1.5 s for a page entering a
//! view (`#617 cold-load-first-paint`), `timeline_fallback_ms` (10 s) for every other read. Slack's
//! All is never proven, so every read of it waited.
//!
//! # What it does
//!
//! A page's newest or catch-up read ([`eligible`]) of a view the cache holds anything of is
//! answered from the cache at once (`crate::ops`), as the stand-in of `#611
//! timeline-read-failures` answered it after the wait: `refresh_failed` set, so the page lets it
//! answer for nothing it lacks and reads again soon (3 s, then 10 s). Its `as_of` is when the
//! cache's copy was last brought up to date: the later of its latest listing of the view's newest
//! end and the latest upstream read of the view that answered ([`Landed::read_ms`]), or, for a
//! view neither has reached (a thread nobody has opened), the oldest observation it holds; so the
//! page says "Refresh failed" once that is two minutes old, provider outage or not. `#688
//! vt-timeline-latency`: it used to need a listing, and a thread live ingestion had brought but
//! nobody had opened went to the provider first and waited out its rate limits on the request.
//!
//! The upstream read it stands for is begun behind the answer, one per view at a time (the
//! refresh claim, as every read of a view shares it), and fills the cache. `#1227
//! poll-storm-stale-thread`: only on this server's own schedule ([`RefreshSchedule`]) — at
//! most one refresh of a view per poll period, backed off after failures — never merely
//! because a page read again, so a failing route cannot be kept busy by the reads waiting
//! on it. The page's answer still says the copy may be stale; it no longer asks sooner. Its answer is kept here
//! for [`LANDED_KEPT`] ([`Landed`]): the next read of the same view from the same cursor, the
//! page's own soon read, is answered with it, once, as if it had joined that read. So a cold load
//! paints from the cache in one round trip to this server, and a few seconds later lands the
//! provider's own page, with everything that page proves (what is gone, where the view's cursors
//! and cover are). A failure the cache may not hide (an expired cursor, an access answer) is kept
//! the same way and is that next read's answer, so the page learns of it as it did before.
//!
//! A placing read (`place`, `reply-place`) is answered from held rows
//! dated as any other page read is (`#2849` residual: the thread-root
//! support gate that sent Flat upstream for good is gone), and always
//! wants the correction read behind it. One server read is answered cache-first by
//! design: a Discuss catch-up (`discuss`, `#1316 catchup-side-agent`), which reports this
//! server's copy and must never wait on upstream rate limits.
//!
//! `#650 cache-first-older-reads`: All's counts read (`counts`) is answered the same way; the page
//! asks once more ten seconds after such an answer, which takes the read that landed behind it, so
//! a read it trusts still ends its asking. A step back from a page answered from the cache is
//! answered from the file when its claims prove the step whole (`crate::ops`), and a page the file
//! holds from the view's start says there is nothing older (`crate::cache::below`).
//!
//! # Seeing it in the log
//!
//! Every request's access line says where its read was answered from (`served_from`, [`Source`]),
//! beside how long it took.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::cache::sink::RefreshKey;
use crate::read_reason::ReadReason;
use crate::threads::{StaleReason, TimelinePage, TimelineRequest, TimelineView};
use crate::timeline_forward::GenericPosition;

/// How often the server starts an upstream refresh of one view behind answers from the cache,
/// by default. `#3235`: push delivers messages, so this is rare reconciliation rather than
/// polling, and an hour is its cadence. `[ingest] refresh_seconds` moves it, and a deployment
/// may crank it to hours for a health experiment without touching push or a viewed thread.
/// `#1227 poll-storm-stale-thread`.
pub const REFRESH_EVERY: Duration = Duration::from_secs(3600);

/// The first back-off after a failed refresh of a view; each further failure doubles it, to
/// [`REFRESH_BACKOFF_MAX`]. A success clears it. `#1227 poll-storm-stale-thread`.
pub const REFRESH_BACKOFF_BASE: Duration = Duration::from_secs(60);

/// The longest back-off after repeated failed refreshes of a view. `#1227 poll-storm-stale-thread`.
pub const REFRESH_BACKOFF_MAX: Duration = Duration::from_secs(300);

/// The first retry after a refresh this server's own budget refused: the reservation a
/// refresh holds frees as the minute's window slides, so a refused refresh is due again
/// in seconds, not on the failure back-off above. Each further refusal doubles it, to
/// [`REFUSAL_RETRY_MAX`]. `#1715 vibe-talk-refresh-refused-stale-page`.
pub const REFUSAL_RETRY_BASE: Duration = Duration::from_secs(5);

/// The longest wait between retries of a budget-refused refresh. `#1715
/// vibe-talk-refresh-refused-stale-page`.
pub const REFUSAL_RETRY_MAX: Duration = Duration::from_secs(60);

/// How many retry fetches (a failed or still-owed refresh read again, `#2280` S2) may be
/// in flight at once across every channel. Each retry still goes through the provider's
/// own budget (`admit` on Slack, the rate-limit run on Discord), so this bounds server
/// work, never a way around that budget; the per-view claim besides keeps it to one
/// retry fetch per view, and the semaphore is fair, so one channel's retries re-queue
/// behind other channels' between attempts.
pub const MAX_RETRY_FETCHES: usize = 4;

/// When each view may next be refreshed upstream, and how its refreshes have fared: the server's
/// own schedule for the reads it begins behind answers from the cache, so a page's read rate
/// never sets the upstream read rate. One entry per view read. `#1227 poll-storm-stale-thread`.
#[derive(Debug)]
pub struct RefreshSchedule {
    slots: Mutex<HashMap<RefreshKey, Slot>>,
    retry_permits: Arc<tokio::sync::Semaphore>,
    /// When each view last had its not-scheduled note logged (`#2582`): at most once an hour
    /// per view, so a channel this server never refreshes is visible without filling the log.
    not_scheduled_notes: Mutex<HashMap<RefreshKey, Instant>>,
    every: Duration,
}

impl Default for RefreshSchedule {
    fn default() -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
            retry_permits: Arc::new(tokio::sync::Semaphore::new(MAX_RETRY_FETCHES)),
            not_scheduled_notes: Mutex::new(HashMap::new()),
            every: REFRESH_EVERY,
        }
    }
}

/// How a view's last refresh failed, as far as blaming the provider goes (`#2582
/// freshness-pill-blames-provider`): only a read that was sent and ran out of time is a
/// timeout, and only the provider's own answer is a refusal or a limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshFailure {
    /// Sent, and it did not answer in time (a timeout, a 408/504, this server's read budget).
    Timeout,
    /// The provider rate-limited the read and the wait did not clear.
    RateLimited,
    /// The provider answered with a refusal (a 4xx that is not a timeout or a limit).
    Refused,
    /// Anything else, including this server's own budget refusing before sending: no blame.
    Other,
}

impl RefreshFailure {
    /// The kind of `error`, by the same words the page uses for its own reads
    /// (`web/src/core/api/failures.ts`): a 408 or 504, or timeout wording in a transport
    /// failure or a 5xx body. A rate limit this server never sent (`attempts` is 0) is its
    /// own budget, never the provider's limit.
    #[must_use]
    pub fn of(error: &crate::chat::ChatError) -> Self {
        use crate::chat::ChatError;
        fn ran_out_of_time(words: &str) -> bool {
            let words = words.to_ascii_lowercase();
            [
                "timed out",
                "timed-out",
                "time out",
                "time-out",
                "timeout",
                "deadline",
                "time budget",
            ]
            .iter()
            .any(|word| words.contains(word))
        }
        match error.cause() {
            ChatError::RateLimited(detail) => {
                if detail.attempts == 0 {
                    Self::Other
                } else {
                    Self::RateLimited
                }
            }
            ChatError::Status { status, body } => {
                if *status == 408 || *status == 504 || (*status >= 500 && ran_out_of_time(body)) {
                    Self::Timeout
                } else if (400..500).contains(status) {
                    Self::Refused
                } else {
                    Self::Other
                }
            }
            ChatError::Transport(detail) => {
                if ran_out_of_time(detail) {
                    Self::Timeout
                } else {
                    Self::Other
                }
            }
            _ => Self::Other,
        }
    }
}

/// One view's place in [`RefreshSchedule`].
#[derive(Debug)]
struct Slot {
    /// When the view may next be refreshed.
    next_at: Instant,
    /// Failed refreshes in a row.
    failures: u32,
    /// How the last completed refresh failed, when it did (`#2582`): cleared by a success,
    /// by this server's own budget refusing, and by a failure nobody classified, so blame
    /// always names the latest thing this view's refresh did.
    last_failure: Option<RefreshFailure>,
    /// Whether a refresh scheduled by [`RefreshSchedule::try_schedule`] is still under way.
    in_flight: bool,
}

impl RefreshSchedule {
    /// Nothing scheduled yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A schedule at a configured cadence (`[ingest] refresh_seconds`).
    #[must_use]
    pub fn every(every: Duration) -> Self {
        Self {
            every,
            ..Self::default()
        }
    }

    /// Whether a refresh of `view` may start now; when it may, this attempt is the one
    /// scheduled, and the next may not start for [`REFRESH_EVERY`] (or the back-off a failure
    /// sets). Atomic, so two page reads at once schedule one refresh.
    #[must_use]
    pub fn try_schedule(&self, view: &RefreshKey) -> bool {
        let now = Instant::now();
        let mut inner = self.lock();
        match inner.get_mut(view) {
            Some(slot) if slot.next_at > now => false,
            Some(slot) => {
                slot.next_at = now + self.every;
                slot.in_flight = true;
                true
            }
            None => {
                inner.insert(
                    view.clone(),
                    Slot {
                        next_at: now + self.every,
                        failures: 0,
                        last_failure: None,
                        in_flight: true,
                    },
                );
                true
            }
        }
    }

    /// Note how the refresh of `view` begun by [`Self::try_schedule`] ended: a success clears
    /// its back-off; a failure backs the next attempt off, doubling to [`REFRESH_BACKOFF_MAX`].
    pub fn note_outcome(&self, view: &RefreshKey, answered: bool) {
        let now = Instant::now();
        let mut inner = self.lock();
        let slot = inner.entry(view.clone()).or_insert(Slot {
            next_at: now + self.every,
            failures: 0,
            last_failure: None,
            in_flight: false,
        });
        slot.in_flight = false;
        if answered {
            slot.failures = 0;
            slot.last_failure = None;
            return;
        }
        // A failure nobody classifies (no `note_failure` after this) blames nobody: the
        // previous failure's kind described an older read, not this one (`#2582`).
        slot.last_failure = None;
        slot.failures = slot.failures.saturating_add(1);
        let shift = slot.failures.saturating_sub(1).min(16);
        // `#3235`: the back-off doesn't scale with the reconciliation
        // cadence. Hourly refresh with a back-off of twice that meant one
        // failure silenced a view for two hours, and eight on a deployment
        // cranked to four; a failed read retries on its own short schedule,
        // and only a success earns the long quiet.
        let backoff = REFRESH_BACKOFF_BASE
            .saturating_mul(1u32 << shift)
            .min(REFRESH_BACKOFF_MAX);
        slot.next_at = now + backoff;
    }

    /// Note that the budget refused the refresh of `view` without sending it: it is due
    /// again after [`REFUSAL_RETRY_BASE`], doubling to [`REFUSAL_RETRY_MAX`] — the window
    /// that refused it slides within the minute, unlike a provider failure's back-off.
    /// A success ([`Self::note_outcome`]) clears the count. `#1715
    /// vibe-talk-refresh-refused-stale-page`.
    pub fn note_refusal(&self, view: &RefreshKey) {
        let now = Instant::now();
        let mut inner = self.lock();
        let slot = inner.entry(view.clone()).or_insert(Slot {
            next_at: now + REFUSAL_RETRY_BASE,
            failures: 0,
            last_failure: None,
            in_flight: false,
        });
        // `#3219`: never sent because the shared budget had no room, which the
        // provider's own limits taught it. The copy is stale for a reason the
        // reader must see, not silently current; the words say waiting to
        // re-read, never that the provider refused this read.
        slot.last_failure = Some(RefreshFailure::RateLimited);
        slot.in_flight = false;
        slot.failures = slot.failures.saturating_add(1);
        let shift = slot.failures.saturating_sub(1).min(16);
        let wait = REFUSAL_RETRY_BASE
            .saturating_mul(1u32 << shift)
            .min(REFUSAL_RETRY_MAX);
        slot.next_at = now + wait;
    }

    /// Note how `view`'s last refresh failed, for [`Self::stale_reason`]: call after
    /// [`Self::note_outcome`] with `false`, which clears any older kind first, so the blame
    /// always names the latest completed refresh of this view alone (`#2582`).
    pub fn note_failure(&self, view: &RefreshKey, kind: RefreshFailure) {
        let now = Instant::now();
        let mut inner = self.lock();
        let slot = inner.entry(view.clone()).or_insert(Slot {
            next_at: now + self.every,
            failures: 0,
            last_failure: None,
            in_flight: false,
        });
        slot.last_failure = Some(kind);
        slot.in_flight = false;
    }

    /// Why a page of `view` answered from this server's copy is old, when this schedule
    /// knows (`#2582 freshness-pill-blames-provider`): the latest completed refresh's
    /// failure kind, else a refresh under way, else nothing to say. A view with no slot
    /// has never been scheduled here, which the server says (and logs, throttled by
    /// [`Self::should_log_not_scheduled`]).
    #[must_use]
    pub fn stale_reason(&self, view: &RefreshKey) -> Option<StaleReason> {
        let inner = self.lock();
        let Some(slot) = inner.get(view) else {
            return Some(StaleReason::NotScheduled);
        };
        match slot.last_failure {
            Some(RefreshFailure::Timeout) => return Some(StaleReason::ProviderTimeout),
            Some(RefreshFailure::RateLimited) => return Some(StaleReason::ProviderRateLimited),
            Some(RefreshFailure::Refused) => return Some(StaleReason::ProviderRefused),
            Some(RefreshFailure::Other) | None => {}
        }
        if slot.in_flight {
            return Some(StaleReason::Refreshing);
        }
        None
    }

    /// Whether `view`'s not-scheduled note may be logged at `now`: at most once per view
    /// per hour (`#2582`). The instant is the caller's, so a test ages it without waiting.
    #[must_use]
    pub fn should_log_not_scheduled(&self, view: &RefreshKey, now: Instant) -> bool {
        let mut notes = self
            .not_scheduled_notes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match notes.get(view) {
            Some(last)
                if now
                    .checked_duration_since(*last)
                    .is_some_and(|ago| ago < Duration::from_secs(3600)) =>
            {
                false
            }
            _ => {
                notes.insert(view.clone(), now);
                true
            }
        }
    }

    /// When a refresh of `view` may next start: `None` when one may start now (nothing
    /// scheduled, or its instant has come). A retry waits until this instant — a
    /// condition on the schedule, not a poll of it. `#1715
    /// vibe-talk-refresh-refused-stale-page`.
    #[must_use]
    pub fn next_due(&self, view: &RefreshKey) -> Option<Instant> {
        let now = Instant::now();
        self.lock()
            .get(view)
            .map(|slot| slot.next_at)
            .filter(|next_at| *next_at > now)
    }

    /// Wait until a refresh of `view` is due, re-reading [`Self::next_due`] as it waits:
    /// a back-off noted meanwhile extends the wait, and a test ageing the schedule
    /// ([`Self::age`]) shortens it — sleeping once to a captured instant would do
    /// neither. Wakes at most a second late. `#2280` S2.
    pub async fn wait_until_due(&self, view: &RefreshKey) {
        loop {
            let Some(due) = self.next_due(view) else {
                return;
            };
            let wake = tokio::time::Instant::from_std(due)
                .min(tokio::time::Instant::now() + Duration::from_secs(1));
            tokio::time::sleep_until(wake).await;
        }
    }

    /// One of [`MAX_RETRY_FETCHES`] retry fetches across every channel. Hold it only
    /// around the fetch itself, never while waiting to be due.
    ///
    /// # Panics
    ///
    /// Panics if the permits were closed, which nothing does: they live as long as the
    /// schedule, which lives as long as the server.
    pub async fn retry_permit(&self) -> tokio::sync::OwnedSemaphorePermit {
        self.retry_permits
            .clone()
            .acquire_owned()
            .await
            .expect("retry permits are never closed")
    }

    /// Whether a refresh of `view` may start now, without scheduling one. For tests.
    #[doc(hidden)]
    #[must_use]
    pub fn is_due(&self, view: &RefreshKey) -> bool {
        let now = Instant::now();
        self.lock().get(view).is_none_or(|slot| slot.next_at <= now)
    }

    /// Make every view's next refresh `by` sooner. For tests of the back-off.
    #[doc(hidden)]
    pub fn age(&self, by: Duration) {
        for slot in self.lock().values_mut() {
            slot.next_at = slot.next_at.checked_sub(by).unwrap_or(slot.next_at);
        }
    }

    /// Forget every view's schedule: an erased copy refills on its next
    /// read, not when a pre-erase slot comes due (`#3204`).
    pub fn clear(&self) {
        self.lock().clear();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<RefreshKey, Slot>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// How long an upstream read begun behind an answer from the cache answers the next read after it.
/// The page reads again 3 s and then 10 s after such an answer, so the second of those finds a
/// read that landed at any time after the first.
pub const LANDED_KEPT: Duration = Duration::from_secs(15);

/// Whether a timeline read is answered from the cache first when it holds anything of the view:
/// the page's own reads of a view's newest end, or of what changed since a cursor, including the
/// newest page a step back reads for its cursor (`older`, `search`) and All's counts read
/// (`counts`, `#650 cache-first-older-reads`: the page counts a counts read done only when it is
/// not the server's copy, so it asks once more soon after one, and takes what landed behind it),
/// and the reads placing a live message (`place`, `reply-place`, `#2849`
/// residual: held rows dated at once, root or no root, with the provider
/// read behind the answer correcting it by live event), and an HTTP
/// timeline read that arrived untagged (`page-untagged`, `#3204`). Not a step back itself (`before`), which `crate::ops` answers from the file when it
/// can; not the server's own reads (naming, a tool, the live poller), which keep their own rules
/// — except a Discuss catch-up (`discuss`), answered from this server's copy by design. "Older
/// threads…" (`threads`) only when the cache's answer knows the way back ([`answers`]).
#[must_use]
pub fn eligible(request: &TimelineRequest) -> bool {
    use ReadReason as R;
    request.before.is_none()
        && matches!(
            ReadReason::current(),
            R::Enter
                | R::Poll
                | R::Live
                | R::Mutation
                | R::Visible
                | R::Reset
                | R::Replay
                | R::Pull
                | R::Expired
                | R::Side
                | R::Threads
                | R::Older
                | R::Search
                | R::Counts
                | R::Discuss
                | R::Place
                | R::ReplyPlace
                | R::PageUntagged
        )
}

/// Whether what the cache holds answers `request`: anything of its view, except that "Older
/// threads…" (`reason=threads`) asks for the thread list's way back, which only an upstream list
/// gives — unless the answer is the dated, cursorless "older threads are being read" page
/// (`being_read`, `#2848 cache-miss-at-once`): the one behind read it starts publishes the
/// older threads and their way back by live event, so the page folds them with no further
/// request and the missing cursor is what the event supplies.
#[must_use]
pub fn answers(request: &TimelineRequest, next_before: Option<&str>, being_read: bool) -> bool {
    !(request.view == TimelineView::Threads
        && ReadReason::current() == ReadReason::Threads
        && next_before.is_none()
        && !being_read)
}

/// Where a request's read was answered from, for its access line (`served_from`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The cache, by its serve rule: proven what the provider would say now (`#384 cache-serve`).
    Cache,
    /// The cache, first, with the upstream read behind the answer (this module).
    CacheFirst,
    /// The cache, for a live-fed channel's thread list between upstream reads (`#614`).
    LiveFed,
    /// An upstream read begun behind an earlier answer from the cache ([`Landed`]).
    Landed,
    /// The cache, for a step back from a page it answered, its claims proving the step whole,
    /// with the provider's step read behind it when it could correct anything. `#650
    /// cache-first-older-reads` (`crate::ops`).
    Older,
    /// The cache, for a step back it could not prove whole: the covered suffix below the
    /// page, always saying there is more, with the provider's step read behind it when
    /// the walk can reach it. `#2066 vibe-talk-page-freeze` (`crate::ops`).
    OlderPartial,
    /// No rows yet: a repeat of a step back while this server's one walk of the view runs, or
    /// while a failed walk backs the view off. Answered at once, no read begun: the page
    /// waits for the stream's `older` event (`older_pending`), or says the fetch failed.
    /// `#2264 vibe-talk-all-view-older-load-stuck`.
    OlderPending,
    /// No rows at all: a step back whose provider read outlasted its bounded wait and
    /// whose cache held nothing servable below the cursor — an empty page saying there
    /// is more, at the same cursor, while the read fills the cache behind it. Split
    /// from [`Source::Older`] so the log never calls an empty answer a cache answer
    /// (`#2066 vibe-talk-page-freeze`).
    OlderEmpty,
    /// The cache alone, for a message and its neighbours (`around`): never a read upstream,
    /// before the answer or behind it, held or not. `#2426 vibe-talk-sparse-loading-program`.
    Around,
    /// The provider, read for this request.
    Upstream,
    /// The cache, after the provider failed the read or kept it waiting (`#611`).
    StandIn,
    /// Speech preparation: every message from this server (cache or recent memory), no fetch.
    Held,
    /// Speech preparation: at least one message fetched from the provider.
    Fetched,
}

impl Source {
    /// The word the access line uses.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cache => "cache",
            Self::CacheFirst => "cache-first",
            Self::LiveFed => "live-fed",
            Self::Landed => "landed",
            Self::Older => "cache-older",
            Self::OlderPartial => "cache-older-partial",
            Self::OlderEmpty => "cache-older-empty",
            Self::OlderPending => "cache-older-pending",
            Self::Around => "cache-around",
            Self::Upstream => "upstream",
            Self::StandIn => "stand-in",
            Self::Held => "held",
            Self::Fetched => "fetched",
        }
    }
}

tokio::task_local! {
    static SOURCE: Arc<Mutex<Option<Source>>>;
}

/// Run `work`, and hand back where the read it made was answered from, as [`note`] noted it.
pub async fn noting<F: Future>(work: F) -> (F::Output, Option<Source>) {
    let slot = Arc::new(Mutex::new(None));
    let output = SOURCE.scope(Arc::clone(&slot), work).await;
    let source = *slot.lock().unwrap_or_else(PoisonError::into_inner);
    (output, source)
}

/// Note where the request being served had its read answered from; the last note stands. Outside
/// [`noting`], nothing.
pub fn note(source: Source) {
    let _ = SOURCE.try_with(|slot| {
        *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(source);
    });
}

/// An upstream read that answered after its request had been answered from the cache.
#[derive(Clone, Debug)]
pub struct LandedRead {
    /// Its page, raw as the provider answered it, already offered to the cache.
    pub page: TimelinePage,
    /// The generic position a catch-up read reached.
    pub position: Option<GenericPosition>,
    /// When the read began, on this server's clock: the page's version.
    pub began_ms: i64,
    /// When the read began, for what speech preparation remembers of it.
    pub fetch_began: Instant,
}

/// What an upstream read begun behind an answer from the cache ended with, for the next read.
#[derive(Debug)]
pub enum LandedAnswer {
    /// Its page.
    Page(Box<LandedRead>),
    /// A failure the cache may not stand in for: an expired cursor, an access answer, a
    /// provider's own refusal. The next read answers with it, as it would have read it itself.
    Refused(crate::ops::OpError),
}

/// Upstream reads begun behind answers from the cache, each kept for [`LANDED_KEPT`] for the one
/// next read of the same view from the same cursor; and when each view was last read upstream.
/// Memory only, one entry per view read: a channel taken off the list is refused before this is
/// asked, and the storage purge clears it, and refuses what a read running across the purge would
/// keep.
#[derive(Debug, Default)]
pub struct Landed {
    inner: Mutex<Inner>,
    /// Woken when a read is kept: a waiter proving a behind read landed waits on this
    /// event, never on a poll (`#2845 discord-all-cache-answer`).
    kept: tokio::sync::Notify,
}

#[derive(Debug, Default)]
struct Inner {
    /// Moved by every purge: a read begun before it keeps nothing.
    generation: u64,
    reads: HashMap<RefreshKey, Kept>,
    /// By [`RefreshKey::view`]: when the latest upstream read of the view that answered began, by
    /// the message cache's clock.
    read_ms: HashMap<RefreshKey, i64>,
}

/// One landed read: when it landed, the cursor it continued from, how it ended, and how long it
/// answers the next read for.
#[derive(Debug)]
struct Kept {
    at: Instant,
    after: Option<String>,
    answer: LandedAnswer,
    kept_for: Duration,
    /// Kept past [`LANDED_KEPT`] for a no-copy episode (`#3204`): only a
    /// miss answer may take it, so a copy that has since filled is never
    /// passed over for the older landed page.
    miss_only: bool,
}

impl Landed {
    /// Nothing kept yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Now: hand it to [`Self::keep`] from a read begun now, so a purge in between keeps nothing.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.inner().generation
    }

    /// Keep `answer`, how the read `key` names from the cursor `after` ended, begun at
    /// `generation`; nothing when a purge came since.
    pub fn keep(
        &self,
        key: RefreshKey,
        after: Option<String>,
        generation: u64,
        answer: LandedAnswer,
    ) {
        self.keep_for(key, after, generation, answer, LANDED_KEPT);
    }

    /// [`Self::keep_for`] for a no-copy episode: the page survives to the
    /// next ordinary poll, but only a miss may take it ([`Self::take_miss`]).
    pub fn keep_for_miss(
        &self,
        key: RefreshKey,
        after: Option<String>,
        generation: u64,
        answer: LandedAnswer,
        kept_for: Duration,
    ) {
        self.keep_inner(key, after, generation, answer, kept_for, true);
    }

    /// [`Self::keep`], answering the next read for `kept_for` rather than [`LANDED_KEPT`]: an
    /// older step's walk that outlasted its request ([`OLDER_KEPT`]), which the page takes when
    /// the stream says it landed, however long the page took to hear it. `#2264
    /// vibe-talk-all-view-older-load-stuck`.
    pub fn keep_for(
        &self,
        key: RefreshKey,
        after: Option<String>,
        generation: u64,
        answer: LandedAnswer,
        kept_for: Duration,
    ) {
        self.keep_inner(key, after, generation, answer, kept_for, false);
    }

    fn keep_inner(
        &self,
        key: RefreshKey,
        after: Option<String>,
        generation: u64,
        answer: LandedAnswer,
        kept_for: Duration,
        miss_only: bool,
    ) {
        let mut inner = self.inner();
        if inner.generation != generation {
            return;
        }
        inner
            .reads
            .retain(|_, kept| kept.at.elapsed() < kept.kept_for);
        inner.reads.insert(
            key,
            Kept {
                at: Instant::now(),
                after,
                answer,
                kept_for,
                miss_only,
            },
        );
        drop(inner);
        self.kept.notify_one();
    }

    /// A future that completes when the next read is kept ([`Self::keep_for`]): take it
    /// before the read whose landing is awaited, so the keep cannot slip past.
    pub fn kept_notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.kept.notified()
    }

    /// Take how the read `key` names from the cursor `after` ended, when it landed within
    /// [`LANDED_KEPT`]: once. Another reader, a tab of its own, reads for itself.
    #[must_use]
    pub fn take(&self, key: &RefreshKey, after: Option<&str>) -> Option<LandedAnswer> {
        self.take_where(key, after, false)
    }

    /// [`Self::take`] for a miss answer, which may also take a page kept
    /// for a no-copy episode ([`Self::keep_for_miss`]).
    #[must_use]
    pub fn take_miss(&self, key: &RefreshKey, after: Option<&str>) -> Option<LandedAnswer> {
        self.take_where(key, after, true)
    }

    fn take_where(
        &self,
        key: &RefreshKey,
        after: Option<&str>,
        miss: bool,
    ) -> Option<LandedAnswer> {
        let mut inner = self.inner();
        let fits = inner.reads.get(key).is_some_and(|kept| {
            (miss || !kept.miss_only)
                && kept.at.elapsed() < kept.kept_for
                && kept.after.as_deref() == after
        });
        if fits {
            inner.reads.remove(key).map(|kept| kept.answer)
        } else {
            None
        }
    }

    /// Note that an upstream read of the view `view` ([`RefreshKey::view`]) begun at `began_ms`, by
    /// the message cache's clock, answered, begun at `generation`.
    pub fn note_read(&self, view: RefreshKey, began_ms: i64, generation: u64) {
        let mut inner = self.inner();
        if inner.generation != generation {
            return;
        }
        let at = inner.read_ms.entry(view).or_insert(began_ms);
        *at = (*at).max(began_ms);
    }

    /// When the latest upstream read of the view `view` that answered began ([`Self::note_read`]).
    #[must_use]
    pub fn read_ms(&self, view: &RefreshKey) -> Option<i64> {
        self.inner().read_ms.get(view).copied()
    }

    /// Forget everything kept, and keep nothing a read begun before now brings: the storage purge.
    pub fn clear(&self) {
        let mut inner = self.inner();
        inner.generation += 1;
        inner.reads.clear();
        inner.read_ms.clear();
    }

    /// Whether how the read `key` names from the cursor `after` ended is kept, without taking it.
    /// For tests that wait for a read behind an answer to land.
    #[doc(hidden)]
    #[must_use]
    pub fn holds(&self, key: &RefreshKey, after: Option<&str>) -> bool {
        self.inner()
            .reads
            .get(key)
            .is_some_and(|kept| kept.at.elapsed() < kept.kept_for && kept.after.as_deref() == after)
    }

    /// Make everything kept `by` older. For tests of what happens as it ages.
    #[doc(hidden)]
    pub fn age(&self, by: Duration) {
        for kept in self.inner().reads.values_mut() {
            kept.at = kept.at.checked_sub(by).unwrap_or(kept.at);
        }
    }
}

/// How long the answer of an older step's walk that outlasted its request answers the next step
/// from the same cursor ([`Landed::keep_for`]). `#2264 vibe-talk-all-view-older-load-stuck`.
pub const OLDER_KEPT: Duration = Duration::from_secs(120);

/// The first wait after an older walk failed, before the next step of that view may start
/// another; each further failure doubles it, to [`OLDER_BACKOFF_MAX`]. A walk that brings what
/// it read clears it. `#2264 vibe-talk-all-view-older-load-stuck`.
pub const OLDER_BACKOFF_BASE: Duration = Duration::from_secs(15);

/// The longest wait [`OLDER_BACKOFF_BASE`] doubles to.
pub const OLDER_BACKOFF_MAX: Duration = Duration::from_secs(300);

/// How many times one older walk waits out this server's own budget refusing a read before it
/// gives up, as a refresh does (`#1715 vibe-talk-refresh-refused-stale-page`).
pub const OLDER_REFUSAL_RETRIES: u32 = 4;

/// Where one view's re-list of its older history stopped (`#2264`): the provider cursor its last
/// page handed back and the oldest message time on that page, so the next re-list of the view
/// goes on from there rather than walking down from the newest page again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OlderFrontier {
    /// The provider's own cursor to read on from.
    pub cursor: String,
    /// The oldest message time the re-list reached, in Unix milliseconds: its listings are
    /// chained down to here.
    pub below_ms: i64,
    /// When the re-list's first read began, by the message cache's clock: a dropped offer after
    /// it puts its listings in doubt again, and the next re-list starts from the newest page.
    pub began_ms: i64,
}

/// This server's walks of views' older history behind step backs (`#2264
/// vibe-talk-all-view-older-load-stuck`): per view, the back-off a failed walk sets and where
/// the last re-list stopped. Memory only, one entry per view stepped back in. One walk per view
/// at a time is the message cache's backward claim, not this.
#[derive(Debug, Default)]
pub struct OlderWalks {
    inner: Mutex<HashMap<RefreshKey, OlderWalkSlot>>,
}

#[derive(Debug, Default)]
struct OlderWalkSlot {
    backed_off_until: Option<Instant>,
    failures: u32,
    frontier: Option<OlderFrontier>,
    /// The `before` cursors of steps answered pending while the view's claim was held by a read
    /// begun elsewhere: each is told when that read ends ([`OlderWalks::release`]).
    waiting: std::collections::BTreeSet<String>,
}

impl OlderWalks {
    /// Nothing walked yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<RefreshKey, OlderWalkSlot>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a failed walk of `view` backs the next one off still.
    #[must_use]
    pub fn backed_off(&self, view: &RefreshKey) -> bool {
        self.lock()
            .get(view)
            .and_then(|slot| slot.backed_off_until)
            .is_some_and(|until| until > Instant::now())
    }

    /// Note how a walk of `view` ended: a success clears its back-off; a failure sets one,
    /// doubling from [`OLDER_BACKOFF_BASE`] to [`OLDER_BACKOFF_MAX`].
    pub fn note_outcome(&self, view: &RefreshKey, ok: bool) {
        let mut inner = self.lock();
        let slot = inner.entry(view.clone()).or_default();
        if ok {
            slot.failures = 0;
            slot.backed_off_until = None;
            return;
        }
        slot.failures = slot.failures.saturating_add(1);
        let shift = slot.failures.saturating_sub(1).min(16);
        let wait = OLDER_BACKOFF_BASE
            .saturating_mul(1u32 << shift)
            .min(OLDER_BACKOFF_MAX);
        slot.backed_off_until = Some(Instant::now() + wait);
    }

    /// Where the last re-list of `view` stopped, if one did.
    #[must_use]
    pub fn frontier(&self, view: &RefreshKey) -> Option<OlderFrontier> {
        self.lock().get(view).and_then(|slot| slot.frontier.clone())
    }

    /// Record where a re-list of `view` stopped; `None` forgets it.
    pub fn set_frontier(&self, view: &RefreshKey, frontier: Option<OlderFrontier>) {
        self.lock().entry(view.clone()).or_default().frontier = frontier;
    }

    /// The view's backward claim for a walk, taken with `claim` (the message cache's
    /// [`crate::cache::sink::Sink::claim_refresh`]) under this record's lock; when another read
    /// holds it, `before` waits for that read's end instead, and `None`. Taken and released
    /// ([`Self::release`]) under the same lock, so a step either begins the walk or is told
    /// when the one running ends: never neither. `#2264`.
    pub fn claim_or_wait(
        &self,
        view: &RefreshKey,
        before: &str,
        claim: impl FnOnce() -> Option<crate::cache::sink::RefreshClaim>,
    ) -> Option<crate::cache::sink::RefreshClaim> {
        let mut inner = self.lock();
        let claimed = claim();
        if claimed.is_none() {
            inner
                .entry(view.clone())
                .or_default()
                .waiting
                .insert(before.to_owned());
        }
        claimed
    }

    /// Give up the view's backward claim, and hand back the `before` cursors of the steps that
    /// waited on it ([`Self::claim_or_wait`]), for the stream's `older` event.
    #[must_use]
    pub fn release(
        &self,
        view: &RefreshKey,
        claim: crate::cache::sink::RefreshClaim,
    ) -> Vec<String> {
        let mut inner = self.lock();
        drop(claim);
        inner
            .get_mut(view)
            .map(|slot| std::mem::take(&mut slot.waiting).into_iter().collect())
            .unwrap_or_default()
    }

    /// Make every back-off `by` shorter. For tests of the back-off.
    #[doc(hidden)]
    pub fn age(&self, by: Duration) {
        for slot in self.lock().values_mut() {
            slot.backed_off_until = slot
                .backed_off_until
                .map(|until| until.checked_sub(by).unwrap_or(until));
        }
    }
}

/// How long the `n`th wait out of a budget refusal of an older walk's read lasts: from
/// [`REFUSAL_RETRY_BASE`], doubling to [`REFUSAL_RETRY_MAX`], as a refused refresh's retry does.
#[must_use]
pub fn older_refusal_wait(attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(16);
    REFUSAL_RETRY_BASE
        .saturating_mul(1u32 << shift)
        .min(REFUSAL_RETRY_MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ChannelId;

    fn key() -> RefreshKey {
        RefreshKey::timeline(ChannelId("C1".to_owned()), TimelineView::Flat, None, 50)
    }

    fn view() -> RefreshKey {
        RefreshKey::view(ChannelId("C1".to_owned()), TimelineView::Flat, None)
    }

    fn read() -> LandedAnswer {
        LandedAnswer::Page(Box::new(LandedRead {
            page: TimelinePage::default(),
            position: None,
            began_ms: 7,
            fetch_began: Instant::now(),
        }))
    }

    #[test]
    fn a_landed_read_answers_the_same_cursor_once_until_it_is_too_old() {
        let landed = Landed::new();
        let now = landed.generation();
        landed.keep(key(), Some("c1".to_owned()), now, read());
        assert!(landed.take(&key(), None).is_none(), "another cursor");
        assert!(landed.take(&key(), Some("c2")).is_none(), "another cursor");
        assert!(landed.take(&key(), Some("c1")).is_some());
        assert!(landed.take(&key(), Some("c1")).is_none(), "once");
        landed.keep(key(), Some("c1".to_owned()), now, read());
        landed.age(LANDED_KEPT);
        assert!(landed.take(&key(), Some("c1")).is_none(), "too old");
    }

    #[test]
    fn the_purge_forgets_what_landed_and_refuses_what_lands_across_it() {
        let landed = Landed::new();
        let before = landed.generation();
        landed.keep(key(), None, before, read());
        landed.note_read(view(), 5, before);
        landed.clear();
        assert!(landed.take(&key(), None).is_none());
        assert_eq!(landed.read_ms(&view()), None);
        landed.keep(key(), None, before, read());
        landed.note_read(view(), 6, before);
        assert!(
            landed.take(&key(), None).is_none(),
            "begun before the purge"
        );
        assert_eq!(landed.read_ms(&view()), None);
    }

    #[test]
    fn the_latest_read_of_a_view_is_the_latest_begun() {
        let landed = Landed::new();
        let now = landed.generation();
        landed.note_read(view(), 9, now);
        landed.note_read(view(), 7, now);
        assert_eq!(landed.read_ms(&view()), Some(9));
    }

    #[test]
    fn a_view_refreshes_once_per_period_however_often_it_is_read() {
        let schedule = RefreshSchedule::new();
        assert!(schedule.try_schedule(&view()), "the first refresh");
        assert!(!schedule.try_schedule(&view()), "a read a moment later");
        schedule.age(REFRESH_EVERY);
        assert!(schedule.try_schedule(&view()), "one period on");
    }

    #[test]
    fn a_failed_refresh_backs_off_and_a_success_clears_it() {
        let schedule = RefreshSchedule::new();
        assert!(schedule.try_schedule(&view()));
        schedule.note_outcome(&view(), false);
        assert!(
            !schedule.try_schedule(&view()),
            "backed off straight after a failure"
        );
        // `#3235`: the back-off is its own short schedule, never twice the
        // hourly reconciliation cadence.
        schedule.age(REFRESH_BACKOFF_BASE);
        assert!(schedule.try_schedule(&view()), "the back-off ends");
        schedule.note_outcome(&view(), true);
        schedule.age(REFRESH_EVERY);
        assert!(
            schedule.try_schedule(&view()),
            "success cleared the back-off"
        );
    }

    fn limited(attempts: u32) -> crate::chat::ChatError {
        crate::chat::ChatError::RateLimited(crate::chat::RateLimitExhausted {
            provider: "example",
            route: "GET /timeline".to_owned(),
            attempts,
            waited: Duration::from_secs(1),
            budget: Duration::from_secs(2),
            retry_after: Duration::from_secs(1),
            global: false,
        })
    }

    #[test]
    fn only_a_sent_read_that_ran_out_of_time_is_a_provider_timeout() {
        // `#2582 freshness-pill-blames-provider`: the blame the page may show starts here, in
        // what this channel's own last refresh actually did.
        use crate::chat::ChatError;
        assert_eq!(
            RefreshFailure::of(&ChatError::Transport("operation timed out".to_owned())),
            RefreshFailure::Timeout
        );
        assert_eq!(
            RefreshFailure::of(&ChatError::time_budget_spent("the timeline")),
            RefreshFailure::Timeout
        );
        assert_eq!(
            RefreshFailure::of(&ChatError::Status {
                status: 408,
                body: String::new()
            }),
            RefreshFailure::Timeout
        );
        assert_eq!(
            RefreshFailure::of(&ChatError::Status {
                status: 504,
                body: String::new()
            }),
            RefreshFailure::Timeout
        );
        assert_eq!(
            RefreshFailure::of(&ChatError::Status {
                status: 502,
                body: "history read timed out".to_owned()
            }),
            RefreshFailure::Timeout
        );
        assert_eq!(
            RefreshFailure::of(
                &ChatError::Transport("operation timed out".to_owned()).with_provider("example")
            ),
            RefreshFailure::Timeout,
            "a provider label hid the timeout"
        );
        // Sent, and answered or unreachable without running out of time: no timeout blame.
        assert_eq!(
            RefreshFailure::of(&ChatError::Status {
                status: 502,
                body: "upstream exited".to_owned()
            }),
            RefreshFailure::Other
        );
        assert_eq!(
            RefreshFailure::of(&ChatError::Transport("connection reset".to_owned())),
            RefreshFailure::Other
        );
        // The provider saying no is a refusal; this server refusing is not the provider at all.
        assert_eq!(
            RefreshFailure::of(&ChatError::Status {
                status: 403,
                body: String::new()
            }),
            RefreshFailure::Refused
        );
        assert_eq!(
            RefreshFailure::of(&ChatError::Refused("budget".to_owned())),
            RefreshFailure::Other
        );
        // A limit the provider imposed was waited out; one never sent was this server's budget.
        assert_eq!(RefreshFailure::of(&limited(2)), RefreshFailure::RateLimited);
        assert_eq!(RefreshFailure::of(&limited(0)), RefreshFailure::Other);
    }

    #[test]
    fn a_stale_reason_names_only_this_views_own_last_refresh() {
        use crate::threads::StaleReason;
        let schedule = RefreshSchedule::new();
        let other = RefreshKey::view(ChannelId("C2".to_owned()), TimelineView::Flat, None);
        // Never scheduled: the server says so, and another channel's timeout says nothing here.
        assert_eq!(
            schedule.stale_reason(&view()),
            Some(StaleReason::NotScheduled)
        );
        assert!(schedule.try_schedule(&view()));
        assert_eq!(
            schedule.stale_reason(&view()),
            Some(StaleReason::Refreshing)
        );
        schedule.note_failure(&view(), RefreshFailure::Timeout);
        assert_eq!(
            schedule.stale_reason(&view()),
            Some(StaleReason::ProviderTimeout)
        );
        assert_eq!(
            schedule.stale_reason(&other),
            Some(StaleReason::NotScheduled),
            "one channel's timeout blamed another channel"
        );
        // A later success, refusal or different failure supersedes the old timeout.
        schedule.note_outcome(&view(), true);
        assert_eq!(
            schedule.stale_reason(&view()),
            None,
            "an old timeout still blamed after a success"
        );
        schedule.note_failure(&view(), RefreshFailure::Timeout);
        schedule.note_refusal(&view());
        assert_eq!(
            schedule.stale_reason(&view()),
            Some(StaleReason::ProviderRateLimited),
            "a budget refusal kept the timeout's blame, or said nothing at all (`#3219`)"
        );
        schedule.note_failure(&view(), RefreshFailure::RateLimited);
        assert_eq!(
            schedule.stale_reason(&view()),
            Some(StaleReason::ProviderRateLimited)
        );
        schedule.note_failure(&view(), RefreshFailure::Refused);
        assert_eq!(
            schedule.stale_reason(&view()),
            Some(StaleReason::ProviderRefused)
        );
        schedule.note_failure(&view(), RefreshFailure::Other);
        assert_eq!(schedule.stale_reason(&view()), None);
    }

    #[test]
    fn a_not_scheduled_note_logs_once_per_view_per_hour_on_an_injected_clock() {
        // `#2582`: no wall-clock waits; the throttle reads the instant it is handed.
        let schedule = RefreshSchedule::new();
        let other = RefreshKey::view(ChannelId("C2".to_owned()), TimelineView::Flat, None);
        let t0 = Instant::now();
        assert!(
            schedule.should_log_not_scheduled(&view(), t0),
            "the first note"
        );
        assert!(
            !schedule.should_log_not_scheduled(&view(), t0 + Duration::from_secs(59 * 60)),
            "inside the hour"
        );
        assert!(
            schedule.should_log_not_scheduled(&other, t0 + Duration::from_secs(59 * 60)),
            "another channel has its own hour"
        );
        assert!(
            schedule.should_log_not_scheduled(&view(), t0 + Duration::from_secs(61 * 60)),
            "the hour is over"
        );
    }

    #[test]
    fn a_budget_refused_refresh_is_due_again_in_seconds_and_a_success_clears_it() {
        // `#1715 vibe-talk-refresh-refused-stale-page`: a refusal by this server's own
        // budget is not a provider failure — the window slides within the minute, so
        // the retry is due in seconds, and a success clears the refusal count.
        let schedule = RefreshSchedule::new();
        assert!(schedule.try_schedule(&view()));
        schedule.note_refusal(&view());
        assert!(!schedule.is_due(&view()), "not at once");
        let due = schedule.next_due(&view()).expect("a due instant");
        assert!(
            due.duration_since(Instant::now()) <= REFUSAL_RETRY_BASE,
            "due within the first refusal retry, not the failure back-off"
        );
        schedule.age(REFUSAL_RETRY_BASE);
        assert!(schedule.is_due(&view()), "the refusal retry came");
        assert!(schedule.try_schedule(&view()), "the retry starts");
        schedule.note_outcome(&view(), true);
        schedule.age(REFRESH_EVERY);
        assert!(schedule.try_schedule(&view()), "success cleared it");
    }

    #[tokio::test]
    async fn a_discuss_read_is_answered_from_the_cache_first_and_a_step_back_is_not() {
        // `#1316 catchup-side-agent`: the newest page of a catch-up comes from this
        // server's copy; a step back keeps the older-reads rules, and the server's
        // other reads keep theirs.
        let newest = TimelineRequest::default();
        let step_back = TimelineRequest {
            before: Some("cursor".to_owned()),
            ..TimelineRequest::default()
        };
        let discuss_newest = ReadReason::Discuss.scope(async { eligible(&newest) }).await;
        let discuss_step = ReadReason::Discuss
            .scope(async { eligible(&step_back) })
            .await;
        let summary_newest = ReadReason::SummaryWindow
            .scope(async { eligible(&newest) })
            .await;
        assert!(discuss_newest, "a catch-up's newest page");
        assert!(!discuss_step, "a catch-up's step back");
        assert!(!summary_newest, "a summary's window keeps its own rules");
    }

    #[tokio::test]
    async fn the_last_note_stands_and_none_outside() {
        note(Source::Upstream);
        let ((), source) = noting(async {
            note(Source::CacheFirst);
            note(Source::Landed);
        })
        .await;
        assert_eq!(source, Some(Source::Landed));
        let ((), source) = noting(async {}).await;
        assert_eq!(source, None);
    }
}
