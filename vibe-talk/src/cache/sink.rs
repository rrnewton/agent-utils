//! The server's one handle on the message cache: a [`Sink`]. `#208 persistent-cache`.
//!
//! The handle is always present, in every server state, whether or not a cache is open behind it,
//! so a read site never has to ask whether the cache exists before it asks whether it may fill
//! it. Every fill starts with [`Sink::begin`], and only under a [`FillGrant`]: a read-scope caller
//! has none (see [`super::grant`]), so it never reaches the cache at all.
//!
//! # The route snapshot, and the startup guard
//!
//! The cache may hold rows only for the channels the server answers for, each under the provider
//! that owns it. [`Sink::set_routes`] is told that list every time it changes
//! (`AppState::refresh_routes`), and turns it into the [`RouteSnapshot`] the cache's writer gates
//! on and sweeps to: every channel and provider key off it is erased from the file — except the
//! rows of a provider the snapshot does not name at all while the file holds an account record
//! for it, which are kept, unserved and unfilled, until a snapshot names the key again or the
//! file is erased (`#1070 cache-account-mismatch-guard`; see [`MessageCache::retain_only`]). A
//! snapshot missing a whole key says nothing reliable about that provider's rows: a renamed key
//! and a foreign configuration pointed at this file look exactly like a provider retired.
//!
//! A sweep is only as good as the list it sweeps to. At startup the list is put together from the
//! configuration AND from the store (the channels added in the app, and the configured ones the
//! owner hid), and a store that failed to answer leaves it short: sweeping to it would erase every
//! channel the owner added. So nothing is sent to the cache until [`Sink::arm`] has been called,
//! which the server does only once both lists came back from the store. Unarmed, the sink keeps
//! the latest list and does nothing with it: no snapshot reaches the cache, so the cache sweeps
//! nothing and its writer refuses every row, and every fill [`Sink::begin`] begins offers
//! deletions alone, for the life of the process (see below).
//!
//! # Offering what a read saw
//!
//! A [`Fill`] is begun before the read and offered once, after it, through the method for the
//! kind of read it was. [`super::observe`] decides what that read proves, by the shape of the
//! channel's provider; the fill supplies the observation time, the earlier of when the read began
//! and the `as_of` the provider dated its answer with, so a change pushed while the read ran, or
//! after the provider's copy was taken, is never undone by it. The rows offered are the provider's
//! own, before anything prepares them for a reader.
//!
//! # Changes from the live feed, and posts
//!
//! The live hub offers every change it publishes ([`Sink::offer_push`]) under the server's own
//! grant, while it holds the channel's feed lock and before any subscriber is sent it: a page that
//! saw a deletion and then reads the cache can never find the message still there for want of the
//! deletion being queued. The lock order is the feed lock, then the cache's sequencer, and nothing
//! here waits. A message this server posts is offered as it comes back from the provider
//! ([`Fill::offer_posted`]), also under the server's own grant.
//!
//! # Whose account the rows were read as
//!
//! Rows read with one account's credential must never be served as another's. The file records,
//! per provider, the account its rows were read as ([`super::Account`]), and nothing of a provider
//! is filled until that provider's own client ([`crate::providers::ProviderEntry::client`], never
//! the router, which answers for its default provider alone) has said which account it is, in
//! this process and against this file:
//!
//! - no account recorded yet: this one is written, and fills begin once it reads back;
//! - the same account (and, where the provider has workspaces, the same workspace): fills begin;
//! - another account: the provider is quarantined ([`Verification::Mismatched`]) — nothing of it
//!   is served or filled, the recorded account is not written over, and nothing is erased
//!   (`#1070 cache-account-mismatch-guard`). A credential that works but belongs to someone
//!   else (a valid token for another workspace, a test configuration pointed at the real file)
//!   says nothing against the rows the recorded account read, which may be their only copy. It
//!   is asked again every [`SUSPENDED_RECHECK`]: the quarantine ends when the recorded account
//!   answers again, or when the owner erases the cache file (the erase switch), after which
//!   the answering account is recorded on the fresh file like any first start. Those are the
//!   only two ways out, deliberately: an account change the owner truly means is the erase,
//!   and a configuration slip the owner fixes needs no action at all;
//! - no answer (a transport failure, a 5xx, anything that is not an account): nothing is erased
//!   and nothing filled, and it is asked again after a wait that doubles each time, up to
//!   [`VERIFY_RETRY_CAP`].
//!
//! **Deletions are the exception.** A deletion pushed by the live feed, or reported by a complete
//! delta, writes nothing an account could have read: it only takes a message out. So it is offered
//! whatever is known of the account (unchecked, suspended, mismatched, or the sink not armed):
//! a quarantined provider's kept rows still lose the messages their own feed deletes, exactly
//! as a suspended provider's do. Leaving it out would leave the deleted message in the
//! file, to be served once the account is checked. Everything else such a fill would have offered
//! is dropped, and the channel is marked suspect ([`MessageCache::mark_suspect`]), in memory and in
//! the file: what was dropped may have been an edit, a deletion or a creation, so no row of the
//! channel seen before is vouched for until a read that began afterwards has seen it again, and no
//! scope's head until a read of that scope's newest end that began afterwards has landed.
//!
//! It is asked whenever a cache is put behind an armed sink, when the sink is armed with one
//! behind it, when the providers change, and after any erase of the whole file: a fill checks the
//! file's generation, so one erased since the account was checked is checked again before any
//! fill reaches it.
//!
//! # When the provider stops letting the server read
//!
//! While a cache is behind an armed sink, the sink listens to the router's
//! [`super::access::AccessWatch`], which every provider client reports each operation's outcome
//! to (plan section 6.3):
//!
//! - **a channel or a thread in doubt** (a 403 or 404 from a read of it) is not served from the
//!   cache until a read of it succeeds again. Ten minutes on, the sink reads it again itself; the
//!   same refusal confirms the loss, and the sink erases the channel and the store's summaries of
//!   it, or erases the thread, each of whose messages the store's summaries then follow. A loss
//!   confirmed this way is erased whoever noticed it first, a read-scope request included: the
//!   erase removes what was read and writes no text (a thread's leaves only the ids and times of
//!   its messages, as tombstones);
//! - **a credential refused** (any 401) suspends the provider: nothing of it is served or filled.
//!   Its own client is asked which account it is every [`SUSPENDED_RECHECK`], and the suspension
//!   ends when the answer matches the file (or is recorded, the file holding none). Slack's
//!   `account_inactive` or `token_revoked`, or a refusal still heard [`CREDENTIAL_GRACE`] after the
//!   first, erases everything held for the provider.
//!
//! That erase is kept, deliberately, and it is not the mismatch above (`#1070
//! cache-account-mismatch-guard`). The two are told apart by what the provider itself said: a
//! mismatch is a credential the provider *accepts* and names as another account — it never
//! refused this server anything, so it erases nothing. A revocation is the provider *refusing
//! this credential* as gone for good (`token_revoked`, `account_inactive`), or refusing it
//! without pause for a day: the rows were read under a credential the provider has cut off,
//! and keeping a copy the provider itself has withdrawn access to is the privacy harm the
//! erase exists to prevent. A mismatched provider that later starts refusing its credential
//! is suspended like any other, and revoked under the same rule.
//!
//! # The store's summaries
//!
//! A cache put behind the sink ([`Sink::install`]) is followed by a task that deletes the store's
//! summaries of messages the cache learns were edited or deleted, and of channels it erases that
//! are on the server's list under no provider at all ([`super::orphans`]). With no cache, there is
//! no task, and no summary is ever deleted on the cache's account.
//!
//! # What it serves, and what it would have served
//!
//! While a read the cache could answer goes upstream, [`Sink::shadow`] asks the cache what it
//! holds for the same question, off the request's path, and once upstream has answered compares
//! the two ([`super::shadow`]). Whoever asked, read scope included: an evaluation reads and
//! counts in memory, and writes nothing. With no cache open, nothing is read; the ask is
//! counted, as `off`, only when the configuration has a `[message_cache]` table, and costs
//! nothing otherwise.
//!
//! With `[message_cache] serve` on, the newest window and the newest timeline page ask through
//! [`Sink::try_serve`] instead: the same evaluation, awaited on the request's path for at most
//! [`SERVE_WAIT`], and answered from its snapshot when the rule serves and the caller holds the
//! write scope (its read sites decide that). The read it stood in for runs upstream behind
//! the answer — one at a time per read, under [`Sink::claim_refresh`] — and its answer is
//! handed to the evaluation for the same comparison, then corrects what was served.
//!
//! A provider's feed vouches for a channel only while an adapter is actually pushing for that
//! provider ([`Sink::fed_since_for`]): the sink notes the latest push per provider as it
//! offers it, here under the live hub's feed lock.
//!
//! # What it says about itself
//!
//! [`Sink::report`] is the `message_cache` section of the diagnostics report: whether a cache is
//! open, what the file holds and its writer has done, in numbers, each provider's standing, and the
//! shadow's counts. [`log_every_hour`] writes the same figures, totals since the process started,
//! on one `info` line an hour. Both say nothing on a server whose configuration has no
//! `[message_cache]` table, and neither ever carries a channel id, a message id or a word of text.
//!
//! A comparison that finds anything writes one line of its own (`#497 cache-shadow-missing-row`),
//! a warning for a difference and an `info` line for messages past the end of the answer's claim:
//! the channel, the scope, the read it rests on, and each message it found different by id and
//! times, with what offered it to the cache ([`Arrivals`]) and what the file holds of it. The one
//! cache log line that names a channel or a message; never a word of text, and at most
//! [`NOTES_PER_HOUR`] of each kind an hour.
//!
//! # Who puts a cache behind it
//!
//! The server does, at startup, when the configuration enables the cache and the owner has not
//! turned it off ([`super::lifecycle`]). Otherwise the slot stays empty and every fill is
//! refused.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::Serialize;

use super::access::{AccessListener, Suspect};
use super::arrivals::Arrivals;
use super::grant::{FillGrant, ServerFill};
use super::lifecycle::Lifecycle;
use super::observe::{self, PageRead, Shape, TimelineRead};
use super::orphans::{self, Summaries};
use super::shadow::{self, Ask, Decision, Differing, Miss, Upstream, View};
use super::{
    lock, Account, CacheStats, CachedMessage, ChanKey, Counts, MessageCache, Observation, Offered,
    Read, RouteSnapshot, Scope, Stamp, ThreadRecord,
};
use crate::chat::{ChatClient, ChatError, RecentRead};
use crate::classification::Excluded;
use crate::config::{Config, ProviderKind, RecentView};
use crate::live::LiveMessage;
use crate::model::{ChannelId, ChannelInfo, Message, MessageId};
use crate::providers::ChatRouter;
use crate::threads::{TimelinePage, TimelineRequest, TimelineView};

/// How long a provider that gave no account is left before it is asked again. Each further
/// failure doubles the wait, up to [`VERIFY_RETRY_CAP`].
pub const VERIFY_RETRY_FIRST: Duration = Duration::from_secs(5);
/// The longest wait between two questions to a provider that gives no account.
pub const VERIFY_RETRY_CAP: Duration = Duration::from_secs(600);
/// How long a verification waits for the writer to apply what it asked before it reads the
/// account back. Longer, and it asks again later.
const ACCOUNT_WAIT: Duration = Duration::from_secs(10);
/// How often a provider that refused the credential is asked which account it is.
pub const SUSPENDED_RECHECK: Duration = Duration::from_secs(600);
/// How long a provider may go on refusing the credential before what is held for it is erased.
pub const CREDENTIAL_GRACE: Duration = Duration::from_secs(24 * 60 * 60);

/// The message cache as the server sees it: an empty slot, or an open cache, and the channels it
/// may hold.
#[derive(Debug)]
pub struct Sink {
    /// Shared with the tasks the sink starts, and listened through: see the module documentation.
    state: Arc<State>,
    /// What opens, switches and erases the cache file behind the sink, once the server has
    /// started it ([`super::lifecycle::start`]). Never in a test that installs a cache itself.
    lifecycle: OnceLock<Arc<Lifecycle>>,
    /// A cache was installed at least once: with the lifecycle, what
    /// says a copy is expected here at all ([`Sink::copy_expected`]).
    ever_installed: AtomicBool,
}

impl Default for Sink {
    fn default() -> Self {
        Self {
            state: Arc::new_cyclic(|me| State {
                me: me.clone(),
                ..State::default()
            }),
            lifecycle: OnceLock::new(),
            ever_installed: AtomicBool::new(false),
        }
    }
}

/// What the sink knows, shared with the tasks it starts.
#[derive(Debug, Default)]
struct State {
    /// The sink's own state, for what it starts from a listener's call.
    me: Weak<State>,
    slot: RwLock<Option<Arc<MessageCache>>>,
    /// Taken before the slot whenever both are held, never the other way round.
    routes: Mutex<Routes>,
    /// Every channel id on the server's list, under whatever provider: what the task that keeps
    /// the store's summaries in step asks before it forgets an erased channel's.
    listed: Arc<RwLock<HashSet<ChannelId>>>,
    /// The server's summaries, for that task. Attached once; with none attached, no task runs.
    summaries: OnceLock<Summaries>,
    /// How far that task has got with the cache installed now.
    orphans: Mutex<OrphanProgress>,
    /// Whether each provider's account has been checked against the file. Taken after the routes
    /// whenever both are held.
    identities: Mutex<Identities>,
    /// What the shadow has counted, and how far its evaluations have got.
    shadow: Arc<ShadowProgress>,
    /// How many bounded pin scans (`#2812`) have run: the observable that a page with no
    /// pins makes no pin read.
    bang_pin_scans: AtomicU64,
    /// When an adapter last pushed a change for each provider, by the cache's clock: whether
    /// that provider's feed may vouch for what it has not reported ([`Sink::fed_since_for`]).
    pushed: Mutex<HashMap<String, i64>>,
    /// The background refreshes of served answers now running, one per read: a second serve of
    /// the same read starts no second upstream read. `#384 cache-serve`.
    refreshing: Mutex<HashSet<RefreshKey>>,
    /// Each channel's latest thread list read upstream in full ([`Sink::note_upstream_read`]): what
    /// a thread list from the cache is merged into, and what says whether a live-fed channel's
    /// side reads may be answered from the cache. Memory only, one entry per channel. `#614
    /// timeline-read-failures`.
    upstream_reads: Mutex<HashMap<RefreshKey, (Instant, UpstreamList)>>,
    /// How each recent message reached the cache, by whom it was offered: what the shadow's
    /// diagnostics name beside a message its comparison found different. Memory only. `#497
    /// cache-shadow-missing-row`.
    arrivals: Arc<Arrivals>,
    /// The document fold index fed as messages are cached. `#628 documents-index-server`.
    documents: RwLock<Option<Arc<crate::documents::Index>>>,
}

/// What the shadow has counted since the process started, and how many of its evaluations have
/// read the cache and been counted, of how many begun.
#[derive(Debug, Default)]
struct ShadowProgress {
    tallies: shadow::Tallies,
    begun: AtomicU64,
    read: AtomicU64,
    counted: AtomicU64,
    /// Woken whenever an evaluation reads or is counted (`#2286`): waiters wait on the event.
    changed: tokio::sync::Notify,
    /// How many diagnostic lines the shadow has written this hour. `#497 cache-shadow-missing-row`.
    notes: Mutex<Notes>,
}

/// The most lines the shadow's diagnostics write an hour of each kind: comparisons that found a
/// difference, and comparisons that found only messages written past the end of their answer's
/// claim. `#497 cache-shadow-missing-row`.
pub const NOTES_PER_HOUR: u32 = 30;

/// How many held rows one label-count scan reads (`#1825`): the search budget's
/// size, so the Settings browse costs one bounded scan, never the whole file.
const LABEL_COUNT_BUDGET: usize = 20_000;

/// The most messages of each kind one diagnostic line names; it counts the rest.
const NOTED_ROWS: usize = 8;

/// The kinds of diagnostic line, each with its own hourly allowance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoteKind {
    /// A comparison found a difference: a `warn` line.
    Differs,
    /// A comparison found only messages written past the end of its answer's claim: `info`.
    Past,
}

/// The diagnostics' hourly allowance: see [`NOTES_PER_HOUR`].
#[derive(Debug, Default)]
struct Notes {
    since: Option<Instant>,
    written: [u32; 2],
    held_back: [u64; 2],
}

impl Notes {
    /// Whether a line of `kind` may be written at `now`: then how many of its kind were held back
    /// since the last one written, which it says.
    fn take(&mut self, kind: NoteKind, now: Instant) -> Option<u64> {
        if self
            .since
            .is_none_or(|since| now.duration_since(since) >= Duration::from_secs(60 * 60))
        {
            self.since = Some(now);
            self.written = [0; 2];
        }
        let kind = kind as usize;
        if self.written[kind] >= NOTES_PER_HOUR {
            self.held_back[kind] += 1;
            return None;
        }
        self.written[kind] += 1;
        Some(std::mem::take(&mut self.held_back[kind]))
    }
}

/// Each provider's standing against the cache behind the sink.
#[derive(Debug, Default)]
struct Identities {
    /// Moved on every fresh start of verification: a task of an earlier round changes nothing.
    round: u64,
    /// By provider key. A provider not here is unverified.
    providers: HashMap<String, Standing>,
    /// The providers a verification task of this round is running for.
    running: HashSet<String>,
    /// The providers whose recorded credential fingerprint matched the running
    /// credential when this round began (`#2962`): dated answers may serve while
    /// re-proving runs, until the file generation or the provider's epoch moves.
    stale: HashMap<String, StaleServe>,
}

/// A fingerprint match made when a verification round began (`#2962`).
#[derive(Clone, Copy, Debug)]
struct StaleServe {
    generation: u64,
    epoch: u64,
}

/// A provider's standing, when it has one; one with none is unverified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Standing {
    /// The provider's account matched the one the file records (or was recorded), while the file
    /// was at this generation.
    Verified { generation: u64 },
    /// The provider refused the credential, first at `since`; `erased` once what was held for it
    /// has been erased for that.
    Suspended {
        since: tokio::time::Instant,
        erased: bool,
    },
    /// The credential works, but the provider says it is another account than the one the file
    /// records (`#1070 cache-account-mismatch-guard`): quarantined — nothing of the provider
    /// is served or filled, and nothing is erased — until the account asked of it matches the
    /// file again, or the file is erased.
    Mismatched,
}

/// Whether one provider's channels may be filled: its account has been checked against the file.
/// See the module documentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verification {
    /// Not checked yet, against the file open now: nothing of the provider is filled.
    Unverified,
    /// Checked: fills may begin.
    Verified,
    /// The provider refused the credential: nothing of it is served or filled until its account
    /// is checked again.
    Suspended,
    /// The credential works but is another account's than the one the file's rows were read as:
    /// nothing of it is served or filled, and nothing is erased (`#1070
    /// cache-account-mismatch-guard`).
    Mismatched,
}

impl Verification {
    /// The word the diagnostics report uses.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unverified => "unverified",
            Self::Verified => "verified",
            Self::Suspended => "suspended",
            Self::Mismatched => "account_mismatch",
        }
    }
}

/// The `message_cache` section of `GET /api/v1/diagnostics` ([`Sink::report`]). Numbers, provider
/// keys, and words this server chooses: never a channel id, a message id or text.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CacheReport {
    /// Whether a cache is open.
    pub available: bool,
    /// Why no cache is open, or why an open one is degraded: a code saying
    /// what failed (`locked`, `ephemeral_trouble`, `switch_unwritable`, …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    /// Whether the open cache is kept in memory only (`#2846`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ephemeral: bool,
    /// Whether an erase is pending (`#2846` D2).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub erase_pending: bool,
    /// Bytes the file occupies, its working files included.
    pub bytes: u64,
    /// Messages the file holds.
    pub messages: u64,
    /// Channels with anything held.
    pub channels: u64,
    /// Deleted messages' tombstones held.
    pub tombstones: u64,
    /// Coverage intervals held.
    pub intervals: u64,
    /// Days of message time the coverage of each listed channel's own timeline spans (its `main`
    /// and `flat` scopes, not its threads), summed over channels.
    pub covered_days: f64,
    /// What the writer has done since the file opened, drops and batch durations included; absent
    /// with no file open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stats: Option<CacheStats>,
    /// Each provider, and whether its account has been checked against the file, or it refused
    /// the credential.
    pub providers: Vec<ProviderStanding>,
    /// Channels and threads not served while access to them is in doubt.
    pub blocked: u64,
    /// What the shadow has counted since the process started, per consumer: what the cache would
    /// have served ([`super::shadow`]).
    pub shadow: Vec<shadow::ConsumerCounts>,
}

/// One provider's standing against the cache file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProviderStanding {
    /// The provider key, as in the configuration.
    pub provider: String,
    /// `verified`, `unverified`, `suspended` or `account_mismatch`: see [`Verification`]. The
    /// word is the why, next to the provider it names, for a quarantined provider especially.
    pub verification: &'static str,
    /// Whether dated answers are serving on the recorded credential fingerprint
    /// while re-proving runs (`#2962`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub serve_stale: bool,
}

/// How many of the writer's events the summaries task has followed, against the count the cache
/// had sent when the task began.
#[derive(Debug, Default)]
struct OrphanProgress {
    handled: Arc<AtomicU64>,
    sent_before: u64,
}

/// What the sink knows about the channels the server answers for.
#[derive(Debug, Default)]
struct Routes {
    /// Whether the list may be sent to the cache: see the module documentation.
    armed: bool,
    /// The providers the list was routed by, whose clients are asked which account they are.
    router: Option<Arc<ChatRouter>>,
    /// The latest list, as the cache names its channels; `None` until the first is set.
    snapshot: Option<RouteSnapshot>,
    /// Each channel a fill may be begun for: the provider that owns it, and how that provider
    /// lists it.
    fills: HashMap<ChannelId, Route>,
}

/// How one channel is read: its provider's key, the shape of that provider, whether its recent
/// reads go through a bridge's Flat view, and whether the server polls its provider.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Route {
    key: String,
    shape: Shape,
    recent_via_flat: bool,
    /// The server polls the provider (`live_poll_seconds`): the channel's live feed is then the
    /// poller's, which publishes creations alone, and the ingest route refuses an adapter's pushes
    /// for it. Nothing ever delivers a deletion or an edit of the channel, whatever its provider's
    /// shape, so the feed vouches for none of its messages ([`shadow::Facts::fed_since_ms`]).
    polled: bool,
}

/// One served read, for coalescing its background refresh ([`Sink::claim_refresh`]): the
/// channel, and the read in words the caller chooses (its view or window and its size). A
/// refresh of a different size is a different read. `#384 cache-serve`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RefreshKey {
    /// The channel read.
    pub channel: ChannelId,
    /// Which read of it: never logged, compared for equality only.
    pub read: String,
}

impl RefreshKey {
    /// The read [`ServeOutcome::Served`] stands in for: one channel's newest window of `limit`.
    #[must_use]
    pub fn window(channel: ChannelId, limit: u16) -> Self {
        Self {
            channel,
            read: format!("window:{limit}"),
        }
    }

    /// One channel's newest timeline page of `view` (and `thread`), of `limit`.
    #[must_use]
    pub fn timeline(
        channel: ChannelId,
        view: TimelineView,
        thread: Option<&str>,
        limit: u16,
    ) -> Self {
        Self {
            channel,
            read: format!("timeline:{view:?}:{}:{limit}", thread.unwrap_or_default()),
        }
    }

    /// One channel's `view` (and `thread`), however it is read: what [`Sink::note_upstream_read`]
    /// remembers a read of. `#614 timeline-read-failures`.
    #[must_use]
    pub fn view(channel: ChannelId, view: TimelineView, thread: Option<&str>) -> Self {
        Self {
            channel,
            read: format!("view:{view:?}:{}", thread.unwrap_or_default()),
        }
    }

    /// Every step back (`before=`) of one channel's `view` (and `thread`) read upstream behind an
    /// answer from the cache, whatever page it steps back from: one at a time. `#650
    /// cache-first-older-reads`.
    #[must_use]
    pub fn timeline_backward(channel: ChannelId, view: TimelineView, thread: Option<&str>) -> Self {
        Self {
            channel,
            read: format!("timeline-backward:{view:?}:{}", thread.unwrap_or_default()),
        }
    }

    /// Every catch-up read (`after=`) of one channel's `view` (and `thread`), whatever cursor it
    /// continues from: one at a time upstream. `#611 timeline-read-failures`.
    #[must_use]
    pub fn timeline_forward(channel: ChannelId, view: TimelineView, thread: Option<&str>) -> Self {
        Self {
            channel,
            read: format!("timeline-forward:{view:?}:{}", thread.unwrap_or_default()),
        }
    }
}

/// A thread list read upstream in full ([`Sink::note_upstream_read`]). `#614
/// timeline-read-failures`.
#[derive(Clone, Debug, Default)]
pub struct UpstreamList {
    /// When the read began, on this server's clock, in Unix milliseconds.
    pub began_ms: i64,
    /// Its summaries, oldest activity first, unstamped.
    pub threads: Vec<crate::threads::ThreadSummary>,
    /// Its own way back, when it had more.
    pub next_before: Option<String>,
    /// Its notice.
    pub notice: Option<String>,
}

/// A running background refresh's claim ([`Sink::claim_refresh`]): dropped, the read may be
/// refreshed again. `#384 cache-serve`.
#[derive(Debug)]
pub struct RefreshClaim {
    state: Weak<State>,
    key: RefreshKey,
}

impl Drop for RefreshClaim {
    fn drop(&mut self) {
        if let Some(state) = self.state.upgrade() {
            lock(&state.refreshing).remove(&self.key);
        }
    }
}

/// When a read whose finds the live hub publishes began ([`Fill::read_start`]): the channel as the
/// cache named it then, the stamp taken then, and the local time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadStart {
    chan: ChanKey,
    stamp: Stamp,
    observed_ms: i64,
}

impl ReadStart {
    /// The local time the read began, by the cache's clock: the version of what it found.
    /// `#473 replication-c7-server-versions`.
    #[must_use]
    pub fn observed_ms(&self) -> i64 {
        self.observed_ms
    }
}

/// One upstream read's permission to offer what it sees, taken by [`Sink::begin`] before the read
/// starts.
///
/// It carries what has to be noted BEFORE the read: the stamp that lets the writer drop what the
/// read saw if the channel or the file is erased while it runs, and the local time the read
/// started, which is what decides whether what it saw is newer than what the cache already holds.
///
/// A fill begun before the provider's account was checked against the file offers deletions
/// alone ([`Fill::writes_rows`]): see the module documentation.
///
/// It holds the cache it was begun on weakly. A read can take a long time (a `/count` walk, a
/// poller's seed), and the owner may turn the cache off and on again meanwhile: the handle the
/// fill began on must then go, and its lock on the file with it, or the fresh file could not
/// open. A fill whose cache has gone offers nothing; its stamp was for that file anyway.
#[derive(Debug)]
pub struct Fill {
    grant: FillGrant,
    channel: ChannelId,
    chan: ChanKey,
    stamp: Stamp,
    observed_ms: i64,
    cache: Weak<MessageCache>,
    shape: Shape,
    recent_via_flat: bool,
    rows: bool,
    /// Whether the sink was armed when the fill began (`#1533 vibe-talk-record-completeness`):
    /// a deletions-only fill before arming is the startup window, whose reads the arming
    /// verification and relist immediately re-read, so it marks nothing; after arming, a
    /// deletions-only fill is a real loss and marks as before.
    armed: bool,
    arrivals: Weak<Arrivals>,
    documents: Option<Arc<crate::documents::Index>>,
}

/// Fold one queued observation into the document index. `#628 documents-index-server`.
fn fold_documents(
    index: &crate::documents::Index,
    channel_id: &ChannelId,
    observation: &Observation,
) {
    fn fold_incoming(index: &crate::documents::Index, incoming: &super::Incoming) {
        let m = &incoming.message;
        index.apply_message(
            m.channel_id.as_str(),
            m.id.as_str(),
            m.created_ms(),
            &m.author,
            m.reply_thread(),
            &m.content,
        );
    }
    match observation {
        Observation::Listing(listing) => {
            for row in &listing.rows {
                fold_incoming(index, row);
            }
        }
        Observation::Rows { rows, .. } => {
            for row in rows {
                fold_incoming(index, row);
            }
        }
        Observation::Deleted { ids, .. } => {
            for id in ids {
                index.remove_message(channel_id.as_str(), id.as_str());
            }
        }
        Observation::Push { push, .. } => match push {
            super::Push::Upsert { message, .. } => fold_incoming(index, message),
            super::Push::Delete { id, .. } => {
                index.remove_message(channel_id.as_str(), id.as_str());
            }
        },
        Observation::Threads { .. } | Observation::Frontier(_) | Observation::Progress { .. } => {}
    }
}

impl Fill {
    /// The grant the fill was begun under.
    #[must_use]
    pub fn grant(&self) -> FillGrant {
        self.grant
    }

    /// The channel being read.
    #[must_use]
    pub fn channel(&self) -> &ChannelId {
        &self.channel
    }

    /// The channel as the cache names it: the provider that owns it, and its id.
    #[must_use]
    pub fn chan(&self) -> &ChanKey {
        &self.chan
    }

    /// The stamp taken when the fill began.
    #[must_use]
    pub fn stamp(&self) -> Stamp {
        self.stamp
    }

    /// The local time the read started, by the cache's clock.
    #[must_use]
    pub fn observed_ms(&self) -> i64 {
        self.observed_ms
    }

    /// When the read began, and its stamp: what a change the live hub publishes from it is offered
    /// under ([`Sink::offer_push`]).
    #[must_use]
    pub fn read_start(&self) -> ReadStart {
        ReadStart {
            chan: self.chan.clone(),
            stamp: self.stamp,
            observed_ms: self.observed_ms,
        }
    }

    /// The cache the fill offers to, while it is still installed or held elsewhere.
    #[must_use]
    pub fn cache(&self) -> Option<Arc<MessageCache>> {
        self.cache.upgrade()
    }

    /// How the channel's provider lists it.
    #[must_use]
    pub fn shape(&self) -> Shape {
        self.shape
    }

    /// Whether the fill offers what the read saw. `false` when the provider's account had not
    /// been checked against the file when it began, or the sink was not armed: it then offers
    /// deletions alone, and marks the channel suspect for anything else.
    #[must_use]
    pub fn writes_rows(&self) -> bool {
        self.rows
    }

    /// Offer a `/timeline` page, raw, as the provider answered `request`. Whether every
    /// observation it made was queued: a full queue, or a fill that writes no rows, leaves some
    /// out (and the channel in doubt).
    pub fn offer_timeline(
        self,
        request: &TimelineRequest,
        read: TimelineRead,
        page: &TimelinePage,
    ) -> bool {
        let observed_ms = self.observed(page.as_of.as_deref());
        // What the page took from the cache itself, the read did not see (`#603
        // server-side-search`): offering it back would vouch for it as of now.
        let read_only;
        let page = if page.held.is_empty() {
            page
        } else {
            let held: HashSet<&MessageId> = page.held.iter().collect();
            read_only = TimelinePage {
                messages: page
                    .messages
                    .iter()
                    .filter(|message| !held.contains(&message.id))
                    .cloned()
                    .collect(),
                held: Vec::new(),
                ..page.clone()
            };
            &read_only
        };
        let observations = observe::timeline(self.shape, request, read, page, observed_ms);
        self.offer(observations)
    }

    /// Offer one step back of the full-history walk: `page`, read with `request`'s `before`, the
    /// continuation of a page whose oldest message was written at `below_ms`
    /// ([`observe::older`]). `#595 cache-full-history`.
    /// Whether every observation was queued, as [`Fill::offer_timeline`] says.
    pub fn offer_older(
        self,
        request: &TimelineRequest,
        page: &TimelinePage,
        below_ms: i64,
    ) -> bool {
        let observed_ms = self.observed(page.as_of.as_deref());
        let observations = observe::older(self.shape, request, page, below_ms, observed_ms);
        self.offer(observations)
    }

    /// Record where the full-history walk of the channel stands, under the stamp of the read it
    /// rests on: begin this fill before that read. `#595 cache-full-history`.
    pub fn offer_frontier(self, frontier: super::Frontier) -> bool {
        self.offer(vec![Observation::Frontier(frontier)])
    }

    /// Record when the full-history walk last proved a page, under the stamp of the read
    /// it rests on: begin this fill before that read. `#2855`.
    pub fn offer_progress(self, ms: i64) -> bool {
        self.offer(vec![Observation::Progress { ms }])
    }

    /// Offer a read of the channel's most recent messages through `fetch_recent_dated`, which a
    /// bridge configured so answers from its Flat view.
    ///
    /// The only way a recent read is offered. `fetch_recent` on such a bridge answers from the same
    /// copy and drops its `as_of`, so what it returned would be offered as of when the read began,
    /// however old the copy: an edit or a deletion pushed in between would be undone by it.
    pub fn offer_recent_dated(self, read: &RecentRead) {
        let observed_ms = self.observed(read.as_of.as_deref());
        let observations = observe::window(self.shape, read, self.recent_via_flat, observed_ms);
        self.offer(observations);
    }

    /// Offer one channel's answer to a read of several channels at once
    /// ([`crate::chat::ChatClient::fetch_recent_many`]), dated as a recent read is: never as a
    /// read through a bridge's Flat view ([`observe::window_among_several`]).
    pub fn offer_recent_among_several(self, read: &RecentRead) {
        let observed_ms = self.observed(read.as_of.as_deref());
        let observations = observe::window_among_several(self.shape, read, observed_ms);
        self.offer(observations);
    }

    /// Offer one `/page` step: the messages the provider returned inside the requested span,
    /// before any was cut to the page's size, and whether one was.
    pub fn offer_page(self, read: PageRead, messages: &[Message], truncated: bool) {
        let observations = observe::page(self.shape, read, messages, truncated, self.observed_ms);
        self.offer(observations);
    }

    /// Offer every message a `/count` walk read, from the newest page down.
    pub fn offer_walk(self, messages: &[Message]) {
        let observations = observe::walk(self.shape, messages, self.observed_ms);
        self.offer(observations);
    }

    /// Offer every message a count made of the provider's own range reads read, and whether the
    /// provider proved its last read reached the count's `since` ([`observe::range_walk`]).
    pub fn offer_range_walk(self, messages: &[Message], exhausted: bool) {
        let observations = observe::range_walk(self.shape, messages, exhausted, self.observed_ms);
        self.offer(observations);
    }

    /// Offer the messages a lookup by id found, raw, in the thread `thread_id` when it looked in
    /// one ([`observe::looked_up`]).
    pub fn offer_looked_up(self, messages: &[Message], thread_id: Option<&str>) {
        let observations = observe::looked_up(self.shape, messages, thread_id, self.observed_ms);
        self.offer(observations);
    }

    /// Offer one message read by id from the thread `thread_id`.
    pub fn offer_single(self, message: &Message, thread_id: &str) {
        let observations = observe::single(self.shape, message, thread_id, self.observed_ms);
        self.offer(observations);
    }

    /// Offer one change from the live feed, observed when the fill began: the poller's, when the
    /// fill was begun for it, and otherwise an adapter's ([`observe::PushedBy`]).
    ///
    /// A creation Discord's Gateway sends is the whole message, as its reads return it, so it is
    /// offered as a message this server posted is, not as a bridge's push, whose text may be a
    /// snippet and is kept out of every answer until a read proves it whole. One with no text at all
    /// is not taken at its word: a bot without the message-content intent is sent that.
    pub fn offer_push(self, live: &LiveMessage) {
        if self.grant.server_fill() == ServerFill::Gateway
            && live.kind == crate::live::LiveKind::Create
            && !live.message.content.is_empty()
        {
            let thread = live
                .message
                .thread
                .as_ref()
                .filter(|thread| !thread.is_root);
            let thread_id = thread.map(|thread| thread.id.as_str());
            let observations =
                observe::posted(self.shape, &live.message, thread_id, self.observed_ms);
            self.offer(observations);
            return;
        }
        let by = if self.grant.server_fill() == ServerFill::Poller {
            observe::PushedBy::Poller
        } else {
            observe::PushedBy::Adapter
        };
        let observation = observe::pushed(self.shape, live, by, self.observed_ms);
        self.offer(vec![observation]);
    }

    /// Offer what the live poller's walk forward from its cursor read: every message its pages
    /// returned, the thread replies its provider read apart (`#307 slack-reply-live`), `after_ms`
    /// the provider time of the cursor it walked from, and `reached_end` whether it ended on a page
    /// shorter than it asked for, rather than at its page bound.
    pub fn offer_forward(
        self,
        messages: &[Message],
        replies: &[Message],
        after_ms: i64,
        reached_end: bool,
    ) {
        let observations = observe::forward(
            self.shape,
            messages,
            replies,
            after_ms,
            reached_end,
            self.observed_ms,
        );
        self.offer(observations);
    }

    /// Offer one message this server posted, into the thread `thread_id` when it went to one.
    pub fn offer_posted(self, message: &Message, thread_id: Option<&str>) {
        let observations = observe::posted(self.shape, message, thread_id, self.observed_ms);
        self.offer(observations);
    }

    /// When the read saw the channel: when it began, or the provider's `as_of` when that is
    /// earlier. `as_of` is the wall clock of a provider on this host.
    fn observed(&self, as_of: Option<&str>) -> i64 {
        as_of
            .and_then(crate::clock::instant_ms)
            .map_or(self.observed_ms, |as_of| as_of.min(self.observed_ms))
    }

    /// Queue every observation, in order, under the stamp taken when the read began. A full queue
    /// drops one and marks the channel suspect; nothing here waits.
    ///
    /// A fill that writes no rows offers deletions alone. Anything else it leaves out marks the
    /// channel suspect, as a full queue's drop does: it may have been an edit the file now lacks.
    ///
    /// What is offered is noted by id, with who offered it, for the shadow's diagnostics: one
    /// brief lock, never a wait ([`Arrivals::note`]).
    fn offer(self, observations: Vec<Observation>) -> bool {
        let Some(cache) = self.cache.upgrade() else {
            return false;
        };
        let arrivals = self.arrivals.upgrade();
        let offered_ms = cache.now_ms();
        let mut every = true;
        for observation in observations {
            if self.rows || observation.removes_only() {
                // Noted only once queued: an offer dropped never reached the file.
                let noted = arrivals.as_ref().map(|arrivals| {
                    (
                        arrivals,
                        Arrivals::noted(&observation, self.grant.label(), offered_ms),
                    )
                });
                // The observation is cloned for the fold only when one is attached:
                // what was queued is what the fold sees. `#628 documents-index-server`.
                let for_fold = self.documents.as_ref().map(|_| observation.clone());
                if let Offered::Queued(_) = cache.offer(self.chan.clone(), self.stamp, observation)
                {
                    if let (Some(index), Some(observation)) = (&self.documents, &for_fold) {
                        fold_documents(index, &self.channel, observation);
                    }
                    if let Some((arrivals, noted)) = noted {
                        arrivals.record(&self.chan, noted);
                    }
                } else {
                    every = false;
                }
            } else {
                every = false;
                // Before arming this is the startup window, not a loss: the arming
                // verification and the relist re-read what it saw (`#1533`).
                if self.armed {
                    cache.mark_suspect_reason(&self.chan, "fill_writes_no_rows");
                }
            }
        }
        every
    }
}

/// One shadow evaluation under way, begun by [`Sink::shadow`]: hand it upstream's answer with
/// [`Shadowed::compare`]. One dropped without it, because the read failed, is counted with no
/// comparison. Either way it is decided and counted in a detached task: nothing waits for it.
#[derive(Debug)]
pub struct Shadowed {
    task: Option<Box<ShadowTask>>,
}

#[derive(Debug)]
struct ShadowTask {
    ask: Ask,
    /// The channel, as the cache names it, and the scope the evaluation read (a message's is
    /// found by the read): for the diagnostics.
    chan: ChanKey,
    scope: Option<Scope>,
    /// Why the request read, for the diagnostics.
    reason: crate::read_reason::ReadReason,
    /// Whether the answer was handed back from the cache ([`Sink::try_serve`]).
    served: bool,
    arrivals: Weak<Arrivals>,
    feed: shadow::Feed,
    live_fed: bool,
    /// [`MessageCache::fed_since_ms`] when the ask was made.
    fed_since_ms: Option<i64>,
    asked_ms: i64,
    /// When the request asked, by the monotonic clock, and how its reader was answered and how
    /// long after that: noted when the answer is ready, timed when the evaluation is counted.
    /// `#502 cache-serve-coverage`.
    began: Instant,
    answered: Option<(shadow::Answered, Duration)>,
    /// The evaluation reading the cache on the blocking pool, until awaited: by the counting
    /// task, or on the request's own path by [`Sink::try_serve`], which must know the verdict
    /// before it answers.
    reading: Option<tokio::task::JoinHandle<Evaluated>>,
    /// What the evaluation read, once awaited.
    evaluated: Option<Evaluated>,
    progress: Arc<ShadowProgress>,
    cache: Weak<MessageCache>,
}

/// What an evaluation read.
#[derive(Debug)]
struct Evaluated {
    read: Read<View>,
    barrier: bool,
    /// The latest drop of an offer for the channel in this process, when it read.
    dropped_ms: Option<i64>,
    /// The highest sequence number applied once it had read.
    applied_after: u64,
    /// How long after the ask it had read: what an answer from the cache would have waited.
    read_took: Duration,
}

impl Evaluated {
    /// No cache to read.
    fn off() -> Self {
        Self {
            read: Read::Off,
            barrier: false,
            dropped_ms: None,
            applied_after: 0,
            read_took: Duration::ZERO,
        }
    }
}

impl Shadowed {
    /// Compare what the cache would have answered with `upstream`'s answer, once the evaluation
    /// has read.
    ///
    /// Call it as soon as upstream has answered and BEFORE the request offers the cache what it
    /// read: what was queued by then is noted, and an evaluation that read past it may have read
    /// the request's own write, so it is counted `late`, with no verdict.
    pub fn compare(mut self, upstream: Upstream) {
        if let Some(mut task) = self.task.take() {
            task.answered_by(shadow::Answered::Upstream);
            let enqueued = task.cache.upgrade().map(|cache| cache.enqueued_seq());
            (*task).settle(Some((upstream, enqueued)));
        }
    }

    /// Hand this evaluation to the read running behind a cache-first
    /// answer: compared with that read's answer when it lands, as a
    /// served answer's is (`#2846`).
    #[must_use]
    pub fn into_pending(mut self) -> PendingServe {
        PendingServe {
            task: self.task.take(),
        }
    }

    /// Note upstream's first answer as [`Shadowed::compare`] would, what was queued by now with
    /// it, and leave the comparison to the caller, which may yet find the answer elsewhere: a
    /// lookup by id that missed a reply which the server then finds in the thread it knows the
    /// reply to be in (`#319 slack-reply-by-id`). Compared against that first answer, the reply the
    /// request then answers with would be counted as a row upstream no longer lists.
    ///
    /// Call it where [`Shadowed::compare`] would be called: as soon as upstream has answered, and
    /// before the request offers the cache what it read.
    #[must_use]
    pub fn hold(mut self, upstream: Upstream) -> HeldShadow {
        let task = self.task.take();
        let enqueued = task
            .as_ref()
            .and_then(|task| task.cache.upgrade())
            .map(|cache| cache.enqueued_seq());
        HeldShadow {
            task,
            first: Some(upstream),
            enqueued,
        }
    }
}

impl Drop for Shadowed {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            (*task).settle(None);
        }
    }
}

/// A shadow evaluation whose comparison waits for the request's final answer
/// ([`Shadowed::hold`]): compared with what the request found elsewhere
/// ([`HeldShadow::found`]), or with upstream's first answer when it found nothing more
/// ([`HeldShadow::nothing_more`]). Dropped without either, because the further read failed, it is
/// counted with no comparison. Whichever, what was queued when upstream first answered decides
/// whether the evaluation read the request's own writes.
#[derive(Debug)]
pub struct HeldShadow {
    task: Option<Box<ShadowTask>>,
    first: Option<Upstream>,
    enqueued: Option<u64>,
}

impl HeldShadow {
    /// The request answered with what it found elsewhere: compare with that.
    pub fn found(mut self, upstream: Upstream) {
        if let Some(mut task) = self.task.take() {
            task.answered_by(shadow::Answered::Upstream);
            (*task).settle(Some((upstream, self.enqueued)));
        }
    }

    /// The request found nothing more: compare with upstream's first answer, as
    /// [`Shadowed::compare`] would have.
    pub fn nothing_more(mut self) {
        if let (Some(mut task), Some(first)) = (self.task.take(), self.first.take()) {
            task.answered_by(shadow::Answered::Upstream);
            (*task).settle(Some((first, self.enqueued)));
        }
    }
}

impl Drop for HeldShadow {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            (*task).settle(None);
        }
    }
}

/// How long [`Sink::try_serve`] waits for its evaluation before the request goes upstream as
/// it always did: the barrier's own wait, the cache read, and room to spare, against a
/// provider read of seconds. A slower evaluation still counts, off the path, as a shadow.
pub const SERVE_WAIT: Duration = Duration::from_millis(300);

/// What [`Sink::try_serve`] decided. `#384 cache-serve`.
#[derive(Debug)]
pub enum ServeOutcome {
    /// Answer from the cache: the snapshot read, and the handle the background refresh hands
    /// upstream's answer to, so the serve is compared and counted like any shadow.
    Served(Box<ServedAnswer>),
    /// Go upstream as without serving, with this ask's shadow (when there is one) to hand the
    /// answer to, exactly as [`Sink::shadow`] returned it.
    NotServed(Option<Shadowed>),
}

/// The most replies of one thread a stale answer of All carries: the newest, as an upstream
/// All read brings a bounded number. `#611 timeline-read-failures`, `#2845
/// discord-all-cache-answer` (Discord's All is put together the same way).
const STALE_FLAT_REPLIES: usize = 20;

/// Why a stale answer may be missing messages, and the instant it is complete up to: what the
/// caller dates the page by and says in its `refresh_failed` (`#2845
/// discord-all-cache-answer`). Only a real shortfall makes one: a thread the file holds short
/// of its root's count, replies held with no listing behind them, a thread rooted outside the
/// page's window with replies inside it, a gap in Main's coverage, or thread records the list
/// cannot list. The reply cap alone never does: it is the page's normal bound, said by the
/// notice ([`bounded_all_notice`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyIncomplete {
    /// Why, in words for the reader.
    pub why: String,
    /// The instant the answer is complete up to, local time; `None` leaves the caller to date
    /// it by the scope's checked instant.
    pub as_of_ms: Option<i64>,
    /// Whether all it may lack is replies in threads not read in full: the channel's own messages
    /// are whole, up to when its newest end was last read.
    pub replies_only: bool,
}

/// The bounded-All notice: the wording an upstream All read uses when it brings a bounded
/// number of a thread's replies, for `long` threads the cap cut. The cap is the page's normal
/// bound, so this notice never marks the answer incomplete (`#2845 discord-all-cache-answer`).
fn bounded_all_notice(long: usize) -> Option<String> {
    if long == 0 {
        return None;
    }
    let threads = if long == 1 {
        "1 thread here has".to_owned()
    } else {
        format!("{long} threads here have")
    };
    Some(format!(
        "Some threads' replies are not in All: {threads} more than {STALE_FLAT_REPLIES} \
         replies, and All brings the newest {STALE_FLAT_REPLIES} of each; open a thread to \
         read all of it."
    ))
}

/// What putting All together from Main's rows and hled replies found ([`synthesise_flat`]).
struct FlatSynthesis {
    /// Threads the reply cap cut: the bounded notice's count, never an incompleteness.
    long: usize,
    /// Why the synthesis may be missing replies, when it may.
    incomplete: Option<CopyIncomplete>,
}

/// Put All together in `rows` (Main's rows of the page or step, oldest first): the newest held
/// replies of each thread rooted on them, capped at [`STALE_FLAT_REPLIES`], sorted and deduped
/// in. `below` is the step's boundary `(at_ms, id)` for a step back, so only replies below it
/// join; `None` for a newest page. `gap` says Main's own coverage does not prove the stretch
/// whole. `None` when a thread in doubt refuses the whole answer, as Slack's synthesis has
/// always refused it. `#2845 discord-all-cache-answer`: Discord's All joins Slack's here; its
/// proof is piecewise (Main's claims, each thread's listing or shortfall), never a Flat listing
/// (Discord's Flat page proves nothing, `observe::listed`).
///
/// The rows stay raw and the sentences follow `excluded` (`#3470`). The
/// caller drops hidden rows after its cursors are minted, so dropping
/// them here would break paging; but a hidden thread the cap cut, the
/// file holds short, or nobody has listed isn't a thread this answer may
/// be missing replies from, and neither is one rooted before the page.
/// `gap` keeps its raw meaning on purpose: a hole in Main's coverage may
/// hold ordinary messages whatever the rows around it turned out to be.
/// An internal caller passes an empty set and counts everything, as it
/// always did.
fn synthesise_flat(
    cache: &MessageCache,
    chan: &ChanKey,
    rows: &mut Vec<super::CachedMessage>,
    below: Option<(i64, &str)>,
    gap: bool,
    excluded: &Excluded,
) -> Option<FlatSynthesis> {
    let roots: Vec<(String, String, i64)> = rows
        .iter()
        .filter_map(|row| {
            row.message.thread.as_ref().and_then(|thread| {
                thread.is_root.then(|| {
                    (
                        thread.id.clone(),
                        row.message.id.as_str().to_owned(),
                        row.created_ms,
                    )
                })
            })
        })
        .collect();
    let bottom_ms = rows.first().map(|row| row.created_ms);
    let mut long = 0usize;
    let mut short_threads = 0usize;
    let mut short_counted = 0u64;
    let mut short_held = 0u64;
    let mut unproven_threads = 0usize;
    let mut oldest_short_root: Option<i64> = None;
    for (thread, root_id, root_ms) in &roots {
        // Counted in the sentences, or merely carried in the rows.
        let counted = !excluded.covers(Some(thread), root_id);
        let mut replies = match cache.newest(
            chan,
            &Scope::Thread(thread.clone()),
            STALE_FLAT_REPLIES.saturating_add(1),
        ) {
            Read::Served(replies) => replies,
            // A thread in doubt is in doubt for All too.
            Read::Blocked => return None,
            _ => Vec::new(),
        };
        if let Some((at_ms, below_id)) = below {
            replies.retain(|row| {
                row.created_ms < at_ms || (row.created_ms == at_ms && row.message.id.0 != below_id)
            });
        }
        if replies.len() > STALE_FLAT_REPLIES {
            if counted {
                long += 1;
            }
            replies.drain(..replies.len() - STALE_FLAT_REPLIES);
        }
        if !counted {
            rows.extend(replies);
            continue;
        }
        match cache.thread_shortfall(chan, thread).served().flatten() {
            Some((held, counted, short_root_ms)) => {
                short_threads += 1;
                short_counted = short_counted.saturating_add(counted);
                short_held = short_held.saturating_add(held);
                let at = short_root_ms.unwrap_or(*root_ms);
                oldest_short_root = Some(oldest_short_root.map_or(at, |old| old.min(at)));
            }
            // Replies held with no listing behind them are held, not proven: a count
            // alone does not prove them (Discord's counts are never exact), and a
            // shortfall's absence by held>=counted does not either. A listing of the
            // thread from its root is the proof.
            None if !replies.is_empty()
                && !thread_listing_proves(cache, chan, thread, *root_ms) =>
            {
                unproven_threads += 1;
            }
            None => {}
        }
        rows.extend(replies);
    }
    // Threads rooted before this stretch whose replies fall inside it: an upstream All read
    // brings them (it reads every thread, then pages by time); a Main-rooted synthesis does
    // not, and says so. Every record is scanned: the list is one indexed read, and a cap
    // here would hide exactly the old threads this check exists for.
    let mut outside_roots = 0usize;
    if let Some(bottom_ms) = bottom_ms {
        // An empty exclusion on purpose (`#3453`): this total is a scan bound for
        // `thread_list`, and a filtered count would make the All synthesis under-scan
        // and miss old threads.
        let scan = cache
            .thread_totals(chan, &Excluded::default())
            .served()
            .map_or(512, |(total, _)| {
                usize::try_from(total).unwrap_or(usize::MAX)
            });
        if let Read::Served(list) = cache.thread_list(chan, scan, &Excluded::default()) {
            for (record, root) in &list.threads {
                if root.created_ms >= bottom_ms
                    || roots.iter().any(|(id, _, _)| id == &record.thread_id)
                    || record.last_activity_ms < bottom_ms
                    || excluded.covers(Some(&record.thread_id), root.message.id.as_str())
                {
                    continue;
                }
                let in_stretch = match below {
                    None => true,
                    Some((at_ms, _)) => matches!(
                        cache.newest(chan, &Scope::Thread(record.thread_id.clone()), 1),
                        Read::Served(replies) if replies.iter().any(|row| {
                            row.created_ms >= bottom_ms && row.created_ms < at_ms
                        })
                    ),
                };
                if in_stretch {
                    outside_roots += 1;
                    oldest_short_root = Some(
                        oldest_short_root.map_or(root.created_ms, |old| old.min(root.created_ms)),
                    );
                }
            }
        }
    }
    rows.sort_by_key(|row| (row.created_ms, row.message.id.clone()));
    rows.dedup_by(|a, b| a.message.id == b.message.id);
    let mut parts: Vec<String> = Vec::new();
    if short_threads > 0 {
        parts.push(format!(
            "{} more replies than this server holds ({short_held} of {short_counted} read)",
            if short_threads == 1 {
                "1 thread here counts".to_owned()
            } else {
                format!("{short_threads} threads here count")
            }
        ));
    }
    if unproven_threads > 0 {
        parts.push(format!(
            "{} replies this server has not read in full",
            if unproven_threads == 1 {
                "1 thread here has".to_owned()
            } else {
                format!("{unproven_threads} threads here have")
            }
        ));
    }
    if outside_roots > 0 {
        parts.push(format!(
            "{} rooted before this page have replies in it that this server has not read",
            if outside_roots == 1 {
                "1 thread".to_owned()
            } else {
                format!("{outside_roots} threads")
            }
        ));
    }
    if gap {
        parts.push("this server's copy has a gap in this stretch".to_owned());
    }
    let incomplete = (!parts.is_empty()).then(|| CopyIncomplete {
        why: format!(
            "This server's copy may be missing replies: {}.",
            parts.join("; ")
        ),
        as_of_ms: oldest_short_root,
        replies_only: false,
    });
    Some(FlatSynthesis { long, incomplete })
}

/// Whether a listing of `thread`'s scope proves its replies whole from its root at
/// `root_ms`: a head whose listing began at or before the root, with coverage contiguous
/// from the root to the head's settled top. The serve rule's gap test, for one thread.
fn thread_listing_proves(cache: &MessageCache, chan: &ChanKey, thread: &str, root_ms: i64) -> bool {
    let query = shadow::Query::Newest {
        scope: Scope::Thread(thread.to_owned()),
        limit: 1,
    };
    // Coverage alone: this read counts no threads, so it excludes none.
    let Read::Served(view) = cache.shadow_view(chan, &query, &Excluded::default()) else {
        return false;
    };
    let Some(head) = view.head else {
        return false;
    };
    view.head_checked_from_ms
        .is_some_and(|from| from <= root_ms)
        && (head.settled_top() <= root_ms
            || super::coverage::covers(&view.coverage, root_ms, head.settled_top()).is_some())
}

/// Whether a thread's root, which its scope lacks, may go ahead of the `held` replies the scope
/// answers a page of `asked` with ([`Sink::stale_timeline`]): only where it sits over no gap, alone
/// or over at least as many replies as `record` counts exactly, with nothing more held below them
/// (`more_held`), and within the page. Over some replies of more it would say nothing is older
/// ([`super::below::reaches_start`]) above replies the file never held, and a step back would start
/// below it. `#688 vt-timeline-latency`.
fn root_over_no_gap(held: usize, asked: usize, more_held: bool, record: &ThreadRecord) -> bool {
    let replies = u64::try_from(held).unwrap_or(u64::MAX);
    let whole = held == 0
        || (record.reply_count_exact && record.reply_count.is_some_and(|count| replies >= count));
    whole && !more_held && held < asked
}

/// One thread's held name as a summary a classifier can judge (`#3470`),
/// with the root id its record names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldNameSummary {
    /// The summary: the held name as its title, and its root where the copy
    /// holds that root whole. A partial or missing root answers rootless,
    /// which is Discord's own shape where the lookup withheld it.
    pub summary: crate::threads::ThreadSummary,
    /// The root the thread record names, where it names one. It stands
    /// beside the summary because a rootless summary can't carry it, and
    /// the join shouldn't be lost with the root's text: teach
    /// `(summary.id, root_id)` through the classification's joins.
    pub root_id: Option<MessageId>,
}

/// Everything one channel's classification can learn from the copy, read in
/// one snapshot ([`Sink::classification_evidence`], `#3470`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClassificationEvidence {
    /// Whole roots whose text might be the fixed weekly title, and then
    /// the whole roots whose text might be a transcript's. Replies never
    /// stand here, since a reply can't class anything by its text.
    pub candidates: Vec<Message>,
    /// The plausible held names, each judged again by whoever observes them.
    pub held_names: Vec<HeldNameSummary>,
    /// The transcript classes whole rows carry, collapsed over the
    /// entries that repeat one. Teach them after the held names and the
    /// candidates, so a system row is standing before a class for the same
    /// thread arrives and the veto can refuse it.
    pub transcripts: Vec<super::CarriedTranscript>,
    /// The `(thread_id, root_id)` joins the thread records and the classed
    /// rows name for the candidates, the held names, the carried classes,
    /// and the threads the caller already knew.
    /// Teach them before the messages, so a threadless candidate root
    /// promotes straight into its thread.
    pub joins: Vec<(String, MessageId)>,
}

/// What the cache holds of a newest timeline page, handed back because upstream could not answer
/// it in time ([`Sink::stale_timeline`]). `#611 timeline-read-failures`.
#[derive(Clone, Debug)]
pub struct StaleTimeline {
    /// The messages, oldest first, each carrying the observation that set it (`observed_ms`),
    /// unstamped and unmarked as the cache holds them.
    pub messages: Vec<Message>,
    /// Whether the file holds any thread of the channel outside the
    /// excluded set the caller gave, whatever the raw rows carry.
    pub has_threads: bool,
    /// When the latest read of the scope's newest end the file records began, local time: what
    /// the answer is as of. `None` when no read of the newest end has landed.
    pub checked_ms: Option<i64>,
    /// The thread list's summaries, oldest activity first, for the Threads view (and no
    /// messages); empty for every other view. `#614 timeline-read-failures`.
    pub threads: Vec<crate::threads::ThreadSummary>,
    /// The thread list only: whether the file holds a further thread this
    /// view could list past the limit (`#3470`). The list carries no cursor
    /// of its own, so a page must take its `has_more` from here as well as
    /// from `next_before`, or a limit that filled reads as the end of the
    /// channel. False for every other view, whose way back is a cursor.
    pub has_more: bool,
    /// The thread list's way back, and its notice, taken from the upstream list it was merged
    /// into; `None` from the cache alone.
    pub next_before: Option<String>,
    /// See `next_before`.
    pub notice: Option<String>,
    /// Whether the file proves nothing of the view is older than its oldest message
    /// ([`super::below::reaches_start`]): a page that says so has no way back. Slack's All, by
    /// Main's claims. `#650 cache-first-older-reads`.
    pub reaches_start: bool,
    /// Why this answer may be missing messages, when it may ([`CopyIncomplete`]): the caller
    /// dates the page by it and says it, rather than the answer waiting upstream. `#2845
    /// discord-all-cache-answer`.
    pub incomplete: Option<CopyIncomplete>,
}

/// Why a dated empty answer withholds rows a copy holds (`#2847
/// held-gates-dated-answer`): the identity and access gates that keep
/// rows back, named on the page instead of waited out upstream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateReason {
    /// The provider's account has not been checked against the file yet.
    Unverified,
    /// The credential works but is another account's than the file's rows.
    Mismatched,
    /// The provider refused the credential.
    Suspended,
    /// Access to the scope is in doubt or lost.
    AccessDoubt,
    /// An erase of the scope, its channel or its provider is pending.
    ErasePending,
    /// No copy is open: closed, uninstalled, or failed to open (`#3204
    /// vibe-talk-no-copy-dated-answer`, provisional).
    NoCopy,
    /// A copy is nominally open but its read failed or found it off.
    CopyFailed,
    /// The channel has no route in the copy (the router may or may not
    /// still hold a client for it; the caller decides behind reads).
    Unrouted,
    /// The copy cannot put this thread list together (a bridge's, or a
    /// channel narrowed to one thread): upstream behind can.
    UnsupportedList,
}

impl GateReason {
    /// What the dated empty page says in `refresh_failed`, in the reader's words.
    #[must_use]
    pub const fn words(self) -> &'static str {
        match self {
            Self::Unverified => {
                "Saved messages are still being checked against this server's account; \
                 they will show once the check finishes."
            }
            Self::Mismatched => {
                "The saved messages here were read with a different account than this \
                 server's, so they are not shown."
            }
            Self::Suspended => {
                "This server's access to the chat service is refused right now, so \
                 saved messages are not shown."
            }
            Self::AccessDoubt => {
                "Access to this channel is in doubt, so its saved messages are not \
                 shown until a read succeeds."
            }
            Self::ErasePending => {
                "The saved messages are being erased; this view will fill again as \
                 they are read."
            }
            Self::NoCopy | Self::CopyFailed => {
                "This server's saved messages are unavailable right now; this view is \
                 being read."
            }
            Self::Unrouted => {
                "This channel has no route to this server's saved messages right now."
            }
            Self::UnsupportedList => {
                "This server's copy cannot put this thread list together; it is being read."
            }
        }
    }

    /// Whether no copy answer stands behind this one, so what lands
    /// behind it must survive to the next ordinary poll (`#3204`).
    #[must_use]
    pub const fn no_copy(self) -> bool {
        matches!(
            self,
            Self::NoCopy | Self::CopyFailed | Self::Unrouted | Self::UnsupportedList
        )
    }
}

/// What a read the copy cannot answer yet is answered with ([`Sink::miss_timeline`]):
/// a dated empty page, either because the copy holds nothing to hand back
/// ([`MissTimeline`]) or because an identity or access gate withholds what
/// it holds ([`GateReason`]). `#2848 cache-miss-at-once`, `#2847
/// held-gates-dated-answer`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MissAnswer {
    /// The copy holds nothing handable; the page is dated by what was checked.
    Miss(MissTimeline),
    /// Rows are withheld by a gate; the page names it and carries no
    /// metadata of the doubted scope.
    Gated(GateReason),
}

/// The facts a dated empty page needs. `#2848 cache-miss-at-once`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissTimeline {
    /// Whether the file holds any thread of the channel outside the
    /// excluded set the caller gave.
    pub has_threads: bool,
    /// When the scope's newest end was last listed, local time; `None` when no read of
    /// it has landed.
    pub checked_ms: Option<i64>,
    /// Threads view only: the list is proven empty for this view (no thread
    /// records outside the excluded set, Main listed), so
    /// the answer says there is nothing older rather than more coming.
    pub threads_empty_proven: bool,
    /// Why rows the copy holds are not on this page, when it holds some it may
    /// not hand back (every row a text no read has proven whole): the caller
    /// dates the page by it and says it, rather than the generic gathering
    /// words. `#2847 held-gates-dated-answer`.
    pub incomplete: Option<CopyIncomplete>,
}

/// What a thread list the copy couldn't hand back means for a caller
/// that needed it to name threads ([`Sink::absent_thread_list`], `#3468`).
/// An absent list isn't one fact: a channel with no threads, a channel
/// whose records the list can't carry, and a channel that needs no list
/// at all all answer `None` from [`Sink::stale_timeline`], and only the
/// first of those leaves a window proven.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbsentThreadList {
    /// No list could add anything: a Slack channel narrowed to one
    /// thread, whose Main already holds that thread's replies.
    NotNeeded,
    /// The copy proves this view has no threads, dated by Main's check.
    ProvenEmpty(Option<i64>),
    /// Threads may stand behind the absence — records the list can't
    /// carry, a list this shape doesn't keep, or a gate — dated by
    /// whatever check the copy can name.
    Doubted(Option<i64>),
}

/// How much of one thread the file holds ([`Sink::held_replies`]). `#708 vt-live-push`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldThread {
    /// Its newest replies, oldest first, up to what was asked and one more, each carrying the
    /// observation that set it (`observed_ms`).
    pub replies: Vec<Message>,
}

/// A thread whose root counts more replies than the file holds ([`Sink::thread_shortfall`]).
/// `#708 vt-live-push`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortfall {
    /// The replies the file holds.
    pub held: u64,
    /// The replies its root counts.
    pub counted: u64,
    /// When the root was created, provider time, when the file holds it.
    pub root_ms: Option<i64>,
}

/// A step back from a page answered from the cache, answered from the file
/// ([`Sink::held_below`]). `#650 cache-first-older-reads`.
#[derive(Clone, Debug)]
pub struct HeldBelow {
    /// The messages, oldest first, each carrying the observation that set it (`observed_ms`),
    /// unstamped and unmarked as the cache holds them.
    pub messages: Vec<Message>,
    /// Whether the file holds any thread of the channel outside the
    /// excluded set the caller gave, whatever the raw rows carry.
    pub has_threads: bool,
    /// Whether anything of the view is older than the oldest message.
    pub has_more: bool,
    /// Whether the claims prove every message of the answer: false for Slack's All, whose replies
    /// are the newest the file holds of each thread, as its stand-in's are.
    pub whole: bool,
    /// Whether the claims prove the whole STEP (nothing of the stretch missing, and
    /// `has_more` decided): false for a covered-suffix answer (`#2066
    /// vibe-talk-page-freeze`), whose rows are whole as far as they go but whose
    /// stretch may hold more upstream — it always says there is more below.
    pub proven: bool,
    /// When the oldest claim the step rests on was listed, local time: what it is as of.
    pub listed_ms: i64,
    /// How many messages of the view's scope are at or above the page's oldest, counted to
    /// [`Sink::held_below`]'s `newer_cap`: how far below the newest end the step lies.
    pub newer: usize,
    /// Why this step may be missing replies, when it may ([`CopyIncomplete`]): the caller
    /// dates the page by it and says it. `#2845 discord-all-cache-answer`.
    pub incomplete: Option<CopyIncomplete>,
    /// Whether the stretch this step served may itself be missing rows
    /// (`#3468`): rows no claim reaches, a snippet withheld from them, or
    /// a synthesis shortfall. A covered suffix alone isn't this — its
    /// rows are proven as far as they go, and only what's below them is
    /// in question — so a caller walking to an instant those rows cross
    /// hasn't crossed a hole, where the other shapes leave one inside
    /// whatever window they stand in.
    pub rows_doubted: bool,
    /// The bounded-All notice when the reply cap cut a thread of this step
    /// ([`bounded_all_notice`]); never an incompleteness.
    pub notice: Option<String>,
}

/// One message and its neighbours answered from the file ([`Sink::held_around`]): a stretch the
/// claims prove has no hole, and what may lie beyond each end of it. `#2426
/// vibe-talk-sparse-loading-program`, slice A.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldAround {
    /// The messages, oldest first, the target among them, each carrying the observation that set
    /// it (`observed_ms`), unstamped and unmarked as the cache holds them. Empty when not `held`.
    pub messages: Vec<Message>,
    /// Whether the file holds the target, whole, as a message of the view.
    pub held: bool,
    /// Whether the file holds any thread of the channel outside the
    /// excluded set the caller gave, whatever the raw rows carry.
    pub has_threads: bool,
    /// Whether anything of the view may be older than the oldest message.
    pub more_below: bool,
    /// Whether anything of the view may be newer than the newest message.
    pub more_above: bool,
    /// What the answer is as of: the oldest of the claims it rests on and of its messages' own
    /// observations. `None` when not `held`.
    pub observed_ms: Option<i64>,
    /// Slack's All only: the threads rooted in the stretch whose replies the file cannot prove
    /// whole ([`MessageCache::around_replies`]), by thread id, oldest root first. Their replies
    /// are left out of `messages`.
    pub replies_left_out: Vec<String>,
    /// The messages among them whose text the file hasn't proven whole, by
    /// id (`#3470`). Around keeps a partial neighbour where other reads drop
    /// one, and a snippet that happens to equal a fixed title mustn't class
    /// a conversation: the caller serves these rows and teaches its
    /// classification everything else. The target is never here, since a
    /// partial target isn't held at all.
    pub partial: Vec<MessageId>,
}

impl HeldAround {
    /// The answer when the file cannot say: nothing held, and anything may lie either way.
    #[must_use]
    pub fn unheld() -> Self {
        Self {
            messages: Vec::new(),
            held: false,
            has_threads: false,
            more_below: true,
            more_above: true,
            observed_ms: None,
            replies_left_out: Vec::new(),
            partial: Vec::new(),
        }
    }
}

/// The scope whose order an `around` read of `view` places neighbours by, on a channel of
/// `shape`: Main's own, and a bridge's Flat list, the scopes a newest page of those views is
/// served from. `None` for an All view the copy keeps no order of (Slack's, put together from
/// Main and each thread by [`slack_all_around`] instead; Discord's), where the read answers the
/// message alone.
fn around_scope(shape: Shape, view: TimelineView) -> Option<Scope> {
    match (shape, view) {
        (Shape::SlackThread, _) | (_, TimelineView::Main) => Some(Scope::Main),
        (Shape::Bridge, TimelineView::Flat) => Some(Scope::Flat),
        _ => None,
    }
}

/// The rows an around read of `scope` serves, oldest first with the message `id` among them, and
/// what the claims proved of them ([`super::around`]); with no scope, the message alone and more
/// both ways. `None` when the file does not hold the message (in the scope), whole, or the read is
/// blocked. Run off the async threads. `#2426`, slice A.
fn proven_around(
    cache: &MessageCache,
    chan: &ChanKey,
    scope: Option<Scope>,
    id: &str,
    (below, above): (usize, usize),
    excluded: &Excluded,
) -> Option<(Vec<CachedMessage>, super::around::Around, bool)> {
    let scoped = scope.is_some();
    // One more each way than asked: the rows that say whether the file holds more.
    let query = shadow::Query::Around {
        scope,
        id: id.to_owned(),
        below: below.saturating_add(1),
        above: above.saturating_add(1),
    };
    // Raw rows and proof; `excluded` decides `has_threads` alone, since
    // the caller classes what came back before it decides `held`.
    let Read::Served(view) = cache.shadow_view(chan, &query, excluded) else {
        return None;
    };
    let at = view
        .rows
        .iter()
        .position(|row| row.message.id.as_str() == id)?;
    let mut rows = view.rows;
    let mut newer = rows.split_off(at + 1);
    let target = rows.pop()?;
    let mut older = rows;
    if target.content_partial {
        return None;
    }
    let more_older = older.len() > below;
    if more_older {
        older.remove(0);
    }
    let more_newer = newer.len() > above;
    newer.truncate(above);
    let proof = if scoped {
        // A drop the writer has not recorded yet counts as one it has, as for a step back.
        let dropped_ms = view.dropped_ms.max(cache.last_drop_ms(chan));
        super::around::around(
            &view.coverage,
            view.head.as_ref(),
            dropped_ms,
            &target,
            (&older, below, more_older),
            (&newer, more_newer),
        )
    } else {
        alone(older.len())
    };
    newer.truncate(proof.newer_to);
    let served = older
        .drain(proof.older_from..)
        .chain(std::iter::once(target))
        .chain(newer)
        .collect();
    Some((served, proof, view.has_threads))
}

/// What serving the target alone proves: nothing either way.
fn alone(older: usize) -> super::around::Around {
    super::around::Around {
        older_from: older,
        newer_to: 0,
        more_below: true,
        more_above: true,
        listed_ms: None,
    }
}

/// The answer from served rows and their proof.
fn held_answer(
    served: Vec<CachedMessage>,
    proof: &super::around::Around,
    has_threads: bool,
    replies_left_out: Vec<String>,
) -> HeldAround {
    let observed_ms = served
        .iter()
        .map(|row| row.observed_ms)
        .chain(proof.listed_ms)
        .min();
    let partial = served
        .iter()
        .filter(|row| row.content_partial)
        .map(|row| row.message.id.clone())
        .collect();
    HeldAround {
        messages: served
            .into_iter()
            .map(|row| {
                let mut message = row.message;
                message.observed_ms = Some(row.observed_ms);
                message
            })
            .collect(),
        held: true,
        has_threads,
        more_below: proof.more_below,
        more_above: proof.more_above,
        observed_ms,
        replies_left_out,
        partial,
    }
}

/// An around read of Slack's All, put together as its pages from the file are
/// ([`Sink::held_around`]): Main's proven stretch around the message, or around its root for a
/// reply, and the proven newest replies of each thread rooted in it. A reply whose thread is not
/// proven, that is older than the newest replies All carries of it, or whose root Main does not
/// hold, is answered alone. `None` when the file does not hold
/// the message whole, or a scope read is blocked: a thread in doubt is in doubt for All too, as
/// for the stand-in. Run off the async threads. `#2426`.
fn slack_all_around(
    cache: &MessageCache,
    chan: &ChanKey,
    id: &str,
    counts: (usize, usize),
    excluded: &Excluded,
) -> Option<HeldAround> {
    let target = match cache.message(chan, &MessageId(id.to_owned())) {
        Read::Served(Some(row)) if !row.content_partial => row,
        _ => return None,
    };
    let reply_root = target
        .message
        .thread
        .as_ref()
        .filter(|thread| !thread.is_root && !thread.broadcast)
        .and_then(|thread| thread.root_message_id.clone());
    // The message alone, as a view the file keeps no order of answers it.
    let lone = || {
        proven_around(cache, chan, None, id, (0, 0), excluded)
            .map(|(rows, proof, has_threads)| held_answer(rows, &proof, has_threads, Vec::new()))
    };
    let anchor = reply_root.as_ref().map_or(id, MessageId::as_str);
    let Some((main, proof, has_threads)) =
        proven_around(cache, chan, Some(Scope::Main), anchor, counts, excluded)
    else {
        // Main does not hold the root (or the message): nothing places it in All.
        return lone();
    };
    let mut rows = main.clone();
    let mut left_out = Vec::new();
    for root in &main {
        let Some(thread) = root.message.thread.as_ref().filter(|thread| thread.is_root) else {
            continue;
        };
        match cache.around_replies(
            chan,
            &thread.id,
            (&root.message.id, root.created_ms, thread.reply_count),
            STALE_FLAT_REPLIES,
        ) {
            Read::Served(super::AroundReplies::Proven(replies)) => rows.extend(replies),
            Read::Served(super::AroundReplies::Unproven) => left_out.push(thread.id.clone()),
            Read::Served(super::AroundReplies::None) => {}
            _ => return None,
        }
    }
    rows.sort_by_key(|row| (row.created_ms, row.message.id.clone()));
    rows.dedup_by(|a, b| a.message.id == b.message.id);
    if reply_root.is_some() && !rows.iter().any(|row| row.message.id == target.message.id) {
        return lone();
    }
    Some(held_answer(rows, &proof, has_threads, left_out))
}

/// An answer to hand back from the cache. `#384 cache-serve`.
#[derive(Debug)]
pub struct ServedAnswer {
    /// What the evaluation read of the channel, in one snapshot: the rows to answer with, and
    /// the head and coverage the rule served on.
    pub view: View,
    /// Hand the refreshing read's answer here once upstream has spoken.
    pub pending: PendingServe,
}

/// A served answer's comparison, waiting for the background refresh's word from upstream:
/// [`PendingServe::compare`] with it, or dropped when the refresh failed, counted with no
/// comparison either way settled. `#384 cache-serve`.
#[derive(Debug)]
pub struct PendingServe {
    task: Option<Box<ShadowTask>>,
}

impl PendingServe {
    /// Compare what was served with what the refresh read upstream, as
    /// [`Shadowed::compare`] does before that read is offered to the cache.
    pub fn compare(mut self, upstream: Upstream) {
        if let Some(task) = self.task.take() {
            let enqueued = task.cache.upgrade().map(|cache| cache.enqueued_seq());
            (*task).settle(Some((upstream, enqueued)));
        }
    }
}

impl Drop for PendingServe {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            (*task).settle(None);
        }
    }
}

impl ShadowTask {
    /// Note that the request's reader has its answer now, `answered` so; the first note stands.
    fn answered_by(&mut self, answered: shadow::Answered) {
        if self.answered.is_none() {
            self.answered = Some((answered, self.began.elapsed()));
        }
    }

    /// Await the evaluation's read of the cache, once: what counting decides on.
    async fn evaluate(&mut self) {
        if self.evaluated.is_none() {
            if let Some(reading) = self.reading.take() {
                self.evaluated = reading.await.ok();
            }
        }
    }

    /// [`ShadowTask::evaluate`] given at most `wait`: what [`Sink::try_serve`] awaits before
    /// answering from the cache. On timeout the read is still running and its handle is kept,
    /// so the evaluation is still counted off the path exactly as a shadow's is — a slower
    /// evaluation is evidence about the cache, and dropping it from the counts would hide
    /// precisely that.
    ///
    /// Returns whether the evaluation has read.
    async fn evaluate_for(&mut self, wait: Duration) -> bool {
        if self.evaluated.is_some() {
            return true;
        }
        let Some(reading) = self.reading.as_mut() else {
            return false;
        };
        match tokio::time::timeout(wait, reading).await {
            Ok(read) => {
                self.evaluated = read.ok();
                self.reading = None;
                true
            }
            Err(_) => false,
        }
    }

    /// Decide, compare and count, in a detached task.
    fn settle(self, upstream: Option<(Upstream, Option<u64>)>) {
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            drop(runtime.spawn(self.count(upstream)));
        } else {
            // No runtime to count it on; a request always has one.
            self.progress.counted.fetch_add(1, Ordering::SeqCst);
            self.progress.changed.notify_waiters();
        }
    }

    async fn count(mut self, upstream: Option<(Upstream, Option<u64>)>) {
        self.evaluate().await;
        let Self {
            ask,
            chan,
            scope,
            reason,
            served,
            arrivals,
            feed,
            live_fed,
            fed_since_ms,
            asked_ms,
            answered,
            evaluated,
            progress,
            cache,
            ..
        } = self;
        let consumer = ask.consumer();
        if let Some((answered, took)) = answered {
            progress.tallies.timed(consumer, answered, took);
        }
        if let Some(Evaluated {
            read,
            barrier,
            dropped_ms,
            applied_after,
            read_took,
        }) = evaluated
        {
            let (decision, view) = match read {
                Read::Served(view) => {
                    let past = upstream
                        .as_ref()
                        .and_then(|(_, enqueued)| *enqueued)
                        .is_some_and(|enqueued| applied_after > enqueued);
                    if past || shadow::late(&view, asked_ms) {
                        (Decision::Late, None)
                    } else {
                        let facts = shadow::Facts {
                            asked_ms,
                            live_fed,
                            fed_since_ms,
                            dropped_ms,
                            barrier,
                            feed,
                        };
                        (shadow::decide(&ask, &view, &facts), Some(view))
                    }
                }
                Read::Off => (Decision::Miss(Miss::Off), None),
                Read::Blocked | Read::Moved | Read::Failed(_) => {
                    (Decision::Miss(Miss::Blocked), None)
                }
            };
            progress.tallies.decided(consumer, decision);
            if let (Decision::Miss(Miss::Gap), Some(view)) = (decision, &view) {
                if let Some(causes) = shadow::gap_causes(&ask, view) {
                    progress.tallies.gapped(consumer, &causes);
                }
            }
            // Timed only beside an upstream answer, as the reads it is set against are.
            if decision == Decision::Serve && !served && upstream.is_some() {
                progress
                    .tallies
                    .timed(consumer, shadow::Answered::Would, read_took);
            }
            if let (Decision::Serve, Some(view), Some((upstream, _))) = (decision, &view, &upstream)
            {
                if let Some((comparison, detail)) =
                    shadow::compare_detail(&ask, view, upstream, asked_ms)
                {
                    progress.tallies.compared(consumer, &comparison);
                    if comparison != shadow::Comparison::default() {
                        let context = NoteContext {
                            consumer,
                            chan: &chan,
                            scope: scope.as_ref().or(view.home.as_ref()),
                            reason,
                            served,
                            asked_ms,
                            live_fed,
                            view,
                        };
                        note(&progress, &context, &comparison, &detail, &arrivals, &cache).await;
                    }
                }
            }
        }
        progress.counted.fetch_add(1, Ordering::SeqCst);
        progress.changed.notify_waiters();
    }
}

/// What one diagnostic line says beside a comparison's counts. `#497 cache-shadow-missing-row`.
struct NoteContext<'a> {
    consumer: shadow::Consumer,
    chan: &'a ChanKey,
    scope: Option<&'a Scope>,
    reason: crate::read_reason::ReadReason,
    served: bool,
    asked_ms: i64,
    live_fed: bool,
    view: &'a View,
}

/// A time as an offset from the ask, `+1200ms` or `-35000ms`, or `none`: short, and read at a
/// glance against the read the answer rests on. Provider times and local ones alike, both wall
/// clocks.
fn since_ask(at: Option<i64>, asked_ms: i64) -> String {
    at.map_or_else(
        || "none".to_owned(),
        |at| format!("{:+}ms", at.saturating_sub(asked_ms)),
    )
}

/// What the read scope's coverage says of instant `at`: above the head, in its unsettled band
/// (held by the latest read of the newest end alone), inside a claim (its source and when it was
/// listed), or nowhere.
fn claim_at(view: &View, at: i64, asked_ms: i64) -> String {
    if let Some(head) = view.head {
        if at > head.head_ms {
            return "above-head".to_owned();
        }
        if at >= head.settled_top() {
            return "band".to_owned();
        }
    }
    view.coverage
        .iter()
        .find(|interval| interval.t0_ms <= at && at < interval.t1_ms)
        .map_or_else(
            || "uncovered".to_owned(),
            |interval| {
                format!(
                    "{}@{}",
                    interval.source.as_str(),
                    since_ask(Some(interval.listed_ms), asked_ms)
                )
            },
        )
}

/// What the file holds of a message the answer lacked, read after the comparison: held (when last
/// seen, and in which scopes), tombstoned, absent, or not read.
fn file_row(cache: &MessageCache, chan: &ChanKey, id: &MessageId, asked_ms: i64) -> String {
    match cache.message(chan, id).served() {
        Some(Some(row)) => {
            let scopes = cache
                .memberships(chan, id)
                .served()
                .unwrap_or_default()
                .iter()
                .map(Scope::key)
                .collect::<Vec<_>>()
                .join("+");
            format!(
                "held(observed={},scopes={scopes})",
                since_ask(Some(row.observed_ms), asked_ms)
            )
        }
        Some(None) => match cache.tombstoned(chan, id).served() {
            Some(true) => "tombstoned".to_owned(),
            Some(false) => "absent".to_owned(),
            None => "unread".to_owned(),
        },
        None => "unread".to_owned(),
    }
}

/// One message of a diagnostic line: its id, its times as offsets from the ask, where the read
/// scope's coverage puts it, how it reached the cache, and what the file holds of it.
fn describe(
    row: &Differing,
    context: &NoteContext<'_>,
    arrivals: Option<&Arrivals>,
    files: &HashMap<String, String>,
) -> String {
    let asked = context.asked_ms;
    let mut out = format!("{} created={}", row.id, since_ask(row.created_ms, asked));
    if let Some(created) = row.created_ms {
        out.push_str(&format!(
            " claim={}",
            claim_at(context.view, created, asked)
        ));
    }
    if let Some(held) = row.held {
        out.push_str(&format!(
            " observed={} vouched={}{}",
            since_ask(Some(held.observed_ms), asked),
            since_ask(held.vouched_ms, asked),
            if held.partial { " partial" } else { "" }
        ));
    }
    match arrivals.and_then(|arrivals| arrivals.of(context.chan, &row.id)) {
        Some(arrived) => {
            let one = |at: super::arrivals::Arrival| {
                format!(
                    "{}/{}@{}",
                    at.by,
                    at.kind,
                    since_ask(Some(at.offered_ms), asked)
                )
            };
            out.push_str(&format!(" arrived={}", one(arrived.first)));
            if arrived.latest != arrived.first {
                out.push_str(&format!(",latest={}", one(arrived.latest)));
            }
        }
        None => out.push_str(" arrived=never"),
    }
    if let Some(file) = files.get(&row.id) {
        out.push_str(&format!(" file={file}"));
    }
    out
}

/// At most [`NOTED_ROWS`] messages, described, and a count of the rest.
fn describe_all(
    rows: &[Differing],
    context: &NoteContext<'_>,
    arrivals: Option<&Arrivals>,
    files: &HashMap<String, String>,
) -> String {
    let mut parts: Vec<String> = rows
        .iter()
        .take(NOTED_ROWS)
        .map(|row| describe(row, context, arrivals, files))
        .collect();
    if rows.len() > NOTED_ROWS {
        parts.push(format!("+{} more", rows.len() - NOTED_ROWS));
    }
    parts.join("; ")
}

/// Write one line about a comparison that found anything: a `warn` for a difference, an `info`
/// for messages written only past the end of the answer's claim ([`shadow::claim_end`]). Content-free: ids, times,
/// counts and words this server chooses, never a word of text. At most [`NOTES_PER_HOUR`] of
/// each, the rest counted and said by the next. `#497 cache-shadow-missing-row`.
async fn note(
    progress: &ShadowProgress,
    context: &NoteContext<'_>,
    comparison: &shadow::Comparison,
    detail: &shadow::Detail,
    arrivals: &Weak<Arrivals>,
    cache: &Weak<MessageCache>,
) {
    let kind = if comparison.agreed() {
        NoteKind::Past
    } else {
        NoteKind::Differs
    };
    let Some(held_back) = lock(&progress.notes).take(kind, Instant::now()) else {
        return;
    };
    // What the file holds of what the answer lacked, read now: a later write (the request's own,
    // even) may show in it, and its times say so.
    let lacked: Vec<MessageId> = detail
        .missing
        .iter()
        .chain(&detail.stale)
        .chain(&detail.newer)
        .take(3 * NOTED_ROWS)
        .map(|row| MessageId(row.id.clone()))
        .collect();
    let files = match cache.upgrade() {
        Some(cache) if !lacked.is_empty() => {
            let chan = context.chan.clone();
            let asked_ms = context.asked_ms;
            tokio::task::spawn_blocking(move || {
                lacked
                    .iter()
                    .map(|id| (id.0.clone(), file_row(&cache, &chan, id, asked_ms)))
                    .collect::<HashMap<_, _>>()
            })
            .await
            .unwrap_or_default()
        }
        _ => HashMap::new(),
    };
    let arrivals = arrivals.upgrade();
    let arrivals = arrivals.as_deref();
    let asked = context.asked_ms;
    let view = context.view;
    let head = view.head;
    let rows = |list: &[Differing]| describe_all(list, context, arrivals, &files);
    macro_rules! line {
        ($level:ident, $message:literal) => {
            tracing::$level!(
                consumer = context.consumer.label(),
                served = context.served,
                provider = %context.chan.provider_key,
                channel = %context.chan.channel_id,
                scope = %context.scope.map_or_else(|| "none".to_owned(), Scope::key),
                read_reason = context.reason.as_str(),
                live_fed = context.live_fed,
                asked_ms = asked,
                version = %since_ask(detail.version_ms, asked),
                claim_end = %since_ask(detail.claim_end_ms, asked),
                head = %since_ask(head.map(|head| head.head_ms), asked),
                settled_top = %since_ask(head.map(|head| head.settled_top()), asked),
                checked_from = %since_ask(view.head_checked_from_ms, asked),
                window_rows = view.rows.len(),
                window_oldest = %since_ask(view.rows.first().map(|row| row.created_ms), asked),
                window_newest = %since_ask(view.rows.last().map(|row| row.created_ms), asked),
                compared_from = %since_ask(detail.from_ms, asked),
                compared_until = %since_ask(detail.until_ms, asked),
                upstream_rows = detail.upstream_rows,
                upstream_oldest = %since_ask(detail.upstream_oldest_ms, asked),
                upstream_newest = %since_ask(detail.upstream_newest_ms, asked),
                upstream_bounded = detail.upstream_bounded,
                missing_rows = comparison.missing,
                stale_rows = comparison.stale,
                newer_rows = comparison.newer,
                extra_rows = comparison.extra,
                content_differs = comparison.differs,
                missing = %rows(&detail.missing),
                stale = %rows(&detail.stale),
                newer = %rows(&detail.newer),
                extra = %rows(&detail.extra),
                differs = %rows(&detail.differs),
                held_back,
                $message
            )
        };
    }
    match kind {
        NoteKind::Differs => line!(
            warn,
            "the message cache's would-be answer differed from its provider's; times are \
             offsets from the ask"
        ),
        NoteKind::Past => line!(
            info,
            "the message cache's would-be answer lacked only messages written past the end of \
             what it claims (stale: before the ask; newer: after it); times are offsets from the \
             ask"
        ),
    }
}

/// Every consumer's read latencies, one `;`-separated entry per consumer and way of answering
/// that timed any read: `timeline_fallback cache n=53 p50_ms=0.4 p90_ms=0.9 p99_ms=2.1`. `none`
/// when nothing was timed. Names and numbers only. `#502 cache-serve-coverage`.
#[must_use]
pub fn read_timings(consumers: &[shadow::ConsumerCounts]) -> String {
    // Microseconds to milliseconds with one decimal, as a figure to read.
    #[allow(clippy::cast_precision_loss)]
    let ms = |us: u64| (us as f64 / 100.0).round() / 10.0;
    let entries: Vec<String> = consumers
        .iter()
        .flat_map(|counts| {
            shadow::Answered::ALL.iter().filter_map(move |&answered| {
                let summary = counts.latency.of(answered);
                (summary.n > 0).then(|| {
                    format!(
                        "{} {} n={} p50_ms={} p90_ms={} p99_ms={}",
                        counts.consumer,
                        answered.label(),
                        summary.n,
                        ms(summary.p50_us),
                        ms(summary.p90_us),
                        ms(summary.p99_us)
                    )
                })
            })
        })
        .collect();
    if entries.is_empty() {
        "none".to_owned()
    } else {
        entries.join("; ")
    }
}

/// The hourly line's `gap` misses by cause (`#510 cache-serve-every-read`): one entry per
/// consumer that had any, `<consumer> <cause>=<count> ...`, joined by `; `; `none` when none had.
#[must_use]
pub fn gap_causes(consumers: &[shadow::ConsumerCounts]) -> String {
    let entries: Vec<String> = consumers
        .iter()
        .filter(|counts| counts.gaps != shadow::GapCounts::default())
        .map(|counts| {
            let causes: Vec<String> = shadow::GapCounts::LABELS
                .iter()
                .zip(counts.gaps.each())
                .map(|(label, n)| format!("{label}={n}"))
                .collect();
            format!("{} {}", counts.consumer, causes.join(" "))
        })
        .collect();
    if entries.is_empty() {
        "none".to_owned()
    } else {
        entries.join("; ")
    }
}

/// Wait up to `wait` for what was offered up to `target` to be applied to the cache `weak` names,
/// holding the cache only while looking, so one taken out from behind the sink meanwhile closes as
/// soon as its other holders let it go. Raises the writer's flush flag while there is anything to
/// wait for, as every barrier does.
fn barrier(weak: &Weak<MessageCache>, target: u64, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        let Some(cache) = weak.upgrade() else {
            return false;
        };
        if cache.barrier_to_blocking(target, Duration::ZERO) {
            return true;
        }
        drop(cache);
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

impl Sink {
    /// A sink with no cache behind it: every fill is refused.
    #[must_use]
    pub fn off() -> Self {
        Self::default()
    }

    /// Attach what opens, switches and erases the cache file: once per sink, by
    /// [`super::lifecycle::start`].
    pub(crate) fn attach_lifecycle(&self, lifecycle: Arc<Lifecycle>) {
        let _ = self.lifecycle.set(lifecycle);
    }

    /// Whether a cache is open behind the sink (a file, or the ephemeral
    /// copy): what the branches that used to ask whether serving was on
    /// ask now (`#2846 serve-off-upstream-first`).
    #[must_use]
    pub fn cache_open(&self) -> bool {
        self.cache().is_some_and(|cache| cache.is_open())
    }

    /// Whether a copy subsystem stands behind this sink at all: the
    /// server started its lifecycle (production always does), or a cache
    /// was installed. A sink with neither is a test or tool state that
    /// never had a copy, not a copy that failed (`#3204`), so its reads
    /// keep the in-band path rather than a dated unavailable answer.
    #[must_use]
    pub fn copy_expected(&self) -> bool {
        self.lifecycle.get().is_some() || self.ever_installed.load(Ordering::SeqCst)
    }

    /// Since when every change `route`'s channel's live feed offered has reached the file, for
    /// the shadow's facts — now judged per provider (`#384 cache-serve`, requirement (g) of
    /// `#297 cache-coverage-races`). A polled channel's feed vouches for nothing, as before. Any
    /// other channel's vouches only while an adapter is actually pushing for its provider: the
    /// latest push recorded for the provider (any of its channels) no more than
    /// [`shadow::FED_PUSH_RECENT_MS`] ago by the cache's clock. `[ingest]` merely being enabled
    /// proves nothing: an adapter that never connects delivers no deletion.
    fn fed_since_for(&self, route: &Route, cache: &MessageCache) -> Option<i64> {
        if route.polled {
            return None;
        }
        let last = lock(&self.state.pushed).get(&route.key).copied()?;
        (cache.now_ms().saturating_sub(last) <= shadow::FED_PUSH_RECENT_MS)
            .then(|| cache.fed_since_ms())
    }

    /// Claim the background refresh of one served read, or `None` when one is already running:
    /// a page reloaded twice starts one upstream read, not two. The claim is given up when the
    /// returned guard is dropped. `#384 cache-serve`.
    #[must_use]
    pub fn claim_refresh(&self, key: RefreshKey) -> Option<RefreshClaim> {
        lock(&self.state.refreshing)
            .insert(key.clone())
            .then(|| RefreshClaim {
                state: Arc::downgrade(&self.state),
                key,
            })
    }

    /// Whether a read under `key` is running now ([`Self::claim_refresh`]).
    #[must_use]
    pub fn refresh_running(&self, key: &RefreshKey) -> bool {
        lock(&self.state.refreshing).contains(key)
    }

    /// Whether any claimed read is running now. For tests waiting for
    /// behind reads as a condition.
    #[doc(hidden)]
    #[must_use]
    pub fn any_refresh_running(&self) -> bool {
        !lock(&self.state.refreshing).is_empty()
    }

    /// Remember a thread list read upstream in full, of the view `key` names
    /// ([`RefreshKey::view`]). `#614 timeline-read-failures`.
    pub fn note_upstream_read(&self, key: RefreshKey, list: UpstreamList) {
        lock(&self.state.upstream_reads).insert(key, (Instant::now(), list));
    }

    /// The latest thread list read upstream in full of the view `key` names, when it answered
    /// within `within`. `#614 timeline-read-failures`.
    #[must_use]
    pub fn upstream_read_within(&self, key: &RefreshKey, within: Duration) -> Option<UpstreamList> {
        lock(&self.state.upstream_reads)
            .get(key)
            .filter(|(at, _)| at.elapsed() < within)
            .map(|(_, list)| list.clone())
    }

    /// Make every remembered upstream list `by` older. For tests of what happens as one ages.
    #[doc(hidden)]
    pub fn age_upstream_reads(&self, by: Duration) {
        for (at, _) in lock(&self.state.upstream_reads).values_mut() {
            *at = at.checked_sub(by).unwrap_or(*at);
        }
    }

    /// Whether the cache holds `thread` of `channel` blocked: access to it in doubt or lost, or an
    /// erase of it pending. `#614 timeline-read-failures`.
    #[must_use]
    pub fn thread_blocked(&self, channel: &ChannelId, thread: &str) -> bool {
        match (self.cache(), self.chan_key(channel)) {
            (Some(cache), Some(chan)) => cache.thread_blocked(&chan, thread),
            _ => false,
        }
    }

    /// The replies of `thread` of `channel` the file holds, the newest `up_to` and one more:
    /// what the live poller compares with what the thread's root counts (`#708 vt-live-push`). `None` when the file cannot say: no cache, the channel not
    /// routed to it, or the thread's scope blocked. A partial text (a push no read proved whole)
    /// counts: the reply is held, only its text is in doubt.
    pub async fn held_replies(
        &self,
        channel: &ChannelId,
        thread: &str,
        up_to: u64,
    ) -> Option<HeldThread> {
        let cache = self.cache().filter(|cache| cache.is_open())?;
        let chan = self.chan_key(channel)?;
        let thread = thread.to_owned();
        let limit = usize::try_from(up_to)
            .unwrap_or(usize::MAX)
            .saturating_add(2);
        tokio::task::spawn_blocking(move || {
            let Read::Served(rows) = cache.newest(&chan, &Scope::Thread(thread), limit) else {
                return None;
            };
            let replies = rows
                .into_iter()
                .filter(|row| {
                    row.message
                        .thread
                        .as_ref()
                        .is_none_or(|thread| !thread.is_root)
                })
                .map(|row| Message {
                    observed_ms: Some(row.observed_ms),
                    ..row.message
                })
                .collect();
            Some(HeldThread { replies })
        })
        .await
        .ok()
        .flatten()
    }

    /// Message `id` of `channel` as the file holds it, when its text is whole: what a change to
    /// it that arrives without its text is applied to (`#708 vt-live-push`). `None` when the file
    /// cannot say: no cache, the channel not routed to it, the message not held, or held only as a
    /// push no read proved whole.
    pub async fn held_message(&self, channel: &ChannelId, id: &MessageId) -> Option<Message> {
        let cache = self.cache().filter(|cache| cache.is_open())?;
        let chan = self.chan_key(channel)?;
        let id = id.clone();
        tokio::task::spawn_blocking(move || {
            let row = cache.message(&chan, &id).served().flatten()?;
            (!row.content_partial).then_some(Message {
                observed_ms: Some(row.observed_ms),
                ..row.message
            })
        })
        .await
        .ok()
        .flatten()
    }

    /// Whether the file is short of `thread` of `channel`: its root counts more replies than the
    /// file holds (`#708 vt-live-push`). `None` when it is not, or cannot say (no cache, the
    /// channel not routed to it, the thread's scope blocked, no count known).
    pub async fn thread_shortfall(&self, channel: &ChannelId, thread: &str) -> Option<Shortfall> {
        let cache = self.cache().filter(|cache| cache.is_open())?;
        let chan = self.chan_key(channel)?;
        let thread = thread.to_owned();
        tokio::task::spawn_blocking(move || {
            let (held, counted, root_ms) = cache.thread_shortfall(&chan, &thread).served()??;
            Some(Shortfall {
                held,
                counted,
                root_ms,
            })
        })
        .await
        .ok()
        .flatten()
    }

    /// What opens, switches and erases the cache file, once the server has started it.
    #[must_use]
    pub fn lifecycle(&self) -> Option<&Arc<Lifecycle>> {
        self.lifecycle.get()
    }

    /// Have the store's summaries kept in step with every cache installed from now on: see
    /// [`super::orphans`]. Once per sink; the server attaches its own before it installs a cache.
    pub fn attach_summaries(&self, summaries: Summaries) {
        let _ = self.state.summaries.set(summaries);
    }

    /// Put `cache` behind the sink. If the sink is armed, the latest route snapshot is sent to it
    /// at once: the cache serves and accepts nothing until it has one.
    ///
    /// When the server's summaries are attached and a runtime is running, this first starts the
    /// task that deletes the store's summaries the cache learns are stale ([`super::orphans`]),
    /// so it hears of the very first sweep. It ends when the cache does.
    ///
    /// Every provider is unverified against the new cache, and once the sink is armed, each is
    /// asked which account it is: see the module documentation.
    pub fn install(&self, cache: Arc<MessageCache>) {
        self.ever_installed.store(true, Ordering::SeqCst);
        let state = &self.state;
        if let (Some(summaries), Ok(runtime)) =
            (state.summaries.get(), tokio::runtime::Handle::try_current())
        {
            let handled = Arc::new(AtomicU64::new(0));
            *state.orphans.lock().unwrap_or_else(PoisonError::into_inner) = OrphanProgress {
                handled: Arc::clone(&handled),
                sent_before: cache.stats().orphans_sent,
            };
            runtime.spawn(orphans::run(
                cache.subscribe_events(orphans::EVENT_QUEUE),
                summaries.clone(),
                Arc::clone(&state.listed),
                handled,
            ));
        }
        {
            let routes = state.routes();
            *state.slot.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&cache));
            if routes.armed {
                if let Some(snapshot) = &routes.snapshot {
                    cache.retain_only(snapshot.clone());
                }
            }
        }
        State::verify_all(state);
        State::listen(state);
    }

    /// Take the cache out from behind the sink, leaving it empty, and stop listening to the
    /// providers' access signals. The cache itself is closed when the last handle on it is
    /// dropped, or at once by [`MessageCache::close`], handles or not.
    pub fn uninstall(&self) -> Option<Arc<MessageCache>> {
        let taken = {
            let _routes = self.state.routes();
            self.state
                .slot
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
        };
        State::listen(&self.state);
        taken
    }

    /// The cache behind the sink, if any.
    #[must_use]
    pub fn cache(&self) -> Option<Arc<MessageCache>> {
        self.state.cache()
    }

    /// Allow the route list to reach the cache, and send the latest one now. Called once the
    /// whole list is known: see the module documentation. With a cache behind the sink, each
    /// provider is then asked which account it is.
    pub fn arm(&self) {
        {
            let mut routes = self.state.routes();
            routes.armed = true;
            if let (Some(cache), Some(snapshot)) = (self.cache(), &routes.snapshot) {
                cache.retain_only(snapshot.clone());
            }
        }
        State::verify_all(&self.state);
        State::listen(&self.state);
    }

    /// Whether [`Sink::arm`] has been called.
    #[must_use]
    pub fn is_armed(&self) -> bool {
        self.state.routes().armed
    }

    /// The channels the server answers for have changed to `channels`: name each under the
    /// provider `router` routes it to, and, once armed, send the cache the new snapshot, which
    /// sweeps every other channel and every provider key `router` does not have out of the file
    /// (a provider key missing whole, with an account record in the file, keeps its rows: see
    /// the module documentation).
    ///
    /// A channel the router routes to no provider is left out: nothing can be read from it, so
    /// nothing may be kept for it either. Hidden channels are not in `channels` at all. A channel
    /// whose provider `config` does not describe stays in the snapshot but is never filled: what
    /// its reads prove depends on how that provider lists it.
    ///
    /// A `router` other than the last one is a new set of providers: each is asked which account
    /// it is before anything of it is filled.
    pub fn set_routes(&self, channels: &[ChannelInfo], router: &Arc<ChatRouter>, config: &Config) {
        let mut fills = HashMap::with_capacity(channels.len());
        let mut chans = Vec::with_capacity(channels.len());
        for channel in channels {
            let Some(key) = router.key_for(&channel.id) else {
                continue;
            };
            chans.push(ChanKey::new(key.clone(), channel.id.as_str()));
            if let Some(provider) = config.provider(&key) {
                let recent_via_flat = match &provider.kind {
                    ProviderKind::Discord(discord) => discord.recent.view == RecentView::Flat,
                    ProviderKind::Slack(_) => false,
                };
                let polled = router
                    .entry(&key)
                    .is_some_and(|entry| entry.live_poll_seconds > 0);
                let route = Route {
                    shape: Shape::of(provider, channel.id.as_str()),
                    key,
                    recent_via_flat,
                    polled,
                };
                fills.insert(channel.id.clone(), route);
            }
        }
        let snapshot = RouteSnapshot::new(
            chans,
            router.entries().iter().map(|entry| entry.key.clone()),
        );
        *self
            .state
            .listed
            .write()
            .unwrap_or_else(PoisonError::into_inner) =
            channels.iter().map(|channel| channel.id.clone()).collect();
        let replaced = {
            let mut routes = self.state.routes();
            routes.fills = fills;
            routes.snapshot = Some(snapshot.clone());
            let replaced = (!routes
                .router
                .as_ref()
                .is_some_and(|known| Arc::ptr_eq(known, router)))
            .then(|| routes.router.replace(Arc::clone(router)));
            if routes.armed {
                if let Some(cache) = self.cache() {
                    cache.retain_only(snapshot);
                }
            }
            replaced
        };
        if let Some(previous) = replaced {
            if let Some(previous) = previous {
                previous.access().listen(None);
            }
            State::verify_all(&self.state);
            State::listen(&self.state);
        }
    }

    /// Begin a fill of `channel` under `grant`, before its upstream read starts. `None` means
    /// nothing the read sees is offered: there is no cache, or the channel is not one the server
    /// answers for.
    ///
    /// When the sink is not armed, or the provider's account has not been checked against the
    /// file open now (or the provider is suspended, or mismatched), the fill offers deletions alone
    /// ([`Fill::writes_rows`] is `false`): see the module documentation.
    #[must_use]
    pub fn begin(&self, grant: &FillGrant, channel: &ChannelId) -> Option<Fill> {
        let cache = self.cache()?;
        let (route, armed) = {
            let routes = self.state.routes();
            (routes.fills.get(channel)?.clone(), routes.armed)
        };
        let rows = armed && State::may_fill(&self.state, &route.key, &cache);
        let chan = ChanKey::new(route.key, channel.as_str());
        let stamp = cache.stamp(&chan);
        let observed_ms = cache.now_ms();
        Some(Fill {
            grant: *grant,
            channel: channel.clone(),
            chan,
            stamp,
            observed_ms,
            cache: Arc::downgrade(&cache),
            shape: route.shape,
            recent_via_flat: route.recent_via_flat,
            rows,
            armed,
            arrivals: Arc::downgrade(&self.state.arrivals),
            documents: self
                .state
                .documents
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .clone(),
        })
    }

    /// Feed the document fold index from every fill this sink queues.
    /// `#628 documents-index-server`.
    pub fn set_documents(&self, index: Arc<crate::documents::Index>) {
        *self
            .state
            .documents
            .write()
            .unwrap_or_else(|p| p.into_inner()) = Some(index);
    }

    /// [`Sink::begin`] for a foreground read: under the server's
    /// refresher grant, whatever the caller's scope — the channel is the
    /// request's own, token-checked by `allowed()` before the read, and
    /// `begin` re-verifies account and route. The test credential mints
    /// none: its reads fill nothing (`#2846 serve-off-upstream-first`).
    #[must_use]
    pub fn begin_foreground(
        &self,
        caller: crate::auth::Scope,
        channel: &ChannelId,
    ) -> Option<Fill> {
        (caller != crate::auth::Scope::TestRead)
            .then(|| self.begin(&FillGrant::server(ServerFill::Refresher), channel))
            .flatten()
    }

    /// Offer one change the live hub is publishing to `channel`, from `producer`: the poller, or
    /// an adapter's pushed event. `read`, when given, is when the read that found it began (the
    /// poller's): the change is offered as of then, or now if that is earlier, so a deletion or an
    /// edit the cache learned of while that read was on its way back is not undone by it; and under
    /// that read's stamp, so an erase made while it was on its way back drops the change as it
    /// drops the read's own offers. (A channel the cache names otherwise now, its provider changed
    /// meanwhile, is offered under its name now.)
    ///
    /// Called by [`crate::live::LiveHub`] while it holds the channel's feed lock and BEFORE any
    /// subscriber is sent the change, so a change a subscriber could have seen is already queued,
    /// with a sequence number, by the time anyone who saw it reads the cache. So it must never
    /// wait and never call back into the hub: the lock order is the feed lock, then the cache's
    /// sequencer. It takes the sink's own locks and the sequencer briefly and returns; a full
    /// queue drops the offer and marks the channel suspect, and the publish goes on regardless.
    ///
    /// A deletion is offered whatever is known of the provider's account; a creation or an edit
    /// of a provider not checked against the file is dropped, and marks the channel suspect.
    pub(crate) fn offer_push(
        &self,
        channel: &ChannelId,
        live: &LiveMessage,
        producer: ServerFill,
        read: Option<ReadStart>,
    ) {
        if let Some(mut fill) = self.begin(&FillGrant::server(producer), channel) {
            // An adapter pushed for this provider just now: what lets its feed vouch for a
            // channel of the provider (`Sink::fed_since_for`). The poller's publishes are its
            // own reads and prove no adapter. Noted under the feed lock like the offer, and as
            // briefly: one map entry, never a wait.
            if producer == ServerFill::Ingest {
                lock(&self.state.pushed).insert(fill.chan.provider_key.clone(), fill.observed_ms);
            }
            if let Some(read) = read {
                fill.observed_ms = fill.observed_ms.min(read.observed_ms);
                if read.chan == fill.chan {
                    fill.stamp = read.stamp;
                }
            }
            fill.offer_push(live);
        }
    }

    #[cfg(test)]
    pub(crate) fn arrival(&self, chan: &ChanKey, id: &str) -> Option<super::arrivals::Arrived> {
        self.state.arrivals.of(chan, id)
    }

    /// Begin a shadow evaluation of `ask` of `channel`, before the request's own read goes
    /// upstream: what the cache would have answered, read on the blocking pool while upstream
    /// answers ([`super::shadow`]). Hand the returned [`Shadowed`] upstream's answer; nothing waits
    /// for either.
    ///
    /// `None` when there is nothing to evaluate. With no cache open nothing is read, and the ask is
    /// counted, as `off`, only when the configuration has a `[message_cache]` table; a channel the
    /// cache would not read (the sink not armed, or the channel not on its list) is counted as
    /// `blocked` and not read either; and an ask the cache would never answer is not counted at
    /// all. `live_fed` is asked only when the cache is to be read.
    ///
    /// `excluded` reaches the snapshot's `has_threads` and nothing else
    /// (`#3470`): the rule and the comparison judge raw rows against
    /// upstream, so a hidden thread can't change what the shadow counts.
    /// A comparison that serves nobody passes an empty set.
    #[must_use]
    pub fn shadow(
        &self,
        channel: &ChannelId,
        ask: Ask,
        excluded: &Excluded,
        live_fed: impl FnOnce() -> bool,
    ) -> Option<Shadowed> {
        let consumer = ask.consumer();
        let progress = &self.state.shadow;
        let cache = self.cache().filter(|cache| cache.is_open());
        // No cache and no lifecycle behind the sink: nothing is counted.
        if cache.is_none() && !self.lifecycle().is_some() {
            return None;
        }
        let (route, armed) = {
            let routes = self.state.routes();
            (routes.fills.get(channel).cloned(), routes.armed)
        };
        // An ask the cache would never answer is not one it could miss, whether or not it is open.
        let query = match &route {
            Some(route) => Some(shadow::query(&ask, route.shape, route.recent_via_flat)?),
            None => None,
        };
        let Some(cache) = cache else {
            progress
                .tallies
                .decided(consumer, Decision::Miss(Miss::Off));
            return None;
        };
        let (Some(route), Some(query), true) = (route, query, armed) else {
            progress
                .tallies
                .decided(consumer, Decision::Miss(Miss::Blocked));
            return None;
        };
        let runtime = tokio::runtime::Handle::try_current().ok()?;
        let live_fed = live_fed();
        // Both noted now, before the request's own read starts: the time the rule decides at, and
        // the offers the barrier waits for, none of them the request's own.
        let asked_ms = cache.now_ms();
        // A polled channel's feed never delivers a deletion or an edit: it vouches for nothing.
        // Any other channel's vouches only while an adapter is pushing for its provider.
        let fed_since_ms = self.fed_since_for(&route, &cache);
        let chan = ChanKey::new(route.key, channel.as_str());
        let noted = (chan.clone(), query.scope().cloned());
        let target = cache.enqueued_seq();
        let weak = Arc::downgrade(&cache);
        progress.begun.fetch_add(1, Ordering::SeqCst);
        let began = Instant::now();
        // Pin the snapshot now, before any read this ask starts can
        // fill (`#2846`): with the barrier already met — the usual
        // case — the view read here is as of the ask, and no behind
        // fill can land in it and count the evaluation late. A writer
        // still behind the barrier keeps the blocking evaluation,
        // which waits it out and pins after.
        let (evaluated_now, evaluated_task) = if cache.barrier_to_blocking(target, Duration::ZERO) {
            let dropped_ms = cache.last_drop_ms(&chan);
            let applied_after = cache.applied_seq();
            let read = cache.shadow_view(&chan, &query, excluded);
            progress.read.fetch_add(1, Ordering::SeqCst);
            progress.changed.notify_waiters();
            (
                Some(Evaluated {
                    read,
                    barrier: true,
                    dropped_ms,
                    applied_after,
                    read_took: began.elapsed(),
                }),
                None,
            )
        } else {
            let reading = Arc::clone(progress);
            let reads = weak.clone();
            let excluded = excluded.clone();
            let task = runtime.spawn_blocking(move || {
                let barrier = barrier(&reads, target, shadow::BARRIER);
                let evaluated = reads.upgrade().map_or_else(Evaluated::off, |cache| {
                    let dropped_ms = cache.last_drop_ms(&chan);
                    let applied_after = cache.applied_seq();
                    let read = cache.shadow_view(&chan, &query, &excluded);
                    Evaluated {
                        read,
                        barrier,
                        dropped_ms,
                        applied_after,
                        read_took: began.elapsed(),
                    }
                });
                reading.read.fetch_add(1, Ordering::SeqCst);
                reading.changed.notify_waiters();
                evaluated
            });
            (None, Some(task))
        };
        drop(cache);
        Some(Shadowed {
            task: Some(Box::new(ShadowTask {
                ask,
                chan: noted.0,
                scope: noted.1,
                reason: crate::read_reason::ReadReason::current(),
                served: false,
                arrivals: Arc::downgrade(&self.state.arrivals),
                feed: shadow::Feed::of(route.shape),
                live_fed,
                fed_since_ms,
                asked_ms,
                began,
                answered: None,
                reading: evaluated_task,
                evaluated: evaluated_now,
                progress: Arc::clone(progress),
                cache: weak,
            })),
        })
    }

    /// Ask the cache to answer `ask` of `channel` at once (`#384 cache-serve`): the serving
    /// form of [`Sink::shadow`]. Call it where `shadow` is called — before any upstream read —
    /// and only it, never both for one ask: it begins the ask's one evaluation, awaits it for
    /// at most [`SERVE_WAIT`], and decides by the same rule the shadow counts by.
    ///
    /// [`ServeOutcome::Served`] only when the ask is
    /// one this milestone may answer ([`shadow::serve_eligible`]), the channel's provider's
    /// account has been checked against the file in this process (rows read as one account are
    /// never handed back as another's, verified again after the snapshot read, in case either
    /// changed under it), the snapshot holds nothing a read begun at or after the ask wrote
    /// (counting would call such an evaluation `late` and compare nothing: a serve escapes no
    /// comparison), and the rule decides [`Decision::Serve`] on the snapshot read. Nothing a
    /// serve hands out holds back the next: a served timeline page carries a backward cursor of
    /// the server's own ([`crate::timeline_served`], `#510 cache-serve-every-read`), so older
    /// history is reachable from it. The serve is counted as it is handed back; the caller starts
    /// the read's refresh upstream and hands its answer to the returned [`PendingServe`], so
    /// the comparison runs as for any shadow. Anything else is [`ServeOutcome::NotServed`]
    /// with the ask's shadow to carry on with, and the request goes upstream exactly as it did
    /// before serving existed. `excluded` is the view's set, for the
    /// snapshot's `has_threads` alone ([`Sink::shadow`]).
    pub async fn try_serve(
        &self,
        channel: &ChannelId,
        ask: Ask,
        excluded: &Excluded,
        live_fed: impl FnOnce() -> bool,
    ) -> ServeOutcome {
        // The gates that do not need the snapshot, checked again after it is read: what may
        // change under the evaluation may not slip a serve past them.
        let gated = |sink: &Self| {
            let routes = sink.state.routes();
            routes.fills.get(channel).is_some_and(|route| {
                shadow::serve_eligible(&ask, route.shape) && sink.may_serve(&route.key)
            })
        };
        if !gated(self) {
            return ServeOutcome::NotServed(self.shadow(channel, ask, excluded, live_fed));
        }
        let Some(mut shadowed) = self.shadow(channel, ask.clone(), excluded, live_fed) else {
            return ServeOutcome::NotServed(None);
        };
        let Some(task) = shadowed.task.as_mut() else {
            return ServeOutcome::NotServed(Some(shadowed));
        };
        if !task.evaluate_for(SERVE_WAIT).await {
            return ServeOutcome::NotServed(Some(shadowed));
        }
        let decision = match task.evaluated.as_ref().map(|evaluated| &evaluated.read) {
            Some(Read::Served(view)) if !shadow::late(view, task.asked_ms) => {
                let evaluated = task.evaluated.as_ref().expect("just matched");
                shadow::decide(
                    &ask,
                    view,
                    &shadow::Facts {
                        asked_ms: task.asked_ms,
                        live_fed: task.live_fed,
                        fed_since_ms: task.fed_since_ms,
                        dropped_ms: evaluated.dropped_ms,
                        barrier: evaluated.barrier,
                        feed: task.feed,
                    },
                )
            }
            _ => Decision::Miss(Miss::Blocked),
        };
        if decision != Decision::Serve || !gated(self) {
            return ServeOutcome::NotServed(Some(shadowed));
        }
        let mut task = shadowed.task.take().expect("a task was evaluated");
        let view = match task.evaluated.as_ref().map(|evaluated| &evaluated.read) {
            Some(Read::Served(view)) => view.clone(),
            _ => {
                return ServeOutcome::NotServed(Some(Shadowed { task: Some(task) }));
            }
        };
        task.served = true;
        task.answered_by(shadow::Answered::Cache);
        self.state.shadow.tallies.served(ask.consumer());
        ServeOutcome::Served(Box::new(ServedAnswer {
            view,
            pending: PendingServe { task: Some(task) },
        }))
    }

    /// The cache, route and stale-serve standing a search of `channel`
    /// may read under, or the first gate that refused (`#3468`).
    ///
    /// Search alone takes the stale door beside the timeline (`#3204`,
    /// reversing `#2962`'s exclusion for search only): the same
    /// fingerprint predicate, labelled on the answer. Fills, mentions and
    /// labels keep the strict gate. The checked classification evidence
    /// asks this same gate rather than the fact reads' quieter one, since a
    /// search that classed under one standing and searched under another
    /// is exactly the gap a provider verifying in between walks through.
    fn search_gate(
        &self,
        channel: &ChannelId,
    ) -> Result<(Arc<MessageCache>, Route, bool), super::search::SearchRefusal> {
        use super::search::SearchRefusal;
        let cache = self
            .cache()
            .filter(|cache| cache.is_open())
            .ok_or(SearchRefusal::NoCache)?;
        let route = self
            .state
            .routes()
            .fills
            .get(channel)
            .cloned()
            .ok_or(SearchRefusal::NotRouted)?;
        match self.verification(&route.key) {
            Verification::Verified => Ok((cache, route, false)),
            Verification::Suspended => Err(SearchRefusal::Suspended),
            Verification::Mismatched => Err(SearchRefusal::AccountMismatch),
            Verification::Unverified if self.may_serve_stale(&route.key) => {
                Ok((cache, route, true))
            }
            Verification::Unverified => Err(SearchRefusal::Unverified),
        }
    }

    /// Search what the cache holds of `channel` (`#605 server-side-search`), under the rules a serve
    /// keeps ([`Sink::try_serve`]): a cache open, serving on, the channel on the server's list,
    /// its provider's account checked against the file, not suspended and not mismatched, and
    /// the view's scope not
    /// blocked (in doubt, or being erased). A reply whose own thread is blocked is left out
    /// ([`super::search::SearchOutcome::withheld`]). The gates are checked again after the read,
    /// as a serve's are. The view is the channel's whole list: a bridge's Flat, and anywhere else
    /// Main with every thread's replies. Blocking: it reads the file. The caller decides who may
    /// ask: a serve answers the write scope alone.
    ///
    /// # Errors
    ///
    /// The first gate that refused, as [`super::search::SearchRefusal`].
    pub fn search(
        &self,
        channel: &ChannelId,
        ask: &super::search::SearchAsk<'_>,
    ) -> Result<super::search::ChannelSearch, super::search::SearchRefusal> {
        use super::search::{ChannelSearch, SearchRefusal, SearchRequest, SearchView};
        let (cache, route, stale_serve) = self.search_gate(channel)?;
        let view = if route.shape == Shape::Bridge {
            SearchView::Flat
        } else {
            SearchView::All
        };
        let chan = ChanKey::new(route.key.clone(), channel.as_str());
        let request = SearchRequest {
            query: ask.query,
            view,
            from_ms: ask.from_ms,
            below_ms: ask.below_ms,
            limit: ask.limit,
            budget: ask.budget,
            day_start_ms: ask.day_start_ms,
            pinned_ids: ask.pinned_ids,
            manual_labels: ask.manual_labels,
            excluded: ask.excluded,
            transcripts: ask.transcripts,
        };
        let outcome = cache
            .search(&chan, &request)
            .served()
            .ok_or(SearchRefusal::Blocked)?;
        let frontier = cache.frontier(&chan).served().flatten();
        if self.search_gate(channel)?.1.key != route.key {
            return Err(SearchRefusal::NotRouted);
        }
        Ok(ChannelSearch {
            outcome,
            view,
            frontier,
            stale_serve,
        })
    }

    /// Every hashtag label the cache holds of `channel`, counted (`#1825`), under
    /// the same gates as [`Sink::search`]. Counts cover the held copy only.
    pub fn label_counts(
        &self,
        channel: &ChannelId,
        manual: &std::collections::HashMap<String, Vec<String>>,
        excluded: &Excluded,
    ) -> Result<super::LabelTally, super::search::SearchRefusal> {
        use super::search::{SearchRefusal, SearchView};
        let cache = self
            .cache()
            .filter(|cache| cache.is_open())
            .ok_or(SearchRefusal::NoCache)?;
        let route = self
            .state
            .routes()
            .fills
            .get(channel)
            .cloned()
            .ok_or(SearchRefusal::NotRouted)?;
        match self.verification(&route.key) {
            Verification::Verified => {}
            Verification::Suspended => return Err(SearchRefusal::Suspended),
            Verification::Mismatched => return Err(SearchRefusal::AccountMismatch),
            Verification::Unverified => return Err(SearchRefusal::Unverified),
        }
        let view = if route.shape == Shape::Bridge {
            SearchView::Flat
        } else {
            SearchView::All
        };
        let chan = ChanKey::new(route.key.clone(), channel.as_str());
        cache
            .label_counts(&chan, view, LABEL_COUNT_BUDGET, manual, excluded)
            .served()
            .ok_or(SearchRefusal::Blocked)
    }

    /// The mentionable people the cache holds of `channel` (`#2870
    /// vibe-talk-mention-people-read`), under [`Sink::search`]'s gates, checked
    /// again after the read: an aggregation of identities never takes the stale
    /// door. Cache alone; no provider call is made here.
    ///
    /// # Errors
    ///
    /// The first gate that refused, as [`super::search::SearchRefusal`].
    pub fn mention_people(
        &self,
        channel: &ChannelId,
        excluded: &std::collections::HashSet<String>,
    ) -> Result<Vec<super::MentionPerson>, super::search::SearchRefusal> {
        use super::search::{SearchRefusal, SearchView};
        let gate = |sink: &Self| -> Result<(Arc<MessageCache>, Route), SearchRefusal> {
            let cache = sink
                .cache()
                .filter(|c| c.is_open())
                .ok_or(SearchRefusal::NoCache)?;
            let route = sink
                .state
                .routes()
                .fills
                .get(channel)
                .cloned()
                .ok_or(SearchRefusal::NotRouted)?;
            match sink.verification(&route.key) {
                Verification::Verified => Ok((cache, route)),
                Verification::Suspended => Err(SearchRefusal::Suspended),
                Verification::Mismatched => Err(SearchRefusal::AccountMismatch),
                Verification::Unverified => Err(SearchRefusal::Unverified),
            }
        };
        let (cache, route) = gate(self)?;
        let view = if route.shape == Shape::Bridge {
            SearchView::Flat
        } else {
            SearchView::All
        };
        let chan = ChanKey::new(route.key.clone(), channel.as_str());
        let people = cache
            .mention_people(&chan, view, LABEL_COUNT_BUDGET, excluded)
            .served()
            .ok_or(SearchRefusal::Blocked)?;
        if gate(self)?.1.key != route.key {
            return Err(SearchRefusal::NotRouted);
        }
        Ok(people)
    }

    /// Why a stale newest page may be missing messages, and the instant it is
    /// complete up to (`#2847 held-gates-dated-answer`): a dropped offer newer
    /// than the listing that vouches for the head (a suspect stretch), a gap
    /// in the coverage from the window's bottom to the head's settled top, a
    /// row above the head no listing vouched for, a text withheld as partial,
    /// or no head at all. The flat synthesis makes the same gap test for All;
    /// a Main or thread page names its doubt the same way rather than waiting
    /// upstream. `None` when the window is proven whole.
    fn stale_doubt(
        view: &shadow::View,
        dropped: Option<i64>,
        partial_withheld: bool,
    ) -> Option<CopyIncomplete> {
        let Some(head) = view.head else {
            return Some(CopyIncomplete {
                why: "This view has not been read from the chat service yet; showing what arrived live."
                    .to_owned(),
                as_of_ms: None,
                replies_only: false,
            });
        };
        let checked = view.head_checked_ms.unwrap_or(head.head_listed_ms);
        if dropped.is_some_and(|dropped| checked <= dropped) {
            return Some(CopyIncomplete {
                why: "A change upstream could not be kept, so some messages here may be missing or out of date."
                    .to_owned(),
                as_of_ms: Some(checked),
                replies_only: false,
            });
        }
        let bottom = view.rows.first().map_or(0, |row| row.created_ms);
        let top = head.settled_top();
        let lower = bottom.max(top);
        let band_unvouched = view.rows.iter().any(|row| {
            row.created_ms > head.head_ms
                || (row.created_ms >= top && row.vouched_ms.is_none_or(|v| v < checked))
        });
        let from_unproven =
            lower <= head.head_ms && view.head_checked_from_ms.is_none_or(|from| from > lower);
        // The instant the window is proven up to: coverage contiguous from
        // its bottom, dated by the listing that proved it. A claim that may
        // have left a message out (Slack's) still proves its stretch was
        // listed; only a hole in the coverage is a gap doubt.
        let mut cursor = bottom;
        let mut proven_wall = None;
        for interval in &view.coverage {
            if interval.t1_ms <= cursor {
                continue;
            }
            if interval.t0_ms > cursor {
                break;
            }
            cursor = cursor.max(interval.t1_ms);
            proven_wall = Some(interval.listed_ms);
        }
        if cursor < top || band_unvouched || from_unproven {
            return Some(CopyIncomplete {
                why: "Some messages in this stretch have not been read from the chat service yet."
                    .to_owned(),
                as_of_ms: proven_wall.or(Some(bottom)),
                replies_only: false,
            });
        }
        if partial_withheld {
            return Some(CopyIncomplete {
                why: "Some messages here arrived without their full text and are not shown yet."
                    .to_owned(),
                as_of_ms: Some(checked),
                replies_only: false,
            });
        }
        None
    }

    /// What the cache holds of the newest page `ask` names, for a read whose upstream read failed or
    /// is too slow to wait for: `None` when it holds nothing it may hand back. `#611
    /// timeline-read-failures`.
    ///
    /// NOT A SERVE. [`Sink::try_serve`] answers only when its rule proves the answer is what
    /// upstream would say now; this answers with whatever the cache holds of the scope, however
    /// old, and the caller says so on the page it builds (`refresh_failed`, `as_of`, and no
    /// `settled_below_ms`, so nothing a page holds is taken for deleted by being absent from it).
    /// Every gate that is not about freshness still holds: the channel is routed,
    /// its provider's account has been checked against the file in this process (again after the
    /// read), the scope is not blocked (access in doubt or lost, an erase pending), and a text a
    /// push brought that no read has proven whole is left out.
    ///
    /// Main and one thread on every shape but a channel narrowed to one thread, whose pages carry
    /// a thread record the cache does not keep; a bridge's All, which the cache keeps as a scope;
    /// and Slack's and Discord's All, put together as an upstream All read puts it together:
    /// Main, and the newest replies the cache holds of each thread rooted on it
    /// ([`synthesise_flat`]). `#614 timeline-read-failures`: and Slack's and Discord's thread
    /// lists, put together from the file's thread records ([`Self::stale_thread_list`]). A
    /// synthesis that may be missing replies says so ([`CopyIncomplete`]) rather than waiting
    /// upstream; the reply cap alone is said by the notice and is no incompleteness. `#2845
    /// discord-all-cache-answer`.
    ///
    /// `#688 vt-timeline-latency`: a thread whose scope lacks its root (one nobody has read yet:
    /// the root is Main's, and only a read of the thread lists it in the thread's scope) is
    /// answered with the root as Main holds it, alone or ahead of every reply its record counts,
    /// so a thread whose replies Slack will not give out yet still has something to answer with.
    ///
    /// `excluded` is the view's set (`#3470`): it decides `has_threads`,
    /// All's counts and which withheld partial texts the doubt may name, and
    /// it never touches a message row, since the route drops hidden rows
    /// once its raw cursors are minted. The thread list is the exception,
    /// because it has no cursor: its limit, its `has_more` and its unlisted
    /// count all follow the set. Catchup, recap and the tools pass an empty
    /// set and keep the whole file's answer.
    pub async fn stale_timeline(
        &self,
        channel: &ChannelId,
        ask: &Ask,
        excluded: &Excluded,
    ) -> Option<StaleTimeline> {
        let Ask::Timeline {
            view, limit: asked, ..
        } = ask
        else {
            return None;
        };
        let route_of = |sink: &Self| {
            let routes = sink.state.routes();
            routes
                .fills
                .get(channel)
                .filter(|route| sink.may_serve(&route.key))
                .map(|route| (route.key.clone(), route.shape, route.recent_via_flat))
        };
        let (key, shape, recent_via_flat) = route_of(self)?;
        if *view == TimelineView::Threads {
            if !matches!(shape, Shape::Slack | Shape::DiscordNative) {
                return None;
            }
            let Ask::Timeline { limit, .. } = ask else {
                return None;
            };
            let list = self
                .stale_thread_list(&key, channel, *limit, shape, excluded)
                .await?;
            return (route_of(self).is_some_and(|(again, ..)| again == key)).then_some(list);
        }
        // A channel narrowed to one thread answers from its Main scope,
        // which holds exactly that thread's rows (`#2849
        // slackthread-place-cache-first`): the query below resolves Main.
        let slack_flat = shape == Shape::Slack && *view == TimelineView::Flat;
        let discord_flat = shape == Shape::DiscordNative && *view == TimelineView::Flat;
        // A narrowed channel's Flat is its Main scope exactly, no
        // synthesis (`#2849` residual): stale-only, so proven serve
        // keeps the scope `shadow::timeline_scope` gives it.
        let narrowed_flat = shape == Shape::SlackThread && *view == TimelineView::Flat;
        let flat_synthesis = slack_flat || discord_flat;
        let asked = *asked;
        // One more than the page: the row that says whether the file holds more below it (`#650
        // cache-first-older-reads`).
        let query = match shadow::query(ask, shape, recent_via_flat) {
            Some(shadow::Query::Newest { scope, .. }) => shadow::Query::Newest {
                scope,
                limit: asked.saturating_add(1),
            },
            None if flat_synthesis || narrowed_flat => shadow::Query::Newest {
                scope: Scope::Main,
                limit: asked.saturating_add(1),
            },
            _ => return None,
        };
        let cache = self.cache()?;
        let chan = ChanKey::new(key.clone(), channel.as_str());
        let excluded = excluded.clone();
        let view = tokio::task::spawn_blocking(move || {
            let Read::Served(mut view) = cache.shadow_view(&chan, &query, &excluded) else {
                return None;
            };
            let more_held = view.rows.len() > asked;
            if more_held {
                view.rows.remove(0);
            }
            let record = match query.scope() {
                Some(Scope::Thread(thread)) => cache.thread(&chan, thread).served().flatten(),
                _ => None,
            };
            let is_root = |row: &super::CachedMessage| {
                row.message
                    .thread
                    .as_ref()
                    .is_some_and(|thread| thread.is_root)
            };
            let held = view.rows.len();
            if let Some(root_id) = record
                .as_ref()
                .filter(|found| root_over_no_gap(held, asked, more_held, found))
                .and_then(|found| found.root_id.as_ref())
            {
                if !view.rows.iter().any(is_root) {
                    if let Read::Served(Some(root)) = cache.message(&chan, root_id) {
                        view.rows.insert(0, root);
                    }
                }
            }
            let thread = matches!(query.scope(), Some(Scope::Thread(_)));
            // Not with a row left out below (a text no read proved whole): it may be the oldest.
            let reaches_start = !view.rows.iter().any(|row| row.content_partial)
                && super::below::reaches_start(&view.coverage, &view.rows, more_held, thread);
            let mut synthesis = None;
            if flat_synthesis {
                // Main's stretch, by the serve rule's own gap test (`shadow::newest`): coverage
                // contiguous from the window's bottom to the head's settled top, and the band
                // above it vouched for by the latest listing. The window's bottom is its oldest
                // row shown: the serve rule's epoch bottom for a short window encodes its
                // proven-current strictness about age clipping below the window, which a dated
                // copy answer states through `has_more` instead. A gap here labels the synthesis
                // incomplete; it never sends the read upstream (`#2845`).
                let bottom = view.rows.first().map_or(0, |row| row.created_ms);
                let dropped = view.dropped_ms.max(cache.last_drop_ms(&chan));
                // A hole in Main, or a change to it that was lost.
                let hole = view.head.is_none_or(|head| {
                    let top = head.settled_top();
                    let checked = view.head_checked_ms.unwrap_or(head.head_listed_ms);
                    let lower = bottom.max(top);
                    // A dropped offer newer than the listing that vouches for the head
                    // may have been a creation, edit or deletion in this stretch.
                    dropped.is_some_and(|dropped| checked <= dropped)
                        || (bottom < top
                            && super::coverage::covers(&view.coverage, bottom, top).is_none())
                        || (lower <= head.head_ms
                            && view.head_checked_from_ms.is_none_or(|from| from > lower))
                });
                // Or a row the live feed brought since the latest listing, which has not seen it.
                let gap = hole
                    || view.head.is_some_and(|head| {
                        let top = head.settled_top();
                        let checked = view.head_checked_ms.unwrap_or(head.head_listed_ms);
                        view.rows.iter().any(|row| {
                            row.created_ms > head.head_ms
                                || (row.created_ms >= top
                                    && row.vouched_ms.is_none_or(|v| v < checked))
                        })
                    });
                synthesis = synthesise_flat(&cache, &chan, &mut view.rows, None, gap, &excluded);
                if let Some(incomplete) = &mut synthesis.as_mut()?.incomplete {
                    incomplete.replies_only = !hole;
                }
            }
            // Only a text this view could have shown: naming a hidden
            // thread's snippet would describe a row the page never had.
            // The coverage doubt beside it stays raw, since a gap may hold
            // ordinary messages whatever stands around it.
            let partial_withheld = view
                .rows
                .iter()
                .any(|row| row.content_partial && !excluded.excludes_message(&row.message));
            view.rows.retain(|row| !row.content_partial);
            // A message withheld from the page is more than a reply not read.
            if let Some(short) = synthesis
                .as_mut()
                .and_then(|synthesis| synthesis.incomplete.as_mut())
            {
                short.replies_only &= !partial_withheld;
            }
            let doubt = if flat_synthesis {
                None
            } else {
                Self::stale_doubt(
                    &view,
                    view.dropped_ms.max(cache.last_drop_ms(&chan)),
                    partial_withheld,
                )
            };
            Some((view, reaches_start, synthesis, doubt))
        })
        .await
        .ok()
        .flatten()?;
        let (view, reaches_start, synthesis, doubt) = view;
        // Checked again after the read, as a serve is: an account or a route that changed under it
        // must not let rows read as one account out as another's.
        if view.rows.is_empty() || route_of(self).is_none_or(|(again, ..)| again != key) {
            return None;
        }
        let (notice, incomplete) = match synthesis {
            Some(synthesis) => (bounded_all_notice(synthesis.long), synthesis.incomplete),
            None => (None, doubt),
        };
        Some(StaleTimeline {
            reaches_start,
            checked_ms: view
                .head_checked_ms
                .or(view.head.map(|head| head.head_listed_ms)),
            has_threads: view.has_threads,
            messages: view
                .rows
                .into_iter()
                .map(|row| {
                    let mut message = row.message;
                    message.observed_ms = Some(row.observed_ms);
                    message
                })
                .collect(),
            threads: Vec::new(),
            has_more: false,
            next_before: None,
            notice,
            incomplete,
        })
    }

    /// What an absent thread list means here ([`AbsentThreadList`]), for
    /// a caller whose [`Self::stale_timeline`] of the Threads view
    /// answered `None` (`#3468`). The shape stays in the sink, since it's
    /// the sink that knows which shapes keep a list: a narrowed Slack
    /// thread needs none, while a bridge keeps none and its Main scope is
    /// no whole channel either — Flat is its whole list, Main listings
    /// prove no scope, and a root below a Main walk can hide replies a
    /// list would have named — so a bridge's absence is doubt. Everywhere
    /// else the miss decides, on the same local read and the caller's
    /// same excluded set: proven empty only where [`MissTimeline`] proves
    /// the view's total zero with Main checked.
    pub async fn absent_thread_list(
        &self,
        channel: &ChannelId,
        ask: &Ask,
        excluded: &Excluded,
    ) -> AbsentThreadList {
        let shape = {
            let routes = self.state.routes();
            routes.fills.get(channel).map(|route| route.shape)
        };
        if shape == Some(Shape::SlackThread) {
            return AbsentThreadList::NotNeeded;
        }
        match self.miss_timeline(channel, ask, excluded).await {
            Some(MissAnswer::Miss(miss))
                if miss.threads_empty_proven && miss.incomplete.is_none() =>
            {
                AbsentThreadList::ProvenEmpty(miss.checked_ms)
            }
            Some(MissAnswer::Miss(miss)) => AbsentThreadList::Doubted(miss.checked_ms),
            // A gate, or a copy that changed under the read: neither
            // proves the channel threadless, and neither names a check.
            _ => AbsentThreadList::Doubted(None),
        }
    }

    /// Whether `ask`'s scope may be answered with a dated empty page
    /// ([`MissAnswer`]): the scope holds nothing a stale answer may hand
    /// back ([`MissTimeline`]), or an identity or access gate withholds
    /// what it holds ([`GateReason`]). Either way the answer is at once:
    /// a doubt about identity or access is named on the page, never
    /// waited out upstream, and never masked as a merely empty page.
    /// `#3204 vibe-talk-no-copy-dated-answer` (provisional): no copy
    /// open, a failed copy read, an unrouted channel and a thread list
    /// the copy cannot put together are classified here too, each named
    /// — never a blanket empty on `None`. `None` keeps the caller's
    /// path only where this sink cannot honestly date an answer: no
    /// copy subsystem expected, whole rows the stale answer must hand
    /// back, an unsupported query shape (a thread with no id), or a
    /// route that changed under the read.
    /// `#2848 cache-miss-at-once`, `#2847 held-gates-dated-answer`.
    ///
    /// `excluded` is the view's set (`#3470`), on the same terms as
    /// [`Self::stale_timeline`]'s: what a stale answer would hand back is
    /// still judged raw, while `has_threads`, a proven-empty thread list
    /// and the partial-text sentence describe the view. A channel whose
    /// only thread is a hidden weekly one, with Main listed, has nothing
    /// older to read for that view rather than more coming.
    pub async fn miss_timeline(
        &self,
        channel: &ChannelId,
        ask: &Ask,
        excluded: &Excluded,
    ) -> Option<MissAnswer> {
        let Ask::Timeline {
            view, limit: asked, ..
        } = ask
        else {
            return None;
        };
        let asked = *asked;
        if !self.copy_expected() {
            return None;
        }
        let Some(route) = ({
            let routes = self.state.routes();
            routes
                .fills
                .get(channel)
                .map(|route| (route.key.clone(), route.shape, route.recent_via_flat))
        }) else {
            return Some(MissAnswer::Gated(GateReason::Unrouted));
        };
        let (key, shape, recent_via_flat) = route;
        let Some(cache) = self.cache().filter(|cache| cache.is_open()) else {
            // Locked, closed, uninstalled or failed to open.
            return Some(MissAnswer::Gated(GateReason::NoCopy));
        };
        let chan = ChanKey::new(key.clone(), channel.as_str());
        let gate_of = |verification: Verification| match verification {
            Verification::Verified => None,
            Verification::Unverified => Some(GateReason::Unverified),
            Verification::Mismatched => Some(GateReason::Mismatched),
            Verification::Suspended => Some(GateReason::Suspended),
        };
        if gate_of(self.verification(&key)).is_some() {
            // Checked again before answering, as a serve is: an account
            // checked while this was being decided keeps today's path and
            // is served from the copy by the read's next step.
            return gate_of(self.verification(&key)).map(MissAnswer::Gated);
        }
        if *view == TimelineView::Threads && !matches!(shape, Shape::Slack | Shape::DiscordNative) {
            return Some(MissAnswer::Gated(GateReason::UnsupportedList));
        }
        let lifecycle_erasing = self
            .lifecycle
            .get()
            .is_some_and(|lifecycle| lifecycle.erase_pending());
        let blocked_reason = move |cache: &MessageCache, chan: &ChanKey| {
            if cache.erasing(chan) || lifecycle_erasing {
                GateReason::ErasePending
            } else {
                GateReason::AccessDoubt
            }
        };
        let miss = if *view == TimelineView::Threads {
            let chan = chan.clone();
            let excluded = excluded.clone();
            let erasing = {
                let cache = cache.clone();
                let chan = chan.clone();
                move || blocked_reason(&cache, &chan)
            };
            tokio::task::spawn_blocking(move || {
                let list = match cache.thread_list(&chan, asked, &excluded) {
                    Read::Served(list) => list,
                    Read::Blocked => return Some(MissAnswer::Gated(erasing())),
                    Read::Moved => return Some(MissAnswer::Gated(GateReason::ErasePending)),
                    Read::Off | Read::Failed(_) => {
                        return Some(MissAnswer::Gated(GateReason::CopyFailed));
                    }
                };
                // A miss only where the stale list itself would be empty: every record
                // it could list is one whose root is a partial text, and the rest
                // are records it can't carry at all — a root the file doesn't
                // hold, or a thread counted at no replies with none held.
                if list.threads.iter().any(|(_, root)| !root.content_partial) {
                    return None;
                }
                // The view's total (`#3470`), so a hidden weekly record
                // can't make this answer say threads exist or that some
                // aren't shown yet. The list itself excludes before its
                // limit now, so a channel whose only thread is hidden is a
                // miss the total can prove empty, rather than a stale list
                // the route retains down to nothing. The sentence doesn't
                // blame a partial text, since a whole unanswered forum root
                // whose held name counts is one of the records standing here.
                let (total, _) = cache.thread_totals(&chan, &excluded).served()?;
                Some(MissAnswer::Miss(MissTimeline {
                    has_threads: total > 0,
                    checked_ms: list.main_checked_ms,
                    threads_empty_proven: total == 0 && list.main_checked_ms.is_some(),
                    incomplete: (total > 0).then(|| CopyIncomplete {
                        why: "Some threads here are not shown yet.".to_owned(),
                        as_of_ms: list.main_checked_ms,
                        replies_only: false,
                    }),
                }))
            })
            .await
            .ok()
            .flatten()?
        } else {
            // The same query a stale answer would read: Flat synthesises from Main on
            // both shapes that synthesise, and every other view reads its own scope.
            let query = match shadow::query(ask, shape, recent_via_flat) {
                Some(shadow::Query::Newest { scope, .. }) => shadow::Query::Newest {
                    scope,
                    limit: asked.saturating_add(1),
                },
                None if *view == TimelineView::Flat => shadow::Query::Newest {
                    scope: Scope::Main,
                    limit: asked.saturating_add(1),
                },
                _ => return None,
            };
            let excluded = excluded.clone();
            let erasing = {
                let cache = cache.clone();
                let chan = chan.clone();
                move || blocked_reason(&cache, &chan)
            };
            tokio::task::spawn_blocking(move || {
                let view = match cache.shadow_view(&chan, &query, &excluded) {
                    Read::Served(view) => view,
                    Read::Blocked => return Some(MissAnswer::Gated(erasing())),
                    Read::Moved => return Some(MissAnswer::Gated(GateReason::ErasePending)),
                    Read::Off | Read::Failed(_) => {
                        return Some(MissAnswer::Gated(GateReason::CopyFailed))
                    }
                };
                // A miss only where a stale answer would hand back nothing: no rows, or
                // every row a text no read has proven whole. Rows held whole that a stale
                // answer refuses for a shape reason (a narrowed channel) keep today's path.
                if view.rows.iter().any(|row| !row.content_partial) {
                    return None;
                }
                let checked_ms = view
                    .head_checked_ms
                    .or(view.head.map(|head| head.head_listed_ms));
                Some(MissAnswer::Miss(MissTimeline {
                    has_threads: view.has_threads,
                    checked_ms,
                    threads_empty_proven: false,
                    // Every row here is partial; only one this view could
                    // have shown earns the sentence.
                    incomplete: view
                        .rows
                        .iter()
                        .any(|row| !excluded.excludes_message(&row.message))
                        .then(|| CopyIncomplete {
                        why: "Some messages here arrived without their full text and are not shown yet."
                            .to_owned(),
                        as_of_ms: checked_ms,
                        replies_only: false,
                    }),
                }))
            })
            .await
            .ok()
            .flatten()?
        };
        // Checked again after the read, as a serve is: an account that
        // stopped matching under it withholds the page by name instead.
        if let Some(reason) = gate_of(self.verification(&key)) {
            return Some(MissAnswer::Gated(reason));
        }
        let routes = self.state.routes();
        routes
            .fills
            .get(channel)
            .is_some_and(|route| route.key == key)
            .then_some(miss)
    }

    /// What the file holds of one thread, for its layout (`#2385
    /// vibe-talk-thread-open-layout-first`, [`crate::thread_layout`]): its record, when it has
    /// one, and the thread scope's newest `limit` rows and two more (the root may be one), oldest
    /// first. Read from the file alone; nothing here or behind it reads the provider.
    ///
    /// `None` wherever a page read may not be answered from the file either: serving off, the
    /// channel unrouted or its account unchecked, a channel scoped to one conversation (its Main
    /// holds the replies), or the thread's scope blocked. Checked again after the read, as a
    /// serve is, so rows read as one account never leave as another's.
    pub async fn thread_layout_rows(
        &self,
        channel: &ChannelId,
        thread: &str,
        limit: usize,
    ) -> Option<(Option<ThreadRecord>, Vec<super::CachedMessage>)> {
        if thread.is_empty() {
            return None;
        }
        let route_of = |sink: &Self| {
            let routes = sink.state.routes();
            routes
                .fills
                .get(channel)
                .filter(|route| sink.may_serve(&route.key))
                .map(|route| (route.key.clone(), route.shape))
        };
        let (key, shape) = route_of(self)?;
        let cache = self.cache()?;
        let chan = ChanKey::new(key.clone(), channel.as_str());
        // A channel narrowed to one thread holds that thread's rows in
        // its Main scope (`#2849 slackthread-place-cache-first`); without
        // a held record its layout declines to the empty layout rather
        // than pricing replies against a root the copy cannot vouch for.
        let narrowed = shape == Shape::SlackThread;
        let scope = if narrowed {
            Scope::Main
        } else {
            Scope::Thread(thread.to_owned())
        };
        let thread = thread.to_owned();
        let read = tokio::task::spawn_blocking(move || {
            let record = match cache.thread(&chan, &thread) {
                Read::Served(record) => record,
                Read::Off | Read::Failed(_) => None,
                Read::Moved | Read::Blocked => return None,
            };
            if narrowed && record.is_none() {
                return Some((None, Vec::new()));
            }
            let Read::Served(rows) = cache.newest(&chan, &scope, limit.saturating_add(2)) else {
                return None;
            };
            Some((record, rows))
        })
        .await
        .ok()
        .flatten()?;
        route_of(self)
            .is_some_and(|(again, _)| again == key)
            .then_some(read)
    }

    /// The held record of one thread, when the copy holds one under a
    /// verified route (`#2849 slackthread-place-cache-first`). `None` for an unrouted
    /// or unchecked channel, a blocked scope, or no held record.
    pub async fn thread_record(&self, channel: &ChannelId, thread: &str) -> Option<ThreadRecord> {
        if thread.is_empty() || !self.cache_open() {
            return None;
        }
        let (key, _) = {
            let routes = self.state.routes();
            let route = routes
                .fills
                .get(channel)
                .filter(|route| self.verification(&route.key) == Verification::Verified)?;
            (route.key.clone(), route.shape)
        };
        let cache = self.cache()?;
        let chan = ChanKey::new(key.clone(), channel.as_str());
        let thread = thread.to_owned();
        let record = tokio::task::spawn_blocking(move || match cache.thread(&chan, &thread) {
            Read::Served(record) => record,
            Read::Off | Read::Failed(_) | Read::Moved | Read::Blocked => None,
        })
        .await
        .ok()
        .flatten()?;
        let routes = self.state.routes();
        routes
            .fills
            .get(channel)
            .is_some_and(|route| {
                route.key == key && self.verification(&route.key) == Verification::Verified
            })
            .then_some(record)
    }

    /// One channel view's layout chunk from the file (`#2426` R5a, [`crate::channel_layout`]).
    /// Read from the file alone; nothing here or behind it reads the provider.
    ///
    /// The view is Main on every shape (a channel narrowed to one thread lays out that thread),
    /// a bridge's Flat for its All, and every message held of the channel for Slack's and
    /// Discord's All ([`super::LayoutView::AllRows`]). `None` wherever a page read may not be
    /// answered from the file either: serving off, the channel unrouted or its account unchecked,
    /// the Threads or Thread view, or the scope blocked. Checked again after the read, as a serve
    /// is, so rows read as one account never leave as another's.
    pub async fn channel_layout(
        &self,
        channel: &ChannelId,
        view: TimelineView,
        before: Option<String>,
        limit: usize,
        excluded: Excluded,
    ) -> Option<super::LayoutAnswer> {
        let route_of = |sink: &Self| {
            let routes = sink.state.routes();
            routes
                .fills
                .get(channel)
                .filter(|route| sink.may_serve(&route.key))
                .map(|route| (route.key.clone(), route.shape))
        };
        let (key, shape) = route_of(self)?;
        let layout_view = match (shape, view) {
            (Shape::SlackThread, TimelineView::Main | TimelineView::Flat)
            | (_, TimelineView::Main) => super::LayoutView::Scope(Scope::Main),
            (Shape::Bridge, TimelineView::Flat) => super::LayoutView::Scope(Scope::Flat),
            (Shape::Slack | Shape::DiscordNative, TimelineView::Flat) => super::LayoutView::AllRows,
            (_, TimelineView::Thread | TimelineView::Threads) => return None,
        };
        let cache = self.cache()?;
        let chan = ChanKey::new(key.clone(), channel.as_str());
        let read = tokio::task::spawn_blocking(move || {
            match cache.layout(&chan, &layout_view, before.as_deref(), limit, &excluded) {
                Read::Served(answer) => Some(answer),
                Read::Off | Read::Failed(_) | Read::Moved | Read::Blocked => None,
            }
        })
        .await
        .ok()
        .flatten()?;
        route_of(self)
            .is_some_and(|(again, _)| again == key)
            .then_some(read)
    }

    /// The thread list as the file holds it: the `limit` threads with the latest activity
    /// whose roots it holds whole, oldest activity first, each summarised as the provider's own
    /// list summarises it (its root, the root's first line as its title, its reply count, and
    /// its latest activity). `None` when it holds no thread. `#614 timeline-read-failures`,
    /// `#2845 discord-all-cache-answer` (Discord's list joins Slack's).
    ///
    /// Live ingestion keeps it current between reads of the list: every reply it delivers moves its
    /// thread's activity forward, and every read of Main or of the list sets the counts. A thread
    /// whose root is older than anything the file holds is not listed, as one older than the
    /// provider's own scan is not. Records the list cannot carry — a root the file does not
    /// hold, and on Discord a thread counted at no replies with none held for it, which its
    /// inventory lists — make the answer incomplete ([`CopyIncomplete`]), never an upstream wait.
    ///
    /// The limit applies after `excluded` (`#3470`,
    /// [`super::MessageCache::thread_list`]), because this list has no
    /// cursor: a hidden newest thread filling a limit of one used to empty
    /// the answer and offer no way back to the ordinary thread under it.
    /// `has_more` says whether a further listable thread remains, and
    /// `has_threads` and every part of the unlisted count follow the same
    /// set in SQL. A summary's title is the name the provider held where the
    /// record keeps one, and the root's first line otherwise, so a forum
    /// thread doesn't come back titled from its first message.
    async fn stale_thread_list(
        &self,
        key: &str,
        channel: &ChannelId,
        limit: usize,
        shape: Shape,
        excluded: &Excluded,
    ) -> Option<StaleTimeline> {
        let cache = self.cache()?;
        let chan = ChanKey::new(key.to_owned(), channel.as_str());
        let held_excluded = excluded.clone();
        let (list, unlisted, total) = tokio::task::spawn_blocking(move || {
            let list = cache.thread_list(&chan, limit, &held_excluded).served()?;
            let unlisted = cache.thread_unlisted(&chan, &held_excluded).served()?;
            let (total, _) = cache.thread_totals(&chan, &held_excluded).served()?;
            Some((list, unlisted, total))
        })
        .await
        .ok()
        .flatten()?;
        let (rootless, zero_reply) = unlisted;
        // A root held only as a push brought it is left out below, and is
        // unlisted too. The list already excluded what this view couldn't
        // have listed, and it carries every partial root beside the limit
        // rather than only the ones a limit happened to reach.
        let partial_roots = u64::try_from(
            list.threads
                .iter()
                .filter(|(_, root)| root.content_partial)
                .count(),
        )
        .unwrap_or(u64::MAX);
        let has_more = list.has_more;
        let unlisted = rootless
            + partial_roots
            + if shape == Shape::DiscordNative {
                zero_reply
            } else {
                0
            };
        let mut threads: Vec<crate::threads::ThreadSummary> = list
            .threads
            .into_iter()
            .filter(|(_, root)| !root.content_partial)
            .map(|(record, root)| {
                let mut message = root.message;
                message.observed_ms = Some(root.observed_ms);
                let counted = message
                    .thread
                    .as_ref()
                    .and_then(|thread| thread.reply_count);
                crate::threads::ThreadSummary {
                    class: None,
                    system: None,
                    id: record.thread_id,
                    title: record
                        .held_name
                        .clone()
                        .unwrap_or_else(|| crate::threads::root_title(&message)),
                    reply_count: record.reply_count.or(counted),
                    reply_count_exact: record.reply_count.is_some() && record.reply_count_exact,
                    updated_at: crate::clock::iso_from_ms(
                        record.last_activity_ms.max(root.created_ms),
                    ),
                    root: Some(message),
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
                }
            })
            .collect();
        if threads.is_empty() {
            return None;
        }
        threads.reverse();
        let incomplete = (unlisted > 0).then(|| CopyIncomplete {
            why: format!(
                "This server's copy may be missing threads: {} it cannot list yet.",
                if unlisted == 1 {
                    "1 thread".to_owned()
                } else {
                    format!("{unlisted} threads")
                }
            ),
            as_of_ms: list.main_checked_ms,
            replies_only: false,
        });
        Some(StaleTimeline {
            messages: Vec::new(),
            // The totals' answer, since threads beyond the limit and
            // records the list can't carry are theirs to count either way.
            has_threads: total > 0,
            checked_ms: list.main_checked_ms,
            threads,
            has_more,
            next_before: None,
            notice: None,
            reaches_start: false,
            incomplete,
        })
    }

    /// The replies this file holds for each of `thread_ids` in `channel`, in one indexed read:
    /// what a serve-time thread summary is counted from (`#1986
    /// vibe-talk-one-page-complete-rows`; [`crate::cache::MessageCache::thread_facts`]). `None`
    /// when the channel has no verified route or no cache is open — the facts are then unknown,
    /// never zero, and the summaries keep their absent fields.
    pub async fn thread_facts(
        &self,
        channel: &ChannelId,
        thread_ids: &[String],
    ) -> Option<Vec<super::ThreadFact>> {
        if thread_ids.is_empty() {
            return Some(Vec::new());
        }
        let (cache, chan) = self.facts_cache(channel)?;
        let ids = thread_ids.to_vec();
        tokio::task::spawn_blocking(move || cache.thread_facts(&chan, &ids).served())
            .await
            .ok()
            .flatten()
    }

    /// The copy's weekly-title candidates for `channel` (`#3470`), under the
    /// serve-time fact reads' gates and rechecked after the read, as theirs
    /// are. Empty where the copy may not answer, which leaves the classifier
    /// with the store and the rows in hand.
    pub async fn definition_title_candidates(&self, channel: &ChannelId) -> Vec<Message> {
        let Some((cache, chan)) = self.facts_cache(channel) else {
            return Vec::new();
        };
        let key = chan.provider_key.clone();
        let found = tokio::task::spawn_blocking(move || {
            cache
                .definition_title_candidates(&chan)
                .served()
                .unwrap_or_default()
                .into_iter()
                .map(|row| row.message)
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        if self
            .facts_cache(channel)
            .is_none_or(|(_, again)| again.provider_key != key)
        {
            return Vec::new();
        }
        found
    }

    /// One classification fact read under the serve-time gates, off the
    /// async threads and rechecked after it, as
    /// [`Self::definition_title_candidates`] is: a route or account that
    /// changed under the read withholds what it found. `None` where the copy
    /// may not answer at all.
    async fn classification_read<T, F>(&self, channel: &ChannelId, read: F) -> Option<T>
    where
        T: Send + 'static,
        F: FnOnce(Arc<MessageCache>, ChanKey) -> Option<T> + Send + 'static,
    {
        let (cache, chan) = self.facts_cache(channel)?;
        let key = chan.provider_key.clone();
        let found = tokio::task::spawn_blocking(move || read(cache, chan))
            .await
            .ok()
            .flatten()?;
        self.facts_cache(channel)
            .is_some_and(|(_, again)| again.provider_key == key)
            .then_some(found)
    }

    /// Everything `channel`'s classification can learn from the copy, in one
    /// snapshot (`#3470`): the title candidates, the plausible held names,
    /// the transcript classes whole rows carry, and the joins for any of
    /// them plus the `threads` the caller already knew from the store.
    /// Empty where the copy may not answer, which leaves the classifier
    /// with the store and the rows in hand. A caller that's about to hand
    /// out rows of the copy itself — search — asks
    /// [`Self::try_classification_evidence`] instead, since empty evidence
    /// and no evidence aren't the same answer there.
    ///
    /// This is what a resolver should ask for rather than the candidates
    /// alone. Candidates can't see a forum name, because a forum root's text
    /// isn't the title, and they can't place a threadless root whose reply
    /// the copy holds, because only the thread record names both halves.
    /// They can't see a trace either where its root's text isn't the fixed
    /// title any more, which left a trace in the copy before the deploy —
    /// or beside a fresh store, or with no store at all — classing only on
    /// a read that happened to meet one of its rows.
    pub async fn classification_evidence(
        &self,
        channel: &ChannelId,
        threads: &[String],
    ) -> ClassificationEvidence {
        self.try_classification_evidence(channel, threads)
            .await
            .unwrap_or_default()
    }

    /// [`Self::classification_evidence`] with the refusal kept (`#3468`):
    /// the evidence a search of the copy may class from, read under
    /// [`Self::search`]'s own gate and rechecked against it afterwards.
    ///
    /// The quiet form is right for a surface holding rows of its own,
    /// where a copy that can't answer leaves the store and those rows to
    /// decide. It isn't right for search, because classification and
    /// search read different moments: a provider that verifies between
    /// the two used to leave the search running with evidence nobody had
    /// read, so every class only the copy could prove — a forum name, a
    /// carried trace — came back as ordinary work, and a read the file
    /// refused did the same. A configured store that can't answer already
    /// refuses the search whole; this is the copy's half of that rule,
    /// per channel, in the words a scope already carries. A caller that
    /// gets an error here mustn't search the channel at all, however the
    /// gate stands by the time it would have, since the refusal is the
    /// answer for the moment it classed in. What this still can't give a
    /// search is the cache-only CLI's one snapshot over evidence and rows
    /// together, so a root the writer commits between the two reads can
    /// still arrive unclassed until the next one.
    ///
    /// # Errors
    ///
    /// [`super::search::SearchRefusal`], as [`Self::search`] gives it: the
    /// gate's own refusal, `Blocked` where the read itself was blocked,
    /// moved under an erase or failed in SQLite, and `NotRouted` where
    /// the channel changed provider while the read ran.
    pub async fn try_classification_evidence(
        &self,
        channel: &ChannelId,
        threads: &[String],
    ) -> Result<ClassificationEvidence, super::search::SearchRefusal> {
        use super::search::SearchRefusal;
        let (cache, route, _) = self.search_gate(channel)?;
        let chan = ChanKey::new(route.key.clone(), channel.as_str());
        let threads = threads.to_vec();
        let read =
            tokio::task::spawn_blocking(move || cache.classification_evidence(&chan, &threads))
                .await
                .map_err(|_| SearchRefusal::Blocked)?;
        let raw = match read {
            Read::Served(raw) => raw,
            Read::Off => return Err(SearchRefusal::NoCache),
            Read::Moved | Read::Blocked | Read::Failed(_) => return Err(SearchRefusal::Blocked),
        };
        if self.search_gate(channel)?.1.key != route.key {
            return Err(SearchRefusal::NotRouted);
        }
        Ok(ClassificationEvidence {
            candidates: raw.candidates.into_iter().map(|row| row.message).collect(),
            held_names: raw
                .held_names
                .into_iter()
                .filter_map(|(record, root)| super::held_name_summary(record, root))
                .collect(),
            transcripts: raw.transcripts,
            joins: raw.joins,
        })
    }

    /// The channel's plausible held names alone (`#3470`), for a caller that
    /// doesn't want the whole evidence snapshot.
    pub async fn held_name_summaries(&self, channel: &ChannelId) -> Vec<HeldNameSummary> {
        self.classification_read(channel, |cache, chan| {
            Some(
                cache
                    .held_name_records(&chan, None)
                    .served()?
                    .into_iter()
                    .filter_map(|(record, root)| super::held_name_summary(record, root))
                    .collect(),
            )
        })
        .await
        .unwrap_or_default()
    }

    /// One thread's plausible held name, when its record keeps one
    /// (`#3470`): what live egress asks, where the whole channel's evidence
    /// is more than a frame should pay for. `None` for an ordinary name as
    /// much as for no name, since only a plausible weekly title can class
    /// anything and the root shouldn't travel for the rest.
    pub async fn held_name_summary(
        &self,
        channel: &ChannelId,
        thread: &str,
    ) -> Option<HeldNameSummary> {
        if thread.is_empty() {
            return None;
        }
        let thread = thread.to_owned();
        self.classification_read(channel, move |cache, chan| {
            cache
                .held_name_records(&chan, Some(&thread))
                .served()?
                .into_iter()
                .find_map(|(record, root)| super::held_name_summary(record, root))
        })
        .await
    }

    /// The `(thread_id, root_id)` joins the thread records name for `roots`
    /// (`#3470`): how a threadless candidate root finds the thread a held
    /// reply put it in. A record is enough, because the writer derives one
    /// from every reply that names its root.
    pub async fn thread_joins_for_roots(
        &self,
        channel: &ChannelId,
        roots: &[MessageId],
    ) -> Vec<(String, MessageId)> {
        if roots.is_empty() {
            return Vec::new();
        }
        let roots = roots.to_vec();
        self.classification_read(channel, move |cache, chan| {
            cache.thread_joins(&chan, &[], &roots).served()
        })
        .await
        .unwrap_or_default()
    }

    /// The joins for `threads` (`#3470`), for the transcript and system
    /// threads a store row names no root for.
    pub async fn thread_joins_for_threads(
        &self,
        channel: &ChannelId,
        threads: &[String],
    ) -> Vec<(String, MessageId)> {
        if threads.is_empty() {
            return Vec::new();
        }
        let threads = threads.to_vec();
        self.classification_read(channel, move |cache, chan| {
            cache.thread_joins(&chan, &threads, &[]).served()
        })
        .await
        .unwrap_or_default()
    }

    /// The thread record naming `root` as its root (`#3470`), held name and
    /// all: what live egress asks for a threadless message, whose own text
    /// usually isn't the title where the thread is a forum one.
    pub async fn thread_record_by_root(
        &self,
        channel: &ChannelId,
        root: &MessageId,
    ) -> Option<ThreadRecord> {
        let root = root.clone();
        self.classification_read(channel, move |cache, chan| {
            cache.thread_by_root(&chan, &root).served().flatten()
        })
        .await
    }

    /// The whole root the copy holds for `thread`, where the root row itself
    /// names it (`#3470`): the targeted lookup behind a reply that names no
    /// root in a thread with no held record, without running the trigram
    /// query for every frame.
    pub async fn held_root_for_thread(&self, channel: &ChannelId, thread: &str) -> Option<Message> {
        if thread.is_empty() {
            return None;
        }
        let thread = thread.to_owned();
        self.classification_read(channel, move |cache, chan| {
            cache
                .held_root_for_thread(&chan, &thread)
                .served()
                .flatten()
                .map(|row| row.message)
        })
        .await
    }

    /// Held root pins for `agents` newer than `after_ms` (`#2812`): `None` on the same
    /// terms as [`Sink::thread_facts`] — the caller then knows only its in-answer pins.
    pub async fn bang_pins(
        &self,
        channel: &ChannelId,
        after_ms: i64,
        agents: std::collections::HashSet<String>,
        excluded: Excluded,
    ) -> Option<Vec<super::BangPin>> {
        let (cache, chan) = self.facts_cache(channel)?;
        self.state.bang_pin_scans.fetch_add(1, Ordering::Relaxed);
        tokio::task::spawn_blocking(move || {
            cache
                .bang_pins(&chan, after_ms, &agents, &excluded)
                .served()
                .map(|(pins, _examined)| pins)
        })
        .await
        .ok()
        .flatten()
    }

    /// How many bounded pin scans have run (`#2812`): a page with no pins makes none.
    pub fn bang_pin_scans(&self) -> u64 {
        self.state.bang_pin_scans.load(Ordering::Relaxed)
    }

    /// How many threads this file holds for `channel` outside `excluded`, and the latest
    /// activity among them (`#1986 vibe-talk-one-page-complete-rows`, `#3453`): `None` on
    /// the same terms as [`Sink::thread_facts`].
    pub async fn thread_totals(
        &self,
        channel: &ChannelId,
        excluded: Excluded,
    ) -> Option<(u64, Option<i64>)> {
        let (cache, chan) = self.facts_cache(channel)?;
        tokio::task::spawn_blocking(move || cache.thread_totals(&chan, &excluded).served())
            .await
            .ok()
            .flatten()
    }

    /// One keyset page of `channel`'s effectively pinned threads from the copy
    /// ([`super::MessageCache::pinned_threads`]): the pinned-threads route's read,
    /// cache-only — no upstream call on or behind it, and no refresh scheduled by
    /// it. `None` when the channel has no verified route or no cache is open, and
    /// the caller answers from the pin records alone. A channel narrowed to one
    /// conversation has no thread list and answers empty. The route is rechecked
    /// after the read, as the serve-time fact reads recheck theirs. `#2919
    /// thread-picker-pinned-paging`.
    pub async fn pinned_threads(
        &self,
        channel: &ChannelId,
        explicit: Vec<(String, bool, i64)>,
        excluded: Excluded,
        no_bang: Excluded,
        limit: usize,
        before: Option<(i64, String)>,
    ) -> Option<super::PinnedThreads> {
        let (key, shape) = {
            let routes = self.state.routes();
            let route = routes
                .fills
                .get(channel)
                .filter(|route| self.may_serve(&route.key))?;
            (route.key.clone(), route.shape)
        };
        if shape == Shape::SlackThread {
            return Some(super::PinnedThreads {
                complete: true,
                ..super::PinnedThreads::default()
            });
        }
        let cache = self.cache()?;
        let chan = ChanKey::new(key.clone(), channel.as_str());
        let page = tokio::task::spawn_blocking(move || {
            cache
                .pinned_threads(
                    &chan,
                    &explicit,
                    &excluded,
                    &no_bang,
                    limit,
                    before.as_ref().map(|(ms, id)| (*ms, id.as_str())),
                )
                .served()
        })
        .await
        .ok()
        .flatten()?;
        let routes = self.state.routes();
        let route = routes.fills.get(channel)?;
        (route.key == key && route.shape == shape && self.may_serve(&route.key)).then_some(page)
    }

    /// The cache and its key for `channel`, while the channel has a verified route and a cache
    /// is open: the serve-time fact reads' one door (`#1986
    /// vibe-talk-one-page-complete-rows`).
    fn facts_cache(&self, channel: &ChannelId) -> Option<(Arc<super::MessageCache>, ChanKey)> {
        let key = {
            let routes = self.state.routes();
            let route = routes
                .fills
                .get(channel)
                .filter(|route| self.may_serve(&route.key))?;
            route.key.clone()
        };
        let cache = self.cache()?;
        Some((cache, ChanKey::new(key, channel.as_str())))
    }

    /// The view whose pages re-list the stretch a step back of `view` in `channel` rests on, so
    /// that [`Self::held_below`] can prove the step from claims listed now: Main, read page by
    /// page as chained listings, for Slack's Main and All (whose step the file answers from
    /// Main with each thread's held replies). `None` where the copy does not step that way, or
    /// does not serve at all, and the step keeps the provider's own walk. `#2264
    /// vibe-talk-all-view-older-load-stuck`.
    #[must_use]
    pub fn relist_view(&self, channel: &ChannelId, view: TimelineView) -> Option<TimelineView> {
        let _open = self.cache().filter(|cache| cache.is_open())?;
        let routes = self.state.routes();
        let route = routes
            .fills
            .get(channel)
            .filter(|route| self.may_serve(&route.key))?;
        (route.shape == Shape::Slack && matches!(view, TimelineView::Flat | TimelineView::Main))
            .then_some(TimelineView::Main)
    }

    /// A step back of `limit` from a page answered from the cache, whose oldest message was
    /// written at `at_ms` with the id `id`, answered from the file. Proven whole
    /// ([`super::below::proven`]) it is the step itself; unproven, the covered suffix
    /// ([`super::below::covered_suffix`], `proven` false, always more below) still answers
    /// at once (`#2066 vibe-talk-page-freeze`). `None` when neither holds, and then the
    /// step reads upstream. `#650 cache-first-older-reads`.
    ///
    /// Under the gates [`Self::stale_timeline`] keeps (serving on, the channel routed, its
    /// provider's account checked against the file before and after the read, the scope not
    /// blocked, no text a push brought that no read has proven whole), and one more: the claims it
    /// rests on were listed after the latest offer dropped for the channel, which may have been an
    /// edit or a deletion in the stretch. The same views as there: Main and one thread on every
    /// shape but a channel narrowed to one thread, a bridge's All, and Slack's and Discord's
    /// All, put together as its stand-in is, from Main's step and the newest replies the file
    /// holds of each thread rooted on it that are older than the page, proven by Main's claims
    /// alone (`whole` false), with any shortfall said ([`CopyIncomplete`]). `#2845
    /// discord-all-cache-answer`.
    /// `newer_cap`: count the scope's messages at or above `at_ms` up to this many.
    /// `excluded` follows [`Self::stale_timeline`]'s terms (`#3470`):
    /// `has_threads` and All's sentences, never the rows, the proof or
    /// how far below the newest end the raw cursor lies.
    pub async fn held_below(
        &self,
        channel: &ChannelId,
        ask: &Ask,
        (at_ms, id): (i64, &str),
        newer_cap: usize,
        excluded: &Excluded,
    ) -> Option<HeldBelow> {
        let Ask::Timeline { view, limit, .. } = ask else {
            return None;
        };
        let limit = *limit;
        let route_of = |sink: &Self| {
            let routes = sink.state.routes();
            routes
                .fills
                .get(channel)
                .filter(|route| sink.may_serve(&route.key))
                .map(|route| (route.key.clone(), route.shape, route.recent_via_flat))
        };
        let (key, shape, recent_via_flat) = route_of(self)?;
        if *view == TimelineView::Threads {
            return None;
        }
        let slack_flat = shape == Shape::Slack && *view == TimelineView::Flat;
        let discord_flat = shape == Shape::DiscordNative && *view == TimelineView::Flat;
        let flat_synthesis = slack_flat || discord_flat;
        let scope = if flat_synthesis {
            Scope::Main
        } else {
            shadow::query(ask, shape, recent_via_flat)?.scope()?.clone()
        };
        // `#3235`: the cursor carries a timestamp, while the cache orders
        // by the id's own instant where that reads. Where they disagree,
        // every held row looked older than the page and an unproven step
        // handed back the same page for ever, so ask in the cache's order.
        let at_ms = crate::model::MessageId(id.to_owned())
            .created_at_ms()
            .unwrap_or(at_ms);
        // One more than the step: the row that says whether the file holds more below it.
        let query = shadow::Query::Below {
            scope: scope.clone(),
            at_ms,
            id: id.to_owned(),
            limit: limit.saturating_add(1),
        };
        let below_id = id.to_owned();
        let cache = self.cache()?;
        let chan = ChanKey::new(key.clone(), channel.as_str());
        let excluded = excluded.clone();
        let held = tokio::task::spawn_blocking(move || {
            let Read::Served(mut view) = cache.shadow_view(&chan, &query, &excluded) else {
                return None;
            };
            let more_held = view.rows.len() > limit;
            if more_held {
                view.rows.remove(0);
            }
            // `#3235`: a text no read proved whole is withheld below, as a
            // newest page already withheld one. Refusing the
            // whole step for one such row left 33 held messages unreachable
            // while the walk queued behind refresh. A step whose
            // oldest row is no older than the page's (more than a step of messages in one
            // millisecond) would hand back the same rows for ever: the provider's cursors get past
            // them.
            if more_held && view.rows.first().is_some_and(|row| row.created_ms >= at_ms) {
                return None;
            }
            let thread = matches!(scope, Scope::Thread(_));
            // Proven whole, the step answers as it always did. Unproven, the covered
            // suffix still answers at once (`#2066 vibe-talk-page-freeze`): rows newer
            // than the first coverage gap, always saying there is more below, never
            // claiming rows are absent. The hard gates above (a text no read proved
            // whole, a step that would not advance) refuse both, as does a dropped
            // offer newer than the claims either rests on.
            let (has_more, is_proven, listed_ms, unclaimed) = match super::below::proven(
                &view.coverage,
                &view.rows,
                at_ms,
                (limit, more_held),
                thread,
            ) {
                Some(proven) => (proven.has_more, true, proven.cover.listed_ms, false),
                None => match super::below::covered_suffix(&view.coverage, &view.rows, at_ms) {
                    Some((first, cover)) => {
                        view.rows.drain(..first);
                        (true, false, cover.listed_ms, false)
                    }
                    // `#3235`: rows this server holds answer even where no
                    // claim reaches them, because a thread filled by pushes
                    // and All reads may never have had a listing that could
                    // claim it. The step stays unproven and says there is
                    // more below, so it never claims a row is absent, and
                    // its notice names the gap rather than hiding a hole.
                    None if !view.rows.is_empty() => (
                        true,
                        false,
                        view.rows.iter().map(|row| row.observed_ms).min().unwrap_or(0),
                        true,
                    ),
                    None => return None,
                }
            };
            // A drop the writer has not recorded yet counts as one it has, as for a serve.
            let dropped_ms = view.dropped_ms.max(cache.last_drop_ms(&chan));
            if is_proven && dropped_ms.is_some_and(|dropped| listed_ms <= dropped) {
                return None;
            }
            // Raw on purpose: this says whether a provider walk of raw
            // pages can reach the step, not anything the reader is told.
            let newer = match cache.newest(&chan, &scope, newer_cap) {
                Read::Served(rows) => rows.iter().filter(|row| row.created_ms >= at_ms).count(),
                _ => newer_cap,
            };
            let mut synthesis = None;
            if flat_synthesis {
                synthesis = synthesise_flat(
                    &cache,
                    &chan,
                    &mut view.rows,
                    Some((at_ms, &below_id)),
                    false,
                    &excluded,
                );
                synthesis.as_ref()?;
            }
            // Only a text this view could have shown, as a newest page
            // judges it (`#3468`): naming a hidden thread's snippet would
            // describe a row the step never had.
            let partial_withheld = view
                .rows
                .iter()
                .any(|row| row.content_partial && !excluded.excludes_message(&row.message));
            view.rows.retain(|row| !row.content_partial);
            // A shortfall in the stretch unproves the step: it answers as a covered suffix
            // does, always saying there is more below, with the shortfall named. A withheld
            // snippet is a shortfall of the same kind (`#3468`), though coverage alone
            // couldn't see it: the claims prove the stretch was listed, and the row the
            // push then shortened is missing from these rows all the same, so a step that
            // dropped it in silence stood proven beside a hole.
            let shortfall = synthesis
                .as_ref()
                .is_some_and(|synthesis| synthesis.incomplete.is_some());
            let mut incomplete = synthesis
                .as_ref()
                .and_then(|synthesis| synthesis.incomplete.clone())
                .or_else(|| {
                    if !is_proven {
                        Some(CopyIncomplete {
                            why: "vibe-talk is showing the older messages it holds; this stretch hasn't been checked against the chat service, so some may be missing.".to_owned(),
                            as_of_ms: Some(listed_ms),
                            replies_only: false,
                        })
                    } else if partial_withheld {
                        Some(CopyIncomplete {
                            why: "Some messages here arrived without their full text and are not shown yet."
                                .to_owned(),
                            as_of_ms: Some(listed_ms),
                            replies_only: false,
                        })
                    } else {
                        None
                    }
                });
            // A message withheld from the step is more than a reply not read.
            if let Some(short) = &mut incomplete {
                short.replies_only &= !partial_withheld;
            }
            let (has_more, is_proven) = if incomplete.is_some() {
                (true, false)
            } else {
                (has_more, is_proven)
            };
            Some(HeldBelow {
                has_threads: view.has_threads,
                has_more,
                whole: !flat_synthesis && is_proven,
                proven: is_proven,
                listed_ms,
                newer,
                incomplete,
                rows_doubted: unclaimed || partial_withheld || shortfall,
                notice: synthesis
                    .as_ref()
                    .and_then(|synthesis| bounded_all_notice(synthesis.long)),
                messages: view
                    .rows
                    .into_iter()
                    .map(|row| {
                        let mut message = row.message;
                        message.observed_ms = Some(row.observed_ms);
                        message
                    })
                    .collect(),
            })
        })
        .await
        .ok()
        .flatten()?;
        // Checked again after the read, as a serve is.
        if route_of(self).is_none_or(|(again, ..)| again != key) {
            return None;
        }
        Some(held)
    }

    /// The message `id` of `channel` and at most `below` older and `above` newer neighbours in
    /// `view`'s order, from the file alone: never a read upstream, before the answer or behind it.
    /// The neighbours are a stretch the claims prove has no hole ([`super::around`]); a side they
    /// prove nothing of is left out and said to have more. `#2426
    /// vibe-talk-sparse-loading-program`, slice A.
    ///
    /// Slack's All, which the file keeps no order of, is put together as its pages from the file
    /// are ([`Self::stale_timeline`], [`Self::held_below`]): Main's proven stretch around the
    /// message (around its root, for a reply), and with each root in it the newest replies of its
    /// thread, at most [`STALE_FLAT_REPLIES`], when reads listed every reply of them
    /// ([`MessageCache::around_replies`]). A thread whose replies the file cannot prove is left out
    /// and named in [`HeldAround::replies_left_out`]; a reply asked about in such a thread, or
    /// older than the newest replies All carries of it, is answered alone. `below` and `above` count Main's messages; replies ride with their roots,
    /// whatever their dates. Discord's All, which no page from the file answers, is the message
    /// alone ([`around_scope`]).
    ///
    /// Under the gates [`Self::held_below`] keeps that are not about the claims: the
    /// channel routed with its provider's account checked against the file before and after the
    /// read, the scopes read not blocked, and no text a push brought that no read has proven
    /// whole. [`HeldAround::unheld`] when any fails, or when the file does not hold the message in
    /// the view. Main and Flat only: a thread's page carries its root and summary, which rows
    /// alone do not rebuild, and the caller refuses the Thread view before asking.
    /// `excluded` decides `has_threads` alone (`#3470`): the caller still
    /// classes the raw neighbours before it decides `held`, since a
    /// title-only target has to be recognised from what came back.
    pub async fn held_around(
        &self,
        channel: &ChannelId,
        view: TimelineView,
        id: &str,
        counts: (usize, usize),
        excluded: &Excluded,
    ) -> HeldAround {
        if matches!(view, TimelineView::Thread | TimelineView::Threads) {
            return HeldAround::unheld();
        }
        let route_of = |sink: &Self| {
            let routes = sink.state.routes();
            routes
                .fills
                .get(channel)
                .filter(|route| sink.may_serve(&route.key))
                .map(|route| (route.key.clone(), route.shape))
        };
        let Some((key, shape)) = route_of(self) else {
            return HeldAround::unheld();
        };
        let Some(cache) = self.cache() else {
            return HeldAround::unheld();
        };
        let chan = ChanKey::new(key.clone(), channel.as_str());
        let slack_all = shape == Shape::Slack && view == TimelineView::Flat;
        let scope = around_scope(shape, view);
        let target = id.to_owned();
        let excluded = excluded.clone();
        let held = tokio::task::spawn_blocking(move || {
            if slack_all {
                return slack_all_around(&cache, &chan, &target, counts, &excluded);
            }
            let (rows, proof, has_threads) =
                proven_around(&cache, &chan, scope, &target, counts, &excluded)?;
            Some(held_answer(rows, &proof, has_threads, Vec::new()))
        })
        .await
        .ok()
        .flatten();
        // Checked again after the read, as a serve is.
        if route_of(self).is_none_or(|(again, _)| again != key) {
            return HeldAround::unheld();
        }
        held.unwrap_or_else(HeldAround::unheld)
    }

    /// The messages of `channel` among `ids` that the cache holds whole, by id, for speech
    /// preparation (`#622 cache-first-reads`): each carrying the observation that set it,
    /// unstamped and unmarked as the cache holds it. In a thread, only its root and its replies.
    ///
    /// Under the gates [`Self::stale_timeline`] keeps, which are not about freshness:
    /// the channel routed, its provider's account checked against the file in this process (again
    /// after the read), the message's scope not blocked, and no text a push brought that no read
    /// has proven whole. What the cache holds of a message is what the page shows of it: live
    /// ingestion and the relist bring its edits and deletions.
    pub async fn held_messages(
        &self,
        channel: &ChannelId,
        thread: Option<&str>,
        ids: &[String],
    ) -> HashMap<String, Message> {
        if ids.is_empty() {
            return HashMap::new();
        }
        let route_of = |sink: &Self| {
            let routes = sink.state.routes();
            routes
                .fills
                .get(channel)
                .filter(|route| sink.may_serve(&route.key))
                .map(|route| route.key.clone())
        };
        let (Some(key), Some(cache)) = (route_of(self), self.cache()) else {
            return HashMap::new();
        };
        let chan = ChanKey::new(key.clone(), channel.as_str());
        let (ids, thread) = (ids.to_vec(), thread.map(str::to_owned));
        let found = tokio::task::spawn_blocking(move || {
            let mut found = HashMap::new();
            for id in ids {
                let Some(Some(row)) = cache.message(&chan, &MessageId(id.clone())).served() else {
                    continue;
                };
                let in_thread = thread.as_deref().is_none_or(|thread| {
                    row.message.id.as_str() == thread
                        || row
                            .message
                            .thread
                            .as_ref()
                            .is_some_and(|held| held.id == thread)
                });
                if row.content_partial || !in_thread {
                    continue;
                }
                let mut message = row.message;
                message.observed_ms = Some(row.observed_ms);
                found.insert(id, message);
            }
            found
        })
        .await
        .unwrap_or_default();
        // Checked again after the read, as a serve is.
        if route_of(self).is_none_or(|again| again != key) {
            return HashMap::new();
        }
        found
    }

    /// Which thread each of `ids` stands in, for the rows the cache holds
    /// (`#3453 vibe-talk-system-messages`).
    ///
    /// Deliberately without [`Self::held_messages`]' gates. Nothing here is
    /// served — an id and a thread id, no text — so the account check that
    /// guards serving rows has nothing to guard, and the snippet refusal
    /// would lose exactly the fresh pushed envelope a dismissal most needs
    /// placed. The cache's own blocks still stand, since an erase in flight
    /// isn't a serving rule. An id the cache doesn't hold is absent, and
    /// the caller fails open on it: refusing unknown ids would break the
    /// local-Done promise a dismissal is built on.
    pub async fn threads_of(
        &self,
        channel: &ChannelId,
        ids: &[String],
    ) -> HashMap<String, Option<String>> {
        if ids.is_empty() {
            return HashMap::new();
        }
        let (Some(cache), Some(chan)) = (
            self.cache().filter(|cache| cache.is_open()),
            self.chan_key(channel),
        ) else {
            return HashMap::new();
        };
        let ids = ids.to_vec();
        tokio::task::spawn_blocking(move || cache.threads_of(&chan, &ids).served())
            .await
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    /// Which of `ids` the cache holds whole in `channel`
    /// (`#3462 wtf-grounding-page`): the batch behind a glossary snapshot's
    /// source checks, one blocking task and one ids-only query for the
    /// channel where each learned row used to pay its own.
    ///
    /// The gates are [`Self::held_message`]'s, which this replaces for that
    /// caller: an open cache, the channel routed to it, the cache's own
    /// blocks, and no text a push brought that no read has proven whole.
    /// Deliberately without [`Self::held_messages`]' account check, for
    /// [`Self::threads_of`]'s reason and one more — nothing here is served,
    /// and borrowing the stricter gate would silently change which
    /// glossary sources count as linked. An id an open cache can't answer
    /// for is absent, a failing file and an unrouted channel included,
    /// exactly as the per-message read came back with no message.
    ///
    /// `None` is the one answer only this layer can give honestly: no
    /// cache stood open when the channel was asked about, the read
    /// itself coming back [`Read::Off`] included. The caller used to
    /// sample [`Self::cache_open`] once ahead of a whole snapshot, so a
    /// cache that closed next dangled every message source in it and one
    /// that opened next left them all linked unchecked; deciding here,
    /// per channel and at the query, narrows that to the query itself. It
    /// doesn't close it — a cache opening just after this answer leaves
    /// the channel unchecked, and one closing mid-query interrupts the
    /// SQL and dangles it — because a batch is a point in time and no
    /// lock here spans the lifecycle.
    pub async fn held_whole_ids(
        &self,
        channel: &ChannelId,
        ids: &[String],
    ) -> Option<HashSet<String>> {
        if ids.is_empty() {
            return Some(HashSet::new());
        }
        let cache = self.cache().filter(|cache| cache.is_open())?;
        let Some(chan) = self.chan_key(channel) else {
            return Some(HashSet::new());
        };
        let ids = ids.to_vec();
        tokio::task::spawn_blocking(move || match cache.held_whole_ids(&chan, &ids) {
            Read::Off => None,
            Read::Served(held) => Some(held),
            Read::Moved | Read::Blocked | Read::Failed(_) => Some(HashSet::new()),
        })
        .await
        .unwrap_or_else(|_| Some(HashSet::new()))
    }

    /// `channel` as the cache names it, under the provider the latest routes give it: for a
    /// caller reading the cache back beside the sink (a served answer's corrections).
    #[must_use]
    pub fn chan_key(&self, channel: &ChannelId) -> Option<ChanKey> {
        let routes = self.state.routes();
        routes
            .fills
            .get(channel)
            .map(|route| ChanKey::new(route.key.clone(), channel.as_str()))
    }

    /// What the shadow has counted since this process started, per consumer, in
    /// [`shadow::Consumer::ALL`]'s order.
    #[must_use]
    pub fn shadow_counts(&self) -> Vec<shadow::ConsumerCounts> {
        self.state.shadow.tallies.report()
    }

    /// Wait, up to `timeout`, until every shadow evaluation begun so far has read the cache. For
    /// tests that hold a read upstream until the evaluation beside it is done.
    pub async fn shadow_read(&self, timeout: Duration) -> bool {
        self.shadow_wait(timeout, |progress| {
            progress.read.load(Ordering::SeqCst) >= progress.begun.load(Ordering::SeqCst)
        })
        .await
    }

    /// Wait, up to `timeout`, until every shadow evaluation begun so far has been counted: handed
    /// upstream's answer or dropped, and decided. For tests.
    pub async fn shadow_settled(&self, timeout: Duration) -> bool {
        self.shadow_wait(timeout, |progress| {
            progress.counted.load(Ordering::SeqCst) >= progress.begun.load(Ordering::SeqCst)
        })
        .await
    }

    /// Wait until every shadow evaluation begun so far has been counted, on the
    /// event itself (`#2286`): no clock is consulted, so a test on paused tokio
    /// time waits for real work, not for a virtual deadline to pass it by.
    pub async fn wait_shadow_settled(&self) {
        loop {
            let changed = self.state.shadow.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.state.shadow.counted.load(Ordering::SeqCst)
                >= self.state.shadow.begun.load(Ordering::SeqCst)
            {
                return;
            }
            changed.await;
        }
    }

    async fn shadow_wait(&self, timeout: Duration, done: impl Fn(&ShadowProgress) -> bool) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let changed = self.state.shadow.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if done(&self.state.shadow) {
                return true;
            }
            if tokio::time::timeout_at(deadline, changed).await.is_err() {
                return done(&self.state.shadow);
            }
        }
    }

    /// One measured read for the report, retried while the answer is a
    /// transient refusal (a generation move, a busy snapshot under the
    /// writer's checkpoint): the report must never render a failed count
    /// read as an empty cache — live, a refill's status oscillated
    /// 5 → 0 → 5 messages on exactly that default.
    fn measured<T>(mut read: impl FnMut() -> Read<T>) -> Option<T> {
        for _ in 0..5 {
            match read() {
                Read::Served(value) => return Some(value),
                Read::Off | Read::Blocked => return None,
                Read::Moved | Read::Failed(_) => {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
        None
    }

    /// The cache as the diagnostics report shows it, or `None` on a server whose configuration has
    /// no `[message_cache]` table and behind whose sink no cache was put: one that never had a
    /// cache says nothing of one. What the file holds is measured on the blocking pool.
    pub async fn report(&self) -> Option<CacheReport> {
        let lifecycle = self.lifecycle();
        let behind = self.cache();
        if lifecycle.is_none() && behind.is_none() {
            return None;
        }
        let open = behind.filter(|cache| cache.is_open());
        let available = open.is_some();
        let measured = match open {
            Some(cache) => tokio::task::spawn_blocking(move || {
                (
                    cache.bytes_on_disk(),
                    Self::measured(|| cache.counts()).unwrap_or_default(),
                    Self::measured(|| cache.covered_ms()).unwrap_or(0),
                    cache.stats(),
                    cache.blocks(),
                )
            })
            .await
            .ok(),
            None => None,
        };
        let (bytes, counts, covered_ms, stats, blocked) = match measured {
            Some((bytes, counts, covered_ms, stats, blocked)) => {
                (bytes, counts, covered_ms, Some(stats), blocked)
            }
            None => (0, Counts::default(), 0, None, 0),
        };
        let router = self.state.routes().router.clone();
        let providers = router.map_or_else(Vec::new, |router| {
            router
                .entries()
                .iter()
                .map(|entry| ProviderStanding {
                    provider: entry.key.clone(),
                    verification: self.verification(&entry.key).as_str(),
                    serve_stale: self.may_serve_stale(&entry.key),
                })
                .collect()
        });
        // To the thousandth of a day, about a minute and a half: a figure to read, not to compute
        // with.
        let covered_days = (covered_ms as f64 / 86_400.0).round() / 1_000.0;
        Some(CacheReport {
            available,
            reason: lifecycle.and_then(|lifecycle| {
                lifecycle.reason(
                    available,
                    self.cache().is_some_and(|cache| cache.is_ephemeral()),
                )
            }),
            ephemeral: self.cache().is_some_and(|cache| cache.is_ephemeral()),
            erase_pending: lifecycle.is_some_and(|lifecycle| lifecycle.erase_pending()),
            bytes,
            messages: counts.messages,
            channels: counts.channels,
            tombstones: counts.tombstones,
            intervals: counts.intervals,
            covered_days,
            stats,
            providers,
            blocked: u64::try_from(blocked).unwrap_or(u64::MAX),
            shadow: self.shadow_counts(),
        })
    }

    /// Write one `info` line with [`Sink::report`]'s figures: totals since the process started, and
    /// the file as it stands. Numbers only. Nothing at all when there is no report.
    pub async fn log_hour(&self) {
        let Some(report) = self.report().await else {
            return;
        };
        let stats = report.stats.clone().unwrap_or_default();
        let shadow = report
            .shadow
            .iter()
            .fold(shadow::ConsumerCounts::default(), |sum, counts| {
                sum.plus(counts)
            });
        let standing = |word: &str| {
            report
                .providers
                .iter()
                .filter(|provider| provider.verification == word)
                .count()
        };
        tracing::info!(
            available = report.available,
            ephemeral = report.ephemeral,
            bytes = report.bytes,
            messages = report.messages,
            channels = report.channels,
            covered_days = report.covered_days,
            ops_applied = stats.ops_applied,
            ops_dropped = stats.ops_dropped,
            bytes_dropped = stats.bytes_dropped,
            ops_stale = stats.ops_stale,
            ops_unrouted = stats.ops_unrouted,
            ops_failed = stats.ops_failed,
            batches = stats.batches,
            batch_p50_us = stats.batch_us.quantile_us(0.5),
            batch_p99_us = stats.batch_us.quantile_us(0.99),
            orphans_dropped = stats.orphans_dropped,
            providers_verified = standing("verified"),
            providers_suspended = standing("suspended"),
            providers_mismatched = standing("account_mismatch"),
            blocked = report.blocked,
            shadow_asked = shadow.asked,
            shadow_would_serve = shadow.would_serve,
            shadow_served = shadow.served,
            shadow_needs_existence_check = shadow.needs_existence_check,
            shadow_late = shadow.late,
            shadow_compared = shadow.compared,
            shadow_agreed = shadow.agreed,
            shadow_missing_rows = shadow.missing_rows,
            shadow_stale_rows = shadow.stale_rows,
            shadow_newer_rows = shadow.newer_rows,
            shadow_extra_rows = shadow.extra_rows,
            shadow_content_differs = shadow.content_differs,
            shadow_miss_off = shadow.misses.off,
            shadow_miss_blocked = shadow.misses.blocked,
            shadow_miss_suspect = shadow.misses.suspect,
            shadow_miss_gap = shadow.misses.gap,
            shadow_miss_incomplete = shadow.misses.incomplete,
            shadow_miss_stale_head = shadow.misses.stale_head,
            shadow_miss_barrier = shadow.misses.barrier,
            read_timings = read_timings(&report.shadow).as_str(),
            gap_causes = gap_causes(&report.shadow).as_str(),
            "message cache figures since this process started"
        );
    }

    /// Whether `provider_key`'s account has been checked against the cache behind the sink.
    #[must_use]
    pub fn verification(&self, provider_key: &str) -> Verification {
        let standing = self.state.identities().providers.get(provider_key).copied();
        match standing {
            Some(Standing::Suspended { .. }) => Verification::Suspended,
            Some(Standing::Mismatched) => Verification::Mismatched,
            _ => match self.cache() {
                Some(cache) if self.state.standing(provider_key, &cache) => Verification::Verified,
                _ => Verification::Unverified,
            },
        }
    }

    /// Whether dated answers of `provider_key` may serve on its recorded credential
    /// fingerprint while re-proving runs (`#2962
    /// vibe-talk-restart-reprove-serve-stale`): the fingerprint matched when this
    /// round began, the file generation and the provider's epoch have not moved
    /// since, a verification task of this round is running, and the provider is
    /// neither suspended nor mismatched. Fills never take this door; search
    /// does, labelled (`#3204`).
    #[must_use]
    pub fn may_serve_stale(&self, provider_key: &str) -> bool {
        self.state.may_serve_stale(provider_key)
    }

    /// Whether `provider_key`'s held rows may be served: verified, or stale-serving
    /// on its recorded fingerprint (`#2962`). The serve gates' one predicate.
    fn may_serve(&self, provider_key: &str) -> bool {
        self.verification(provider_key) == Verification::Verified
            || self.may_serve_stale(provider_key)
    }

    /// Check every provider's account against the file again, from the start, filling nothing of
    /// any until it has: for whoever has just erased the whole file. A fill notices such an erase
    /// on its own; this does not wait for one to.
    pub fn reverify(&self) {
        State::verify_all(&self.state);
    }

    /// Wait, up to `timeout`, until every provider's account has been checked against the cache
    /// behind the sink. `false` on timeout, or with no cache or no providers known.
    pub async fn identities_verified(&self, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if self.state.all_verified() {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Wait, up to `timeout`, for a server that has just started to have checked every provider's
    /// account against its cache file, before a background reader's first read: a fill begun
    /// before then writes no rows and leaves its channel in doubt until later reads see each row
    /// again. At once when no cache is open or the sink is not armed, since then no check is
    /// coming. `#502 cache-serve-coverage`.
    pub async fn first_checks(&self, timeout: Duration) {
        if self.cache().is_none_or(|cache| !cache.is_open()) || !self.is_armed() {
            return;
        }
        let _ = self.identities_verified(timeout).await;
    }

    /// Wait, up to `timeout`, until the summaries task has followed every event the cache behind
    /// the sink has sent so far. `true` at once with no cache, or no task. For tests, after the
    /// cache has been waited for ([`MessageCache::quiesce_blocking`]): a summary deleted, or
    /// rightly kept, is only known to be so once the task has had its turn.
    pub async fn orphans_settled(&self, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let Some(cache) = self.cache() else {
                return true;
            };
            if self.state.summaries.get().is_none() {
                return true;
            }
            let (handled, sent_before) = {
                let progress = self
                    .state
                    .orphans
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                (
                    progress.handled.load(Ordering::SeqCst),
                    progress.sent_before,
                )
            };
            if sent_before.saturating_add(handled) >= cache.stats().orphans_sent {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

impl State {
    fn routes(&self) -> std::sync::MutexGuard<'_, Routes> {
        self.routes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn identities(&self) -> std::sync::MutexGuard<'_, Identities> {
        self.identities
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn cache(&self) -> Option<Arc<MessageCache>> {
        self.slot
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether `cache` is still the one behind the sink.
    fn holds(&self, cache: &Arc<MessageCache>) -> bool {
        self.cache().is_some_and(|held| Arc::ptr_eq(&held, cache))
    }

    /// See [`Sink::may_serve_stale`].
    fn may_serve_stale(&self, provider_key: &str) -> bool {
        let Some(cache) = self.cache().filter(|cache| cache.is_open()) else {
            return false;
        };
        let identities = self.identities();
        if matches!(
            identities.providers.get(provider_key),
            Some(Standing::Suspended { .. } | Standing::Mismatched)
        ) {
            return false;
        }
        let Some(stale) = identities.stale.get(provider_key) else {
            return false;
        };
        identities.running.contains(provider_key)
            && stale.generation == cache.generation()
            && stale.epoch == cache.provider_epoch(provider_key)
    }

    /// Whether `provider_key` was verified against `cache` as the file stands now.
    fn standing(&self, provider_key: &str, cache: &MessageCache) -> bool {
        matches!(
            self.identities().providers.get(provider_key),
            Some(Standing::Verified { generation }) if *generation == cache.generation()
        )
    }

    /// Every provider the routes name is verified against the cache behind the sink.
    fn all_verified(&self) -> bool {
        let Some(router) = self.routes().router.clone() else {
            return false;
        };
        let Some(cache) = self.cache() else {
            return false;
        };
        router
            .entries()
            .iter()
            .all(|entry| self.standing(&entry.key, &cache))
    }

    /// Whether a fill of `provider_key`'s channels may begin on `cache`. A provider verified
    /// against a file that has since been erased is not, and starts verification over.
    fn may_fill(state: &Arc<Self>, provider_key: &str, cache: &MessageCache) -> bool {
        let erased_since = match state.identities().providers.get(provider_key) {
            Some(Standing::Verified { generation }) if *generation == cache.generation() => {
                return true;
            }
            Some(Standing::Verified { .. }) => true,
            _ => false,
        };
        if erased_since {
            Self::verify_all(state);
        }
        false
    }

    /// Start verification over: every provider unverified (a suspended one stays suspended, a
    /// mismatched one stays mismatched until its fresh check says otherwise), and,
    /// with a cache behind an armed sink and a runtime to run on, one task per provider asking its
    /// own client which account it is. Tasks of an earlier round see the round has moved and stop.
    fn verify_all(state: &Arc<Self>) {
        let cache = state.cache();
        let router = {
            let routes = state.routes();
            routes.armed.then(|| routes.router.clone()).flatten()
        };
        let round = {
            let mut identities = state.identities();
            identities.round += 1;
            identities.providers.retain(|_, standing| {
                matches!(standing, Standing::Suspended { .. } | Standing::Mismatched)
            });
            identities.running.clear();
            identities.stale.clear();
            identities.round
        };
        // The stale serve opens only on a fingerprint match made now, against the
        // file as it stands (`#2962`): read each provider's recorded account and
        // recompute from its running credential.
        if let (Some(cache), Some(router)) = (&cache, &router) {
            let mut stale = HashMap::new();
            for entry in router.entries() {
                if fingerprint_matches(cache, entry) {
                    stale.insert(
                        entry.key.clone(),
                        StaleServe {
                            generation: cache.generation(),
                            epoch: cache.provider_epoch(&entry.key),
                        },
                    );
                }
            }
            if !stale.is_empty() {
                let mut identities = state.identities();
                if identities.round == round {
                    identities.stale = stale;
                }
            }
        }
        let (Some(cache), Some(router)) = (cache, router) else {
            return;
        };
        for entry in router.entries() {
            Self::start_verifying(state, &cache, &router, &entry.key, round);
        }
    }

    /// Start `provider_key`'s verification task for `round`, unless one is running, and when there
    /// is a runtime to run it on.
    fn start_verifying(
        state: &Arc<Self>,
        cache: &Arc<MessageCache>,
        router: &ChatRouter,
        provider_key: &str,
        round: u64,
    ) {
        let (Some(entry), Ok(runtime)) = (
            router.entry(provider_key),
            tokio::runtime::Handle::try_current(),
        ) else {
            return;
        };
        {
            let mut identities = state.identities();
            if identities.round != round || !identities.running.insert(provider_key.to_owned()) {
                return;
            }
        }
        runtime.spawn(verify(
            Arc::clone(state),
            Arc::downgrade(cache),
            Arc::clone(&entry.client),
            provider_key.to_owned(),
            round,
        ));
    }

    /// The cache a verification of `round` was started against, while that still matters: the
    /// round has not moved and the cache is still the one behind the sink.
    fn in_round(&self, round: u64, cache: &Weak<MessageCache>) -> Option<Arc<MessageCache>> {
        let cache = cache.upgrade()?;
        (self.identities().round == round && self.holds(&cache)).then_some(cache)
    }

    /// Whether `provider_key` is suspended.
    fn suspended(&self, provider_key: &str) -> bool {
        matches!(
            self.identities().providers.get(provider_key),
            Some(Standing::Suspended { .. })
        )
    }

    /// Whether `provider_key` is quarantined for answering as another account.
    fn mismatched_now(&self, provider_key: &str) -> bool {
        matches!(
            self.identities().providers.get(provider_key),
            Some(Standing::Mismatched)
        )
    }

    /// `provider_key` answered, in `round`, as another account than the file records:
    /// quarantine it. Nothing of it is served (as with a suspension) or filled (it never
    /// verifies), the recorded account is left as it stands, and nothing is erased
    /// (`#1070 cache-account-mismatch-guard`). Told of once, on entering the standing: the
    /// check that keeps asking would otherwise say it every recheck.
    fn mismatched(&self, round: u64, cache: &Arc<MessageCache>, provider_key: &str) {
        if !self.holds(cache) {
            return;
        }
        let entered = {
            let mut identities = self.identities();
            if identities.round != round {
                return;
            }
            let entered = !matches!(
                identities.providers.get(provider_key),
                Some(Standing::Mismatched)
            );
            identities
                .providers
                .insert(provider_key.to_owned(), Standing::Mismatched);
            identities.stale.remove(provider_key);
            entered
        };
        cache.suspend_provider(provider_key);
        if entered {
            tracing::warn!(
                provider = provider_key,
                "the message cache holds messages read as another account of this provider; \
                 keeping them, serving and filling nothing of this provider, until the \
                 credential is the recorded account's again or the cache file is erased"
            );
        }
    }

    /// `provider_key` matched the file at `generation`, in `round`: fills may begin, and a
    /// suspension ends.
    fn verified(&self, round: u64, cache: &Arc<MessageCache>, provider_key: &str, generation: u64) {
        if !self.holds(cache) {
            return;
        }
        let mut identities = self.identities();
        if identities.round == round {
            identities
                .providers
                .insert(provider_key.to_owned(), Standing::Verified { generation });
            cache.resume_provider(provider_key);
        }
    }

    /// `provider_key`'s verification task of `round` has ended.
    fn stopped_verifying(&self, round: u64, provider_key: &str) {
        let mut identities = self.identities();
        if identities.round == round {
            identities.running.remove(provider_key);
        }
    }

    /// Listen to the router's access signals while a cache is behind an armed sink, and stop
    /// otherwise. On starting, what is in doubt, suspended or mismatched is blocked in the
    /// cache afresh: a
    /// cache opened since holds no blocks.
    fn listen(state: &Arc<Self>) {
        let (router, armed) = {
            let routes = state.routes();
            (routes.router.clone(), routes.armed)
        };
        let Some(router) = router else {
            return;
        };
        let Some(cache) = state.cache().filter(|_| armed) else {
            router.access().listen(None);
            return;
        };
        let suspended: Vec<String> = state
            .identities()
            .providers
            .iter()
            .filter(|(_, standing)| {
                matches!(standing, Standing::Suspended { .. } | Standing::Mismatched)
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in &suspended {
            cache.suspend_provider(key);
        }
        // What is in doubt now is blocked afresh as the listener is installed.
        let listener: Weak<dyn AccessListener> = Arc::downgrade(state) as Weak<dyn AccessListener>;
        router.access().listen(Some(listener));
    }

    /// The cache's name for a suspect's channel, and the scope in doubt when it is one thread.
    fn suspect_scope(suspect: &Suspect) -> (ChanKey, Option<Scope>) {
        (
            ChanKey::new(suspect.provider_key.clone(), suspect.channel.as_str()),
            suspect.thread.clone().map(Scope::Thread),
        )
    }
}

#[async_trait]
impl AccessListener for State {
    fn block(&self, suspect: &Suspect) {
        let Some(cache) = self.cache() else {
            return;
        };
        match Self::suspect_scope(suspect) {
            (chan, None) => cache.block_channel(&chan),
            (chan, Some(scope)) => cache.block_scope(&chan, &scope),
        }
    }

    fn unblock(&self, suspect: &Suspect) {
        if let Some(cache) = self.cache() {
            let (chan, scope) = Self::suspect_scope(suspect);
            cache.unblock(&chan, scope.as_ref());
        }
    }

    /// The server's own read: the channel's sample, or the newest message of the thread.
    async fn probe(&self, suspect: &Suspect) -> Option<Result<(), ChatError>> {
        self.cache()?;
        let router = self.routes().router.clone()?;
        let client = Arc::clone(&router.entry(&suspect.provider_key)?.client);
        Some(match &suspect.thread {
            None => client.probe_channel(&suspect.channel, 1).await.map(drop),
            Some(thread) => client
                .fetch_timeline(
                    &suspect.channel,
                    &TimelineRequest {
                        view: TimelineView::Thread,
                        thread_id: Some(thread.clone()),
                        limit: 1,
                        ..TimelineRequest::default()
                    },
                )
                .await
                .map(drop),
        })
    }

    /// Erase the channel and forget the store's summaries of it, which the task that follows the
    /// cache's erases would not (the channel is still listed); or erase the thread, whose messages'
    /// summaries that task does follow, one by one.
    fn confirmed(&self, suspect: &Suspect) {
        let Some(cache) = self.cache() else {
            return;
        };
        let (chan, scope) = Self::suspect_scope(suspect);
        tracing::warn!(
            provider = suspect.provider_key.as_str(),
            scope = if scope.is_some() { "thread" } else { "channel" },
            "a provider confirmed this server can no longer read a conversation; its saved copy \
             is erased"
        );
        match scope {
            None => {
                cache.erase_channels(std::slice::from_ref(&chan));
                cache.unblock(&chan, None);
                if let (Some(summaries), Ok(runtime)) =
                    (self.summaries.get(), tokio::runtime::Handle::try_current())
                {
                    let summaries = summaries.clone();
                    let channel = suspect.channel.clone();
                    runtime.spawn(async move { summaries.forget_channel(&channel).await });
                }
            }
            Some(scope) => {
                cache.erase_scope(&chan, &scope);
                cache.unblock(&chan, Some(&scope));
            }
        }
    }

    fn credential_refused(&self, provider_key: &str, revoked: bool) {
        let (Some(state), Some(cache)) = (self.me.upgrade(), self.cache()) else {
            return;
        };
        let now = tokio::time::Instant::now();
        let (erase, round) = {
            let mut identities = self.identities();
            let (since, erased) = match identities.providers.get(provider_key) {
                Some(Standing::Suspended { since, erased }) => (*since, *erased),
                _ => (now, false),
            };
            let erase = !erased && (revoked || now.duration_since(since) >= CREDENTIAL_GRACE);
            identities.providers.insert(
                provider_key.to_owned(),
                Standing::Suspended {
                    since,
                    erased: erased || erase,
                },
            );
            (erase, identities.round)
        };
        cache.suspend_provider(provider_key);
        // A refused credential keeps no fingerprint to stale-serve with at the next
        // start (`#2962`): clear the record through the writer, as the account is
        // written, and drop this round's stale serve at once.
        cache.clear_fingerprint(provider_key);
        self.identities().stale.remove(provider_key);
        if erase {
            tracing::warn!(
                provider = provider_key,
                revoked,
                "a provider refuses this server's credential; everything saved from it is erased"
            );
            cache.erase_provider(provider_key);
        }
        let router = self.routes().router.clone();
        if let Some(router) = router {
            Self::start_verifying(&state, &cache, &router, provider_key, round);
        }
    }
}

/// Write [`Sink::log_hour`] every [`crate::upstream_profile::LOG_INTERVAL`], first one interval
/// from now. On a server whose configuration has no `[message_cache]` table it writes nothing.
pub async fn log_every_hour(sink: Arc<Sink>) {
    let every = crate::upstream_profile::LOG_INTERVAL;
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        sink.log_hour().await;
    }
}

/// What one check of a provider's account against the file found.
enum Checked {
    /// The account matches the file, which was at this generation throughout.
    Matched(u64),
    /// The account is another one than the file records: quarantine, and ask again on the
    /// suspended schedule (`#1070 cache-account-mismatch-guard`).
    Mismatched,
    /// Nothing to check against any more: no file is open, or the cache behind the sink, or the
    /// round, has moved on.
    Off,
    /// No answer this time: asked again later.
    Unanswered,
}

/// What the file says a provider's account is.
enum Stored {
    /// What it says, once everything asked of the writer before the read was applied.
    Read(Option<Account>),
    /// No cache file is open.
    Off,
    /// It could not say just now.
    Unread,
}

/// The salt and HMAC a recorded fingerprint carries (`v1:<salt_hex>:<hmac_hex>`),
/// when it is in that shape (`#2962`).
fn parse_fingerprint(recorded: &str) -> Option<(Vec<u8>, &str)> {
    let mut parts = recorded.split(':');
    if parts.next()? != "v1" {
        return None;
    }
    let salt = hex_decode(parts.next()?)?;
    let hmac = parts.next()?;
    if parts.next().is_some() || salt.len() != 32 || hmac.len() != 64 {
        return None;
    }
    Some((salt, hmac))
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Whether a freshly made fingerprint equals the recorded one, compared in
/// constant time: the comparison must not say how much of a guess was right.
/// (ring's slice comparison is deprecated as internal, so the fold is ours;
/// the length is public — an HMAC's hex length says nothing.)
fn hmac_matches(made: &str, recorded: &str) -> bool {
    let (Some(made), Some(recorded)) = (hex_decode(made), hex_decode(recorded)) else {
        return false;
    };
    if made.len() != recorded.len() {
        return false;
    }
    let mut difference = 0u8;
    for (made, recorded) in made.iter().zip(&recorded) {
        difference |= made ^ recorded;
    }
    std::hint::black_box(difference) == 0
}

/// Whether `entry`'s running credential fingerprints to the account the file
/// records for it (`#2962`): the recorded account is read through `account()`
/// alone, so an erase pending or landed since answers no.
fn fingerprint_matches(cache: &MessageCache, entry: &crate::providers::ProviderEntry) -> bool {
    let Read::Served(Some(account)) = cache.account(&entry.key) else {
        return false;
    };
    let Some(recorded) = account.credential_fingerprint.as_deref() else {
        return false;
    };
    let Some((salt, hmac)) = parse_fingerprint(recorded) else {
        return false;
    };
    entry
        .client
        .credential_fingerprint(
            &salt,
            &entry.key,
            &account.account_id,
            account.workspace_id.as_deref(),
        )
        .is_some_and(|made| hmac_matches(&made, hmac))
}

/// The fingerprint record to write for a just-proven identity (`#2962`): the
/// recorded one when it still matches (same salt, same material), else a fresh
/// salt and record. `None` when the client offers no fingerprint.
fn fingerprint_record(
    client: &dyn ChatClient,
    provider_key: &str,
    identity: &crate::chat::ChatIdentity,
    recorded: Option<&str>,
) -> Option<String> {
    if let Some(recorded) = recorded {
        if let Some((salt, hmac)) = parse_fingerprint(recorded) {
            if client
                .credential_fingerprint(
                    &salt,
                    provider_key,
                    &identity.id,
                    identity.workspace.as_deref(),
                )
                .is_some_and(|made| hmac_matches(&made, hmac))
            {
                return Some(recorded.to_owned());
            }
        }
    }
    let mut salt = [0u8; 32];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut salt).ok()?;
    let hmac = client.credential_fingerprint(
        &salt,
        provider_key,
        &identity.id,
        identity.workspace.as_deref(),
    );
    let hmac = hmac?;
    Some(format!("v1:{}:{hmac}", hex_encode(&salt)))
}

/// Ask `client` which account it is until the file agrees, in `round`: the task
/// [`State::verify_all`] starts per provider. It holds the cache only while it uses it, so a cache
/// taken out from behind the sink closes when its other holders let it go.
async fn verify(
    state: Arc<State>,
    cache: Weak<MessageCache>,
    client: Arc<dyn ChatClient>,
    provider_key: String,
    round: u64,
) {
    let mut wait = VERIFY_RETRY_FIRST;
    loop {
        match check(&state, round, &cache, client.as_ref(), &provider_key).await {
            Checked::Matched(generation) => {
                if let Some(cache) = state.in_round(round, &cache) {
                    state.verified(round, &cache, &provider_key, generation);
                }
                break;
            }
            Checked::Mismatched => {
                if let Some(cache) = state.in_round(round, &cache) {
                    state.mismatched(round, &cache, &provider_key);
                }
            }
            Checked::Off => break,
            Checked::Unanswered => {}
        }
        // A suspended or mismatched provider is asked on its own schedule, which neither a
        // refusal nor another account's answer shortens: what ends either is the recorded
        // account answering again, or the file being erased under it.
        if state.suspended(&provider_key) || state.mismatched_now(&provider_key) {
            tokio::time::sleep(SUSPENDED_RECHECK).await;
        } else {
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(VERIFY_RETRY_CAP);
        }
    }
    state.stopped_verifying(round, &provider_key);
}

/// Check `provider_key`'s account against the file once: see the module documentation.
async fn check(
    state: &State,
    round: u64,
    cache: &Weak<MessageCache>,
    client: &dyn ChatClient,
    provider_key: &str,
) -> Checked {
    let generation = match state.in_round(round, cache) {
        Some(cache) if cache.is_open() => cache.generation(),
        _ => return Checked::Off,
    };
    let identity = client.identity().await;
    let Some(cache) = state.in_round(round, cache) else {
        return Checked::Off;
    };
    let cache = &cache;
    let identity = match identity {
        Ok(identity) => identity,
        Err(error) => {
            tracing::warn!(
                provider = provider_key,
                outcome = crate::upstream_profile::Outcome::of(&error).as_str(),
                "the message cache could not ask a provider which account it is; nothing of it is \
                 filled until it can"
            );
            return Checked::Unanswered;
        }
    };
    let workspace = identity.workspace.as_deref();
    // The fingerprint for the identity just proven (`#2962`): recorded with the
    // account when it moves, so a later start can stale-serve on it. Computed
    // here, from the client that proved the identity, never at arm time.
    let record: Option<String>;
    let wrote = match stored_account(cache, provider_key).await {
        Stored::Read(Some(account)) if account.is(&identity.id, workspace) => {
            record = fingerprint_record(
                client,
                provider_key,
                &identity,
                account.credential_fingerprint.as_deref(),
            );
            if record != account.credential_fingerprint {
                cache.set_account(provider_key, &identity.id, workspace, record.as_deref());
                true
            } else {
                false
            }
        }
        Stored::Read(Some(_)) => {
            // Another account's credential, and it works: never an erase, and the recorded
            // account is not written over. The rows may be the recorded account's only copy,
            // and a working credential for someone else says nothing against them
            // (`#1070 cache-account-mismatch-guard`).
            return Checked::Mismatched;
        }
        Stored::Read(None) => {
            record = fingerprint_record(client, provider_key, &identity, None);
            cache.set_account(provider_key, &identity.id, workspace, record.as_deref());
            true
        }
        Stored::Off => return Checked::Off,
        Stored::Unread => return Checked::Unanswered,
    };
    if wrote {
        match stored_account(cache, provider_key).await {
            Stored::Read(Some(account))
                if account.is(&identity.id, workspace)
                    && account.credential_fingerprint == record => {}
            Stored::Off => return Checked::Off,
            Stored::Read(_) | Stored::Unread => return Checked::Unanswered,
        }
    }
    if cache.generation() == generation {
        Checked::Matched(generation)
    } else {
        Checked::Unanswered
    }
}

/// The account the file records for `provider_key`, read once the writer has applied everything
/// asked of it so far. Off the runtime's workers: it blocks on SQLite and on the writer.
async fn stored_account(cache: &Arc<MessageCache>, provider_key: &str) -> Stored {
    let cache = Arc::clone(cache);
    let provider_key = provider_key.to_owned();
    let read = tokio::task::spawn_blocking(move || {
        if !cache.is_open() {
            return Read::Off;
        }
        if !cache.barrier_blocking(ACCOUNT_WAIT) {
            return Read::Blocked;
        }
        cache.account(&provider_key)
    })
    .await;
    match read {
        Ok(Read::Served(account)) => Stored::Read(account),
        Ok(Read::Off) => Stored::Off,
        Ok(_) | Err(_) => Stored::Unread,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::super::grant::ServerFill;
    use super::super::{CacheOptions, Read, Scope};
    use super::*;
    use crate::auth::Scope as Caller;

    #[test]
    fn a_thread_s_root_goes_only_where_it_sits_over_no_gap() {
        let record = |count: Option<u64>, exact: bool| ThreadRecord {
            thread_id: "1700000060.000000".to_owned(),
            root_id: Some(MessageId("1".to_owned())),
            reply_count: count,
            reply_count_exact: exact,
            last_activity_ms: 0,
            held_name: None,
            held_name_observed: false,
        };
        // Nothing held of the thread: the root alone has nothing older above it.
        assert!(root_over_no_gap(0, 50, false, &record(Some(40), true)));
        // Every reply the record counts: whole.
        assert!(root_over_no_gap(3, 50, false, &record(Some(3), true)));
        // Three replies live ingestion brought of forty: the root would sit over the other 37.
        assert!(!root_over_no_gap(3, 50, false, &record(Some(40), true)));
        assert!(!root_over_no_gap(3, 50, false, &record(Some(3), false)));
        assert!(!root_over_no_gap(3, 50, false, &record(None, false)));
        // More held below the page, or a page already full.
        assert!(!root_over_no_gap(3, 50, true, &record(Some(3), true)));
        assert!(!root_over_no_gap(3, 3, false, &record(Some(3), true)));
    }

    #[test]
    fn all_counts_no_hidden_thread_and_still_carries_its_rows() {
        // `#3470`: a hidden thread of every shape All's sentences name —
        // short, unproven, cut by the cap, rooted before the page — beside
        // an ordinary control of the same shape. The long threads are
        // unproven too, which the counts say.
        use super::super::fixtures::{reply, Fixture, T0 as BASE};
        use super::super::tests::{threaded_root, STEP};
        use super::super::{CachedMessage, Observation};

        let fx = Fixture::new("sink-flat-excluded");
        // (thread, root at, replies held, replies counted)
        let shapes = [
            ("ord-short", BASE, 1, 5),
            ("sys-short", BASE + STEP, 1, 5),
            ("ord-unproven", BASE + 2 * STEP, 1, 1),
            ("sys-unproven", BASE + 3 * STEP, 1, 1),
            ("ord-long", BASE + 4 * STEP, 21, 21),
            ("sys-long", BASE + 5 * STEP, 21, 21),
        ];
        let outside = [
            ("ord-outside", BASE - 10 * STEP),
            ("sys-outside", BASE - 9 * STEP),
        ];
        let mut main: Vec<Message> = outside
            .iter()
            .map(|(thread, at)| threaded_root(&format!("{thread}-root"), thread, thread, *at, 1))
            .collect();
        let mut page = Vec::new();
        for (thread, at, _, counted) in &shapes {
            let root = threaded_root(&format!("{thread}-root"), thread, thread, *at, *counted);
            main.push(root.clone());
            page.push(CachedMessage {
                message: root,
                created_ms: *at,
                observed_ms: BASE + 100 * STEP,
                content_partial: false,
                vouched_ms: None,
            });
        }
        fx.list(main, BASE + 100 * STEP, None);
        for (thread, at, held, _) in &shapes {
            fx.list_scope(
                Scope::Thread((*thread).to_owned()),
                (0..*held)
                    .map(|i| {
                        reply(
                            &format!("{thread}-r{i}"),
                            thread,
                            "an answer",
                            at + (i64::from(i) + 1) * 1000,
                        )
                    })
                    .collect(),
                BASE + 100 * STEP,
                None,
            );
        }
        let record = |thread: &str, counted: u64, activity: i64| ThreadRecord {
            thread_id: thread.to_owned(),
            root_id: Some(MessageId(format!("{thread}-root"))),
            reply_count: Some(counted),
            reply_count_exact: true,
            last_activity_ms: activity,
            held_name: None,
            held_name_observed: false,
        };
        let mut records: Vec<ThreadRecord> = shapes
            .iter()
            .map(|(thread, at, _, counted)| record(thread, *counted, at + STEP))
            .collect();
        records.extend(
            outside
                .iter()
                .map(|(thread, _)| record(thread, 1, BASE + STEP)),
        );
        fx.offer(
            &fx.chan,
            Observation::Threads {
                threads: records,
                observed_ms: BASE + 101 * STEP,
            },
        );
        let hidden = Excluded {
            thread_ids: ["sys-short", "sys-unproven", "sys-long", "sys-outside"]
                .iter()
                .map(|thread| (*thread).to_owned())
                .collect(),
            root_message_ids: Default::default(),
        };

        let mut rows = page.clone();
        let synthesis = synthesise_flat(&fx.cache, &fx.chan, &mut rows, None, false, &hidden)
            .expect("a synthesis");
        assert_eq!(synthesis.long, 1, "the cap counted a hidden thread");
        assert_eq!(
            synthesis
                .incomplete
                .as_ref()
                .map(|doubt| doubt.why.as_str()),
            Some(
                "This server's copy may be missing replies: 1 thread here counts more \
                 replies than this server holds (1 of 5 read); 2 threads here have \
                 replies this server has not read in full; 1 thread rooted before \
                 this page have replies in it that this server has not read."
            )
        );
        assert!(
            rows.iter().any(|row| row.message.id.0 == "sys-long-root")
                && rows
                    .iter()
                    .filter(|row| {
                        row.message.id.0.starts_with("sys-long-r")
                            && row.message.id.0 != "sys-long-root"
                    })
                    .count()
                    == 20,
            "the rows weren't raw, cap and all"
        );
        assert_eq!(
            bounded_all_notice(synthesis.long),
            Some(
                "Some threads' replies are not in All: 1 thread here has more than 20 \
                 replies, and All brings the newest 20 of each; open a thread to \
                 read all of it."
                    .to_owned()
            )
        );

        // Catchup's empty set counts the whole file, as it always did.
        let mut rows = page;
        let whole = synthesise_flat(
            &fx.cache,
            &fx.chan,
            &mut rows,
            None,
            false,
            &Excluded::default(),
        )
        .expect("a synthesis");
        assert_eq!(whole.long, 2);
        assert_eq!(
            whole.incomplete.as_ref().map(|doubt| doubt.why.as_str()),
            Some(
                "This server's copy may be missing replies: 2 threads here count more \
                 replies than this server holds (2 of 10 read); 4 threads here have \
                 replies this server has not read in full; 2 threads rooted before \
                 this page have replies in it that this server has not read."
            )
        );
    }

    #[tokio::test]
    async fn a_thread_list_and_a_miss_describe_the_view_not_the_file() {
        // `#3470`: the list's unlisted sentence (a rootless record and a
        // partial root, each beside an ordinary control), then a channel
        // whose only thread is hidden. The classification comes from the
        // real code over store rows, never a set built by hand.
        use super::super::fixtures::{newest_proof, T0 as BASE};
        use super::super::tests::{threaded_root, STEP};
        use super::super::{Incoming, ListStart, Listing, Observation, Push};

        let dir = crate::testing::TempDir::new("sink-thread-list-excluded");
        let (state, _fake) = crate::testing::state();
        let clock = crate::testing::ManualClock::at(BASE + 1000 * STEP);
        let state = crate::testing::with_message_cache(state, dir.path(), clock).await;
        let cache = state.message_cache.cache().expect("installed");
        let read = ChannelId(crate::testing::READ_CHANNEL.to_owned());
        let write = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
        let key = crate::config::LEGACY_DISCORD_PROVIDER_KEY;
        let root = |channel: &ChannelId, thread: &str, at: i64| {
            let mut root = threaded_root(&format!("{thread}-root"), thread, thread, at, 1);
            root.channel_id = channel.clone();
            root
        };
        let offer = |channel: &ChannelId, observation: Observation| {
            let chan = ChanKey::new(key, channel.as_str());
            let stamp = cache.stamp(&chan);
            cache.offer(chan, stamp, observation);
            assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));
        };
        let listing = |rows: Vec<Message>, observed_ms: i64| {
            Observation::Listing(Listing {
                scope: Scope::Main,
                rows: rows
                    .into_iter()
                    .map(|row| Incoming::new(row, Scope::Main))
                    .collect(),
                observed_ms,
                proof: Some(newest_proof(ListStart::ScopeStart)),
            })
        };
        let record = |thread: &str, root: &str, activity: i64| ThreadRecord {
            thread_id: thread.to_owned(),
            root_id: Some(MessageId(root.to_owned())),
            reply_count: Some(1),
            reply_count_exact: true,
            last_activity_ms: activity,
            held_name: None,
            held_name_observed: false,
        };
        let ask = Ask::Timeline {
            view: TimelineView::Threads,
            thread: None,
            limit: 50,
        };
        let store = crate::store::fake::FakeStore::new();
        for (channel, threads) in [
            (&read, vec!["sys-whole", "sys-partial", "sys-ghost"]),
            (&write, vec!["sys-ghost", "sys-only"]),
        ] {
            for thread in threads {
                crate::store::StateStore::record_system_thread(
                    &store,
                    channel,
                    &crate::store::SystemThreadRecord {
                        thread_id: thread.to_owned(),
                        system: crate::system_threads::SystemThread {
                            kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                            source: crate::system_threads::SOURCE_TITLE.to_owned(),
                        },
                        week: Some("2026-12-21".to_owned()),
                        root_message_id: None,
                    },
                )
                .await
                .expect("record");
            }
        }
        let hidden = |channel: &ChannelId| {
            let store = &store;
            let channel = channel.clone();
            async move {
                crate::classification::Classification::load(store, &channel)
                    .await
                    .expect("load")
                    .excluded(false)
            }
        };

        offer(
            &read,
            listing(
                vec![
                    root(&read, "ord-whole", BASE),
                    root(&read, "sys-whole", BASE + STEP),
                ],
                BASE + 100 * STEP,
            ),
        );
        // Partial roots arrive as pushes, after the listing that would
        // have dropped what it didn't name.
        for thread in ["ord-partial", "sys-partial"] {
            offer(
                &read,
                Observation::Push {
                    push: Push::Upsert {
                        message: Box::new(Incoming::new(
                            root(&read, thread, BASE + 2 * STEP),
                            Scope::Main,
                        )),
                        update: false,
                        partial: true,
                    },
                    observed_ms: BASE + 101 * STEP,
                },
            );
        }
        offer(
            &read,
            Observation::Threads {
                threads: ["ord-whole", "sys-whole", "ord-partial", "sys-partial"]
                    .iter()
                    .map(|thread| record(thread, &format!("{thread}-root"), BASE + 3 * STEP))
                    .chain([
                        record("ord-ghost", "ord-missing", BASE + 3 * STEP),
                        record("sys-ghost", "sys-missing", BASE + 3 * STEP),
                    ])
                    .collect(),
                observed_ms: BASE + 102 * STEP,
            },
        );
        let set = hidden(&read).await;
        let list = state
            .message_cache
            .stale_timeline(&read, &ask, &set)
            .await
            .expect("a list");
        assert!(list.has_threads);
        assert_eq!(
            list.threads
                .iter()
                .map(|thread| thread.id.as_str())
                .collect::<Vec<_>>(),
            ["ord-whole"],
            "a hidden summary stood in a list with no cursor to page past it"
        );
        assert_eq!(
            list.incomplete.as_ref().map(|doubt| doubt.why.as_str()),
            Some("This server's copy may be missing threads: 2 threads it cannot list yet."),
            "a hidden rootless record or partial root joined the count"
        );
        let whole = state
            .message_cache
            .stale_timeline(&read, &ask, &Excluded::default())
            .await
            .expect("a list");
        assert_eq!(
            whole.incomplete.as_ref().map(|doubt| doubt.why.as_str()),
            Some("This server's copy may be missing threads: 4 threads it cannot list yet.")
        );

        // Main listed, one hidden record and nothing listable: this view's
        // thread list is proven empty rather than still coming.
        let mut plain = root(&write, "plain", BASE);
        plain.thread = None;
        offer(&write, listing(vec![plain], BASE + 100 * STEP));
        offer(
            &write,
            Observation::Threads {
                threads: vec![record("sys-ghost", "sys-missing", BASE + STEP)],
                observed_ms: BASE + 101 * STEP,
            },
        );
        let Some(MissAnswer::Miss(miss)) = state
            .message_cache
            .miss_timeline(&write, &ask, &hidden(&write).await)
            .await
        else {
            panic!("a miss");
        };
        assert!(!miss.has_threads);
        assert!(miss.threads_empty_proven, "more was said to be coming");
        assert_eq!(miss.incomplete, None);
        let Some(MissAnswer::Miss(whole)) = state
            .message_cache
            .miss_timeline(&write, &ask, &Excluded::default())
            .await
        else {
            panic!("a miss");
        };
        assert!(whole.has_threads && !whole.threads_empty_proven);
        assert!(whole.incomplete.is_some());

        // The same hidden thread, whole: this view's list is empty, and
        // the miss proves it rather than saying more is coming.
        offer(
            &write,
            listing(
                vec![root(&write, "sys-only", BASE + STEP)],
                BASE + 102 * STEP,
            ),
        );
        offer(
            &write,
            Observation::Threads {
                threads: vec![record("sys-only", "sys-only-root", BASE + 2 * STEP)],
                observed_ms: BASE + 102 * STEP,
            },
        );
        assert!(
            state
                .message_cache
                .stale_timeline(&write, &ask, &hidden(&write).await)
                .await
                .is_none(),
            "a hidden list answered as a list"
        );
        let Some(MissAnswer::Miss(miss)) = state
            .message_cache
            .miss_timeline(&write, &ask, &hidden(&write).await)
            .await
        else {
            panic!("a miss");
        };
        assert!(!miss.has_threads && miss.threads_empty_proven);
        assert_eq!(miss.incomplete, None);
    }

    #[tokio::test]
    async fn a_forum_name_classes_without_a_store_and_a_hidden_thread_cant_fill_the_list() {
        // `#3470`, two of the cold review's findings in one channel. A forum
        // weekly thread is the newest thread, its root's text is ordinary,
        // and no store stands behind anything: the copy's held name is the
        // only evidence, and layout and the thread list have to agree with
        // the timeline about it. Asking for one thread then has to answer
        // with the ordinary one under it, saying more remain, rather than
        // emptying itself with no way back.
        use super::super::fixtures::T0 as BASE;
        use super::super::tests::{threaded_root, STEP};
        use crate::classification::Classification;
        use crate::store::disabled::DisabledStore;
        use crate::threads::{ThreadSummary, TimelinePage as Page, TimelineRequest};

        let dir = crate::testing::TempDir::new("sink-forum-no-store");
        let (state, _fake) = crate::testing::state();
        let clock = crate::testing::ManualClock::at(BASE + 1000 * STEP);
        let state = crate::testing::with_message_cache(state, dir.path(), clock).await;
        let cache = state.message_cache.cache().expect("installed");
        let read = ChannelId(crate::testing::READ_CHANNEL.to_owned());
        let chan = ChanKey::new(crate::config::LEGACY_DISCORD_PROVIDER_KEY, read.as_str());
        let fixed = crate::system_threads::glossary_definition_title("2026-12-21");
        let root = |thread: &str, content: &str, at: i64| {
            let mut root = threaded_root(&format!("{thread}-root"), thread, content, at, 2);
            root.channel_id = read.clone();
            root
        };
        let summary = |id: &str, title: &str, root: Message, activity: i64| ThreadSummary {
            class: None,
            system: None,
            hue: None,
            id: id.to_owned(),
            root: Some(root),
            title: title.to_owned(),
            reply_count: Some(2),
            reply_count_exact: false,
            updated_at: crate::clock::iso_from_ms(activity),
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
        };
        let page = Page {
            threads: vec![
                summary(
                    "older",
                    "older work",
                    root("older", "older work", BASE),
                    BASE + STEP,
                ),
                summary(
                    "ordinary",
                    "ordinary work",
                    root("ordinary", "ordinary work", BASE + STEP),
                    BASE + 2 * STEP,
                ),
                summary(
                    "forum",
                    &fixed,
                    root(
                        "forum",
                        "Definition requests for this week go here.",
                        BASE + 2 * STEP,
                    ),
                    BASE + 3 * STEP,
                ),
            ],
            ..Page::default()
        };
        let request = TimelineRequest {
            view: TimelineView::Threads,
            ..TimelineRequest::default()
        };
        let offer = |observation: Observation| {
            let stamp = cache.stamp(&chan);
            cache.offer(chan.clone(), stamp, observation);
            assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));
        };
        for observation in super::super::observe::timeline(
            Shape::DiscordNative,
            &request,
            super::super::observe::TimelineRead::Newest,
            &page,
            BASE + 100 * STEP,
        ) {
            offer(observation);
        }
        // The exchange itself, so layout has replies to leave out and not
        // only a root.
        let mut answer =
            super::super::fixtures::reply("forum-answer", "forum", "a definition", BASE + 3 * STEP);
        answer.channel_id = read.clone();
        answer.thread.as_mut().expect("thread").root_message_id =
            Some(MessageId("forum-root".to_owned()));
        offer(Observation::Rows {
            rows: vec![super::super::Incoming::new(
                answer.clone(),
                Scope::Thread("forum".to_owned()),
            )],
            scope: Some(Scope::Thread("forum".to_owned())),
            observed_ms: BASE + 101 * STEP,
        });

        // No store, and nothing but the copy: the evidence a resolver reads.
        let evidence = state
            .message_cache
            .classification_evidence(&read, &[])
            .await;
        assert_eq!(
            evidence
                .held_names
                .iter()
                .map(|held| (
                    held.summary.id.as_str(),
                    held.summary.title.as_str(),
                    held.root_id.as_ref().map(MessageId::as_str)
                ))
                .collect::<Vec<_>>(),
            [("forum", fixed.as_str(), Some("forum-root"))],
            "an ordinary derived title travelled, or the forum name didn't"
        );
        let mut view = Classification::load(&DisabledStore, &read)
            .await
            .expect("no store is a settled answer");
        view.observe_thread_roots(&DisabledStore, &evidence.joins, true)
            .await
            .expect("joins");
        view.observe_summaries(
            &DisabledStore,
            &evidence
                .held_names
                .iter()
                .map(|held| held.summary.clone())
                .collect::<Vec<_>>(),
            true,
        )
        .await
        .expect("held names");
        view.observe_messages(&DisabledStore, &evidence.candidates, true)
            .await
            .expect("candidates");
        assert!(view.is_system("forum"), "the forum name didn't class it");
        assert!(view.is_system_message(&answer));
        // The targeted lookups agree, for a surface holding one frame.
        assert_eq!(
            state
                .message_cache
                .held_name_summary(&read, "forum")
                .await
                .expect("a held name")
                .summary
                .root
                .expect("the copy holds the root whole")
                .id
                .as_str(),
            "forum-root"
        );
        assert!(state
            .message_cache
            .held_name_summary(&read, "ordinary")
            .await
            .is_none());
        assert_eq!(
            state
                .message_cache
                .thread_record_by_root(&read, &MessageId("forum-root".to_owned()))
                .await
                .expect("a record")
                .thread_id,
            "forum"
        );

        let list = |limit: usize, excluded: Excluded| {
            let ask = Ask::Timeline {
                view: TimelineView::Threads,
                thread: None,
                limit,
            };
            let state = &state;
            let read = &read;
            async move {
                state
                    .message_cache
                    .stale_timeline(read, &ask, &excluded)
                    .await
            }
        };
        let one = list(1, view.excluded(false))
            .await
            .expect("a list, not an empty answer");
        assert_eq!(
            one.threads
                .iter()
                .map(|thread| thread.id.as_str())
                .collect::<Vec<_>>(),
            ["ordinary"],
            "the hidden newest thread filled the limit"
        );
        assert!(
            one.has_threads && one.has_more,
            "more remain, and it says so"
        );
        let both = list(2, view.excluded(false)).await.expect("a list");
        assert_eq!(
            both.threads
                .iter()
                .map(|thread| thread.id.as_str())
                .collect::<Vec<_>>(),
            ["older", "ordinary"]
        );
        assert!(!both.has_more, "nothing listable remains past these");
        let shown = list(1, view.excluded(true)).await.expect("a list");
        assert_eq!(shown.threads[0].id, "forum");
        assert_eq!(
            shown.threads[0].title, fixed,
            "the copy titled a forum thread from its first message again"
        );
        assert!(shown.has_more);

        // Layout agrees with the list, in both states, replies included.
        for (excluded, total) in [(view.excluded(false), 2), (view.excluded(true), 4)] {
            let Some(super::super::LayoutAnswer::Read(layout)) = state
                .message_cache
                .channel_layout(&read, TimelineView::Flat, None, 10, excluded)
                .await
            else {
                panic!("a layout");
            };
            assert_eq!(
                layout.total,
                total,
                "{:?}",
                layout
                    .rows
                    .iter()
                    .map(|r| r.message.id.as_str())
                    .collect::<Vec<_>>()
            );
            assert_eq!(layout.rows.len() as u64, total);
        }

        // The owner joining it surfaces the thread the name classed, with
        // no store to remember it in.
        assert!(view
            .surface_thread(&DisabledStore, "forum", true)
            .await
            .expect("surface"));
        let joined = list(1, view.excluded(false)).await.expect("a list");
        assert_eq!(joined.threads[0].id, "forum");

        // A threaded live frame reaches the same name while the thread's
        // scope is in doubt (`#3468`). `thread_record` correctly refuses
        // that scope, so the lookup that waited for a record never ran
        // and an unstamped forum root or reply went out as ordinary work,
        // where a replay resolving the whole view hid both. The root's
        // text isn't the title and neither copy carries a stamp, which
        // leaves the kept name as the only evidence either frame has.
        cache.block_scope(&chan, &Scope::Thread("forum".to_owned()));
        assert!(
            state
                .message_cache
                .thread_record(&read, "forum")
                .await
                .is_none(),
            "the serving read unblocked the doubted thread"
        );
        for frame in [
            root(
                "forum",
                "Definition requests for this week go here.",
                BASE + 2 * STEP,
            ),
            answer,
        ] {
            assert!(frame.system.is_none());
            let live = crate::ops::classification_for_hub_message(
                &state,
                &read,
                &frame,
                crate::ops::Writes::Memory,
                true,
            )
            .await
            .expect("a live frame classes");
            assert!(
                live.is_system("forum") && live.is_system_message(&frame),
                "an unstamped {} in a doubted forum thread stayed ordinary",
                frame.id
            );
        }
        cache.unblock(&chan, Some(&Scope::Thread("forum".to_owned())));

        // The checked read keeps the refusal the quiet one folds into
        // empty evidence (`#3468`), in search's own words, so a search
        // can't run on evidence nobody read once the gate opens again.
        use super::super::search::SearchRefusal;
        assert_eq!(
            state
                .message_cache
                .try_classification_evidence(&ChannelId("nowhere".to_owned()), &[])
                .await
                .err(),
            Some(SearchRefusal::NotRouted)
        );
        cache.block_channel(&chan);
        assert_eq!(
            state
                .message_cache
                .try_classification_evidence(&read, &[])
                .await
                .err(),
            Some(SearchRefusal::Blocked),
            "a copy in doubt answered as a copy with nothing to class"
        );
        assert_eq!(
            state
                .message_cache
                .classification_evidence(&read, &[])
                .await,
            ClassificationEvidence::default(),
            "the quiet form stopped leaving a surface its rows in hand"
        );
        cache.unblock(&chan, None);
        assert_eq!(
            state
                .message_cache
                .try_classification_evidence(&read, &[])
                .await
                .expect("the copy answers again")
                .held_names
                .len(),
            1
        );
    }

    #[test]
    fn an_around_answer_names_the_neighbours_it_hasnt_proven_whole() {
        // `#3470`: around keeps a partial neighbour where other reads drop
        // one, and the caller mustn't teach a classification from a snippet.
        let row = |id: &str, partial: bool| super::super::CachedMessage {
            message: super::super::fixtures::message(id, "ann", "text", 1_000),
            created_ms: 1_000,
            observed_ms: 2_000,
            content_partial: partial,
            vouched_ms: None,
        };
        let proof = super::super::around::Around {
            older_from: 0,
            newer_to: 1,
            more_below: false,
            more_above: true,
            listed_ms: Some(2_000),
        };
        let held = held_answer(
            vec![
                row("snippet", true),
                row("target", false),
                row("whole", false),
            ],
            &proof,
            true,
            Vec::new(),
        );
        assert_eq!(held.partial, [MessageId("snippet".to_owned())]);
        assert_eq!(held.messages.len(), 3, "the row itself still stands");
        assert!(HeldAround::unheld().partial.is_empty());
    }

    #[test]
    fn a_sink_that_is_off_begins_no_fill_under_any_grant() {
        let sink = Sink::off();
        let channel = ChannelId("1000000000000000001".to_owned());
        for kind in ServerFill::ALL {
            assert!(
                sink.begin(&FillGrant::server(kind), &channel).is_none(),
                "{kind:?}"
            );
        }
    }

    fn open(dir: &crate::testing::TempDir) -> Arc<MessageCache> {
        Arc::new(
            MessageCache::open(CacheOptions::new(
                dir.path().join("private").join("cache.sqlite3"),
            ))
            .expect("a cache opens"),
        )
    }

    const WAIT: Duration = Duration::from_secs(20);

    fn search_held(
        sink: &Sink,
        channel: &ChannelId,
    ) -> Result<super::super::search::ChannelSearch, super::super::search::SearchRefusal> {
        let query = crate::search_query::parse("held");
        let day_start = |_: crate::search_query::Day| i64::MIN;
        let pinned_ids = std::collections::HashSet::new();
        let manual_labels = std::collections::HashMap::new();
        sink.search(
            channel,
            &super::super::search::SearchAsk {
                query: &query,
                from_ms: i64::MIN,
                below_ms: i64::MAX,
                limit: 5,
                budget: 100,
                day_start_ms: &day_start,
                pinned_ids: &pinned_ids,
                manual_labels: &manual_labels,
                excluded: &Excluded::default(),
                transcripts: &Excluded::default(),
            },
        )
    }

    /// `#3462`: the glossary's batch tells a closed cache from an open
    /// one that holds nothing, at the query rather than ahead of the
    /// snapshot. Only the first keeps a configured channel's sources
    /// linked; an unrouted channel under an open cache dangles them.
    #[tokio::test]
    async fn held_whole_ids_tells_no_cache_from_an_empty_one() {
        let sink = Sink::off();
        let channel = ChannelId("1000000000000000001".to_owned());
        let ids = ["whole".to_owned()];
        assert_eq!(sink.held_whole_ids(&channel, &ids).await, None);
        let dir = crate::testing::TempDir::new("sink-held-whole");
        sink.install(open(&dir));
        assert_eq!(
            sink.held_whole_ids(&channel, &ids).await,
            Some(HashSet::new()),
            "an open cache that doesn't route the channel still answered"
        );
        assert_eq!(
            sink.held_whole_ids(&channel, &[]).await,
            Some(HashSet::new())
        );
    }

    #[tokio::test]
    async fn nothing_reaches_the_cache_until_the_sink_is_armed() {
        let dir = crate::testing::TempDir::new("sink-armed");
        let (state, _fake) = crate::testing::state();
        let sink = Sink::off();
        let cache = open(&dir);
        sink.install(Arc::clone(&cache));
        sink.set_routes(&state.all_channels(), &state.providers, &state.config);
        let read = ChannelId(crate::testing::READ_CHANNEL.to_owned());
        let chan = ChanKey::new(crate::config::LEGACY_DISCORD_PROVIDER_KEY, read.as_str());

        // Unarmed: no snapshot reached the cache, so it serves nothing and the sink fills nothing
        // but deletions.
        assert!(!sink.is_armed());
        assert!(!sink
            .begin_foreground(Caller::Write, &read)
            .expect("a fill of deletions alone")
            .writes_rows());
        assert!(cache.barrier_blocking(Duration::from_secs(10)));
        assert_eq!(cache.applied_seq(), 0, "no sweep was queued");
        assert_eq!(cache.newest(&chan, &Scope::Main, 5), Read::Blocked);

        sink.arm();
        assert!(cache.barrier_blocking(Duration::from_secs(10)));
        assert_eq!(
            cache.newest(&chan, &Scope::Main, 5),
            Read::Served(Vec::new())
        );
        assert!(sink.identities_verified(WAIT).await);
        let fill = sink
            .begin_foreground(Caller::Write, &read)
            .expect("an armed sink fills");
        assert!(fill.writes_rows());
        assert_eq!(fill.chan(), &chan);
        assert_eq!(fill.grant().label(), "refresher");
        // A read-scope foreground read fills under the refresher grant
        // too (`#2846`); the test credential mints none.
        assert!(
            sink.begin_foreground(Caller::Read, &read).is_some(),
            "read scope fills"
        );
        assert!(
            sink.begin_foreground(crate::auth::Scope::TestRead, &read)
                .is_none(),
            "test scope fills nothing"
        );
        assert!(
            sink.begin_foreground(Caller::Write, &ChannelId("999".to_owned()))
                .is_none(),
            "a channel the server does not answer for"
        );
    }

    #[tokio::test]
    async fn a_deletions_only_fill_before_arming_marks_nothing_but_after_arming_it_does() {
        // `#1533 vibe-talk-record-completeness`: the 13:00 ET drop after the deploy restart
        // was `fill_writes_no_rows` from the startup window — a read before arming saw rows
        // it could not write. That window's reads are re-read by the arming verification and
        // the relist, so marking every channel on every restart is a self-inflicted stale
        // flag. After arming, the same fill is a real loss and still marks.
        let dir = crate::testing::TempDir::new("sink-startup-mark");
        let (state, _fake) = crate::testing::state();
        let sink = Sink::off();
        let cache = open(&dir);
        sink.install(Arc::clone(&cache));
        sink.set_routes(&state.all_channels(), &state.providers, &state.config);
        let read = ChannelId(crate::testing::READ_CHANNEL.to_owned());
        let chan = ChanKey::new(crate::config::LEGACY_DISCORD_PROVIDER_KEY, read.as_str());
        let message = big_message(&read, 1, "startup window");
        let live = |kind, message: &Message| LiveMessage {
            event_id: message.id.as_str().to_owned(),
            kind,
            historical: false,
            message: message.clone(),
            self_posted: false,
            client_key: None,
        };

        let fill = sink
            .begin_foreground(Caller::Write, &read)
            .expect("a fill of deletions alone");
        assert!(!fill.writes_rows());
        fill.offer_push(&live(crate::live::LiveKind::Create, &message));
        assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));
        assert!(
            !cache.is_suspect(&chan),
            "the startup window marked the channel"
        );
        assert_eq!(cache.last_drop_reason(&chan), None);

        sink.arm();
        assert!(sink.identities_verified(WAIT).await);
        sink.reverify();
        let fill = sink
            .begin_foreground(Caller::Write, &read)
            .expect("a fill of deletions alone");
        assert!(!fill.writes_rows(), "reverified provider still fills");
        fill.offer_push(&live(crate::live::LiveKind::Create, &message));
        assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));
        // The channel holds no rows yet, so `is_suspect` (which judges held rows) says
        // nothing; the drop record itself is the mark.
        assert_eq!(
            cache.last_drop_reason(&chan),
            Some("fill_writes_no_rows"),
            "an armed loss no longer marks"
        );
    }

    /// 2026-08-18T12:00:00Z.
    const T: i64 = 1_787_054_400_000;

    fn big_message(channel: &ChannelId, n: i64, body: &str) -> Message {
        let at = T + n * 1_000;
        Message {
            system: None,
            edited_timestamp: None,
            mentions: Vec::new(),
            upstream_url: None,
            upstream_app_url: None,
            op_key: None,
            observed_ms: None,
            thread: None,
            id: crate::model::MessageId::at_time_ms(at),
            channel_id: channel.clone(),
            author: "Ada".to_owned(),
            author_id: crate::model::UserId("7".to_owned()),
            author_is_bot: false,
            timestamp: crate::clock::iso_from_ms(at),
            spoken_time: String::new(),
            reply_to: None,
            content: body.to_owned(),
            spoken_content: String::new(),
            content_html: String::new(),
            noise: false,
            bridge_warning: false,
            labels: Vec::new(),
            plain_labels: Vec::new(),
            manual_labels: Vec::new(),
            reactions: None,
            heading: None,
            sent_refs: Vec::new(),
            sent_vestigial: false,
        }
    }

    #[tokio::test]
    async fn a_publish_with_a_full_queue_never_waits_it_drops_the_offer_and_marks_the_channel_suspect(
    ) {
        let dir = crate::testing::TempDir::new("sink-full-queue");
        let (state, _fake) = crate::testing::state();
        let clock = crate::testing::ManualClock::at(T + 60 * 60 * 1_000);
        let state = crate::testing::with_message_cache(state, dir.path(), clock).await;
        let cache = state.message_cache.cache().expect("installed");
        assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));
        let channel = ChannelId(crate::testing::READ_CHANNEL.to_owned());
        let chan = ChanKey::new(crate::config::LEGACY_DISCORD_PROVIDER_KEY, channel.as_str());

        // The writer stands still, so nothing leaves the queue, and every publish offers a few
        // megabytes: the queue's byte budget runs out after a handful.
        let resume = cache.pause_writer();
        let body = "x".repeat(3 * 1024 * 1024);
        let mut published = 0;
        while cache.last_drop_ms(&chan).is_none() {
            assert!(published < 40, "the hub never offered the cache anything");
            let started = std::time::Instant::now();
            state
                .live
                .publish(&channel, big_message(&channel, published, &body));
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "a publish waited on the cache"
            );
            published += 1;
        }
        assert!(published > 1, "some offers fitted before one was dropped");
        let stats = cache.stats();
        assert_eq!(
            stats.ops_dropped, 1,
            "the offer that did not fit was dropped"
        );
        // The publish itself went on: every message is in the channel's feed.
        assert_eq!(
            state.live.subscribe(&channel, None).replay.len(),
            usize::try_from(published).expect("small")
        );

        drop(resume);
        assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));
        assert_eq!(
            cache.counts().served().expect("counts").messages,
            u64::try_from(published - 1).expect("small"),
            "everything queued was applied, and the dropped offer was not"
        );
    }

    /// `#2870 vibe-talk-mention-people-read`: silent mentioned people, bots,
    /// no other channel, no reader-owned account, and no provider call.
    #[tokio::test]
    async fn mention_people_lists_the_silent_from_the_cache_alone() {
        let dir = crate::testing::TempDir::new("sink-mention-people");
        let (state, fake) = crate::testing::state();
        let clock = crate::testing::ManualClock::at(T + 60 * 60 * 1_000);
        let state = crate::testing::with_message_cache(state, dir.path(), clock).await;
        let cache = state.message_cache.cache().expect("installed");
        let read = ChannelId(crate::testing::READ_CHANNEL.to_owned());
        let write = ChannelId(crate::testing::WRITE_CHANNEL.to_owned());
        let person = |channel: &ChannelId, n: i64, id: &str, name: &str, bot: bool| {
            let mut message = big_message(channel, n, "words");
            message.author_id = crate::model::UserId(id.to_owned());
            message.author = name.to_owned();
            message.author_is_bot = bot;
            message
        };
        let mut ada = person(&read, 1, "111", "Ada Lovelace", false);
        ada.mentions = vec![
            crate::model::MentionName {
                id: "333".to_owned(),
                name: "Cy Silent".to_owned(),
            },
            crate::model::MentionName {
                id: "111".to_owned(),
                name: "Ada Lovelace".to_owned(),
            },
        ];
        let mut dee = person(&write, 2, "444", "Dee Elsewhere", false);
        dee.mentions = vec![crate::model::MentionName {
            id: "555".to_owned(),
            name: "Eve Elsewhere".to_owned(),
        }];
        for (channel, messages) in [
            (
                &read,
                vec![
                    ada,
                    person(&read, 3, "222", "Bo", true),
                    person(&read, 4, "999", "Owner", false),
                ],
            ),
            (&write, vec![dee]),
        ] {
            let fill = state
                .message_cache
                .begin_foreground(crate::auth::Scope::Write, channel)
                .expect("fill");
            fill.offer_timeline(
                &TimelineRequest::default(),
                TimelineRead::Newest,
                &TimelinePage {
                    messages,
                    has_more: false,
                    ..TimelinePage::default()
                },
            );
        }
        assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));
        let before = fake.fetch_count();
        let excluded: std::collections::HashSet<String> = ["999".to_owned()].into();
        let people = state
            .message_cache
            .mention_people(&read, &excluded)
            .expect("people");
        assert_eq!(fake.fetch_count(), before, "the read spent a provider call");
        assert_eq!(
            people
                .iter()
                .map(|p| (p.id.as_str(), p.name.as_str(), p.bot))
                .collect::<Vec<_>>(),
            [
                ("222", "Bo", true),
                ("111", "Ada Lovelace", false),
                ("333", "Cy Silent", false)
            ],
            "silent once, speaker once, bot marked, no other channel, no owner"
        );
        assert_eq!(people[2].last_active_ms, T + 1_000);
    }

    /// `#2962 vibe-talk-restart-reprove-serve-stale`: a verified start with rows,
    /// then a restart whose identity asks keep failing: the fingerprint recorded at
    /// the first verification lets the new sink serve dated answers while
    /// re-proving runs, search serves labelled (`#3204`), fills stay deletions-only, and the
    /// report names the stale serve. Once identity answers, verification lands and
    /// the stale serve ends.
    #[tokio::test]
    async fn a_restart_with_the_same_credential_serves_dated_while_reproving() {
        let dir = crate::testing::TempDir::new("sink-stale-serve");
        let (state, fake) = crate::testing::state();
        let clock = crate::testing::ManualClock::at(T + 60 * 60 * 1_000);
        let state = crate::testing::with_message_cache(state, dir.path(), clock).await;
        let cache = state.message_cache.cache().expect("installed");
        let channel = ChannelId(crate::testing::READ_CHANNEL.to_owned());
        let key = crate::config::LEGACY_DISCORD_PROVIDER_KEY;
        {
            let fill = state
                .message_cache
                .begin_foreground(crate::auth::Scope::Write, &channel)
                .expect("a fill begins");
            let page = TimelinePage {
                messages: (1..=3).map(|n| big_message(&channel, n, "held")).collect(),
                has_more: false,
                ..TimelinePage::default()
            };
            fill.offer_timeline(&TimelineRequest::default(), TimelineRead::Newest, &page);
        }
        assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));
        let recorded = cache
            .account(key)
            .served()
            .flatten()
            .expect("recorded")
            .credential_fingerprint
            .expect("the first verification recorded a fingerprint");

        // Restart: a fresh sink on the same file, identity unanswered (transport).
        for _ in 0..8 {
            fake.fail_identity_once(ChatError::Transport("down".to_owned()));
        }
        let sink = Sink::off();
        sink.install(Arc::clone(&cache));
        sink.set_routes(&state.all_channels(), &state.providers, &state.config);
        sink.arm();
        assert_eq!(sink.verification(key), Verification::Unverified);
        assert!(
            sink.may_serve_stale(key),
            "the matching fingerprint did not open the stale serve"
        );
        let ask = Ask::Timeline {
            view: TimelineView::Main,
            thread: None,
            limit: 50,
        };
        let stale = sink
            .stale_timeline(&channel, &ask, &Excluded::default())
            .await
            .expect("dated rows during re-proving");
        assert_eq!(stale.messages.len(), 3, "the held rows were not served");
        assert!(stale.checked_ms.is_some(), "the stale answer was not dated");
        // Search serves under the same stale predicate, labelled.
        let query = crate::search_query::parse("held");
        let day_start = |_: crate::search_query::Day| i64::MIN;
        let pinned_ids = std::collections::HashSet::new();
        let manual_labels = std::collections::HashMap::new();
        let searched = sink
            .search(
                &channel,
                &super::super::search::SearchAsk {
                    query: &query,
                    from_ms: i64::MIN,
                    below_ms: i64::MAX,
                    limit: 5,
                    budget: 100,
                    day_start_ms: &day_start,
                    pinned_ids: &pinned_ids,
                    manual_labels: &manual_labels,
                    excluded: &Excluded::default(),
                    transcripts: &Excluded::default(),
                },
            )
            .expect("search serves while re-proving");
        assert_eq!(searched.outcome.hits.len(), 3, "{searched:?}");
        assert!(searched.stale_serve, "the stale serve was not labelled");
        // Fills stay deletions-only, and a deletion still lands.
        let fill = sink
            .begin_foreground(Caller::Write, &channel)
            .expect("a fill of deletions alone");
        assert!(!fill.writes_rows(), "the stale serve widened fills");
        fill.offer_push(&LiveMessage {
            event_id: "del".to_owned(),
            kind: crate::live::LiveKind::Delete,
            historical: false,
            message: big_message(&channel, 2, "held"),
            self_posted: false,
            client_key: None,
        });
        assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));
        let stale = sink
            .stale_timeline(&channel, &ask, &Excluded::default())
            .await
            .expect("still serving");
        assert_eq!(
            stale.messages.len(),
            2,
            "the deletion did not land behind the answer"
        );
        // Diagnostics name the stale serve, and nothing else changes.
        let report = sink.report().await.expect("report");
        assert!(
            report.providers[0].serve_stale,
            "diagnostics hid the stale serve"
        );
        assert_eq!(report.providers[0].verification, "unverified");

        // Identity answers: verification lands, the stale serve ends, and the
        // fingerprint on file is the one recorded before (same material, same salt).
        let mut verified = false;
        for _ in 0..20 {
            if sink.identities_verified(Duration::from_secs(2)).await {
                verified = true;
                break;
            }
            sink.reverify();
        }
        assert!(verified, "identity never answered");
        assert_eq!(sink.verification(key), Verification::Verified);
        assert!(!sink.may_serve_stale(key));
        assert!(!sink.report().await.expect("report").providers[0].serve_stale);
        assert_eq!(
            cache
                .account(key)
                .served()
                .flatten()
                .expect("recorded")
                .credential_fingerprint
                .as_deref(),
            Some(recorded.as_str()),
            "the recorded fingerprint moved under the same credential"
        );
    }

    /// `#2962 vibe-talk-restart-reprove-serve-stale`: a rotated credential (same
    /// account, new material) opens no stale serve; after it verifies, the record
    /// carries the new fingerprint.
    #[tokio::test]
    async fn a_rotated_credential_serves_nothing_until_it_verifies() {
        let dir = crate::testing::TempDir::new("sink-stale-rotated");
        let (state, fake) = crate::testing::state();
        let clock = crate::testing::ManualClock::at(T + 60 * 60 * 1_000);
        let state = crate::testing::with_message_cache(state, dir.path(), clock).await;
        let cache = state.message_cache.cache().expect("installed");
        let channel = ChannelId(crate::testing::READ_CHANNEL.to_owned());
        let key = crate::config::LEGACY_DISCORD_PROVIDER_KEY;
        state
            .live
            .publish(&channel, big_message(&channel, 1, "held"));
        assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));
        let before = cache
            .account(key)
            .served()
            .flatten()
            .expect("recorded")
            .credential_fingerprint
            .expect("recorded");

        fake.set_credential_material("rotated-token");
        for _ in 0..8 {
            fake.fail_identity_once(ChatError::Transport("down".to_owned()));
        }
        let sink = Sink::off();
        sink.install(Arc::clone(&cache));
        sink.set_routes(&state.all_channels(), &state.providers, &state.config);
        sink.arm();
        assert!(
            !sink.may_serve_stale(key),
            "a rotated credential opened the stale serve"
        );
        let ask = Ask::Timeline {
            view: TimelineView::Main,
            thread: None,
            limit: 50,
        };
        assert!(sink
            .stale_timeline(&channel, &ask, &Excluded::default())
            .await
            .is_none());

        // Each fresh round spends one queued failure at once; loop rounds until
        // identity answers through.
        let mut verified = false;
        for _ in 0..20 {
            if sink.identities_verified(Duration::from_secs(2)).await {
                verified = true;
                break;
            }
            sink.reverify();
        }
        assert!(verified, "the rotated credential never verified");
        let after = cache
            .account(key)
            .served()
            .flatten()
            .expect("recorded")
            .credential_fingerprint
            .expect("re-recorded");
        assert_ne!(after, before, "the rotation was not re-recorded");
    }

    /// `#2962 vibe-talk-restart-reprove-serve-stale`: another account's credential
    /// serves nothing stale, and its identity answer quarantines at once.
    #[tokio::test]
    async fn another_accounts_credential_quarantines_without_a_stale_serve() {
        let dir = crate::testing::TempDir::new("sink-stale-mismatch");
        let (state, fake) = crate::testing::state();
        let clock = crate::testing::ManualClock::at(T + 60 * 60 * 1_000);
        let state = crate::testing::with_message_cache(state, dir.path(), clock).await;
        let cache = state.message_cache.cache().expect("installed");
        let channel = ChannelId(crate::testing::READ_CHANNEL.to_owned());
        let key = crate::config::LEGACY_DISCORD_PROVIDER_KEY;
        state
            .live
            .publish(&channel, big_message(&channel, 1, "held"));
        assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));

        fake.set_identity_id("3000000000000000002");
        fake.set_credential_material("another-accounts-token");
        let sink = Sink::off();
        sink.install(Arc::clone(&cache));
        sink.set_routes(&state.all_channels(), &state.providers, &state.config);
        sink.arm();
        assert!(!sink.may_serve_stale(key));
        // The identity answer lands: quarantine, nothing served, nothing erased.
        let deadline = tokio::time::Instant::now() + WAIT;
        while sink.verification(key) != Verification::Mismatched {
            assert!(tokio::time::Instant::now() < deadline, "never quarantined");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let ask = Ask::Timeline {
            view: TimelineView::Main,
            thread: None,
            limit: 50,
        };
        assert!(sink
            .stale_timeline(&channel, &ask, &Excluded::default())
            .await
            .is_none());
        assert_eq!(
            cache.counts().served().expect("counts").messages,
            1,
            "the mismatch erased rows"
        );
        assert_eq!(
            search_held(&sink, &channel).expect_err("search refused"),
            super::super::search::SearchRefusal::AccountMismatch,
            "the stale door opened for a mismatch"
        );
    }

    /// `#2962 vibe-talk-restart-reprove-serve-stale`: a refused credential clears
    /// the recorded fingerprint, so the next start has no stale serve to open.
    #[tokio::test]
    async fn a_refused_credential_clears_the_recorded_fingerprint() {
        let dir = crate::testing::TempDir::new("sink-stale-refused");
        let (state, fake) = crate::testing::state();
        let clock = crate::testing::ManualClock::at(T + 60 * 60 * 1_000);
        let state = crate::testing::with_message_cache(state, dir.path(), clock).await;
        let cache = state.message_cache.cache().expect("installed");
        let key = crate::config::LEGACY_DISCORD_PROVIDER_KEY;
        assert!(cache
            .account(key)
            .served()
            .flatten()
            .expect("recorded")
            .credential_fingerprint
            .is_some());

        fake.revoke_token();
        state.message_cache.state.credential_refused(key, false);
        assert_eq!(
            state.message_cache.verification(key),
            Verification::Suspended
        );
        assert_eq!(
            search_held(
                &state.message_cache,
                &ChannelId(crate::testing::READ_CHANNEL.to_owned())
            )
            .expect_err("search refused"),
            super::super::search::SearchRefusal::Suspended,
            "the stale door opened for a suspended provider"
        );
        assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));
        assert_eq!(
            cache
                .account(key)
                .served()
                .flatten()
                .expect("recorded")
                .credential_fingerprint,
            None,
            "the refused credential kept its fingerprint"
        );

        // The next start: nothing to stale-serve with.
        let sink = Sink::off();
        sink.install(Arc::clone(&cache));
        sink.set_routes(&state.all_channels(), &state.providers, &state.config);
        sink.arm();
        assert!(!sink.may_serve_stale(key));
    }

    /// `#2962 vibe-talk-restart-reprove-serve-stale`: a fingerprint recorded for
    /// another account (a transplanted row) opens no stale serve here.
    #[tokio::test]
    async fn a_transplanted_fingerprint_opens_no_stale_serve() {
        let dir = crate::testing::TempDir::new("sink-stale-transplant");
        let (state, fake) = crate::testing::state();
        let clock = crate::testing::ManualClock::at(T + 60 * 60 * 1_000);
        let state = crate::testing::with_message_cache(state, dir.path(), clock).await;
        let cache = state.message_cache.cache().expect("installed");
        let key = crate::config::LEGACY_DISCORD_PROVIDER_KEY;
        // A fingerprint made for another account under the same material.
        let salt = [9u8; 32];
        let foreign = crate::chat::credential_fingerprint_hmac(
            &salt,
            key,
            "3000000000000000999",
            None,
            &[
                b"fake-discord-token",
                crate::config::DEFAULT_DISCORD_API_BASE.as_bytes(),
            ],
        );
        let foreign = format!(
            "v1:{}:{foreign}",
            salt.iter().map(|b| format!("{b:02x}")).collect::<String>()
        );
        cache.set_account(
            key,
            crate::discord::fake::FAKE_BOT_USER_ID,
            None,
            Some(&foreign),
        );
        assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));

        for _ in 0..8 {
            fake.fail_identity_once(ChatError::Transport("down".to_owned()));
        }
        let sink = Sink::off();
        sink.install(Arc::clone(&cache));
        sink.set_routes(&state.all_channels(), &state.providers, &state.config);
        sink.arm();
        assert!(
            !sink.may_serve_stale(key),
            "a transplanted fingerprint opened the stale serve"
        );
    }

    /// `#2962 vibe-talk-restart-reprove-serve-stale`: an erase during the stale
    /// serve ends it at once — the provider's erase by its epoch, the file's by
    /// its generation — and a fresh file serves nothing stale until its first
    /// verification records a fingerprint again.
    #[tokio::test]
    async fn an_erase_during_the_stale_serve_ends_it() {
        let dir = crate::testing::TempDir::new("sink-stale-erase");
        let (state, fake) = crate::testing::state();
        let clock = crate::testing::ManualClock::at(T + 60 * 60 * 1_000);
        let state = crate::testing::with_message_cache(state, dir.path(), clock).await;
        let cache = state.message_cache.cache().expect("installed");
        let channel = ChannelId(crate::testing::READ_CHANNEL.to_owned());
        let key = crate::config::LEGACY_DISCORD_PROVIDER_KEY;
        {
            let fill = state
                .message_cache
                .begin_foreground(crate::auth::Scope::Write, &channel)
                .expect("a fill begins");
            let page = TimelinePage {
                messages: (1..=3).map(|n| big_message(&channel, n, "held")).collect(),
                has_more: false,
                ..TimelinePage::default()
            };
            fill.offer_timeline(&TimelineRequest::default(), TimelineRead::Newest, &page);
        }
        assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));

        for _ in 0..8 {
            fake.fail_identity_once(ChatError::Transport("down".to_owned()));
        }
        let sink = Sink::off();
        sink.install(Arc::clone(&cache));
        sink.set_routes(&state.all_channels(), &state.providers, &state.config);
        sink.arm();
        assert!(sink.may_serve_stale(key), "the stale serve never opened");
        let ask = Ask::Timeline {
            view: TimelineView::Main,
            thread: None,
            limit: 50,
        };
        assert!(sink
            .stale_timeline(&channel, &ask, &Excluded::default())
            .await
            .is_some());

        cache.erase_provider(key);
        assert!(
            !sink.may_serve_stale(key),
            "the provider erase left the stale serve open"
        );
        assert!(sink
            .stale_timeline(&channel, &ask, &Excluded::default())
            .await
            .is_none());
        assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));

        // The whole file: generation moves, and the fresh file records nothing
        // until identity proves it again.
        cache.erase_file(true).expect("erase and reopen");
        sink.reverify();
        assert!(!sink.may_serve_stale(key));
        // Each fresh round spends one queued failure at once; loop rounds until
        // identity answers through.
        let mut verified = false;
        for _ in 0..20 {
            if sink.identities_verified(Duration::from_secs(2)).await {
                verified = true;
                break;
            }
            sink.reverify();
        }
        assert!(verified, "the fresh file never verified");
        assert!(
            cache
                .account(key)
                .served()
                .flatten()
                .expect("recorded")
                .credential_fingerprint
                .is_some(),
            "the fresh file's verification recorded no fingerprint"
        );
    }

    /// `#2962 vibe-talk-restart-reprove-serve-stale`: an ephemeral cache holds no
    /// recorded fingerprint from a prior process, so its start serves nothing
    /// stale: the fingerprint is recorded at its first verification, and a
    /// re-proving round after that may stale-serve on it within the process.
    #[tokio::test]
    async fn an_ephemeral_cache_stale_serves_only_after_its_first_verification() {
        let (state, fake) = crate::testing::state();
        let key = crate::config::LEGACY_DISCORD_PROVIDER_KEY;
        let channel = ChannelId(crate::testing::READ_CHANNEL.to_owned());
        let mut options = crate::cache::CacheOptions::memory();
        options.clock = crate::testing::ManualClock::at(T + 60 * 60 * 1_000);
        let cache = Arc::new(MessageCache::open(options).expect("memory cache"));
        assert!(cache.is_ephemeral());
        for _ in 0..8 {
            fake.fail_identity_once(ChatError::Transport("down".to_owned()));
        }
        let sink = Sink::off();
        sink.install(Arc::clone(&cache));
        sink.set_routes(&state.all_channels(), &state.providers, &state.config);
        sink.arm();
        // Armed now, the route snapshot reaches the writer.
        sink.set_routes(&state.all_channels(), &state.providers, &state.config);
        assert!(
            !sink.may_serve_stale(key),
            "a fresh ephemeral cache stale-served with nothing recorded"
        );
        let mut verified = false;
        for _ in 0..20 {
            if sink.identities_verified(Duration::from_secs(2)).await {
                verified = true;
                break;
            }
            sink.reverify();
        }
        assert!(verified, "the ephemeral cache never verified");
        assert!(
            cache
                .account(key)
                .served()
                .flatten()
                .expect("recorded")
                .credential_fingerprint
                .is_some(),
            "the ephemeral verification recorded no fingerprint"
        );
        // Rows held, then a fresh round with identity unanswered: the in-process
        // record opens the stale serve.
        {
            let fill = sink
                .begin_foreground(Caller::Write, &channel)
                .expect("a fill begins");
            let page = TimelinePage {
                messages: (1..=3).map(|n| big_message(&channel, n, "held")).collect(),
                has_more: false,
                ..TimelinePage::default()
            };
            assert!(fill.offer_timeline(&TimelineRequest::default(), TimelineRead::Newest, &page));
        }
        assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));
        assert_eq!(cache.counts().served().expect("counts").messages, 3);
        for _ in 0..8 {
            fake.fail_identity_once(ChatError::Transport("down".to_owned()));
        }
        sink.reverify();
        assert!(
            sink.may_serve_stale(key),
            "the in-process record did not open the stale serve"
        );
        let ask = Ask::Timeline {
            view: TimelineView::Main,
            thread: None,
            limit: 50,
        };
        let stale = sink
            .stale_timeline(&channel, &ask, &Excluded::default())
            .await
            .expect("dated rows");
        assert_eq!(stale.messages.len(), 3);
    }

    /// `#2847 held-gates-dated-answer`: while an erase of the channel is
    /// queued, a miss answers gated naming the erase — no rows, no
    /// metadata — and once the erase lands the miss answers as today.
    #[tokio::test]
    async fn a_pending_erase_gates_the_miss_answer() {
        let dir = crate::testing::TempDir::new("sink-erase-gate");
        let (state, _fake) = crate::testing::state();
        let clock = crate::testing::ManualClock::at(T + 60 * 60 * 1_000);
        let state = crate::testing::with_message_cache(state, dir.path(), clock).await;
        let cache = state.message_cache.cache().expect("installed");
        assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));
        let channel = ChannelId(crate::testing::READ_CHANNEL.to_owned());
        let chan = ChanKey::new(crate::config::LEGACY_DISCORD_PROVIDER_KEY, channel.as_str());
        let ask = Ask::Timeline {
            view: TimelineView::Main,
            thread: None,
            limit: 50,
        };

        // The writer stands still, so the erase stays queued: the scope is
        // blocked and the erase is pending.
        let resume = cache.pause_writer();
        cache.erase_channels(std::slice::from_ref(&chan));
        assert!(cache.erasing(&chan), "the erase is pending");
        assert_eq!(
            state
                .message_cache
                .miss_timeline(&channel, &ask, &Excluded::default())
                .await,
            Some(MissAnswer::Gated(GateReason::ErasePending)),
            "a pending erase gates the miss"
        );

        drop(resume);
        assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));
        assert!(!cache.erasing(&chan), "the erase landed");
        assert!(
            matches!(
                state
                    .message_cache
                    .miss_timeline(&channel, &ask, &Excluded::default())
                    .await,
                Some(MissAnswer::Miss(_))
            ),
            "after the erase the miss answers as today"
        );
    }

    /// `#2847 held-gates-dated-answer`: a text withheld as partial names
    /// its doubt on an otherwise proven page; the same page whole names
    /// none.
    #[test]
    fn a_withheld_partial_text_names_its_doubt() {
        use super::super::coverage::{Head, Interval, Source, SETTLE_MS};
        use super::super::fixtures::message;
        use super::super::shadow::View;

        const LISTED: i64 = T + 60 * 60 * 1_000;
        let head_ms = T + 11 * 60_000;
        let head = Head {
            head_ms,
            unsettled_from_ms: head_ms - SETTLE_MS,
            head_listed_ms: LISTED,
        };
        let view = View {
            head: Some(head),
            head_checked_ms: Some(LISTED),
            head_checked_from_ms: Some(T - 60 * 60 * 1_000),
            coverage: vec![Interval {
                t0_ms: T - 60 * 60 * 1_000,
                t1_ms: head.unsettled_from_ms,
                listed_ms: LISTED,
                full_ms: Some(LISTED),
                complete: true,
                source: Source::Read,
            }],
            rows: (0..12)
                .map(|n| super::super::CachedMessage {
                    message: message(
                        &format!("m{n}"),
                        "ada",
                        &format!("body {n}"),
                        T + n * 60_000,
                    ),
                    created_ms: T + n * 60_000,
                    observed_ms: LISTED,
                    content_partial: false,
                    vouched_ms: Some(LISTED),
                })
                .collect(),
            ..View::default()
        };
        assert_eq!(
            Sink::stale_doubt(&view, None, false),
            None,
            "a proven page names no doubt"
        );
        let doubt = Sink::stale_doubt(&view, None, true).expect("the withheld text is named");
        assert!(doubt.why.contains("without their full text"), "{doubt:?}");
        assert_eq!(doubt.as_of_ms, Some(LISTED), "{doubt:?}");
    }

    /// A measured report read rides out transient refusals instead of
    /// rendering an empty cache: live, a refill's status oscillated
    /// 5 → 0 → 5 messages on the old default.
    #[test]
    fn a_measured_read_retries_transient_refusals() {
        let mut attempts = 0;
        let value = Sink::measured(|| {
            attempts += 1;
            if attempts < 3 {
                Read::Moved
            } else {
                Read::Served(7)
            }
        });
        assert_eq!(value, Some(7));
        assert_eq!(attempts, 3);

        let mut attempts = 0;
        let value: Option<u64> = Sink::measured(|| {
            attempts += 1;
            Read::Off
        });
        assert_eq!(value, None);
        assert_eq!(attempts, 1, "a closed cache is not retried");
    }

    /// What one kind of read offers: `message` as the only thing it saw.
    type OfferOne = fn(Fill, &Message);

    #[tokio::test]
    async fn every_offer_is_observed_when_its_fill_began_not_when_it_is_offered() {
        let dir = crate::testing::TempDir::new("sink-observed");
        let (state, _fake) = crate::testing::state();
        let clock = crate::testing::ManualClock::at(T + 60 * 60 * 1_000);
        let state = crate::testing::with_message_cache(state, dir.path(), clock.clone()).await;
        let cache = state.message_cache.cache().expect("installed");
        assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));
        let channel = ChannelId(crate::testing::READ_CHANNEL.to_owned());
        let chan = ChanKey::new(crate::config::LEGACY_DISCORD_PROVIDER_KEY, channel.as_str());
        let live = |kind, message: &Message| LiveMessage {
            event_id: message.id.as_str().to_owned(),
            kind,
            historical: false,
            message: message.clone(),
            self_posted: false,
            client_key: None,
        };
        // Each kind of read, offering one message it saw. A page with more behind it, so no read
        // here claims the channel's start and none takes away what an earlier one wrote.
        let offers: Vec<(&str, OfferOne)> = vec![
            ("timeline", |fill, message| {
                let page = TimelinePage {
                    messages: vec![message.clone()],
                    has_more: true,
                    ..TimelinePage::default()
                };
                fill.offer_timeline(&TimelineRequest::default(), TimelineRead::Newest, &page);
            }),
            ("recent", |fill, message| {
                fill.offer_recent_dated(&RecentRead {
                    messages: vec![message.clone()],
                    ..RecentRead::default()
                });
            }),
            ("page", |fill, message| {
                fill.offer_page(PageRead::Newest, std::slice::from_ref(message), false);
            }),
            ("walk", |fill, message| {
                fill.offer_walk(std::slice::from_ref(message));
            }),
            ("single", |fill, message| fill.offer_single(message, "1")),
            ("forward", |fill, message| {
                fill.offer_forward(std::slice::from_ref(message), &[], T, false);
            }),
            ("posted", |fill, message| fill.offer_posted(message, None)),
        ];
        let mut n = 0;
        for (kind, offer) in offers {
            n += 1;
            let message = big_message(&channel, n, kind);
            let fill = state
                .message_cache
                .begin_foreground(crate::auth::Scope::Write, &channel)
                .expect("a fill begins");
            let began = clock.now();
            // The read takes its time.
            clock.advance(60_000);
            offer(fill, &message);
            assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));
            let held = cache
                .message(&chan, &message.id)
                .served()
                .flatten()
                .unwrap_or_else(|| panic!("{kind}: offered"));
            assert_eq!(held.observed_ms, began, "{kind}: observed when it began");
        }
        // A change from the live feed, offered through a fill of its own.
        n += 1;
        let message = big_message(&channel, n, "pushed");
        let fill = state
            .message_cache
            .begin(&FillGrant::server(ServerFill::Ingest), &channel)
            .expect("a fill begins");
        let began = clock.now();
        clock.advance(60_000);
        fill.offer_push(&live(crate::live::LiveKind::Create, &message));
        assert!(cache.quiesce_blocking(crate::cache::fixtures::QUIESCE_BACKSTOP));
        assert_eq!(
            cache
                .message(&chan, &message.id)
                .served()
                .flatten()
                .expect("offered")
                .observed_ms,
            began
        );
    }

    #[test]
    fn a_cache_installed_after_arming_gets_the_latest_snapshot_at_once() {
        let dir = crate::testing::TempDir::new("sink-install");
        let (state, _fake) = crate::testing::state();
        let sink = Sink::off();
        sink.set_routes(&state.all_channels(), &state.providers, &state.config);
        sink.arm();
        let cache = open(&dir);
        sink.install(Arc::clone(&cache));
        assert!(cache.barrier_blocking(Duration::from_secs(10)));
        let chan = ChanKey::new(
            crate::config::LEGACY_DISCORD_PROVIDER_KEY,
            crate::testing::WRITE_CHANNEL,
        );
        assert_eq!(
            cache.newest(&chan, &Scope::Main, 5),
            Read::Served(Vec::new())
        );
        assert!(sink.uninstall().is_some());
        assert!(sink.cache().is_none());
        assert!(sink
            .begin_foreground(
                Caller::Write,
                &ChannelId(crate::testing::WRITE_CHANNEL.to_owned())
            )
            .is_none());
    }

    #[tokio::test]
    async fn no_fill_begins_before_the_account_is_checked_and_a_file_erase_checks_it_again() {
        let dir = crate::testing::TempDir::new("sink-identity");
        let (state, _fake) = crate::testing::state();
        let sink = Sink::off();
        let cache = open(&dir);
        let read = ChannelId(crate::testing::READ_CHANNEL.to_owned());
        let key = crate::config::LEGACY_DISCORD_PROVIDER_KEY;

        // Armed and routed, but nothing behind the sink yet: nothing to check against.
        sink.set_routes(&state.all_channels(), &state.providers, &state.config);
        sink.arm();
        assert_eq!(sink.verification(key), Verification::Unverified);
        assert!(!sink.identities_verified(Duration::from_millis(50)).await);

        sink.install(Arc::clone(&cache));
        assert!(sink.identities_verified(WAIT).await);
        assert_eq!(sink.verification(key), Verification::Verified);
        let account = cache.account(key).served().flatten().expect("written");
        assert!(
            account.is(crate::discord::fake::FAKE_BOT_USER_ID, None),
            "the first start records the account the provider's own client named"
        );
        let writes = |sink: &Sink| {
            sink.begin_foreground(Caller::Write, &read)
                .expect("a fill begins")
                .writes_rows()
        };
        assert!(writes(&sink));

        // The whole file erased: its account went with it, so no fill writes a row until the
        // provider has been asked again, and the account recorded again.
        cache.erase_file(true).expect("reopened");
        assert_eq!(sink.verification(key), Verification::Unverified);
        assert!(!writes(&sink));
        assert!(sink.identities_verified(WAIT).await);
        assert!(cache
            .account(key)
            .served()
            .flatten()
            .expect("written again")
            .is(crate::discord::fake::FAKE_BOT_USER_ID, None));
        assert!(writes(&sink));
    }

    /// `#497 cache-shadow-missing-row`: the diagnostics write at most [`NOTES_PER_HOUR`] lines of
    /// each kind an hour, each kind on its own allowance, and the first line written after some
    /// were held back says how many.
    #[test]
    fn the_diagnostics_write_a_bounded_number_of_lines_an_hour_and_count_the_rest() {
        let mut notes = Notes::default();
        let start = Instant::now();
        for _ in 0..NOTES_PER_HOUR {
            assert_eq!(notes.take(NoteKind::Differs, start), Some(0));
        }
        assert_eq!(notes.take(NoteKind::Differs, start), None);
        assert_eq!(notes.take(NoteKind::Differs, start), None);
        assert_eq!(
            notes.take(NoteKind::Past, start),
            Some(0),
            "each kind has its own allowance"
        );
        let hour = start + Duration::from_secs(60 * 60);
        assert_eq!(
            notes.take(NoteKind::Differs, hour),
            Some(2),
            "an hour on, the next line says two were held back"
        );
        assert_eq!(notes.take(NoteKind::Differs, hour), Some(0));
    }

    /// A time is written as an offset from the ask, and a row's place in the read scope's
    /// coverage by where its instant falls: above the head, in the band, in a claim, or nowhere.
    #[test]
    fn a_diagnostic_line_places_a_message_against_the_head_and_the_claims() {
        use super::super::coverage::{Head, Interval, Source};
        assert_eq!(since_ask(Some(1_500), 1_000), "+500ms");
        assert_eq!(since_ask(Some(400), 1_000), "-600ms");
        assert_eq!(since_ask(None, 1_000), "none");
        let view = View {
            head: Some(Head {
                head_ms: 10_000,
                unsettled_from_ms: 8_000,
                head_listed_ms: 20_000,
            }),
            coverage: vec![Interval {
                t0_ms: 1_000,
                t1_ms: 8_000,
                listed_ms: 19_000,
                full_ms: Some(19_000),
                complete: false,
                source: Source::Read,
            }],
            ..View::default()
        };
        assert_eq!(claim_at(&view, 10_001, 21_000), "above-head");
        assert_eq!(claim_at(&view, 9_000, 21_000), "band");
        assert_eq!(claim_at(&view, 5_000, 21_000), "read@-2000ms");
        assert_eq!(claim_at(&view, 500, 21_000), "uncovered");
    }

    /// `#384 cache-serve`: a serve that stops waiting for its evaluation does not lose the
    /// count. The evaluation's handle survives the timeout, and counting still decides it
    /// off the path, asked and missed included.
    #[tokio::test]
    async fn an_evaluation_a_serve_stopped_waiting_for_is_still_counted() {
        let progress = Arc::new(ShadowProgress::default());
        let reading = tokio::task::spawn_blocking(|| {
            std::thread::sleep(Duration::from_millis(200));
            Evaluated::off()
        });
        let mut task = ShadowTask {
            ask: Ask::Window {
                consumer: shadow::Consumer::Messages,
                limit: 1,
            },
            chan: ChanKey::new("legacy", "c1"),
            scope: Some(Scope::Main),
            reason: crate::read_reason::ReadReason::Untagged,
            served: false,
            arrivals: Weak::new(),
            feed: shadow::Feed::AdditionsOnly,
            live_fed: false,
            fed_since_ms: None,
            asked_ms: 0,
            began: Instant::now(),
            answered: None,
            reading: Some(reading),
            evaluated: None,
            progress: Arc::clone(&progress),
            cache: Weak::new(),
        };
        assert!(
            !task.evaluate_for(Duration::from_millis(10)).await,
            "still reading when the wait ran out"
        );
        task.evaluate().await;
        assert!(task.evaluated.is_some(), "and it lands when it lands");
        task.settle(None);
        let deadline = tokio::time::Instant::now() + WAIT;
        while progress.counted.load(Ordering::SeqCst) == 0 {
            assert!(tokio::time::Instant::now() < deadline, "counted in time");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let messages = progress
            .tallies
            .report()
            .into_iter()
            .find(|counts| counts.consumer == "messages")
            .expect("the consumer is counted");
        assert_eq!(
            (messages.asked, messages.misses.off),
            (1, 1),
            "decided and missed, not dropped from the counts: {messages:?}"
        );
    }
}
