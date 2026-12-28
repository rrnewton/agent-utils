//! The Slack Web API client: transport, error mapping, author names, and message mapping.
//!
//! Reads, timelines and posts are built on top of this in [`super::history`] and
//! [`super::timeline`]; this file owns the one function that talks to the network, so the token,
//! the rate-limit budget and the translation of Slack's `{ok:false}` answers live in one place.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt as _;
use serde_json::Value;

use super::ids::{self, ChannelRef};
use super::SlackConfig;
use crate::chat::{
    ChatClient, ChatError, ChatIdentity, RateLimitExhausted, RegisteredChannel, SourceClaim,
};
use crate::config::Secret;
use crate::model::{ChannelId, Message, MessageId, UserId};
use crate::threads::MessageThread;
use crate::upstream_profile::{self, ProviderProfile, Series};

/// Slack's own ceiling on `chat.postMessage` text: "Slack will truncate messages containing more
/// than 40,000 characters", <https://docs.slack.dev/reference/methods/chat.postMessage>, read
/// 2026-10-12. Longer text would be cut short upstream, so it is split or refused here instead.
pub const SLACK_MAX_TEXT_CHARS: usize = 40_000;
/// The longest one request may spend waiting out rate limits, across all its attempts.
pub const RATE_LIMIT_BUDGET: Duration = Duration::from_secs(30);
/// How many times one logical request may be sent before a rate limit is declared unclearable.
const MAX_RATE_LIMIT_ATTEMPTS: u32 = 5;
/// The wait assumed when a rate-limited answer carries no readable `Retry-After`.
const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(1);
/// The floor on one retry wait, so "retry now" is never spent in the same millisecond.
const MIN_RETRY_WAIT: Duration = Duration::from_millis(50);

/// The methods background crawling reads: a rate limit on either holds it off. `#602
/// history-settings-and-limits`.
const CRAWL_METHODS: [&str; 2] = ["conversations.history", "conversations.replies"];

/// An `X-RateLimit-Remaining` at or below which crawling holds off until the reset.
const LOW_REMAINING: u64 = 2;

/// What Slack has said lately of one method's rate limit. `#602 history-settings-and-limits`.
#[derive(Debug, Default)]
struct MethodPressure {
    /// When it answered a rate limit, inside [`crate::chat::PRESSURE_WINDOW`], oldest first.
    limited: std::collections::VecDeque<tokio::time::Instant>,
    /// The end of the latest `Retry-After`.
    retry_until: Option<tokio::time::Instant>,
    /// The remaining quota last reported, and until when a low one holds crawling.
    remaining: Option<u64>,
    low_until: Option<tokio::time::Instant>,
}

impl MethodPressure {
    fn prune(&mut self, now: tokio::time::Instant) {
        while self
            .limited
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= crate::chat::PRESSURE_WINDOW)
        {
            self.limited.pop_front();
        }
    }

    /// Until when crawling holds off this method: the latest `Retry-After`, a quiet spell after
    /// the latest rate limit, and a low reported quota's reset, whichever is latest.
    fn hold_until(&mut self, now: tokio::time::Instant) -> Option<tokio::time::Instant> {
        self.prune(now);
        let quiet = self
            .limited
            .back()
            .map(|at| *at + crate::chat::CRAWL_QUIET_AFTER_LIMIT);
        [self.retry_until, quiet, self.low_until]
            .into_iter()
            .flatten()
            .filter(|until| *until > now)
            .max()
    }
}
/// The largest `Retry-After` believed, in seconds; anything larger blows the budget anyway.
const MAX_PARSED_RETRY_AFTER_SECONDS: f64 = 3600.0;
/// Most authors whose `users.info` answer is remembered.
const USER_CACHE_MAX: usize = 2000;
/// How long a resolved author name is trusted.
const USER_CACHE_TTL: Duration = Duration::from_secs(3600);
/// How long a failed lookup is remembered, so a missing scope does not cost a call per message.
const USER_FAILURE_TTL: Duration = Duration::from_secs(300);
/// Most conversations whose thread roots are remembered.
const THREADED_MAX: usize = 1000;
/// Most thread roots remembered across every conversation (`#3470`). A
/// thread list's scan finds at most a few thousand in one conversation, and
/// each root is the message as Slack sent it, so this bounds the memory
/// without being a number an ordinary deployment meets.
const THREADED_ROOTS_MAX: usize = 8192;

/// Slackbot's user id, the same in every workspace. `users.info` reports it with `is_bot: false`.
const SLACKBOT_USER_ID: &str = "USLACKBOT";

/// Message subtypes that are somebody's words. Every other subtype is a system event (a join, a
/// topic change, a rename, …) and is omitted from reads.
const KEPT_SUBTYPES: [&str; 4] = [
    "bot_message",
    "thread_broadcast",
    "file_share",
    "me_message",
];

/// Slack `error` strings that mean the credential itself was refused.
const UNAUTHORIZED: [&str; 5] = [
    "not_authed",
    "invalid_auth",
    "account_inactive",
    "token_revoked",
    "token_expired",
];
/// Slack `error` strings that mean the credential is good but may not do this.
const FORBIDDEN: [&str; 8] = [
    "missing_scope",
    "not_in_channel",
    "access_denied",
    "restricted_action",
    "is_archived",
    "no_permission",
    "not_allowed_token_type",
    "team_access_not_granted",
];
/// Slack `error` strings that mean the named thing does not exist for this credential.
const NOT_FOUND: [&str; 5] = [
    "channel_not_found",
    "thread_not_found",
    "message_not_found",
    "user_not_found",
    "file_not_found",
];

/// Slack `error` strings that mean Slack (or a bridge speaking for it) failed on its own
/// side. `#3218 slack-internal-error-send`: these arrive as `{ok:false}` like a refusal,
/// but they refuse nothing about the request — the same send a minute later posts — so
/// they map to a 503, which the send path already treats as uncertain, checks upstream,
/// and only then retries, exactly as it treats a gateway's 5xx.
const UNAVAILABLE: [&str; 5] = [
    "internal_error",
    "request_timeout",
    "service_unavailable",
    "gateway_timeout",
    "unknown_error",
];

/// Whether a request may wait out a rate limit or should give up at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Patience {
    /// Wait within [`RATE_LIMIT_BUDGET`]: the caller needs this answer.
    Budgeted,
    /// Give up at the first rate limit: the answer is cosmetic, such as an author's name.
    BestEffort,
}

/// A post in flight, counted until dropped ([`HttpSlackClient::write_in_flight`]).
pub(super) struct WriteInFlight<'c>(&'c HttpSlackClient);

impl Drop for WriteInFlight<'_> {
    fn drop(&mut self) {
        self.0
            .writes_in_flight
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        self.0.writes_done.notify_waiters();
    }
}

/// One answer from the transport.
enum Outcome {
    Done(Value),
    Limited(Duration),
}

/// What is remembered about one author.
#[derive(Clone, Debug)]
struct CachedUser {
    name: Option<String>,
    is_bot: bool,
    at: Instant,
}

/// What is remembered of each group DM's members, by conversation id. `#317 slack-group-dm-names`.
pub(super) type GroupMembers = Mutex<HashMap<String, (Option<Vec<String>>, Instant)>>;

/// A live Slack client.
#[derive(Debug)]
pub struct HttpSlackClient {
    pub(super) provider_name: String,
    api_base: String,
    token: Secret,
    owner_user_id: Option<String>,
    client: reqwest::Client,
    /// The most one request may take, as the HTTP client enforces it: how far past a timeline
    /// read's budget the backstop waits for the requests already sent. `#2433`.
    pub(super) request_timeout: Duration,
    pub(super) channel_registration: bool,
    pub(super) registered_writable: bool,
    pub(super) channel_discovery: bool,
    /// Whether the server may move this account's Slack read cursor; see `super::clear`.
    pub(super) upstream_clear: bool,
    /// The account this client posts as, learned from `auth.test` or from its first post.
    self_user_id: Mutex<Option<String>>,
    /// The workspace's own origin (`https://acme.slack.com`), as configured or as `auth.test`
    /// reported it, where a message's permalink lives. `#408 copy-upstream-link`.
    workspace_url: Mutex<Option<String>>,
    /// The workspace URL exactly as configured: fingerprint material (`#2962`), kept
    /// apart from the learned origin above so the fingerprint is stable before and
    /// after `auth.test` reports one.
    configured_workspace_url: Option<String>,
    /// The workspace's team id as `auth.test` reported it, where a message's address in
    /// Slack's own app names it. `#481 slack-app-deep-link`.
    team_id: Mutex<Option<String>>,
    users: Mutex<HashMap<String, CachedUser>>,
    /// Each group DM's member ids, or `None` where Slack would not list them, and when that was
    /// learned, so the channel browser names it by its members without asking again. `#317
    /// slack-group-dm-names`; see `super::groups`.
    pub(super) group_members: GroupMembers,
    /// The names of channels messages mention without naming them. `#318 slack-mention-names`;
    /// see `super::mentions`.
    pub(super) channel_names: super::mentions::ChannelNames,
    /// The thread roots seen in each conversation, by their own instant, so `has_threads` does
    /// not flicker between pages that happen to contain none — and so a page can name the
    /// threads that bool was counted from (`#3470`), which a bare set of conversations
    /// couldn't. The root as Slack sent it rather than an id, because its title is in its
    /// words and a deployment with no message cache open has nowhere else to get them.
    /// A remembered root may be older than the thread now stands, an edit included; the
    /// latest sighting of a root replaces the earlier one, and a page's own rows are
    /// fresher still where both stand.
    threaded: Mutex<HashMap<String, BTreeMap<i64, Raw>>>,
    /// Stretches after a cursor proven to hold no real messages, so a walk that ran out of
    /// requests while crossing system events resumes rather than restarts. See `super::history`.
    pub(super) proven: Mutex<HashMap<(String, i64), (i64, Instant)>>,
    /// The replies each thread's last Flat read brought, by conversation and root `ts`, and what
    /// the root said then, so the next Flat read reads only the threads that moved; and when a
    /// read of each thread, Flat or the thread view, last finished. `#282 slack-flat-skip`; see
    /// `super::timeline`.
    pub(super) flat_memory: Mutex<super::timeline::FlatMemory>,
    /// The thread list's latest scan of each conversation, by its id, for
    /// [`super::timeline::THREAD_SCAN_KEEP`]. `#611 timeline-read-failures`.
    pub(super) thread_scans: Mutex<HashMap<String, super::timeline::ThreadScan>>,
    /// Moved on by every post this client makes, so a scan a post overtook is not kept.
    pub(super) thread_scan_epoch: std::sync::atomic::AtomicU64,
    /// Every request sent in the last minute, by method and priority: the shared budget.
    /// `#611 timeline-read-failures`; see [`super::budget`].
    sent: Mutex<super::budget::Sent>,
    /// Calls since the last minute's report, by method and read reason. `#614
    /// timeline-read-failures`; see [`super::budget::Tally`].
    tally: Mutex<super::budget::Tally>,
    /// The most requests of each method sent a minute ([`super::budget::Priority::share`]).
    /// `#617 cold-load-first-paint`; see [`Self::with_calls_per_minute`].
    calls_per_minute: HashMap<String, usize>,
    /// How long those replies are trusted before a Flat read reads their thread in full again.
    pub(super) flat_reconcile: Duration,
    /// Where the live poller stands in each thread of each conversation it polls, so each of its
    /// reads reads only the threads that moved, and only after the newest reply it has had.
    /// `#307 slack-reply-live`; see `super::live`.
    pub(super) live_threads: Mutex<HashMap<String, super::live::LiveThreads>>,
    /// The most one post may carry, as Slack is sent it; see [`SlackConfig::post_limit`].
    pub(super) post_limit: crate::chat::PostLimit,
    /// Where each Web API request is timed, by method and outcome, when the client was built with
    /// one. `#208 persistent-cache`; see [`crate::upstream_profile`].
    shim_profile: Option<Arc<ProviderProfile>>,
    /// The `users.conversations` pages the channel browser keeps, named, by cursor,
    /// with the wants, failures, claim and generation of the refresh behind an
    /// answer. `#371 channel-search-hash`, `#3201 vibe-talk-directory-pending-first`.
    pub(super) directory_pages: crate::directory::Kept<String, super::timeline::ListingPage>,
    /// What Slack has said lately of each method's rate limit, whichever request it answered:
    /// what background crawling holds off for ([`ChatClient::crawl_hold`]) and the diagnostics
    /// report. `#602 history-settings-and-limits`.
    pressure: Mutex<HashMap<String, MethodPressure>>,
    /// The thread roots proven there lately, by conversation and root `ts`, and when: the threads
    /// the first parts of long posts just went into or started, by Slack's own answer to that part
    /// (`#448 send-dedupe`), and the roots any read just returned (`#699 vt-send-priority`), so a
    /// post goes in without reading its thread first. See `super::timeline::ROOTS_KEEP`.
    pub(super) known_roots: Mutex<HashMap<(String, String), Instant>>,
    /// The posts in flight, each with the reads it makes first: while the provider is limiting, a
    /// person's read holds for them and live work pauses. `#699 vt-send-priority`.
    writes_in_flight: std::sync::atomic::AtomicUsize,
    /// Notified whenever a post finishes.
    writes_done: tokio::sync::Notify,
    /// Whether Slack, as this client reaches it, has handed back an operation key on a message:
    /// the proof that the transport passes `metadata` through both ways. Until then reads are not
    /// promised to return one. `#465 replication-c6-op-key-marker`.
    op_keys_returned: std::sync::atomic::AtomicBool,
    /// The account this client posts as, as `identity` last reported it (`#2723`):
    /// kept so a health or config read can name it without asking the provider again.
    posting: Mutex<Option<crate::chat::ChatIdentity>>,
}

impl HttpSlackClient {
    /// Build a client from one Slack provider's configuration.
    ///
    /// # Errors
    ///
    /// Returns [`ChatError::Transport`] when the HTTP client cannot be built, and
    /// [`ChatError::Refused`] when the API base is not an `http(s)` URL.
    pub fn new(config: &SlackConfig) -> Result<Self, ChatError> {
        let api_base = config.api_base.trim().trim_end_matches('/').to_owned();
        let parsed = reqwest::Url::parse(&api_base).map_err(|_| {
            ChatError::Refused("the Slack API base is not a URL".to_owned())
                .with_provider(&config.provider_name)
        })?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(
                ChatError::Refused("the Slack API base must be an http(s) URL".to_owned())
                    .with_provider(&config.provider_name),
            );
        }
        let request_timeout = Duration::from_secs(config.request_timeout_seconds.max(1));
        let client = crate::egress::client_builder()
            .user_agent(concat!(
                "vibe-talk (https://github.com/rrnewton/agent-utils, ",
                env!("CARGO_PKG_VERSION"),
                ")"
            ))
            .timeout(request_timeout)
            .build()
            .map_err(|e| {
                ChatError::Transport(e.to_string()).with_provider(&config.provider_name)
            })?;
        Ok(Self {
            provider_name: config.provider_name.clone(),
            api_base,
            token: config.token.clone(),
            owner_user_id: config
                .owner_user_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned),
            client,
            request_timeout,
            channel_registration: config.channel_registration,
            registered_writable: config.registered_channels_writable,
            channel_discovery: config.channel_discovery,
            upstream_clear: config.upstream_clear,
            self_user_id: Mutex::new(None),
            workspace_url: Mutex::new(
                config
                    .workspace_url
                    .as_deref()
                    .and_then(crate::upstream_url::workspace_origin),
            ),
            configured_workspace_url: config.workspace_url.clone(),
            team_id: Mutex::new(None),
            users: Mutex::new(HashMap::new()),
            group_members: GroupMembers::default(),
            channel_names: super::mentions::ChannelNames::default(),
            threaded: Mutex::new(HashMap::new()),
            proven: Mutex::new(HashMap::new()),
            flat_memory: Mutex::default(),
            thread_scans: Mutex::default(),
            thread_scan_epoch: std::sync::atomic::AtomicU64::new(0),
            sent: Mutex::default(),
            tally: Mutex::default(),
            calls_per_minute: HashMap::new(),
            flat_reconcile: super::timeline::FLAT_RECONCILE,
            live_threads: Mutex::new(HashMap::new()),
            post_limit: config.post_limit(),
            shim_profile: None,
            directory_pages: crate::directory::Kept::default(),
            pressure: Mutex::new(HashMap::new()),
            known_roots: Mutex::new(HashMap::new()),
            writes_in_flight: std::sync::atomic::AtomicUsize::new(0),
            writes_done: tokio::sync::Notify::new(),
            op_keys_returned: std::sync::atomic::AtomicBool::new(false),
            posting: Mutex::new(None),
        })
    }

    /// Time every Web API request this client sends into `profile`, by method and outcome.
    /// `#208 persistent-cache`.
    ///
    /// Each request counts once, including one answered with a rate limit and sent again, which
    /// is how the far end's own log counts them. A request the caller stopped waiting for counts
    /// as abandoned.
    #[must_use]
    pub fn with_shim_profile(mut self, profile: Arc<ProviderProfile>) -> Self {
        self.shim_profile = Some(profile);
        self
    }

    /// How long the replies a Flat read remembers for a thread are trusted before a Flat read
    /// reads that thread in full again: fifteen minutes unless set, the page's own reconcile
    /// period. `#282 slack-flat-skip`.
    ///
    /// Until then a thread whose root reports the same reply count and latest reply costs no call,
    /// and one with new replies costs one. An edit to a reply changes nothing on its root, so it
    /// reaches Flat when this period runs out, or on the next Flat read after the thread view has
    /// shown it (the thread view shows it at once). That holds for every reader of Flat, not only
    /// the page: a summary, or the newest messages read for `/messages` and the voice tools, which
    /// take their replies from the same memory (`#307 slack-reply-live`), may also see a reply's
    /// text as it was up to this long ago. `Duration::ZERO` reads every thread in full on every
    /// Flat read.
    #[must_use]
    pub fn with_flat_reconcile(mut self, period: Duration) -> Self {
        self.flat_reconcile = period;
        self
    }

    /// The most requests of each method this client sends a minute, all its readers together
    /// (`[[providers]] calls_per_minute`); a method with none has no ceiling of its own. `#617
    /// cold-load-first-paint`: another client of the same token (a bridge, a command-line client)
    /// was refused for a day while this server spent the allowance.
    #[must_use]
    pub fn with_calls_per_minute(
        mut self,
        ceilings: &std::collections::BTreeMap<String, u32>,
    ) -> Self {
        for (method, n) in ceilings {
            self.calls_per_minute.insert(method.clone(), *n as usize);
        }
        self
    }

    /// How long the channel browser's listing of the app's conversations stays
    /// fresh: two minutes unless set ([`crate::directory::DIRECTORY_KEEP`]), dated
    /// at any age past it, and forgotten whenever the list of channels here
    /// changes. `Duration::ZERO` is always stale. `#371 channel-search-hash`.
    #[must_use]
    pub fn with_directory_keep(mut self, keep: Duration) -> Self {
        self.directory_pages = crate::directory::Kept::new(keep);
        self
    }

    /// Call one Web API method, waiting out rate limits within [`RATE_LIMIT_BUDGET`]; or, for the
    /// message cache's backfill, giving up at the first one: a crawler that waits a `Retry-After`
    /// and sends again keeps a route full that a person's read is waiting on, and the backfill
    /// holds off the provider itself once told (`#602 history-settings-and-limits`).
    ///
    /// `#614 timeline-read-failures`: so does a read the message cache answers in the provider's
    /// place when it fails ([`crate::read_reason::hurry`]): the right column's reads and All's
    /// counts read with serving on. Waiting out the budget held each for 16-47 s before a 502,
    /// spent the route for everyone else meanwhile, and answered nothing the cache could not.
    pub(super) async fn call(
        &self,
        method: &'static str,
        params: &[(&str, String)],
    ) -> Result<Value, ChatError> {
        use crate::read_reason::ReadReason;
        // `#2797 vibe-talk-channel-add-state`: a read sent once (`try_once`) waits for nothing
        // either, without being paused as a hurried read is while Slack is limiting.
        let patience = if ReadReason::current() == ReadReason::Backfill
            || crate::read_reason::hurried()
            || crate::read_reason::one_try()
        {
            Patience::BestEffort
        } else {
            Patience::Budgeted
        };
        self.call_with(method, params, patience).await
    }

    pub(super) async fn call_with(
        &self,
        method: &'static str,
        params: &[(&str, String)],
        patience: Patience,
    ) -> Result<Value, ChatError> {
        let url = format!("{}/{method}", self.api_base);
        let reason = crate::read_reason::ReadReason::current();
        let priority = if super::budget::is_write(method) {
            super::budget::Priority::Write
        } else {
            super::budget::Priority::of(reason)
        };
        let write = priority == super::budget::Priority::Write;
        let mut waited = Duration::ZERO;
        let mut attempts = 0;
        loop {
            if let Some(refused) = self
                .admit(method, priority, patience, attempts, &mut waited)
                .await
            {
                self.count(|tally, now| tally.refused(method, now));
                return Err(refused);
            }
            self.count(|tally, now| tally.sent(method, reason, priority, now));
            attempts += 1;
            let timer = self
                .shim_profile
                .as_deref()
                .map(|profile| profile.start(Series::ShimCall, method));
            let answer = self.attempt(&url, method, params).await;
            if let Some(timer) = timer {
                timer.finish(
                    match &answer {
                        Ok(Outcome::Done(_)) => upstream_profile::Outcome::Ok,
                        Ok(Outcome::Limited(_)) => upstream_profile::Outcome::RateLimited,
                        Err(error) => upstream_profile::Outcome::of(error),
                    },
                    0,
                );
            }
            match answer? {
                Outcome::Done(value) => {
                    self.note_cleared(method);
                    return Ok(value);
                }
                Outcome::Limited(retry_after) => {
                    self.count(|tally, now| tally.limited(method, priority, now));
                    self.note_limited(method, retry_after);
                    // `#1847 vibe-talk-slack-communication-audit`: teach the
                    // learned ceiling this method's limit was actually hit
                    // at — on every path, backfill included, configured or not.
                    self.sent
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .note_limited(
                            method,
                            self.calls_per_minute.get(method).copied(),
                            tokio::time::Instant::now(),
                        );
                    // The provider is limiting now: a read that makes one try meanwhile gives up
                    // here rather than waiting out the `Retry-After` and being paused after it.
                    // The add check is one such read (`#2797`): the add's own one wait is
                    // the only one it makes, though its ceiling share is a person's
                    // (`#2949 vibe-talk-channel-add-slow-slack-timeout`).
                    let one_try = super::budget::gives_way(method)
                        && (super::budget::one_try_while_limiting(priority)
                            || reason == crate::read_reason::ReadReason::AddCheck);
                    // `#699 vt-send-priority`: a write tries again on its own short schedule; a
                    // bucket shared by every method refills in well under the `Retry-After` it
                    // names, and the reads that would take the refill are giving way meanwhile.
                    let (wait, most) = if write {
                        (
                            super::budget::write_retry_wait(attempts, retry_after),
                            super::budget::MAX_WRITE_ATTEMPTS,
                        )
                    } else {
                        (retry_after, MAX_RATE_LIMIT_ATTEMPTS)
                    };
                    let wait = wait.max(MIN_RETRY_WAIT);
                    // A wait longer than what is left is refused BEFORE it is taken: parking a
                    // caller and then failing anyway is the worst of both.
                    if patience == Patience::BestEffort
                        || one_try
                        || attempts >= most
                        || waited + wait > RATE_LIMIT_BUDGET
                        || super::budget::waits_past_deadline(tokio::time::Instant::now(), wait)
                    {
                        return Err(ChatError::RateLimited(RateLimitExhausted {
                            provider: "slack",
                            route: method.to_owned(),
                            attempts,
                            waited,
                            budget: RATE_LIMIT_BUDGET,
                            retry_after,
                            global: false,
                        }));
                    }
                    tokio::time::sleep(wait).await;
                    waited += wait;
                }
            }
        }
    }

    /// Whether a request of `method` for `priority` may be sent now, by the shared budget
    /// ([`super::budget`]): `None` when it may, having been counted, else the rate limit it fails
    /// with, at once and without being sent. `attempts` is how many times this request has been
    /// sent already. `#611 timeline-read-failures`.
    ///
    /// A request waits out a `Retry-After` Slack gave anyone for the method, within its own budget,
    /// before every attempt; crawl work, and a request that gives up at the first rate limit, fail
    /// instead of sending into it. Then crawl work yields to everyone else ([`super::budget`]).
    ///
    /// `#699 vt-send-priority`: a write goes at once, whatever anyone else was told; and while the
    /// provider is limiting, every other request first gives way to writes
    /// ([`super::budget::while_limiting`]).
    async fn admit(
        &self,
        method: &'static str,
        priority: super::budget::Priority,
        patience: Patience,
        attempts: u32,
        waited: &mut Duration,
    ) -> Option<ChatError> {
        let refusal = |waited: Duration, retry_after: Duration| {
            ChatError::RateLimited(RateLimitExhausted {
                provider: "slack",
                route: method.to_owned(),
                attempts,
                waited,
                budget: RATE_LIMIT_BUDGET,
                retry_after,
                global: false,
            })
        };
        let now = tokio::time::Instant::now();
        if priority == super::budget::Priority::Write {
            self.sent
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .record(method, priority, now);
            return None;
        }
        let mut patience = patience;
        if let Some(until) = self
            .limiting(now)
            .filter(|_| super::budget::gives_way(method))
        {
            if super::budget::one_try_while_limiting(priority)
                || crate::read_reason::ReadReason::current()
                    == crate::read_reason::ReadReason::AddCheck
            {
                patience = Patience::BestEffort;
            }
            let in_flight = self.writes_in_flight() > 0;
            let hurried = crate::read_reason::hurried();
            match super::budget::while_limiting(priority, hurried, in_flight) {
                super::budget::WhileLimiting::Go => {}
                super::budget::WhileLimiting::Pause => {
                    self.count(|tally, now| tally.paused(method, now));
                    let wait = until
                        .saturating_duration_since(now)
                        .min(super::budget::PAUSE_RETRY_AFTER);
                    return Some(refusal(*waited, wait));
                }
                super::budget::WhileLimiting::HoldForWrites => {
                    let longest = super::budget::WRITE_HOLD
                        .min(RATE_LIMIT_BUDGET.saturating_sub(*waited))
                        .min(super::budget::left_of_deadline(now).unwrap_or(Duration::MAX));
                    *waited += self.hold_for_writes(longest).await;
                }
            }
        }
        // Looked at again after each wait: another request may have been told to wait longer
        // meanwhile.
        loop {
            let now = tokio::time::Instant::now();
            let until = self
                .pressure()
                .get(method)
                .and_then(|entry| entry.retry_until)
                .filter(|until| *until > now);
            let Some(until) = until else {
                break;
            };
            let wait = until.saturating_duration_since(now);
            if priority == super::budget::Priority::Crawl
                || patience == Patience::BestEffort
                || *waited + wait > RATE_LIMIT_BUDGET
                || super::budget::waits_past_deadline(now, wait)
            {
                return Some(refusal(*waited, wait));
            }
            tokio::time::sleep(wait).await;
            *waited += wait;
        }
        // `#617 cold-load-first-paint`: within the method's ceiling, by priority. A person's request
        // and live work wait for room within their budget; naming, crawl work and a read the cache
        // stands in for are refused at once. `#1682 slack-rate-limit-budget`: so are the page's
        // background reads (`poll`, `side`), at their own half of the ceiling.
        let ceiling = self.calls_per_minute.get(method).copied();
        loop {
            let wait = {
                let now = tokio::time::Instant::now();
                let mut sent = self
                    .sent
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match sent
                    .effective_ceiling(method, ceiling, priority, now)
                    .and_then(|effective| sent.ceiling_wait(method, priority, effective, now))
                {
                    Some(wait) => wait,
                    None if !sent.admits(method, priority, now) => {
                        return Some(refusal(*waited, Duration::ZERO));
                    }
                    None => {
                        sent.record(method, priority, now);
                        return None;
                    }
                }
            };
            if priority <= super::budget::Priority::Page
                || patience == Patience::BestEffort
                || *waited + wait > RATE_LIMIT_BUDGET
                || super::budget::waits_past_deadline(tokio::time::Instant::now(), wait)
            {
                return Some(refusal(*waited, wait));
            }
            tokio::time::sleep(wait).await;
            *waited += wait;
        }
    }

    /// Count one call in the minute's tally, and write the minute's report when it is due.
    fn count(&self, what: impl FnOnce(&mut super::budget::Tally, tokio::time::Instant)) {
        let now = tokio::time::Instant::now();
        let report = {
            let mut tally = self
                .tally
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let report = tally.due(now);
            what(&mut tally, now);
            report
        };
        if let Some(report) = report {
            report.log();
        }
    }

    /// Until when the provider counts as limiting: [`super::budget::LIMITING_WINDOW`] after the
    /// latest rate limit it answered, on any method. `None` when it is not. `#699
    /// vt-send-priority`.
    fn limiting(&self, now: tokio::time::Instant) -> Option<tokio::time::Instant> {
        self.pressure()
            .values()
            .filter_map(|entry| entry.limited.back())
            .max()
            .map(|at| *at + super::budget::LIMITING_WINDOW)
            .filter(|until| *until > now)
    }

    /// How many posts are in flight.
    fn writes_in_flight(&self) -> usize {
        self.writes_in_flight
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Count a post in flight until the guard is dropped. `#699 vt-send-priority`.
    pub(super) fn write_in_flight(&self) -> WriteInFlight<'_> {
        self.writes_in_flight
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        WriteInFlight(self)
    }

    /// Wait until no post is in flight, at most `longest`; how long it waited.
    async fn hold_for_writes(&self, longest: Duration) -> Duration {
        let started = tokio::time::Instant::now();
        let deadline = started + longest;
        loop {
            let done = self.writes_done.notified();
            tokio::pin!(done);
            // Registered before the count is read, so a post finishing in between is not missed.
            done.as_mut().enable();
            if self.writes_in_flight() == 0
                || tokio::time::timeout_at(deadline, done.as_mut())
                    .await
                    .is_err()
            {
                break;
            }
        }
        started.elapsed()
    }

    fn pressure(&self) -> std::sync::MutexGuard<'_, HashMap<String, MethodPressure>> {
        self.pressure
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Remember that Slack rate-limited `method`, asking for `retry_after`.
    fn note_limited(&self, method: &str, retry_after: Duration) {
        let now = tokio::time::Instant::now();
        let mut pressure = self.pressure();
        let entry = pressure.entry(method.to_owned()).or_default();
        entry.prune(now);
        entry.limited.push_back(now);
        let until = now + retry_after.max(MIN_RETRY_WAIT);
        if entry.retry_until.is_none_or(|at| until > at) {
            entry.retry_until = Some(until);
        }
    }

    /// Forget the `Retry-After` in force for `method` once a request of it has been answered: the
    /// limit has cleared, as a write that went at once and retried on its own schedule can show
    /// before the `Retry-After` a read was given runs out. `#699 vt-send-priority`.
    fn note_cleared(&self, method: &str) {
        if let Some(entry) = self.pressure().get_mut(method) {
            entry.retry_until = None;
        }
    }

    /// Remember the quota a response reported for `method`, when Slack (or a bridge in front of
    /// it) sends `X-RateLimit-Remaining`: a low one holds crawling until its reset.
    fn note_quota(&self, method: &str, headers: &reqwest::header::HeaderMap) {
        let number = |name: &str| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<f64>().ok())
                .filter(|value| value.is_finite() && *value >= 0.0)
        };
        let Some(remaining) = number("x-ratelimit-remaining") else {
            return;
        };
        let now = tokio::time::Instant::now();
        let mut pressure = self.pressure();
        let entry = pressure.entry(method.to_owned()).or_default();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let left = remaining as u64;
        entry.remaining = Some(left);
        if left <= LOW_REMAINING {
            let reset = number("x-ratelimit-reset-after")
                .map(|seconds| Duration::from_secs_f64(seconds.min(MAX_PARSED_RETRY_AFTER_SECONDS)))
                .unwrap_or(crate::chat::CRAWL_QUIET_AFTER_LIMIT);
            entry.low_until = Some(now + reset);
        } else {
            entry.low_until = None;
        }
    }

    async fn attempt(
        &self,
        url: &str,
        method: &str,
        params: &[(&str, String)],
    ) -> Result<Outcome, ChatError> {
        // One request to the far end, counted against the operation sending it.
        upstream_profile::count_call();
        let response = self
            .client
            .post(url)
            .bearer_auth(self.token.expose())
            .form(params)
            .send()
            .await
            .map_err(|e| ChatError::Transport(self.redact(&e.to_string())))?;
        let status = response.status();
        self.note_quota(method, response.headers());
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<f64>().ok())
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
            .map(|seconds| Duration::from_secs_f64(seconds.min(MAX_PARSED_RETRY_AFTER_SECONDS)));
        let text = response
            .text()
            .await
            .map_err(|e| ChatError::Transport(self.redact(&e.to_string())))?;
        if status.as_u16() == 429 {
            return Ok(Outcome::Limited(retry_after.unwrap_or(DEFAULT_RETRY_AFTER)));
        }
        if !status.is_success() {
            // Truncated: an intermediary's error page is long, and this string ends up in a log.
            return Err(ChatError::Status {
                status: status.as_u16(),
                body: self.redact(&text).chars().take(500).collect(),
            });
        }
        let value: Value = serde_json::from_str(&text).map_err(|_| {
            ChatError::Shape(format!("{method} answered with something that is not JSON"))
        })?;
        match value.get("ok").and_then(Value::as_bool) {
            Some(true) => Ok(Outcome::Done(value)),
            Some(false) => {
                let error = value
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown_error");
                if error == "ratelimited" {
                    return Ok(Outcome::Limited(retry_after.unwrap_or(DEFAULT_RETRY_AFTER)));
                }
                Err(self.slack_error(method, error, &value))
            }
            None => Err(ChatError::Shape(format!(
                "{method} answer has no boolean \"ok\" field"
            ))),
        }
    }

    /// Translate a Slack `{ok:false, error}` into the status the probe and the API classify.
    fn slack_error(&self, method: &str, error: &str, value: &Value) -> ChatError {
        let status = if UNAUTHORIZED.contains(&error) {
            401
        } else if FORBIDDEN.contains(&error) {
            403
        } else if NOT_FOUND.contains(&error) {
            404
        } else if UNAVAILABLE.contains(&error) {
            503
        } else {
            400
        };
        // Not JSON on purpose: the probe reads a numeric `code` out of a JSON body as a Discord
        // error code, and Slack's answer must be classified by its status alone.
        let mut body = format!("{method} answered {error}");
        if let Some(needed) = value.get("needed").and_then(Value::as_str) {
            body.push_str(&format!(" (needed scope: {needed})"));
        }
        ChatError::Status {
            status,
            body: self.redact(&body).chars().take(500).collect(),
        }
    }

    /// The Slack `error` code inside a failure `slack_error` made for `method`,
    /// and the scope Slack said was needed, when it said one.
    ///
    /// `None` for any other failure: a transport fault, a rate limit, or another method's answer.
    pub(super) fn slack_error_code<'e>(
        error: &'e ChatError,
        method: &str,
    ) -> Option<(&'e str, Option<&'e str>)> {
        let ChatError::Status { body, .. } = error.cause() else {
            return None;
        };
        let rest = body.strip_prefix(method)?.strip_prefix(" answered ")?;
        let end = rest
            .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))
            .unwrap_or(rest.len());
        let (code, tail) = rest.split_at(end);
        if code.is_empty() {
            return None;
        }
        let needed = tail
            .strip_prefix(" (needed scope: ")
            .and_then(|scope| scope.strip_suffix(')'))
            .filter(|scope| !scope.is_empty());
        Some((code, needed))
    }

    fn redact(&self, text: &str) -> String {
        let secret = self.token.expose();
        if secret.is_empty() {
            text.to_owned()
        } else {
            text.replace(secret, "<redacted>")
        }
    }

    /// Remember the account this client posts as.
    pub(super) fn learn_self(&self, id: &str) {
        let mut slot = self
            .self_user_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.is_none() && !id.is_empty() {
            *slot = Some(id.to_owned());
        }
    }

    /// The owner's own Slack user id, when configured.
    pub(super) fn owner_id(&self) -> Option<String> {
        self.owner_user_id.clone()
    }

    /// The account this client posts as, once known.
    pub(super) fn self_id(&self) -> Option<String> {
        self.self_user_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Remember the thread roots a read saw in `conversation` (`#3470`).
    ///
    /// Every caller has the roots in hand — it filtered for them, or it read
    /// the one root itself — so nothing here costs a call. The latest
    /// sighting of a root replaces the earlier one, which is what keeps a
    /// root edited since it was first seen from standing in its old words
    /// once any later read meets it again.
    ///
    /// Past [`THREADED_MAX`] conversations or [`THREADED_ROOTS_MAX`] roots
    /// the whole memory goes, as the set of conversations it replaces always
    /// did. Clearing rather than evicting the oldest root is deliberate: an
    /// evicted list would still look like everything a page counted, while
    /// the one ordinary thread among many hidden ones could be exactly the
    /// root that went. A cleared memory counts from what the read in hand
    /// saw, and says so by naming only that.
    pub(super) fn note_thread_roots<'a>(
        &self,
        conversation: &str,
        roots: impl IntoIterator<Item = &'a Raw>,
    ) {
        let mut fresh: BTreeMap<i64, Raw> = BTreeMap::new();
        for root in roots {
            fresh.insert(root.micros, root.clone());
        }
        if fresh.is_empty() {
            return;
        }
        let mut threaded = self
            .threaded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let held: usize = threaded.values().map(BTreeMap::len).sum();
        let added = threaded.get(conversation).map_or(fresh.len(), |known| {
            fresh.keys().filter(|at| !known.contains_key(at)).count()
        });
        if added > 0
            && (held + added > THREADED_ROOTS_MAX
                || (threaded.len() >= THREADED_MAX && !threaded.contains_key(conversation)))
        {
            threaded.clear();
        }
        threaded
            .entry(conversation.to_owned())
            .or_default()
            .extend(fresh);
    }

    /// The thread roots seen in `conversation`, oldest first: the whole
    /// basis of a sticky `has_threads`, for the page to carry (`#3470`).
    pub(super) fn thread_roots(&self, conversation: &str) -> Vec<Raw> {
        self.threaded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(conversation)
            .map(|roots| roots.values().cloned().collect())
            .unwrap_or_default()
    }

    /// `raws` as messages from what this client already holds, one place per
    /// raw and `None` where [`Raw::to_message`] can't make one (`#3470`).
    ///
    /// No lookup: a remembered root is evidence for a recount, never a row
    /// anybody reads, so naming its author from the name cache where a name
    /// stands — and by id where none does — is enough. Going through
    /// [`Self::messages`] instead would put `users.info` calls behind every
    /// Main page for authors whose names had aged out, which is a real
    /// provider cost for a list that never leaves the server. The root's own
    /// words are the same either way, and those are what a title is judged
    /// from.
    pub(super) fn remembered_messages(
        &self,
        channel: &ChannelId,
        raws: &[Raw],
    ) -> Vec<Option<Message>> {
        let resolved: HashMap<String, (String, bool)> = self
            .users
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter_map(|(id, cached)| {
                cached
                    .name
                    .clone()
                    .map(|name| (id.clone(), (name, cached.is_bot)))
            })
            .collect();
        let channels: HashMap<String, String> = self
            .channel_names
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter_map(|(id, (name, _))| name.clone().map(|name| (id.clone(), name)))
            .collect();
        raws.iter()
            .map(|raw| raw.to_message(channel, &resolved, &channels, self.owner_user_id.as_deref()))
            .collect()
    }

    /// Whether `id`'s name is in the cache, found or not, and still trusted: looking it up costs no
    /// call. `#318 slack-mention-names`.
    pub(super) fn knows_user(&self, id: &str) -> bool {
        self.users
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .is_some_and(|cached| {
                let ttl = if cached.name.is_some() {
                    USER_CACHE_TTL
                } else {
                    USER_FAILURE_TTL
                };
                cached.at.elapsed() < ttl
            })
    }

    /// An author's display name and bot flag from `users.info`, cached; `None` when unknown.
    ///
    /// Never fails a read: a lookup that fails, including on a rate limit, degrades to the raw id
    /// and is remembered briefly so a missing `users:read` scope does not cost a call per message.
    pub(super) async fn user(&self, id: &str) -> Option<(String, bool)> {
        {
            let users = self
                .users
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(cached) = users.get(id) {
                let ttl = if cached.name.is_some() {
                    USER_CACHE_TTL
                } else {
                    USER_FAILURE_TTL
                };
                if cached.at.elapsed() < ttl {
                    return cached.name.clone().map(|name| (name, cached.is_bot));
                }
            }
        }
        let answer = self
            .call_with(
                "users.info",
                &[("user", id.to_owned())],
                Patience::BestEffort,
            )
            .await;
        let (name, is_bot) = match &answer {
            Ok(value) => {
                let user = value.get("user");
                let profile = user.and_then(|user| user.get("profile"));
                let text = |object: Option<&Value>, key: &str| {
                    object
                        .and_then(|object| object.get(key))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|text| !text.is_empty())
                        .map(str::to_owned)
                };
                let name = text(profile, "display_name")
                    .or_else(|| text(profile, "real_name"))
                    .or_else(|| text(user, "real_name"))
                    .or_else(|| text(user, "name"));
                let is_bot = user
                    .and_then(|user| user.get("is_bot"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                (name, is_bot)
            }
            Err(error) => {
                tracing::debug!(user = id, %error, "Slack author lookup failed; showing the raw id");
                (None, false)
            }
        };
        let mut users = self
            .users
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if users.len() >= USER_CACHE_MAX {
            users.retain(|_, cached| cached.at.elapsed() < USER_CACHE_TTL);
            while users.len() >= USER_CACHE_MAX {
                let Some(oldest) = users
                    .iter()
                    .min_by_key(|(_, cached)| cached.at)
                    .map(|(key, _)| key.clone())
                else {
                    break;
                };
                users.remove(&oldest);
            }
        }
        users.insert(
            id.to_owned(),
            CachedUser {
                name: name.clone(),
                is_bot,
                at: Instant::now(),
            },
        );
        name.map(|name| (name, is_bot))
    }

    /// Convert raw Slack messages into [`Message`]s for `channel`, resolving author names.
    ///
    /// Order is preserved. A message with no author of any kind is omitted, with a warning. Every
    /// read of a message passes through here, so each carries the reactions Slack reported on it,
    /// marked where the owner is among those who reacted (`#312 slack-reactions`), when it was
    /// last edited (`#320 slack-edited-mark`), and who each of its mentions names
    /// (`#318 slack-mention-names`): the people are looked up with the authors, at most
    /// [`super::mentions::MENTION_LOOKUPS_MAX`] of them not already known, and the channels a
    /// mention gives no name are named from `conversations.info`.
    pub(super) async fn messages(&self, channel: &ChannelId, raws: &[Raw]) -> Vec<Message> {
        let mut wanted: Vec<&str> = raws.iter().filter_map(Raw::lookup_needed).collect();
        wanted.sort_unstable();
        wanted.dedup();
        let mentioned = self.mentions_to_look_up(raws, &wanted);
        wanted.extend(mentioned);
        let lookups: Vec<_> = wanted.iter().map(|id| self.user(id)).collect();
        let found: Vec<Option<(String, bool)>> = futures_util::stream::iter(lookups)
            .buffered(4)
            .collect()
            .await;
        let resolved: HashMap<String, (String, bool)> = wanted
            .iter()
            .zip(found)
            .filter_map(|(id, found)| found.map(|found| ((*id).to_owned(), found)))
            .collect();
        let channels = self.mentioned_channels(raws).await;
        let messages: Vec<Message> = raws
            .iter()
            .filter_map(|raw| {
                let message =
                    raw.to_message(channel, &resolved, &channels, self.owner_user_id.as_deref());
                if message.is_none() {
                    tracing::warn!(ts = %raw.ts, "omitting a Slack message with no author");
                }
                message
            })
            .collect();
        if messages.iter().any(|message| message.op_key.is_some()) {
            self.op_keys_returned
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        messages
    }

    /// Resolve a vibe-talk channel id into its Slack conversation and optional thread.
    pub(super) fn channel_ref(channel: &ChannelId) -> Result<ChannelRef, ChatError> {
        ChannelRef::parse(channel.as_str()).ok_or_else(|| {
            ChatError::Refused(format!(
                "{channel} is not a Slack channel id: expected a conversation id such as C0123ABCD, \
                 or one narrowed to a thread such as C0123ABCD~1700000000.000100"
            ))
        })
    }
}

/// One Slack message object with its parsed `ts`.
#[derive(Clone, Debug)]
pub(super) struct Raw {
    /// Microseconds since the Unix epoch.
    pub micros: i64,
    /// Canonical `ts`.
    pub ts: String,
    /// The message object as Slack sent it.
    pub value: Value,
}

impl Raw {
    /// Wrap one message object, refusing one without a usable `ts`.
    pub fn parse(value: Value) -> Result<Self, ChatError> {
        let micros = value
            .get("ts")
            .and_then(Value::as_str)
            .and_then(ids::ts_micros)
            .ok_or_else(|| ChatError::Shape("a message has no valid \"ts\"".to_owned()))?;
        Ok(Self {
            micros,
            ts: ids::micros_ts(micros),
            value,
        })
    }

    fn str_field(&self, key: &str) -> Option<&str> {
        self.value
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
    }

    /// Whether this is somebody's words rather than a system event, and can be given an id.
    pub fn is_real(&self) -> bool {
        self.str_field("subtype")
            .is_none_or(|subtype| KEPT_SUBTYPES.contains(&subtype))
            && ids::micros_message_id(self.micros).is_some()
    }

    /// The canonical root `ts` of the thread this message belongs to, when it belongs to one.
    pub fn thread_ts(&self) -> Option<String> {
        self.str_field("thread_ts").and_then(ids::canonical_ts)
    }

    /// This message's transcript class, from its own trace metadata
    /// (`#1608 agent-transcripts-timeline`; [`crate::transcripts`]). An
    /// entry classes its thread even read before its root, because entries
    /// carry agent and day too.
    pub fn trace_class(&self) -> Option<crate::transcripts::ThreadClass> {
        crate::transcripts::class_of_metadata(&self.value)
    }

    /// This trace entry's v2 `sent` references (`#1886` part C): the chat
    /// messages the agent sent before this entry, as its metadata states.
    pub fn sent_refs(&self) -> Vec<crate::transcripts::SentRef> {
        crate::transcripts::sent_refs_of_metadata(&self.value)
    }

    /// Whether this is a thread reply also sent to the conversation (`thread_broadcast`), which
    /// history lists among the conversation's own messages.
    pub fn is_broadcast(&self) -> bool {
        self.str_field("subtype") == Some("thread_broadcast")
    }

    /// Whether this message is the root of a thread with at least one reply.
    pub fn is_thread_root(&self) -> bool {
        self.thread_ts().as_deref() == Some(self.ts.as_str()) && self.reply_count() > 0
    }

    /// Replies Slack reports for this root; zero when absent.
    pub fn reply_count(&self) -> u64 {
        self.value
            .get("reply_count")
            .and_then(Value::as_u64)
            .unwrap_or(0)
    }

    /// The latest reply's instant, for a root; the message's own otherwise.
    pub fn activity_micros(&self) -> i64 {
        self.latest_reply_micros().unwrap_or(self.micros)
    }

    /// The instant of the latest reply this root names, when it names one (`latest_reply`).
    pub fn latest_reply_micros(&self) -> Option<i64> {
        self.str_field("latest_reply").and_then(ids::ts_micros)
    }

    /// When this message was last edited, from Slack's `edited: {user, ts}`, when it was and the
    /// `ts` reads as one. `#320 slack-edited-mark`.
    pub fn edited_micros(&self) -> Option<i64> {
        self.value
            .get("edited")
            .and_then(|edited| edited.get("ts"))
            .and_then(Value::as_str)
            .and_then(ids::ts_micros)
    }

    fn author_id(&self) -> Option<&str> {
        self.str_field("user")
            .or_else(|| self.str_field("bot_id"))
            .or_else(|| self.str_field("app_id"))
    }

    fn own_name(&self) -> Option<String> {
        let nested = |object: &str, key: &str| {
            self.value
                .get(object)
                .and_then(|object| object.get(key))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        nested("user_profile", "display_name")
            .or_else(|| nested("user_profile", "real_name"))
            .or_else(|| nested("bot_profile", "name"))
            .or_else(|| {
                self.str_field("username")
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned)
            })
    }

    /// The user id whose name must be looked up, when the message does not carry one.
    fn lookup_needed(&self) -> Option<&str> {
        if self.own_name().is_some() {
            return None;
        }
        self.str_field("user")
    }

    /// Map onto the server's [`Message`] for `channel`, for an owner whose Slack id is `owner`.
    ///
    /// `resolved` holds the names looked up by user id, for authors and mentions alike, and
    /// `channels` the names of channels mentioned without one, by channel id.
    pub fn to_message(
        &self,
        channel: &ChannelId,
        resolved: &HashMap<String, (String, bool)>,
        channels: &HashMap<String, String>,
        owner: Option<&str>,
    ) -> Option<Message> {
        let text = self.str_field("text").unwrap_or_default();
        let id = ids::micros_message_id(self.micros)?;
        let author_id = self.author_id()?.to_owned();
        let looked_up = resolved.get(&author_id);
        let author = self
            .own_name()
            .or_else(|| looked_up.map(|(name, _)| name.clone()))
            .unwrap_or_else(|| author_id.clone());
        // Slackbot is Slack's own system bot, though `users.info` says `is_bot: false` of it; it
        // is drawn as the bot it is. `#323 slack-system-bots`.
        let author_is_bot = self.str_field("bot_id").is_some()
            || self.str_field("subtype") == Some("bot_message")
            || author_id == SLACKBOT_USER_ID
            || looked_up.is_some_and(|(_, is_bot)| *is_bot);
        // A message with no `thread_ts` is on the conversation's own timeline, and Slack lets any
        // such message head a thread: posting with `thread_ts` = its `ts` starts one. So it is
        // named as the root of its own thread with no replies, as a message nobody has answered on
        // Google Chat is, and the page can offer to start that thread (`#252 thread-button-state`).
        // Slack only writes `thread_ts` and `reply_count` once there is a reply, which makes the
        // count of nothing exact.
        let thread_ts = self.thread_ts().unwrap_or_else(|| self.ts.clone());
        let is_root = thread_ts == self.ts;
        // Transcript class (`#1608`): metadata first; on a root without it,
        // the fixed trace title is the fallback (design section 2.1).
        let class = self.trace_class().or_else(|| {
            if is_root {
                crate::transcripts::class_of_title(text)
            } else {
                None
            }
        });
        let reply_count = is_root.then(|| self.reply_count());
        let thread = Some(MessageThread {
            class,
            // `#3453`: only the classifier decides system, from this
            // server's record or the title it re-derives itself.
            system: None,
            hue: None,
            display_name: None,
            summary: None,
            root_message_id: ids::message_id_from_ts(&thread_ts),
            id: thread_ts,
            is_root,
            broadcast: self.is_broadcast(),
            reply_count,
            reply_count_exact: reply_count.is_some(),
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
        Some(Message {
            system: None,
            thread,
            id,
            channel_id: channel.clone(),
            author,
            author_id: UserId(author_id),
            author_is_bot,
            timestamp: rfc3339(self.micros),
            // Left EMPTY: this layer holds no configuration, and `crate::ops` is the one filler.
            spoken_time: String::new(),
            // Slack's `edited.ts`, on an edited message only. `#320 slack-edited-mark`.
            edited_timestamp: self.edited_micros().map(rfc3339),
            // Slack has no reply pointer; a reply is thread membership, carried in `thread`. A reply
            // vibe-talk posted names its parent in our metadata, where the read returns it (`#934
            // voice-page-reply-parent-arrow`, `reply_to_of`); the server's own record fills the rest
            // (`crate::reply_pointers`).
            reply_to: reply_to_of(&self.value),
            // The words, then a line for each file the message shares: a post that is only a file
            // has no words at all (`#313 slack-file-posts`, `super::files`).
            content: super::files::body(
                super::mrkdwn::to_markdown_with(text, channels),
                self.value.get("files"),
            ),
            spoken_content: String::new(),
            content_html: String::new(),
            noise: false,
            bridge_warning: false,
            labels: Vec::new(),
            plain_labels: Vec::new(),
            manual_labels: Vec::new(),
            // A trace entry's v2 word on what the agent sent (`#1886` part C).
            sent_refs: self.sent_refs(),
            sent_vestigial: false,
            // Absent stays absent: Slack omits the field on a message nobody reacted to, and a
            // bridge that cannot supply reactions omits it on every message. `#312
            // slack-reactions`; see `super::reactions`.
            reactions: super::reactions::parse(self.value.get("reactions"), owner),
            heading: None,
            // Who each `<@U…>` in the words names, so the page and speech can say. `#318
            // slack-mention-names`; see `super::mentions`.
            mentions: super::mentions::names_for(text, resolved),
            // Formed when the message is served (`ops::stamp` asks this client's
            // `upstream_url`), never at read: the workspace address may not be learned yet.
            upstream_url: None,
            upstream_app_url: None,
            // The operation key a keyed post filed in its metadata. `#465 replication-c6-op-key-marker`.
            op_key: op_key_of(&self.value),
            observed_ms: None,
        })
    }
}

/// RFC 3339 UTC with microseconds: `2023-11-14T22:13:20.000100Z`.
pub(super) fn rfc3339(micros: i64) -> String {
    let secs = micros.div_euclid(1_000_000);
    let frac = micros.rem_euclid(1_000_000);
    match jiff::Timestamp::from_second(secs) {
        Ok(at) => format!("{}.{frac:06}Z", at.strftime("%Y-%m-%dT%H:%M:%S")),
        Err(_) => ids::micros_ts(micros),
    }
}

/// Map a refusal of a channel id or cursor before any request is sent.
pub(super) fn refused(detail: &str) -> ChatError {
    ChatError::Refused(detail.to_owned())
}

/// Map a malformed answer.
pub(super) fn shape(detail: &str) -> ChatError {
    ChatError::Shape(detail.to_owned())
}

#[async_trait]
impl ChatClient for HttpSlackClient {
    fn provider_name(&self) -> &str {
        &self.provider_name
    }

    fn claims_source(&self, source: &str) -> SourceClaim {
        // Any Slack link is ours, even one this client cannot parse: registration then explains
        // which link shapes it accepts, rather than another provider guessing at it.
        if ids::is_slack_link(source) || ids::parse_source(source).is_some() {
            SourceClaim::Certain
        } else {
            SourceClaim::Never
        }
    }

    fn self_author_id(&self) -> Option<String> {
        self.self_id()
    }

    fn self_author(&self) -> crate::chat::SelfAuthor {
        // Pending rather than unavailable (`#3470`): `auth.test` names the
        // token's account, and startup spawns an identity check for every
        // provider, so an unknown account here is one that read hasn't
        // answered yet — or one a first post will teach.
        self.self_id().map_or(
            crate::chat::SelfAuthor::Pending,
            crate::chat::SelfAuthor::Known,
        )
    }

    fn posting_identity(&self) -> Option<crate::chat::ChatIdentity> {
        self.posting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn owner_author_id(&self) -> Option<String> {
        self.owner_user_id.clone()
    }

    /// The message's Slack permalink. `#408 copy-upstream-link`.
    ///
    /// The conversation is read from the channel the message was served in — a thread-scoped
    /// channel names it before its `~` — and the `ts` from the message's own id. A reply's
    /// thread root is its thread record's id, which for Slack IS the root's `ts`; a root links
    /// plainly, as Slack's own link to it does. No workspace address held, no link.
    fn upstream_url(
        &self,
        channel: &ChannelId,
        id: &MessageId,
        thread: Option<&crate::threads::MessageThread>,
    ) -> Option<String> {
        let workspace = self
            .workspace_url
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()?;
        let reference = ids::ChannelRef::parse(channel.as_str())?;
        let ts = ids::ts_from_message_id(id)?;
        let root = thread
            .filter(|thread| !thread.is_root)
            .map(|thread| thread.id.as_str())
            .or(reference.thread_ts.as_deref().filter(|root| *root != ts));
        crate::upstream_url::slack_permalink(&workspace, &reference.conversation, &ts, root)
    }

    /// The message's address in Slack's own app. `#481 slack-app-deep-link`.
    ///
    /// The same parts read the same way as the permalink, on the workspace's team: the team
    /// `auth.test` reported, held as the workspace's origin is. No team learned yet, no app
    /// address — the page then opens the permalink, as it always did.
    fn upstream_app_url(
        &self,
        channel: &ChannelId,
        id: &MessageId,
        thread: Option<&crate::threads::MessageThread>,
    ) -> Option<String> {
        let team = self
            .team_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()?;
        let reference = ids::ChannelRef::parse(channel.as_str())?;
        let ts = ids::ts_from_message_id(id)?;
        let root = thread
            .filter(|thread| !thread.is_root)
            .map(|thread| thread.id.as_str())
            .or(reference.thread_ts.as_deref().filter(|root| *root != ts));
        crate::upstream_url::slack_app_url(&team, &reference.conversation, &ts, root)
    }

    fn supports_threading(&self) -> bool {
        true
    }

    /// Slack has no reply pointer: a reply is posted in the target's thread (`timeline::post`).
    fn replies_in_thread(&self) -> bool {
        true
    }

    /// Slack's also-send-to-channel replies carry its `thread_broadcast` subtype.
    fn supports_broadcast(&self) -> bool {
        true
    }

    fn post_limit(&self, _channel: &ChannelId) -> crate::chat::PostLimit {
        self.post_limit
    }

    /// The thread the first part went into, or the one it now roots. `#263
    /// post-split-per-provider`.
    ///
    /// A Slack reply is a thread reply, and any message can root a thread: its own `ts` is the
    /// thread id. So the rest of a long post goes under the first part rather than after it, and a
    /// first part that answered a message — which Slack placed in that message's thread — is
    /// followed into the same thread rather than left there alone.
    fn continuation_thread(&self, channel: &ChannelId, first: &Message) -> Option<String> {
        let thread = first
            .thread
            .as_ref()
            .map(|thread| thread.id.clone())
            .or_else(|| ids::ts_from_message_id(&first.id))?;
        // Slack's answer to the first part has just shown this thread is there, so the rest goes
        // in without reading it first (`#448 send-dedupe`).
        if let Some(target) = ids::ChannelRef::parse(channel.as_str()) {
            self.note_known_root(&target.conversation, &thread);
        }
        Some(thread)
    }

    async fn fetch_timeline(
        &self,
        channel: &ChannelId,
        request: &crate::threads::TimelineRequest,
    ) -> Result<crate::threads::TimelinePage, ChatError> {
        self.timeline(channel, request)
            .await
            .map_err(|error| error.with_provider(&self.provider_name))
    }

    async fn post_in_thread(
        &self,
        channel: &ChannelId,
        thread_id: &str,
        content: &str,
        reply_to: Option<&MessageId>,
    ) -> Result<Message, ChatError> {
        self.thread_post(channel, thread_id, content, reply_to, None, false)
            .await
            .map_err(|error| error.with_provider(&self.provider_name))
    }

    async fn post_in_thread_keyed(
        &self,
        channel: &ChannelId,
        thread_id: &str,
        content: &str,
        reply_to: Option<&MessageId>,
        key: Option<&str>,
    ) -> Result<Message, ChatError> {
        self.thread_post(channel, thread_id, content, reply_to, key, false)
            .await
            .map_err(|error| error.with_provider(&self.provider_name))
    }

    async fn post_in_thread_keyed_marked(
        &self,
        channel: &ChannelId,
        thread_id: &str,
        content: &str,
        reply_to: Option<&MessageId>,
        key: Option<&str>,
        raw: bool,
    ) -> Result<Message, ChatError> {
        self.thread_post(channel, thread_id, content, reply_to, key, raw)
            .await
            .map_err(|error| error.with_provider(&self.provider_name))
    }

    /// Slack keeps message metadata, invisible in its clients and returned by
    /// `conversations.history` and `conversations.replies` when asked for; Slack does not
    /// deduplicate by it. Every keyed post carries its key. `#465 replication-c6-op-key-marker`.
    ///
    /// Readable only from Slack's own Web API, and only once it has returned a key. A bridge in
    /// front of Slack is never readable, whatever it echoes: one whose client cannot read message
    /// metadata can only hand back the keys of posts it saw succeed, from memory, so a post whose
    /// answer was lost never shows its key, and a read without one proves nothing.
    fn op_key_carrier(&self, _channel: &ChannelId) -> crate::chat::OpKeyCarrier {
        crate::chat::OpKeyCarrier {
            carried: true,
            dedupes: crate::chat::OpKeyDedupe::Never,
            readable: super::is_official_slack_api_base(&self.api_base)
                && self
                    .op_keys_returned
                    .load(std::sync::atomic::Ordering::Relaxed),
        }
    }

    async fn fetch_thread_message(
        &self,
        channel: &ChannelId,
        thread_id: &str,
        message_id: &MessageId,
    ) -> Result<Message, ChatError> {
        self.thread_message(channel, thread_id, message_id)
            .await
            .map_err(|error| error.with_provider(&self.provider_name))
    }

    fn supports_channel_registration(&self) -> bool {
        self.channel_registration
    }

    async fn register_channel(
        &self,
        source: &str,
        label: &str,
    ) -> Result<RegisteredChannel, ChatError> {
        self.register(source, label)
            .await
            .map_err(|error| error.with_provider(&self.provider_name))
    }

    async fn unregister_channel(&self, _channel: &ChannelId) -> Result<(), ChatError> {
        // Registration created nothing upstream, so there is nothing to remove there.
        if self.channel_registration {
            Ok(())
        } else {
            Err(refused(
                "channel registration is disabled; ask the deployment operator to enable it for this backend",
            )
            .with_provider(&self.provider_name))
        }
    }

    fn supports_channel_discovery(&self) -> bool {
        self.channel_discovery
    }

    fn forget_channel_directory(&self) {
        self.directory_pages.forget();
    }

    /// Walk and name what directory answers recorded, behind them: exact
    /// cursors first, then the chain, one claimed refresh at a time. `#3201
    /// vibe-talk-directory-pending-first`.
    async fn refresh_channel_directory(&self) {
        if self.channel_discovery {
            crate::read_reason::ReadReason::DirectoryRefresh
                .scope(self.refresh_directory_pages())
                .await;
        }
    }

    /// Warm the listing at startup (`#2963 vibe-talk-directory-cold-search`):
    /// want the chain and run it now at background priority, naming included,
    /// so the first search walks kept pages.
    async fn warm_channel_directory(&self) {
        if self.channel_discovery {
            self.directory_pages.want_walk();
            self.refresh_channel_directory().await;
        }
    }

    /// While it registers channels, every conversation added in the app is one it registered, and
    /// `registered_channels_writable` is its policy for them. `#374 registered-writable-follows-policy`.
    fn added_channels_writable(&self) -> Option<bool> {
        self.channel_registration
            .then_some(self.registered_writable)
    }

    async fn discover_channels(
        &self,
        request: &crate::directory::DirectoryRequest,
    ) -> Result<crate::directory::DirectoryPage, ChatError> {
        crate::read_reason::ReadReason::Directory
            .scope(self.discover(request))
            .await
            .map_err(|error| error.with_provider(&self.provider_name))
    }

    /// The owner's manual "Mark read in" a message is not offered: only the automatic clear is.
    fn supports_upstream_read_mark(&self) -> bool {
        false
    }

    /// Only when the deployment turned on `upstream_clear` for this provider. `#258
    /// slack-clear-unread`.
    fn supports_upstream_clear(&self) -> bool {
        self.upstream_clear
    }

    fn crawl_hold(&self) -> Option<Duration> {
        let now = tokio::time::Instant::now();
        let mut pressure = self.pressure();
        let mut latest: Option<tokio::time::Instant> = None;
        for method in CRAWL_METHODS {
            if let Some(until) = pressure
                .get_mut(method)
                .and_then(|entry| entry.hold_until(now))
            {
                latest = Some(latest.map_or(until, |at| at.max(until)));
            }
        }
        drop(pressure);
        // `#611 timeline-read-failures`: and while everyone else is using the methods it reads,
        // before Slack has had to refuse anyone.
        let mut sent = self
            .sent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for method in CRAWL_METHODS {
            // The learned ceiling too (`#1847`): backfill is held by what
            // limiting actually taught, not only by what was configured.
            let ceiling = sent
                .effective_ceiling(
                    method,
                    self.calls_per_minute.get(method).copied(),
                    super::budget::Priority::Crawl,
                    now,
                )
                .and_then(|ceiling| {
                    sent.ceiling_wait(method, super::budget::Priority::Crawl, ceiling, now)
                });
            if let Some(wait) = sent.crawl_wait(method, now).max(ceiling) {
                let until = now + wait;
                latest = Some(latest.map_or(until, |at| at.max(until)));
            }
        }
        latest
            .map(|until| until.saturating_duration_since(now))
            .filter(|wait| !wait.is_zero())
    }

    fn rate_limit_pressure(&self) -> Option<crate::chat::RateLimitPressure> {
        let now = tokio::time::Instant::now();
        let mut report = crate::chat::RateLimitPressure::default();
        {
            let mut pressure = self.pressure();
            for (method, entry) in pressure.iter_mut() {
                entry.prune(now);
                if entry.limited.is_empty() && entry.remaining.is_none() {
                    continue;
                }
                let count = u32::try_from(entry.limited.len()).unwrap_or(u32::MAX);
                report.limited_last_10_min = report.limited_last_10_min.saturating_add(count);
                report.routes.insert(
                    method.clone(),
                    crate::chat::RoutePressure {
                        limited_last_10_min: count,
                        last_limited_s_ago: entry
                            .limited
                            .back()
                            .map(|at| now.saturating_duration_since(*at).as_secs()),
                        remaining: entry.remaining,
                    },
                );
            }
        }
        report.crawl_hold_s = self.crawl_hold().map(|wait| wait.as_secs().max(1));
        Some(report)
    }

    async fn clear_upstream_through(
        &self,
        channel: &ChannelId,
        through: &MessageId,
        dry_run: bool,
    ) -> Result<crate::chat::UpstreamClearOutcome, ChatError> {
        self.clear_through(channel, through, dry_run)
            .await
            .map_err(|error| error.with_provider(&self.provider_name))
    }

    /// The token's account from `auth.test`, named as people see it: by its display name from
    /// `users.info` (the cache authors' names go through, best effort), and by the handle
    /// `auth.test` reports only when no display name can be had. A handle may be a number, which
    /// names nobody to a reader. `#325 provider-diagnostics-ids`.
    fn credential_fingerprint(
        &self,
        salt: &[u8],
        provider_key: &str,
        account_id: &str,
        workspace_id: Option<&str>,
    ) -> Option<String> {
        // Everything `auth.test` depends on: the token and the API base it is
        // asked at; the workspace URL rides along conservatively (`#2962`).
        Some(crate::chat::credential_fingerprint_hmac(
            salt,
            provider_key,
            account_id,
            workspace_id,
            &[
                self.token.expose().as_bytes(),
                self.api_base.as_bytes(),
                self.configured_workspace_url
                    .as_deref()
                    .unwrap_or("")
                    .as_bytes(),
            ],
        ))
    }

    async fn fetch_shared_file(
        &self,
        channel: &ChannelId,
        file_id: &str,
    ) -> Result<crate::chat::SharedFile, ChatError> {
        // `#1697`: proof of sharing first, from files.info through the shared
        // budget; the caller never names a URL. Absent shares fail closed.
        let reference = ids::ChannelRef::parse(channel.as_str());
        if reference.as_ref().is_some_and(|r| r.thread_ts.is_some()) {
            // A narrowed channel holds one thread; a conversation-level share
            // proof would widen it, so fail closed with the one 404 shape.
            return Err(ChatError::FileNotShared);
        }
        let conversation = reference
            .map(|reference| reference.conversation)
            .unwrap_or_else(|| channel.as_str().to_owned());
        let answer = self
            .call("files.info", &[("file", file_id.to_owned())])
            .await?;
        let file = answer
            .get("file")
            .ok_or_else(|| ChatError::Shape("files.info answered no file".to_owned()))?;
        if file.get("id").and_then(Value::as_str) != Some(file_id)
            || matches!(
                file.get("mode").and_then(Value::as_str),
                Some("tombstone" | "external")
            )
            || file.get("deleted").and_then(Value::as_bool) == Some(true)
        {
            return Err(ChatError::FileNotShared);
        }
        let named = |value: Option<&Value>| {
            value
                .and_then(Value::as_array)
                .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(&conversation)))
        };
        let shares = file.get("shares");
        let shared = named(file.get("channels"))
            || named(file.get("groups"))
            || named(file.get("ims"))
            || ["public", "private"].iter().any(|kind| {
                shares
                    .and_then(|shares| shares.get(kind))
                    .and_then(Value::as_object)
                    .is_some_and(|by_channel| by_channel.contains_key(&conversation))
            });
        if !shared {
            return Err(ChatError::FileNotShared);
        }
        let size = file.get("size").and_then(Value::as_u64).unwrap_or(0);
        if size > crate::chat::MAX_SHARED_FILE_BYTES as u64 {
            return Err(ChatError::FileTooLarge);
        }
        let mut url = file
            .get("url_private_download")
            .or_else(|| file.get("url_private"))
            .and_then(Value::as_str)
            .ok_or_else(|| ChatError::Shape("files.info named no download".to_owned()))?
            .to_owned();
        let api = url::Url::parse(&self.api_base).ok();
        let allowed = |candidate: &str| {
            url::Url::parse(candidate).is_ok_and(|parsed| {
                (parsed.scheme() == "https"
                    && parsed.host_str() == Some("files.slack.com")
                    && parsed.port_or_known_default() == Some(443))
                    || api.as_ref().is_some_and(|api| {
                        parsed.scheme() == api.scheme()
                            && parsed.host_str() == api.host_str()
                            && parsed.port_or_known_default() == api.port_or_known_default()
                    })
            })
        };
        let http = crate::egress::client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(self.request_timeout.max(std::time::Duration::from_secs(60)))
            .build()
            .map_err(|error| ChatError::Transport(error.to_string()))?;
        let mut response = None;
        for _ in 0..4 {
            if !allowed(&url) {
                return Err(ChatError::Refused(
                    "the file download address is not Slack's file host or this API's origin"
                        .to_owned(),
                ));
            }
            crate::upstream_profile::count_call();
            let answer = http
                .get(&url)
                .bearer_auth(self.token.expose())
                .send()
                .await
                .map_err(|_| {
                    // Never the reqwest error: it echoes the signed URL.
                    ChatError::Transport("downloading a shared file failed".to_owned())
                })?;
            if answer.status().is_redirection() {
                let location = answer
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .ok_or_else(|| ChatError::Shape("a redirect with no address".to_owned()))?;
                url = url::Url::parse(&url)
                    .and_then(|base| base.join(location))
                    .map(|joined| joined.to_string())
                    .map_err(|_| ChatError::Shape("a redirect with no address".to_owned()))?;
                continue;
            }
            response = Some(answer);
            break;
        }
        let mut response = response.ok_or_else(|| {
            ChatError::Refused("the file download redirected too often".to_owned())
        })?;
        if !response.status().is_success() {
            return Err(ChatError::Status {
                status: response.status().as_u16(),
                body: format!("downloading file {file_id}"),
            });
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| ChatError::Transport("downloading a shared file failed".to_owned()))?
        {
            if bytes.len() + chunk.len() > crate::chat::MAX_SHARED_FILE_BYTES {
                return Err(ChatError::FileTooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        if bytes.is_empty() {
            return Err(ChatError::Shape(format!("file {file_id} downloaded empty")));
        }
        Ok(crate::chat::SharedFile {
            name: file
                .get("name")
                .or_else(|| file.get("title"))
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .unwrap_or(file_id)
                .to_owned(),
            mimetype: file
                .get("mimetype")
                .and_then(Value::as_str)
                .unwrap_or("application/octet-stream")
                .to_owned(),
            bytes,
        })
    }

    async fn identity(&self) -> Result<ChatIdentity, ChatError> {
        // `#1847 vibe-talk-slack-communication-audit`: tag the token's own
        // account lookup, so its `auth.test` and `users.info` tally as
        // `identity`, not `untagged`.
        crate::read_reason::ReadReason::Identity
            .scope(async {
                let value = self.call("auth.test", &[]).await?;
                let id = value
                    .get("user_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| shape("auth.test answer has no string \"user_id\" field"))?;
                self.learn_self(id);
                // `#408 copy-upstream-link`: `auth.test` also reports the workspace's own address,
                // which is where a message's permalink lives. Learned only where the configuration
                // did not say one — the operator's word stands over the provider's — and only when
                // it is a Slack host: whatever answers at the API base does not get to name the host
                // of every link a reader copies. A bridge whose permalinks live elsewhere says so in
                // the configuration (`workspace_url`), which is the operator's word to give.
                if let Some(reported) = value
                    .get("url")
                    .and_then(Value::as_str)
                    .filter(|url| ids::is_slack_link(url))
                    .and_then(crate::upstream_url::workspace_origin)
                {
                    let mut slot = self
                        .workspace_url
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if slot.is_none() {
                        *slot = Some(reported);
                    }
                }
                // The team id a message's address in Slack's app names (`#481
                // slack-app-deep-link`), held as the workspace's origin is: learned once, only
                // ever read back to form an address, and only in Slack's own shape.
                if let Some(team) = value
                    .get("team_id")
                    .and_then(Value::as_str)
                    .filter(|team| ids::is_team_id(team))
                {
                    let mut slot = self
                        .team_id
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if slot.is_none() {
                        *slot = Some(team.to_owned());
                    }
                }
                let handle = value
                    .get("user")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|handle| !handle.is_empty())
                    .unwrap_or("(no username)");
                let username = match self.user(id).await {
                    Some((name, _)) => name,
                    None => handle.to_owned(),
                };
                let identity = ChatIdentity {
                    id: id.to_owned(),
                    username,
                    // A blank team id is no workspace at all: one user id can then not be told
                    // apart across workspaces, and saying `Some("")` would pretend it could.
                    workspace: value
                        .get("team_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|team| !team.is_empty())
                        .map(str::to_owned),
                };
                *self
                    .posting
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(identity.clone());
                Ok::<_, ChatError>(identity)
            })
            .await
            .map_err(|error| error.with_provider(&self.provider_name))
    }

    async fn fetch_page(
        &self,
        channel: &ChannelId,
        limit: u16,
        before: Option<&MessageId>,
        after: Option<&MessageId>,
    ) -> Result<Vec<Message>, ChatError> {
        self.read_page(channel, limit, before, after)
            .await
            .map_err(|error| error.with_provider(&self.provider_name))
    }

    /// The conversation's own newest messages, as before replies were read for the newest
    /// messages: a reachability check needs no thread. `#307 slack-reply-live`.
    async fn probe_channel(
        &self,
        channel: &ChannelId,
        limit: u16,
    ) -> Result<Vec<Message>, ChatError> {
        self.read_page(channel, limit, None, None)
            .await
            .map_err(|error| error.with_provider(&self.provider_name))
    }

    /// The newest messages, thread replies included. `#307 slack-reply-live`; see
    /// `HttpSlackClient::recent`.
    async fn fetch_recent(
        &self,
        channel: &ChannelId,
        limit: u16,
    ) -> Result<Vec<Message>, ChatError> {
        self.recent(channel, limit)
            .await
            .map_err(|error| error.with_provider(&self.provider_name))
    }

    /// `conversations.history` lists no thread reply, so the live poller reads a whole
    /// conversation's replies apart. A channel narrowed to one thread reads them in its own forward
    /// read. `#307 slack-reply-live`; see `super::live`.
    fn polls_thread_replies(&self, channel: &ChannelId) -> bool {
        Self::channel_ref(channel).is_ok_and(|target| target.thread_ts.is_none())
    }

    async fn fetch_live(
        &self,
        channel: &ChannelId,
        limit: u16,
        after: Option<&MessageId>,
    ) -> Result<crate::chat::LiveRead, ChatError> {
        self.live(channel, limit, after)
            .await
            .map_err(|error| error.with_provider(&self.provider_name))
    }

    /// `#708 vt-live-push`; see `super::live`.
    fn reread_thread(&self, channel: &ChannelId, thread: &str, after: Option<&MessageId>) -> bool {
        let Ok(target) = Self::channel_ref(channel) else {
            return false;
        };
        if target.thread_ts.is_some() {
            return false;
        }
        let after = match after {
            Some(after) => match super::timeline::cursor_micros(after) {
                Ok(micros) => Some(micros),
                Err(_) => return false,
            },
            None => None,
        };
        self.reread_live_thread(&target.conversation, thread, after)
    }

    /// Slack's own event stream delivers each new message with its text, so it is normalized
    /// here as a read would normalize it. `#452 slack-live-ingest`; see `super::tail`.
    fn takes_pushed_messages(&self, channel: &ChannelId) -> bool {
        Self::channel_ref(channel).is_ok()
    }

    /// One `conversations.history`-shaped object, built by `super::tail` from a stream record,
    /// through the same [`HttpSlackClient::messages`] every read passes through: the same author
    /// lookup, mentions and thread mapping, so a later read of it is the same message.
    async fn pushed_message(
        &self,
        channel: &ChannelId,
        raw: Value,
    ) -> Result<Option<Message>, ChatError> {
        Self::channel_ref(channel)?;
        let raw = Raw::parse(raw)?;
        if !raw.is_real() {
            return Ok(None);
        }
        Ok(self.messages(channel, &[raw]).await.into_iter().next())
    }

    /// Slack reads by time itself: `conversations.history` and `conversations.replies` take
    /// `oldest`, `latest` and a cursor. remote-ops-audit W10 `#287 bulk-reads`; see `super::range`.
    /// The same bounds look several messages up a run of timestamps a call (W11, see
    /// `super::lookup`).
    ///
    /// Heads stay emulated (remote-ops-audit W12): no Slack call answers the newest message of
    /// several conversations, so a head here is a one-message history read per channel, and the
    /// callers that would use heads only as a cheap gate do not ask.
    ///
    /// Reads of several channels stay emulated too (remote-ops-audit W13): no Slack call reads the
    /// newest messages of several conversations at once, so a read of several is the trait's
    /// default, one history read per channel, and a catch-up reads Slack channels one by one as
    /// before.
    ///
    /// A read of several threads of a conversation is native (remote-ops-audit W14, see
    /// `super::threads`): a thread's newest page costs one `conversations.replies` window read
    /// instead of the thread view's two, and after an instant a thread whose root has not moved
    /// costs no read of its replies.
    fn read_caps(&self, _channel: &ChannelId) -> crate::chat::ReadCaps {
        crate::chat::ReadCaps {
            range: crate::chat::Support::Native,
            by_ids: crate::chat::Support::Native,
            heads: crate::chat::Support::Emulated,
            heads_cover_edits: false,
            many_channels: crate::chat::Support::Emulated,
            many_threads: crate::chat::Support::Native,
            page_rows: super::range::PAGE_ROWS,
        }
    }

    async fn fetch_range(
        &self,
        channel: &ChannelId,
        scope: &crate::chat::ReadScope,
        range: crate::chat::TimeRange,
        order: crate::chat::RangeOrder,
        limit: u16,
        cursor: Option<&str>,
    ) -> Result<crate::chat::RangeRead, ChatError> {
        self.read_range(channel, scope, range, order, limit, cursor)
            .await
            .map_err(|error| error.with_provider(&self.provider_name))
    }

    async fn fetch_messages(
        &self,
        channel: &ChannelId,
        thread: Option<&str>,
        ids: &[MessageId],
    ) -> Result<Vec<crate::chat::Lookup>, ChatError> {
        self.lookup(channel, thread, ids)
            .await
            .map_err(|error| error.with_provider(&self.provider_name))
    }

    async fn fetch_threads(
        &self,
        channel: &ChannelId,
        asks: &[crate::chat::ThreadAsk],
    ) -> crate::chat::ThreadAnswers {
        self.threads(channel, asks)
            .await
            .into_iter()
            .map(|(id, answer)| {
                (
                    id,
                    answer.map_err(|error| match error {
                        // The emulated path for a narrowed channel already labelled its errors.
                        ChatError::Provider { .. } => error,
                        error => error.with_provider(&self.provider_name),
                    }),
                )
            })
            .collect()
    }

    async fn post_message(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
    ) -> Result<Message, ChatError> {
        self.post(channel, content, reply_to, None, false)
            .await
            .map_err(|error| error.with_provider(&self.provider_name))
    }

    async fn post_message_keyed(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
        key: Option<&str>,
    ) -> Result<Message, ChatError> {
        self.post(channel, content, reply_to, key, false)
            .await
            .map_err(|error| error.with_provider(&self.provider_name))
    }

    async fn post_message_keyed_marked(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
        key: Option<&str>,
        raw: bool,
    ) -> Result<Message, ChatError> {
        self.post(channel, content, reply_to, key, raw)
            .await
            .map_err(|error| error.with_provider(&self.provider_name))
    }

    async fn post_message_top_level_keyed(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
        key: Option<&str>,
    ) -> Result<Message, ChatError> {
        self.post_top_level(channel, content, reply_to, key, false)
            .await
            .map_err(|error| error.with_provider(&self.provider_name))
    }

    async fn post_message_top_level_keyed_marked(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
        key: Option<&str>,
        raw: bool,
    ) -> Result<Message, ChatError> {
        self.post_top_level(channel, content, reply_to, key, raw)
            .await
            .map_err(|error| error.with_provider(&self.provider_name))
    }
}

/// The `event_type` vibe-talk's operation-key metadata is filed under. `#465
/// replication-c6-op-key-marker`. Its own name, so metadata a transport files for its own purposes
/// under another type is never read as a key.
pub const OP_KEY_EVENT_TYPE: &str = "vibe_talk_op_key";

/// The `metadata` parameter of a `chat.postMessage` carrying `key`, for a reply the message it
/// answers (`#934 voice-page-reply-parent-arrow`), and, for a raw post, `"raw": true` beside
/// them (`#1136 raw-message-bridge`): Slack's documented shape, `{event_type, event_payload}`.
/// None where there is none of them. Readers of `op_key` and `reply_to` ignore payload keys
/// they do not know, so the raw marker changes nothing for them.
pub(super) fn post_metadata(
    key: Option<&str>,
    reply_to: Option<&MessageId>,
    raw: bool,
) -> Option<String> {
    let mut payload = serde_json::Map::new();
    if let Some(key) = key {
        payload.insert("op_key".to_owned(), Value::String(key.to_owned()));
    }
    if let Some(parent) = reply_to {
        payload.insert("reply_to".to_owned(), Value::String(parent.0.clone()));
    }
    if raw {
        payload.insert("raw".to_owned(), Value::Bool(true));
    }
    if payload.is_empty() {
        return None;
    }
    Some(
        serde_json::json!({
            "event_type": OP_KEY_EVENT_TYPE,
            "event_payload": payload,
        })
        .to_string(),
    )
}

/// The message a reply vibe-talk posted answers, as its metadata names it, if any. `#934
/// voice-page-reply-parent-arrow`. Metadata another app filed under another `event_type` is not
/// ours and is ignored.
pub(crate) fn reply_to_of(value: &Value) -> Option<MessageId> {
    let metadata = value.get("metadata")?;
    if metadata.get("event_type").and_then(Value::as_str) != Some(OP_KEY_EVENT_TYPE) {
        return None;
    }
    metadata
        .get("event_payload")
        .and_then(|payload| payload.get("reply_to"))
        .and_then(Value::as_str)
        .filter(|parent| !parent.is_empty())
        .map(|parent| MessageId(parent.to_owned()))
}

/// The operation key a message object carries in vibe-talk's metadata, if any. Metadata another
/// app filed under another `event_type` is not ours and is ignored.
pub(super) fn op_key_of(value: &Value) -> Option<String> {
    let metadata = value.get("metadata")?;
    if metadata.get("event_type").and_then(Value::as_str) != Some(OP_KEY_EVENT_TYPE) {
        return None;
    }
    metadata
        .get("event_payload")
        .and_then(|payload| payload.get("op_key"))
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> HttpSlackClient {
        HttpSlackClient::new(&SlackConfig {
            provider_name: "Slack".to_owned(),
            api_base: "https://slack.example/api".to_owned(),
            token: Secret::new("xoxp-not-a-real-token"),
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
        .expect("client")
    }

    /// `#3470`: Slack's account is pending until `auth.test` or a first post
    /// teaches it, never unavailable, so a once-only decision waits it out.
    #[test]
    fn a_slack_self_account_is_pending_until_it_is_learned() {
        use crate::chat::SelfAuthor;

        let client = client();
        assert_eq!(client.self_author(), SelfAuthor::Pending);
        assert_eq!(client.self_author().id(), None);
        client.learn_self("UBOT00001");
        assert_eq!(
            client.self_author(),
            SelfAuthor::Known("UBOT00001".to_owned())
        );
        assert_eq!(client.self_author().id(), Some("UBOT00001"));
    }

    /// `#2962 vibe-talk-restart-reprove-serve-stale`: the fingerprint moves with
    /// every input the identity answer depends on, binds the account it was made
    /// for, and never shows the credential.
    #[test]
    fn the_credential_fingerprint_moves_with_every_identity_input() {
        let base = client();
        let salt = [7u8; 32];
        let made = base
            .credential_fingerprint(&salt, "slack", "U1", Some("T1"))
            .expect("a fingerprint");
        assert_eq!(
            made,
            client()
                .credential_fingerprint(&salt, "slack", "U1", Some("T1"))
                .expect("a fingerprint"),
            "the same material fingerprinted differently"
        );
        assert!(!made.contains("[REDACTED]"), "the credential showed");
        assert_ne!(
            made,
            base.credential_fingerprint(&[8u8; 32], "slack", "U1", Some("T1"))
                .expect("a fingerprint"),
            "a different salt fingerprinted the same"
        );
        assert_ne!(
            made,
            base.credential_fingerprint(&salt, "slack", "U2", Some("T1"))
                .expect("a fingerprint"),
            "another account fingerprinted the same"
        );
        assert_ne!(
            made,
            base.credential_fingerprint(&salt, "other", "U1", Some("T1"))
                .expect("a fingerprint"),
            "another provider key fingerprinted the same"
        );
        let flipped = |change: &dyn Fn(&mut SlackConfig)| {
            let mut config = SlackConfig {
                provider_name: "Slack".to_owned(),
                api_base: "https://slack.example/api".to_owned(),
                token: Secret::new("[REDACTED]"),
                owner_user_id: None,
                request_timeout_seconds: 5,
                channel_registration: false,
                registered_channels_writable: false,
                channel_discovery: false,
                upstream_clear: false,
                max_post_chars: None,
                max_post_bytes: None,
                workspace_url: None,
            };
            change(&mut config);
            HttpSlackClient::new(&config)
                .expect("client")
                .credential_fingerprint(&salt, "slack", "U1", Some("T1"))
                .expect("a fingerprint")
        };
        assert_ne!(
            made,
            flipped(&|c| c.token = Secret::new("[REDACTED]")),
            "token flip"
        );
        assert_ne!(
            made,
            flipped(&|c| c.api_base = "https://other.example/api".to_owned()),
            "api_base flip"
        );
        assert_ne!(
            made,
            flipped(&|c| c.workspace_url = Some("https://acme.slack.com".to_owned())),
            "workspace_url flip"
        );
    }

    fn client_at(api_base: &str) -> HttpSlackClient {
        HttpSlackClient::new(&SlackConfig {
            provider_name: "Slack".to_owned(),
            api_base: api_base.to_owned(),
            token: Secret::new("xoxp-not-a-real-token"),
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
        .expect("client")
    }

    #[test]
    fn an_app_address_waits_for_a_learned_team_and_names_the_message_and_its_thread() {
        // `#481 slack-app-deep-link`: no team learned yet, no app address; once `auth.test`
        // has reported one (held in the slot as it learns it), a message's address names its
        // conversation and ts, a reply's its thread root too — by the same reads as the
        // permalink beside it, so the two cannot name different messages.
        let client = client();
        let channel = ChannelId("C0123ABCD".to_owned());
        let root_id = ids::message_id_from_ts("1700000000.000100").expect("root id");
        let reply_id = ids::message_id_from_ts("1700000060.000200").expect("reply id");
        assert_eq!(client.upstream_app_url(&channel, &reply_id, None), None);
        *client.team_id.lock().expect("team slot") = Some("T0123ABCD".to_owned());
        assert_eq!(
            client.upstream_app_url(&channel, &root_id, None),
            Some(
                "slack://channel?team=T0123ABCD&id=C0123ABCD&message=1700000000.000100".to_owned()
            )
        );
        let thread = MessageThread {
            class: None,
            system: None,
            hue: None,
            display_name: None,
            summary: None,
            root_message_id: Some(root_id.clone()),
            id: "1700000000.000100".to_owned(),
            is_root: false,
            broadcast: false,
            reply_count: None,
            reply_count_exact: false,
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
        assert_eq!(
            client.upstream_app_url(&channel, &reply_id, Some(&thread)),
            Some(
                "slack://channel?team=T0123ABCD&id=C0123ABCD&message=1700000060.000200\
                 &thread_ts=1700000000.000100"
                    .to_owned()
            )
        );
    }

    #[tokio::test]
    async fn only_slack_itself_is_readable_and_only_once_a_key_came_back() {
        // `#465 replication-c6-op-key-marker`. A message as a read returns it with our metadata,
        // and one with another party's.
        let ours = Raw::parse(serde_json::json!({
            "ts": "1700000000.000100", "user": "U0ADA", "text": "on it",
            "user_profile": {"display_name": "Ada"},
            "metadata": {"event_type": OP_KEY_EVENT_TYPE, "event_payload": {"op_key": "k.1"}},
        }))
        .expect("raw");
        let channel = ChannelId("C0123ABCDE".to_owned());
        for (base, readable_after) in [
            ("https://slack.com/api", true),
            ("https://slack.example/api", false),
        ] {
            let client = client_at(base);
            let before = client.op_key_carrier(&channel);
            assert!(before.carried && !before.readable, "{base}: {before:?}");
            let read = client.messages(&channel, std::slice::from_ref(&ours)).await;
            assert_eq!(read[0].op_key.as_deref(), Some("k.1"));
            assert_eq!(
                client.op_key_carrier(&channel).readable,
                readable_after,
                "{base}: a bridge that echoes some keys is still not readable"
            );
        }
        assert_eq!(
            op_key_of(
                &serde_json::json!({"metadata": {"event_type": "vibe_talk_post",
            "event_payload": {"op_key": "theirs"}}})
            ),
            None
        );
    }

    #[test]
    fn a_broadcast_reply_carries_the_marker_and_an_ordinary_one_does_not() {
        // `#1165 reply-count-broadcast-only`. Slack's own subtype says a thread reply was also
        // sent to the channel; it reaches the page as the thread record's broadcast marker, and
        // nothing without the subtype carries it.
        let channel = ChannelId("C0123ABCDE".to_owned());
        let resolved = std::collections::HashMap::new();
        let channels = std::collections::HashMap::new();
        for (extra, broadcast) in [
            (serde_json::json!({"subtype": "thread_broadcast"}), true),
            (serde_json::json!({}), false),
        ] {
            let mut value = serde_json::json!({
                "ts": "1700000060.000200", "thread_ts": "1700000000.000100",
                "user": "U0ADA", "text": "also in the channel",
            });
            value
                .as_object_mut()
                .expect("object")
                .extend(extra.as_object().expect("extra").clone());
            let message = Raw::parse(value)
                .expect("raw")
                .to_message(&channel, &resolved, &channels, None)
                .expect("message");
            assert_eq!(message.thread.expect("thread").broadcast, broadcast);
        }
        // Absent on the wire is not broadcast: a copy an older server filed reads back unmarked.
        let filed: crate::threads::MessageThread = serde_json::from_str(
            "{\"id\":\"1700000000.000100\",\"root_message_id\":null,\"is_root\":false,\"reply_count\":null,\"reply_count_exact\":false}",
        )
        .expect("an older copy");
        assert!(!filed.broadcast);
    }

    #[tokio::test]
    async fn a_reply_names_its_parent_in_our_metadata_and_a_read_draws_it_as_a_reply() {
        // `#934 voice-page-reply-parent-arrow`. Slack has no reply pointer: a reply vibe-talk posts
        // names its parent in our metadata, beside its operation key, and a read that returns the
        // metadata gives it back as `reply_to`.
        let parent = MessageId("1700000000000100".to_owned());
        let filed: Value = serde_json::from_str(
            &post_metadata(Some("k.1"), Some(&parent), false).expect("metadata for a keyed reply"),
        )
        .expect("JSON");
        assert_eq!(filed["event_type"], OP_KEY_EVENT_TYPE);
        assert_eq!(filed["event_payload"]["op_key"], "k.1");
        assert_eq!(filed["event_payload"]["reply_to"], parent.0.as_str());
        let unkeyed: Value = serde_json::from_str(
            &post_metadata(None, Some(&parent), false).expect("metadata for a reply"),
        )
        .expect("JSON");
        assert!(unkeyed["event_payload"].get("op_key").is_none());
        // A bridge in front of Slack refuses the post outright unless its metadata is an object
        // of exactly `event_type` (text) and `event_payload` (an object), within 8 KB.
        for metadata in [&filed, &unkeyed] {
            let fields = metadata.as_object().expect("an object");
            assert_eq!(fields.len(), 2, "{metadata}");
            assert!(fields["event_type"].is_string(), "{metadata}");
            assert!(fields["event_payload"].is_object(), "{metadata}");
            assert!(metadata.to_string().len() < 8 * 1024, "{metadata}");
        }
        assert_eq!(
            post_metadata(None, None, false),
            None,
            "a plain unkeyed post carried metadata"
        );
        let read = Raw::parse(serde_json::json!({
            "ts": "1700000001.000200", "thread_ts": "1700000000.000100", "user": "U0ADA",
            "text": "on it", "user_profile": {"display_name": "Ada"}, "metadata": filed,
        }))
        .expect("raw");
        let channel = ChannelId("C0123ABCDE".to_owned());
        let messages = client()
            .messages(&channel, std::slice::from_ref(&read))
            .await;
        assert_eq!(
            messages[0].reply_to.as_ref(),
            Some(&parent),
            "the read lost what the reply answers"
        );
        // Another app's metadata, or ours without a parent, names none.
        assert_eq!(
            reply_to_of(
                &serde_json::json!({"metadata": {"event_type": "vibe_talk_post",
                "event_payload": {"reply_to": "1"}}})
            ),
            None
        );
        assert_eq!(
            reply_to_of(
                &serde_json::json!({"metadata": {"event_type": OP_KEY_EVENT_TYPE,
                "event_payload": {"op_key": "k.2"}}})
            ),
            None
        );
    }

    // #2629: a bridge reply carrying only `reply_to` (no operation key) reads
    // back as a reply, stays inert for op matching, and classes as no
    // transcript, exactly as an unmarked reply does.
    #[test]
    fn a_bridge_reply_to_only_metadata_reads_as_a_reply_and_classes_as_before() {
        let value = serde_json::json!({"metadata": {
            "event_type": OP_KEY_EVENT_TYPE,
            "event_payload": {"reply_to": "1174109840998400100"}}});
        assert_eq!(
            reply_to_of(&value),
            Some(MessageId("1174109840998400100".to_owned()))
        );
        assert_eq!(op_key_of(&value), None);
        assert_eq!(crate::transcripts::class_of_metadata(&value), None);
    }

    #[tokio::test]
    async fn a_relay_reply_carries_only_reply_to_and_reads_back_as_that_reply() {
        // `#2630 vibe-talk-reply-to-back-arrow` / `#2629`: a relay reply files exactly
        // {event_type: vibe_talk_op_key, event_payload: {reply_to}} — no operation key —
        // and the read surfaces it as the reply's parent, inert for key matching and
        // transcript classing, so the page draws the back-arrow (`#204`).
        let read = Raw::parse(serde_json::json!({
            "ts": "1700000001.000200", "thread_ts": "1700000000.000100", "user": "U0ADA",
            "text": "on it", "user_profile": {"display_name": "Ada"},
            "metadata": {"event_type": OP_KEY_EVENT_TYPE,
                "event_payload": {"reply_to": "1174109840998400100"}},
        }))
        .expect("raw");
        let channel = ChannelId("C0123ABCDE".to_owned());
        let messages = client()
            .messages(&channel, std::slice::from_ref(&read))
            .await;
        assert_eq!(
            messages[0].reply_to,
            Some(MessageId("1174109840998400100".to_owned()))
        );
        assert_eq!(messages[0].op_key, None);
        assert_eq!(
            crate::transcripts::class_of_metadata(&serde_json::json!({
                "metadata": {"event_type": OP_KEY_EVENT_TYPE,
                    "event_payload": {"reply_to": "1174109840998400100"}}
            })),
            None,
            "transcript classing changed for a relay reply"
        );
    }

    #[test]
    fn a_raw_post_marks_its_metadata_beside_key_and_parent_and_readers_ignore_it() {
        // `#1136 raw-message-bridge`. The marker is one more key inside the same
        // `event_payload`, under the same `event_type`: no new metadata shape for a bridge in
        // front of Slack to refuse, and the key and parent readers keep working.
        let parent = MessageId("1700000000000100".to_owned());
        let filed: Value = serde_json::from_str(
            &post_metadata(Some("k.1"), Some(&parent), true).expect("metadata for a raw reply"),
        )
        .expect("JSON");
        assert_eq!(filed["event_type"], OP_KEY_EVENT_TYPE);
        assert_eq!(filed["event_payload"]["op_key"], "k.1");
        assert_eq!(filed["event_payload"]["reply_to"], parent.0.as_str());
        assert_eq!(filed["event_payload"]["raw"], true);
        let fields = filed.as_object().expect("an object");
        assert_eq!(fields.len(), 2, "{filed}");
        assert!(fields["event_type"].is_string(), "{filed}");
        assert!(fields["event_payload"].is_object(), "{filed}");
        assert!(filed.to_string().len() < 8 * 1024, "{filed}");
        // A raw post with neither key nor parent still files metadata, holding only the marker.
        let bare: Value = serde_json::from_str(
            &post_metadata(None, None, true).expect("metadata for a bare raw post"),
        )
        .expect("JSON");
        assert_eq!(bare["event_payload"]["raw"], true);
        assert!(bare["event_payload"].get("op_key").is_none());
        assert!(bare["event_payload"].get("reply_to").is_none());
        // Not raw is exactly the metadata of before: no `raw` key at all.
        let plain: Value = serde_json::from_str(
            &post_metadata(Some("k.1"), Some(&parent), false).expect("metadata for a reply"),
        )
        .expect("JSON");
        assert!(plain["event_payload"].get("raw").is_none(), "{plain}");
        // The existing readers see through the extra key unchanged.
        let read = serde_json::json!({"metadata": filed});
        assert_eq!(op_key_of(&read).as_deref(), Some("k.1"));
        assert_eq!(reply_to_of(&read).as_ref(), Some(&parent));
    }

    #[test]
    fn a_slack_error_code_is_read_back_out_of_the_failure_it_became() {
        let client = client();
        let scoped = client.slack_error(
            "conversations.mark",
            "missing_scope",
            &serde_json::json!({"ok": false, "error": "missing_scope", "needed": "groups:write"}),
        );
        assert_eq!(
            HttpSlackClient::slack_error_code(&scoped, "conversations.mark"),
            Some(("missing_scope", Some("groups:write")))
        );
        let wrapped = client
            .slack_error("conversations.info", "unknown_method", &Value::Null)
            .with_provider("Slack");
        assert_eq!(
            HttpSlackClient::slack_error_code(&wrapped, "conversations.info"),
            Some(("unknown_method", None))
        );
        assert_eq!(
            HttpSlackClient::slack_error_code(&wrapped, "conversations.mark"),
            None,
            "another method's answer is not this one's"
        );
        assert_eq!(
            HttpSlackClient::slack_error_code(
                &ChatError::Transport("reset".to_owned()),
                "conversations.mark"
            ),
            None
        );
    }

    /// `#3218 slack-internal-error-send`: Slack failing on its own side is not a
    /// refusal. It maps to a transient 503, so a send goes through the uncertain
    /// path (checked upstream before any retry) and a read serves its dated copy,
    /// while a request Slack really refuses stays a 400.
    #[test]
    fn an_internal_error_is_transient_not_a_refusal() {
        let client = client();
        for code in UNAVAILABLE {
            let error = client
                .slack_error("chat.postMessage", code, &Value::Null)
                .with_provider("Slack");
            assert!(error.is_transient(), "{code} was not transient: {error}");
            assert!(
                error.may_have_delivered(),
                "{code} did not leave the send uncertain: {error}"
            );
        }
        let refused = client
            .slack_error("chat.postMessage", "msg_too_long", &Value::Null)
            .with_provider("Slack");
        assert!(!refused.is_transient(), "a real refusal went transient");
        assert!(!refused.may_have_delivered());
    }

    /// `#208 persistent-cache`: the message cache reads Slack's code back out of the failure this
    /// client makes ([`crate::cache::access::classify`]) to decide whether access to a channel or
    /// a thread is lost, or the credential refused. The two sides are pinned together here, so a
    /// change to the body's shape fails this test rather than a cache in production.
    #[test]
    fn the_message_cache_reads_back_the_code_a_slack_failure_carries() {
        use crate::cache::access::{slack_code, Dialect, Signal};
        let classify = |op: &str, thread: Option<&str>, error: &ChatError| {
            crate::cache::access::classify(Dialect::Slack, op, thread, error)
        };
        let client = client();
        let failure = |method: &str, code: &str| {
            client
                .slack_error(
                    method,
                    code,
                    &serde_json::json!({"ok": false, "error": code, "needed": "channels:history"}),
                )
                .with_provider("Slack")
        };
        for code in UNAUTHORIZED
            .iter()
            .chain(FORBIDDEN.iter())
            .chain(NOT_FOUND.iter())
            .chain(["invalid_cursor"].iter())
        {
            let error = failure("conversations.history", code);
            let ChatError::Status { body, .. } = error.cause() else {
                panic!("{code}: a status");
            };
            assert_eq!(slack_code(body), Some(*code), "{body}");
        }

        for (code, revoked) in [
            ("not_authed", false),
            ("invalid_auth", false),
            ("token_expired", false),
            ("account_inactive", true),
            ("token_revoked", true),
        ] {
            assert_eq!(
                classify("post_message", None, &failure("chat.postMessage", code)),
                Signal::CredentialRefused { revoked },
                "{code}"
            );
        }
        let lost = |thread: Option<&str>| Signal::ChannelLost {
            thread: thread.map(str::to_owned),
        };
        assert_eq!(
            classify(
                "fetch_timeline",
                None,
                &failure("conversations.history", "channel_not_found")
            ),
            lost(None)
        );
        assert_eq!(
            classify(
                "fetch_page",
                None,
                &failure("conversations.history", "not_in_channel")
            ),
            lost(None)
        );
        let root = "1700000000.000100";
        assert_eq!(
            classify(
                "fetch_timeline",
                Some(root),
                &failure("conversations.replies", "thread_not_found")
            ),
            lost(Some(root))
        );
        for code in [
            "message_not_found",
            "user_not_found",
            "missing_scope",
            "not_allowed_token_type",
            "restricted_action",
            "is_archived",
            "access_denied",
            "no_permission",
            "invalid_cursor",
        ] {
            assert_eq!(
                classify(
                    "fetch_timeline",
                    None,
                    &failure("conversations.history", code)
                ),
                Signal::Excluded,
                "{code}"
            );
        }
    }
}
