//! One Slack read budget, shared by priority. `#611 timeline-read-failures`.
//!
//! # Why this exists
//!
//! Slack limits each Web API method per workspace (`conversations.history` and
//! `conversations.replies` are tier 3, about fifty requests a minute), and every reader of a
//! channel spends the same allowance: the page, the live poller and relist, thread naming and
//! summaries, and the message cache's backfill. Before this, each request waited out its own rate
//! limit and the others kept sending into it; backfill held off only once Slack had already
//! refused someone (`#602 history-settings-and-limits`), by which time a page's read had failed.
//! With full backfill on, the owner's page failed one timeline read in three.
//!
//! # What it does
//!
//! Every request is counted against its method over the last minute, with its priority, from what
//! it is for ([`crate::read_reason::ReadReason`]):
//!
//! * **write** — a post, a read mark, and the read a post makes first (see "Writes first" below);
//! * **interactive** — the page's reads, speech, a voice agent's tools, and anything that says
//!   nothing of what it is for (an untagged request may be a person's);
//! * **live** — the live poller, relist, the reachability probe, the reply-mark check;
//! * **page** — the page's background poll and its thread pane (`poll`, `side`): the reads the
//!   message cache stands in for, capped at half of each method's ceiling so they cannot spend
//!   the room live work and a person's read need (`#1682 slack-rate-limit-budget`);
//! * **background** — thread naming and a summary's window;
//! * **crawl** — backfill and the shadow's check.
//!
//! Crawl work yields: once everyone else has sent [`CRAWL_YIELD_AT`] requests of a method in the
//! last minute, backfill holds off it ([`Sent::crawl_wait`], read through `crawl_hold` before each
//! of its reads), and a crawl request that asks anyway fails at once as a rate limit, without being
//! sent or counted as Slack having refused it. And once Slack has answered a method with a
//! `Retry-After`, nobody sends it again before that runs out: crawl work fails at once, and every
//! other request waits for it within its own budget, as each used to wait for its own. Nothing but
//! crawl work is refused by a count, so a person's request, live work and naming never are.
//!
//! The ceilings are this server's own, set below Slack's published tier 3 floor; the counts are
//! per process, which is per workspace in every deployment this serves.
//!
//! # Writes first (`#699 vt-send-priority`)
//!
//! A transport in front of Slack may limit the account as a whole rather than each method: one
//! token bucket for every call it makes, from every host. Then a refused read means the next post
//! will be refused too, and every background read sent meanwhile takes a token a post was waiting
//! for. Measured on 2026-10-29: one send took 35 s, 30 of them in its own read of the thread it was
//! posting into, refused three times behind a ten-second `Retry-After` while the live poller,
//! relist and older-page reads kept the bucket empty.
//!
//! So a **write** (a post, a read mark: [`is_write`]) and the reads a post makes first
//! ([`ReadReason::Write`]) come before everything else: they never wait out a `Retry-After`
//! another request was given, and when refused themselves they try again on their own short
//! schedule ([`write_retry_wait`]). And while the provider is **limiting** (it answered any method
//! with a rate limit in the last [`LIMITING_WINDOW`]), the reads that drain the bucket
//! ([`gives_way`]: `conversations.history` and `conversations.replies`) give way
//! ([`while_limiting`]): naming and crawl work pause; live work makes one try, never waiting out a
//! `Retry-After`, and pauses while a send is in flight; a read the message cache would answer in
//! the provider's place fails at once without being sent; and a person's read holds while a send
//! is in flight. A paused read says to come back in at most [`PAUSE_RETRY_AFTER`]. Author and
//! channel lookups are never paused: they are few, and a failed one is remembered for minutes.
//! The minute's report says how many requests were writes and how many reads were paused.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::Duration;

use tokio::time::Instant;

use crate::read_reason::ReadReason;

/// The window the counts are kept over.
pub const WINDOW: Duration = Duration::from_secs(60);
/// Backfill and the shadow's check hold off a method while everyone else together has sent this
/// many of it in the last minute: half of Slack's tier 3 floor. Backfill's own pace
/// (`backfill_requests_per_minute`, twenty unless set) bounds its own share, so the two together
/// stay under the floor.
pub const CRAWL_YIELD_AT: usize = 25;
/// How long after a rate limit on any method the provider counts as limiting.
pub const LIMITING_WINDOW: Duration = Duration::from_secs(60);
/// The most a paused read says to wait before trying again: the limiting window moves on with
/// every rate limit, and a live poller that waited it out would go silent while it lasts.
pub const PAUSE_RETRY_AFTER: Duration = Duration::from_secs(10);
/// The reads that give way to writes while the provider is limiting.
const GIVES_WAY: [&str; 2] = ["conversations.history", "conversations.replies"];
/// The longest a person's read holds for a send in flight while the provider is limiting.
pub const WRITE_HOLD: Duration = Duration::from_secs(10);
/// How many times one write may be sent before a rate limit is declared unclearable: more than a
/// read, because each try is short.
pub const MAX_WRITE_ATTEMPTS: u32 = 12;
/// The waits between a refused write's tries, the last repeated; each no longer than the
/// `Retry-After` it was given.
const WRITE_RETRY_STEPS: [Duration; 5] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(1),
    Duration::from_secs(2),
];

/// The Web API methods that change something on the owner's behalf. `#699 vt-send-priority`.
const WRITE_METHODS: [&str; 6] = [
    "chat.postMessage",
    "chat.update",
    "chat.delete",
    "reactions.add",
    "reactions.remove",
    "conversations.mark",
];

/// Whether `method` is a write ([`Priority::Write`]).
#[must_use]
pub fn is_write(method: &str) -> bool {
    WRITE_METHODS.contains(&method)
}

tokio::task_local! {
    /// When the read being made stops waiting for room: its time budget. `#2433
    /// slack-timeline-budget-drops-reads`; see [`within`].
    static READ_DEADLINE: Instant;
}

/// Run `work` as one read with a time budget ending at `deadline` (`#2433
/// slack-timeline-budget-drops-reads`).
///
/// Time spent waiting for room (this server's ceiling, a `Retry-After`) is the budget's to
/// spend: a request whose wait would end past the deadline is refused at once, without being
/// sent, as a rate limit (so a Flat read leaves that thread, and the ones after it, owed to the
/// next read), and a Flat read starts no costly thread read once the deadline has passed. A
/// request already sent always runs to its answer. So the budget ends a read by what it does
/// next, never by cancelling a request in flight, which used to throw away the whole page and
/// leave the transport in front of Slack writing into a closed connection.
///
/// A deadline already in force (the outer read of a catch-up that reads several pages) is kept
/// when it is earlier.
pub(super) async fn within<F: std::future::Future>(deadline: Instant, work: F) -> F::Output {
    let deadline = READ_DEADLINE
        .try_with(|outer| (*outer).min(deadline))
        .unwrap_or(deadline);
    READ_DEADLINE.scope(deadline, work).await
}

/// Whether waiting `wait` from `now` would end past the deadline of the read being made
/// ([`within`]); never, outside one.
#[must_use]
pub(super) fn waits_past_deadline(now: Instant, wait: Duration) -> bool {
    READ_DEADLINE
        .try_with(|deadline| now + wait > *deadline)
        .unwrap_or(false)
}

/// Whether the deadline of the read being made ([`within`]) has passed; never, outside one.
#[must_use]
pub(super) fn past_deadline(now: Instant) -> bool {
    READ_DEADLINE
        .try_with(|deadline| now >= *deadline)
        .unwrap_or(false)
}

/// How long is left of the deadline of the read being made ([`within`]), if it has one.
#[must_use]
pub(super) fn left_of_deadline(now: Instant) -> Option<Duration> {
    READ_DEADLINE
        .try_with(|deadline| deadline.saturating_duration_since(now))
        .ok()
}

/// Whether a read of `method` gives way to writes while the provider is limiting
/// ([`while_limiting`]).
#[must_use]
pub fn gives_way(method: &str) -> bool {
    GIVES_WAY.contains(&method)
}

/// Whether a read at `priority` that gives way makes only one try while the provider is limiting:
/// it never waits out a `Retry-After`, its own or another's. Live work, naming and crawl work.
/// Page work is not one-try: with no cache standing in for it, it waits out a short limit like
/// a person's read; the reads the cache does stand in for give up through `hurried` instead.
/// An owner-facing refresh is one-try too (`#1715 vibe-talk-refresh-refused-stale-page`):
/// it waits for this server's own budget to have room, but nobody is waiting on it, so a
/// provider rate limit ends it at once and the schedule backs off as before.
#[must_use]
pub fn one_try_while_limiting(priority: Priority) -> bool {
    matches!(
        priority,
        Priority::Crawl
            | Priority::Background
            | Priority::Live
            | Priority::Refresh
            | Priority::Viewed
    )
}

/// How long a write waits before its next try, having been sent `attempts` times and refused
/// with `retry_after`: its own short schedule, never longer than what it was told.
#[must_use]
pub fn write_retry_wait(attempts: u32, retry_after: Duration) -> Duration {
    let step = usize::try_from(attempts.saturating_sub(1))
        .unwrap_or(usize::MAX)
        .min(WRITE_RETRY_STEPS.len() - 1);
    WRITE_RETRY_STEPS[step].min(retry_after)
}

/// What a request does while the provider is limiting. `#699 vt-send-priority`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhileLimiting {
    /// Goes as it would otherwise.
    Go,
    /// Waits for the sends in flight to finish, at most [`WRITE_HOLD`], then goes.
    HoldForWrites,
    /// Fails at once as a rate limit, without being sent.
    Pause,
}

/// What a read that gives way ([`gives_way`]) at `priority` does while the provider is limiting: a
/// write goes; naming and crawl work pause; live work goes ([`one_try_while_limiting`]) except
/// while a send is in flight; a read the message cache would answer (`hurried`) — a person's or
/// the page's background read alike — pauses, and any other such read holds for a send in
/// flight. So a page read with no cache standing in for it waits out a short limit like a
/// person's does; only its ceiling share and its hurried pauses are smaller.
#[must_use]
pub fn while_limiting(priority: Priority, hurried: bool, writes_in_flight: bool) -> WhileLimiting {
    match priority {
        Priority::Write => WhileLimiting::Go,
        Priority::Crawl | Priority::Background => WhileLimiting::Pause,
        Priority::Live if writes_in_flight => WhileLimiting::Pause,
        Priority::Live => WhileLimiting::Go,
        Priority::Page | Priority::Interactive if hurried => WhileLimiting::Pause,
        Priority::Page | Priority::Interactive if writes_in_flight => WhileLimiting::HoldForWrites,
        Priority::Page | Priority::Interactive => WhileLimiting::Go,
        Priority::Refresh | Priority::Viewed if hurried => WhileLimiting::Pause,
        Priority::Refresh | Priority::Viewed if writes_in_flight => WhileLimiting::HoldForWrites,
        Priority::Refresh | Priority::Viewed => WhileLimiting::Go,
    }
}

/// How much a request may take of a method's allowance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    /// Backfill and the shadow: whatever nobody else is using.
    Crawl,
    /// Thread naming and a summary's window.
    Background,
    /// The page's background poll and thread pane: what the message cache stands in for, held
    /// to half of each method's ceiling (`#1682 slack-rate-limit-budget`).
    Page,
    /// What keeps the page current without being asked: the live poller, relist, the probe.
    Live,
    /// The upstream refresh of a page already answered from this server's copy: the reader is
    /// looking at that stale copy until this lands. It once kept the whole ceiling (`#1715
    /// vibe-talk-refresh-refused-stale-page`); measured, refresh was most of every method's
    /// calls and spent the room the live poller needed, so live work now keeps the last quarter
    /// (`#3215 delivery-latency`).
    Refresh,
    /// The thread on screen (`#3219`): the whole configured ceiling, so All
    /// refresh at a learned ceiling can't starve it, but one try while Slack
    /// limits, as refresh is — nobody's request is held on it.
    Viewed,
    /// What a person is waiting on.
    Interactive,
    /// A write, and the reads a post makes before it is sent. `#699 vt-send-priority`.
    Write,
}

impl Priority {
    /// The priority of a read made for `reason`.
    #[must_use]
    pub const fn of(reason: ReadReason) -> Self {
        match reason {
            ReadReason::Write => Self::Write,
            ReadReason::Backfill | ReadReason::Shadow => Self::Crawl,
            ReadReason::Naming | ReadReason::SummaryWindow => Self::Background,
            // `#2264`: the older walk behind a step back yields to live work.
            ReadReason::Poll
            | ReadReason::Side
            | ReadReason::OlderWalk
            | ReadReason::PageUntagged => Self::Page,
            ReadReason::Relist
            | ReadReason::Probe
            | ReadReason::ReplyMark
            | ReadReason::LivePoll => Self::Live,
            // `#2949 vibe-talk-channel-add-slow-slack-timeout`: the listing re-read
            // behind the channel browser yields like naming work.
            ReadReason::DirectoryRefresh => Self::Background,
            ReadReason::Refresh => Self::Refresh,
            // `#3219`: the thread on screen is a person waiting, not background refresh.
            ReadReason::ThreadRefresh => Self::Viewed,
            _ => Self::Interactive,
        }
    }
}

impl Priority {
    /// How many requests of a method with `ceiling` a minute may have been sent in the last minute,
    /// by everyone, for a request at this priority to go: the whole ceiling for a person's
    /// request and for live work, three quarters for an owner-facing refresh and for naming
    /// and summaries, half for the page's background reads and for crawl work. The quarter
    /// refresh cannot take is live work's reservation (`#3215 delivery-latency`): refresh was
    /// measured at most of a day's calls, re-reading threads behind every open page, and with
    /// the whole ceiling (`#1715 vibe-talk-refresh-refused-stale-page`) it left the poller,
    /// which is what delivers a channel nobody has open, refused unsent. The poller is one
    /// serial read a channel an interval, so the whole ceiling in its hands is a reservation,
    /// not a storm; the overall rate is unchanged. A write is never held to a ceiling; this is
    /// its whole for completeness.
    #[must_use]
    pub fn share(self, ceiling: usize) -> usize {
        match self {
            Self::Write | Self::Interactive | Self::Viewed | Self::Live => ceiling,
            // `#3226`: refresh keeps half, not three quarters. Measured
            // 2026-12-16, refresh spent 14-15 of 20 history calls a minute
            // while eight channels' poller backed off together and a reply
            // took 56s, with others at 186s and 210s. The poller is what
            // delivers everything push doesn't, so it keeps the other half.
            Self::Refresh => (ceiling / 2).max(1),
            Self::Background => (ceiling * 3 / 4).max(1),
            Self::Page | Self::Crawl => (ceiling / 2).max(1),
        }
    }
}

/// The lowest [`Sent::effective_ceiling`] may learn a method's ceiling down to.
/// `#1847 vibe-talk-slack-communication-audit`: the live tally showed limiting at
/// eleven calls in 74 s, far below the configured tier figure, so the learned
/// ceiling — never the configured one — is what refresh and background work are
/// held to, and it never learns below a small floor that still lets them run.
pub const OBSERVED_CEILING_FLOOR: usize = 4;
/// The ceiling learning starts from (and recovers to) for a method with no
/// configured `calls_per_minute`: the example deployment's figure for the two
/// history methods. A deployment that configures its own is learned against
/// that instead.
pub const OBSERVED_BASE_CEILING: usize = 20;
/// Quiet time after a method's last limited answer before its learned ceiling
/// recovers by one request a minute, per this much quiet again.
pub const OBSERVED_RECOVERY_AFTER: Duration = Duration::from_secs(600);

/// One method's learned ceiling: what limiting actually allowed, as opposed to
/// what was configured.
#[derive(Debug)]
struct Observed {
    ceiling: usize,
    limited_at: Instant,
    recovered: u64,
}

/// The requests sent per method in the last [`WINDOW`], by priority.
#[derive(Debug, Default)]
pub struct Sent {
    by_method: HashMap<String, VecDeque<(Instant, Priority)>>,
    observed: HashMap<String, Observed>,
}

impl Sent {
    fn window(&mut self, method: &str, now: Instant) -> &mut VecDeque<(Instant, Priority)> {
        let sent = self.by_method.entry(method.to_owned()).or_default();
        while sent
            .front()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) >= WINDOW)
        {
            sent.pop_front();
        }
        sent
    }

    /// The requests of `method` sent in the last minute at a priority above `priority`, and when
    /// the oldest of those that must leave the window for the count to drop below `at` leaves it.
    fn above(
        &mut self,
        method: &str,
        priority: Priority,
        at: usize,
        now: Instant,
    ) -> (usize, Option<Duration>) {
        let above: Vec<Instant> = self
            .window(method, now)
            .iter()
            .filter(|(_, sent)| *sent > priority)
            .map(|(when, _)| *when)
            .collect();
        let wait = (above.len() >= at)
            .then(|| above.get(above.len() - at).copied())
            .flatten()
            .map(|leaving| (leaving + WINDOW).saturating_duration_since(now));
        (above.len(), wait)
    }

    /// Whether a request of `method` at `priority` may go now: anything but crawl work always;
    /// crawl work while everyone else has sent fewer than [`CRAWL_YIELD_AT`] in the last minute.
    pub fn admits(&mut self, method: &str, priority: Priority, now: Instant) -> bool {
        priority != Priority::Crawl
            || self.above(method, priority, CRAWL_YIELD_AT, now).0 < CRAWL_YIELD_AT
    }

    /// How long until a request of `method` at `priority` fits under `ceiling` requests a minute
    /// ([`Priority::share`]): `None` when it fits now.
    pub fn ceiling_wait(
        &mut self,
        method: &str,
        priority: Priority,
        ceiling: usize,
        now: Instant,
    ) -> Option<Duration> {
        let share = priority.share(ceiling);
        let sent = self.window(method, now);
        if sent.len() < share {
            return None;
        }
        // Once this one has left the window, `share - 1` remain.
        let (leaving, _) = sent[sent.len() - share];
        Some((leaving + WINDOW).saturating_duration_since(now)).filter(|wait| !wait.is_zero())
    }

    /// Note a limited answer of `method`: its learned ceiling halves, to
    /// [`OBSERVED_CEILING_FLOOR`] at lowest, starting from `configured` (or
    /// [`OBSERVED_BASE_CEILING`] when none is configured) when nothing was
    /// learned yet. Any path's limited answer teaches it — a person's, live
    /// work's, and backfill's alike: the ceiling is the provider's, not one
    /// reader's. `#1847 vibe-talk-slack-communication-audit`.
    pub fn note_limited(&mut self, method: &str, configured: Option<usize>, now: Instant) {
        let base = configured
            .unwrap_or(OBSERVED_BASE_CEILING)
            .max(OBSERVED_CEILING_FLOOR);
        let entry = self.observed.entry(method.to_owned()).or_insert(Observed {
            ceiling: base,
            limited_at: now,
            recovered: 0,
        });
        let learned = (entry.ceiling / 2).max(OBSERVED_CEILING_FLOOR).min(base);
        if learned != entry.ceiling {
            tracing::info!(
                method,
                ceiling = learned,
                "slack observed ceiling lowered after a limited answer"
            );
            entry.ceiling = learned;
        }
        entry.limited_at = now;
        entry.recovered = 0;
    }

    /// The ceiling a request of `method` at `priority` is held to, when there
    /// is one: the learned one for refresh, background and crawl (backfill)
    /// work — recovered by one per [`OBSERVED_RECOVERY_AFTER`] of quiet, never
    /// above the configured ceiling or [`OBSERVED_BASE_CEILING`] — and the
    /// configured one for everyone else. `None` when nothing is configured
    /// and nothing was learned. A person's read and a write are never refused
    /// because background work taught the ceiling down; crawl work, the
    /// lowest priority, is held first and hardest.
    pub fn effective_ceiling(
        &mut self,
        method: &str,
        configured: Option<usize>,
        priority: Priority,
        now: Instant,
    ) -> Option<usize> {
        if !matches!(
            priority,
            Priority::Refresh | Priority::Background | Priority::Crawl
        ) {
            return configured;
        }
        let base = configured
            .unwrap_or(OBSERVED_BASE_CEILING)
            .max(OBSERVED_CEILING_FLOOR);
        let Some(entry) = self.observed.get_mut(method) else {
            return configured;
        };
        let quiet_steps = now.saturating_duration_since(entry.limited_at).as_secs()
            / OBSERVED_RECOVERY_AFTER.as_secs().max(1);
        if quiet_steps > entry.recovered {
            let learned = (entry.ceiling
                + usize::try_from(quiet_steps - entry.recovered).unwrap_or(usize::MAX))
            .min(base);
            if learned != entry.ceiling {
                tracing::info!(
                    method,
                    ceiling = learned,
                    "slack observed ceiling recovered after quiet"
                );
                entry.ceiling = learned;
            }
            entry.recovered = quiet_steps;
        }
        Some(entry.ceiling.min(base))
    }

    /// Count one request of `method` at `priority`, sent now.
    pub fn record(&mut self, method: &str, priority: Priority, now: Instant) {
        self.window(method, now).push_back((now, priority));
    }

    /// How long backfill should hold off `method` because everyone else has been using it: `None`
    /// when it need not.
    pub fn crawl_wait(&mut self, method: &str, now: Instant) -> Option<Duration> {
        self.above(method, Priority::Crawl, CRAWL_YIELD_AT, now)
            .1
            .filter(|wait| !wait.is_zero())
    }
}

/// Slack calls since the last report, by method and by what each was for: the one INFO line a
/// minute that says where the allowance went (`consumer="slack_calls"`). `#614
/// timeline-read-failures`: the figures had per-reason timeline reads but not what each spent of
/// each Slack method, so what kept `conversations.history` spent could not be read from the log.
///
/// Reported by the first call a minute or more after the last report, so a quiet minute writes no
/// line, and the line says how long it covers.
#[derive(Debug, Default)]
pub struct Tally {
    since: Option<Instant>,
    /// Requests sent, by method and read reason.
    sent: BTreeMap<(&'static str, ReadReason), u32>,
    /// Answers that were a rate limit, by method.
    limited: BTreeMap<&'static str, u32>,
    /// Requests failed as a rate limit without being sent, by method: a `Retry-After` in force, or
    /// crawl work yielding.
    refused: BTreeMap<&'static str, u32>,
    /// Of those, the ones paused because the provider was limiting ([`while_limiting`]).
    paused: BTreeMap<&'static str, u32>,
    /// Requests sent at [`Priority::Write`].
    writes: u32,
    /// Rate-limited answers to them.
    limited_writes: u32,
}

/// One method's calls in a report: how many, and how many for each read reason.
type MethodCalls = (u32, Vec<(ReadReason, u32)>);

/// What one [`Tally`] report says.
#[derive(Debug, PartialEq, Eq)]
pub struct Report {
    /// Seconds covered.
    pub window_s: u64,
    /// Requests sent.
    pub sent: u32,
    /// Answers that were a rate limit.
    pub limited: u32,
    /// Requests refused without being sent.
    pub refused: u32,
    /// Requests sent at [`Priority::Write`]: posts, read marks, and the reads a post makes first.
    pub writes: u32,
    /// Requests sent for anything else.
    pub reads: u32,
    /// Rate-limited answers to writes.
    pub limited_writes: u32,
    /// Refusals that were reads paused while the provider was limiting.
    pub paused: u32,
    /// `method=n` for each method sent, most first.
    pub by_method: String,
    /// `method:reason=n,...` for each method, most first within it.
    pub by_caller: String,
    /// `method=n` for rate-limited answers.
    pub limited_by_method: String,
    /// `method=n` for refusals.
    pub refused_by_method: String,
    /// `method=n` for paused reads.
    pub paused_by_method: String,
}

impl Tally {
    /// Count a request of `method` for `reason` at `priority`, sent now.
    pub fn sent(
        &mut self,
        method: &'static str,
        reason: ReadReason,
        priority: Priority,
        now: Instant,
    ) {
        self.since.get_or_insert(now);
        *self.sent.entry((method, reason)).or_default() += 1;
        if priority == Priority::Write {
            self.writes += 1;
        }
    }

    /// Count an answer of `method` at `priority` that was a rate limit.
    pub fn limited(&mut self, method: &'static str, priority: Priority, now: Instant) {
        self.since.get_or_insert(now);
        *self.limited.entry(method).or_default() += 1;
        if priority == Priority::Write {
            self.limited_writes += 1;
        }
    }

    /// Count a read of `method` paused, without being sent, because the provider was limiting.
    /// Counted as refused too.
    pub fn paused(&mut self, method: &'static str, now: Instant) {
        self.since.get_or_insert(now);
        *self.paused.entry(method).or_default() += 1;
    }

    /// Count a request of `method` failed as a rate limit without being sent.
    pub fn refused(&mut self, method: &'static str, now: Instant) {
        self.since.get_or_insert(now);
        *self.refused.entry(method).or_default() += 1;
    }

    /// The report due at `now`, once [`WINDOW`] has passed since the first count after the last
    /// one, which it clears: `None` before then.
    pub fn due(&mut self, now: Instant) -> Option<Report> {
        let since = self.since?;
        let covered = now.saturating_duration_since(since);
        if covered < WINDOW {
            return None;
        }
        let taken = std::mem::take(self);
        let mut methods: BTreeMap<&'static str, MethodCalls> = BTreeMap::new();
        for ((method, reason), n) in &taken.sent {
            let entry = methods.entry(method).or_default();
            entry.0 += n;
            entry.1.push((*reason, *n));
        }
        let mut methods: Vec<(&'static str, MethodCalls)> = methods.into_iter().collect();
        methods.sort_by(|a, b| b.1 .0.cmp(&a.1 .0).then(a.0.cmp(b.0)));
        let by_method = methods
            .iter()
            .map(|(method, (n, _))| format!("{method}={n}"))
            .collect::<Vec<_>>()
            .join(" ");
        let by_caller = methods
            .iter_mut()
            .map(|(method, (_, reasons))| {
                reasons.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                let reasons = reasons
                    .iter()
                    .map(|(reason, n)| format!("{}={n}", reason.as_str()))
                    .collect::<Vec<_>>()
                    .join(",");
                format!("{method}:{reasons}")
            })
            .collect::<Vec<_>>()
            .join("; ");
        let listed = |counts: &BTreeMap<&'static str, u32>| {
            counts
                .iter()
                .map(|(method, n)| format!("{method}={n}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let sent: u32 = taken.sent.values().sum();
        Some(Report {
            window_s: covered.as_secs(),
            sent,
            limited: taken.limited.values().sum(),
            refused: taken.refused.values().sum(),
            writes: taken.writes,
            reads: sent.saturating_sub(taken.writes),
            limited_writes: taken.limited_writes,
            paused: taken.paused.values().sum(),
            by_method,
            by_caller,
            limited_by_method: listed(&taken.limited),
            refused_by_method: listed(&taken.refused),
            paused_by_method: listed(&taken.paused),
        })
    }
}

impl Report {
    /// Write the report as its one INFO line.
    pub fn log(&self) {
        tracing::info!(
            consumer = "slack_calls",
            window_s = self.window_s,
            sent = self.sent,
            limited = self.limited,
            refused = self.refused,
            writes = self.writes,
            reads = self.reads,
            limited_writes = self.limited_writes,
            paused = self.paused,
            by_method = %self.by_method,
            by_caller = %self.by_caller,
            limited_by_method = %self.limited_by_method,
            refused_by_method = %self.refused_by_method,
            paused_by_method = %self.paused_by_method,
            "Slack calls since the last report, by method and by what each was for"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_person_s_read_comes_first_then_live_work_then_naming_then_backfill() {
        // `#1682 slack-rate-limit-budget`: the page's background poll and thread pane are
        // page work, below live work; a read a person is waiting on stays interactive.
        assert_eq!(Priority::of(ReadReason::Poll), Priority::Page);
        assert_eq!(Priority::of(ReadReason::Side), Priority::Page);
        assert_eq!(Priority::of(ReadReason::Counts), Priority::Interactive);
        // An untagged request may be a person's send.
        assert_eq!(Priority::of(ReadReason::Untagged), Priority::Interactive);
        assert_eq!(Priority::of(ReadReason::Relist), Priority::Live);
        assert_eq!(Priority::of(ReadReason::LivePoll), Priority::Live);
        // `#1715 vibe-talk-refresh-refused-stale-page`: an owner-facing refresh comes
        // before live work, and is not a person's read itself.
        assert_eq!(Priority::of(ReadReason::Refresh), Priority::Refresh);
        // `#3219`: the thread on screen is a person waiting. At a learned ceiling
        // of five, All refresh shares three calls a minute workspace-wide and a
        // thread read needs several, so it must not queue at that priority.
        assert_eq!(Priority::of(ReadReason::ThreadRefresh), Priority::Viewed);
        assert!(Priority::Refresh > Priority::Live);
        assert!(Priority::Refresh < Priority::Interactive);
        assert_eq!(Priority::of(ReadReason::Naming), Priority::Background);
        assert_eq!(Priority::of(ReadReason::Backfill), Priority::Crawl);
        assert_eq!(Priority::of(ReadReason::Shadow), Priority::Crawl);
        assert!(Priority::Interactive > Priority::Live);
        assert!(Priority::Live > Priority::Page);
        assert!(Priority::Page > Priority::Background);
        assert!(Priority::Background > Priority::Crawl);
        // `#699 vt-send-priority`: a post and the reads it makes first come before a person's read.
        assert_eq!(Priority::of(ReadReason::Write), Priority::Write);
        // `#2949 vibe-talk-channel-add-slow-slack-timeout`: a person is waiting on the add
        // check and on the channel browser, so both spend the whole ceiling; the listing
        // refreshed behind the browser is background work and yields.
        assert_eq!(Priority::of(ReadReason::AddCheck), Priority::Interactive);
        assert_eq!(Priority::of(ReadReason::Directory), Priority::Interactive);
        assert_eq!(
            Priority::of(ReadReason::DirectoryRefresh),
            Priority::Background
        );
        assert_eq!(Priority::of(ReadReason::Probe), Priority::Live);
        assert!(Priority::Write > Priority::Interactive);
        assert!(is_write("chat.postMessage") && is_write("conversations.mark"));
        assert!(!is_write("conversations.replies") && !is_write("conversations.history"));
    }

    #[test]
    fn while_limiting_a_write_goes_and_everything_else_gives_way() {
        use WhileLimiting::{Go, HoldForWrites, Pause};
        for writes in [false, true] {
            assert_eq!(while_limiting(Priority::Write, false, writes), Go);
            for priority in [Priority::Background, Priority::Crawl] {
                assert_eq!(while_limiting(priority, false, writes), Pause);
            }
            // A read the message cache would answer is not sent at all.
            assert_eq!(while_limiting(Priority::Interactive, true, writes), Pause);
        }
        // A person's read and live work go, but not beside a send.
        assert_eq!(while_limiting(Priority::Interactive, false, false), Go);
        assert_eq!(
            while_limiting(Priority::Interactive, false, true),
            HoldForWrites
        );
        assert_eq!(while_limiting(Priority::Live, false, false), Go);
        assert_eq!(while_limiting(Priority::Live, false, true), Pause);
        // `#1682 slack-rate-limit-budget`: page work follows a person's read here — a
        // hurried one (the cache stands in for it) pauses, an unhurried one goes or
        // holds for a send — and it is not one-try, so an unhurried page read waits
        // out a short limit.
        assert_eq!(while_limiting(Priority::Page, true, false), Pause);
        assert_eq!(while_limiting(Priority::Page, false, false), Go);
        assert_eq!(while_limiting(Priority::Page, false, true), HoldForWrites);
        // Live work, naming and crawl work make one try; a person's read waits as before.
        assert!(one_try_while_limiting(Priority::Live));
        assert!(!one_try_while_limiting(Priority::Page));
        assert!(one_try_while_limiting(Priority::Crawl));
        assert!(!one_try_while_limiting(Priority::Interactive));
        // Only the reads that drain the bucket give way; lookups never do.
        assert!(gives_way("conversations.replies") && gives_way("conversations.history"));
        assert!(!gives_way("users.info") && !gives_way("conversations.info"));
    }

    #[test]
    fn a_limited_answer_teaches_refresh_a_lower_ceiling_but_never_a_person() {
        // `#1847 vibe-talk-slack-communication-audit`.
        const METHOD: &str = "conversations.replies";
        let now = Instant::now();
        let mut sent = Sent::default();
        assert_eq!(
            sent.effective_ceiling(METHOD, Some(20), Priority::Refresh, now),
            Some(20)
        );
        sent.note_limited(METHOD, Some(20), now);
        assert_eq!(
            sent.effective_ceiling(METHOD, Some(20), Priority::Refresh, now),
            Some(10)
        );
        assert_eq!(
            sent.effective_ceiling(METHOD, Some(20), Priority::Background, now),
            Some(10)
        );
        // Interactive reads and writes keep the configured ceiling.
        assert_eq!(
            sent.effective_ceiling(METHOD, Some(20), Priority::Interactive, now),
            Some(20)
        );
        assert_eq!(
            sent.effective_ceiling(METHOD, Some(20), Priority::Write, now),
            Some(20)
        );
        sent.note_limited(METHOD, Some(20), now);
        sent.note_limited(METHOD, Some(20), now);
        assert_eq!(
            sent.effective_ceiling(METHOD, Some(20), Priority::Refresh, now),
            Some(OBSERVED_CEILING_FLOOR)
        );
        // Ten quiet minutes recover one request a minute, never past configured.
        let later = now + OBSERVED_RECOVERY_AFTER;
        assert_eq!(
            sent.effective_ceiling(METHOD, Some(20), Priority::Refresh, later),
            Some(OBSERVED_CEILING_FLOOR + 1)
        );
        let much_later = now + OBSERVED_RECOVERY_AFTER * 100;
        assert_eq!(
            sent.effective_ceiling(METHOD, Some(20), Priority::Refresh, much_later),
            Some(20)
        );
        // Crawl (backfill) is held by the same learned ceiling, hardest: with
        // nothing configured it learns against the base ceiling, and a limited
        // answer on the crawl path itself teaches it.
        let mut crawl = Sent::default();
        assert_eq!(
            crawl.effective_ceiling(METHOD, None, Priority::Crawl, now),
            None
        );
        crawl.note_limited(METHOD, None, now);
        assert_eq!(
            crawl.effective_ceiling(METHOD, None, Priority::Crawl, now),
            Some(OBSERVED_BASE_CEILING / 2)
        );
        assert_eq!(
            crawl.effective_ceiling(METHOD, None, Priority::Refresh, now),
            Some(OBSERVED_BASE_CEILING / 2),
            "a backfill limit holds refresh too: one shared ceiling"
        );
        assert_eq!(
            crawl.effective_ceiling(METHOD, None, Priority::Interactive, now),
            None,
            "a person's read is never held by the learned ceiling"
        );
    }

    #[test]
    fn a_refused_write_tries_again_soon_and_never_later_than_it_was_told() {
        let told = Duration::from_secs(10);
        let waits: Vec<Duration> = (1..=7).map(|n| write_retry_wait(n, told)).collect();
        assert_eq!(
            waits,
            [250, 500, 1000, 1000, 2000, 2000, 2000].map(Duration::from_millis)
        );
        assert_eq!(
            write_retry_wait(5, Duration::from_millis(300)),
            Duration::from_millis(300)
        );
        // Twelve tries fit well inside the thirty seconds a read may wait.
        let total: Duration = (1..MAX_WRITE_ATTEMPTS)
            .map(|n| write_retry_wait(n, told))
            .sum();
        assert!(total < Duration::from_secs(30), "{total:?}");
    }

    #[test]
    fn a_ceiling_keeps_room_for_a_person_and_live_work_over_naming_and_crawl() {
        const METHOD: &str = "conversations.history";
        let now = Instant::now();
        let mut sent = Sent::default();
        for _ in 0..10 {
            sent.record(METHOD, Priority::Interactive, now);
        }
        // Half of twenty sent: crawl work waits, everyone else goes.
        assert!(sent
            .ceiling_wait(METHOD, Priority::Crawl, 20, now)
            .is_some_and(|wait| wait <= WINDOW));
        for priority in [Priority::Background, Priority::Live, Priority::Interactive] {
            assert_eq!(
                sent.ceiling_wait(METHOD, priority, 20, now),
                None,
                "{priority:?}"
            );
        }
        for _ in 0..5 {
            sent.record(METHOD, Priority::Live, now);
        }
        // Fifteen: naming waits too, and so does an owner-facing refresh — the last quarter
        // is live work's reservation (`#3215 delivery-latency`).
        assert!(sent
            .ceiling_wait(METHOD, Priority::Background, 20, now)
            .is_some());
        assert!(sent
            .ceiling_wait(METHOD, Priority::Refresh, 20, now)
            .is_some());
        assert_eq!(sent.ceiling_wait(METHOD, Priority::Live, 20, now), None);
        assert_eq!(
            sent.ceiling_wait(METHOD, Priority::Interactive, 20, now),
            None
        );
        let later = now + Duration::from_secs(10);
        for _ in 0..5 {
            sent.record(METHOD, Priority::Interactive, later);
        }
        // Twenty: a person waits for the oldest to leave the minute, fifty seconds on.
        assert_eq!(
            sent.ceiling_wait(METHOD, Priority::Interactive, 20, later),
            Some(Duration::from_secs(50))
        );
        assert_eq!(
            sent.ceiling_wait(METHOD, Priority::Interactive, 20, now + WINDOW),
            None
        );
    }

    #[test]
    fn page_reads_stop_at_half_the_ceiling_and_leave_the_rest_to_live_and_interactive() {
        // `#1682 slack-rate-limit-budget`: ten page reads of a method with a ceiling of
        // twenty spend the page share; the next page read waits (and is refused at once by
        // the caller) while live work and a person's read still go.
        const METHOD: &str = "conversations.replies";
        let now = Instant::now();
        let mut sent = Sent::default();
        for _ in 0..10 {
            sent.record(METHOD, Priority::Page, now);
        }
        assert!(sent.ceiling_wait(METHOD, Priority::Page, 20, now).is_some());
        assert_eq!(sent.ceiling_wait(METHOD, Priority::Live, 20, now), None);
        assert_eq!(
            sent.ceiling_wait(METHOD, Priority::Interactive, 20, now),
            None
        );
        // The shares: page and crawl half, naming and refresh three quarters (the quarter
        // refresh cannot take is live work's reservation, `#3215`), and a person's read and
        // live work the whole ceiling.
        assert_eq!(Priority::Page.share(20), 10);
        assert_eq!(Priority::Background.share(20), 15);
        assert_eq!(Priority::Live.share(20), 20);
        assert_eq!(Priority::Refresh.share(20), 15);
        // Another method's allowance is its own, and a minute later the count has gone.
        assert_eq!(
            sent.ceiling_wait("conversations.history", Priority::Page, 20, now),
            None
        );
        assert_eq!(
            sent.ceiling_wait(METHOD, Priority::Page, 20, now + WINDOW),
            None
        );
    }

    #[test]
    fn an_older_walk_never_takes_the_share_live_ingestion_reads_in() {
        // `#2264 vibe-talk-all-view-older-load-stuck`: the step back's older read was a
        // person's (the whole ceiling), and sixteen of them in a minute left live ingestion's
        // history reads refused. The walk behind a step back is page work: it stops at half
        // the ceiling, and live work keeps sending up to the whole ceiling past it.
        const METHOD: &str = "conversations.history";
        assert_eq!(Priority::of(ReadReason::OlderWalk), Priority::Page);
        assert_eq!(Priority::of(ReadReason::Older), Priority::Interactive);
        assert!(!one_try_while_limiting(Priority::of(ReadReason::OlderWalk)));
        let now = Instant::now();
        let mut sent = Sent::default();
        let mut walk = 0;
        while sent
            .ceiling_wait(METHOD, Priority::of(ReadReason::OlderWalk), 20, now)
            .is_none()
        {
            sent.record(METHOD, Priority::of(ReadReason::OlderWalk), now);
            walk += 1;
            assert!(walk <= 20, "the walk was never held");
        }
        assert_eq!(walk, 10, "the walk took more than half the ceiling");
        let mut live = 0;
        while sent
            .ceiling_wait(METHOD, Priority::of(ReadReason::LivePoll), 20, now)
            .is_none()
        {
            sent.record(METHOD, Priority::of(ReadReason::LivePoll), now);
            live += 1;
            assert!(live <= 20, "live work was never held");
        }
        assert_eq!(live, 10, "live work lost its share to the walk");
    }

    #[test]
    fn refresh_cannot_take_the_last_quarter_live_work_delivers_in() {
        // `#3215 delivery-latency`, with a fake budget: refresh re-reading threads behind open
        // pages fills a method to its own three quarters; the live poller still goes, in the
        // reserved quarter, and only waits once the whole ceiling -- the unchanged overall
        // rate -- is spent. This inverts `#1715`'s reservation on the measured evidence:
        // refresh was 62.5% of a day's calls and the poller was the work refused unsent.
        const METHOD: &str = "conversations.history";
        let now = Instant::now();
        let mut sent = Sent::default();
        let mut refresh = 0;
        while sent
            .ceiling_wait(METHOD, Priority::Refresh, 20, now)
            .is_none()
        {
            sent.record(METHOD, Priority::Refresh, now);
            refresh += 1;
            assert!(refresh <= 20, "refresh was never held");
        }
        assert_eq!(refresh, 15, "refresh took more than three quarters");
        assert_eq!(sent.ceiling_wait(METHOD, Priority::Live, 20, now), None);
        let mut live = 0;
        while sent.ceiling_wait(METHOD, Priority::Live, 20, now).is_none() {
            sent.record(METHOD, Priority::Live, now);
            live += 1;
            assert!(live <= 20, "live work was never held");
        }
        assert_eq!(live, 5, "live work lost its reserved quarter");
        // A small learned ceiling still leaves live work room refresh cannot take, and a
        // minute on every count has gone.
        assert!(Priority::Refresh.share(4) < Priority::Live.share(4));
        assert_eq!(
            sent.ceiling_wait(METHOD, Priority::Refresh, 20, now + WINDOW),
            None
        );
        // While the provider is limiting, a refresh is one-try work: it waits for this
        // server's budget, never out the provider's own Retry-After.
        assert!(one_try_while_limiting(Priority::Refresh));
        assert_eq!(
            while_limiting(Priority::Refresh, false, false),
            WhileLimiting::Go
        );
        assert_eq!(
            while_limiting(Priority::Refresh, false, true),
            WhileLimiting::HoldForWrites
        );
    }

    #[test]
    fn the_minute_s_report_counts_calls_by_method_and_reason_and_clears() {
        let now = Instant::now();
        let mut tally = Tally::default();
        assert_eq!(tally.due(now), None, "nothing counted, nothing to say");
        for _ in 0..3 {
            tally.sent(
                "conversations.history",
                ReadReason::Side,
                Priority::Interactive,
                now,
            );
        }
        tally.sent(
            "conversations.history",
            ReadReason::LivePoll,
            Priority::Live,
            now,
        );
        tally.sent(
            "conversations.replies",
            ReadReason::Naming,
            Priority::Background,
            now,
        );
        tally.sent(
            "chat.postMessage",
            ReadReason::Untagged,
            Priority::Write,
            now,
        );
        tally.limited("conversations.history", Priority::Live, now);
        tally.limited("chat.postMessage", Priority::Write, now);
        tally.refused("conversations.history", now);
        tally.refused("conversations.replies", now);
        tally.paused("conversations.replies", now);
        assert_eq!(tally.due(now + Duration::from_secs(59)), None);
        let report = tally.due(now + WINDOW).expect("a minute on, a report");
        assert_eq!(
            report,
            Report {
                window_s: 60,
                sent: 6,
                limited: 2,
                refused: 2,
                writes: 1,
                reads: 5,
                limited_writes: 1,
                paused: 1,
                by_method: "conversations.history=4 chat.postMessage=1 conversations.replies=1"
                    .to_owned(),
                by_caller: "conversations.history:side=3,live-poll=1; \
                            chat.postMessage:untagged=1; conversations.replies:naming=1"
                    .to_owned(),
                limited_by_method: "chat.postMessage=1 conversations.history=1".to_owned(),
                refused_by_method: "conversations.history=1 conversations.replies=1".to_owned(),
                paused_by_method: "conversations.replies=1".to_owned(),
            }
        );
        assert_eq!(tally.due(now + 2 * WINDOW), None, "cleared by the report");
    }

    #[test]
    fn backfill_yields_to_everyone_else_but_never_to_itself_and_nothing_else_is_refused() {
        const METHOD: &str = "conversations.replies";
        let now = Instant::now();
        let mut sent = Sent::default();
        // Backfill's own requests never hold it: its own pace bounds them.
        for _ in 0..100 {
            sent.record(METHOD, Priority::Crawl, now);
        }
        assert_eq!(sent.crawl_wait(METHOD, now), None);
        assert!(sent.admits(METHOD, Priority::Crawl, now));
        // Everyone else's do.
        for _ in 0..CRAWL_YIELD_AT {
            sent.record(METHOD, Priority::Background, now);
        }
        let wait = sent.crawl_wait(METHOD, now).expect("backfill holds off");
        assert!(wait <= WINDOW && wait > Duration::ZERO, "{wait:?}");
        assert!(!sent.admits(METHOD, Priority::Crawl, now));
        for priority in [Priority::Background, Priority::Live, Priority::Interactive] {
            assert!(sent.admits(METHOD, priority, now), "{priority:?}");
        }
        // Another method's allowance is its own.
        assert_eq!(sent.crawl_wait("conversations.history", now), None);
        // A minute later every count has gone.
        let later = now + WINDOW;
        assert_eq!(sent.crawl_wait(METHOD, later), None);
        assert!(sent.admits(METHOD, Priority::Crawl, later));
    }
}
