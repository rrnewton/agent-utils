//! The inbound subscription backend.
//!
//! [`SlackBackend`] implements the provider-neutral [`ChatSubscriptionBackend`] so the generic
//! process server (`chat_subscription_plugin::serve_stdio`) can host it. One subscription opens one
//! transport event stream for the configured channels and maps each sequenced event to one batch:
//!
//! * a `message.created` event in a configured channel, from an allowed sender, not an edit or
//!   join notice, and not starting with an ignored prefix, becomes a
//!   `message_created` event. Its thread is the thread root's `ts` (the message's own `ts` for a
//!   top-level message), so replies to a thread route back into that thread;
//! * an otherwise eligible new message from another sender, or with an ignored prefix, becomes
//!   a metadata-only `message_rejected` candidate. The outbound helper verifies the author's
//!   account is human before adding a rejection reaction; message annotations are insufficient;
//! * a message carrying `!nobots` as its own token (#3171 chat-nobots-token) becomes a
//!   `checkpoint` and nothing else, whoever sent it, and the rescan never queues one. Judging
//!   it here matters, because the rejection above carries no text for the bridge to judge, and
//!   because the full text is still here before any truncation. A listed relay peer is exempt:
//!   its signed envelope can quote the token as prose;
//! * every other sequenced event becomes a `checkpoint`, so the cursor still advances.
//!
//! # Cursor and recovery
//!
//! The durable cursor is `slack1:seq:<n>`, the provider's event sequence number of the batch, or
//! `slack1:since:<unix ms>` before the first event has been seen. A restart resumes the stream at
//! `--catchup=<n>` (or `--since=<seconds>`), skips events at or before the saved sequence, and
//! carries on. Batches are built only from the event itself, so a replayed event produces an
//! identical batch. A new lineage (no cursor) first commits a `checkpoint` at
//! `slack1:since:<start - initial_backfill_seconds>`; messages created before that instant are
//! never delivered. A provider report of lost events, or a saved position the provider can no
//! longer replay, becomes a `gap`, which stops the bridge for operator review.
//!
//! # Keeping the cursor inside the stream's retention
//!
//! The stream retains events for a bounded time (about eight hours) and its sequence counts
//! every event the client receives, while the client passes on only the configured channel's
//! messages. A cursor that moved only with those messages fell out of the retention in a quiet
//! channel, and the next restart found a gap (#399 slack-quiet-cursor). So when the transport
//! proves a later position ([`StreamRecord::Position`]: every event at or before it has already
//! been returned; see [`crate::cli::PositionProof`] for how the client's output proves one),
//! the driver commits a `checkpoint` there. A proof comes once per stream, after its catch-up,
//! so when the cursor has not moved for `cursor_refresh_seconds` the driver closes the stream
//! and opens a new one from its committed sequence; that stream's catch-up drains to the head
//! and proves it. Reopening loses nothing: the new stream replays everything after the
//! committed sequence, and no batch is outstanding at that point. A time cursor
//! (`slack1:since:`) is never moved this way, since its resume is not a sequence catch-up.
//!
//! A reopened stream that proves nothing (the override subscription mode, a failed catch-up,
//! client output this plugin does not recognise) would restart catch-up from the same and
//! ever older sequence, until that fell out of the retention itself. So staleness is measured
//! from the last cursor move, never from a reopen; the override mode never reopens; and once a
//! reopened stream has gone `cursor_refresh_seconds` without a proof, the driver stops
//! reopening for the life of the subscription and says so in the diagnostics log. If an event
//! ever arrives at or before a proven position without having been delivered, the proof was
//! wrong and events may be lost, so the driver reports a `gap` rather than skip it.
//!
//! # Whose events the stream carries
//!
//! The event stream carries the channel events delivered to the identity the client runs as.
//! Slack delivers channel message events to a human member's own subscription, not to an app's
//! Crewmate: on 2026-10-19 a tail run as the posting app's Crewmate subscribed and received no
//! event for hours, while the same tail run as the owner caught up at once (#390
//! slack-inbound-identity). So `cli_path` must run as a member, while the outbound helper's own
//! `--cli` may run as the Crewmate. The diagnostics log warns once when the client's standard
//! error names a Crewmate, and notes once when a stream stays subscribed for
//! [`QUIET_NOTICE_MILLIS`] with no event at all, which in a busy channel points the same way.
//!
//! # Rescan: messages the stream never carries
//!
//! The stream does not carry every message. A message with an attached file never arrives at all
//! (#415 slack-file-share-delivery; #485 chat-file-messages: nine of the owner's screenshots in four
//! days), so neither its text nor its file reached the agent. So every `rescan_interval_seconds`
//! (90 by default; 0 turns it off), when the stream is idle and has caught up (a tail heartbeat,
//! an event past the resume position or a proven position, or ten minutes), the driver lists each
//! configured channel's history from the last `rescan_window_seconds` (a day by default), the
//! threads in it with replies it has not listed, and the threads the stream recently carried a
//! reply in, through [`SlackTransport::scan_messages`] as the same member the tail runs as. Waiting
//! for the stream to catch up matters: after a rolled-back admission the bridge needs that batch
//! again before any other, and only the stream can replay a stream batch. A message at least [`rescan::GRACE_MILLIS`] old that the stream did not carry and
//! the rescan has not delivered goes through the same admission as a stream message, and an
//! admitted one becomes its own batch. Its text ends with a note that it came by the rescan
//! and, when it has files, their IDs and the exact command to download each to a temporary path;
//! a stream message with files gets the same file note.
//!
//! Listings cost the identity the stream runs as, shared with every other bridge of that person
//! on the host (#690 muse-bridge-rescan-intake), so a pass lists a thread only when its history
//! row says something could be rescued: its newest reply is past the grace period, and the
//! replies it gained since its last listing were not all carried by the stream; an active
//! thread whose root the history listing shows is decided by that row. Every listing call spends
//! the host-wide budget in [`crate::budget`], and a rate-limited one makes every bridge of that
//! budget back off; each pass logs its calls.
//!
//! A pass runs in the driver loop, so after its first history listing it stops, between
//! listings and while it waits out a rate limit, as soon as a live stream event is waiting; the
//! next pass comes after the usual interval. Listing threads and honouring Slack's rate-limit
//! waits once held live messages for up to a minute (#679 muse-bridge-study).
//!
//! # Relay poll: relay posts the stream never carries, without the settle
//!
//! In a configured relay channel, posts by other bots never arrive on the stream at all — the
//! client emits no posts by other bots, and every host posts to the relay as the same bot — so
//! a relay post's only path in was the general rescan: up to one interval (90 s) after the
//! stream had caught up, which after a restart on a quiet tail can take the ten-minute settle
//! fallback, plus the 15 s grace (#769 relay-rescan-settle-latency; measured 77-540 s against
//! 2-3 s direct). `relay_poll_seconds` (5-60, absent = off) instead lists only the configured
//! relay channels on its own cadence, independent of the general rescan: one history listing
//! per relay channel per poll, plus a listing of each thread in it with replies newer than the
//! last listing (receipts live in the envelope post's thread), through the same listings.
//!
//! The relay poll waits for no settle, and that is safe. The settle exists so a pass cannot
//! offer a rescued batch ahead of the stream batch a rolled-back admission requires again:
//! only the stream can replay a stream batch. A relay batch can never be that batch — its
//! post, by construction, is one the stream does not carry. The two replay mechanisms stay
//! ahead of any new relay batch regardless: an unacknowledged rescued batch is offered again
//! first, identical, from its durable pending record, and the driver offers one batch at a
//! time (a second `next_item` before acknowledgement is a backpressure violation), so a
//! stream replay still happens in stream order from the same base cursor. A relay batch's
//! own cursor is the cursor before it with the rescue suffix, exactly like a rescued one, so
//! it consumes and alters no stream position. The poll considers only posts whose author
//! is one of the channel's configured relay peers, and replies by those peers: a person's
//! post in a relay channel is one the stream DOES carry, so it is left to the stream and
//! the settle-gated general rescan, never raced by the poll.
//!
//! The relay poll also has no grace period, where the general rescan leaves a message to the
//! stream for 15 s. That grace exists only to give the stream first chance at a message it
//! normally carries within a second; a bot post is complete when it is posted, the listing
//! returns it whole, and the stream will never carry it, so waiting would buy nothing.
//!
//! Admission, the ledger, and dedup are the rescan's own (`admit`, `consider`, the same
//! queue and pending record), so a post the general rescan also finds is delivered once.
//! The relay poll spends its own smaller host-wide budget
//! ([`crate::budget::CallBudget::for_relay_identity`], half the rescan's allowance), never
//! the owner rescan's: a rate limit or back-off the poll causes holds only the poll, so a
//! busy relay channel cannot starve the owner channel's rescan (#1892, where the poll's
//! history calls exhausted the shared limit and every owner pass then listed nothing).
//! A general pass likewise lists its non-relay (owner) channels before any relay channel,
//! so a pass that runs out of budget has already served the owner channel. One exception
//! keeps delivery receipts from starving during a hold (#805): when the budget is holding
//! every bridge back, the poll may still list at most three already-tracked relay threads
//! per poll, spending past the back-off but never past the half-budget headroom — unless
//! the hold was caused by `conversations.replies` itself, whose Retry-After is honoured in
//! full. Each rate-limited listing is logged with its method and channel, and the relay
//! budget records the causing method with the hold. The poll also
//! stops for the minute once half its own per-minute budget is used. The effective interval is floored at
//! [`MIN_RELAY_POLL_SECONDS`] seconds whatever was configured (a faster setting is
//! accepted and clamped, and the clamp is logged), and one poll lists at most
//! [`MAX_RELAY_THREADS_PER_POLL`] threads, the rest staying due for the next poll
//! (#1682 slack-rate-limit-budget: the 15 s poll was the bridge's largest listing
//! spender, duplicating reads of channels another reader also lists). At the floor
//! one relay channel costs at most 2 history listings a minute plus the capped
//! thread listings — against the relay budget's default of 10 calls a minute, so several
//! bridges polling one channel still share one relay budget.
//!
//! A rescued batch's cursor is the cursor before it with `;rescued:<channel>/<ts>` appended, so a
//! subscription resumed from it resumes the stream where the cursor before it did. Which messages
//! the stream carried and the rescan delivered, and the one rescued batch not yet acknowledged,
//! are kept durably in [`rescan::Ledger`] beside the diagnostics log; without a diagnostics log the
//! rescan stays off. The ledger is what lets the bridge admit a message seen both ways once, never
//! offer an edited message again as new, and receive an identical rescued batch again after a
//! restart (see the [`rescan`] module). A pass is bounded in pages, threads, messages and time,
//! backs off exponentially after a failed listing, and logs what it rescued.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chat_subscription::{
    BackendCapabilities, BackendFailure, CancellationError, ChannelId, ChatSubscriptionBackend,
    ChatSubscriptionCancellation, ChatSubscriptionDriver, CommittableEvent, DeliveryBatch,
    DeliveryId, EventKind, EventSequence, Heartbeat, InboundMessage, MessageId, ProviderCursor,
    ProviderPayload, ReconciliationGap, RejectedMessage, RejectionReason, ReplaySupport, SenderId,
    SubscribeRequest, SubscriptionItem, ThreadId,
};
use serde_json::{Map, Value};

use crate::cli::{CliOptions, CliTransport, TailOptions};
use crate::diag::{unix_millis, Diagnostics};
use crate::ids;
use crate::rescan::{self, message_key, Ledger, PendingRescue};
use crate::transport::{
    Catchup, EventStream, ScanPage, ScanQuery, SlackMessage, SlackTransport, StreamCancel,
    StreamRecord, StreamWait, SubscribeSpec, TransportError, WebApiTransport,
};

/// Schema of `backend_configuration` for this plugin.
pub const CONFIGURATION_SCHEMA: &str = "agentctl.slack.v1";
/// Schema of each delivered message's provider payload.
pub const PAYLOAD_SCHEMA: &str = "agentctl.slack.message.v1";
/// The `event_type` a posting client files its operation key (and, for a raw post, its raw
/// marker) under (#1136 raw-message-bridge).
const OP_KEY_EVENT_TYPE: &str = "vibe_talk_op_key";
/// The `admit` refusal for a message the bots must leave alone. Callers match
/// on it, so it isn't a spelling each of them repeats.
const NO_BOTS_REFUSAL: &str = "!nobots";

/// Whether inbound message `metadata` (compact JSON, or none) marks its message raw: exactly
/// `event_type` [`OP_KEY_EVENT_TYPE`] with `event_payload.raw` the boolean `true`. Anything
/// else — absent, unparsable, another type, a non-boolean — is not raw, so a malformed marker
/// fails closed to ordinary delivery.
fn raw_marked(metadata: Option<&str>) -> bool {
    let Some(metadata) = metadata else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<Value>(metadata) else {
        return false;
    };
    value.get("event_type").and_then(Value::as_str) == Some(OP_KEY_EVENT_TYPE)
        && value
            .get("event_payload")
            .and_then(|payload| payload.get("raw"))
            .and_then(Value::as_bool)
            == Some(true)
}
/// Backend name reported in capabilities.
pub const BACKEND_NAME: &str = "slack";
const CURSOR_PREFIX: &str = "slack1:";
const MAX_CHANNELS: usize = 8;
const MAX_IGNORED_PREFIXES: usize = 32;
// Subtypes that still carry a human message; every other subtype (edits, joins, topic changes,
// bot posts) is not a request.
const MESSAGE_SUBTYPES: &[&str] = &["thread_broadcast", "file_share", "me_message"];
const TRUNCATION_MARKER: &str = "\n[message truncated by the Slack provider]";
/// Most JSON-escaped bytes one message's text may take, so it always fits a delivery batch
/// (`chat_subscription::MAX_BATCH_BYTES`, 512 KiB) with the rest of its event.
const MAX_ESCAPED_TEXT_BYTES: usize = 384 * 1_024;
/// Default `cursor_refresh_seconds`: well inside the stream's retention of about eight hours.
pub const DEFAULT_CURSOR_REFRESH: Duration = Duration::from_secs(2 * 60 * 60);
/// How long a stream may stay subscribed without any event before the diagnostics log notes it.
pub const QUIET_NOTICE_MILLIS: u64 = 30 * 60 * 1_000;
/// How many of the newest message timestamps a subscription remembers having carried, to notice a
/// thread reply whose root it never carried.
const MAX_CARRIED: usize = 4_096;
const CREWMATE_WARNING: &str = "warning: the event stream client's output names a Crewmate, \
so the tail may run as an app's Crewmate; Slack delivers channel message events to a human \
member's own subscription, not to an app's Crewmate, so such a tail receives none. Point cli_path \
at a client that runs as the human member, and keep the Crewmate for the outbound helper's --cli";

/// Which transport reaches Slack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportKind {
    /// An installed Slack command-line client ([`CliTransport`]).
    Cli,
    /// The direct Slack Web API ([`WebApiTransport`], not implemented in this release).
    WebApi,
}

/// Validated `backend_configuration.data` for schema [`CONFIGURATION_SCHEMA`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginConfig {
    /// Selected transport.
    pub transport: TransportKind,
    /// Client settings, required for the CLI transport.
    pub cli: Option<CliOptions>,
    /// Seconds between idle heartbeats sent to the host.
    pub heartbeat_interval: Duration,
    /// Reopen the stream when a sequence cursor has not moved for this long; `None` never does.
    pub cursor_refresh: Option<Duration>,
    /// A new lineage also delivers messages created this many seconds before start.
    pub initial_backfill_seconds: u64,
    /// Messages starting with one of these (after leading whitespace) are never delivered.
    pub ignore_text_prefixes: Vec<String>,
    /// Diagnostics file.
    pub diagnostics_log: Option<PathBuf>,
    /// How often to rescan for messages the stream did not carry; `None` never does.
    pub rescan_interval: Option<Duration>,
    /// How far back a rescan looks.
    pub rescan_window: Duration,
    /// Listing calls per minute that every bridge sharing `rescan_budget_key` on this host may
    /// make together; 0 is unlimited (#690 muse-bridge-rescan-intake).
    pub rescan_calls_per_minute: u64,
    /// The name of the host-wide listing budget, by default the user's one (`user`).
    pub rescan_budget_key: String,
    /// How long a thread an allowed sender wrote in stays watched after its newest known message;
    /// `None` watches none (#2366 slack-old-thread-reply-late; see [`crate::watch`]).
    pub rescan_watch: Option<Duration>,
    /// Keys this plugin does not know, sorted: ignored, and named in the diagnostics each time a
    /// subscription starts.
    pub ignored_keys: Vec<String>,
    /// Chat relay channels: channel ID -> peer bot user IDs whose posts this
    /// provider admits there (including `bot_message` posts) for the bridge's
    /// relay class. This only widens delivery to the bridge; it grants no
    /// owner authority, and the bridge never types these posts.
    pub relay_peers: std::collections::BTreeMap<String, Vec<String>>,
    /// How often to poll only the relay channels' history, independently
    /// of the general rescan and without its settle or grace (#769);
    /// `None` never polls (the default, today's behaviour).
    pub relay_poll: Option<Duration>,
}

fn failure(code: &str, detail: impl Into<String>, retryable: bool) -> BackendFailure {
    let detail = crate::transport::bounded(&detail.into());
    BackendFailure::new(crate::transport::slug(code), detail, retryable)
        .expect("bounded slug and detail are valid")
}

fn invalid(detail: impl Into<String>) -> BackendFailure {
    failure("slack_configuration_invalid", detail, false)
}

fn optional_string(data: &Map<String, Value>, key: &str) -> Result<Option<String>, BackendFailure> {
    match data.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value))
            if !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control) =>
        {
            Ok(Some(value.clone()))
        }
        Some(_) => Err(invalid(format!(
            "{key} must be a nonempty single-line string of at most 256 bytes"
        ))),
    }
}

fn optional_seconds(
    data: &Map<String, Value>,
    key: &str,
    range: std::ops::RangeInclusive<u64>,
) -> Result<Option<u64>, BackendFailure> {
    match data.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|seconds| range.contains(seconds))
            .map(Some)
            .ok_or_else(|| {
                invalid(format!(
                    "{key} must be an integer from {} to {}",
                    range.start(),
                    range.end()
                ))
            }),
    }
}

impl PluginConfig {
    /// Parse and validate the host-supplied configuration. A key this plugin does not know is
    /// collected in [`Self::ignored_keys`] rather than refused, so a configuration written for a
    /// newer plugin still starts this one.
    ///
    /// # Errors
    ///
    /// Returns a non-retryable [`BackendFailure`] describing the first invalid field.
    pub fn from_request(request: &SubscribeRequest) -> Result<Self, BackendFailure> {
        let configuration = request.backend_configuration().ok_or_else(|| {
            invalid(format!(
                "backend_configuration with schema {CONFIGURATION_SCHEMA} is required"
            ))
        })?;
        if configuration.schema() != CONFIGURATION_SCHEMA {
            return Err(invalid(format!(
                "backend_configuration schema must be {CONFIGURATION_SCHEMA}"
            )));
        }
        let data = configuration.data();
        const KNOWN: &[&str] = &[
            "transport",
            "cli_path",
            "cli_environment",
            "cli_timeout_seconds",
            "device_id",
            "caller",
            "subscriber_app_id",
            "subscription_mode",
            "tail_heartbeat_seconds",
            "tail_stall_timeout_seconds",
            "heartbeat_interval_seconds",
            "cursor_refresh_seconds",
            "initial_backfill_seconds",
            "ignore_text_prefixes",
            "diagnostics_log",
            "rescan_interval_seconds",
            "rescan_window_seconds",
            "rescan_calls_per_minute",
            "rescan_budget_key",
            "rescan_watch_seconds",
            "relay_channels",
            "relay_poll_seconds",
        ];
        let mut ignored_keys: Vec<String> = data
            .keys()
            .filter(|key| !KNOWN.contains(&key.as_str()))
            .cloned()
            .collect();
        ignored_keys.sort();
        let transport = match optional_string(data, "transport")?.as_deref() {
            None | Some("cli") => TransportKind::Cli,
            Some("web_api") => TransportKind::WebApi,
            Some(_) => return Err(invalid("transport must be \"cli\" or \"web_api\"")),
        };
        let mut environment = Vec::new();
        match data.get("cli_environment") {
            None | Some(Value::Null) => {}
            Some(Value::Object(values)) if values.len() <= 32 => {
                for (name, value) in values {
                    let valid_name = !name.is_empty()
                        && name.len() <= 128
                        && name
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                        && !name.as_bytes()[0].is_ascii_digit();
                    let Some(value) = value
                        .as_str()
                        .filter(|value| value.len() <= 4_096 && !value.contains('\0'))
                    else {
                        return Err(invalid(
                            "cli_environment values must be strings of at most 4096 bytes",
                        ));
                    };
                    if !valid_name {
                        return Err(invalid(
                            "cli_environment names must match [A-Za-z_][A-Za-z0-9_]*",
                        ));
                    }
                    environment.push((name.clone(), value.to_owned()));
                }
            }
            Some(_) => {
                return Err(invalid(
                    "cli_environment must be an object of at most 32 names",
                ))
            }
        }
        let cli = match transport {
            TransportKind::WebApi => None,
            TransportKind::Cli => {
                let program = optional_string(data, "cli_path")?
                    .map(PathBuf::from)
                    .filter(|path| path.is_absolute())
                    .ok_or_else(|| {
                        invalid("cli_path must be the absolute path of the Slack client")
                    })?;
                Some(CliOptions {
                    program,
                    prefix_arguments: Vec::new(),
                    identity: crate::cli::ClientIdentity::User,
                    environment,
                    timeout: Duration::from_secs(
                        optional_seconds(data, "cli_timeout_seconds", 1..=120)?.unwrap_or(60),
                    ),
                    tail: TailOptions {
                        device_id: optional_string(data, "device_id")?,
                        caller: optional_string(data, "caller")?,
                        subscriber_app_id: optional_string(data, "subscriber_app_id")?,
                        mode: optional_string(data, "subscription_mode")?,
                        heartbeat_seconds: optional_seconds(
                            data,
                            "tail_heartbeat_seconds",
                            1..=3_600,
                        )?,
                        stall_timeout_seconds: optional_seconds(
                            data,
                            "tail_stall_timeout_seconds",
                            10..=86_400,
                        )?,
                    },
                    diagnostics_log: None,
                })
            }
        };
        let ignore_text_prefixes = match data.get("ignore_text_prefixes") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(values)) if values.len() <= MAX_IGNORED_PREFIXES => values
                .iter()
                .map(|value| {
                    value
                        .as_str()
                        .filter(|prefix| !prefix.is_empty() && prefix.len() <= 256)
                        .map(str::to_owned)
                        .ok_or_else(|| invalid("ignore_text_prefixes entries must be nonempty strings of at most 256 bytes"))
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(invalid("ignore_text_prefixes must be a list of at most 32 strings")),
        };
        let cursor_refresh = match optional_seconds(data, "cursor_refresh_seconds", 0..=21_600)? {
            None => Some(DEFAULT_CURSOR_REFRESH),
            Some(0) => None,
            Some(seconds) if seconds < 600 => {
                return Err(invalid(
                    "cursor_refresh_seconds must be 0 (never) or from 600 to 21600",
                ))
            }
            Some(seconds) => Some(Duration::from_secs(seconds)),
        };
        let rescan_interval = match optional_seconds(data, "rescan_interval_seconds", 0..=3_600)? {
            None => Some(rescan::DEFAULT_INTERVAL),
            Some(0) => None,
            Some(seconds) if seconds < 30 => {
                return Err(invalid(
                    "rescan_interval_seconds must be 0 (never) or from 30 to 3600",
                ))
            }
            Some(seconds) => Some(Duration::from_secs(seconds)),
        };
        let rescan_window = optional_seconds(data, "rescan_window_seconds", 600..=604_800)?
            .map_or(rescan::DEFAULT_WINDOW, Duration::from_secs);
        let rescan_watch = match optional_seconds(
            data,
            "rescan_watch_seconds",
            0..=crate::watch::MAX_WATCH_SECONDS,
        )? {
            None => Some(crate::watch::DEFAULT_WATCH),
            Some(0) => None,
            Some(seconds) if seconds < crate::watch::MIN_WATCH_SECONDS => {
                return Err(invalid(format!(
                    "rescan_watch_seconds must be 0 (never) or from {} to {}",
                    crate::watch::MIN_WATCH_SECONDS,
                    crate::watch::MAX_WATCH_SECONDS
                )))
            }
            Some(seconds) => Some(Duration::from_secs(seconds)),
        };
        let mut relay_peers: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        match data.get("relay_channels") {
            None | Some(Value::Null) => {}
            Some(Value::Array(entries)) if entries.len() <= 32 => {
                for entry in entries {
                    let channel = entry
                        .get("channel")
                        .and_then(Value::as_str)
                        .filter(|value| ids::valid_channel_id(value))
                        .ok_or_else(|| {
                            invalid("relay_channels entries need a valid Slack channel ID")
                        })?;
                    let peers = entry
                        .get("peer_senders")
                        .and_then(Value::as_array)
                        .ok_or_else(|| {
                            invalid("relay_channels peer_senders must be a list of Slack user IDs")
                        })?;
                    let mut ids = Vec::new();
                    for peer in peers {
                        let peer = peer
                            .as_str()
                            .filter(|value| ids::valid_user_id(value))
                            .ok_or_else(|| {
                                invalid("relay_channels peer_senders must be Slack user IDs")
                            })?;
                        ids.push(peer.to_owned());
                    }
                    if ids.is_empty() {
                        return Err(invalid("relay_channels peer_senders must not be empty"));
                    }
                    relay_peers.insert(channel.to_owned(), ids);
                }
            }
            Some(_) => {
                return Err(invalid(
                    "relay_channels must be a list of at most 32 {channel, peer_senders} entries",
                ))
            }
        }
        Ok(Self {
            transport,
            cli,
            heartbeat_interval: Duration::from_secs(
                optional_seconds(data, "heartbeat_interval_seconds", 1..=300)?.unwrap_or(30),
            ),
            cursor_refresh,
            initial_backfill_seconds: optional_seconds(
                data,
                "initial_backfill_seconds",
                0..=86_400,
            )?
            .unwrap_or(0),
            ignore_text_prefixes,
            diagnostics_log: optional_string(data, "diagnostics_log")?.map(PathBuf::from),
            rescan_interval,
            rescan_window,
            rescan_calls_per_minute: optional_seconds(data, "rescan_calls_per_minute", 0..=600)?
                .unwrap_or(rescan::DEFAULT_CALLS_PER_MINUTE),
            rescan_budget_key: optional_string(data, "rescan_budget_key")?
                .unwrap_or_else(|| "user".to_owned()),
            rescan_watch,
            ignored_keys,
            relay_peers,
            relay_poll: optional_seconds(data, "relay_poll_seconds", 5..=60)?
                .map(Duration::from_secs),
        })
    }
}

/// Build the transport a configuration selects.
///
/// # Errors
///
/// Returns a non-retryable [`BackendFailure`] for an unusable CLI configuration.
pub fn default_transport(config: &PluginConfig) -> Result<Box<dyn SlackTransport>, BackendFailure> {
    match config.transport {
        TransportKind::WebApi => Ok(Box::new(WebApiTransport)),
        TransportKind::Cli => {
            let options = config
                .cli
                .clone()
                .ok_or_else(|| invalid("the cli transport requires cli_path"))?;
            CliTransport::new(options)
                .map(|transport| Box::new(transport) as Box<dyn SlackTransport>)
                .map_err(invalid)
        }
    }
}

/// A decoded durable cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cursor {
    /// After the event with this sequence number.
    Sequence(u64),
    /// Nothing created before this Unix time in milliseconds is delivered.
    Since(u64),
}

impl Cursor {
    /// Encode as the opaque provider cursor string.
    #[must_use]
    pub fn encode(&self) -> String {
        match self {
            Self::Sequence(sequence) => format!("{CURSOR_PREFIX}seq:{sequence}"),
            Self::Since(millis) => format!("{CURSOR_PREFIX}since:{millis}"),
        }
    }

    /// Decode a cursor produced by [`Self::encode`], or a rescued batch's cursor built on one
    /// ([`rescan::rescue_cursor`]), which resumes where its base does.
    #[must_use]
    pub fn decode(value: &str) -> Option<Self> {
        let rest = rescan::strip_rescue(value).strip_prefix(CURSOR_PREFIX)?;
        if let Some(sequence) = rest.strip_prefix("seq:") {
            return sequence.parse().ok().map(Self::Sequence);
        }
        rest.strip_prefix("since:")?.parse().ok().map(Self::Since)
    }
}

type TransportFactory =
    Box<dyn FnMut(&PluginConfig) -> Result<Box<dyn SlackTransport>, BackendFailure> + Send>;

#[derive(Default)]
struct SharedCancel {
    cancelled: AtomicBool,
    stream: Mutex<Option<Arc<dyn StreamCancel>>>,
}

impl SharedCancel {
    fn register(&self, stream: Arc<dyn StreamCancel>) {
        let mut slot = self
            .stream
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.cancelled.load(Ordering::SeqCst) {
            stream.cancel();
        }
        *slot = Some(stream);
    }
}

struct CancelHandle(Arc<SharedCancel>);

impl ChatSubscriptionCancellation for CancelHandle {
    fn cancel(&self) -> Result<(), CancellationError> {
        let slot = self
            .0
            .stream
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.0.cancelled.store(true, Ordering::SeqCst);
        if let Some(stream) = slot.as_ref() {
            stream.cancel();
        }
        Ok(())
    }
}

/// The Slack subscription backend.
pub struct SlackBackend {
    factory: TransportFactory,
    cancel: Arc<SharedCancel>,
    now_millis: fn() -> u64,
}

impl SlackBackend {
    /// A backend whose transport comes from `factory`, given the validated configuration.
    #[must_use]
    pub fn new(factory: TransportFactory) -> Self {
        Self {
            factory,
            cancel: Arc::new(SharedCancel::default()),
            now_millis: unix_millis,
        }
    }

    /// A backend using [`default_transport`].
    #[must_use]
    pub fn with_default_transport() -> Self {
        Self::new(Box::new(default_transport))
    }

    /// Replace the wall clock, for tests.
    #[must_use]
    pub fn with_clock(mut self, now_millis: fn() -> u64) -> Self {
        self.now_millis = now_millis;
        self
    }

    /// The capabilities this backend reports.
    ///
    /// # Panics
    ///
    /// Panics only if the constant capability set violates the public domain bounds.
    #[must_use]
    pub fn slack_capabilities() -> BackendCapabilities {
        BackendCapabilities::new(
            BACKEND_NAME,
            ReplaySupport::Cursor,
            true,
            NonZeroU16::new(1).expect("one is nonzero"),
            vec![
                EventKind::MessageCreated,
                EventKind::MessageRejected,
                EventKind::Checkpoint,
                EventKind::Gap,
                EventKind::Heartbeat,
            ],
        )
        .expect("constant capabilities are valid")
    }
}

impl ChatSubscriptionBackend for SlackBackend {
    fn cancellation(&self) -> Arc<dyn ChatSubscriptionCancellation> {
        Arc::new(CancelHandle(Arc::clone(&self.cancel)))
    }

    fn capabilities(&self) -> BackendCapabilities {
        Self::slack_capabilities()
    }

    fn subscribe(
        &mut self,
        request: &SubscribeRequest,
    ) -> Result<Box<dyn ChatSubscriptionDriver>, BackendFailure> {
        if self.cancel.cancelled.load(Ordering::SeqCst) {
            return Err(failure(
                "cancelled",
                "the subscription was cancelled before it opened",
                true,
            ));
        }
        let config = PluginConfig::from_request(request)?;
        let diagnostics = Diagnostics::new(config.diagnostics_log.clone(), "slack-plugin");
        if !config.ignored_keys.is_empty() {
            diagnostics.log(&format!(
                "warning: backend_configuration has key(s) this plugin does not know: {}; \
                 ignoring them (a newer plugin may use them)",
                config
                    .ignored_keys
                    .iter()
                    .map(|key| format!("{key:?}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let refusals = crate::refusals::RefusalRecorder::beside(config.diagnostics_log.as_deref());
        let channels: BTreeSet<String> = request
            .channel_ids()
            .iter()
            .map(|channel| channel.as_str().to_owned())
            .collect();
        if channels.is_empty() || channels.len() > MAX_CHANNELS {
            return Err(invalid(format!(
                "between 1 and {MAX_CHANNELS} Slack channels are required"
            )));
        }
        if let Some(bad) = channels
            .iter()
            .find(|channel| !ids::valid_channel_id(channel))
        {
            return Err(invalid(format!("{bad:?} is not a Slack conversation ID")));
        }
        let senders: BTreeSet<String> = request
            .allowed_senders()
            .iter()
            .map(|sender| sender.as_str().to_owned())
            .collect();
        if let Some(bad) = senders.iter().find(|sender| !ids::valid_user_id(sender)) {
            return Err(invalid(format!("{bad:?} is not a Slack user ID")));
        }
        let system_senders: BTreeMap<String, String> = request
            .system_senders()
            .iter()
            .map(|system| {
                (
                    system.channel_id().as_str().to_owned(),
                    system.sender_id().as_str().to_owned(),
                )
            })
            .collect();
        if let Some(bad) = system_senders
            .values()
            .find(|sender| !ids::valid_user_id(sender))
        {
            return Err(invalid(format!("{bad:?} is not a Slack user ID")));
        }
        let now = (self.now_millis)();
        let resume = request
            .resume_from()
            .map(|cursor| cursor.as_str().to_owned());
        let decoded = resume.as_deref().map(Cursor::decode);
        let (catchup, floor_sequence, created_floor_millis, initial) = match &decoded {
            None => {
                let since = now.saturating_sub(config.initial_backfill_seconds * 1_000);
                let catchup = if config.initial_backfill_seconds == 0 {
                    Catchup::None
                } else {
                    Catchup::SinceSeconds(config.initial_backfill_seconds + 5)
                };
                (
                    catchup,
                    None,
                    since,
                    Some(Initial::Checkpoint(Cursor::Since(since).encode())),
                )
            }
            Some(Some(Cursor::Sequence(sequence))) => {
                (Catchup::Sequence(*sequence), Some(*sequence), 0, None)
            }
            Some(Some(Cursor::Since(since))) => {
                let seconds = now.saturating_sub(*since).div_ceil(1_000) + 5;
                (Catchup::SinceSeconds(seconds), None, *since, None)
            }
            Some(None) => (
                Catchup::None,
                None,
                now,
                Some(Initial::Gap(
                    "the saved cursor is not a Slack provider cursor, so the stream starts now; \
                     which earlier messages were delivered is unknown, so messages from before \
                     now are not backfilled"
                        .to_owned(),
                )),
            ),
        };
        let override_mode = config
            .cli
            .as_ref()
            .is_some_and(|cli| cli.tail.mode.as_deref() == Some("override"));
        let cursor_refresh = config.cursor_refresh.filter(|_| !override_mode);
        if override_mode && config.cursor_refresh.is_some() {
            diagnostics.log(
                "cursor refresh is off: a tail in the override subscription mode cannot prove \
                 a stream position",
            );
        }
        let rescan = open_rescan(&config, &diagnostics, resume.as_deref(), now);
        // Resuming from the far side of a gap this plugin reported (#2440 D6): the gap's
        // messages were created before that time cursor, so admit back to the ledger's start
        // (the rescan's own floor) instead of refusing them as older than the lineage.
        let created_floor_millis = match (&decoded, &rescan) {
            (Some(Some(Cursor::Since(since))), Some(rescan))
                if resume.is_some() && rescan.ledger.gap_cursor == resume =>
            {
                let tracking_since =
                    u64::try_from(rescan.ledger.tracking_since_micros / 1_000).unwrap_or(u64::MAX);
                if tracking_since < *since {
                    diagnostics.log(&format!(
                        "rescan: resuming from the far side of a reported gap; messages created \
                         since {tracking_since} (the ledger's start) are admitted, so the gap's \
                         window is filled"
                    ));
                }
                created_floor_millis.min(tracking_since)
            }
            _ => created_floor_millis,
        };
        // The client's path and arguments only: `cli_environment` values stay out of message
        // text, which the bridge stores and the agent sees.
        let download_command = config.cli.as_ref().map(|cli| {
            let mut words = vec![rescan::shell_word(&cli.program.to_string_lossy())];
            words.extend(
                cli.prefix_arguments
                    .iter()
                    .map(|word| rescan::shell_word(word)),
            );
            words.join(" ")
        });
        let mut transport = (self.factory)(&config)?;
        let spec = SubscribeSpec {
            channel_ids: channels.iter().cloned().collect(),
            catchup,
        };
        let stream = transport.open_stream(&spec).map_err(|error| {
            failure(
                &error.code,
                format!("opening the Slack event stream failed: {}", error.detail),
                error.retryable,
            )
        })?;
        self.cancel.register(stream.canceller());
        diagnostics.log(&format!(
            "subscribed version={} channels={} catchup={:?}",
            crate::VERSION,
            spec.channel_ids.join(","),
            spec.catchup
        ));
        Ok(Box::new(SlackDriver {
            stream,
            config,
            channels,
            senders,
            system_senders,
            next_sequence: 1,
            pending: None,
            floor_sequence,
            created_floor_micros: u128::from(created_floor_millis) * 1_000,
            last_cursor: resume,
            initial,
            cancel: Arc::clone(&self.cancel),
            diagnostics,
            refusals,
            now_millis: self.now_millis,
            opened_at_millis: now,
            advanced_at_millis: now,
            cursor_refresh,
            reopened_at_millis: None,
            proven_floor: None,
            // The resume position was delivered by an earlier subscription.
            last_event_sequence: floor_sequence,
            channel_ids: spec.channel_ids,
            events_seen: false,
            quiet_noted: false,
            crewmate_warned: false,
            carried: BTreeSet::new(),
            carried_since_micros: None,
            uncarried_noted: BTreeSet::new(),
            rescan,
            download_command,
            transport,
        }))
    }
}

/// The rescan state for a new subscription, settling a rescued batch the previous one left
/// unacknowledged: one the bridge committed (it resumes from that batch's cursor) is recorded
/// rescued; one it may have rolled back (it resumes from the cursor before) is offered again
/// first, identical; any other is recorded rescued too, so it is never offered with a possibly
/// different text, and logged.
fn open_rescan(
    config: &PluginConfig,
    diagnostics: &Diagnostics,
    resume: Option<&str>,
    now_millis: u64,
) -> Option<Rescan> {
    let Some(path) = Ledger::path_beside(config.diagnostics_log.as_deref()) else {
        if config.rescan_interval.is_some() {
            diagnostics.log(
                "rescan is off: it keeps its ledger beside diagnostics_log, which is not \
                 configured, so messages the event stream does not carry (such as ones with files) \
                 are not rescued",
            );
        }
        return None;
    };
    let now_micros = u128::from(now_millis) * 1_000;
    let (mut ledger, note) = Ledger::load(path, now_micros);
    if let Some(note) = note {
        diagnostics.log(&format!("rescan: {note}"));
    }
    // A bridge moved on by something that kept no ledger may hold messages the ledger never
    // recorded carried; rescue nothing older than this subscription then.
    // The far side of a gap this plugin reported is known too, even when the bridge committed
    // it but its acknowledgement never came back: nothing else was offered after it (#2440 D6).
    let known_resume = resume == ledger.cursor.as_deref()
        || ledger
            .pending
            .as_ref()
            .is_some_and(|pending| resume == Some(pending.cursor.as_str()))
        || (resume.is_some() && resume == ledger.gap_cursor.as_deref());
    if !known_resume && ledger.tracking_since_micros < now_micros {
        diagnostics.log(&format!(
            "rescan: this subscription resumes from {}, not from the ledger's last acknowledged \
             cursor {}; messages before now are not rescued",
            resume.unwrap_or("a new lineage"),
            ledger.cursor.as_deref().unwrap_or("(none)")
        ));
        ledger.tracking_since_micros = now_micros;
        ledger.cursor = resume.map(str::to_owned);
        if let Err(error) = ledger.save() {
            diagnostics.log(&format!("rescan: the ledger could not be saved: {error}"));
        }
    }
    let mut replay = None;
    let mut reoffer = None;
    if let Some(pending) = ledger.pending.clone() {
        if resume == Some(pending.cursor.as_str()) {
            diagnostics.log(&format!(
                "rescan: the bridge committed the rescued message {} before this subscription",
                pending.key
            ));
            ledger.mark_rescued(&pending.key);
            ledger.pending = None;
        } else if resume == pending.prior_cursor.as_deref() {
            diagnostics.log(&format!(
                "rescan: offering the unacknowledged rescued message {} again first",
                pending.key
            ));
            replay = Some(pending);
        } else {
            // Never recorded delivered unacknowledged (#2430 S1): that lost the message. It is
            // offered again from this subscription's cursor; the bridge dedupes by message key,
            // so a copy it did admit under another cursor is harmless.
            diagnostics.log(&format!(
                "rescan: the unacknowledged rescued message {} belongs to another cursor than \
                 this subscription's; it is offered again from this subscription's cursor",
                pending.key
            ));
            ledger.pending = None;
            reoffer = Some(pending);
        }
        if let Err(error) = ledger.save() {
            diagnostics.log(&format!("rescan: the ledger could not be saved: {error}"));
        }
    }
    let budget = crate::budget::CallBudget::for_identity(
        &config.rescan_budget_key,
        config.rescan_calls_per_minute,
    );
    // #1892: the relay poll's own smaller budget (half the rescan's
    // allowance, at least one call a minute), so its rate limits and
    // back-offs can never hold the owner-channel rescan.
    let relay_budget = crate::budget::CallBudget::for_relay_identity(
        &config.rescan_budget_key,
        if config.rescan_calls_per_minute == 0 {
            0
        } else {
            (config.rescan_calls_per_minute / 2).max(1)
        },
    );
    match config.rescan_interval {
        Some(interval) => diagnostics.log(&format!(
            "rescan: every {} s over the last {} s, once the stream has caught up; ledger {}; \
             host listing budget {}",
            interval.as_secs(),
            config.rescan_window.as_secs(),
            ledger.path().display(),
            budget.as_ref().map_or_else(
                || "unavailable (no runtime directory)".to_owned(),
                |budget| format!(
                    "{} calls a minute in {}",
                    if config.rescan_calls_per_minute == 0 {
                        "unlimited".to_owned()
                    } else {
                        config.rescan_calls_per_minute.to_string()
                    },
                    budget.path().display()
                )
            )
        )),
        None => diagnostics.log(&format!(
            "rescan is off (rescan_interval_seconds 0); ledger {} still records carried messages",
            ledger.path().display()
        )),
    }
    // #2366: the watched threads, beside the ledger, so a new subscription (after a stream
    // failure, a restart, or a refused batch while the request store is full) still lists them,
    // from where they were listed through and on their own back-off.
    let watch = config.rescan_watch.and_then(|duration| {
        let path = crate::watch::Watch::path_beside(config.diagnostics_log.as_deref())?;
        let (watch, note) = crate::watch::Watch::load(path, duration, now_micros);
        if let Some(note) = note {
            diagnostics.log(&format!("rescan: {note}"));
        }
        if config.rescan_interval.is_some() {
            diagnostics.log(&format!(
                "rescan: watching {} thread{} an allowed sender wrote in, for {} s after each \
                 one's newest message, however old its root; file {}",
                watch.len(),
                if watch.len() == 1 { "" } else { "s" },
                duration.as_secs(),
                watch.path().display()
            ));
        }
        Some(watch)
    });
    // `#1682 slack-rate-limit-budget`: the effective poll never runs faster
    // than the floor; a faster setting is clamped, never refused.
    let relay_interval = config
        .relay_poll
        .map(|interval| interval.max(Duration::from_secs(MIN_RELAY_POLL_SECONDS)));
    if let Some(interval) = relay_interval {
        let channels: Vec<&String> = config.relay_peers.keys().collect();
        let clamped = config
            .relay_poll
            .is_some_and(|configured| configured < interval);
        diagnostics.log(&format!(
            "relay poll: every {} s over {} relay channel(s) [{}], no settle wait, no grace; \
             one history listing per relay channel per poll plus at most {} thread listings \
             (about {} history calls a minute per channel){}",
            interval.as_secs(),
            channels.len(),
            channels
                .iter()
                .map(|c| c.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            MAX_RELAY_THREADS_PER_POLL,
            60 / interval.as_secs().max(1),
            if clamped {
                " (configured faster; floored)"
            } else {
                ""
            }
        ));
        diagnostics.log(&format!(
            "relay poll: own listing budget {} (never the owner rescan's)",
            relay_budget.as_ref().map_or_else(
                || "unavailable (no runtime directory)".to_owned(),
                |relay_budget| format!(
                    "{} calls a minute in {}",
                    if config.rescan_calls_per_minute == 0 {
                        "unlimited".to_owned()
                    } else {
                        ((config.rescan_calls_per_minute / 2).max(1)).to_string()
                    },
                    relay_budget.path().display()
                )
            )
        ));
    }
    Some(Rescan {
        interval: config.rescan_interval,
        window: config.rescan_window,
        opened_at_millis: now_millis,
        settled: false,
        active_threads: BTreeMap::new(),
        ledger,
        threads: BTreeMap::new(),
        seen: BTreeMap::new(),
        postponed: BTreeSet::new(),
        carried_replies: BTreeMap::new(),
        budget,
        relay_budget,
        queue: VecDeque::new(),
        next_due_millis: now_millis,
        failures: 0,
        stopped: false,
        delivering: None,
        replay,
        reoffer,
        noted: BTreeSet::new(),
        truncation_noted: false,
        relay_interval,
        relay_next_due_millis: now_millis,
        relay_failures: 0,
        watch,
    })
}

/// The rescan's state within one subscription.
struct Rescan {
    // `None`: the rescan is off, and the ledger only records what the stream carries.
    interval: Option<Duration>,
    window: Duration,
    opened_at_millis: u64,
    // Whether the stream has caught up: a pass before that could offer a rescued batch ahead of
    // the stream batch the bridge rolled back and requires again.
    settled: bool,
    // Threads the stream carried a reply in, by `C…/<root ts>`, with when it last did: listed
    // while recently active even when their root is older than the window.
    active_threads: BTreeMap<String, u64>,
    ledger: Ledger,
    // The newest reply each thread was listed through, by `C…/<root ts>`.
    threads: BTreeMap<String, u128>,
    // Each thread's reply count and newest reply when it was last listed, or last found to hold
    // nothing new, by `C…/<root ts>`: a history row that shows the same needs no listing.
    seen: BTreeMap<String, (u64, u128, u64)>,
    // Threads the last pass left for their grace period, listed by the next whatever it shows.
    postponed: BTreeSet<String>,
    // Replies the stream carried, by thread: a thread whose new replies were all carried holds
    // nothing to rescue and is not listed.
    carried_replies: BTreeMap<String, BTreeSet<u128>>,
    // The host-wide listing budget this bridge shares, when one could be placed.
    budget: Option<crate::budget::CallBudget>,
    // The relay poll's own smaller budget (#1892): its back-offs never hold
    // the owner rescan above.
    relay_budget: Option<crate::budget::CallBudget>,
    // Messages found by the last pass and not yet offered, oldest first.
    queue: VecDeque<SlackMessage>,
    next_due_millis: u64,
    // Consecutive failed passes.
    failures: u32,
    // The transport cannot list; the ledger still guards the stream.
    stopped: bool,
    // The rescued batch awaiting acknowledgement, by ledger key.
    delivering: Option<String>,
    // An unacknowledged rescued batch to offer again before anything else.
    replay: Option<PendingRescue>,
    // An unacknowledged rescued message from another cursor's lineage, offered again from
    // this subscription's cursor before the queue (#2430 S1).
    reoffer: Option<PendingRescue>,
    // Allowed senders' messages a pass did not admit, logged once each.
    noted: BTreeSet<String>,
    truncation_noted: bool,
    // Relay poll (#769): its own cadence and failure count; `None` never polls.
    relay_interval: Option<Duration>,
    relay_next_due_millis: u64,
    relay_failures: u32,
    // Threads an allowed sender wrote in, listed for `rescan_watch_seconds` however old their
    // root, durably (#2366); `None` when the watch is off.
    watch: Option<crate::watch::Watch>,
}

/// Thread listings one relay poll may still make during a budget hold
/// (#805 relay-poll-receipts-during-hold).
const MAX_HOLD_THREAD_LISTINGS: usize = 3;
/// The fastest effective relay poll, whatever `relay_poll_seconds` says
/// (#1682 slack-rate-limit-budget). A faster setting is accepted and
/// clamped to this, and the clamp is logged at startup.
pub const MIN_RELAY_POLL_SECONDS: u64 = 30;
/// Thread listings one relay poll makes (#1682 slack-rate-limit-budget);
/// threads past the cap stay due for the next poll.
const MAX_RELAY_THREADS_PER_POLL: usize = 3;
const MAX_NOTED: usize = 1_024;
const MAX_TRACKED_THREADS: usize = 1_024;
/// Carried replies remembered per thread.
const MAX_CARRIED_REPLIES: usize = 256;
/// A thread skipped because its new replies were all carried is listed anyway after this long.
const SEEN_TTL_MILLIS: u64 = 10 * 60 * 1_000;
/// Without a heartbeat, event or proof, a stream counts as caught up after this long.
const SETTLE_FALLBACK_MILLIS: u64 = 10 * 60 * 1_000;
/// A thread the stream carried a reply in is listed for this long after that reply.
const ACTIVE_THREAD_MILLIS: u64 = 30 * 60 * 1_000;
/// After any stream-carried message, the next rescan pass is pulled to this far ahead, so a
/// file message posted beside ordinary traffic is rescued within seconds (#615).
const ACTIVITY_RESCAN_MILLIS: u64 = 20_000;

/// What one rescan pass spent of the listing budget.
#[derive(Default)]
struct Spend<'a> {
    budget: Option<&'a crate::budget::CallBudget>,
    history_calls: usize,
    thread_calls: usize,
    usage: Option<crate::budget::Usage>,
    refused: Option<crate::budget::Refusal>,
    /// Spend ignoring a recorded back-off: only for the bounded thread
    /// listings a held relay poll may still make (#805).
    ignore_back_off: bool,
}

/// Whether every reply a thread gained since its last listing (`seen`, at most [`SEEN_TTL_MILLIS`]
/// old) was carried by the stream, so the thread holds nothing a listing could rescue: its newest
/// reply is one the stream carried, and its reply count grew by exactly the number of carried
/// replies after the newest reply it was listed with. A count can be fooled by a deleted reply,
/// so a thread skipped this way is listed anyway once its record expires.
fn all_new_replies_carried(
    rescan: &Rescan,
    key: &str,
    reply_count: u64,
    latest: u128,
    now: u64,
) -> bool {
    let Some(&(seen_count, seen_latest, seen_at)) = rescan.seen.get(key) else {
        return false;
    };
    if now.saturating_sub(seen_at) > SEEN_TTL_MILLIS
        || !rescan
            .carried_replies
            .get(key)
            .is_some_and(|carried| carried.contains(&latest))
    {
        return false;
    }
    let new = reply_count.saturating_sub(seen_count);
    let carried = rescan.carried_replies.get(key).map_or(0, |carried| {
        carried
            .range((
                std::ops::Bound::Excluded(seen_latest),
                std::ops::Bound::Included(latest),
            ))
            .count() as u64
    });
    new > 0 && new == carried && reply_count > seen_count
}

/// Watch the thread of an allowed sender's message, or raise its newest known message, and save
/// the watch when that changed it (#2366). `sequence` names the stream event, if any, in a log line
/// about a failed save.
fn note_watched(
    rescan: &mut Rescan,
    message: &SlackMessage,
    diagnostics: &Diagnostics,
    sequence: Option<u64>,
) {
    let Some(watch) = rescan.watch.as_mut() else {
        return;
    };
    let Some(at) = ids::ts_micros(&message.message_ts) else {
        return;
    };
    let root = message
        .thread_ts
        .as_deref()
        .filter(|root| ids::valid_ts(root))
        .unwrap_or(&message.message_ts);
    if watch.note_activity(&message_key(&message.channel_id, root), at) {
        if let Err(error) = watch.save() {
            diagnostics.log(&format!(
                "{}the watched-thread file could not be saved: {error}",
                sequence.map_or_else(
                    || "rescan: ".to_owned(),
                    |sequence| format!("event {sequence}: ")
                )
            ));
        }
    }
}

fn micros_ts(micros: u128) -> String {
    format!("{}.{:06}", micros / 1_000_000, micros % 1_000_000)
}

enum Initial {
    Checkpoint(String),
    /// A gap's reason; its far side is taken when it is offered.
    Gap(String),
}

struct SlackDriver {
    stream: Box<dyn EventStream>,
    config: PluginConfig,
    channels: BTreeSet<String>,
    senders: BTreeSet<String>,
    // One infrastructure sender per channel, from the subscription
    // itself (#3454). Delivery isn't admission: the bridge validates
    // every envelope, and this list only says whose bot posts may
    // reach it in which channel.
    system_senders: BTreeMap<String, String>,
    next_sequence: u64,
    pending: Option<DeliveryId>,
    floor_sequence: Option<u64>,
    created_floor_micros: u128,
    last_cursor: Option<String>,
    initial: Option<Initial>,
    cancel: Arc<SharedCancel>,
    diagnostics: Diagnostics,
    refusals: crate::refusals::RefusalRecorder,
    now_millis: fn() -> u64,
    opened_at_millis: u64,
    // When the sequence cursor last moved, or the subscription opened; never a reopen.
    advanced_at_millis: u64,
    // `config.cursor_refresh`, cleared when reopening cannot prove a position.
    cursor_refresh: Option<Duration>,
    // When the stream was last reopened, while no position has been proven since.
    reopened_at_millis: Option<u64>,
    // The highest position committed from a proof in this subscription.
    proven_floor: Option<u64>,
    // The highest event sequence known delivered: the resume position, or any event read.
    last_event_sequence: Option<u64>,
    channel_ids: Vec<String>,
    // Whether the stream has carried any sequenced event, replayed or new.
    events_seen: bool,
    quiet_noted: bool,
    crewmate_warned: bool,
    // The newest `MAX_CARRIED` message timestamps the stream carried in the configured channels,
    // and the oldest instant from which it remembers every one: see `note_carried`.
    carried: BTreeSet<u128>,
    carried_since_micros: Option<u128>,
    // Thread roots already noted as never carried, so each is noted once.
    uncarried_noted: BTreeSet<u128>,
    rescan: Option<Rescan>,
    // The shell-quoted client command a file note tells the agent to run.
    download_command: Option<String>,
    transport: Box<dyn SlackTransport>,
}

impl SlackDriver {
    fn take_sequence(&mut self) -> Result<EventSequence, BackendFailure> {
        let sequence = EventSequence::new(self.next_sequence)
            .map_err(|error| failure("sequence_invalid", error.detail().to_owned(), false))?;
        self.next_sequence = self
            .next_sequence
            .checked_add(1)
            .ok_or_else(|| failure("sequence_exhausted", "protocol sequence exhausted", false))?;
        Ok(sequence)
    }

    /// Reopen the stream from the committed sequence when it has not moved for
    /// `cursor_refresh`, so the new stream's catch-up can prove a position near the head.
    /// Called only between batches, when none awaits acknowledgement.
    fn refresh_cursor(&mut self) -> Result<(), BackendFailure> {
        let (Some(refresh), Some(floor)) = (self.cursor_refresh, self.floor_sequence) else {
            return Ok(());
        };
        let now = (self.now_millis)();
        let still = now.saturating_sub(self.advanced_at_millis);
        if u128::from(still) < refresh.as_millis() {
            return Ok(());
        }
        if let Some(reopened) = self.reopened_at_millis {
            if u128::from(now.saturating_sub(reopened)) < refresh.as_millis() {
                return Ok(());
            }
            // Another reopen would restart catch-up from the same, older sequence.
            self.cursor_refresh = None;
            self.diagnostics.log(&format!(
                "cursor refresh stopped: the stream reopened from sequence {floor} proved no \
                 position in {} minutes; the cursor stays there until an event moves it",
                now.saturating_sub(reopened) / 60_000
            ));
            return Ok(());
        }
        // Whatever the old stream still holds is replayed by the new one, which starts after
        // the committed sequence.
        self.reopened_at_millis = Some(now);
        self.diagnostics.log(&format!(
            "cursor refresh: the cursor has not moved for {} minutes; reopening the event stream \
             from sequence {floor}",
            still / 60_000
        ));
        if let Err(detail) = self.stream.close() {
            return Err(failure("stream_close_failed", detail, true));
        }
        let spec = SubscribeSpec {
            channel_ids: self.channel_ids.clone(),
            catchup: Catchup::Sequence(floor),
        };
        self.stream = self.transport.open_stream(&spec).map_err(|error| {
            failure(
                &error.code,
                format!("reopening the Slack event stream failed: {}", error.detail),
                error.retryable,
            )
        })?;
        self.cancel.register(self.stream.canceller());
        Ok(())
    }

    /// Remember that the stream carried `message`, and note in the diagnostics log a thread reply
    /// whose root it has not carried although the root is newer than the lineage start and than
    /// the first message this subscription carried.
    ///
    /// The event stream does not publish every message: on 2026-10-21 the owner's thread root
    /// with an attached file never reached his subscription, while his plain reply in that thread
    /// did; his queue held no event of any type for the root (#415 slack-file-share-delivery).
    /// Such a message cannot be delivered from the stream (the rescan delivers it instead; see the
    /// module documentation), so the log also names the root for an operator to find. Only the log: a batch is
    /// built from its event alone, so a replay stays identical; a root may also merely be late,
    /// and the client documents that it emits no posts by other bots, so a bot's root looks the
    /// same and is no message from a person to alarm about.
    ///
    /// The instant from which every carried message is remembered is the first one carried, raised
    /// as the oldest are forgotten, and never lowered: a message that arrives late with an older
    /// timestamp does not make the roots before it look missed.
    fn note_carried(&mut self, sequence: u64, message: &SlackMessage) {
        if !self.channels.contains(&message.channel_id) {
            return;
        }
        let Some(created) = ids::ts_micros(&message.message_ts) else {
            return;
        };
        let since = self.carried_since_micros;
        let root = message
            .thread_ts
            .as_deref()
            .filter(|root| *root != message.message_ts && ids::valid_ts(root));
        if let (Some(root), Some(since)) = (root, since) {
            if ids::ts_micros(root).is_some_and(|at| {
                at > since
                    && at >= self.created_floor_micros
                    && !self.carried.contains(&at)
                    && self.uncarried_noted.insert(at)
            }) {
                self.diagnostics.log(&format!(
                    "event {sequence}: thread reply {} (user {}) is in thread {root}, whose root \
                     this stream has not carried although it carried an earlier message; the event \
                     stream does not publish some messages, such as one with a file, so unless it \
                     is only late, that root reaches the agent only through the rescan",
                    message.message_ts,
                    message.user_id.as_deref().unwrap_or("none")
                ));
                if self.uncarried_noted.len() > MAX_CARRIED {
                    self.uncarried_noted.pop_first();
                }
            }
        }
        if since.is_none() {
            self.carried_since_micros = Some(created);
        }
        self.carried.insert(created);
        if self.carried.len() > MAX_CARRIED {
            // Up to the oldest one forgotten, nothing is known to have been carried.
            if let Some(forgotten) = self.carried.pop_first() {
                self.carried_since_micros = self.carried_since_micros.max(Some(forgotten));
            }
        }
    }

    fn batch(
        &mut self,
        cursor: String,
        event: CommittableEvent,
    ) -> Result<SubscriptionItem, BackendFailure> {
        let sequence = self.take_sequence()?;
        let delivery = DeliveryId::new(format!("slack-delivery-{}", sequence.get()))
            .map_err(|error| failure("delivery_invalid", error.detail().to_owned(), false))?;
        let provider_cursor = ProviderCursor::new(cursor.clone())
            .map_err(|error| failure("cursor_invalid", error.detail().to_owned(), false))?;
        let batch = DeliveryBatch::new(sequence, provider_cursor, delivery.clone(), vec![event])
            .map_err(|error| failure("batch_invalid", error.detail().to_owned(), false))?;
        self.pending = Some(delivery);
        self.last_cursor = Some(cursor);
        Ok(SubscriptionItem::Batch(batch))
    }

    /// Report a gap at its far side (#2440 D6): a time cursor taken now, so the bridge commits
    /// it, keeps running, and resumes inside the stream's retention, never into the same
    /// overflow again. The gap's messages, created before it, come back through the rescan,
    /// which the ledger keeps reaching back for after a restart (`gap_cursor`).
    fn gap(&mut self, reason: &str) -> Result<SubscriptionItem, BackendFailure> {
        let cursor = Cursor::Since((self.now_millis)()).encode();
        let backfill = match self.rescan.as_ref() {
            Some(rescan) if rescan.interval.is_some() => format!(
                "; the rescan admits the window's messages from the channel's history (the \
                 last {} h)",
                rescan.window.as_secs() / 3_600
            ),
            _ => "; the rescan is off, so this gap's messages are NOT backfilled from history"
                .to_owned(),
        };
        let reason = format!("{reason}{backfill}");
        self.diagnostics.log(&format!(
            "reporting gap: {reason}; the stream goes on from {cursor}"
        ));
        if let Some(rescan) = self.rescan.as_mut() {
            rescan.ledger.gap_cursor = Some(cursor.clone());
            if let Err(error) = rescan.ledger.save() {
                self.diagnostics.log(&format!(
                    "rescan: the ledger could not record the gap's far side: {error}"
                ));
            }
        }
        let gap = ReconciliationGap::new(Some(crate::transport::bounded(&reason)))
            .map_err(|error| failure("gap_invalid", error.detail().to_owned(), false))?;
        self.batch(cursor, CommittableEvent::Gap(gap))
    }

    /// Whether this post's author is its channel's system sender.
    fn system_sender(&self, message: &SlackMessage) -> bool {
        message.user_id.as_deref().is_some_and(|user| {
            self.system_senders
                .get(&message.channel_id)
                .is_some_and(|sender| sender == user)
        })
    }

    /// The inbound message for an admitted Slack message, or why it is not a request. Stream and
    /// rescan share it; `rescued` marks a message the rescan found.
    fn admit(&self, message: &SlackMessage, rescued: bool) -> Result<InboundMessage, &'static str> {
        if !self.channels.contains(&message.channel_id) {
            return Err("other channel");
        }
        // The one narrow relay switch: in a configured relay channel, a
        // listed peer bot's `bot_message` post is delivered to the bridge,
        // which classifies it as relay (never a request, never typed).
        // Everywhere else, and for every other sender, bot posts are
        // refused exactly as before.
        let relay_peer = message.user_id.as_deref().is_some_and(|user| {
            self.config
                .relay_peers
                .get(&message.channel_id)
                .is_some_and(|peers| peers.iter().any(|peer| peer == user))
        });
        // In a relay channel only, an unlisted bot or user post is also
        // admitted so the bridge can route it to relay-in in stranger-only
        // mode (quarantine plus alarm, never delivery, never a request).
        // Announcements from new bots are discoverable only this way.
        let relay_channel = self.config.relay_peers.contains_key(&message.channel_id);
        // The system switch is narrower than the relay one (#3454):
        // only a thread reply carrying the definition-request schema
        // is delivered, verbatim, and the bridge still validates the
        // whole envelope. The bot's roots, summaries and replies stay
        // here, so a chatty bot can't fill the rescue queue, while the
        // rescan still watches its threads for the week.
        let system_sender = self.system_sender(message);
        let system = system_sender
            && message
                .thread_ts
                .as_deref()
                .is_some_and(|root| root != message.message_ts && ids::valid_ts(root))
            && message.file_ids.is_empty()
            && ids::unescape_text(&message.text)
                .contains(chat_subscription::DEFINITION_REQUEST_SCHEMA);
        if system_sender && !system {
            return Err("system post without an envelope");
        }
        // `!nobots` (#3171 chat-nobots-token), before the subtype, the
        // sender and the ignored prefixes, and on the whole text rather
        // than what the bound below leaves of it. Every one of those later
        // refusals has a voice: a stranger and an ignored prefix earn a
        // rejection reaction, and an allowed sender's refusal is counted
        // durably for the bridge's alarm. The token asks for none of that.
        // Stream, rescan and the relay poll all come through here, so one
        // check covers them. The listed peer stays exempt, as it is in the
        // bridge.
        let mut text = ids::unescape_text(&message.text);
        if !relay_peer && !system && chat_subscription::contains_no_bots_token(&text) {
            return Err(NO_BOTS_REFUSAL);
        }
        if message.subtype.as_deref().is_some_and(|subtype| {
            !MESSAGE_SUBTYPES.contains(&subtype)
                && !(subtype == "bot_message" && (relay_peer || relay_channel || system))
        }) {
            return Err("non-message subtype");
        }
        // The event stream's slack_message extension fills app_id with the
        // app the delivery came through, not the author (live finding
        // 2026-10-14: the owner's own message arrived with app_id set and was
        // dropped), so app_id never decides authorship.
        //
        // A bot_id does not decide it either when the user is an allowed
        // sender. A person who posts through an app with their own user token
        // gets that app's bot_id on the message while slack_user_id stays
        // theirs (live finding 2026-10-19: three allowed human thread replies
        // with this annotation were dropped as bot-authored). The sender allowlist is the identity
        // check. The bridge's own posts are written as its app's bot user, a
        // different user ID, which is never an allowed sender, so they cannot
        // come back as requests.
        let Some(user) = message
            .user_id
            .as_deref()
            .filter(|user| self.senders.contains(*user) || relay_peer || relay_channel || system)
        else {
            return Err("sender not allowed");
        };
        let created = ids::ts_micros(&message.message_ts).ok_or("invalid message ts")?;
        if created < self.created_floor_micros {
            return Err("created before the lineage start");
        }
        if !system
            && self
                .config
                .ignore_text_prefixes
                .iter()
                .any(|prefix| text.trim_start().starts_with(prefix.as_str()))
        {
            return Err("ignored prefix");
        }
        // Verbatim for the system class: a rescan or file note after
        // the fence would make the bridge judge bytes the producer
        // never hashed.
        let note = if system {
            String::new()
        } else {
            rescan::delivery_note(
                self.download_command.as_deref(),
                &message.channel_id,
                &message.file_ids,
                rescued,
            )
        };
        let limit = chat_subscription::MAX_MESSAGE_TEXT_BYTES.saturating_sub(note.len());
        // Cut only past the text bound, or where the JSON-escaped text would not fit a delivery
        // batch (a text of control characters escapes to six bytes each), never below it
        // (#2439 chat-never-truncate, S4).
        let escaped_fits = |text: &str| {
            serde_json::to_string(text).is_ok_and(|encoded| encoded.len() <= MAX_ESCAPED_TEXT_BYTES)
        };
        if text.len() > limit || !escaped_fits(&text) {
            let mut boundary = limit
                .min(text.len())
                .saturating_sub(TRUNCATION_MARKER.len());
            loop {
                while !text.is_char_boundary(boundary) {
                    boundary -= 1;
                }
                if escaped_fits(&text[..boundary]) || boundary == 0 {
                    break;
                }
                boundary -= boundary / 8 + 1;
            }
            text.truncate(boundary);
            text.push_str(TRUNCATION_MARKER);
        }
        text.push_str(&note);
        let root = message
            .thread_ts
            .as_deref()
            .filter(|thread| ids::valid_ts(thread))
            .unwrap_or(&message.message_ts);
        let thread_reply = root != message.message_ts;
        let created_at = ids::ts_rfc3339(&message.message_ts).ok_or("invalid message ts")?;
        let mut payload = Map::new();
        payload.insert(
            "channel_id".to_owned(),
            Value::String(message.channel_id.clone()),
        );
        payload.insert(
            "message_ts".to_owned(),
            Value::String(message.message_ts.clone()),
        );
        payload.insert("thread_ts".to_owned(), Value::String(root.to_owned()));
        payload.insert("user_id".to_owned(), Value::String(user.to_owned()));
        if !system && raw_marked(message.metadata.as_deref()) {
            payload.insert("raw".to_owned(), Value::Bool(true));
        }
        if let Some(team) = &message.team_id {
            payload.insert("team_id".to_owned(), Value::String(team.clone()));
        }
        rescan::annotate_payload(&mut payload, &message.file_ids, rescued);
        let provider_payload =
            ProviderPayload::new(PAYLOAD_SCHEMA, payload).map_err(|_| "payload too large")?;
        InboundMessage::new(
            ChannelId::new(message.channel_id.clone()).map_err(|_| "invalid channel")?,
            MessageId::new(ids::message_resource(
                &message.channel_id,
                &message.message_ts,
            ))
            .map_err(|_| "invalid message id")?,
            ThreadId::new(ids::thread_resource(&message.channel_id, root))
                .map_err(|_| "invalid thread id")?,
            SenderId::new(user.to_owned()).map_err(|_| "invalid sender")?,
            text,
            created_at,
            thread_reply,
        )
        .map(|inbound| inbound.with_provider_payload(provider_payload))
        .map_err(|_| "invalid message")
    }

    /// For a stream event's message in a configured channel: a checkpoint in its place when the
    /// rescan already delivered it, and otherwise a durable record that the stream carried it, so
    /// the rescan never offers it.
    fn rescan_guard(&mut self, sequence: u64, message: &SlackMessage) -> Option<CommittableEvent> {
        let watched_sender = self.watched_sender(message);
        let rescan = self.rescan.as_mut()?;
        if !self.channels.contains(&message.channel_id) || !ids::valid_ts(&message.message_ts) {
            return None;
        }
        if watched_sender {
            note_watched(rescan, message, &self.diagnostics, Some(sequence));
        }
        let key = message_key(&message.channel_id, &message.message_ts);
        if rescan.ledger.rescued(&key) {
            self.diagnostics.log(&format!(
                "event {sequence}: checkpoint ({key} was already delivered by the rescan)"
            ));
            return Some(CommittableEvent::Checkpoint);
        }
        let now = (self.now_millis)();
        if let Some(root) = message
            .thread_ts
            .as_deref()
            .filter(|root| *root != message.message_ts && ids::valid_ts(root))
        {
            let thread = message_key(&message.channel_id, root);
            if let Some(at) = ids::ts_micros(&message.message_ts) {
                let carried = rescan.carried_replies.entry(thread.clone()).or_default();
                carried.insert(at);
                while carried.len() > MAX_CARRIED_REPLIES {
                    carried.pop_first();
                }
                while rescan.carried_replies.len() > MAX_TRACKED_THREADS {
                    rescan.carried_replies.pop_first();
                }
            }
            rescan.active_threads.insert(thread, now);
            if rescan.active_threads.len() > MAX_TRACKED_THREADS {
                if let Some(stalest) = rescan
                    .active_threads
                    .iter()
                    .min_by_key(|(_, at)| **at)
                    .map(|(key, _)| key.clone())
                {
                    rescan.active_threads.remove(&stalest);
                }
            }
        }
        if rescan.ledger.mark_carried(&key) {
            rescan.ledger.prune(u128::from(now) * 1_000, rescan.window);
            if let Err(error) = rescan.ledger.save() {
                self.diagnostics.log(&format!(
                    "event {sequence}: the rescan ledger could not record {key} carried: {error}"
                ));
            }
        }
        // A file message beside this one is invisible to the stream, so channel activity
        // pulls the next pass forward: a screenshot the owner sends just before or after a
        // text message is rescued within seconds, not at the next interval (#615).
        if rescan.interval.is_some() && !rescan.stopped {
            let due = now.saturating_add(ACTIVITY_RESCAN_MILLIS);
            if due < rescan.next_due_millis {
                rescan.next_due_millis = due;
            }
        }
        None
    }

    /// The next rescued batch: an unacknowledged one to offer again, else the oldest message the
    /// last pass found that the stream has not carried since. Its pending record is saved before
    /// it is offered; if that fails nothing is offered, and the message stays queued.
    fn next_rescued(&mut self) -> Result<Option<SubscriptionItem>, BackendFailure> {
        let Some(mut rescan) = self.rescan.take() else {
            return Ok(None);
        };
        let item = self.next_rescued_from(&mut rescan);
        self.rescan = Some(rescan);
        item
    }

    fn next_rescued_from(
        &mut self,
        rescan: &mut Rescan,
    ) -> Result<Option<SubscriptionItem>, BackendFailure> {
        if let Some(pending) = rescan.replay.take() {
            rescan.delivering = Some(pending.key.clone());
            self.diagnostics.log(&format!(
                "rescan: request {} again at {}",
                pending.message.message_id().as_str(),
                pending.cursor
            ));
            return self
                .batch(
                    pending.cursor,
                    CommittableEvent::message_created(pending.message),
                )
                .map(Some);
        }
        if let Some(pending) = rescan.reoffer.take() {
            let base = self
                .last_cursor
                .clone()
                .unwrap_or_else(|| Cursor::Since(self.created_floor_millis()).encode());
            let cursor = rescan::rescue_cursor(&base, &pending.key);
            rescan.ledger.pending = Some(PendingRescue {
                prior_cursor: self.last_cursor.clone(),
                cursor: cursor.clone(),
                key: pending.key.clone(),
                message: pending.message.clone(),
            });
            if let Err(error) = rescan.ledger.save() {
                rescan.ledger.pending = None;
                self.diagnostics.log(&format!(
                    "rescan: {} was not offered again because the ledger could not be saved \
                     ({error}); it stays waiting",
                    pending.key
                ));
                rescan.reoffer = Some(pending);
                return Ok(None);
            }
            rescan.delivering = Some(pending.key.clone());
            self.diagnostics.log(&format!(
                "rescan: request {} again at {cursor}",
                pending.message.message_id().as_str()
            ));
            return self
                .batch(cursor, CommittableEvent::message_created(pending.message))
                .map(Some);
        }
        while let Some(message) = rescan.queue.pop_front() {
            let key = message_key(&message.channel_id, &message.message_ts);
            if rescan.ledger.carried(&key) || rescan.ledger.rescued(&key) {
                continue;
            }
            // The pass admitted it with the same rules before queueing it, so a refusal here
            // means something changed in between. It is never skipped silently (#2430 S2): the
            // refusal is logged once and, for an allowed sender, counted durably, like a
            // stream refusal, so agentctl can raise its alarm.
            let inbound = match self.admit(&message, true) {
                Ok(inbound) => inbound,
                Err(reason) => {
                    self.refuse_queued_rescue(rescan, &message, &key, reason);
                    continue;
                }
            };
            let base = self
                .last_cursor
                .clone()
                .unwrap_or_else(|| Cursor::Since(self.created_floor_millis()).encode());
            let cursor = rescan::rescue_cursor(&base, &key);
            rescan.ledger.pending = Some(PendingRescue {
                prior_cursor: self.last_cursor.clone(),
                cursor: cursor.clone(),
                key: key.clone(),
                message: inbound.clone(),
            });
            if let Err(error) = rescan.ledger.save() {
                rescan.ledger.pending = None;
                rescan.queue.push_front(message);
                self.diagnostics.log(&format!(
                    "rescan: {key} was not offered because the ledger could not be saved \
                     ({error}); it stays queued"
                ));
                return Ok(None);
            }
            rescan.delivering = Some(key);
            self.diagnostics.log(&format!(
                "rescan: request {} ({} file{}) at {cursor}",
                inbound.message_id().as_str(),
                message.file_ids.len(),
                if message.file_ids.len() == 1 { "" } else { "s" }
            ));
            return self
                .batch(cursor, CommittableEvent::message_created(inbound))
                .map(Some);
        }
        Ok(None)
    }

    /// Log and count a queued rescued message that admission refuses when it is offered
    /// (#2430 S2): once per key in the log, and durably for an allowed sender.
    fn refuse_queued_rescue(
        &self,
        rescan: &mut Rescan,
        message: &SlackMessage,
        key: &str,
        reason: &str,
    ) {
        if rescan.noted.len() >= MAX_NOTED || !rescan.noted.insert(format!("offer:{key}")) {
            return;
        }
        let author = message.user_id.as_deref().unwrap_or("none");
        self.diagnostics.log(&format!(
            "rescan: {key} was queued but refused when offered ({reason}; user {author}); not offered"
        ));
        // A tagged message shouldn't be able to queue at all, and it still
        // owes no alarm if one ever does.
        if reason != NO_BOTS_REFUSAL
            && message
                .user_id
                .as_deref()
                .is_some_and(|user| self.senders.contains(user))
        {
            let refusal = crate::refusals::Refusal {
                at_millis: crate::refusals::now_millis(),
                sequence: 0,
                channel_id: message.channel_id.clone(),
                message_ts: message.message_ts.clone(),
                user_id: author.to_owned(),
                reason: format!("rescued, then refused when offered: {reason}"),
            };
            if let Err(error) = self.refusals.record(&refusal) {
                self.diagnostics.log(&format!(
                    "rescan: the allowed-sender refusal of {key} could not be saved: {error}"
                ));
            }
        }
    }

    fn created_floor_millis(&self) -> u64 {
        u64::try_from(self.created_floor_micros / 1_000).unwrap_or(u64::MAX)
    }

    /// Run a rescan pass when one is due, and offer the first message it found.
    fn rescan_if_due(&mut self) -> Result<Option<SubscriptionItem>, BackendFailure> {
        let now = (self.now_millis)();
        let Some(mut rescan) = self.rescan.take() else {
            return Ok(None);
        };
        let settled =
            rescan.settled || now.saturating_sub(rescan.opened_at_millis) >= SETTLE_FALLBACK_MILLIS;
        if let Some(interval) = rescan.interval.filter(|_| settled && !rescan.stopped) {
            if now >= rescan.next_due_millis {
                self.rescan_pass(&mut rescan, interval, now);
            }
        }
        let item = self.next_rescued_from(&mut rescan);
        self.rescan = Some(rescan);
        item
    }

    /// Relay channels (configured relay channels this subscription carries).
    fn relay_channels(&self) -> Vec<String> {
        self.config
            .relay_peers
            .keys()
            .filter(|channel| self.channels.iter().any(|c| c.as_str() == channel.as_str()))
            .cloned()
            .collect()
    }

    /// Offer the queue, running one relay poll first when it is due
    /// (#769). No settle: the module documentation explains why stream
    /// catch-up ordering cannot apply to relay posts.
    fn relay_poll_if_due(&mut self) -> Result<Option<SubscriptionItem>, BackendFailure> {
        let now = (self.now_millis)();
        let Some(mut rescan) = self.rescan.take() else {
            return Ok(None);
        };
        if let Some(interval) = rescan.relay_interval.filter(|_| !rescan.stopped) {
            if now >= rescan.relay_next_due_millis {
                self.relay_pass(&mut rescan, interval, now);
            }
        }
        let item = self.next_rescued_from(&mut rescan);
        self.rescan = Some(rescan);
        item
    }

    /// One relay poll: the newest history page of each relay channel (one
    /// history listing per channel), plus the threads in it with replies
    /// newer than the last listing. No grace period (ripe = now): a bot
    /// post is complete when posted, and the stream never carries it.
    /// Admission and dedup are the rescan's own `consider` and ledger.
    fn relay_pass(&mut self, rescan: &mut Rescan, interval: Duration, now: u64) {
        let channels = self.relay_channels();
        if channels.is_empty() {
            rescan.relay_next_due_millis =
                now.saturating_add(u64::try_from(interval.as_millis()).unwrap_or(u64::MAX));
            return;
        }
        let now_micros = u128::from(now) * 1_000;
        let listing_floor = self
            .created_floor_micros
            .max(now_micros.saturating_sub(rescan.window.as_micros()));
        let floor = listing_floor.max(rescan.ledger.tracking_since_micros);
        let ripe = now_micros;
        let started = Instant::now();
        let mut found = Vec::new();
        let mut failure: Option<TransportError> = None;
        let mut yielded = false;
        let mut headroom = false;
        let budget = rescan.relay_budget.clone();
        let mut spend = Spend {
            budget: budget.as_ref(),
            ..Spend::default()
        };
        // The poll stops once half its own per-minute budget is used, so a
        // burst leaves relay headroom too (#769 review; own budget #1892).
        let over_headroom = |spend: &Spend<'_>| {
            spend.budget.is_some_and(|budget| {
                let usage = budget.usage(now);
                usage.per_minute > 0 && usage.used >= usage.per_minute / 2
            })
        };
        let channel_peers: Vec<(String, Vec<String>)> = channels
            .iter()
            .map(|channel| {
                (
                    channel.clone(),
                    self.config
                        .relay_peers
                        .get(channel)
                        .cloned()
                        .unwrap_or_default(),
                )
            })
            .collect();
        let is_peer = |peers: &[String], message: &crate::transport::SlackMessage| {
            message
                .user_id
                .as_deref()
                .is_some_and(|author| peers.iter().any(|peer| peer == author))
        };
        'poll: for (channel, peers) in &channel_peers {
            if over_headroom(&spend) {
                headroom = true;
                break 'poll;
            }
            let oldest = micros_ts(listing_floor);
            let query = ScanQuery {
                channel_id: channel,
                thread_ts: None,
                oldest: &oldest,
                page_token: None,
            };
            let listed = match self.scan_listing(&query, &started, &mut yielded, &mut spend) {
                Ok(listed) => listed,
                Err(_) if spend.refused.is_some() => break 'poll,
                Err(error) => {
                    let limited = rescan::rate_limit_delay(&error).is_some();
                    if failure.is_none()
                        || (limited
                            && failure
                                .as_ref()
                                .is_some_and(|f| rescan::rate_limit_delay(f).is_none()))
                    {
                        failure = Some(error);
                    }
                    if limited {
                        break 'poll;
                    }
                    continue 'poll;
                }
            };
            let mut due_threads: Vec<(u128, String)> = Vec::new();
            for row in &listed.messages {
                // Only relay peers' posts: a person's post in the relay
                // channel belongs to the stream and the general rescan.
                if !is_peer(peers, &row.message) {
                    continue;
                }
                self.consider(rescan, &row.message, floor, ripe, &mut found);
                // Track a fresh relay post at once: its first reply is
                // usually the receipt, so its thread must already be a
                // held-poll candidate before any reply exists (#805).
                if row
                    .message
                    .thread_ts
                    .as_deref()
                    .is_none_or(|thread| thread == row.message.message_ts)
                {
                    if let Some(root_micros) = ids::ts_micros(&row.message.message_ts) {
                        let key = message_key(channel, &row.message.message_ts);
                        let entry = rescan.threads.entry(key).or_insert(root_micros);
                        if *entry < root_micros {
                            *entry = root_micros;
                        }
                    }
                }
                if let Some(latest) = row
                    .latest_reply
                    .as_deref()
                    .and_then(ids::ts_micros)
                    .filter(|_| row.reply_count > 0)
                {
                    let key = message_key(channel, &row.message.message_ts);
                    let through = rescan.threads.get(&key).copied().unwrap_or(0);
                    if latest >= floor && latest > through {
                        due_threads.push((latest, row.message.message_ts.clone()));
                    }
                }
            }
            due_threads.sort_by(|a, b| b.cmp(a));
            due_threads.dedup_by(|a, b| a.1 == b.1);
            // `#1682 slack-rate-limit-budget`: threads past the cap stay due
            // (their watermark has not moved) for the next poll.
            due_threads.truncate(MAX_RELAY_THREADS_PER_POLL);
            for (latest, root) in due_threads {
                let key = message_key(channel, &root);
                let through = rescan.threads.get(&key).copied().unwrap_or(0);
                let oldest = micros_ts(floor.max(through));
                let mut listed_through = through;
                let mut token: Option<String> = None;
                let mut complete = false;
                let mut overflowed = false;
                let mut thread_failed = false;
                for _ in 0..rescan::MAX_THREAD_PAGES {
                    if over_headroom(&spend) {
                        headroom = true;
                        break 'poll;
                    }
                    if self.rescan_stop(&started, &mut yielded, true) {
                        break 'poll;
                    }
                    let query = ScanQuery {
                        channel_id: channel,
                        thread_ts: Some(&root),
                        oldest: &oldest,
                        page_token: token.as_deref(),
                    };
                    let listed = match self.scan_listing(&query, &started, &mut yielded, &mut spend)
                    {
                        Ok(listed) => listed,
                        Err(_) if spend.refused.is_some() => break 'poll,
                        Err(error) => {
                            let limited = rescan::rate_limit_delay(&error).is_some();
                            if failure.is_none()
                                || (limited
                                    && failure
                                        .as_ref()
                                        .is_some_and(|f| rescan::rate_limit_delay(f).is_none()))
                            {
                                failure = Some(error);
                            }
                            if limited {
                                break 'poll;
                            }
                            thread_failed = true;
                            break;
                        }
                    };
                    for row in &listed.messages {
                        if row.message.message_ts == root {
                            continue;
                        }
                        if !is_peer(peers, &row.message) {
                            // Left for the stream/general rescan; do not
                            // advance this thread's watermark past it.
                            overflowed = true;
                            continue;
                        }
                        overflowed |= !self.consider(rescan, &row.message, floor, ripe, &mut found);
                        if let Some(at) = ids::ts_micros(&row.message.message_ts) {
                            if at <= ripe {
                                listed_through = listed_through.max(at);
                            }
                        }
                    }
                    token = listed.next_page_token;
                    if token.is_none() {
                        complete = true;
                        break;
                    }
                }
                if complete {
                    listed_through = listed_through.max(latest);
                }
                if !overflowed && !thread_failed {
                    rescan.threads.insert(key, listed_through);
                }
            }
        }
        // During a budget hold the poll listed nothing above; still read
        // receipts on tracked relay threads, bounded (#805).
        let held_listings = if matches!(spend.refused, Some(crate::budget::Refusal::Blocked(_))) {
            self.hold_thread_listings(
                rescan,
                &mut spend,
                now,
                floor,
                ripe,
                &started,
                &mut yielded,
                &mut found,
            )
        } else {
            0
        };
        rescan
            .queue
            .make_contiguous()
            .sort_by_key(|message| ids::ts_micros(&message.message_ts).unwrap_or(0));
        // Scheduling mirrors a pass: a budget refusal or a rate limit
        // backs the poll off the same way, other failures exponentially.
        let interval_millis = u64::try_from(interval.as_millis()).unwrap_or(u64::MAX);
        if held_listings > 0 {
            rescan.relay_next_due_millis = now.saturating_add(interval_millis);
            self.diagnostics.log(&format!(
                "relay poll: budget hold; listed {held_listings} tracked relay thread(s) for receipts; next poll in {} s",
                interval_millis / 1_000
            ));
        } else if let Some(refusal) = spend.refused {
            let cap = u64::try_from(rescan::MAX_RATE_LIMIT_BACKOFF.as_millis()).unwrap_or(u64::MAX);
            let until = match refusal {
                crate::budget::Refusal::Blocked(until) => until
                    .max(now.saturating_add(interval_millis))
                    .min(now.saturating_add(cap)),
                crate::budget::Refusal::Spent(until) => until,
            };
            rescan.relay_next_due_millis = until.max(now.saturating_add(1_000));
            self.diagnostics.log(&format!(
                "relay poll: the host listing budget {} after {} listings; next poll in {} s",
                match refusal {
                    crate::budget::Refusal::Blocked(_) =>
                        "holds every bridge back after a rate limit",
                    crate::budget::Refusal::Spent(_) => "is spent for this minute",
                },
                spend.history_calls + spend.thread_calls,
                rescan.relay_next_due_millis.saturating_sub(now) / 1_000
            ));
        } else if headroom {
            rescan.relay_next_due_millis = now.saturating_add(interval_millis);
            self.diagnostics.log(
                "relay poll: stopped at half the shared per-minute budget, keeping headroom for the general rescan",
            );
        } else if yielded {
            rescan.relay_next_due_millis = now.saturating_add(interval_millis);
        } else {
            match failure {
                Some(error)
                    if matches!(
                        error.code.as_str(),
                        "scan_unsupported" | "transport_unimplemented"
                    ) =>
                {
                    rescan.stopped = true;
                    self.diagnostics.log(&format!(
                        "relay poll stopped: the transport cannot list history ({}: {})",
                        error.code, error.detail
                    ));
                }
                Some(error) if rescan::rate_limit_delay(&error).is_some() => {
                    let delay = (interval + rescan::rate_limit_delay(&error).unwrap_or_default())
                        .min(rescan::MAX_RATE_LIMIT_BACKOFF);
                    rescan.relay_next_due_millis =
                        now.saturating_add(u64::try_from(delay.as_millis()).unwrap_or(u64::MAX));
                    self.diagnostics.log(&format!(
                        "relay poll: a listing failed ({}: {}); next poll in {} s (rate-limited)",
                        error.code,
                        error.detail,
                        delay.as_secs()
                    ));
                }
                Some(error) => {
                    rescan.relay_failures = rescan.relay_failures.saturating_add(1);
                    let delay = interval
                        .saturating_mul(1_u32 << rescan.relay_failures.min(16))
                        .min(rescan::MAX_BACKOFF);
                    rescan.relay_next_due_millis =
                        now.saturating_add(u64::try_from(delay.as_millis()).unwrap_or(u64::MAX));
                    self.diagnostics.log(&format!(
                        "relay poll: a listing failed ({}: {}); next poll in {} s (failure {} in a row)",
                        error.code,
                        error.detail,
                        delay.as_secs(),
                        rescan.relay_failures
                    ));
                }
                None => {
                    rescan.relay_failures = 0;
                    rescan.relay_next_due_millis = now.saturating_add(interval_millis);
                }
            }
        }
        self.diagnostics.log(&format!(
            "relay poll: pass made {} history and {} thread listing calls; host budget {}",
            spend.history_calls,
            spend.thread_calls,
            spend.usage.map_or_else(
                || "not used".to_owned(),
                |usage| if !usage.available {
                    "unavailable (its file could not be used; nothing was counted)".to_owned()
                } else if usage.per_minute == 0 {
                    format!("{} calls this minute", usage.used)
                } else {
                    format!("{} of {} calls this minute", usage.used, usage.per_minute)
                }
            )
        ));
        if !found.is_empty() {
            self.diagnostics.log(&format!(
                "relay poll: found {} message{} the stream did not carry: {}",
                found.len(),
                if found.len() == 1 { "" } else { "s" },
                found.join(", ")
            ));
        }
    }

    /// During a budget hold, list at most [`MAX_HOLD_THREAD_LISTINGS`]
    /// tracked relay threads so receipts on relay posts are still read
    /// (#805). Never when the hold was caused by `conversations.replies`
    /// itself: that method is the limited one, and its back-off (at
    /// least its Retry-After) is honoured in full. Listings still count
    /// against the shared budget and stop at the same half-budget
    /// headroom as a normal poll. Returns the listings made.
    #[allow(clippy::too_many_arguments)]
    fn hold_thread_listings(
        &mut self,
        rescan: &mut Rescan,
        spend: &mut Spend<'_>,
        now: u64,
        floor: u128,
        ripe: u128,
        started: &Instant,
        yielded: &mut bool,
        found: &mut Vec<String>,
    ) -> usize {
        let Some(budget) = spend.budget else {
            return 0;
        };
        let Some((_, method)) = budget.blocked(now) else {
            return 0;
        };
        match method.as_deref() {
            Some("conversations.replies") => {
                self.diagnostics.log(
                    "relay poll: budget hold was caused by conversations.replies; listing no threads during it",
                );
                return 0;
            }
            Some(_) => {}
            None => {
                // A hold written by an older bridge (or rewritten by one
                // that drops the field) names no method: unknown is unsafe.
                self.diagnostics.log(
                    "relay poll: budget hold names no causing method; listing no threads during it",
                );
                return 0;
            }
        }
        let mut candidates: Vec<(u128, String, String)> = rescan
            .threads
            .iter()
            .filter_map(|(key, through)| {
                let (channel, root) = key.split_once('/')?;
                self.config
                    .relay_peers
                    .contains_key(channel)
                    .then(|| (*through, channel.to_owned(), root.to_owned()))
            })
            .collect();
        // The threads read most recently are the ones receipts are
        // likeliest to be waiting on.
        candidates.sort_by(|a, b| b.cmp(a));
        candidates.truncate(MAX_HOLD_THREAD_LISTINGS);
        let before = spend.thread_calls;
        spend.ignore_back_off = true;
        'candidates: for (through, channel, root) in candidates {
            let usage = budget.usage(now);
            if usage.per_minute > 0 && usage.used >= usage.per_minute / 2 {
                break 'candidates;
            }
            let peers = self
                .config
                .relay_peers
                .get(&channel)
                .cloned()
                .unwrap_or_default();
            let key = message_key(&channel, &root);
            let oldest = micros_ts(floor.max(through));
            let mut listed_through = through;
            let mut token: Option<String> = None;
            let mut complete = false;
            let mut overflowed = false;
            let mut failed = false;
            for _ in 0..rescan::MAX_THREAD_PAGES {
                if self.rescan_stop(started, yielded, true) {
                    break 'candidates;
                }
                let query = ScanQuery {
                    channel_id: &channel,
                    thread_ts: Some(&root),
                    oldest: &oldest,
                    page_token: token.as_deref(),
                };
                let listed = match self.scan_listing(&query, started, yielded, spend) {
                    Ok(listed) => listed,
                    Err(error) => {
                        failed = true;
                        // A rate limit during the held listings stops
                        // them: do not list on against the method just
                        // limited (#805).
                        if rescan::rate_limit_delay(&error).is_some() {
                            break 'candidates;
                        }
                        break;
                    }
                };
                for row in &listed.messages {
                    if row.message.message_ts == root {
                        continue;
                    }
                    if !row
                        .message
                        .user_id
                        .as_deref()
                        .is_some_and(|author| peers.iter().any(|peer| peer == author))
                    {
                        overflowed = true;
                        continue;
                    }
                    overflowed |= !self.consider(rescan, &row.message, floor, ripe, found);
                    if let Some(at) = ids::ts_micros(&row.message.message_ts) {
                        if at <= ripe {
                            listed_through = listed_through.max(at);
                        }
                    }
                }
                token = listed.next_page_token;
                if token.is_none() {
                    complete = true;
                    break;
                }
            }
            if complete && !overflowed && !failed {
                rescan.threads.insert(key, listed_through);
            }
            if matches!(spend.refused, Some(crate::budget::Refusal::Spent(_))) {
                break 'candidates;
            }
        }
        spend.ignore_back_off = false;
        spend.thread_calls - before
    }

    /// One bounded pass over every configured channel's history and the threads in it with
    /// replies not yet listed; see the module documentation.
    /// One rescan listing. A rate-limited listing is retried in-pass after the wait Slack
    /// named (#615 chat-file-messages: a 429 aborted every pass for hours, and the
    /// exponential backoff to 30 min kept file messages from ever being rescued), bounded
    /// by the pass budget, the cancellation flag and [`rescan::MAX_RATE_LIMIT_RETRIES`].
    fn scan_listing(
        &mut self,
        query: &ScanQuery<'_>,
        started: &Instant,
        yielded: &mut bool,
        spend: &mut Spend<'_>,
    ) -> Result<ScanPage, TransportError> {
        let mut retries = 0_usize;
        let mut pending: Option<(TransportError, Duration)> = None;
        loop {
            if let Some((error, delay)) = pending.take() {
                if retries > rescan::MAX_RATE_LIMIT_RETRIES
                    || delay > rescan::MAX_RATE_LIMIT_RETRY_WAIT
                {
                    return Err(error);
                }
                let wait_start = Instant::now();
                while wait_start.elapsed() < delay {
                    if self.rescan_stop(started, yielded, true) {
                        return Err(error);
                    }
                    std::thread::sleep(
                        (delay - wait_start.elapsed()).min(Duration::from_millis(50)),
                    );
                }
                if self.cancel.cancelled.load(Ordering::SeqCst)
                    || started.elapsed() >= rescan::PASS_BUDGET
                {
                    return Err(error);
                }
            }
            if let Some(budget) = spend.budget {
                // This bridge's own retry after the wait Slack named is not held by the back-off
                // it recorded for the others (#615 chat-file-messages); it still counts.
                let taken = if retries > 0 || spend.ignore_back_off {
                    budget.take_ignoring_back_off((self.now_millis)())
                } else {
                    budget.take((self.now_millis)())
                };
                match taken {
                    Ok(usage) => spend.usage = Some(usage),
                    Err(refusal) => {
                        spend.refused = Some(refusal);
                        return Err(TransportError::not_applied(
                            "rescan_budget",
                            "the host-wide listing budget refused the call",
                            true,
                        ));
                    }
                }
            }
            if query.thread_ts.is_some() {
                spend.thread_calls += 1;
            } else {
                spend.history_calls += 1;
            }
            match self.transport.scan_messages(query) {
                Ok(page) => return Ok(page),
                Err(error) => {
                    let Some(delay) = rescan::rate_limit_delay(&error) else {
                        return Err(error);
                    };
                    // Name the listing that hit the limit (method plus
                    // channel) so the trigger can be found in the logs,
                    // and record the method with the shared back-off:
                    // a hold it causes must not be spent on that method.
                    let method = if query.thread_ts.is_some() {
                        "conversations.replies"
                    } else {
                        "conversations.history"
                    };
                    self.diagnostics.log(&format!(
                        "listing rate-limited: {method} in channel {} ({}: {})",
                        query.channel_id, error.code, error.detail
                    ));
                    // Every bridge listing as this identity backs off with this one.
                    if let Some(budget) = spend.budget {
                        let wait = u64::try_from(delay.as_millis())
                            .unwrap_or(u64::MAX)
                            .max(crate::budget::MIN_BLOCK_MILLIS)
                            .min(
                                u64::try_from(rescan::MAX_RATE_LIMIT_BACKOFF.as_millis())
                                    .unwrap_or(u64::MAX),
                            );
                        budget.block_for((self.now_millis)().saturating_add(wait), method);
                    }
                    retries += 1;
                    pending = Some((error, delay));
                }
            }
        }
    }

    /// Whether a rescan pass must stop starting listings, or stop waiting out a rate limit:
    /// the subscription was cancelled, the pass used its budget, or a live stream event is
    /// waiting, which must never wait behind a pass (`yielded` is then set). A pass that ran
    /// in the driver loop with Slack's rate-limit waits held live messages for up to a minute
    /// in a channel with many threads (#679 muse-bridge-study).
    ///
    /// A pass always makes its first history listing, which is one call and finds what the
    /// stream never carries, such as a file message; it yields only after that, between
    /// listings and while it waits out a rate limit (`may_yield`).
    fn rescan_stop(&mut self, started: &Instant, yielded: &mut bool, may_yield: bool) -> bool {
        if self.cancel.cancelled.load(Ordering::SeqCst) || started.elapsed() >= rescan::PASS_BUDGET
        {
            return true;
        }
        if may_yield && self.stream.event_waiting() {
            *yielded = true;
            return true;
        }
        false
    }

    fn rescan_pass(&mut self, rescan: &mut Rescan, interval: Duration, now: u64) {
        let now_micros = u128::from(now) * 1_000;
        // History is listed over the whole window, so a thread whose root predates the ledger is
        // still seen; only messages from `floor` on are rescued.
        let listing_floor = self
            .created_floor_micros
            .max(now_micros.saturating_sub(rescan.window.as_micros()));
        let floor = listing_floor.max(rescan.ledger.tracking_since_micros);
        let ripe = now_micros.saturating_sub(u128::from(rescan::GRACE_MILLIS) * 1_000);
        let started = Instant::now();
        let mut listings = 0_usize;
        let mut found = Vec::new();
        let mut failure: Option<TransportError> = None;
        // #1892: owner (non-relay) channels first, relay channels last, so a
        // pass that spends its budget or hits a rate limit has already
        // listed the owner channel.
        let mut channels: Vec<String> = self.channels.iter().cloned().collect();
        channels.sort_by_key(|channel| self.config.relay_peers.contains_key(channel));
        let mut yielded = false;
        let budget = rescan.budget.clone();
        let mut spend = Spend {
            budget: budget.as_ref(),
            ..Spend::default()
        };
        // Skipped thread listings, for the pass's log line.
        let mut postponed = 0_usize;
        let mut unchanged = 0_usize;
        // Threads listed only because they are watched (#2366), and what those listings rescued.
        let mut watched_listed = 0_usize;
        let mut watched_found: Vec<String> = Vec::new();
        'pass: for channel in &channels {
            let mut due_threads: Vec<(u128, String)> = Vec::new();
            // Each thread root the history listing showed, with its reply count and newest reply.
            let mut history_roots: BTreeMap<String, (u64, u128)> = BTreeMap::new();
            let mut token: Option<String> = None;
            for page in 0..rescan::MAX_HISTORY_PAGES {
                if self.rescan_stop(&started, &mut yielded, listings > 0) {
                    break 'pass;
                }
                let oldest = micros_ts(listing_floor);
                let query = ScanQuery {
                    channel_id: channel,
                    thread_ts: None,
                    oldest: &oldest,
                    page_token: token.as_deref(),
                };
                let listed = match self.scan_listing(&query, &started, &mut yielded, &mut spend) {
                    Ok(listed) => listed,
                    Err(_) if spend.refused.is_some() => break 'pass,
                    Err(error) => {
                        // A rate limit is global: firing more listings only deepens it,
                        // so it still ends the pass (#615).
                        let limited = rescan::rate_limit_delay(&error).is_some();
                        if failure.is_none()
                            || (limited
                                && failure
                                    .as_ref()
                                    .is_some_and(|f| rescan::rate_limit_delay(f).is_none()))
                        {
                            failure = Some(error);
                        }
                        if limited {
                            break 'pass;
                        }
                        break;
                    }
                };
                listings += 1;
                for row in &listed.messages {
                    self.consider(rescan, &row.message, floor, ripe, &mut found);
                    let root = &row.message.message_ts;
                    if let Some(latest) = row
                        .latest_reply
                        .as_deref()
                        .and_then(ids::ts_micros)
                        .filter(|_| row.reply_count > 0)
                    {
                        let key = message_key(channel, root);
                        history_roots.insert(root.clone(), (row.reply_count, latest));
                        let through = rescan.threads.get(&key).copied().unwrap_or(0);
                        if latest >= floor && latest > through {
                            if latest > ripe && rescan.postponed.insert(key.clone()) {
                                // Its newest reply is still in its grace period, when a listing
                                // could not rescue it; the next pass lists it whatever its
                                // newest reply, so a busy thread waits one pass at most.
                                postponed += 1;
                                continue;
                            }
                            if all_new_replies_carried(rescan, &key, row.reply_count, latest, now) {
                                // Nothing is advanced: the thread stays due, is checked again
                                // for free, and is listed once its `seen` record expires.
                                unchanged += 1;
                                continue;
                            }
                            rescan.postponed.remove(&key);
                            due_threads.push((latest, root.clone()));
                        }
                    }
                }
                token = listed.next_page_token;
                if token.is_none() {
                    break;
                }
                if page + 1 == rescan::MAX_HISTORY_PAGES && !rescan.truncation_noted {
                    rescan.truncation_noted = true;
                    self.diagnostics.log(&format!(
                        "rescan: {channel} has more than {} top-level messages in the window; a \
                         pass reads only the newest",
                        rescan::MAX_HISTORY_PAGES * 20
                    ));
                }
            }
            // Threads the stream recently carried a reply in, however old their root; their
            // newest reply is unknown, so they are listed from where they were listed through.
            let prefix = format!("{channel}/");
            for (key, at) in &rescan.active_threads {
                let Some(root) = key.strip_prefix(&prefix) else {
                    continue;
                };
                // A root the history listing showed is decided by its row above; only an older
                // root, whose newest reply no row shows, is listed for its activity.
                if now.saturating_sub(*at) <= ACTIVE_THREAD_MILLIS
                    && !history_roots.contains_key(root)
                    && !due_threads.iter().any(|(_, due)| due == root)
                {
                    due_threads.push((u128::from(*at) * 1_000, root.to_owned()));
                }
            }
            // #2366: watched threads (an allowed sender wrote in them) whose root no history row
            // showed, on their own back-off. None while rescued messages still wait to be
            // offered: they go one at a time, so listing more could only queue more.
            let mut watched_due: BTreeSet<String> = BTreeSet::new();
            if rescan.queue.is_empty() {
                if let Some(watch) = rescan.watch.as_ref() {
                    for (activity, root) in watch.due(channel, now) {
                        if history_roots.contains_key(&root)
                            || due_threads.iter().any(|(_, due)| *due == root)
                        {
                            continue;
                        }
                        watched_due.insert(root.clone());
                        due_threads.push((activity, root));
                    }
                }
            }
            due_threads.sort_by(|a, b| b.cmp(a));
            due_threads.dedup_by(|a, b| a.1 == b.1);
            due_threads.truncate(rescan::MAX_THREADS_PER_PASS);
            for (latest, root) in due_threads {
                let key = message_key(channel, &root);
                // A watched thread resumes where any earlier subscription listed it through.
                let through = rescan.threads.get(&key).copied().unwrap_or(0).max(
                    rescan
                        .watch
                        .as_ref()
                        .and_then(|watch| watch.get(&key))
                        .map_or(0, |watched| watched.listed_through_micros),
                );
                let mut newest_row = 0_u128;
                let oldest = micros_ts(floor.max(through));
                let mut listed_through = through;
                let mut token: Option<String> = None;
                let mut complete = false;
                let mut overflowed = false;
                let mut thread_failed = false;
                for _ in 0..rescan::MAX_THREAD_PAGES {
                    if self.rescan_stop(&started, &mut yielded, true) {
                        break 'pass;
                    }
                    let query = ScanQuery {
                        channel_id: channel,
                        thread_ts: Some(&root),
                        oldest: &oldest,
                        page_token: token.as_deref(),
                    };
                    let listed = match self.scan_listing(&query, &started, &mut yielded, &mut spend)
                    {
                        Ok(listed) => listed,
                        Err(_) if spend.refused.is_some() => break 'pass,
                        Err(error) => {
                            // One thread's listing must not abort the pass: what the
                            // history listing already found is still delivered (#615).
                            // A rate limit is global, so it still ends the pass.
                            let limited = rescan::rate_limit_delay(&error).is_some();
                            if failure.is_none()
                                || (limited
                                    && failure
                                        .as_ref()
                                        .is_some_and(|f| rescan::rate_limit_delay(f).is_none()))
                            {
                                failure = Some(error);
                            }
                            if limited {
                                break 'pass;
                            }
                            thread_failed = true;
                            break;
                        }
                    };
                    listings += 1;
                    for row in &listed.messages {
                        if row.message.message_ts == root {
                            continue;
                        }
                        let before = found.len();
                        overflowed |= !self.consider(rescan, &row.message, floor, ripe, &mut found);
                        if let Some(at) = ids::ts_micros(&row.message.message_ts) {
                            newest_row = newest_row.max(at);
                            if at <= ripe {
                                listed_through = listed_through.max(at);
                            }
                            if found.len() > before && watched_due.contains(&root) {
                                watched_found.push(format!(
                                    "{} {} min after it was posted",
                                    message_key(channel, &row.message.message_ts),
                                    (now_micros.saturating_sub(at) + 30_000_000) / 60_000_000
                                ));
                            }
                        }
                    }
                    token = listed.next_page_token;
                    if token.is_none() {
                        complete = true;
                        break;
                    }
                }
                if complete && latest <= ripe {
                    listed_through = listed_through.max(latest);
                }
                if complete && !overflowed && !thread_failed {
                    if let Some(&(count, latest)) = history_roots.get(&root) {
                        rescan.seen.insert(key.clone(), (count, latest, now));
                    }
                }
                // A watched thread's newest known message is the newest the listing returned,
                // whoever posted it (the bridge's own reply too); a complete listing moves its
                // listed-through point and restarts its back-off.
                if let Some(watch) = rescan.watch.as_mut() {
                    if watch.get(&key).is_some() {
                        if newest_row > 0 {
                            watch.note_activity(&key, newest_row);
                        }
                        if !overflowed && !thread_failed {
                            watch.listed(&key, listed_through, now);
                        }
                    }
                }
                if watched_due.contains(&root) && !thread_failed {
                    watched_listed += 1;
                }
                // A reply left out because the queue was full must be listed again.
                if !overflowed && !thread_failed {
                    rescan.threads.insert(key, listed_through);
                }
            }
        }
        rescan
            .threads
            .retain(|_, through| *through >= listing_floor);
        rescan
            .active_threads
            .retain(|_, at| now.saturating_sub(*at) <= ACTIVE_THREAD_MILLIS);
        rescan
            .seen
            .retain(|_, (_, latest, _)| *latest >= listing_floor);
        while rescan.postponed.len() > MAX_TRACKED_THREADS {
            rescan.postponed.pop_first();
        }
        for carried in rescan.carried_replies.values_mut() {
            carried.retain(|at| *at >= listing_floor);
        }
        rescan
            .carried_replies
            .retain(|_, carried| !carried.is_empty());
        while rescan.seen.len() > MAX_TRACKED_THREADS {
            rescan.seen.pop_first();
        }
        if let Some(watch) = rescan.watch.as_mut() {
            watch.prune(now_micros);
            if let Err(error) = watch.save() {
                self.diagnostics.log(&format!(
                    "rescan: the watched-thread file could not be saved: {error}"
                ));
            }
        }
        self.diagnostics.log(&format!(
            "rescan: pass made {} history and {} thread listing call{}; {postponed} thread{} \
             postponed (newest reply in its grace period), {unchanged} not listed (new replies \
             all carried); host budget {}{}",
            spend.history_calls,
            spend.thread_calls,
            if spend.thread_calls == 1 { "" } else { "s" },
            if postponed == 1 { "" } else { "s" },
            spend.usage.map_or_else(
                || "not used".to_owned(),
                |usage| if !usage.available {
                    "unavailable (its file could not be used; nothing was counted)".to_owned()
                } else if usage.per_minute == 0 {
                    format!("{} calls this minute", usage.used)
                } else {
                    format!("{} of {} calls this minute", usage.used, usage.per_minute)
                }
            ),
            if watched_listed == 0 {
                String::new()
            } else {
                format!(
                    "; {watched_listed} watched thread{} listed",
                    if watched_listed == 1 { "" } else { "s" }
                )
            }
        ));
        if !watched_found.is_empty() {
            self.diagnostics.log(&format!(
                "rescan: watched threads rescued {}",
                watched_found.join(", ")
            ));
        }
        while rescan.threads.len() > MAX_TRACKED_THREADS {
            rescan.threads.pop_first();
        }
        rescan
            .queue
            .make_contiguous()
            .sort_by_key(|message| ids::ts_micros(&message.message_ts).unwrap_or(0));
        let interval_millis = u64::try_from(interval.as_millis()).unwrap_or(u64::MAX);
        if let Some(refusal) = spend.refused {
            // Another bridge's back-off holds this one for at least the usual interval, never
            // past the rate-limit cap; a spent minute waits for the next one.
            let cap = u64::try_from(rescan::MAX_RATE_LIMIT_BACKOFF.as_millis()).unwrap_or(u64::MAX);
            let until = match refusal {
                crate::budget::Refusal::Blocked(until) => until
                    .max(now.saturating_add(interval_millis))
                    .min(now.saturating_add(cap)),
                crate::budget::Refusal::Spent(until) => until,
            };
            rescan.next_due_millis = until.max(now.saturating_add(1_000));
            self.diagnostics.log(&format!(
                "rescan: the host listing budget {} after {listings} listings; next pass in {} s",
                match refusal {
                    crate::budget::Refusal::Blocked(_) =>
                        "holds every bridge back after a rate limit",
                    crate::budget::Refusal::Spent(_) => "is spent for this minute",
                },
                rescan.next_due_millis.saturating_sub(now) / 1_000
            ));
        } else if yielded {
            // A live message arrived: it is handled first, and the next pass comes after the
            // usual interval, so yielding never adds listings against Slack's rate limits. What
            // the pass already queued is delivered.
            rescan.next_due_millis = now.saturating_add(interval_millis);
            self.diagnostics.log(&format!(
                "rescan: yielded to a live event after {listings} listings; next pass in {} s",
                interval.as_secs()
            ));
        } else {
            self.schedule_after_pass(rescan, failure, interval, now, listings);
        }
        if !found.is_empty() {
            self.diagnostics.log(&format!(
                "rescan: {listings} listings found {} message{} the stream did not carry: {}",
                found.len(),
                if found.len() == 1 { "" } else { "s" },
                found.join(", ")
            ));
        }
    }

    /// Schedule the next pass after one that neither yielded nor was stopped by the budget.
    fn schedule_after_pass(
        &mut self,
        rescan: &mut Rescan,
        failure: Option<TransportError>,
        interval: Duration,
        now: u64,
        listings: usize,
    ) {
        match failure {
            Some(error)
                if matches!(
                    error.code.as_str(),
                    "scan_unsupported" | "transport_unimplemented"
                ) =>
            {
                rescan.stopped = true;
                self.diagnostics.log(&format!(
                    "rescan stopped: the transport cannot list history ({}: {})",
                    error.code, error.detail
                ));
            }
            Some(error) if rescan::rate_limit_delay(&error).is_some() => {
                // Slack named the wait; honour it (plus one interval) instead of backing
                // off exponentially to 30 min (#615 chat-file-messages).
                let delay = (interval + rescan::rate_limit_delay(&error).unwrap_or_default())
                    .min(rescan::MAX_RATE_LIMIT_BACKOFF);
                rescan.next_due_millis =
                    now.saturating_add(u64::try_from(delay.as_millis()).unwrap_or(u64::MAX));
                self.diagnostics.log(&format!(
                    "rescan: a listing failed after {listings} succeeded ({}: {}); next pass \
                     in {} s (rate-limited)",
                    error.code,
                    error.detail,
                    delay.as_secs()
                ));
            }
            Some(error) => {
                rescan.failures = rescan.failures.saturating_add(1);
                let delay = interval
                    .saturating_mul(1_u32 << rescan.failures.min(16))
                    .min(rescan::MAX_BACKOFF);
                rescan.next_due_millis =
                    now.saturating_add(u64::try_from(delay.as_millis()).unwrap_or(u64::MAX));
                self.diagnostics.log(&format!(
                    "rescan: a listing failed after {listings} succeeded ({}: {}); next pass in \
                     {} s (failure {} in a row)",
                    error.code,
                    error.detail,
                    delay.as_secs(),
                    rescan.failures
                ));
            }
            None => {
                rescan.failures = 0;
                rescan.next_due_millis =
                    now.saturating_add(u64::try_from(interval.as_millis()).unwrap_or(u64::MAX));
            }
        }
    }

    /// Queue one listed message for delivery when it is inside the pass's window, neither
    /// carried by the stream nor already rescued or queued, and admitted. Returns `false` only
    /// when such a message was left out because the queue is full.
    /// Whether a message's author starts or extends a thread's watch (#2366): an allowed sender
    /// or a configured relay peer, never the bridge's own posts or a stranger's.
    fn watched_sender(&self, message: &SlackMessage) -> bool {
        self.system_sender(message)
            || message.user_id.as_deref().is_some_and(|user| {
                self.senders.contains(user)
                    || self
                        .config
                        .relay_peers
                        .get(&message.channel_id)
                        .is_some_and(|peers| peers.iter().any(|peer| peer == user))
            })
    }

    fn consider(
        &self,
        rescan: &mut Rescan,
        message: &SlackMessage,
        floor: u128,
        ripe: u128,
        found: &mut Vec<String>,
    ) -> bool {
        let Some(created) = ids::ts_micros(&message.message_ts) else {
            return true;
        };
        if created < floor || created > ripe {
            return true;
        }
        let key = message_key(&message.channel_id, &message.message_ts);
        if rescan.ledger.carried(&key)
            || rescan.ledger.rescued(&key)
            || rescan.queue.iter().any(|queued| {
                queued.channel_id == message.channel_id && queued.message_ts == message.message_ts
            })
        {
            return true;
        }
        if rescan.queue.len() >= rescan::MAX_RESCUES_PER_PASS {
            return false;
        }
        // A weekly root earns its watch although it earns no
        // delivery, or the week's later requests would fall outside
        // the history window unwatched.
        if self.system_sender(message) {
            note_watched(rescan, message, &self.diagnostics, None);
        }
        match self.admit(message, true) {
            Ok(_) => {
                if self.watched_sender(message) {
                    note_watched(rescan, message, &self.diagnostics, None);
                }
                let files = message.file_ids.len();
                found.push(if files == 0 {
                    key
                } else {
                    format!("{key} ({files} file{})", if files == 1 { "" } else { "s" })
                });
                rescan.queue.push_back(message.clone());
            }
            Err(reason) => {
                let allowed = message
                    .user_id
                    .as_deref()
                    .is_some_and(|user| self.senders.contains(user));
                if allowed && rescan.noted.len() < MAX_NOTED && rescan.noted.insert(key.clone()) {
                    self.diagnostics.log(&format!(
                        "rescan: {key} from an allowed sender is not a request ({reason})"
                    ));
                }
            }
        }
        true
    }

    /// The stream has caught up: what it replays after a restart comes before any rescued batch.
    fn settle(&mut self) {
        if let Some(rescan) = self.rescan.as_mut() {
            rescan.settled = true;
        }
    }

    /// Metadata for a rejected new message; never text, thread routing or an admitted request.
    ///
    /// `bot_id` and `app_id` annotate the delivery and cannot establish the author is a bot or
    /// human. The outbound helper must verify the exact account before adding a reaction.
    fn rejected(&self, message: &SlackMessage) -> Option<RejectedMessage> {
        if self.system_sender(message)
            || !self.channels.contains(&message.channel_id)
            || message
                .subtype
                .as_deref()
                .is_some_and(|subtype| !MESSAGE_SUBTYPES.contains(&subtype))
            || ids::ts_micros(&message.message_ts)? < self.created_floor_micros
        {
            return None;
        }
        let user = message
            .user_id
            .as_deref()
            .filter(|user| ids::valid_user_id(user))?;
        let reason = if !self.senders.contains(user) {
            RejectionReason::SenderNotAllowed
        } else {
            let text = ids::unescape_text(&message.text);
            if !self
                .config
                .ignore_text_prefixes
                .iter()
                .any(|prefix| text.trim_start().starts_with(prefix.as_str()))
            {
                return None;
            }
            RejectionReason::IgnoredPrefix
        };
        Some(RejectedMessage::new(
            ChannelId::new(message.channel_id.clone()).ok()?,
            MessageId::new(ids::message_resource(
                &message.channel_id,
                &message.message_ts,
            ))
            .ok()?,
            SenderId::new(user).ok()?,
            reason,
        ))
    }
}

impl ChatSubscriptionDriver for SlackDriver {
    fn cancellation(&self) -> Arc<dyn ChatSubscriptionCancellation> {
        Arc::new(CancelHandle(Arc::clone(&self.cancel)))
    }

    fn next_item(&mut self) -> Result<Option<SubscriptionItem>, BackendFailure> {
        if self.pending.is_some() {
            return Err(failure(
                "backpressure_violation",
                "next_item was called before the outstanding batch was acknowledged",
                false,
            ));
        }
        match self.initial.take() {
            Some(Initial::Checkpoint(cursor)) => {
                return self.batch(cursor, CommittableEvent::Checkpoint).map(Some);
            }
            Some(Initial::Gap(reason)) => return self.gap(&reason).map(Some),
            None => {}
        }
        if let Some(item) = self.next_rescued()? {
            return Ok(Some(item));
        }
        loop {
            if self.cancel.cancelled.load(Ordering::SeqCst) {
                return Err(failure("cancelled", "the subscription was cancelled", true));
            }
            let wait = self.stream.next(self.config.heartbeat_interval);
            // The client writes heartbeats only once its catch-up is complete; a wait that merely
            // timed out proves nothing.
            if matches!(wait, StreamWait::Record(StreamRecord::Heartbeat)) {
                self.settle();
            }
            match wait {
                StreamWait::Idle | StreamWait::Record(StreamRecord::Heartbeat) => {
                    if !self.events_seen
                        && !self.quiet_noted
                        && (self.now_millis)().saturating_sub(self.opened_at_millis)
                            >= QUIET_NOTICE_MILLIS
                    {
                        self.quiet_noted = true;
                        self.diagnostics.log(&format!(
                            "notice: no event has arrived in the {} minutes since this stream \
                             subscribed; if the channel had messages in that time, check that \
                             cli_path runs as a member that receives the channel's events (a \
                             tail run as an app's Crewmate receives none)",
                            QUIET_NOTICE_MILLIS / 60_000
                        ));
                    }
                    self.refresh_cursor()?;
                    if let Some(item) = self.relay_poll_if_due()? {
                        return Ok(Some(item));
                    }
                    if let Some(item) = self.rescan_if_due()? {
                        return Ok(Some(item));
                    }
                    let sequence = self.take_sequence()?;
                    return Ok(Some(SubscriptionItem::Heartbeat(Heartbeat::new(sequence))));
                }
                StreamWait::Record(StreamRecord::Position(position)) => {
                    self.reopened_at_millis = None;
                    self.settle();
                    // A time cursor is not converted: its lineage floor would not survive a
                    // restart, and its stream is not a sequence catch-up that proves one.
                    let Some(floor) = self.floor_sequence else {
                        continue;
                    };
                    if position <= floor {
                        continue;
                    }
                    self.floor_sequence = Some(position);
                    self.proven_floor = Some(position);
                    self.advanced_at_millis = (self.now_millis)();
                    self.diagnostics.log(&format!(
                        "position {position}: checkpoint (the stream proved every event at or \
                         before it was delivered; the cursor was at {floor})"
                    ));
                    return self
                        .batch(
                            Cursor::Sequence(position).encode(),
                            CommittableEvent::Checkpoint,
                        )
                        .map(Some);
                }
                StreamWait::Cancelled => {
                    return Err(failure("cancelled", "the subscription was cancelled", true));
                }
                StreamWait::Closed(reason) => {
                    self.diagnostics.log(&format!("stream closed: {reason}"));
                    return Err(failure("stream_closed", reason, true));
                }
                StreamWait::Record(StreamRecord::Notice(notice)) => {
                    self.diagnostics.log(&notice);
                    if !self.crewmate_warned
                        && notice.starts_with("stream stderr:")
                        && notice.to_ascii_lowercase().contains("crewmate")
                    {
                        self.crewmate_warned = true;
                        self.diagnostics.log(CREWMATE_WARNING);
                    }
                }
                StreamWait::Record(StreamRecord::Gap(reason)) => {
                    return self.gap(&reason).map(Some);
                }
                StreamWait::Record(StreamRecord::Event {
                    sequence,
                    event_type,
                    message,
                }) => {
                    self.events_seen = true;
                    let previous = self.last_event_sequence;
                    self.last_event_sequence = Some(previous.map_or(sequence, |l| l.max(sequence)));
                    if self.floor_sequence.is_some_and(|floor| sequence <= floor) {
                        // A replay of a delivered event is never above every event read so far;
                        // a new one at or before a proven position means the proof was wrong.
                        if let Some(proven) = self
                            .proven_floor
                            .filter(|&proven| sequence <= proven)
                            .filter(|_| previous.is_none_or(|last| sequence > last))
                        {
                            return self
                                .gap(&format!(
                                    "event {sequence} arrived at or before the proven stream \
                                         position {proven} without having been delivered; the \
                                         position proof was wrong and events may have been skipped"
                                ))
                                .map(Some);
                        }
                        continue;
                    }
                    self.floor_sequence = Some(sequence);
                    self.advanced_at_millis = (self.now_millis)();
                    // This event's batch is the first after the resume position, the one a
                    // rolled-back admission needs again, or comes after it.
                    self.settle();
                    if let Some(message) = message.as_deref() {
                        self.note_carried(sequence, message);
                    }
                    let cursor = Cursor::Sequence(sequence).encode();
                    if let Some(suppressed) = message
                        .as_deref()
                        .and_then(|message| self.rescan_guard(sequence, message))
                    {
                        return self.batch(cursor, suppressed).map(Some);
                    }
                    let event = match message.as_ref().map(|message| self.admit(message, false)) {
                        Some(Ok(inbound)) => {
                            self.diagnostics.log(&format!(
                                "event {sequence}: request {}",
                                inbound.message_id().as_str()
                            ));
                            CommittableEvent::message_created(inbound)
                        }
                        Some(Err(reason)) => {
                            // `!nobots` gets a checkpoint and nothing else.
                            // The diagnostics line below still names it, since
                            // an operator wondering where a message went
                            // should find an answer, but nobody in the channel
                            // hears from a bot about it.
                            let rejected = message
                                .as_ref()
                                .filter(|_| {
                                    event_type == "message.created" && reason != NO_BOTS_REFUSAL
                                })
                                .and_then(|message| self.rejected(message));
                            // Identifiers only, never text: enough to see why an expected
                            // message was not admitted (for example an unlisted sender ID).
                            let author = message.as_ref().map_or("?", |message| {
                                message.user_id.as_deref().unwrap_or("none")
                            });
                            self.diagnostics.log(&format!(
                                "event {sequence}: {} ({reason}; user {author})",
                                if rejected.is_some() {
                                    "rejection candidate"
                                } else {
                                    "checkpoint"
                                }
                            ));
                            // A refused message from an allowed sender is counted durably, so
                            // agentctl can raise an alarm: a person's message was meant to be a
                            // request (live finding 2026-10-19: three owner replies were dropped
                            // while every health signal stayed green). A tagged message wasn't
                            // meant to be one, so it isn't counted.
                            if let Some(message) = message.as_ref().filter(|message| {
                                reason != NO_BOTS_REFUSAL
                                    && message
                                        .user_id
                                        .as_deref()
                                        .is_some_and(|user| self.senders.contains(user))
                            }) {
                                let refusal = crate::refusals::Refusal {
                                    at_millis: crate::refusals::now_millis(),
                                    sequence,
                                    channel_id: message.channel_id.clone(),
                                    message_ts: message.message_ts.clone(),
                                    user_id: author.to_owned(),
                                    reason: reason.to_owned(),
                                };
                                if let Err(error) = self.refusals.record(&refusal) {
                                    self.diagnostics.log(&format!(
                                        "event {sequence}: the allowed-sender refusal could not be saved: {error}"
                                    ));
                                }
                            }
                            rejected.map_or(
                                CommittableEvent::Checkpoint,
                                CommittableEvent::message_rejected,
                            )
                        }
                        None => {
                            self.diagnostics.log(&format!(
                                "event {sequence}: checkpoint ({event_type} without a message)"
                            ));
                            CommittableEvent::Checkpoint
                        }
                    };
                    return self.batch(cursor, event).map(Some);
                }
            }
        }
    }

    fn acknowledge(&mut self, delivery_id: &DeliveryId) -> Result<(), BackendFailure> {
        match &self.pending {
            Some(pending) if pending == delivery_id => {
                self.pending = None;
                let now_micros = u128::from((self.now_millis)()) * 1_000;
                if let Some(rescan) = self.rescan.as_mut() {
                    let delivered = rescan.delivering.take();
                    if let Some(key) = &delivered {
                        rescan.ledger.mark_rescued(key);
                        rescan.ledger.pending = None;
                        rescan.ledger.prune(now_micros, rescan.window);
                    }
                    rescan.ledger.cursor.clone_from(&self.last_cursor);
                    if let Err(error) = rescan.ledger.save() {
                        self.diagnostics.log(&format!(
                            "rescan: the ledger could not record the acknowledged cursor{}: {error}",
                            delivered
                                .map(|key| format!(" and {key} delivered"))
                                .unwrap_or_default()
                        ));
                    }
                }
                Ok(())
            }
            Some(_) => Err(failure(
                "delivery_mismatch",
                "acknowledgement names another delivery",
                false,
            )),
            None => Err(failure(
                "no_pending_delivery",
                "no delivery awaits acknowledgement",
                false,
            )),
        }
    }

    fn close(&mut self) -> Result<(), BackendFailure> {
        self.diagnostics.log("closing the event stream");
        self.stream
            .close()
            .map_err(|detail| failure("stream_close_failed", detail, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_raw_marker_is_raw() {
        // `#1136 raw-message-bridge`: the marker rides inside the operation-key payload, and
        // every near miss fails closed to ordinary delivery.
        let marked =
            r#"{"event_type":"vibe_talk_op_key","event_payload":{"op_key":"k.1","raw":true}}"#;
        assert!(raw_marked(Some(marked)));
        let marked_bare = r#"{"event_type":"vibe_talk_op_key","event_payload":{"raw":true}}"#;
        assert!(raw_marked(Some(marked_bare)));
        for not_raw in [
            None,
            Some(""),
            Some("not json"),
            Some(r#"{"event_type":"vibe_talk_op_key","event_payload":{"op_key":"k.1"}}"#),
            Some(r#"{"event_type":"vibe_talk_op_key","event_payload":{"raw":false}}"#),
            Some(r#"{"event_type":"vibe_talk_op_key","event_payload":{"raw":"true"}}"#),
            Some(r#"{"event_type":"vibe_talk_op_key","event_payload":{"raw":1}}"#),
            Some(r#"{"event_type":"other_app","event_payload":{"raw":true}}"#),
            Some(r#"{"event_payload":{"raw":true}}"#),
            Some(r#"{"event_type":"vibe_talk_op_key"}"#),
            Some(r#"[{"event_type":"vibe_talk_op_key","event_payload":{"raw":true}}]"#),
        ] {
            assert!(!raw_marked(not_raw), "{not_raw:?}");
        }
    }

    #[test]
    fn cursors_round_trip() {
        for cursor in [Cursor::Sequence(18_230), Cursor::Since(1_700_000_000_000)] {
            assert_eq!(Cursor::decode(&cursor.encode()), Some(cursor));
        }
        assert_eq!(Cursor::decode("18230"), None);
        assert_eq!(Cursor::decode("slack1:seq:x"), None);
    }
}
