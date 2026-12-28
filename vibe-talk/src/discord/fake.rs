//! An in-memory Discord stand-in for tests and for local development.
//!
//! It is not a mock that agrees with whatever it is asked. It shares the real client's request
//! validation ([`super::http::post_request`]) and the real client's ordering contract, so a test
//! written against it exercises the same refusals and the same oldest-first normalization that
//! production code takes. The binary never constructs one unless `--fake-discord` is passed, and
//! that flag logs a warning on every startup.
//!
//! # It must be able to say no
//!
//! A fake that answers every fetch with an empty success cannot fail a reachability check, so any
//! check written against it would be self-certifying — green here and worth nothing about the real
//! client. So this fake tracks which channels it actually *has*: a channel is known once it has
//! been seeded or explicitly registered, and a fetch or post aimed at any other id answers the way
//! Discord answers for a channel a bot cannot see — HTTP 404, `Unknown Channel`, code 10003. That
//! is what makes [`crate::probe`] a real check when it runs against this fake.
//!
//! # It must be able to say "not so fast"
//!
//! For the same reason it can 404, it can **429**. [`FakeDiscord::rate_limit_next`] queues
//! Discord's own rate-limit answer — the JSON body with `retry_after` in fractional seconds and a
//! `global` flag — and [`FakeDiscord::set_bucket`] makes its successful answers carry Discord's
//! `X-RateLimit-*` accounting. Both go through the SAME [`super::ratelimit::RateLimiter`] the live
//! client uses, so a test written here exercises production's waiting, its bucket bookkeeping and
//! its loud exhaustion rather than a second implementation of them.
//!
//! What it is not is evidence about live Discord. The header names and the body shape are from the
//! documentation; the first real 429 will be the first real 429.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;

use super::ratelimit::{Attempt, Headers, RateLimit, RateLimiter, RetryPolicy};
#[cfg(test)]
use crate::chat::ChatError as DiscordError;
use crate::chat::{ChatClient, ChatError, ChatIdentity, RegisteredChannel};
use crate::config::DEFAULT_DISCORD_API_BASE;
use crate::directory::{DirectoryEntry, DirectoryPage, DirectoryRequest};
use crate::model::{sort_oldest_first, ChannelId, Message, MessageId, Reaction, UserId};

/// The bot user id [`FakeDiscord`] answers `GET /users/@me` with.
pub const FAKE_BOT_USER_ID: &str = "3000000000000000001";
/// The bot username [`FakeDiscord`] answers `GET /users/@me` with.
pub const FAKE_BOT_USERNAME: &str = "vibe-talk-fake-bot";

/// A message this fake was asked to post.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostedMessage {
    /// Channel the post was aimed at.
    pub channel: ChannelId,
    /// Body that was posted.
    pub content: String,
    /// Message being replied to, when any.
    pub reply_to: Option<MessageId>,
}

/// In-memory Discord.
#[derive(Debug, Default)]
pub struct FakeDiscord {
    state: Mutex<State>,
    /// The real rate-limit engine, not a stand-in for it. See the module documentation.
    limiter: RateLimiter,
}

/// How an armed post fails; see [`FakeDiscord::fail_post_after`] and its siblings.
#[derive(Debug)]
enum PostFailure {
    /// The request never completed.
    Transport(String),
    /// Discord refused it with this status and body: certainly not posted.
    Status(u16, String),
    /// Discord posted it, and the answer was then lost.
    AnswerLost(String),
}

#[derive(Debug, Default)]
struct State {
    /// Keep no reply pointer on a post, as Slack keeps none. `#934 voice-page-reply-parent-arrow`.
    pointerless: bool,
    /// Whether a test fixture has seeded thread-bearing messages, at which
    /// point this fake advertises the timeline views it now serves (`#1843`).
    threading_enabled: bool,
    /// Whether a page of a channel leaves its threads' replies out, as Discord's own does.
    replies_apart: bool,
    /// The threads whose roots a fixture gave an exact reply count (`#2385`,
    /// [`FakeDiscord::count_thread_replies`]): each reply seeded in one of
    /// them raises its root's count by one. Every other thread's root carries
    /// no count, as before.
    counted_threads: BTreeSet<String>,
    /// Channels that contain only threads (`#2858`), the title each thread opened
    /// there was given (by thread id, so a summary's title is not its root's text),
    /// and the containers whose thread creation the bot has no permission for.
    thread_containers: BTreeSet<ChannelId>,
    thread_titles: BTreeMap<String, String>,
    refuse_thread_creation: BTreeSet<ChannelId>,
    known: BTreeSet<ChannelId>,
    fetches: usize,
    messages: Vec<Message>,
    posted: Vec<PostedMessage>,
    channel_registration_enabled: bool,
    registered_channel: Option<RegisteredChannel>,
    registration_calls: Vec<(String, String)>,
    registration_delay: Option<Duration>,
    /// How long a reachability probe takes before it answers. `#2949
    /// vibe-talk-channel-add-slow-slack-timeout`.
    probe_delay: Option<Duration>,
    registrations_in_flight: usize,
    max_registrations_in_flight: usize,
    unregistration_calls: Vec<ChannelId>,
    /// The channel directory, when this fake offers one. `#19 channel-browser`.
    directory: Option<Vec<DirectoryEntry>>,
    /// A status the next directory read answers with instead of a page.
    directory_status: Option<(u16, String)>,
    /// Whether the directory claims to have stopped early.
    directory_truncated: bool,
    /// Whether the directory claims more listing is still being walked (`#2963`).
    directory_partial: bool,
    /// Whether the directory answers pending (`#3201`).
    directory_pending: bool,
    /// The date the directory claims its listing was read at (`#2963`).
    directory_as_of_ms: Option<i64>,
    directory_calls: Vec<DirectoryRequest>,
    /// Times the server said its list of channels changed. `#371 channel-search-hash`.
    directory_forgotten: usize,
    directory_refreshes: usize,
    directory_refresh_gate: Option<std::sync::Arc<tokio::sync::Semaphore>>,
    upstream_read_marks_enabled: bool,
    upstream_read_marks: Vec<(ChannelId, MessageId)>,
    /// `#300 reply-marks-read`: queued failures for the owner's mark, and an optional gate a test
    /// holds to keep one in flight. A failed or held mark is still recorded as asked.
    upstream_read_mark_failures: VecDeque<ChatError>,
    upstream_read_mark_gate: Option<std::sync::Arc<tokio::sync::Semaphore>>,
    /// What each channel's read marker covers, where a test said ([`crate::chat::UpstreamReadScope::Channel`]
    /// otherwise: this fake's channels are whole channels), every ask in order, and queued failures
    /// for the next asks.
    upstream_read_scopes: BTreeMap<ChannelId, crate::chat::UpstreamReadScope>,
    upstream_read_scope_asks: Vec<ChannelId>,
    upstream_read_scope_failures: VecDeque<ChatError>,
    /// `#232 upstream-mark-read`: whether automatic clearing is offered, every call in order as
    /// `(channel, through, dry_run)`, each channel's provider cursor, queued failures, and an
    /// optional gate a test holds to keep a call in flight.
    upstream_clear_enabled: bool,
    upstream_clears: Vec<(ChannelId, MessageId, bool)>,
    upstream_cursors: BTreeMap<ChannelId, String>,
    upstream_clear_failures: VecDeque<ChatError>,
    upstream_clear_gate: Option<std::sync::Arc<tokio::sync::Semaphore>>,
    upstream_clear_flips_dry_run: bool,
    /// Whether posts go with their mention syntax defused, as a Google Chat bridge's do. `#445
    /// gchat-mention-defuse`.
    defuses_mentions: bool,
    /// How this fake carries a post's operation key ([`FakeDiscord::carry_op_keys`]), and the
    /// message each key it carried posted, in order. `#465 replication-c6-op-key-marker`.
    op_key_carrier: crate::chat::OpKeyCarrier,
    keyed_posts: Vec<(String, MessageId)>,
    next_id: u64,
    /// Author display name -> snowflake, so one author keeps one id and two authors never share
    /// one. A fake that handed every author the same id would let a test pass while the server
    /// mentioned the wrong person.
    authors: BTreeMap<String, UserId>,
    fail_with: Option<String>,
    /// A post that fails once this many messages have been posted in all, and how: the middle of
    /// a long message, which `fail_with` cannot reach because the first part takes it.
    fail_post_at: Option<(usize, PostFailure)>,
    /// Whether this fake's account has revoked the token it is being called with.
    ///
    /// Sticky rather than one-shot, unlike `fail_with`: a revoked credential does not heal on the
    /// next request, and a fake whose 401 cleared itself would let a caller that simply retries
    /// past a bad token look correct.
    token_revoked: bool,
    /// The account `identity` answers as, when a test moved it (`#2962`).
    identity_id: Option<String>,
    /// What this fake knows about the account it posts as (`#3470`).
    self_account: SelfAccount,
    /// The credential material the fingerprint is made from (`#2962`): rotating it
    /// models a token rotation; `None` is the fake's standing token.
    credential_material: Option<String>,
    /// Transport failures queued for `identity` (`#2962`): consumed one per ask.
    identity_failures: std::collections::VecDeque<ChatError>,
    /// Queued rate-limit answers. Each one is spent by the next request that is actually SENT, so
    /// a request the limiter held back does not consume one.
    rate_limits: VecDeque<RateLimit>,
    /// Queued per-channel rate-limit answers for page fetches (`#3215 delivery-latency`):
    /// one channel's bucket, spent only by a sent fetch of that channel.
    channel_rate_limits: BTreeMap<ChannelId, VecDeque<RateLimit>>,
    /// Sent page fetches by channel, beside `fetches` in all.
    fetches_by_channel: BTreeMap<ChannelId, usize>,
    /// The `X-RateLimit-*` accounting successful answers carry, when a test asked for any.
    bucket_headers: Headers,
}

/// The account this fake posts as, in the real client's own facts rather
/// than as a [`crate::chat::SelfAuthor`] a test could set to a state that
/// client can't be in (`#3470` delta review).
///
/// The real client reads `self_author_id` from its token alone, takes
/// `self_author` from the token and then from an identity read that already
/// landed, and calls what's left pending only where it's Discord itself (or
/// native); a bridge's is unavailable, since nothing promises its
/// `/users/@me` will name an account. This fake used to claim to be Discord
/// itself beside a known posting identity while answering `Unavailable`
/// from the trait's default, which is none of those states, so no fixture
/// through it could reach the pending gate or the learned shape surfacing
/// now depends on.
#[derive(Debug)]
struct SelfAccount {
    /// The account the token itself carries, where it carries one.
    token_id: Option<String>,
    /// The account an identity read taught it, where one has landed.
    posting: Option<ChatIdentity>,
    /// Whether this fake talks to Discord's own API. A bridge fake stands
    /// for the real client's bridge or threads-off shape against a bridge's
    /// address, so there's no native leg to make its account pending.
    discord_itself: bool,
}

impl Default for SelfAccount {
    /// Discord itself, with the identity check startup spawns already
    /// landed: the token carries nothing, and the posting identity answers.
    /// That's the state a running server is usually in, and it's what the
    /// fake's standing `posting_identity` always claimed.
    fn default() -> Self {
        Self {
            token_id: None,
            posting: Some(ChatIdentity {
                id: FAKE_BOT_USER_ID.to_owned(),
                username: FAKE_BOT_USERNAME.to_owned(),
                workspace: None,
            }),
            discord_itself: true,
        }
    }
}

impl FakeDiscord {
    /// An empty fake.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty fake whose rate-limit budget is `policy` rather than production's.
    ///
    /// Tests that need EXHAUSTION reachable use this; everything else takes the real bounds, so
    /// the ordinary suite is measuring the ordinary policy.
    #[must_use]
    pub fn with_retry_policy(policy: RetryPolicy) -> Self {
        Self {
            state: Mutex::new(State::default()),
            limiter: RateLimiter::with_policy(policy),
        }
    }

    /// The rate-limit engine this fake shares with the live client.
    #[must_use]
    pub fn limiter(&self) -> &RateLimiter {
        &self.limiter
    }

    /// Answer the next `count` requests with Discord's own 429, asking for `retry_after`.
    ///
    /// `global` picks which kind: a per-route bucket limit, or the whole-token one that stops
    /// every channel at once. Queued rather than sticky, so a test can say "rate-limited twice,
    /// then fine" and watch the retry actually clear it.
    pub fn rate_limit_next(&self, count: usize, retry_after: Duration, global: bool) {
        let mut state = self.lock();
        for _ in 0..count {
            state.rate_limits.push_back(RateLimit {
                retry_after,
                global,
                bucket: None,
                scope: Some(if global { "global" } else { "user" }.to_owned()),
            });
        }
    }

    /// Answer the next `count` sent page fetches of `channel` alone with a per-route 429
    /// asking for `retry_after` (`#3215 delivery-latency`).
    pub fn rate_limit_channel_next(
        &self,
        channel: &ChannelId,
        count: usize,
        retry_after: Duration,
    ) {
        let mut state = self.lock();
        let queue = state
            .channel_rate_limits
            .entry(channel.clone())
            .or_default();
        for _ in 0..count {
            queue.push_back(RateLimit {
                retry_after,
                global: false,
                bucket: None,
                scope: Some("user".to_owned()),
            });
        }
    }

    /// Make successful answers carry Discord's bucket accounting.
    ///
    /// `remaining: 0` is Discord saying the next request on this bucket is going to be rejected;
    /// the limiter is expected to wait `reset_after` out rather than spend it.
    pub fn set_bucket(&self, remaining: u64, reset_after: Duration) {
        self.lock().bucket_headers = Headers::new()
            .with("x-ratelimit-remaining", &remaining.to_string())
            .with(
                "x-ratelimit-reset-after",
                &format!("{:.3}", reset_after.as_secs_f64()),
            );
    }

    /// Declare that this fake has `channel`, without putting anything in it.
    ///
    /// The counterpart of a real bot having been invited to a channel that happens to be empty.
    /// Anything not registered — and not seeded — is answered exactly as Discord answers for a
    /// channel a bot cannot see.
    pub fn register_channel(&self, channel: &ChannelId) {
        self.lock().known.insert(channel.clone());
    }

    /// Enable provider-managed channel registration and choose the bridge's response.
    pub fn enable_channel_registration(&self, channel: &ChannelId, created: bool, writable: bool) {
        let mut state = self.lock();
        state.channel_registration_enabled = true;
        state.known.insert(channel.clone());
        state.registered_channel = Some(RegisteredChannel {
            id: channel.clone(),
            created,
            writable,
        });
    }

    /// Offer a channel directory, listed in this order. `#19 channel-browser`.
    ///
    /// Filtering is a case-insensitive substring of the name, and cursors are the offset of the next
    /// entry, which is all a test needs to walk pages. Discovery is only offered with registration,
    /// as the real bridge client does.
    pub fn enable_channel_directory(&self, entries: Vec<DirectoryEntry>, truncated: bool) {
        let mut state = self.lock();
        state.directory = Some(entries);
        state.directory_truncated = truncated;
    }

    /// Offer directory pages as partial, dated answers (`#2963`).
    pub fn set_directory_partial(&self, partial: bool, as_of_ms: Option<i64>) {
        let mut state = self.lock();
        state.directory_partial = partial;
        state.directory_as_of_ms = as_of_ms;
    }

    /// Answer directory pages pending (`#3201`): the computed entries as the
    /// held prefix, partial, no cursor, not truncated, by contract.
    pub fn set_directory_pending(&self, pending: bool) {
        self.lock().directory_pending = pending;
    }

    /// Answer the next directory read with this HTTP status and body.
    pub fn fail_next_directory(&self, status: u16, body: &str) {
        self.lock().directory_status = Some((status, body.to_owned()));
    }

    /// Directory requests received, in call order.
    #[must_use]
    pub fn directory_calls(&self) -> Vec<DirectoryRequest> {
        self.lock().directory_calls.clone()
    }

    /// Times [`ChatClient::forget_channel_directory`] was called.
    #[must_use]
    pub fn directory_forgotten(&self) -> usize {
        self.lock().directory_forgotten
    }

    /// Directory refreshes and warms begun (`#3201`).
    #[must_use]
    pub fn directory_refreshes(&self) -> usize {
        self.lock().directory_refreshes
    }

    /// Hold directory refreshes until the gate is given permits (`#3201`).
    pub fn hold_directory_refreshes(&self) -> std::sync::Arc<tokio::sync::Semaphore> {
        let gate = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
        self.lock().directory_refresh_gate = Some(std::sync::Arc::clone(&gate));
        gate
    }

    /// Keep no reply pointer on what is posted from now on, as Slack keeps none: a reply comes back,
    /// and reads back, as a loose message. `#934 voice-page-reply-parent-arrow`.
    pub fn keep_no_reply_pointers(&self) {
        self.lock().pointerless = true;
    }

    /// Delay each managed registration response, allowing concurrency tests to force overlap.
    pub fn set_channel_registration_delay(&self, delay: Duration) {
        self.lock().registration_delay = Some(delay);
    }

    /// Delay each reachability probe's answer, as a provider queueing the read would.
    /// `#2949 vibe-talk-channel-add-slow-slack-timeout`.
    pub fn set_probe_delay(&self, delay: Duration) {
        self.lock().probe_delay = Some(delay);
    }

    /// Most simultaneous managed registration calls observed by this fake.
    #[must_use]
    pub fn max_registrations_in_flight(&self) -> usize {
        self.lock().max_registrations_in_flight
    }

    /// Provider-neutral source and label pairs sent to registration, in call order.
    #[must_use]
    pub fn registration_calls(&self) -> Vec<(String, String)> {
        self.lock().registration_calls.clone()
    }

    /// Channel ids sent to provider unregistration, in call order.
    #[must_use]
    pub fn unregistration_calls(&self) -> Vec<ChannelId> {
        self.lock().unregistration_calls.clone()
    }

    /// Enable the optional provider read cursor for a test that exercises that capability.
    pub fn enable_upstream_read_marks(&self) {
        self.lock().upstream_read_marks_enabled = true;
    }

    /// Provider read boundaries asked of this fake, in call order: every call that reached the
    /// provider, the ones it then failed included.
    #[must_use]
    pub fn upstream_read_marks(&self) -> Vec<(ChannelId, MessageId)> {
        self.lock().upstream_read_marks.clone()
    }

    /// Make the next upstream read mark fail with `error`, after it is recorded as asked.
    pub fn fail_upstream_read_mark_next(&self, error: ChatError) {
        self.lock().upstream_read_mark_failures.push_back(error);
    }

    /// Hold every upstream read mark until the returned semaphore is given a permit per call, so a
    /// test can keep one in flight while another arrives.
    pub fn hold_upstream_read_marks(&self) -> std::sync::Arc<tokio::sync::Semaphore> {
        let gate = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
        self.lock().upstream_read_mark_gate = Some(std::sync::Arc::clone(&gate));
        gate
    }

    /// Say what `channel`'s read marker covers: [`crate::chat::UpstreamReadScope::Wider`] for a
    /// channel registered as one thread of a larger space, as a bridge's timeline names it.
    /// `#300 reply-marks-read`.
    pub fn set_upstream_read_scope(
        &self,
        channel: &ChannelId,
        scope: crate::chat::UpstreamReadScope,
    ) {
        self.lock()
            .upstream_read_scopes
            .insert(channel.clone(), scope);
    }

    /// Every channel this fake was asked the read marker's scope of, in call order.
    #[must_use]
    pub fn upstream_read_scope_asks(&self) -> Vec<ChannelId> {
        self.lock().upstream_read_scope_asks.clone()
    }

    /// Make the next ask of a read marker's scope fail with `error`, after it is recorded.
    pub fn fail_upstream_read_scope_next(&self, error: ChatError) {
        self.lock().upstream_read_scope_failures.push_back(error);
    }

    /// A seeded message, as this fake would answer for it, or `None` when it holds none by that id.
    #[must_use]
    pub fn message(&self, id: &MessageId) -> Option<Message> {
        self.lock()
            .messages
            .iter()
            .find(|message| &message.id == id)
            .cloned()
    }

    /// Offer automatic upstream clearing. `#232 upstream-mark-read`.
    pub fn enable_upstream_clear(&self) {
        self.lock().upstream_clear_enabled = true;
    }

    /// Every automatic clear asked of this fake, in call order, as `(channel, through, dry_run)`.
    /// Failed and dry-run calls included: this is what was ASKED.
    #[must_use]
    pub fn upstream_clears(&self) -> Vec<(ChannelId, MessageId, bool)> {
        self.lock().upstream_clears.clone()
    }

    /// The provider's read cursor for `channel`, as an instant, when it has one.
    #[must_use]
    pub fn upstream_cursor(&self, channel: &ChannelId) -> Option<String> {
        self.lock().upstream_cursors.get(channel).cloned()
    }

    /// Put the provider's read cursor somewhere, as the owner reading natively would.
    pub fn set_upstream_cursor(&self, channel: &ChannelId, at: &str) {
        self.lock()
            .upstream_cursors
            .insert(channel.clone(), at.to_owned());
    }

    /// Make the next automatic clear fail with `error`. Queued: each call spends one.
    pub fn fail_upstream_clear_next(&self, error: ChatError) {
        self.lock().upstream_clear_failures.push_back(error);
    }

    /// Answer every automatic clear with the opposite of the dry run asked for, as a bridge that
    /// does not keep the contract would. The cursor still moves only for a real push.
    pub fn flip_upstream_dry_run_answers(&self) {
        self.lock().upstream_clear_flips_dry_run = true;
    }

    /// Say that posts here go with their mention syntax defused, as a Google Chat bridge's do.
    /// `#445 gchat-mention-defuse`.
    pub fn defuse_mentions(&self) {
        self.lock().defuses_mentions = true;
    }

    /// Hold every automatic clear until the returned semaphore is given a permit per call, so a
    /// test can keep one in flight while it does something else.
    pub fn hold_upstream_clears(&self) -> std::sync::Arc<tokio::sync::Semaphore> {
        let gate = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
        self.lock().upstream_clear_gate = Some(std::sync::Arc::clone(&gate));
        gate
    }

    /// Seed a message into a channel, registering the channel as a side effect. Returns its
    /// assigned snowflake.
    pub fn seed(&self, channel: &ChannelId, author: &str, content: &str) -> MessageId {
        let mut state = self.lock();
        state.known.insert(channel.clone());
        state.next_id += 1;
        let seq = state.next_id;
        // Start well above 0 so ids are snowflake-shaped and exercise numeric ordering.
        let id = MessageId(format!("{}", 1_000_000_000_000_000_000_u64 + seq));
        let next_author = 2_000_000_000_000_000_000_u64 + state.authors.len() as u64 + 1;
        let author_id = state
            .authors
            .entry(author.to_owned())
            .or_insert_with(|| UserId(next_author.to_string()))
            .clone();
        state.messages.push(Message {
            system: None,
            edited_timestamp: None,
            thread: None,
            id: id.clone(),
            channel_id: channel.clone(),
            author: author.to_owned(),
            author_id,
            author_is_bot: author.ends_with("-bot"),
            // One minute apart from 12:00, rolling into the next hours, so
            // timestamps rise with the ids as Discord's do. A clock that
            // wraps (`seq % 60`) makes a step back framed by the cursor
            // row's time read newer rows as older and never advance. The
            // `+00:00` spelling is Discord's own; `iso_from_ms` renders
            // `Z`, which the exact-instant tests rightly refuse.
            timestamp: format!("2026-08-18T{:02}:{:02}:00+00:00", 12 + seq / 60, seq % 60),
            // Empty for the same reason the real client leaves it empty: this layer knows nothing
            // about the operator's zone. A fake that pre-filled it would let a test pass with
            // `ops::stamp` deleted. See `crate::model::Message::spoken_time`.
            spoken_time: String::new(),
            // Empty, and for the stronger form of the same reason: a fake that pre-filled the
            // spoken body would let every test pass with the preparation gone.
            spoken_content: String::new(),
            content_html: String::new(),
            noise: false,
            bridge_warning: false,
            labels: Vec::new(),
            plain_labels: Vec::new(),
            manual_labels: Vec::new(),
            // Seeding an ordinary message. `seed_reply` is how a fixture makes one that answers
            // another, and it is a separate call so that "this is a reply" is always something a
            // test said out loud rather than something it inherited.
            reply_to: None,
            content: content.to_owned(),
            reactions: None,
            heading: None,
            mentions: Vec::new(),
            upstream_url: None,
            upstream_app_url: None,
            op_key: None,
            observed_ms: None,
            sent_refs: Vec::new(),
            sent_vestigial: false,
        });
        id
    }

    /// Make an already-seeded message a reply to `parent`.
    ///
    /// The counterpart of [`FakeDiscord::seed_reply`] for a fixture that seeded a whole backlog
    /// first and only then decided which of its messages answer which — which is what a
    /// development seed does, because the answers are chosen by reading the text.
    pub fn set_reply_to(&self, message: &MessageId, parent: &MessageId) {
        let mut state = self.lock();
        if let Some(found) = state.messages.iter_mut().find(|m| &m.id == message) {
            found.reply_to = Some(parent.clone());
        }
    }

    /// Give an already-seeded message the reactions a provider reports on it, or none it can see.
    /// `#219 emoji-reactions`.
    pub fn set_reactions(&self, message: &MessageId, reactions: Option<Vec<Reaction>>) {
        let mut state = self.lock();
        if let Some(found) = state.messages.iter_mut().find(|m| &m.id == message) {
            found.reactions = reactions;
        }
    }

    /// Seed a message that REPLIES to `parent`, as Discord records a reply.
    ///
    /// The pointer lives on the answering message and nowhere else, which is exactly the fact the
    /// inbox view is built on, so a fixture has to be able to produce that shape.
    pub fn seed_reply(
        &self,
        channel: &ChannelId,
        author: &str,
        content: &str,
        parent: &MessageId,
    ) -> MessageId {
        let id = self.seed(channel, author, content);
        let mut state = self.lock();
        let message = state
            .messages
            .iter_mut()
            .find(|m| m.id == id)
            .expect("the message just seeded is present");
        message.reply_to = Some(parent.clone());
        id
    }

    /// Seed a message that really was created at `at_ms`, id and timestamp agreeing.
    ///
    /// [`FakeDiscord::seed`] mints sequential ids whose embedded snowflake time has nothing to do
    /// with the `timestamp` it writes — harmless for ordering, useless for a time range, and
    /// actively misleading if a range test were written against it. Real Discord ids encode their
    /// own creation instant, and anything walking a time span depends on that; so a test about
    /// time uses this, and gets a fixture where the two agree to the millisecond.
    pub fn seed_at(
        &self,
        channel: &ChannelId,
        author: &str,
        content: &str,
        at_ms: i64,
    ) -> MessageId {
        let id = self.seed(channel, author, content);
        let mut state = self.lock();
        let at = MessageId::at_time_ms(at_ms);
        let iso = crate::clock::iso_from_ms(at_ms);
        let message = state
            .messages
            .iter_mut()
            .find(|m| m.id == id)
            .expect("the message just seeded is present");
        message.id = at.clone();
        message.timestamp = iso;
        at
    }

    /// Seed one message in a thread, optionally at an exact instant, and
    /// advertise threading from then on (`#1843`).
    ///
    /// # Panics
    ///
    /// Panics only through [`FakeDiscord::seed_at`]'s own fixture misuse.
    #[allow(clippy::too_many_arguments)]
    pub fn seed_thread_at(
        &self,
        channel: &ChannelId,
        author: &str,
        content: &str,
        thread_id: &str,
        is_root: bool,
        root_message_id: Option<&MessageId>,
        at_ms: Option<i64>,
    ) -> MessageId {
        let id = match at_ms {
            Some(at) => self.seed_at(channel, author, content, at),
            None => self.seed(channel, author, content),
        };
        let mut state = self.lock();
        state.threading_enabled = true;
        // `#2385`: a reply in a thread whose root carries an exact count raises it, as the
        // provider's own count would rise with the post.
        if !is_root && state.counted_threads.contains(thread_id) {
            if let Some(root) = state.messages.iter_mut().find(|held| {
                held.thread
                    .as_ref()
                    .is_some_and(|thread| thread.is_root && thread.id == thread_id)
            }) {
                if let Some(thread) = root.thread.as_mut() {
                    thread.reply_count = Some(thread.reply_count.unwrap_or(0).saturating_add(1));
                    thread.reply_count_exact = true;
                }
            }
        }
        let message = state
            .messages
            .iter_mut()
            .find(|message| message.id == id)
            .expect("the message just seeded is present");
        message.thread = Some(crate::threads::MessageThread {
            class: None,
            system: None,
            id: thread_id.to_owned(),
            root_message_id: Some(if is_root {
                id.clone()
            } else {
                root_message_id.cloned().unwrap_or_else(|| id.clone())
            }),
            is_root,
            broadcast: false,
            reply_count: None,
            reply_count_exact: false,
            hue: None,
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
        });
        id
    }

    /// Give a seeded thread root an exact reply count (`#2385`), opt-in: from then on each reply
    /// seeded in its thread ([`FakeDiscord::seed_thread_at`]) raises the count by one, so a
    /// fixture's root says what the provider's would. A root no fixture counted carries no count.
    ///
    /// # Panics
    ///
    /// Panics if `root` is not a seeded thread root, which is a mistake in the fixture.
    pub fn count_thread_replies(&self, root: &MessageId, count: u64) {
        let mut state = self.lock();
        let message = state
            .messages
            .iter_mut()
            .find(|held| held.id == *root)
            .unwrap_or_else(|| panic!("no seeded message {root}"));
        let thread = message
            .thread
            .as_mut()
            .filter(|thread| thread.is_root)
            .unwrap_or_else(|| panic!("{root} is not a seeded thread root"));
        thread.reply_count = Some(count);
        thread.reply_count_exact = true;
        let id = thread.id.clone();
        state.counted_threads.insert(id);
    }

    /// Rename a thread the provider names apart from its first message, as
    /// somebody renaming a forum thread in Discord would (`#3470`). The
    /// root's own words don't move, which is the point: a thread renamed to
    /// exactly those words no longer has a name standing apart from them,
    /// and nothing in the messages themselves says so.
    ///
    /// # Panics
    ///
    /// Panics if `thread_id` isn't a thread this fake holds a title for,
    /// which is a mistake in the fixture.
    pub fn rename_thread(&self, thread_id: &str, title: &str) {
        let mut state = self.lock();
        let held = state
            .thread_titles
            .get_mut(thread_id)
            .unwrap_or_else(|| panic!("no thread title held for {thread_id}"));
        *held = title.to_owned();
    }

    /// Make `channel` one that contains only threads (`#2858`): known to the fake,
    /// threading on, its Main the thread roots alone and a top-level post refused,
    /// as a forum is. Messages seeded plain into it before stay held and unlisted.
    pub fn mark_thread_container(&self, channel: &ChannelId) {
        let mut state = self.lock();
        state.known.insert(channel.clone());
        state.threading_enabled = true;
        state.thread_containers.insert(channel.clone());
    }

    /// Leave thread replies out of a channel's own pages from now on, as Discord itself does: only
    /// the timeline views list them.
    pub fn keep_replies_apart(&self) {
        self.lock().replies_apart = true;
    }

    /// Refuse thread creation in `channel` for missing permission (`#2858`), sticky
    /// as a real missing permission is, with the real client's own sentence.
    pub fn refuse_thread_creation(&self, channel: &ChannelId) {
        self.lock().refuse_thread_creation.insert(channel.clone());
    }

    /// Rewrite the content of a message already seeded, as an upstream EDIT would.
    ///
    /// Discord messages are editable and the id does not change, so anything derived from a
    /// message's TEXT — `#49 cached-summaries`, in particular — has to be able to notice. Without
    /// this the only way to get different text is a different id, and a cache keyed on the id
    /// alone would pass that test while serving a stale summary forever.
    ///
    /// # Panics
    ///
    /// Panics if no such message was seeded, which is a mistake in the test that called it.
    pub fn edit(&self, id: &MessageId, content: &str) {
        let mut state = self.lock();
        let message = state
            .messages
            .iter_mut()
            .find(|m| m.id == *id)
            .unwrap_or_else(|| panic!("no seeded message {id}"));
        message.content = content.to_owned();
    }

    /// Delete a seeded message, as someone deleting it upstream would. `#210 voice-catchup-speed`.
    ///
    /// # Panics
    ///
    /// Panics if no such message was seeded, which is a mistake in the test that called it.
    pub fn delete(&self, id: &MessageId) {
        let mut state = self.lock();
        let before = state.messages.len();
        state.messages.retain(|m| m.id != *id);
        assert!(state.messages.len() < before, "no seeded message {id}");
    }

    /// The snowflake this fake assigned to `author`, if it has ever seen them speak.
    ///
    /// Deliberately NOT a general directory: a name this fake has never seen has no id, exactly
    /// as a real caller can only mention someone who has actually posted in an allowlisted
    /// channel.
    #[must_use]
    pub fn author_id(&self, author: &str) -> Option<UserId> {
        self.lock().authors.get(author).cloned()
    }

    /// Make the next operation fail, so error handling can be tested.
    pub fn fail_next(&self, detail: &str) {
        self.lock().fail_with = Some(detail.to_owned());
    }

    /// Let the next `posts` posts succeed and make the one after them fail, so a long message can
    /// be made to fail PART of the way through. The failure is a request that never completed,
    /// which may or may not have been posted as far as the caller can tell.
    pub fn fail_post_after(&self, posts: usize, detail: &str) {
        self.arm_post_failure(posts, PostFailure::Transport(detail.to_owned()));
    }

    /// As [`FakeDiscord::fail_post_after`], but Discord answers the failing post with `status`:
    /// an answer that says it was certainly not posted. `#264 voice-send-approval`.
    pub fn refuse_post_after(&self, posts: usize, status: u16, body: &str) {
        self.arm_post_failure(posts, PostFailure::Status(status, body.to_owned()));
    }

    /// As [`FakeDiscord::fail_post_after`], but the failing post IS posted and its answer is then
    /// lost, as a timeout after Discord took it would be. `#264 voice-send-approval`: what makes
    /// "not confirmed" the only true thing to tell a caller.
    pub fn lose_answer_after(&self, posts: usize, detail: &str) {
        self.arm_post_failure(posts, PostFailure::AnswerLost(detail.to_owned()));
    }

    fn arm_post_failure(&self, posts: usize, failure: PostFailure) {
        let mut state = self.lock();
        let at = state.posted.len() + posts;
        state.fail_post_at = Some((at, failure));
    }

    /// Answer every call from now on with Discord's own 401, as a revoked bot token does.
    ///
    /// The counterpart of [`FakeDiscord::register_channel`] for the CREDENTIAL. Without it this
    /// fake accepts any token, so "the token is wrong" and "the channel is unreachable" — the two
    /// failures the diagnostics route most needs to keep apart — would be untestable here, and a
    /// check written against this fake would be certifying nothing. Sticky, because a real
    /// revoked token is.
    pub fn revoke_token(&self) {
        self.lock().token_revoked = true;
    }

    /// Answer `identity` as another account from now on (`#2962`): the credential
    /// now belongs to `id`, as a swapped token would.
    pub fn set_identity_id(&self, id: &str) {
        self.lock().identity_id = Some(id.to_owned());
    }

    /// Start before any identity read has landed, with a token that carries
    /// no account (`#3470`).
    ///
    /// Discord itself is then pending, since the read the server already
    /// makes will teach it, and a bridge
    /// ([`FakeDiscord::be_a_bridge`]) is unavailable, since nothing promises
    /// its `/users/@me` will name one. Call `identity` to land the read:
    /// it records what it answered, as the real client's does, so the
    /// account is known from the posting identity while `self_author_id`
    /// still names nothing. [`FakeDiscord::set_identity_id`] says which
    /// account that read names, which is how a fixture makes the learned
    /// self the bot it seeded messages from.
    pub fn start_without_a_self_account(&self) {
        let mut state = self.lock();
        state.self_account.token_id = None;
        state.self_account.posting = None;
    }

    /// Carry `id` in the token itself, as a Discord bot token does, with no
    /// identity read landed yet (`#3470`): `self_author_id` and `self_author`
    /// both name it at once, and there's no pending window to wait out.
    pub fn carry_self_account_in_token(&self, id: &str) {
        let mut state = self.lock();
        state.self_account.token_id = Some(id.to_owned());
        state.self_account.posting = None;
    }

    /// Talk to a bridge's address rather than Discord's own API (`#3470`).
    ///
    /// Only what hangs on that fact moves, and the self account is why it
    /// exists: with nothing learned yet a bridge's account is unavailable
    /// rather than pending, and an identity read that answers makes it
    /// known without it ever having been pending. The fake's messages,
    /// refusals and provider name stay what they were.
    pub fn be_a_bridge(&self) {
        self.lock().self_account.discord_itself = false;
    }

    /// Rotate the credential material the fingerprint is made from (`#2962`),
    /// without changing which account `identity` answers as.
    pub fn set_credential_material(&self, material: &str) {
        self.lock().credential_material = Some(material.to_owned());
    }

    /// Fail the next `identity` ask with `error` (`#2962`): a transport failure
    /// leaves the account unproven, never refused.
    pub fn fail_identity_once(&self, error: ChatError) {
        self.lock().identity_failures.push_back(error);
    }

    /// How many reads this fake has been asked for.
    ///
    /// Lets a test prove a read did *not* happen — "the probe was skipped" is otherwise
    /// indistinguishable from "the probe ran and happened to pass".
    #[must_use]
    pub fn fetch_count(&self) -> usize {
        self.lock().fetches
    }

    /// How many page fetches of `channel` were actually sent.
    #[must_use]
    pub fn fetch_count_for(&self, channel: &ChannelId) -> usize {
        self.lock()
            .fetches_by_channel
            .get(channel)
            .copied()
            .unwrap_or_default()
    }

    /// Everything that has been posted through this fake, in order.
    #[must_use]
    pub fn posted(&self) -> Vec<PostedMessage> {
        self.lock().posted.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn take_failure(&self) -> Option<ChatError> {
        self.lock().fail_with.take().map(ChatError::Transport)
    }

    /// The failure [`FakeDiscord::fail_post_after`] or a sibling armed, if this post is the one
    /// it is for.
    fn take_post_failure(&self) -> Option<PostFailure> {
        let mut state = self.lock();
        let posted = state.posted.len();
        if state
            .fail_post_at
            .as_ref()
            .is_some_and(|(at, _)| *at == posted)
        {
            return state.fail_post_at.take().map(|(_, failure)| failure);
        }
        None
    }

    /// Discord's own answer for a token it will not accept, in the shape a live 401 arrives in,
    /// so [`crate::probe::classify`] reaches [`crate::probe::Diagnosis::InvalidToken`] through
    /// the production code path rather than through a test-only shortcut.
    fn rejected_token(&self) -> Option<ChatError> {
        self.lock().token_revoked.then(|| ChatError::Status {
            status: 401,
            body: r#"{"message": "401: Unauthorized", "code": 0}"#.to_owned(),
        })
    }

    /// The rate-limit answer this request gets, if one is queued for it.
    fn take_rate_limit(&self) -> Option<RateLimit> {
        self.lock().rate_limits.pop_front()
    }

    /// The headers a successful answer carries.
    fn success_headers(&self) -> Headers {
        self.lock().bucket_headers.clone()
    }

    /// Discord's own answer for a channel this bot cannot see, byte for byte in shape, so that
    /// [`crate::probe`] classifies it through exactly the code path a live 404 takes.
    fn unknown_channel(&self, channel: &ChannelId) -> Option<ChatError> {
        if self.lock().known.contains(channel) {
            return None;
        }
        Some(ChatError::Status {
            status: 404,
            body: r#"{"message": "Unknown Channel", "code": 10003}"#.to_owned(),
        })
    }
}

impl FakeDiscord {
    /// Carry operation keys as `carrier` says: a provider that deduplicates answers a repeated key
    /// with the first post, and one whose reads return the key puts it on the stored message.
    /// Off by default, as a provider with no such field is. `#465 replication-c6-op-key-marker`.
    pub fn carry_op_keys(&self, carrier: crate::chat::OpKeyCarrier) {
        self.lock().op_key_carrier = carrier;
    }

    /// Every key this fake carried, with the message it posted, in order.
    #[must_use]
    pub fn keyed_posts(&self) -> Vec<(String, MessageId)> {
        self.lock().keyed_posts.clone()
    }
}

/// The threads `all` holds, as summaries (`#3470`), newest activity first.
///
/// `roots_only` is the thread list's basis, one summary per root carrying a
/// thread record. The message views count any thread record at all, so their
/// evidence also names a thread a fixture seeded replies for without a
/// root: rootless, with the title the thread was opened under where one
/// stands and a neutral one otherwise, never a title derived from a root
/// the summary withholds. A held title wins over the root's own words either
/// way, as the name Discord holds for a forum thread does.
fn summaries_of(
    all: &[Message],
    titles: &BTreeMap<String, String>,
    roots_only: bool,
) -> Vec<crate::threads::ThreadSummary> {
    let mut ids: Vec<String> = Vec::new();
    for held in all {
        if let Some(thread) = &held.thread {
            if (!roots_only || thread.is_root) && !ids.contains(&thread.id) {
                ids.push(thread.id.clone());
            }
        }
    }
    let mut summaries: Vec<crate::threads::ThreadSummary> = ids
        .into_iter()
        .map(|id| {
            let root = all.iter().find(|held| {
                held.thread
                    .as_ref()
                    .is_some_and(|thread| thread.is_root && thread.id == id)
            });
            let record = root.and_then(|root| root.thread.as_ref());
            let replies: Vec<&Message> = all
                .iter()
                .filter(|held| {
                    held.thread
                        .as_ref()
                        .is_some_and(|thread| !thread.is_root && thread.id == id)
                })
                .collect();
            let updated_at = replies
                .iter()
                .map(|held| held.timestamp.clone())
                .max()
                .or_else(|| root.map(|root| root.timestamp.clone()))
                .unwrap_or_default();
            crate::threads::ThreadSummary {
                title: titles
                    .get(&id)
                    .cloned()
                    .or_else(|| root.map(|root| root.content.clone()))
                    .unwrap_or_else(|| "Thread".to_owned()),
                id,
                root: root.cloned(),
                display_name: None,
                summary: None,
                class: None,
                system: None,
                hue: None,
                pinned: None,
                root_done: None,
                reply_count: Some(
                    record
                        .and_then(|thread| thread.reply_count)
                        .unwrap_or_else(|| u64::try_from(replies.len()).unwrap_or(0)),
                ),
                reply_count_exact: record.is_some_and(|thread| thread.reply_count_exact),
                updated_at,
                last_reply_at: replies.iter().map(|held| held.timestamp.clone()).max(),
                last_reply_author: None,
                last_reply_author_id: None,
                last_reply_excerpt: None,
                participants: Vec::new(),
                participants_more: 0,
                unread_count: None,
                unread_exact: false,
                replies_done: None,
                binding: None,
            }
        })
        .collect();
    summaries.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    summaries
}

#[async_trait]
impl ChatClient for FakeDiscord {
    fn op_key_carrier(&self, _channel: &ChannelId) -> crate::chat::OpKeyCarrier {
        self.lock().op_key_carrier
    }

    fn supports_idempotent_posts(&self) -> bool {
        self.lock().op_key_carrier.dedupes == crate::chat::OpKeyDedupe::Always
    }

    /// The carrier this fake was given ([`FakeDiscord::carry_op_keys`]): a repeat it deduplicates
    /// posts nothing and answers the first message, and a post that landed is recorded under its
    /// key even when its answer was lost, as a provider that applied it would.
    async fn post_message_keyed(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
        key: Option<&str>,
    ) -> Result<Message, ChatError> {
        let carrier = self.lock().op_key_carrier;
        let Some(key) = key.filter(|_| carrier.carries()) else {
            return self.post_message(channel, content, reply_to).await;
        };
        if carrier.dedupes != crate::chat::OpKeyDedupe::Never {
            let state = self.lock();
            let first = state
                .keyed_posts
                .iter()
                .find(|(held, _)| held == key)
                .and_then(|(_, id)| state.messages.iter().find(|m| &m.id == id).cloned());
            if let Some(first) = first {
                return Ok(first);
            }
        }
        let before = self.lock().posted.len();
        let result = self.post_message(channel, content, reply_to).await;
        let mut state = self.lock();
        if state.posted.len() > before {
            let landed = state
                .messages
                .iter_mut()
                .rev()
                .find(|m| &m.channel_id == channel && m.content == content);
            if let Some(landed) = landed {
                if carrier.readable {
                    landed.op_key = Some(key.to_owned());
                }
                let id = landed.id.clone();
                state.keyed_posts.push((key.to_owned(), id));
            }
        }
        drop(state);
        result.map(|mut message| {
            if carrier.readable {
                message.op_key = Some(key.to_owned());
            }
            message
        })
    }

    fn provider_name(&self) -> &str {
        "Discord"
    }

    fn is_discord_itself(&self) -> bool {
        self.lock().self_account.discord_itself
    }

    fn self_author_id(&self) -> Option<String> {
        // The token alone, as the real client's: an identity read that
        // landed doesn't put an account into a token that never held one.
        self.lock().self_account.token_id.clone()
    }

    fn self_author(&self) -> crate::chat::SelfAuthor {
        // The real client's order and its reasons (`#3470`): the token,
        // then an identity read that already landed, then pending only
        // where Discord itself will teach it. A bridge fake has no native
        // leg, so what's left there is unavailable.
        if let Some(id) = self.self_author_id() {
            return crate::chat::SelfAuthor::Known(id);
        }
        if let Some(identity) = self.posting_identity() {
            return crate::chat::SelfAuthor::Known(identity.id);
        }
        if self.is_discord_itself() {
            crate::chat::SelfAuthor::Pending
        } else {
            crate::chat::SelfAuthor::Unavailable
        }
    }

    fn supports_threading(&self) -> bool {
        self.lock().threading_enabled
    }

    /// Post inside a thread as Discord does (`#2812`): the first reply forms the thread
    /// on its root (the root gains its record, threading turns on), later replies join
    /// it and raise its exact count.
    async fn post_in_thread(
        &self,
        channel: &ChannelId,
        thread_id: &str,
        content: &str,
        _reply_to: Option<&MessageId>,
    ) -> Result<Message, ChatError> {
        if let Some(unknown) = self.unknown_channel(channel) {
            return Err(unknown);
        }
        let mut state = self.lock();
        let root_at = state
            .messages
            .iter()
            .position(|held| {
                &held.channel_id == channel
                    && (held.id.as_str() == thread_id
                        || held
                            .thread
                            .as_ref()
                            .is_some_and(|thread| thread.is_root && thread.id == thread_id))
            })
            .ok_or_else(|| {
                ChatError::Refused(format!("no thread {thread_id} in this channel to post in"))
            })?;
        state.threading_enabled = true;
        let root_id = state.messages[root_at].id.clone();
        if state.messages[root_at].thread.is_none() {
            state.messages[root_at].thread = Some(crate::threads::MessageThread {
                class: None,
                system: None,
                id: thread_id.to_owned(),
                root_message_id: Some(root_id.clone()),
                is_root: true,
                broadcast: false,
                reply_count: Some(0),
                reply_count_exact: true,
                hue: None,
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
            });
        }
        if let Some(thread) = state.messages[root_at].thread.as_mut() {
            thread.reply_count = Some(thread.reply_count.unwrap_or(0).saturating_add(1));
            thread.reply_count_exact = true;
        }
        drop(state);
        let id = self.seed(channel, "vibe-talk", content);
        let mut state = self.lock();
        let message = state
            .messages
            .iter_mut()
            .find(|held| held.id == id)
            .expect("the message just seeded is present");
        message.thread = Some(crate::threads::MessageThread {
            class: None,
            system: None,
            id: thread_id.to_owned(),
            root_message_id: Some(root_id),
            is_root: false,
            broadcast: false,
            reply_count: None,
            reply_count_exact: false,
            hue: None,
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
        });
        let message = message.clone();
        state.posted.push(PostedMessage {
            channel: channel.clone(),
            content: content.to_owned(),
            reply_to: None,
        });
        Ok(message)
    }

    /// Open a thread in a thread-container channel (`#2858`), as Discord does: the
    /// root is the thread, under the one id, titled apart from its text. An armed
    /// post failure is not spent here, as [`Self::post_in_thread`] spends none; a
    /// missing permission is its own sticky fixture.
    async fn open_thread(
        &self,
        channel: &ChannelId,
        title: &str,
        content: &str,
        _key: Option<&str>,
    ) -> Result<Message, ChatError> {
        super::http::post_request(DEFAULT_DISCORD_API_BASE, channel, content, None)?;
        if let Some(unknown) = self.unknown_channel(channel) {
            return Err(unknown);
        }
        {
            let state = self.lock();
            if !state.thread_containers.contains(channel) {
                return Err(ChatError::Refused(
                    crate::chat::NOT_THREAD_CONTAINER.to_owned(),
                ));
            }
            if state.refuse_thread_creation.contains(channel) {
                return Err(ChatError::Refused(
                    super::http::THREAD_PERMISSION_REFUSAL.to_owned(),
                ));
            }
        }
        let count = title.chars().count();
        if count > super::http::DISCORD_MAX_THREAD_NAME_LEN {
            return Err(ChatError::Refused(format!(
                "a thread title is at most {} characters; this one is {count}",
                super::http::DISCORD_MAX_THREAD_NAME_LEN
            )));
        }
        let id = self.seed(channel, "vibe-talk", content);
        let mut state = self.lock();
        state.threading_enabled = true;
        state
            .thread_titles
            .insert(id.as_str().to_owned(), title.to_owned());
        let message = state
            .messages
            .iter_mut()
            .find(|held| held.id == id)
            .expect("the message just seeded is present");
        message.thread = Some(crate::threads::MessageThread {
            class: None,
            system: None,
            id: id.as_str().to_owned(),
            root_message_id: Some(id.clone()),
            is_root: true,
            broadcast: false,
            reply_count: Some(0),
            reply_count_exact: true,
            hue: None,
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
        });
        let message = message.clone();
        state.posted.push(PostedMessage {
            channel: channel.clone(),
            content: content.to_owned(),
            reply_to: None,
        });
        Ok(message)
    }

    fn thread_container(&self, channel: &ChannelId) -> bool {
        self.lock().thread_containers.contains(channel)
    }

    fn defuses_mentions(&self, _channel: &ChannelId) -> bool {
        self.lock().defuses_mentions
    }

    fn supports_channel_registration(&self) -> bool {
        self.lock().channel_registration_enabled
    }

    async fn register_channel(
        &self,
        source: &str,
        label: &str,
    ) -> Result<RegisteredChannel, ChatError> {
        let (answer, delay) = {
            let mut state = self.lock();
            if !state.channel_registration_enabled {
                return Err(ChatError::Refused(
                    "the configured chat provider does not support channel registration".to_owned(),
                ));
            }
            state
                .registration_calls
                .push((source.to_owned(), label.to_owned()));
            state.registrations_in_flight += 1;
            state.max_registrations_in_flight = state
                .max_registrations_in_flight
                .max(state.registrations_in_flight);
            let answer = state.registered_channel.clone();
            if let Some(registration) = state.registered_channel.as_mut() {
                registration.created = false;
            }
            (answer, state.registration_delay)
        };
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        self.lock().registrations_in_flight -= 1;
        answer.ok_or_else(|| {
            ChatError::Shape("the fake has no channel registration answer".to_owned())
        })
    }

    async fn probe_channel(
        &self,
        channel: &ChannelId,
        limit: u16,
    ) -> Result<Vec<Message>, ChatError> {
        let delay = self.lock().probe_delay;
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        self.fetch_recent(channel, limit).await
    }

    fn supports_channel_discovery(&self) -> bool {
        let state = self.lock();
        state.channel_registration_enabled && state.directory.is_some()
    }

    fn forget_channel_directory(&self) {
        self.lock().directory_forgotten += 1;
    }

    async fn refresh_channel_directory(&self) {
        let gate = {
            let mut state = self.lock();
            state.directory_refreshes += 1;
            state.directory_refresh_gate.clone()
        };
        if let Some(gate) = gate {
            gate.acquire()
                .await
                .expect("the test keeps the gate open")
                .forget();
        }
    }

    async fn warm_channel_directory(&self) {
        self.refresh_channel_directory().await;
    }

    async fn discover_channels(
        &self,
        request: &DirectoryRequest,
    ) -> Result<DirectoryPage, ChatError> {
        let mut state = self.lock();
        state.directory_calls.push(request.clone());
        if let Some((status, body)) = state.directory_status.take() {
            return Err(ChatError::Status { status, body });
        }
        let Some(directory) = state.directory.as_ref() else {
            return Err(ChatError::Refused(
                "the configured chat provider cannot list its channels".to_owned(),
            ));
        };
        let needle = request
            .query
            .as_deref()
            .and_then(crate::directory::name_filter)
            .map(|query| query.to_lowercase());
        let matching: Vec<&DirectoryEntry> = directory
            .iter()
            .filter(|entry| {
                needle
                    .as_deref()
                    .is_none_or(|needle| entry.name.to_lowercase().contains(needle))
            })
            .collect();
        let start = match request.cursor.as_deref() {
            None => 0,
            Some(cursor) => cursor
                .strip_prefix("offset:")
                .and_then(|offset| offset.parse::<usize>().ok())
                .filter(|offset| *offset <= matching.len())
                .ok_or_else(|| ChatError::Status {
                    status: 400,
                    body: "invalid channel directory cursor".to_owned(),
                })?,
        };
        let end = matching.len().min(start + usize::from(request.limit));
        Ok(DirectoryPage {
            entries: matching[start..end]
                .iter()
                .map(|entry| (*entry).clone())
                .collect(),
            next_cursor: (!state.directory_pending && end < matching.len())
                .then(|| format!("offset:{end}")),
            truncated: state.directory_truncated && !state.directory_pending,
            partial: state.directory_partial || state.directory_pending,
            pending: state.directory_pending,
            as_of_ms: state.directory_as_of_ms,
        })
    }

    async fn unregister_channel(&self, channel: &ChannelId) -> Result<(), ChatError> {
        let mut state = self.lock();
        if !state.channel_registration_enabled {
            return Err(ChatError::Refused(
                "the configured chat provider does not support channel registration".to_owned(),
            ));
        }
        state.unregistration_calls.push(channel.clone());
        state.known.remove(channel);
        Ok(())
    }

    fn supports_upstream_read_mark(&self) -> bool {
        self.lock().upstream_read_marks_enabled
    }

    fn credential_fingerprint(
        &self,
        salt: &[u8],
        provider_key: &str,
        account_id: &str,
        workspace_id: Option<&str>,
    ) -> Option<String> {
        let material = self
            .lock()
            .credential_material
            .clone()
            .unwrap_or_else(|| "fake-discord-token".to_owned());
        Some(crate::chat::credential_fingerprint_hmac(
            salt,
            provider_key,
            account_id,
            workspace_id,
            &[material.as_bytes(), DEFAULT_DISCORD_API_BASE.as_bytes()],
        ))
    }

    fn posting_identity(&self) -> Option<ChatIdentity> {
        self.lock().self_account.posting.clone()
    }

    async fn identity(&self) -> Result<ChatIdentity, ChatError> {
        // Through the real URL builder, so this fake cannot drift from the endpoint the live
        // client calls, and through the same limiter, so a queued 429 is spent here too.
        let request = super::http::identity_request(DEFAULT_DISCORD_API_BASE);
        self.limiter
            .run(request.method, &request.url, || async {
                if let Some(limit) = self.take_rate_limit() {
                    return Ok(Attempt::Limited(limit));
                }
                if let Some(failure) = self.take_failure() {
                    return Err(failure);
                }
                if let Some(rejected) = self.rejected_token() {
                    return Err(rejected);
                }
                if let Some(failure) = self.lock().identity_failures.pop_front() {
                    return Err(failure);
                }
                let identity_id = self
                    .lock()
                    .identity_id
                    .clone()
                    .unwrap_or_else(|| FAKE_BOT_USER_ID.to_owned());
                let identity = ChatIdentity {
                    id: identity_id,
                    username: FAKE_BOT_USERNAME.to_owned(),
                    workspace: None,
                };
                // Recorded, as the real client records it (`#3470`): this
                // read is what teaches a pending or bridge account, and a
                // fake that answered it and forgot it would leave both
                // shapes unreachable past this call.
                self.lock().self_account.posting = Some(identity.clone());
                Ok(Attempt::Done(identity, self.success_headers()))
            })
            .await
    }

    /// One timeline page from the same held messages [`Self::fetch_page`]
    /// serves. `#1844`: without this the fake refused every timeline read, so
    /// a `--fake-discord` server could never fill the message cache's held
    /// timelines and Discuss (cache-only by design) had no window to read —
    /// every Discuss browser walk had to intercept the routes instead of
    /// exercising them. The thread-list view stays refused, as before: this
    /// fake holds no thread summaries to list.
    async fn fetch_timeline(
        &self,
        channel: &ChannelId,
        request: &crate::threads::TimelineRequest,
    ) -> Result<crate::threads::TimelinePage, ChatError> {
        use crate::threads::TimelineView;
        if let Some(unknown) = self.unknown_channel(channel) {
            return Err(unknown);
        }
        let state = self.lock();
        let all: Vec<Message> = state
            .messages
            .iter()
            .filter(|held| &held.channel_id == channel)
            .cloned()
            .collect();
        // `#2858`: a container holds only threads, so plain messages seeded into one
        // (the fake's own backlog, say) are in no view, and its notice is the real
        // client's.
        let container = state.thread_containers.contains(channel);
        let titles = state.thread_titles.clone();
        drop(state);
        let notice = (container && request.view != TimelineView::Thread)
            .then(|| super::http::THREAD_CONTAINER_NOTICE.to_owned());
        let mut messages: Vec<Message> = match request.view {
            TimelineView::Flat => all
                .iter()
                .filter(|held| !container || held.thread.is_some())
                .cloned()
                .collect(),
            TimelineView::Main => all
                .iter()
                .filter(|held| {
                    if container {
                        held.thread.as_ref().is_some_and(|thread| thread.is_root)
                    } else {
                        held.thread.as_ref().is_none_or(|thread| thread.is_root)
                    }
                })
                .cloned()
                .collect(),
            TimelineView::Thread => {
                let thread = request.thread_id.as_deref().unwrap_or("");
                all.iter()
                    .filter(|held| {
                        held.id.as_str() == thread
                            || held
                                .thread
                                .as_ref()
                                .is_some_and(|held_thread| held_thread.id == thread)
                    })
                    .cloned()
                    .collect()
            }
            TimelineView::Threads => {
                // `#2812`: list the threads this fake holds, as Discord's active-thread
                // listing would: one summary per root carrying a thread record, newest
                // activity first. Without it the thread list's refresh always failed
                // against this fake, however the threads were formed.
                let summaries = summaries_of(&all, &titles, true);
                let limit = usize::from(request.limit.max(1));
                let start = match &request.before {
                    Some(cursor) => summaries
                        .iter()
                        .position(|held| held.id == *cursor)
                        .map_or(summaries.len(), |at| at + 1),
                    None => 0,
                };
                let end = start.saturating_add(limit).min(summaries.len());
                let page = summaries[start..end].to_vec();
                return Ok(crate::threads::TimelinePage {
                    has_threads: !summaries.is_empty(),
                    // Whole, past the limit and the cursor (`#3470`), as a
                    // native inventory is.
                    counted_threads: Some(summaries.clone()),
                    has_more: end < summaries.len(),
                    next_before: (end < summaries.len())
                        .then(|| page.last().map(|held| held.id.clone()))
                        .flatten(),
                    threads: page,
                    notice,
                    ..crate::threads::TimelinePage::default()
                });
            }
        };
        sort_oldest_first(&mut messages);
        let limit = usize::from(request.limit.max(1));
        let end = match &request.before {
            Some(cursor) => messages
                .iter()
                .position(|held| held.id.as_str() == cursor.as_str())
                .unwrap_or(messages.len()),
            None => messages.len(),
        };
        let start = end.saturating_sub(limit);
        let page = messages[start..end].to_vec();
        Ok(crate::threads::TimelinePage {
            has_threads: all.iter().any(|held| held.thread.is_some()),
            counted_threads: Some(summaries_of(&all, &titles, false)),
            has_more: start > 0,
            next_before: (start > 0)
                .then(|| page.first().map(|held| held.id.as_str().to_owned()))
                .flatten(),
            messages: page,
            notice,
            ..crate::threads::TimelinePage::default()
        })
    }

    async fn fetch_page(
        &self,
        channel: &ChannelId,
        limit: u16,
        before: Option<&MessageId>,
        after: Option<&MessageId>,
    ) -> Result<Vec<Message>, ChatError> {
        // Share the real client's refusal, so a caller cannot get away here with a request
        // Discord would not define. OUTSIDE the retry loop: a request this server refuses to
        // build was never going to be sent, so it neither spends an attempt nor counts as a fetch.
        let request =
            super::http::page_request(DEFAULT_DISCORD_API_BASE, channel, limit, before, after)?;
        self.limiter
            .run(request.method, &request.url, || async {
                // Everything below here is ONE SENT REQUEST, which is what makes `fetch_count`
                // able to prove that a preempted request really was not sent.
                {
                    let mut state = self.lock();
                    state.fetches += 1;
                    *state.fetches_by_channel.entry(channel.clone()).or_default() += 1;
                    if let Some(limit) = state
                        .channel_rate_limits
                        .get_mut(channel)
                        .and_then(VecDeque::pop_front)
                    {
                        return Ok(Attempt::Limited(limit));
                    }
                }
                if let Some(limit) = self.take_rate_limit() {
                    return Ok(Attempt::Limited(limit));
                }
                if let Some(failure) = self.take_failure() {
                    return Err(failure);
                }
                // BEFORE the channel lookup, exactly as Discord orders it: a rejected credential
                // must never be reported as a channel that does not exist, or the operator is
                // sent to check a snowflake that was right all along.
                if let Some(rejected) = self.rejected_token() {
                    return Err(rejected);
                }
                if let Some(unknown) = self.unknown_channel(channel) {
                    return Err(unknown);
                }
                let cursor = |id: Option<&MessageId>| id.and_then(MessageId::numeric);
                let (before, after) = (cursor(before), cursor(after));
                let state = self.lock();
                let mut messages: Vec<Message> = state
                    .messages
                    .iter()
                    .filter(|m| &m.channel_id == channel)
                    .filter(|m| !state.replies_apart || m.thread.as_ref().is_none_or(|t| t.is_root))
                    .filter(|m| {
                        let Some(id) = m.id.numeric() else {
                            // An unparseable id cannot be placed relative to a cursor, so it is
                            // only ever returned by an uncursored fetch. Guessing would fabricate
                            // an ordering.
                            return before.is_none() && after.is_none();
                        };
                        before.is_none_or(|b| id < b) && after.is_none_or(|a| id > a)
                    })
                    .cloned()
                    .collect();
                drop(state);
                sort_oldest_first(&mut messages);
                let limit = usize::from(limit.clamp(1, super::http::DISCORD_MAX_LIMIT));
                if messages.len() > limit {
                    if after.is_some() {
                        // `after` walks FORWARD: Discord answers with the OLDEST messages
                        // following the cursor, not the newest ones. Taking the newest here would
                        // make a forward walk skip everything in between and still look correct
                        // in a test.
                        messages.truncate(limit);
                    } else {
                        messages.drain(..messages.len() - limit);
                    }
                }
                Ok(Attempt::Done(messages, self.success_headers()))
            })
            .await
    }

    async fn post_message(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
    ) -> Result<Message, ChatError> {
        // Share the real client's validation so a test cannot pass on input Discord would reject.
        // Validation first, then existence, because Discord also rejects an empty body before it
        // ever looks the channel up.
        let request =
            super::http::post_request(DEFAULT_DISCORD_API_BASE, channel, content, reply_to)?;
        // `#2858`: as the real client's `validate_main_post` — a container has no
        // message endpoint, so a walk cannot pass by posting top-level there.
        if self.lock().thread_containers.contains(channel) {
            return Err(ChatError::Refused(
                super::http::THREAD_CONTAINER_NOTICE.to_owned(),
            ));
        }
        self.limiter
            .run(request.method, &request.url, || async {
                if let Some(limit) = self.take_rate_limit() {
                    return Ok(Attempt::Limited(limit));
                }
                if let Some(failure) = self.take_failure() {
                    return Err(failure);
                }
                let lost = match self.take_post_failure() {
                    Some(PostFailure::Transport(detail)) => {
                        return Err(ChatError::Transport(detail));
                    }
                    Some(PostFailure::Status(status, body)) => {
                        return Err(ChatError::Status { status, body });
                    }
                    Some(PostFailure::AnswerLost(detail)) => Some(detail),
                    None => None,
                };
                if let Some(unknown) = self.unknown_channel(channel) {
                    return Err(unknown);
                }
                // Through `seed_reply` when this really is a reply, so the fake's own channel ends
                // up in the shape Discord's would: the pointer on the ANSWERING message. Without
                // this, posting a reply here produced a loose message and the parent never showed
                // as answered — which is exactly the behaviour the inbox view is built on, so the
                // fake would have been unable to exercise the one loop that matters.
                let pointerless = self.lock().pointerless;
                let id = match reply_to.filter(|_| !pointerless) {
                    Some(parent) => self.seed_reply(channel, "vibe-talk", content, parent),
                    None => self.seed(channel, "vibe-talk", content),
                };
                self.lock().posted.push(PostedMessage {
                    channel: channel.clone(),
                    content: content.to_owned(),
                    reply_to: reply_to.cloned(),
                });
                let state = self.lock();
                let message = state
                    .messages
                    .iter()
                    .find(|m| m.id == id)
                    .cloned()
                    .ok_or_else(|| ChatError::Shape("posted message vanished".to_owned()))?;
                drop(state);
                if let Some(detail) = lost {
                    // Posted, and recorded as posted above; only the answer is gone.
                    return Err(ChatError::Transport(detail));
                }
                Ok(Attempt::Done(message, self.success_headers()))
            })
            .await
    }

    async fn mark_read_upstream(
        &self,
        channel: &ChannelId,
        through: &MessageId,
    ) -> Result<(), ChatError> {
        let gate = {
            let mut state = self.lock();
            if !state.upstream_read_marks_enabled {
                return Err(ChatError::Refused(
                    "the configured chat provider does not support upstream read marks".to_owned(),
                ));
            }
            if !state.known.contains(channel) {
                return Err(ChatError::Status {
                    status: 404,
                    body: "Unknown Channel".to_owned(),
                });
            }
            state
                .upstream_read_marks
                .push((channel.clone(), through.clone()));
            state.upstream_read_mark_gate.clone()
        };
        if let Some(gate) = gate {
            gate.acquire()
                .await
                .expect("the test keeps the gate open")
                .forget();
        }
        match self.lock().upstream_read_mark_failures.pop_front() {
            Some(failure) => Err(failure),
            None => Ok(()),
        }
    }

    async fn upstream_read_scope(
        &self,
        channel: &ChannelId,
    ) -> Result<crate::chat::UpstreamReadScope, ChatError> {
        let mut state = self.lock();
        state.upstream_read_scope_asks.push(channel.clone());
        if let Some(failure) = state.upstream_read_scope_failures.pop_front() {
            return Err(failure);
        }
        Ok(state
            .upstream_read_scopes
            .get(channel)
            .copied()
            .unwrap_or(crate::chat::UpstreamReadScope::Channel))
    }

    fn supports_upstream_clear(&self) -> bool {
        self.lock().upstream_clear_enabled
    }

    fn crawl_hold(&self) -> Option<Duration> {
        self.limiter.crawl_hold()
    }

    fn rate_limit_pressure(&self) -> Option<crate::chat::RateLimitPressure> {
        Some(self.limiter.pressure())
    }

    /// The bridge's contract, kept: a cursor that only moves forward, a dry run that writes
    /// nothing, 404 for a message it does not hold. `#232 upstream-mark-read`.
    async fn clear_upstream_through(
        &self,
        channel: &ChannelId,
        through: &MessageId,
        dry_run: bool,
    ) -> Result<crate::chat::UpstreamClearOutcome, ChatError> {
        let gate = {
            let mut state = self.lock();
            if !state.upstream_clear_enabled {
                return Err(ChatError::Refused(
                    "the configured chat provider cannot clear its unread state automatically"
                        .to_owned(),
                ));
            }
            state
                .upstream_clears
                .push((channel.clone(), through.clone(), dry_run));
            state.upstream_clear_gate.clone()
        };
        if let Some(gate) = gate {
            gate.acquire()
                .await
                .expect("the test keeps the gate open")
                .forget();
        }
        let mut state = self.lock();
        if let Some(failure) = state.upstream_clear_failures.pop_front() {
            return Err(failure);
        }
        if !state.known.contains(channel) {
            return Err(ChatError::Status {
                status: 404,
                body: "Unknown Channel".to_owned(),
            });
        }
        let Some(target) = state
            .messages
            .iter()
            .find(|message| &message.channel_id == channel && &message.id == through)
            .map(|message| message.timestamp.clone())
        else {
            return Err(ChatError::Status {
                status: 404,
                body: r#"{"message": "unknown message cursor"}"#.to_owned(),
            });
        };
        let previous = state.upstream_cursors.get(channel).cloned();
        let instant = |text: &str| text.parse::<jiff::Timestamp>().ok();
        let already = previous
            .as_deref()
            .and_then(instant)
            .zip(instant(&target))
            .is_some_and(|(previous, target)| previous >= target);
        // In a dry run `advanced` says whether a real push would have moved it.
        let advanced = !already;
        if advanced && !dry_run {
            state
                .upstream_cursors
                .insert(channel.clone(), target.clone());
        }
        Ok(crate::chat::UpstreamClearOutcome {
            scope: "space".to_owned(),
            target,
            previous,
            advanced,
            dry_run: dry_run != state.upstream_clear_flips_dry_run,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel() -> ChannelId {
        ChannelId("c1".to_owned())
    }

    /// `#3470`: every self-account state the real client can be in, and
    /// none it can't. The fake used to answer `Unavailable` from the
    /// trait's default beside Discord itself and a known posting identity,
    /// so a fixture couldn't show pending or learned at all.
    #[tokio::test]
    async fn the_self_account_takes_the_real_clients_states() {
        use crate::chat::SelfAuthor;

        // The standing fake: Discord itself, identity check landed.
        let fake = FakeDiscord::new();
        assert!(fake.is_discord_itself());
        assert_eq!(
            fake.self_author(),
            SelfAuthor::Known(FAKE_BOT_USER_ID.to_owned())
        );
        assert_eq!(fake.self_author_id(), None, "the token carries nothing");

        // Before that read it's pending, and the read itself is what
        // teaches it — a fake that answered `identity` and forgot it
        // would leave the learned shape unreachable past the call.
        fake.start_without_a_self_account();
        assert_eq!(fake.self_author(), SelfAuthor::Pending);
        assert_eq!(fake.posting_identity(), None);
        // A failed ask teaches nothing.
        fake.fail_identity_once(ChatError::Transport("down".to_owned()));
        assert!(fake.identity().await.is_err());
        assert_eq!(fake.self_author(), SelfAuthor::Pending);
        fake.set_identity_id("42");
        assert_eq!(fake.identity().await.expect("identity").id, "42");
        assert_eq!(fake.self_author(), SelfAuthor::Known("42".to_owned()));
        assert_eq!(
            fake.posting_identity().map(|identity| identity.id),
            Some("42".to_owned())
        );
        assert_eq!(fake.self_author_id(), None);

        // A bot token answers at once, with no read landed.
        fake.carry_self_account_in_token("42");
        assert_eq!(fake.self_author_id().as_deref(), Some("42"));
        assert_eq!(fake.self_author(), SelfAuthor::Known("42".to_owned()));
        assert_eq!(fake.posting_identity(), None);

        // Unavailable belongs to a bridge alone, and an identity read that
        // answers makes that account known without a pending window.
        fake.be_a_bridge();
        fake.start_without_a_self_account();
        assert!(!fake.is_discord_itself());
        assert_eq!(fake.self_author(), SelfAuthor::Unavailable);
        assert_eq!(fake.identity().await.expect("identity").id, "42");
        assert_eq!(fake.self_author(), SelfAuthor::Known("42".to_owned()));
        assert_eq!(fake.self_author_id(), None);
    }

    #[tokio::test]
    async fn fetch_returns_oldest_first_and_respects_the_limit() {
        let fake = FakeDiscord::new();
        for i in 0..5 {
            fake.seed(&channel(), "a", &format!("m{i}"));
        }
        let all = fake.fetch_recent(&channel(), 100).await.expect("fetch");
        assert_eq!(
            all.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(),
            vec!["m0", "m1", "m2", "m3", "m4"]
        );
        let last_two = fake.fetch_recent(&channel(), 2).await.expect("fetch");
        assert_eq!(
            last_two
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>(),
            vec!["m3", "m4"],
            "a limited fetch must return the MOST RECENT messages, still oldest-first"
        );
    }

    #[tokio::test]
    async fn seeded_timestamps_rise_with_the_ids_past_the_hour() {
        // A step back framed by the cursor row's time (`Below::holds`)
        // reads a wrapped clock as pages that never advance: past sixty
        // seeds the old `seq % 60` minutes made newer rows older than the
        // cursor, and a seek stepped between two cursors for ever.
        let fake = FakeDiscord::new();
        let mut stamps = Vec::new();
        for i in 0..130 {
            let id = fake.seed(&channel(), "a", &format!("m{i}"));
            let state = fake.lock();
            let message = state.messages.iter().find(|m| m.id == id).expect("seeded");
            stamps.push(crate::clock::instant_ms(&message.timestamp).expect("dated"));
        }
        assert!(
            stamps.windows(2).all(|pair| pair[0] < pair[1]),
            "seeded timestamps must rise with the ids: {stamps:?}"
        );
    }

    #[tokio::test]
    async fn before_walks_backwards_and_after_walks_forwards_from_the_oldest() {
        // The asymmetry that is easy to get wrong. `before` yields the NEWEST messages older than
        // the cursor; `after` yields the OLDEST messages newer than it. A fake that took the
        // newest in both directions would certify a forward walk that skips whole spans against
        // live Discord.
        let fake = FakeDiscord::new();
        let mut ids = Vec::new();
        for i in 0..6 {
            ids.push(fake.seed(&channel(), "a", &format!("m{i}")));
        }
        let contents = |messages: &[Message]| {
            messages
                .iter()
                .map(|m| m.content.clone())
                .collect::<Vec<_>>()
        };

        let back = fake
            .fetch_page(&channel(), 2, Some(&ids[4]), None)
            .await
            .expect("fetch");
        assert_eq!(
            contents(&back),
            vec!["m2", "m3"],
            "before must return the newest messages OLDER than the cursor, oldest-first"
        );

        let forward = fake
            .fetch_page(&channel(), 2, None, Some(&ids[1]))
            .await
            .expect("fetch");
        assert_eq!(
            contents(&forward),
            vec!["m2", "m3"],
            "after must return the OLDEST messages newer than the cursor, not the newest ones"
        );

        assert!(
            fake.fetch_page(&channel(), 2, Some(&ids[0]), Some(&ids[1]))
                .await
                .is_err(),
            "both cursors at once must be refused here exactly as the real client refuses them"
        );
    }

    #[tokio::test]
    async fn timeline_pages_follow_the_same_cursor_rules_as_fetch_page() {
        let fake = FakeDiscord::new();
        let mut ids = Vec::new();
        for i in 0..6 {
            ids.push(fake.seed(&channel(), "a", &format!("m{i}")));
        }
        let request =
            |before: Option<String>, after: Option<String>| crate::threads::TimelineRequest {
                view: crate::threads::TimelineView::Main,
                thread_id: None,
                before,
                after,
                limit: 2,
            };
        let contents = |page: &crate::threads::TimelinePage| {
            page.messages
                .iter()
                .map(|message| message.content.clone())
                .collect::<Vec<_>>()
        };

        let newest = fake
            .fetch_timeline(&channel(), &request(None, None))
            .await
            .expect("timeline");
        assert_eq!(contents(&newest), vec!["m4", "m5"]);
        assert!(newest.has_more);
        assert_eq!(newest.next_before.as_deref(), Some(ids[4].as_str()));

        let back = fake
            .fetch_timeline(&channel(), &request(Some(ids[4].to_string()), None))
            .await
            .expect("timeline before");
        assert_eq!(contents(&back), vec!["m2", "m3"]);
    }

    /// `#3470`: the fake names its summaries whole, as a native inventory
    /// does, so a test of the recount doesn't pass here on evidence the
    /// real client wouldn't have given it — or fail for its absence.
    #[tokio::test]
    async fn timeline_pages_name_every_thread_past_the_limit() {
        let fake = FakeDiscord::new();
        for i in 0..3 {
            let root = fake.seed_thread_at(
                &channel(),
                "a",
                &format!("root {i}"),
                &format!("t{i}"),
                true,
                None,
                None,
            );
            fake.seed_thread_at(
                &channel(),
                "b",
                "a reply",
                &format!("t{i}"),
                false,
                Some(&root),
                None,
            );
        }
        // Replies with no root: the message views count the record, and the
        // list, which lists roots, doesn't.
        fake.seed_thread_at(&channel(), "b", "orphan", "t-orphan", false, None, None);
        let read = |view| {
            let fake = &fake;
            async move {
                fake.fetch_timeline(
                    &channel(),
                    &crate::threads::TimelineRequest {
                        view,
                        limit: 1,
                        ..crate::threads::TimelineRequest::default()
                    },
                )
                .await
                .expect("a page")
            }
        };
        let list = read(crate::threads::TimelineView::Threads).await;
        assert_eq!(list.threads.len(), 1);
        let mut counted: Vec<&str> = list
            .counted_threads
            .as_deref()
            .expect("the summaries")
            .iter()
            .map(|thread| thread.id.as_str())
            .collect();
        counted.sort_unstable();
        assert_eq!(counted, ["t0", "t1", "t2"]);
        let main = read(crate::threads::TimelineView::Main).await;
        assert_eq!(main.messages.len(), 1);
        let evidence = main.counted_threads.as_deref().expect("the summaries");
        let mut counted: Vec<&str> = evidence.iter().map(|thread| thread.id.as_str()).collect();
        counted.sort_unstable();
        assert_eq!(counted, ["t-orphan", "t0", "t1", "t2"]);
        let orphan = evidence
            .iter()
            .find(|thread| thread.id == "t-orphan")
            .expect("the reply-only thread");
        assert!(orphan.root.is_none());
        assert_eq!(orphan.title, "Thread", "no title from a withheld root");
    }

    #[tokio::test]
    async fn a_counted_root_says_its_exact_reply_count_and_each_seeded_reply_raises_it() {
        let fake = FakeDiscord::new();
        let root = fake.seed_thread_at(&channel(), "a", "counted root", "t-c", true, None, None);
        let plain = fake.seed_thread_at(&channel(), "a", "plain root", "t-p", true, None, None);
        fake.count_thread_replies(&root, 1);
        for text in ["one", "two"] {
            fake.seed_thread_at(&channel(), "b", text, "t-c", false, Some(&root), None);
            fake.seed_thread_at(&channel(), "b", text, "t-p", false, Some(&plain), None);
        }
        let page = fake
            .fetch_timeline(
                &channel(),
                &crate::threads::TimelineRequest {
                    view: crate::threads::TimelineView::Main,
                    thread_id: None,
                    before: None,
                    after: None,
                    limit: 50,
                },
            )
            .await
            .expect("main");
        let count_of = |id: &MessageId| {
            page.messages
                .iter()
                .find(|message| message.id == *id)
                .and_then(|message| message.thread.as_ref())
                .map(|thread| (thread.reply_count, thread.reply_count_exact))
        };
        assert_eq!(
            count_of(&root),
            Some((Some(3), true)),
            "1, then two replies seeded"
        );
        assert_eq!(
            count_of(&plain),
            Some((None, false)),
            "an uncounted root is as before"
        );
    }

    #[tokio::test]
    async fn posting_in_a_thread_forms_it_on_its_root() {
        // `#2812`: a reply post through the thread route forms the thread as Discord's
        // would — the root gains its record, threading turns on, the count rises — so a
        // scene posting roots through the real route can open the thread list.
        let fake = FakeDiscord::new();
        let root_id = fake.seed(&channel(), "a", "!@fake-agent pin");
        assert!(!fake.supports_threading());
        let reply = fake
            .post_in_thread(&channel(), root_id.as_str(), "on it", None)
            .await
            .expect("thread post forms the thread");
        assert!(fake.supports_threading());
        let reply_thread = reply.thread.expect("the reply carries its thread");
        assert_eq!(reply_thread.id, root_id.as_str());
        assert!(!reply_thread.is_root);
        let page = fake
            .fetch_timeline(
                &channel(),
                &crate::threads::TimelineRequest {
                    view: crate::threads::TimelineView::Main,
                    thread_id: None,
                    before: None,
                    after: None,
                    limit: 50,
                },
            )
            .await
            .expect("main timeline");
        assert!(page.has_threads, "the formed thread is not advertised");
        let held_root = page
            .messages
            .iter()
            .find(|held| held.id == root_id)
            .expect("the root is listed");
        let held_thread = held_root
            .thread
            .as_ref()
            .expect("the root gained its record");
        assert!(held_thread.is_root);
        assert_eq!(held_thread.reply_count, Some(1));
        assert!(held_thread.reply_count_exact);
        // An unknown thread is refused, as the real client's would be.
        assert!(fake
            .post_in_thread(&channel(), "no-such-thread", "x", None)
            .await
            .is_err());
        // And the formed thread lists in the Threads view, as Discord's active
        // listing would (the thread list's refresh reads it).
        let listed = fake
            .fetch_timeline(
                &channel(),
                &crate::threads::TimelineRequest {
                    view: crate::threads::TimelineView::Threads,
                    thread_id: None,
                    before: None,
                    after: None,
                    limit: 50,
                },
            )
            .await
            .expect("threads timeline");
        assert!(listed.has_threads);
        assert_eq!(listed.threads.len(), 1);
        assert_eq!(listed.threads[0].id, root_id.as_str());
        assert_eq!(listed.threads[0].reply_count, Some(1));
    }

    #[tokio::test]
    async fn a_seeded_thread_is_read_back_as_a_thread_timeline() {
        let fake = FakeDiscord::new();
        let root = fake.seed_thread_at(
            &channel(),
            "a",
            "thread root",
            "thread-1",
            true,
            None,
            Some(1_787_233_800_000),
        );
        fake.seed_thread_at(
            &channel(),
            "b",
            "thread reply",
            "thread-1",
            false,
            Some(&root),
            Some(1_787_233_860_000),
        );
        assert!(fake.supports_threading());
        let page = fake
            .fetch_timeline(
                &channel(),
                &crate::threads::TimelineRequest {
                    view: crate::threads::TimelineView::Thread,
                    thread_id: Some("thread-1".to_owned()),
                    before: None,
                    after: None,
                    limit: 50,
                },
            )
            .await
            .expect("thread timeline");
        assert_eq!(
            page.messages
                .iter()
                .map(|message| message.content.as_str())
                .collect::<Vec<_>>(),
            vec!["thread root", "thread reply"]
        );
        // The thread-list view lists the seeded thread (`#2812`: the fake lists its
        // threads as Discord's active listing would).
        let listed = fake
            .fetch_timeline(
                &channel(),
                &crate::threads::TimelineRequest {
                    view: crate::threads::TimelineView::Threads,
                    thread_id: None,
                    before: None,
                    after: None,
                    limit: 50,
                },
            )
            .await
            .expect("threads timeline");
        assert!(listed.has_threads);
        assert_eq!(listed.threads.len(), 1);
        assert_eq!(listed.threads[0].id, "thread-1");
    }

    #[tokio::test]
    async fn a_seeded_instant_is_carried_by_the_id_as_well_as_the_timestamp() {
        let fake = FakeDiscord::new();
        let at = 1_787_233_885_123;
        let id = fake.seed_at(&channel(), "a", "on the hour", at);
        assert_eq!(id.created_at_ms(), Some(at));
        let messages = fake.fetch_recent(&channel(), 10).await.expect("fetch");
        assert_eq!(messages[0].id, id);
        assert_eq!(
            messages[0].timestamp,
            crate::clock::iso_from_ms(at),
            "the id and the timestamp must agree, or a time-range test proves nothing"
        );
    }

    #[tokio::test]
    async fn fetch_does_not_leak_other_channels() {
        let fake = FakeDiscord::new();
        fake.seed(&channel(), "a", "mine");
        fake.seed(&ChannelId("other".to_owned()), "a", "not mine");
        let messages = fake.fetch_recent(&channel(), 100).await.expect("fetch");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].content, "mine");
    }

    #[tokio::test]
    async fn post_records_and_is_visible_to_a_later_fetch() {
        let fake = FakeDiscord::new();
        let target = fake.seed(&channel(), "a", "question");
        let posted = fake
            .post_message(&channel(), "answer", Some(&target))
            .await
            .expect("post");
        assert_eq!(posted.content, "answer");
        assert_eq!(
            fake.posted(),
            vec![PostedMessage {
                channel: channel(),
                content: "answer".to_owned(),
                reply_to: Some(target),
            }]
        );
        let messages = fake.fetch_recent(&channel(), 100).await.expect("fetch");
        assert_eq!(messages.last().expect("non-empty").content, "answer");
    }

    #[tokio::test]
    async fn the_fake_enforces_the_real_clients_refusals() {
        let fake = FakeDiscord::new();
        assert!(matches!(
            fake.post_message(&channel(), "", None).await,
            Err(DiscordError::Refused(_))
        ));
        assert!(
            fake.posted().is_empty(),
            "a refused post must not be recorded"
        );
    }

    #[tokio::test]
    async fn a_channel_this_fake_does_not_have_is_refused_the_way_discord_refuses_it() {
        // The load-bearing property: this fake can FAIL. If it answered an unknown channel with
        // an empty success, the startup probe would pass against it no matter what, and would be
        // evidence of nothing.
        let fake = FakeDiscord::new();
        let error = fake
            .fetch_recent(&ChannelId("nope".to_owned()), 1)
            .await
            .expect_err("a channel this fake was never given must not read as empty-but-fine");
        match error {
            DiscordError::Status { status, body } => {
                assert_eq!(status, 404);
                assert!(body.contains("10003"), "{body}");
            }
            other => panic!("expected Discord's own 404 shape, got {other:?}"),
        }
        assert!(
            fake.post_message(&ChannelId("nope".to_owned()), "hello", None)
                .await
                .is_err(),
            "posting to a channel this fake does not have must fail too"
        );
        // Registering it, with nothing in it, is the empty-but-real channel.
        fake.register_channel(&ChannelId("nope".to_owned()));
        assert!(fake
            .fetch_recent(&ChannelId("nope".to_owned()), 1)
            .await
            .expect("a registered channel reads")
            .is_empty());
    }

    #[tokio::test]
    async fn every_author_carries_a_distinct_snowflake_that_survives_a_fetch() {
        let fake = FakeDiscord::new();
        fake.seed(&channel(), "codex-eng", "one");
        fake.seed(&channel(), "coder-bot", "two");
        fake.seed(&channel(), "codex-eng", "three");
        let messages = fake.fetch_recent(&channel(), 100).await.expect("fetch");
        assert_eq!(
            messages[0].author_id, messages[2].author_id,
            "the same author must keep the same id"
        );
        assert_ne!(
            messages[0].author_id, messages[1].author_id,
            "two authors sharing one id would let a test pass while mentioning the wrong person"
        );
        assert!(
            messages[1].author_is_bot,
            "the bot author is still a bot; it just also has an id"
        );
        assert_eq!(
            fake.author_id("codex-eng"),
            Some(messages[0].author_id.clone())
        );
        assert_eq!(
            fake.author_id("nobody-here"),
            None,
            "this fake is not a user directory: it only knows who has spoken"
        );
        // Found by mutation: handing every author its own MESSAGE id kept this fake internally
        // consistent, so every test still passed while user ids and message ids shared one
        // namespace. A server that confused the two would then have been certified by the
        // fixture. The two spaces must not overlap.
        let message_ids: Vec<&str> = messages.iter().map(|m| m.id.as_str()).collect();
        for message in &messages {
            assert!(
                !message_ids.contains(&message.author_id.as_str()),
                "author id {} is also a message id: the fake's id spaces overlap",
                message.author_id
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_429_is_waited_out_and_the_read_succeeds_instead_of_failing() {
        // The gap this closes. Before, a 429 came back as `DiscordError::Status { status: 429 }`
        // and the API layer turned it into HTTP 502 — a question that would have been answered
        // half a second later instead failed.
        let fake = FakeDiscord::new();
        fake.seed(&channel(), "a", "hello");
        fake.rate_limit_next(2, Duration::from_millis(750), false);
        let started = tokio::time::Instant::now();
        let messages = fake
            .fetch_recent(&channel(), 10)
            .await
            .expect("a rate limit that clears must not surface as a failure");
        assert_eq!(messages.len(), 1);
        assert_eq!(
            started.elapsed(),
            Duration::from_millis(1500),
            "it must have waited the 750ms Discord asked for, twice"
        );
        assert_eq!(fake.fetch_count(), 3, "one original and two retries");
        assert_eq!(fake.limiter().stats().retries, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_posted_reply_survives_a_rate_limit_too() {
        let fake = FakeDiscord::new();
        let target = fake.seed(&channel(), "a", "question");
        fake.rate_limit_next(1, Duration::from_millis(400), false);
        let posted = fake
            .post_message(&channel(), "answer", Some(&target))
            .await
            .expect("the retry posts it");
        assert_eq!(posted.content, "answer");
        assert_eq!(
            fake.posted().len(),
            1,
            "a retried post must be posted ONCE, not once per attempt"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_exhausted_retry_budget_fails_loudly_and_names_the_rate_limit() {
        // The budget must not be a way of failing quietly: a caller that cannot tell quota from
        // an outage cannot do anything sensible about either.
        let fake = FakeDiscord::with_retry_policy(RetryPolicy {
            max_attempts: 2,
            max_total_wait: Duration::from_secs(30),
        });
        fake.seed(&channel(), "a", "hello");
        fake.rate_limit_next(5, Duration::from_millis(300), false);
        let error = fake
            .fetch_recent(&channel(), 10)
            .await
            .expect_err("a limit that never clears must not read as an empty channel");
        assert_eq!(fake.fetch_count(), 2, "bounded: two attempts, then stop");
        let message = error.to_string();
        assert!(
            message.contains("RATE LIMIT"),
            "the reason must name the rate limit: {message}"
        );
        match error {
            DiscordError::RateLimited(detail) => {
                assert_eq!(detail.attempts, 2);
                assert!(!detail.global);
                assert_eq!(detail.retry_after, Duration::from_millis(300));
            }
            other => panic!("expected a rate limit, got {other:?}"),
        }
    }

    /// A fake that never retries, so a rejection LEAVES its window standing for the next caller.
    fn no_retries() -> FakeDiscord {
        FakeDiscord::with_retry_policy(RetryPolicy {
            max_attempts: 1,
            max_total_wait: Duration::from_secs(30),
        })
    }

    #[tokio::test(start_paused = true)]
    async fn a_global_limit_holds_back_a_channel_that_never_saw_it() {
        // Discord's global limit is on the TOKEN. Filing it under the channel that observed it
        // would let the very next channel spend a request walking into the identical wall.
        let other = ChannelId("c2".to_owned());
        let fake = no_retries();
        fake.seed(&channel(), "a", "one");
        fake.seed(&other, "a", "two");

        fake.rate_limit_next(1, Duration::from_secs(5), true);
        fake.fetch_recent(&channel(), 10)
            .await
            .expect_err("one attempt, so this one gives up");
        let spent = fake.fetch_count();

        let started = tokio::time::Instant::now();
        fake.fetch_recent(&other, 10)
            .await
            .expect("the other channel reads once the global window passes");
        assert_eq!(
            started.elapsed(),
            Duration::from_secs(5),
            "a GLOBAL limit is the whole token: every channel waits behind it"
        );
        assert_eq!(
            fake.fetch_count(),
            spent + 1,
            "and the doomed request was held rather than sent and rejected"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_per_route_limit_holds_back_only_its_own_channel() {
        // The contrast that makes the test above mean something: treating every 429 as global
        // would stall the whole server on one busy channel.
        let other = ChannelId("c2".to_owned());
        let fake = no_retries();
        fake.seed(&channel(), "a", "one");
        fake.seed(&other, "a", "two");

        fake.rate_limit_next(1, Duration::from_secs(5), false);
        fake.fetch_recent(&channel(), 10)
            .await
            .expect_err("one attempt, so this one gives up");

        let started = tokio::time::Instant::now();
        fake.fetch_recent(&other, 10)
            .await
            .expect("a different channel is a different bucket");
        assert_eq!(
            started.elapsed(),
            Duration::ZERO,
            "one channel's bucket must not stall every other channel"
        );

        // ...and the channel that WAS limited is held back rather than sent again.
        let held = tokio::time::Instant::now();
        fake.fetch_recent(&channel(), 10)
            .await
            .expect("reads once its own window passes");
        assert_eq!(held.elapsed(), Duration::from_secs(5));
    }

    #[tokio::test(start_paused = true)]
    async fn an_empty_bucket_is_waited_out_rather_than_spent_on_a_certain_rejection() {
        let fake = FakeDiscord::new();
        fake.seed(&channel(), "a", "hello");
        // Discord's accounting on a SUCCESSFUL answer: no requests left, refilling in two seconds.
        fake.set_bucket(0, Duration::from_secs(2));
        fake.fetch_recent(&channel(), 10).await.expect("reads");
        let after_first = fake.fetch_count();

        let started = tokio::time::Instant::now();
        fake.fetch_recent(&channel(), 10).await.expect("reads");
        assert_eq!(
            started.elapsed(),
            Duration::from_secs(2),
            "the next request was known to be doomed and must be held, not sent"
        );
        assert_eq!(
            fake.fetch_count(),
            after_first + 1,
            "held back, then sent exactly once"
        );
        assert_eq!(fake.limiter().stats().preempted, 1);
    }

    #[tokio::test]
    async fn injected_failures_surface() {
        let fake = FakeDiscord::new();
        fake.register_channel(&channel());
        fake.fail_next("network down");
        assert!(matches!(
            fake.fetch_recent(&channel(), 10).await,
            Err(DiscordError::Transport(_))
        ));
        // The failure is one-shot.
        assert!(fake.fetch_recent(&channel(), 10).await.is_ok());
    }
}
