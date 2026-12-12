//! The Discord chat-subscription backend: REST polling, addressing, cursoring.
//!
//! Each poll lists every subscribed channel's messages after the committed cursor (ascending
//! snowflakes), and turns each message into exactly one delivery batch:
//!
//! | Post | Event |
//! |---|---|
//! | Owner post addressed to this host ([`crate::addressing`]), sender allowed | `message_created` (a request, through the bridge's durable queue) |
//! | Same, sender not allowed (whatever its target) | `message_rejected` (`sender_not_allowed`) |
//! | Allowed sender, but the `agent=` target is refused (unknown agent, another host, malformed) | `message_rejected` (`target_refused`): the bridge marks the post with its rejection reaction |
//! | Configured peer bot in a relay channel, also a subscription relay sender, and a line of its text opens an `agent-teams-` fence | `message_created` with the peer's id, text unchanged (the bridge hands it to `agent-teams relay-in`, never a prompt) |
//! | Any post in a listen channel (no mention needed; persons, bots and webhooks alike), sender allowed | `message_created`, exactly as an addressed post |
//! | Same, sender not allowed, post not addressed to this bot | `checkpoint`, with a plugin log line (no reaction: a listen channel's chatter is not spammed) |
//! | A bot listed in `allowed_senders` that addresses this host (outside a listen channel) | `message_created`, exactly as an owner's addressed post |
//! | Everything else: unaddressed (MSG-1), own posts, other bots, webhooks, system notices, unparsable messages, a peer bot's ordinary chat | `checkpoint` (no reaction, no reply) |
//!
//! **Owner channels and relay channels are separate.** The bridge treats a relay channel as
//! relay-only: anyone but a listed peer posting there, the owner included, is refused. So the
//! owner talks to this host in a channel listed only in `channel_ids`, and the peer bots'
//! envelopes travel in a channel that is also in `relay_channels`. The plugin still reports an
//! owner's addressed post in a relay channel, and the bridge answers it with its rejection
//! reaction, so a post in the wrong channel is visibly refused, never silently lost.
//!
//! A peer bot's posts in the relay channel are not all relay traffic (it may answer there too).
//! `agent-teams relay-in` quarantines and alarms on any post from a confirmed peer that does not
//! parse, so only a post with a line opening an `agent-teams-` fence (envelope, receipt,
//! announce), or the relay's plain-text receipt, goes to it ([`is_relay_post`]).
//!
//! The ACK line naming host and agent is posted by the outbound helper, when the bridge adds its
//! acknowledgement reaction: that is, only after the bridge has admitted the request
//! ([`crate::outbound`]).
//!
//! # Polling and the rate budget
//!
//! Each poll is one `GET /channels/{id}/messages?after=<cursor>&limit=100` per channel, one
//! active-thread listing per guild, and one message read per thread that moved (the
//! fake-provider tests count these); heartbeats make no call. At the default `poll_seconds: 5`
//! that is 12 calls a minute per channel, 0.2 a second, against Discord's global limit of 50 a
//! second per bot; each host's bot has its own budget. A new post is seen within
//! `poll_seconds` (2.5 s on average) plus one REST poll, so an owner-to-other-host relay
//! hop costs at most two poll intervals. The per-route bucket for listing messages is not
//! published; the transport reads it from every response and pauses before it empties
//! ([`crate::transport`]). A 429 delays the next poll by its `retry_after` (never less than
//! `poll_seconds`); other retryable failures back off 30 s, including during the initial
//! baseline (heartbeats continue meanwhile). With `gateway: true` the Gateway doorbell in
//! [`crate::gateway`] cuts that to one REST poll for subscribed channels and their
//! known native threads; the sweep then only covers missed events. Rings are only a
//! request to poll: the doorbell rings for unfiltered traffic, so poll starts stay at
//! least a second apart however often it rings, and a ring never shortens a 429 or
//! failure backoff. A ring after a quiet spell still polls at once.
//!
//! # Native threads and thread roots
//!
//! Each poll also reads the native threads of the configured channels: each channel's guild is
//! learned from one channel read at the start, active threads are listed once per guild, and a
//! thread is read only when its latest message has moved past what is already held for it, so
//! an unchanged thread costs no read. An archived thread stops being read and leaves the
//! cursor. Admission, addressing and relay classification are the configured channel's,
//! unchanged; the message identifier names the thread it sits in. A Discord reply chain maps
//! to the same bridge thread as the native thread of the same root. The plugin remembers the
//! last 4,096 roots it saw; for a reply whose parent it does not know (after a restart, or
//! older than that window) it reads the parent chain back from Discord, at most
//! [`MAX_ROOT_HOPS`] messages, so a restart does not split a thread.
//!
//! A request for one named agent (`agent=NAME@HOST:`) is delivered as the bridge's existing
//! owner command `!@NAME <request>`, which opens a thread bound to that agent and delivers to
//! its pane or queue with the usual admission and receipt rules. No new delivery path.
//!
//! The cursor (`discord.v1;<channel>=<last message>,...`, one entry per configured channel
//! and per active thread read) advances only on the bridge's acknowledgement, so a crash
//! replays at most the one unacknowledged message; the bridge's own request ledger and the
//! relay's receiving ledger absorb that replay. A poll that only baselines or prunes a
//! thread, queueing no message whose batch could carry the change, checkpoints it at
//! once; a poll that changes nothing emits nothing.
//!
//! Settings arrive in the Start frame's `backend_configuration` (schema `agentctl.discord.v1`):
//!
//! ```json
//! {"bot_user_id": "1545796614826889226", "host": "newton-fedora",
//!  "aliases": ["newton-team"], "local_agents": ["coord"],
//!  "peer_bots": {"1532416065114607829": "fleet@lead-host"},
//!  "token_file": "/root/.claude/channels/discord/.env", "token_key": "DISCORD_BOT_TOKEN",
//!  "poll_seconds": 5, "heartbeat_seconds": 30, "curl_path": "/usr/bin/curl"}
//! ```

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use chat_subscription::{
    BackendCapabilities, BackendConfiguration, BackendFailure, CancellationError, ChannelId,
    ChatSubscriptionBackend, ChatSubscriptionCancellation, ChatSubscriptionDriver,
    CommittableEvent, DeliveryBatch, DeliveryId, EventKind, EventSequence, Heartbeat,
    InboundMessage, MessageId, ProviderCursor, RejectedMessage, RejectionReason, ReplaySupport,
    SenderId, SubscribeRequest, SubscriptionItem, ThreadId,
};
use serde_json::Value;

use crate::addressing::{AddressedVia, AddressingPolicy, Post, Target, Verdict};
use crate::admission::{Admission, DedupeSet, Origin};
use crate::gateway::FatalKind;
use crate::ids::{self, Snowflake};
use crate::transport::{
    CurlTransport, DiscordMessage, DiscordRest, RestError, TokenSource, DEFAULT_API_BASE,
};

/// Backend configuration schema.
pub const CONFIG_SCHEMA: &str = "agentctl.discord.v1";
/// Backend name reported in capabilities.
pub const BACKEND_NAME: &str = "discord-rest-poll";
const CURSOR_PREFIX: &str = "discord.v1;";
const PAGE: u8 = 100;
const ROOT_MAP_CAPACITY: usize = 4096;

/// Parsed plugin settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscordConfig {
    /// The addressing identity.
    pub policy: AddressingPolicy,
    /// Where the bot token comes from.
    pub token: TokenSource,
    /// Seconds between polls (2-60).
    pub poll_seconds: u64,
    /// Seconds of silence before a heartbeat (5-300).
    pub heartbeat_seconds: u64,
    /// Absolute curl path.
    pub curl_path: PathBuf,
    /// REST base URL.
    pub api_base: String,
    /// Listen channels: bound to this host alone, every post in them is for it
    /// ([`AddressingPolicy::classify_listening`]). Each must be a subscribed channel and not a
    /// relay channel.
    pub listen_channels: BTreeSet<Snowflake>,
    /// The Gateway doorbell, when `"gateway": true`.
    pub gateway: Option<GatewayOptions>,
}

/// Gateway doorbell settings ([`crate::gateway`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatewayOptions {
    /// Lock and session directory (absolute). Default `$HOME/.agentctl/discord-gateway`.
    pub state_dir: PathBuf,
    /// Gateway URL. Default [`crate::gateway::DEFAULT_GATEWAY_URL`].
    pub url: String,
    /// Seconds between REST sweeps while the gateway is connected (10-600, default 60).
    pub sweep_seconds: u64,
    /// IDENTIFYs allowed in any 24 hours (1-900, default 50; Discord's limit is 1,000).
    pub identify_budget: u32,
}

impl DiscordConfig {
    /// Parse the Start frame's backend configuration.
    ///
    /// # Errors
    ///
    /// A wrong schema, a missing or invalid field.
    pub fn from_backend_configuration(
        configuration: &BackendConfiguration,
    ) -> Result<Self, String> {
        if configuration.schema() != CONFIG_SCHEMA {
            return Err(format!(
                "backend configuration schema must be {CONFIG_SCHEMA}, found {}",
                configuration.schema()
            ));
        }
        let data = configuration.data();
        let known = [
            "bot_user_id",
            "host",
            "aliases",
            "local_agents",
            "peer_bots",
            "token_file",
            "token_key",
            "token_env",
            "poll_seconds",
            "heartbeat_seconds",
            "curl_path",
            "api_base",
            "relay_channels",
            "listen_channels",
            "gateway",
            "gateway_state_dir",
            "gateway_url",
            "sweep_seconds",
            "identify_budget",
        ];
        if let Some(unknown) = data.keys().find(|key| !known.contains(&key.as_str())) {
            return Err(format!("unknown discord setting {unknown}"));
        }
        let own_bot = data
            .get("bot_user_id")
            .and_then(Value::as_str)
            .and_then(Snowflake::parse)
            .ok_or("bot_user_id must be a Discord user id string")?;
        let host = data
            .get("host")
            .and_then(Value::as_str)
            .filter(|host| !host.is_empty())
            .ok_or("host must be a nonempty string")?
            .to_owned();
        let strings = |key: &str| -> Result<Option<BTreeSet<String>>, String> {
            match data.get(key) {
                None => Ok(None),
                Some(Value::Array(items)) => items
                    .iter()
                    .map(|item| {
                        item.as_str()
                            .filter(|text| !text.is_empty())
                            .map(str::to_owned)
                            .ok_or_else(|| format!("{key} must hold nonempty strings"))
                    })
                    .collect::<Result<BTreeSet<_>, _>>()
                    .map(Some),
                Some(_) => Err(format!("{key} must be an array")),
            }
        };
        let aliases = strings("aliases")?.unwrap_or_default();
        let local_agents = strings("local_agents")?;
        let mut peer_bots = BTreeMap::new();
        if let Some(peers) = data.get("peer_bots") {
            let peers = peers.as_object().ok_or("peer_bots must be an object")?;
            for (id, team) in peers {
                let id = Snowflake::parse(id).ok_or("peer_bots keys must be Discord user ids")?;
                let team = team
                    .as_str()
                    .filter(|team| !team.is_empty())
                    .ok_or("peer_bots values must be team names")?;
                if id == own_bot {
                    return Err("this host's bot must not also be a peer bot".to_owned());
                }
                peer_bots.insert(id, team.to_owned());
            }
        }
        // The bridge requires its relay channel list to be repeated here (it refuses a backend
        // configuration whose list drifts from its own). The subscription's own relay authority
        // still comes from the Start request; this copy is checked against `peer_bots`.
        let mut relay_channel_ids = BTreeSet::new();
        if let Some(relay) = data.get("relay_channels") {
            let entries = relay
                .as_array()
                .filter(|entries| entries.len() <= 32)
                .ok_or(
                    "relay_channels must be a list of at most 32 {channel, peer_senders} entries",
                )?;
            for entry in entries {
                let channel = entry
                    .get("channel")
                    .and_then(Value::as_str)
                    .and_then(Snowflake::parse)
                    .ok_or("relay_channels entries need a Discord channel id")?;
                relay_channel_ids.insert(channel);
                let peers = entry
                    .get("peer_senders")
                    .and_then(Value::as_array)
                    .filter(|peers| !peers.is_empty())
                    .ok_or("relay_channels peer_senders must be a nonempty list of user ids")?;
                for peer in peers {
                    let id = peer
                        .as_str()
                        .and_then(Snowflake::parse)
                        .ok_or("relay_channels peer_senders must be Discord user ids")?;
                    if !peer_bots.contains_key(&id) {
                        return Err(format!(
                            "relay_channels names peer {id}, which is not in peer_bots"
                        ));
                    }
                }
            }
        }
        let mut listen_channels = BTreeSet::new();
        if let Some(listen) = data.get("listen_channels") {
            let entries = listen
                .as_array()
                .filter(|entries| entries.len() <= 32)
                .ok_or("listen_channels must be a list of at most 32 Discord channel ids")?;
            for entry in entries {
                let channel = entry
                    .as_str()
                    .and_then(Snowflake::parse)
                    .ok_or("listen_channels must hold Discord channel ids")?;
                if relay_channel_ids.contains(&channel) {
                    return Err(format!(
                        "channel {channel} is both a listen channel and a relay channel"
                    ));
                }
                listen_channels.insert(channel);
            }
        }
        let token = match (data.get("token_file"), data.get("token_env")) {
            (Some(_), Some(_)) => return Err("set token_file or token_env, not both".to_owned()),
            (Some(path), None) => TokenSource::DotEnv {
                path: PathBuf::from(path.as_str().ok_or("token_file must be a string")?),
                key: data
                    .get("token_key")
                    .and_then(Value::as_str)
                    .unwrap_or("DISCORD_BOT_TOKEN")
                    .to_owned(),
            },
            (None, Some(name)) => TokenSource::Env(
                name.as_str()
                    .ok_or("token_env must be a string")?
                    .to_owned(),
            ),
            (None, None) => TokenSource::Env("DISCORD_BOT_TOKEN".to_owned()),
        };
        let seconds = |key: &str, default: u64, low: u64, high: u64| -> Result<u64, String> {
            match data.get(key) {
                None => Ok(default),
                Some(value) => value
                    .as_u64()
                    .filter(|value| (low..=high).contains(value))
                    .ok_or_else(|| format!("{key} must be an integer {low}-{high}")),
            }
        };
        let gateway = match data.get("gateway") {
            None | Some(Value::Bool(false)) => None,
            Some(Value::Bool(true)) => {
                let state_dir = match data.get("gateway_state_dir") {
                    Some(dir) => {
                        PathBuf::from(dir.as_str().ok_or("gateway_state_dir must be a string")?)
                    }
                    None => PathBuf::from(
                        std::env::var_os("HOME")
                            .ok_or("gateway_state_dir is unset and HOME is not set")?,
                    )
                    .join(".agentctl/discord-gateway"),
                };
                if !state_dir.is_absolute() {
                    return Err("gateway_state_dir must be an absolute path".to_owned());
                }
                Some(GatewayOptions {
                    state_dir,
                    url: data
                        .get("gateway_url")
                        .map(|url| url.as_str().ok_or("gateway_url must be a string"))
                        .transpose()?
                        .unwrap_or(crate::gateway::DEFAULT_GATEWAY_URL)
                        .to_owned(),
                    sweep_seconds: seconds("sweep_seconds", 60, 10, 600)?,
                    identify_budget: u32::try_from(seconds("identify_budget", 50, 1, 900)?)
                        .map_err(|_| "identify_budget out of range")?,
                })
            }
            Some(_) => return Err("gateway must be true or false".to_owned()),
        };
        if gateway.is_none() {
            for key in [
                "gateway_state_dir",
                "gateway_url",
                "sweep_seconds",
                "identify_budget",
            ] {
                if data.contains_key(key) {
                    return Err(format!("{key} needs \"gateway\": true"));
                }
            }
        }
        Ok(Self {
            policy: AddressingPolicy {
                own_bot,
                host,
                peer_bots,
                aliases,
                local_agents,
            },
            token,
            poll_seconds: seconds("poll_seconds", 5, 2, 60)?,
            heartbeat_seconds: seconds("heartbeat_seconds", 30, 5, 300)?,
            curl_path: PathBuf::from(
                data.get("curl_path")
                    .and_then(Value::as_str)
                    .unwrap_or("/usr/bin/curl"),
            ),
            api_base: data
                .get("api_base")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_API_BASE)
                .to_owned(),
            listen_channels,
            gateway,
        })
    }
}

/// Builds the REST transport for a subscription.
pub type TransportFactory =
    Box<dyn FnMut(&DiscordConfig) -> Result<Box<dyn DiscordRest>, String> + Send>;

#[derive(Default)]
struct CancelState {
    cancelled: Mutex<bool>,
    changed: Condvar,
    /// Set by the gateway doorbell: poll now.
    rung: AtomicBool,
}

impl CancelState {
    fn ring(&self) {
        self.rung.store(true, Ordering::SeqCst);
        // Taking the lock orders this notify after a waiter's check of `rung`.
        let _guard = self
            .cancelled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.changed.notify_all();
    }
}

struct Cancel(Arc<CancelState>);

impl ChatSubscriptionCancellation for Cancel {
    fn cancel(&self) -> Result<(), CancellationError> {
        *self
            .0
            .cancelled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        self.0.changed.notify_all();
        Ok(())
    }
}

/// The Discord backend.
pub struct DiscordBackend {
    factory: TransportFactory,
    cancel: Arc<CancelState>,
}

impl DiscordBackend {
    /// A backend whose subscriptions use `factory` for their transport.
    #[must_use]
    pub fn new(factory: TransportFactory) -> Self {
        Self {
            factory,
            cancel: Arc::new(CancelState::default()),
        }
    }

    /// The production backend: `curl` with the configured token source.
    #[must_use]
    pub fn with_default_transport() -> Self {
        Self::new(Box::new(|config: &DiscordConfig| {
            let token = config.token.load()?;
            let transport =
                CurlTransport::new(config.curl_path.clone(), config.api_base.clone(), token, 20)?;
            Ok(Box::new(transport) as Box<dyn DiscordRest>)
        }))
    }

    /// Ring the doorbell as the gateway callback does. Test seam only: production rings
    /// come from [`crate::gateway`], and no supported API is promised here.
    #[doc(hidden)]
    pub fn ring_for_tests(&self) {
        self.cancel.ring();
    }

    /// The capabilities this backend advertises.
    ///
    /// # Panics
    ///
    /// Only if the constant capability set violates the protocol's bounds.
    #[must_use]
    pub fn advertised() -> BackendCapabilities {
        BackendCapabilities::new(
            BACKEND_NAME,
            ReplaySupport::Cursor,
            true,
            NonZeroU16::new(1).expect("one is nonzero"),
            vec![
                EventKind::MessageCreated,
                EventKind::MessageRejected,
                EventKind::Checkpoint,
                EventKind::Heartbeat,
            ],
        )
        .expect("constant capabilities are valid")
    }
}

fn failure(code: &str, detail: impl Into<String>, retryable: bool) -> BackendFailure {
    let detail = detail.into();
    BackendFailure::new(
        code,
        if detail.is_empty() {
            code.to_owned()
        } else {
            detail
        },
        retryable,
    )
    .unwrap_or_else(|_| {
        BackendFailure::new("discord_failure", "discord backend failure", retryable)
            .expect("constant failure is valid")
    })
}

impl ChatSubscriptionBackend for DiscordBackend {
    fn cancellation(&self) -> Arc<dyn ChatSubscriptionCancellation> {
        Arc::new(Cancel(Arc::clone(&self.cancel)))
    }

    fn capabilities(&self) -> BackendCapabilities {
        Self::advertised()
    }

    fn subscribe(
        &mut self,
        request: &SubscribeRequest,
    ) -> Result<Box<dyn ChatSubscriptionDriver>, BackendFailure> {
        let configuration = request.backend_configuration().ok_or_else(|| {
            failure(
                "config_missing",
                "discord needs backend_configuration",
                false,
            )
        })?;
        let config = DiscordConfig::from_backend_configuration(configuration)
            .map_err(|problem| failure("config_invalid", problem, false))?;
        let channels = request
            .channel_ids()
            .iter()
            .map(|channel| {
                Snowflake::parse(channel.as_str()).ok_or_else(|| {
                    failure(
                        "config_invalid",
                        "channel ids must be Discord snowflakes",
                        false,
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let cursor = match request.resume_from() {
            Some(cursor) => parse_cursor(cursor.as_str())
                .ok_or_else(|| failure("cursor_invalid", "unreadable discord cursor", false))?,
            None => BTreeMap::new(),
        };
        let relay_channels: HashSet<String> = request
            .relay_channels()
            .iter()
            .map(|channel| channel.as_str().to_owned())
            .collect();
        for listen in &config.listen_channels {
            if !channels.contains(listen) {
                return Err(failure(
                    "config_invalid",
                    format!("listen channel {listen} is not a subscribed channel"),
                    false,
                ));
            }
            if relay_channels.contains(&listen.to_string()) {
                return Err(failure(
                    "config_invalid",
                    format!("listen channel {listen} is also a relay channel"),
                    false,
                ));
            }
        }
        let threads = crate::gateway::known_threads();
        let gateway = match &config.gateway {
            None => None,
            Some(options) => {
                let token = config
                    .token
                    .load()
                    .map_err(|problem| failure("transport_unavailable", problem, false))?;
                let state = Arc::clone(&self.cancel);
                let handle = crate::gateway::start(
                    crate::gateway::GatewaySettings {
                        url: options.url.clone(),
                        token,
                        bot: config.policy.own_bot,
                        channels: channels.iter().copied().collect(),
                        threads: Arc::clone(&threads),
                        state_dir: options.state_dir.clone(),
                        identify_budget: options.identify_budget,
                    },
                    Arc::new(move || state.ring()),
                )
                .map_err(|problem| failure("gateway_unavailable", problem, false))?;
                Some((handle, Duration::from_secs(options.sweep_seconds)))
            }
        };
        let rest = (self.factory)(&config)
            .map_err(|problem| failure("transport_unavailable", problem, false))?;
        let strings = |items: &[SenderId]| -> HashSet<String> {
            items.iter().map(|id| id.as_str().to_owned()).collect()
        };
        Ok(Box::new(DiscordDriver {
            rest,
            baselined: false,
            poll: Duration::from_secs(config.poll_seconds),
            heartbeat: Duration::from_secs(config.heartbeat_seconds),
            sweep: gateway.as_ref().map_or(Duration::MAX, |(_, sweep)| *sweep),
            gateway: gateway.map(|(handle, _)| handle),
            gateway_fatal_logged: false,
            threads,
            polled_at: None,
            poll_started_at: None,
            backoff_until: None,
            cursor_dirty: false,
            policy: config.policy,
            listen_channels: config.listen_channels.into_iter().collect(),
            channels,
            allowed: strings(request.allowed_senders()),
            relay_senders: strings(request.relay_senders()),
            relay_channels,
            needs_boundary: request.resume_from().is_none(),
            cursor,
            pending: VecDeque::new(),
            in_flight: None,
            sequence: 0,
            next_poll: None,
            last_item: Instant::now(),
            dedupe: DedupeSet::new(ROOT_MAP_CAPACITY),
            guilds: HashMap::new(),
            fresh_channels: HashSet::new(),
            roots: HashMap::new(),
            root_order: VecDeque::new(),
            cancel: Arc::clone(&self.cancel),
        }))
    }
}

/// Encode a cursor: `discord.v1;<channel>=<message>,...` in channel order.
#[must_use]
pub fn encode_cursor(cursor: &BTreeMap<Snowflake, Snowflake>) -> String {
    let parts: Vec<String> = cursor
        .iter()
        .map(|(channel, message)| format!("{channel}={message}"))
        .collect();
    format!("{CURSOR_PREFIX}{}", parts.join(","))
}

/// Decode [`encode_cursor`]'s form.
#[must_use]
pub fn parse_cursor(text: &str) -> Option<BTreeMap<Snowflake, Snowflake>> {
    let body = text.strip_prefix(CURSOR_PREFIX)?;
    let mut cursor = BTreeMap::new();
    if body.is_empty() {
        return Some(cursor);
    }
    for part in body.split(',') {
        let (channel, message) = part.split_once('=')?;
        cursor.insert(Snowflake::parse(channel)?, Snowflake::parse(message)?);
    }
    Some(cursor)
}

struct InFlight {
    delivery_id: String,
    cursor: BTreeMap<Snowflake, Snowflake>,
    dedupe_key: Option<String>,
}

/// One listed message waiting for its batch: the configured channel it belongs to, and
/// the native thread it sits in, when it sits in one. The message's own `channel_id` is
/// the physical channel Discord addresses it by (the thread, or the channel itself).
struct Queued {
    message: DiscordMessage,
    channel: Snowflake,
    thread: Option<Snowflake>,
}

/// What [`DiscordDriver::classify`] decided for one message.
struct Classified {
    event: CommittableEvent,
    dedupe_key: Option<String>,
}

impl Classified {
    fn checkpoint() -> Self {
        Self {
            event: CommittableEvent::Checkpoint,
            dedupe_key: None,
        }
    }
}

/// The most parent messages read back from Discord to find one reply's thread root.
pub const MAX_ROOT_HOPS: usize = 8;

/// The plain-text receipt `agent-teams relay-in` posts for a post it cannot parse.
const RELAY_PLAIN_RECEIPT: &str = "agent-teams receipt:";

/// The fence opener every relay block starts with (`agent-teams-envelope`, `-receipt`,
/// `-announce`).
const RELAY_FENCE_OPENER: &str = "```agent-teams-";

/// Whether a peer bot's post is relay traffic for `agent-teams relay-in`: a line of it opens an
/// `agent-teams-` fence, or it is the relay's plain-text receipt. Discord stores text
/// byte-for-byte, so the fence info string survives and is the authority. A peer's ordinary
/// chat is not relay traffic, even when it mentions agent-teams or the channel's name, and
/// handing it over would quarantine each such post as unparseable.
#[must_use]
pub fn is_relay_post(content: &str) -> bool {
    content.trim_start().starts_with(RELAY_PLAIN_RECEIPT)
        || content
            .lines()
            .any(|line| line.trim_start().starts_with(RELAY_FENCE_OPENER))
}

/// The least time between two poll starts, however often the doorbell rings.
///
/// The doorbell rings unfiltered (every create, update and thread event in a
/// subscribed channel, whoever wrote it), so without a floor busy traffic is
/// back-to-back full polls. One second is not `poll_seconds` (2-60): that would
/// give the doorbell nothing over plain polling. A ring after a quiet spell finds
/// the last poll long past and still polls at once, a burst coalesces to at most
/// one poll a second, and a post landing just after a poll started waits under a
/// second for the next. The transport's bucket pauses and a failure backoff can
/// each delay a poll further; this only floors the starts.
const MIN_POLL_SPACING: Duration = Duration::from_secs(1);

/// When to poll again after a failed poll, or `None` when the failure is not retryable.
#[must_use]
pub fn poll_backoff(error: &RestError, poll: Duration) -> Option<Duration> {
    if !error.retryable {
        return None;
    }
    Some(match error.retry_after {
        Some(wait) if error.code == "rate_limited" => wait.max(poll),
        _ => poll.max(Duration::from_secs(30)),
    })
}

/// Merge one REST active-thread listing into the doorbell's known threads.
///
/// Every listed id is added. Only a complete listing removes ids, and only ids
/// in `before` (the set known before that listing began) that it no longer
/// lists: a thread the gateway learned while the listing was in flight is not
/// in `before`, so an already-stale listing cannot drop it. An incomplete
/// listing removes nothing, because an absent thread may sit in a guild that
/// did not list. A concurrent thread kept this way leaves on the next complete
/// listing if it is still absent, so the set stays bounded.
fn seed_known_threads(
    threads: &crate::gateway::KnownThreads,
    before: &HashSet<Snowflake>,
    listed: &HashSet<Snowflake>,
    complete: bool,
) {
    let mut known = threads
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    known.extend(listed.iter().copied());
    if complete {
        known.retain(|id| listed.contains(id) || !before.contains(id));
    }
}

struct DiscordDriver {
    rest: Box<dyn DiscordRest>,
    /// The doorbell; dropped (closing its connection resumably) with the driver.
    gateway: Option<crate::gateway::GatewayHandle>,
    gateway_fatal_logged: bool,
    /// Native thread ids shared with the doorbell, seeded by each REST thread listing.
    threads: crate::gateway::KnownThreads,
    /// When the last successful poll started, for the gateway-drop fallback.
    polled_at: Option<Instant>,
    /// When the last poll started, successful or not: the [`MIN_POLL_SPACING`] floor.
    /// The initial baseline is not a poll, so the first poll follows it at once.
    poll_started_at: Option<Instant>,
    /// A failed baseline's or poll's backoff deadline, kept apart from `next_poll`
    /// so a doorbell ring pulling `next_poll` to now cannot shorten it. Cleared by
    /// the next success.
    backoff_until: Option<Instant>,
    /// The in-memory cursor differs from the last emitted batch's: a baseline or
    /// poll baselined or pruned a thread (or a baseline partly failed) and no batch
    /// has carried the change yet.
    cursor_dirty: bool,
    /// Sweep interval while the gateway is connected.
    sweep: Duration,
    baselined: bool,
    policy: AddressingPolicy,
    channels: Vec<Snowflake>,
    listen_channels: HashSet<Snowflake>,
    allowed: HashSet<String>,
    relay_senders: HashSet<String>,
    relay_channels: HashSet<String>,
    needs_boundary: bool,
    /// The held position per physical channel: each configured channel, and each native
    /// thread read so far. Thread entries leave with their thread when it archives, so
    /// the durable cursor stays bounded by the channels and their active threads.
    cursor: BTreeMap<Snowflake, Snowflake>,
    /// Each configured channel's guild, learned from one channel read; `None` is a
    /// settled answer (a direct-message channel, or one Discord would not describe).
    /// A channel absent here has not been learned yet, or its read failed retryably.
    guilds: HashMap<Snowflake, Option<Snowflake>>,
    /// Channels baselined by this subscription, until their threads have been listed
    /// once: their threads start at their newest message too, never replayed.
    fresh_channels: HashSet<Snowflake>,
    pending: VecDeque<Queued>,
    in_flight: Option<InFlight>,
    sequence: u64,
    poll: Duration,
    heartbeat: Duration,
    next_poll: Option<Instant>,
    last_item: Instant,
    dedupe: DedupeSet,
    roots: HashMap<Snowflake, Snowflake>,
    root_order: VecDeque<Snowflake>,
    cancel: Arc<CancelState>,
}

impl DiscordDriver {
    fn next_sequence(&mut self) -> Result<EventSequence, BackendFailure> {
        self.sequence += 1;
        EventSequence::new(self.sequence)
            .map_err(|error| failure("sequence_invalid", error.to_string(), false))
    }

    fn batch(
        &mut self,
        cursor: BTreeMap<Snowflake, Snowflake>,
        classified: Classified,
    ) -> Result<SubscriptionItem, BackendFailure> {
        let Classified { event, dedupe_key } = classified;
        let sequence = self.next_sequence()?;
        let delivery_id = format!("discord-delivery-{}", sequence.get());
        let invalid = |error: chat_subscription::ValidationError| {
            failure("batch_invalid", error.to_string(), false)
        };
        let batch = DeliveryBatch::new(
            sequence,
            ProviderCursor::new(encode_cursor(&cursor)).map_err(invalid)?,
            DeliveryId::new(delivery_id.clone()).map_err(invalid)?,
            vec![event],
        )
        .map_err(invalid)?;
        // Every batch's cursor is the current cursor, plus its own message when it
        // has one, so any batch carries a pending baseline or prune with it.
        self.cursor_dirty = false;
        self.in_flight = Some(InFlight {
            delivery_id,
            cursor,
            dedupe_key,
        });
        self.last_item = Instant::now();
        Ok(SubscriptionItem::Batch(batch))
    }

    /// The poll interval: the slow sweep while the gateway doorbell is connected, otherwise
    /// `poll_seconds`.
    fn interval(&self) -> Duration {
        match &self.gateway {
            Some(gateway) if gateway.status().connected() => self.sweep,
            _ => self.poll,
        }
    }

    /// When the next baseline or poll may start: the scheduled time, pulled in
    /// when the gateway drops mid-sweep and floored, whatever scheduled it, by
    /// [`MIN_POLL_SPACING`] since the last poll start and by any failure backoff.
    /// A ring only moves `next_poll` to now, so this gate is what a ring cannot
    /// defeat, and waiting on it (never on `next_poll` alone) is what keeps a
    /// floored schedule from busy-looping.
    fn next_poll_deadline(&self, now: Instant) -> Instant {
        let mut at = self.next_poll.unwrap_or(now);
        if let Some(polled) = self.polled_at {
            // The gateway dropping mid-sweep falls back to `poll_seconds` at once.
            at = at.min(polled + self.interval());
        }
        if let Some(started) = self.poll_started_at {
            at = at.max(started + MIN_POLL_SPACING);
        }
        if let Some(backoff) = self.backoff_until {
            at = at.max(backoff);
        }
        at
    }

    fn cancelled(&self) -> bool {
        *self
            .cancel
            .cancelled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn wait_until(&self, deadline: Instant) {
        let guard = self
            .cancel
            .cancelled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let timeout = deadline.saturating_duration_since(Instant::now());
        if !*guard && !timeout.is_zero() && !self.cancel.rung.load(Ordering::SeqCst) {
            drop(
                self.cancel
                    .changed
                    .wait_timeout(guard, timeout)
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
        }
    }

    /// Record a newly listed channel's current newest message as its starting point.
    fn baseline(&mut self) -> Result<bool, RestError> {
        let mut changed = false;
        for channel in self.channels.clone() {
            if self.cursor.contains_key(&channel) {
                continue;
            }
            self.fresh_channels.insert(channel);
            if let Some(newest) = self.rest.list_messages(channel, None, 1)?.last() {
                self.cursor.insert(channel, newest.id);
                changed = true;
            }
        }
        Ok(changed)
    }

    /// Queue one listed message unless the dedupe set or the queue already holds it.
    fn queue(&mut self, message: DiscordMessage, channel: Snowflake, thread: Option<Snowflake>) {
        let key = crate::admission::dedupe_key(channel, message.id, &self.policy.host);
        if !self.dedupe.contains(&key)
            && !self
                .pending
                .iter()
                .any(|queued| queued.message.id == message.id)
        {
            self.pending.push_back(Queued {
                message,
                channel,
                thread,
            });
        }
    }

    fn poll_channels(&mut self) -> Result<(), RestError> {
        for channel in self.channels.clone() {
            let after = self.cursor.get(&channel).copied();
            let mut listed = self.rest.list_messages(channel, after, PAGE)?;
            listed.sort_by_key(|message| message.id);
            for message in listed {
                if message.channel_id != channel || after.is_some_and(|after| message.id <= after) {
                    continue;
                }
                self.queue(message, channel, None);
            }
        }
        self.poll_threads()
    }

    /// The native threads of the configured channels, after the channels themselves, so
    /// a root and a reply inside its new thread in one poll arrive root-first.
    ///
    /// Each channel's guild is learned from one channel read when the subscription
    /// starts (a retryable failure leaves it to learn on a later poll); a channel with
    /// no guild to learn is never listed for threads, and its reply chains are exactly
    /// as they were. Each poll lists active threads once per guild, keeps only the
    /// configured channels' threads, and reads messages only from a thread whose
    /// latest message has moved past what is already held for it — its own cursor
    /// entry, or, for a thread never read, its channel's held position, so a thread
    /// opened since the last poll is read from that position and old thread history
    /// before it is not replayed; a channel this subscription baselined has its
    /// threads baselined at their newest message on the first listing, as the channel
    /// was. An unchanged thread costs no read. A thread that is
    /// archived leaves the active set: it stops being read and its cursor entry goes
    /// with it, once every guild listed cleanly, so the durable cursor is bounded by
    /// the channels and their active threads. (A thread unarchived later is read again
    /// from its channel's position; the bridge's request and relay ledgers absorb any
    /// replay, as they absorb a crash's.) With a gateway, all listed threads seed the
    /// doorbell before any thread is read (see [`seed_known_threads`]), so a failing
    /// read cannot leave a later thread unlearned; without one, nothing is seeded. A
    /// non-retryable thread failure is logged and that thread or guild skipped for this
    /// poll, never fatal to the channels; a retryable one backs the poll off like a
    /// channel failure, with what was already queued still delivered.
    fn poll_threads(&mut self) -> Result<(), RestError> {
        // Known before this listing's first REST call, guild learning included, so a
        // thread the gateway learns meanwhile survives a complete listing that does
        // not name it yet. `None` without a gateway: no doorbell, no seeding.
        let known_before = self.gateway.is_some().then(|| {
            self.threads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        });
        for channel in self.channels.clone() {
            if self.guilds.contains_key(&channel) {
                continue;
            }
            match self.rest.get_channel(channel) {
                Ok(info) => {
                    self.guilds.insert(channel, info.guild_id);
                }
                Err(error) if error.retryable => {
                    eprintln!(
                        "agentctl-discord-plugin: guild of {channel} not learned yet: {error}"
                    );
                }
                Err(error) => {
                    eprintln!(
                        "agentctl-discord-plugin: no guild for {channel}, its threads are not read: {error}"
                    );
                    self.guilds.insert(channel, None);
                }
            }
        }
        let guilds: BTreeSet<Snowflake> = self.guilds.values().copied().flatten().collect();
        let mut complete = self
            .channels
            .iter()
            .all(|channel| self.guilds.contains_key(channel));
        let mut active = Vec::new();
        let mut listed_guilds = HashSet::new();
        for guild in guilds {
            match self.rest.list_active_threads(guild) {
                Ok(threads) => {
                    listed_guilds.insert(guild);
                    for thread in threads {
                        let Some(parent) = thread.parent_id else {
                            continue;
                        };
                        if self.guilds.get(&parent) == Some(&Some(guild)) {
                            active.push((parent, thread));
                        }
                    }
                }
                Err(error) if error.retryable => {
                    // The guilds that did list still seed the doorbell (incomplete,
                    // so nothing is removed) before the poll backs off.
                    if let Some(before) = &known_before {
                        let listed = active.iter().map(|(_, thread)| thread.id).collect();
                        seed_known_threads(&self.threads, before, &listed, false);
                    }
                    return Err(error);
                }
                Err(error) => {
                    eprintln!(
                        "agentctl-discord-plugin: active threads of guild {guild} not listed: {error}"
                    );
                    complete = false;
                }
            }
        }
        active.sort_by_key(|(parent, thread)| (*parent, thread.id));
        let listed: HashSet<Snowflake> = active.iter().map(|(_, thread)| thread.id).collect();
        // Seed every listed thread before any read or skip: an empty or unchanged
        // thread's next post must ring, a resumed restart learns existing threads
        // here, and a retryable read failure below cannot leave a later thread
        // unlearned until the next sweep.
        if let Some(before) = &known_before {
            seed_known_threads(&self.threads, before, &listed, complete);
        }
        if complete {
            let held: HashSet<Snowflake> = self
                .channels
                .iter()
                .copied()
                .chain(listed.iter().copied())
                .collect();
            self.cursor.retain(|physical, _| held.contains(physical));
        }
        for (parent, thread) in active {
            let Some(last) = thread.last_message_id else {
                continue;
            };
            if !self.cursor.contains_key(&thread.id) && self.fresh_channels.contains(&parent) {
                self.cursor.insert(thread.id, last);
                continue;
            }
            let floor = self
                .cursor
                .get(&thread.id)
                .or_else(|| self.cursor.get(&parent))
                .copied();
            let Some(floor) = floor else {
                // No held position anywhere: the thread starts at its newest message,
                // as a fresh channel's baseline starts at its own.
                self.cursor.insert(thread.id, last);
                continue;
            };
            if last <= floor {
                continue;
            }
            let mut listed = match self.rest.list_messages(thread.id, Some(floor), PAGE) {
                Ok(listed) => listed,
                Err(error) if error.retryable => return Err(error),
                Err(error) => {
                    eprintln!(
                        "agentctl-discord-plugin: thread {} of {parent} not read: {error}",
                        thread.id
                    );
                    continue;
                }
            };
            listed.sort_by_key(|message| message.id);
            for message in listed {
                if message.channel_id != thread.id || message.id <= floor {
                    continue;
                }
                self.queue(message, parent, Some(thread.id));
            }
        }
        // A fresh channel stays fresh only until its guild has listed cleanly once.
        self.fresh_channels
            .retain(|channel| match self.guilds.get(channel) {
                Some(Some(guild)) => !listed_guilds.contains(guild),
                Some(None) => false,
                None => true,
            });
        Ok(())
    }

    /// The root of the reply chain `parent` belongs to, and whether it is settled: from memory
    /// when known, else read back from Discord (at most [`MAX_ROOT_HOPS`] messages). A deleted
    /// message (404) or the hop limit ends the walk with a settled answer, the same every time.
    /// Any other read failure ends it at the last message reached, unsettled: that guess is used
    /// for this one post but never remembered, so the next reply retries the walk.
    fn resolve_root(&mut self, channel: Snowflake, parent: Snowflake) -> (Snowflake, bool) {
        let mut current = parent;
        for _ in 0..MAX_ROOT_HOPS {
            if let Some(root) = self.roots.get(&current) {
                return (*root, true);
            }
            match self.rest.get_message(channel, current) {
                Ok(found) => match found.reply_to {
                    Some(next) => current = next,
                    None => return (current, true),
                },
                Err(error) if error.code == "not_found" => return (current, true),
                Err(error) => {
                    eprintln!(
                        "agentctl-discord-plugin: thread root of {} not resolved past {current}: {error}",
                        ids::message_resource(channel, parent)
                    );
                    return (current, false);
                }
            }
        }
        (current, true)
    }

    fn thread_root(&mut self, message: &DiscordMessage) -> Snowflake {
        let (root, settled) = match message.reply_to {
            None => (message.id, true),
            Some(parent) => self.resolve_root(message.channel_id, parent),
        };
        if !settled {
            return root;
        }
        if self.root_order.len() == ROOT_MAP_CAPACITY {
            if let Some(old) = self.root_order.pop_front() {
                self.roots.remove(&old);
            }
        }
        self.roots.insert(message.id, root);
        self.root_order.push_back(message.id);
        root
    }

    fn rejection(queued: &Queued, reason: RejectionReason) -> Classified {
        let message = &queued.message;
        match (
            // The configured channel is the authority; the message identifier names
            // the thread it physically sits in, where its reaction must go.
            ChannelId::new(queued.channel.to_string()),
            MessageId::new(ids::message_resource(message.channel_id, message.id)),
            SenderId::new(message.author_id.to_string()),
        ) {
            (Ok(channel), Ok(id), Ok(sender)) => Classified {
                event: CommittableEvent::message_rejected(RejectedMessage::new(
                    channel, id, sender, reason,
                )),
                dedupe_key: None,
            },
            _ => Classified::checkpoint(),
        }
    }

    /// The single event for one listed message, and its dedupe key when it is admitted.
    /// Admission, addressing and relay classification are the configured channel's,
    /// unchanged, whether the message sits in the channel or in a native thread of it:
    /// a message inside a native thread belongs to the same bridge thread as replies
    /// chained to the same root, because a thread opened from a root carries the
    /// root's id.
    fn classify(&mut self, queued: &Queued) -> Classified {
        let message = &queued.message;
        if !message.is_user_message() {
            // Joins, pins, thread notices, unparsable messages and other system messages are
            // never requests.
            return Classified::checkpoint();
        }
        let post = Post {
            author: message.author_id,
            // A webhook or system post is never a person, whatever its author fields say. A bot
            // the bridge lists in `allowed_senders` (another host's coordinator bot that talks
            // in prose, an owner's voice-relay bot) is classified like a person: it must still
            // address this bot outside a listen channel, and the bridge admits it by id.
            author_is_bot: (message.author_is_bot || message.webhook || message.author_is_system)
                && !self.allowed.contains(&message.author_id.to_string()),
            content: &message.content,
        };
        let listening = self.listen_channels.contains(&queued.channel);
        let verdict = if listening {
            self.policy.classify_listening(&post)
        } else {
            self.policy.classify(&post)
        };
        let author = message.author_id.to_string();
        let channel = queued.channel.to_string();
        let (origin, target, text) = match verdict {
            Verdict::Ignore(_) => return Classified::checkpoint(),
            Verdict::Reject(reason) => {
                let typed = if self.allowed.contains(&author) {
                    RejectionReason::TargetRefused
                } else {
                    // Authorization comes first: a stranger learns nothing about targets.
                    RejectionReason::SenderNotAllowed
                };
                eprintln!(
                    "agentctl-discord-plugin: refused {} as {}: {reason:?}",
                    ids::message_resource(message.channel_id, message.id),
                    typed.as_str()
                );
                return Self::rejection(queued, typed);
            }
            Verdict::Relay { peer_team } => {
                if !self.relay_senders.contains(&author)
                    || !self.relay_channels.contains(&channel)
                    || !is_relay_post(&message.content)
                {
                    return Classified::checkpoint();
                }
                (
                    Origin::PeerBot {
                        bot: message.author_id,
                        team: peer_team,
                    },
                    None,
                    message.content.clone(),
                )
            }
            Verdict::Deliver(addressed) => {
                if !self.allowed.contains(&author) {
                    if addressed.via == AddressedVia::Listen {
                        // Unaddressed chatter in a listen channel from a sender the bridge would
                        // refuse: logged, not marked. A rejection reaction on every such post
                        // would spam the channel; one that addresses this bot is still refused.
                        eprintln!(
                            "agentctl-discord-plugin: listen channel post {} from {author} not admitted: sender not allowed",
                            ids::message_resource(message.channel_id, message.id)
                        );
                        return Classified::checkpoint();
                    }
                    return Self::rejection(queued, RejectionReason::SenderNotAllowed);
                }
                let text = match &addressed.target {
                    Target::Bridge => addressed.request.clone(),
                    Target::Agent { name } => format!("!@{name} {}", addressed.request),
                };
                (
                    Origin::Owner {
                        user: message.author_id,
                    },
                    Some(addressed.target),
                    text,
                )
            }
        };
        let admission = Admission {
            origin,
            host: self.policy.host.clone(),
            target,
            channel: queued.channel,
            message: message.id,
        };
        let key = admission.dedupe_key();
        let root = match queued.thread {
            Some(thread) => thread,
            None => self.thread_root(message),
        };
        let built = (|| -> Result<InboundMessage, String> {
            let inbound = InboundMessage::new(
                ChannelId::new(channel).map_err(|e| e.to_string())?,
                MessageId::new(ids::message_resource(message.channel_id, message.id))
                    .map_err(|e| e.to_string())?,
                ThreadId::new(ids::thread_resource(queued.channel, root))
                    .map_err(|e| e.to_string())?,
                SenderId::new(author).map_err(|e| e.to_string())?,
                text,
                message.timestamp.clone(),
                // A thread's starter is its root, not a reply; everything else in a
                // native thread replies in that thread, mentioned reply or not.
                queued.thread.is_some_and(|thread| thread != message.id)
                    || message.reply_to.is_some(),
            )
            .map_err(|e| e.to_string())?;
            Ok(inbound.with_provider_payload(admission.to_payload()?))
        })();
        match built {
            Ok(inbound) => Classified {
                event: CommittableEvent::message_created(inbound),
                dedupe_key: Some(key),
            },
            Err(problem) => {
                eprintln!(
                    "agentctl-discord-plugin: skipped {}: {problem}",
                    ids::message_resource(message.channel_id, message.id)
                );
                Classified::checkpoint()
            }
        }
    }
}

impl ChatSubscriptionDriver for DiscordDriver {
    fn cancellation(&self) -> Arc<dyn ChatSubscriptionCancellation> {
        Arc::new(Cancel(Arc::clone(&self.cancel)))
    }

    fn next_item(&mut self) -> Result<Option<SubscriptionItem>, BackendFailure> {
        if self.in_flight.is_some() {
            return Err(failure(
                "outstanding_delivery",
                "next item requested before the previous batch was acknowledged",
                false,
            ));
        }
        loop {
            if self.cancelled() {
                return Err(failure("cancelled", "discord subscription cancelled", true));
            }
            // A ring asks for a poll now, in the baseline as after it (an unconsumed
            // ring would also spin the baseline's wait); `next_poll_deadline` floors
            // the ask by the poll spacing and any backoff.
            if self.cancel.rung.swap(false, Ordering::SeqCst) {
                self.next_poll = Some(Instant::now());
            }
            let now = Instant::now();
            if !self.baselined && now >= self.next_poll_deadline(now) {
                let before = self.cursor.clone();
                let baseline = self.baseline();
                self.cursor_dirty |= self.cursor != before;
                match baseline {
                    Ok(changed) => {
                        self.baselined = true;
                        self.backoff_until = None;
                        self.next_poll = Some(Instant::now());
                        // `cursor_dirty` adds an earlier attempt's partial baseline,
                        // whose own `changed` was lost with its error.
                        if changed || self.cursor_dirty || self.needs_boundary {
                            self.needs_boundary = false;
                            let cursor = self.cursor.clone();
                            return self.batch(cursor, Classified::checkpoint()).map(Some);
                        }
                    }
                    Err(error) => match poll_backoff(&error, self.poll) {
                        // Heartbeats continue while the baseline waits.
                        Some(wait) => {
                            eprintln!(
                                "agentctl-discord-plugin: baseline failed, retrying in {} ms: {error}",
                                wait.as_millis()
                            );
                            let until = Instant::now() + wait;
                            self.backoff_until = Some(until);
                            self.next_poll = Some(until);
                        }
                        None => return Err(rest_failure(error)),
                    },
                }
            }
            if !self.baselined {
                let now = Instant::now();
                let heartbeat_due = self.last_item + self.heartbeat;
                if now >= heartbeat_due {
                    let sequence = self.next_sequence()?;
                    self.last_item = now;
                    return Ok(Some(SubscriptionItem::Heartbeat(Heartbeat::new(sequence))));
                }
                self.wait_until(self.next_poll_deadline(now).min(heartbeat_due));
                continue;
            }
            if let Some(gateway) = &self.gateway {
                match gateway.status().fatal() {
                    Some((FatalKind::Configuration, why)) => {
                        return Err(failure("gateway_refused", why, false));
                    }
                    Some((FatalKind::Budget, why)) if !self.gateway_fatal_logged => {
                        eprintln!("agentctl-discord-plugin: polling without the gateway: {why}");
                        self.gateway_fatal_logged = true;
                    }
                    _ => {}
                }
            }
            if let Some(queued) = self.pending.pop_front() {
                let mut cursor = self.cursor.clone();
                cursor.insert(queued.message.channel_id, queued.message.id);
                let classified = self.classify(&queued);
                return self.batch(cursor, classified).map(Some);
            }
            if self.cursor_dirty {
                // A poll baselined or pruned a thread and queued nothing (or failed
                // part-way, queueing nothing): no message batch will carry the
                // change, so checkpoint it now rather than let a restart replay
                // pre-subscription thread posts or resurrect a pruned entry. An
                // unchanged poll sets no flag, so sweeps do not checkpoint-spam.
                let cursor = self.cursor.clone();
                return self.batch(cursor, Classified::checkpoint()).map(Some);
            }
            let now = Instant::now();
            let next_poll = self.next_poll_deadline(now);
            if now >= next_poll {
                self.polled_at = None;
                self.poll_started_at = Some(now);
                let before = self.cursor.clone();
                let polled = self.poll_channels();
                self.cursor_dirty |= self.cursor != before;
                match polled {
                    Ok(()) => {
                        self.polled_at = Some(now);
                        self.backoff_until = None;
                        self.next_poll = Some(now + self.interval());
                    }
                    Err(error) => match poll_backoff(&error, self.poll) {
                        Some(wait) => {
                            eprintln!(
                                "agentctl-discord-plugin: poll failed, next poll in {} ms: {error}",
                                wait.as_millis()
                            );
                            // From the failure, not the poll start: a 429's
                            // `retry_after` runs from Discord's answer, which a
                            // long poll may reach well after it started.
                            let until = Instant::now() + wait;
                            self.backoff_until = Some(until);
                            self.next_poll = Some(until);
                        }
                        None => return Err(rest_failure(error)),
                    },
                }
                continue;
            }
            let heartbeat_due = self.last_item + self.heartbeat;
            if now >= heartbeat_due {
                let sequence = self.next_sequence()?;
                self.last_item = now;
                return Ok(Some(SubscriptionItem::Heartbeat(Heartbeat::new(sequence))));
            }
            self.wait_until(next_poll.min(heartbeat_due));
        }
    }

    fn acknowledge(&mut self, delivery_id: &DeliveryId) -> Result<(), BackendFailure> {
        match self.in_flight.take() {
            Some(in_flight) if in_flight.delivery_id == delivery_id.as_str() => {
                self.cursor = in_flight.cursor;
                if let Some(key) = in_flight.dedupe_key {
                    self.dedupe.insert(key);
                }
                Ok(())
            }
            other => {
                self.in_flight = other;
                Err(failure(
                    "unknown_delivery",
                    "acknowledgement names no outstanding batch",
                    false,
                ))
            }
        }
    }
}

fn rest_failure(error: RestError) -> BackendFailure {
    failure(&error.code, error.detail, error.retryable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::FakeRest;

    #[test]
    fn cursor_round_trips() {
        let cursor = BTreeMap::from([
            (Snowflake::from_u64(1), Snowflake::from_u64(10)),
            (Snowflake::from_u64(2), Snowflake::from_u64(20)),
        ]);
        let text = encode_cursor(&cursor);
        assert_eq!(text, "discord.v1;1=10,2=20");
        assert_eq!(parse_cursor(&text), Some(cursor));
        assert_eq!(parse_cursor("discord.v1;"), Some(BTreeMap::new()));
        assert_eq!(parse_cursor("slack;1=2"), None);
    }

    #[test]
    fn config_requires_schema_and_rejects_unknown_keys() {
        let data = serde_json::json!({"bot_user_id": "5", "host": "h", "extra": 1});
        let configuration =
            BackendConfiguration::new(CONFIG_SCHEMA, data.as_object().cloned().expect("object"))
                .expect("configuration");
        assert!(DiscordConfig::from_backend_configuration(&configuration)
            .expect_err("unknown key")
            .contains("extra"));
        let data = serde_json::json!({"bot_user_id": "5", "host": "h",
            "token_file": "/x/.env", "peer_bots": {"6": "fleet@b"}});
        let configuration =
            BackendConfiguration::new(CONFIG_SCHEMA, data.as_object().cloned().expect("object"))
                .expect("configuration");
        let config = DiscordConfig::from_backend_configuration(&configuration).expect("valid");
        assert_eq!(
            config.token,
            TokenSource::DotEnv {
                path: PathBuf::from("/x/.env"),
                key: "DISCORD_BOT_TOKEN".to_owned()
            }
        );
        assert_eq!(config.poll_seconds, 5);
        let _unused: Option<FakeRest> = None;
    }

    #[test]
    fn rate_limits_set_the_next_poll() {
        let poll = Duration::from_secs(5);
        let mut limited = RestError::from_status(429, r#"{"retry_after": 12.5}"#);
        assert_eq!(
            poll_backoff(&limited, poll),
            Some(Duration::from_millis(12_500)),
            "a 429 waits exactly its retry_after"
        );
        limited.retry_after = Some(Duration::from_millis(100));
        assert_eq!(
            poll_backoff(&limited, poll),
            Some(poll),
            "never sooner than the poll interval"
        );
        assert_eq!(
            poll_backoff(&RestError::from_status(502, ""), poll),
            Some(Duration::from_secs(30))
        );
        assert_eq!(poll_backoff(&RestError::from_status(403, ""), poll), None);
    }

    #[test]
    fn only_relay_shaped_peer_posts_go_to_relay_in() {
        assert!(is_relay_post("hi\n```agent-teams-envelope\n{}\n```"));
        assert!(is_relay_post("```agent-teams-receipt\n{}\n```"));
        assert!(
            !is_relay_post("see #agent-teams-relay for the agent-teams-envelope format"),
            "naming the channel or a fence in prose is not relay traffic"
        );
        assert!(is_relay_post(
            "agent-teams receipt: not-recorded (unparseable relay post)"
        ));
        assert!(!is_relay_post(
            "Bound to lane-a. Messages in this thread go to it."
        ));
        assert!(!is_relay_post("ACK lead-host/coordinator: received"));
    }

    #[test]
    fn a_complete_thread_listing_drops_only_previously_known_absent_threads() {
        let ids = |values: &[u64]| values.iter().copied().map(Snowflake::from_u64).collect();
        let threads = crate::gateway::known_threads();
        // 1 is stale, 2 stays active; 3 is gateway-learned during the listing.
        *threads.lock().expect("threads") = ids(&[1, 2, 3]);
        seed_known_threads(&threads, &ids(&[1, 2]), &ids(&[2, 5]), true);
        assert_eq!(
            *threads.lock().expect("threads"),
            ids(&[2, 3, 5]),
            "complete: stale pre-listing id out, concurrent and listed ids kept"
        );
        // An incomplete listing adds what it saw and removes nothing.
        *threads.lock().expect("threads") = ids(&[1, 2, 3]);
        seed_known_threads(&threads, &ids(&[1, 2]), &ids(&[5]), false);
        assert_eq!(*threads.lock().expect("threads"), ids(&[1, 2, 3, 5]));
    }
}
