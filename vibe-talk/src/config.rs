//! Server configuration: a TOML file, with environment overrides on top.
//!
//! Nothing here is host-specific and nothing here has a default that would let the server start
//! with a guessable credential. Every secret is required, is read from file or environment, and is
//! wrapped in [`Secret`] so it cannot be printed by accident.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::model::{ChannelId, ChannelInfo};
use crate::store::Retention;

/// Environment variable naming the configuration file.
pub const ENV_CONFIG_PATH: &str = "VIBE_TALK_CONFIG";
/// Environment variable overriding the bind address.
pub const ENV_BIND: &str = "VIBE_TALK_BIND";
/// Environment variable carrying the Discord bot token.
pub const ENV_DISCORD_BOT_TOKEN: &str = "VIBE_TALK_DISCORD_BOT_TOKEN";
/// Environment variable overriding how often each channel is polled for inbound messages.
///
/// `0` turns live ingestion off, which is the default. See [`crate::live`].
pub const ENV_LIVE_POLL_SECONDS: &str = "VIBE_TALK_LIVE_POLL_SECONDS";
/// Environment variable carrying the read-scope API token.
pub const ENV_READ_TOKEN: &str = "VIBE_TALK_READ_TOKEN";
/// Environment variable carrying the write-scope API token.
pub const ENV_WRITE_TOKEN: &str = "VIBE_TALK_WRITE_TOKEN";
/// Environment variable carrying the dedicated live-adapter token.
pub const ENV_INGEST_TOKEN: &str = "VIBE_TALK_INGEST_TOKEN";
/// Environment variable carrying the voice-only token. `#553 voice-ws-relay-auth`.
pub const ENV_VOICE_TOKEN: &str = "VIBE_TALK_VOICE_TOKEN";
/// Environment variable carrying the read-only test credential. `#2060
/// vibe-talk-realistic-testing` Part B.
pub const ENV_TEST_TOKEN: &str = "VIBE_TALK_TEST_TOKEN";
/// Environment variable naming the test credential's kill file. `#2060` Part B.
pub const ENV_TEST_TOKEN_KILL_FILE: &str = "VIBE_TALK_TEST_TOKEN_KILL_FILE";
/// Environment variable selecting read-aloud: `elevenlabs` (default), `browser`, or `conversation`.
pub const ENV_READ_ALOUD_BACKEND: &str = "VIBE_TALK_READ_ALOUD_BACKEND";
/// Environment variable naming the file the Wit.ai app token is read from.
/// The token itself never travels in an environment variable or a config
/// value: a file path does, and the file is read at startup.
pub const ENV_WIT_TOKEN_FILE: &str = "VIBE_TALK_WIT_TOKEN_FILE";
/// Which Wit.ai voice reads a message aloud. Public: it names a catalogue voice.
pub const ENV_WIT_VOICE: &str = "VIBE_TALK_WIT_VOICE";
/// Environment variable overriding the Wit.ai API base, so a test or a proxy
/// can point elsewhere.
pub const ENV_WIT_API_BASE: &str = "VIBE_TALK_WIT_API_BASE";
/// Where the local speech sidecar listens, for `read_aloud.backend = "local"`.
/// Public: a loopback URL inside this machine, naming no credential.
pub const ENV_LOCAL_TTS_ENDPOINT: &str = "VIBE_TALK_LOCAL_TTS_ENDPOINT";
/// Which local voice reads a message aloud. Public: it names a model voice.
pub const ENV_LOCAL_TTS_VOICE: &str = "VIBE_TALK_LOCAL_TTS_VOICE";
/// Environment variable carrying the ElevenLabs API key.
pub const ENV_ELEVENLABS_API_KEY: &str = "VIBE_TALK_ELEVENLABS_API_KEY";
/// Environment variable carrying the ElevenLabs agent id.
pub const ENV_ELEVENLABS_AGENT_ID: &str = "VIBE_TALK_ELEVENLABS_AGENT_ID";
/// Which ElevenLabs voice reads a message aloud. Public: it identifies a catalogue voice.
pub const ENV_ELEVENLABS_VOICE_ID: &str = "VIBE_TALK_ELEVENLABS_VOICE_ID";
/// The reader's OWN Discord account, so their own messages are drawn as theirs.
pub const ENV_DISCORD_OWNER_USER_ID: &str = "VIBE_TALK_DISCORD_OWNER_USER_ID";
/// Environment variable overriding the ElevenLabs API base, so a test or a proxy can point
/// elsewhere.
pub const ENV_ELEVENLABS_API_BASE: &str = "VIBE_TALK_ELEVENLABS_API_BASE";
/// Environment variable overriding the channel list, as `id:label:rw` entries separated by commas.
pub const ENV_CHANNELS: &str = "VIBE_TALK_CHANNELS";
/// Environment variable overriding the externally reachable base URL.
pub const ENV_PUBLIC_BASE_URL: &str = "VIBE_TALK_PUBLIC_BASE_URL";
/// Environment variable overriding the operator's time zone, as an IANA name.
pub const ENV_TIMEZONE: &str = "VIBE_TALK_TIMEZONE";
/// Environment variable overriding `[server] app_name`, what the installed web app is called.
/// `#343 pwa-app-name`.
pub const ENV_APP_NAME: &str = "VIBE_TALK_APP_NAME";
/// Environment variable overriding `[server] short_name`, the installed app's label under its icon.
/// `#343 pwa-app-name`.
pub const ENV_APP_SHORT_NAME: &str = "VIBE_TALK_APP_SHORT_NAME";
/// Environment variable naming the SQLite file that holds durable state.
///
/// Unset means this server keeps nothing between restarts, and says so rather than pretending.
/// See [`crate::store`].
pub const ENV_STORAGE_PATH: &str = "VIBE_TALK_STORAGE_PATH";

/// Environment variable turning conversation replay on or off (`1`/`true`/`yes`/`on`).
pub const ENV_REPLAY_ENABLED: &str = "VIBE_TALK_REPLAY_ENABLED";
/// Environment variable capping the replayed transcript, in characters.
pub const ENV_REPLAY_MAX_CHARS: &str = "VIBE_TALK_REPLAY_MAX_CHARS";
/// Environment variable capping the replayed transcript, in turns.
pub const ENV_REPLAY_MAX_TURNS: &str = "VIBE_TALK_REPLAY_MAX_TURNS";
/// Environment variable choosing how the replay reaches the vendor.
pub const ENV_REPLAY_TRANSPORT: &str = "VIBE_TALK_REPLAY_TRANSPORT";

/// Environment variable turning the rewrite-for-speech pass on or off (`1`/`true`/`yes`/`on`,
/// or `0`/`false`/`no`/`off`).
///
/// An env override exists here and not for every other boolean because this is the switch an
/// operator reaches for while tuning a voice agent's prompt: it is the difference between two runs
/// of the same deployment, not a property of the deployment. See [`SpeakableConfig`].
pub const ENV_SPEAKABLE: &str = "VIBE_TALK_SPEAKABLE";

/// Environment variable overriding the model a summariser is asked for.
pub const ENV_SUMMARY_MODEL: &str = "VIBE_TALK_SUMMARY_MODEL";

/// Environment form of the DEPRECATED `summaries.backend` key.
///
/// Kept solely as a refusal seam. There is one summariser — see [`crate::summarize`] — so this
/// selects nothing; it exists so that a deployment still setting it is told, by name, rather than
/// having it silently ignored or reported as an unknown key.
pub const ENV_SUMMARY_BACKEND: &str = "VIBE_TALK_SUMMARY_BACKEND";

/// Shortest API token this server will accept.
///
/// These tokens are the ONLY thing between the public internet and a bot that can post to the
/// owner's channels, so a short one is refused at startup rather than warned about.
pub const MIN_TOKEN_LEN: usize = 24;

/// A string that must never reach a log line.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    /// Wrap a secret value.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Borrow the secret. Call sites should be few and obvious.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Constant-time-ish comparison against a presented credential.
    ///
    /// This compares every byte rather than returning early, so the reply latency does not leak
    /// how much of a guessed token was correct.
    #[must_use]
    pub fn matches(&self, presented: &str) -> bool {
        let expected = self.0.as_bytes();
        let got = presented.as_bytes();
        let mut diff = u8::from(expected.len() != got.len());
        for i in 0..expected.len().max(got.len()) {
            let a = expected.get(i).copied().unwrap_or(0);
            let b = got.get(i).copied().unwrap_or(0);
            diff |= a ^ b;
        }
        diff == 0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// Everything the server needs to run.
#[derive(Debug)]
pub struct Config {
    /// Address to bind the HTTP listener to.
    pub bind: SocketAddr,
    /// Externally reachable base URL, when the deployment knows it: `[server] public_base_url`,
    /// or `public_url`, or `VIBE_TALK_PUBLIC_BASE_URL`. `vibe-talk pair-link` builds its link on it.
    pub public_base_url: Option<String>,
    /// The zone every message timestamp is rendered into before anything speaks it.
    ///
    /// Configured, never hard-coded, and validated at load: a name the bundled database does not
    /// know stops the server rather than quietly becoming UTC. See [`crate::clock`].
    pub timezone: crate::clock::Zone,
    /// What this deployment's installed web app is called: the install manifest's `name`, the
    /// page's title and its sign-in heading. `[server] app_name`, default [`DEFAULT_APP_NAME`].
    /// `#343 pwa-app-name`.
    ///
    /// Two deployments installed on one phone are two apps already — each origin is its own — but
    /// with one name between them they cannot be told apart in a launcher or an app switcher.
    pub app_name: String,
    /// The installed app's label under its icon: the manifest's `short_name` and the page's
    /// `apple-mobile-web-app-title`. `[server] short_name`, default [`Config::app_name`].
    pub app_short_name: String,
    /// Read limits shared by every chat provider.
    pub chat: ChatLimits,
    /// Every configured chat provider, in configuration order.
    ///
    /// The legacy `[discord]` section, when present, is the first entry under the key
    /// [`LEGACY_DISCORD_PROVIDER_KEY`]; each `[[providers]]` entry follows it. A deployment always
    /// has at least one, and every configured channel names exactly one of them.
    pub providers: Vec<ProviderConfig>,
    /// Whether and how an earlier transcript is replayed into a new call.
    pub replay: ReplayConfig,
    /// API credentials for callers (the voice agent, and the web app).
    pub auth: AuthConfig,
    /// Optional authenticated adapter-to-server live-event and change-hint input.
    pub ingest: IngestConfig,
    /// Channels this server will read.
    pub channels: Vec<ChannelInfo>,
    /// Read-aloud backend, independent of conversational voice mode.
    pub read_aloud: ReadAloudConfig,
    /// Whether message bodies are rewritten for speech before anything says them.
    pub speakable: SpeakableConfig,
    /// How message bodies are drawn: `[render]`. `markdown-tables-render`.
    pub render: RenderConfig,
    /// Who the owner is. `#438 voice-owner-identity`.
    pub owner: OwnerConfig,
    /// ElevenLabs wiring, when configured.
    pub elevenlabs: ElevenLabsConfig,
    /// Wit.ai wiring, when configured. `#552 wit-tts-provider`.
    pub wit: WitConfig,
    /// Local-sidecar wiring, when configured. `#561 local-tts-provider`.
    pub local_tts: LocalTtsConfig,
    /// Provider used for live conversational voice sessions.
    pub conversation: ConversationConfig,
    /// Durable state: where it lives, and how much of it is kept.
    pub storage: StorageConfig,
    /// Summarisation policy. Every field that changes what a summary says is part of the cache
    /// key; see [`crate::summarize::policy_version`].
    pub summaries: SummariesConfig,
    /// The `[message_cache]` table, read and checked, or its defaults when the table is
    /// absent: the cache is always on (`#2846 serve-off-upstream-first`). See
    /// [`crate::cache::lifecycle`].
    pub message_cache: MessageCacheConfig,
    /// The `[documents]` table. `#628 documents-index-server`.
    pub documents: DocumentsConfig,
}

/// `[documents]`: the linked-document index and its fetchers. `#628 documents-index-server`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentsConfig {
    /// File holding the least-privilege GitHub token, when private repos are fetched.
    pub github_token_file: Option<PathBuf>,
    /// Token files keyed by lowercase GitHub repository owner.
    pub github_token_files: BTreeMap<String, PathBuf>,
    /// Repository requests allowed when set. An empty set disables GitHub fetches.
    pub github_allowed_repositories: Option<BTreeSet<String>>,
    /// Command printing the GitHub token on stdout (an alternative to the file).
    pub github_token_command: Vec<String>,
    /// Fallback helper programs tried in order when the configured helper
    /// path does not exist (`#1998 vibe-talk-github-helper-health-fallback`).
    /// `None` uses the known installs; `Some` of an empty list turns
    /// fallbacks off.
    pub github_token_helper_fallbacks: Option<Vec<PathBuf>>,
    /// Fallback helper paths never used, however they answer (`#1998`).
    pub github_token_helper_denylist: Vec<String>,
    /// Raw-content base for GitHub fetches (a fake in tests).
    pub github_raw_base: Option<String>,
    /// HTTPS proxy for the documents fetcher only (e.g. `http://fwdproxy:8080` on a
    /// host with no direct egress). From `[documents] https_proxy` when set, else
    /// the server environment's `HTTPS_PROXY` (then `https_proxy`, `HTTP_PROXY`,
    /// `http_proxy`); the file setting wins (`#2634`). Absent everywhere means
    /// direct; no other traffic of the server uses the resolved value beyond
    /// what the shared client builder already does with the environment.
    pub https_proxy: Option<String>,
    /// URL prefixes under which a paste id names a document.
    pub paste_url_prefixes: Vec<String>,
    /// Argv template fetching a paste, `{}` for the id, `--` before it.
    pub paste_command: Vec<String>,
    /// Ceiling on cached fetched documents, by count.
    pub max_cached_documents: usize,
    /// Ceiling on cached fetched documents, by total content bytes.
    pub max_cached_bytes: usize,
    /// Where the fold index persists; beside the store by default when one exists.
    pub index_path: Option<PathBuf>,
}

impl Default for DocumentsConfig {
    fn default() -> Self {
        Self {
            github_token_file: None,
            github_token_files: BTreeMap::new(),
            github_allowed_repositories: None,
            github_token_command: Vec::new(),
            github_token_helper_fallbacks: None,
            github_token_helper_denylist: Vec::new(),
            github_raw_base: None,
            https_proxy: None,
            paste_url_prefixes: Vec::new(),
            paste_command: Vec::new(),
            max_cached_documents: crate::documents::DEFAULT_MAX_CACHED,
            max_cached_bytes: crate::documents::DEFAULT_MAX_CACHED_BYTES,
            index_path: None,
        }
    }
}

/// Default `[message_cache] max_days`: how long a cached message is kept, from when it was
/// written upstream. A host overlay that turns the cache on sets its own, smaller value until the
/// upstream retention is known.
pub const DEFAULT_MESSAGE_CACHE_MAX_DAYS: u16 = 90;
/// Default `[message_cache] max_megabytes`: the ceiling on the cache file and its two working
/// files together.
pub const DEFAULT_MESSAGE_CACHE_MAX_MEGABYTES: u32 = 256;
/// `[message_cache] max_days` under `backfill = "full"` when the table gives none: no age limit.
/// Its cutoff lies before every provider's epoch, so nothing is ever too old to keep, and
/// `max_megabytes` is the only bound. `#595 cache-full-history`.
pub const NO_AGE_LIMIT_DAYS: u16 = u16::MAX;
/// The most `max_days` may say under `backfill = "full"`: a hundred years.
pub const FULL_HISTORY_MAX_DAYS: i64 = 36_500;
/// The most `max_megabytes` may say under `backfill = "full"`; 4096 otherwise.
pub const FULL_HISTORY_MAX_MEGABYTES: i64 = 16_384;
/// `[message_cache] recent_days` under `backfill = "full"` when the table gives none: the full walk
/// reads everything older. Otherwise it defaults to `max_days`, as far back as the walk it
/// replaced went.
pub const FULL_HISTORY_RECENT_DAYS: u16 = 14;
/// Default `[message_cache] rewalk_hot_hours`: the stretch the hot walk re-reads.
pub const DEFAULT_MESSAGE_CACHE_REWALK_HOT_HOURS: u16 = 24;
/// Default `[message_cache] rewalk_hot_minutes`: how often the hot walk runs.
pub const DEFAULT_MESSAGE_CACHE_REWALK_HOT_MINUTES: u32 = 60;
/// Default `[message_cache] rewalk_recent_hours`: how often the recent walk runs.
pub const DEFAULT_MESSAGE_CACHE_REWALK_RECENT_HOURS: u32 = 24;
/// Default `[message_cache] full_reads_per_minute`: the deep walk's pace, per provider.
pub const DEFAULT_MESSAGE_CACHE_FULL_READS_PER_MINUTE: u32 = 6;
/// Default `[[providers]] backfill_requests_per_minute` for a Slack provider: 20, two fifths of the
/// 50 a minute Slack's tier 3 grants `conversations.history` and `conversations.replies` per
/// workspace, so the page's own reads, the relist and the poller keep the rest. `#602
/// history-settings-and-limits`; the README's rate-limit section cites the policy.
pub const DEFAULT_SLACK_BACKFILL_REQUESTS_PER_MINUTE: u32 = 20;
/// Default `[[providers]] backfill_requests_per_minute` for a Discord-protocol provider: 30, one read
/// every two seconds, far inside Discord's 50 requests a second per bot and the few a second its
/// per-channel buckets allow, and inside a Google Chat space's 15 reads a second shared by every
/// app in it. `#602 history-settings-and-limits`.
pub const DEFAULT_DISCORD_BACKFILL_REQUESTS_PER_MINUTE: u32 = 30;
/// The most `[[providers]] backfill_requests_per_minute` may be: Slack's tier 3 floor.
pub const MAX_BACKFILL_REQUESTS_PER_MINUTE: u32 = 50;

/// Default `[message_cache] full_cycle_hours`: how soon after one walk of a channel's whole
/// history began the next begins. Well inside the week within which every held row must be read
/// again or erased ([`crate::cache::REVALIDATE_WITHIN_MS`]).
pub const DEFAULT_MESSAGE_CACHE_FULL_CYCLE_HOURS: u32 = 72;
/// Default `[message_cache] timeline_fallback_ms`: how long a timeline read waits on the provider
/// before a cached page may stand in for it.
pub const DEFAULT_MESSAGE_CACHE_TIMELINE_FALLBACK_MS: u64 = 10_000;

/// `[message_cache]`: the disposable on-disk copy of channel messages. `#208 persistent-cache`.
///
/// A SEPARATE SQLite file from `[storage]`, never tables inside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageCacheConfig {
    /// Where the cache file lives. `None` means beside `[storage] path`, named after the store
    /// and this host; with no `[storage] path` either, the cache is kept in memory only
    /// (`#2846 serve-off-upstream-first`).
    pub path: Option<PathBuf>,
    /// Oldest message kept, in days from when it was written upstream: 1 to 365, or up to
    /// [`FULL_HISTORY_MAX_DAYS`] under `backfill = "full"`, where it defaults to
    /// [`NO_AGE_LIMIT_DAYS`].
    pub max_days: u16,
    /// Ceiling on the cache file plus its `-wal` and `-shm` files, in megabytes: 16 to 4096, or
    /// up to [`FULL_HISTORY_MAX_MEGABYTES`] under `backfill = "full"`.
    pub max_megabytes: u32,
    /// Whether, and how far, history is fetched in the background to fill the cache.
    pub backfill: CacheBackfill,
    /// How far back the recent walk re-reads each channel, in days: 1 to 365. Never past
    /// `max_days`; by default `max_days`, or [`FULL_HISTORY_RECENT_DAYS`] under `backfill = "full"`.
    /// `#595 cache-full-history`.
    pub recent_days: u16,
    /// The stretch the hot walk re-reads, in hours back from the newest message: 1 to 168.
    pub rewalk_hot_hours: u16,
    /// How often the hot walk runs, in minutes: 5 to 1440.
    pub rewalk_hot_minutes: u32,
    /// How often the recent walk runs, in hours: 1 to 168.
    pub rewalk_recent_hours: u32,
    /// Under `backfill = "full"`, how many reads a minute the walk into older history (and the
    /// threads it finds) makes of one provider: 1 to 50.
    pub full_reads_per_minute: u32,
    /// Under `backfill = "full"`, how soon after one walk of a channel's whole history began the
    /// next begins, in hours: 24 to 144. Every held row must be read again within a week or it is
    /// erased, so the whole history is walked again on this cycle, not once.
    pub full_cycle_hours: u32,
    /// How long a timeline read waits on the provider before a cached page may answer instead,
    /// in milliseconds: 1,000 to 60,000.
    pub timeline_fallback_ms: u64,
    /// Per-channel age limits, for conversations kept upstream for less time than `max_days`.
    pub channels: Vec<CacheChannelLimit>,
}

impl Default for MessageCacheConfig {
    fn default() -> Self {
        Self {
            path: None,
            max_days: DEFAULT_MESSAGE_CACHE_MAX_DAYS,
            max_megabytes: DEFAULT_MESSAGE_CACHE_MAX_MEGABYTES,
            backfill: CacheBackfill::Full,
            recent_days: DEFAULT_MESSAGE_CACHE_MAX_DAYS,
            rewalk_hot_hours: DEFAULT_MESSAGE_CACHE_REWALK_HOT_HOURS,
            rewalk_hot_minutes: DEFAULT_MESSAGE_CACHE_REWALK_HOT_MINUTES,
            rewalk_recent_hours: DEFAULT_MESSAGE_CACHE_REWALK_RECENT_HOURS,
            full_reads_per_minute: DEFAULT_MESSAGE_CACHE_FULL_READS_PER_MINUTE,
            full_cycle_hours: DEFAULT_MESSAGE_CACHE_FULL_CYCLE_HOURS,
            timeline_fallback_ms: DEFAULT_MESSAGE_CACHE_TIMELINE_FALLBACK_MS,
            channels: Vec::new(),
        }
    }
}

impl MessageCacheConfig {
    /// The age limit for one channel, in days: its own `[[message_cache.channel]]` entry when it
    /// has one, otherwise `max_days`.
    #[must_use]
    pub fn max_days_for(&self, channel_id: &str) -> u16 {
        self.channels
            .iter()
            .find(|limit| limit.id.as_str() == channel_id)
            .map_or(self.max_days, |limit| limit.max_days)
    }
}

/// `[message_cache] backfill`: whether, and how far, history is fetched to fill the cache. A
/// choice made when the server is set up. `#595 cache-full-history`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheBackfill {
    /// Keep the recent stretch of each channel (`recent_days`) read and re-read while nothing
    /// else is using the provider, one call at a time. `adaptive`, its first name, still reads.
    #[default]
    #[serde(alias = "adaptive")]
    Recent,
    /// As `recent`, and walk on into older history at a steady pace until each channel's
    /// beginning, resuming across restarts: the cache comes to hold every message.
    Full,
    /// Cache only what reading brings in.
    Off,
}

impl CacheBackfill {
    /// The word the configuration and the diagnostics use.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Recent => "recent",
            Self::Full => "full",
            Self::Off => "off",
        }
    }
}

/// One `[[message_cache.channel]]` entry: a channel kept for less (or more) time than the default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheChannelLimit {
    /// The channel, as `[[channels]] id` names it.
    pub id: ChannelId,
    /// Oldest message kept for this channel, in days: 1 to 365.
    pub max_days: u16,
}

/// How message read-aloud is synthesized; separate from conversational voice mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReadAloudBackend {
    /// Server audio from ElevenLabs, preserving the default for existing deployments.
    #[default]
    ElevenLabs,
    /// Browser Web Speech using a voice advertised as local by the browser.
    Browser,
    /// Ask the configured conversational WebSocket agent to speak the message.
    Conversation,
    /// Server audio from the public Wit.ai speech service. `#552 wit-tts-provider`.
    Wit,
    /// Server audio from a TTS model running on this machine's CPU.
    /// `#561 local-tts-provider`.
    Local,
}

/// Backend selection for tapping messages to read them aloud.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadAloudConfig {
    /// Speech backend; defaults to ElevenLabs when omitted.
    #[serde(default)]
    pub backend: ReadAloudBackend,
    /// Optional server-side route to the same conversational agent. Useful when the browser uses
    /// a public `wss://` ingress while the application can reach the bridge on loopback.
    pub websocket_url: Option<String>,
    /// A file holding the token this server presents, as `Authorization: Bearer`, when it dials
    /// `websocket_url`: another vibe-talk's voice-only token, for read-aloud through that
    /// server's relay (`#553 voice-ws-relay-auth`). Read at each connection, so a rotated token
    /// is picked up without a restart. Unset: no header, as before.
    #[serde(default)]
    pub websocket_token_file: Option<PathBuf>,
    /// A PEM file of certificates trusted, in addition to the bundled public roots, when dialing a
    /// `wss://` `websocket_url`: for a relay whose certificate a private authority issued. Read
    /// at each connection. `#553 voice-ws-relay-auth`.
    #[serde(default)]
    pub websocket_ca_file: Option<PathBuf>,
    /// Ordered extra backends tried, in order, when the primary refuses
    /// a block (`#563 read-aloud-fallback-chain`): for example
    /// `fallback = ["wit", "conversation"]` after a local primary. The
    /// device voice (`browser`) may appear, but only last: it is the
    /// reader's own device, so no server voice can follow it. Empty (the
    /// default) is the single-backend behaviour this field predates.
    #[serde(default)]
    pub fallback: Vec<ReadAloudBackend>,
}

/// Who the owner is: the person this deployment reads the chat FOR. `#438 voice-owner-identity`.
///
/// The voice agent kept reading the owner his own messages back to him, because nothing it was
/// handed said which lines were his. Every message line a model reads now marks his as the user's
/// own, and the prompt says never to read those aloud unless he asks.
///
/// His accounts are, together: [`OwnerConfig::user_ids`] and every provider's `owner_user_id`, so a
/// deployment that already names `owner_user_id` needs only `name` here. The account this server
/// posts as counts only when listed in `user_ids`: the coding agents may post through it too. See
/// [`crate::owner::Owner::of`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OwnerConfig {
    /// How a model is told his messages are his: `the user (Ada Lovelace)`. `None` says `the user`.
    pub name: Option<String>,
    /// Accounts that are his beyond each provider's `owner_user_id`: an older account, a second
    /// workspace's, a bridge's id for him. Trimmed; never empty strings.
    pub user_ids: Vec<String>,
    /// The account this server is expected to post as when it does not post as the
    /// owner (`#2723`): a deployment that posts through a bot by design names it
    /// here, and posting as it is then the expected standing, not a warning.
    /// This is the account ID the provider reports, never its username: a
    /// username here matches nothing and the warning it meant to suppress stays.
    pub expected_posting_account: Option<String>,
}

/// The longest `[owner] name` kept: a name, not a paragraph a model would read as an instruction.
pub const MAX_OWNER_NAME_CHARS: usize = 80;

/// `[owner]` as written.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileOwner {
    name: Option<String>,
    #[serde(default)]
    user_ids: Vec<String>,
    expected_posting_account: Option<String>,
}

/// Resolve and check `[owner]`. A blank name is no name; a blank id is refused, because it would
/// otherwise match an author whose id the provider left empty.
fn owner_config(file: FileOwner) -> Result<OwnerConfig, ConfigError> {
    let name = file
        .name
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty());
    if let Some(name) = &name {
        if name.chars().count() > MAX_OWNER_NAME_CHARS {
            return Err(ConfigError::Invalid {
                field: "owner.name".to_owned(),
                detail: format!("is longer than {MAX_OWNER_NAME_CHARS} characters; give a name"),
            });
        }
        if name.chars().any(char::is_control) {
            return Err(ConfigError::Invalid {
                field: "owner.name".to_owned(),
                detail: "must be one line of text".to_owned(),
            });
        }
    }
    let mut user_ids = Vec::new();
    for id in file.user_ids {
        let id = id.trim().to_owned();
        if id.is_empty() {
            return Err(ConfigError::Invalid {
                field: "owner.user_ids".to_owned(),
                detail: "holds an empty id; remove it".to_owned(),
            });
        }
        if !user_ids.contains(&id) {
            user_ids.push(id);
        }
    }
    let expected_posting_account = match file.expected_posting_account {
        Some(id) if !id.trim().is_empty() => Some(id.trim().to_owned()),
        Some(_) => {
            return Err(ConfigError::Invalid {
                field: "owner.expected_posting_account".to_owned(),
                detail: "holds an empty id; remove it".to_owned(),
            });
        }
        None => None,
    };
    Ok(OwnerConfig {
        name,
        user_ids,
        expected_posting_account,
    })
}

/// Whether a message body is rewritten before it is spoken.
///
/// **On by default**, because the unprepared form is what produced the complaint: markdown read as
/// "asterisk asterisk deploy asterisk asterisk", ISO timestamps read character by character, and
/// nineteen-digit account ids read digit by digit — each of them noise the listener cannot use and
/// cannot skip. See [`crate::speakable`] for what the pass does.
///
/// It is a switch rather than a fact because the pass is a JUDGEMENT about what a listener wants,
/// and an operator tuning a voice agent's prompt needs to be able to hear the same deployment
/// both ways. Turning it off is not a downgrade path for a bug — it is the control arm.
///
/// # What it does not switch off
///
/// [`Config::timezone`] conversion. A message still carries a local `spoken_time` with the switch
/// off, because that conversion is not a judgement: handing an assistant a UTC instant and letting
/// it do the arithmetic produced a real wrong answer, and there is no reading of "turn the
/// rewriting off" under which the operator was asking for that back.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SpeakableConfig {
    /// Rewrite bodies for speech. Defaults to `true` when the section or the key is absent.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// The deployment's internal link hosts (`[speakable] internal_link_hosts`,
    /// `#2007 vibe-talk-speech-short-links`): a link on one is spoken as the kind
    /// and id its path names ("paste P123", "diff D123", "task T123"), or as an
    /// internal link, never in full. Empty by default — no internal host is named
    /// in code, so an unconfigured deployment says every such address by the
    /// generic host rule. Entries are host names only, matched in any case with
    /// or without a `www.` prefix; they are also sent to the page in
    /// client-config so a device voice shortens the same links. Checked when
    /// the configuration loads (see `speakable_checked`).
    #[serde(default)]
    pub internal_link_hosts: Vec<String>,
}

impl Default for SpeakableConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            internal_link_hosts: Vec::new(),
        }
    }
}

/// `[speakable]` as the file says it, once every internal link host is a host name
/// a voice could say: lowercase ASCII labels of letters, digits and hyphens joined
/// by dots, with any `www.` prefix or trailing dot taken off, duplicates out.
/// `#2007 vibe-talk-speech-short-links`.
fn speakable_checked(speakable: SpeakableConfig) -> Result<SpeakableConfig, ConfigError> {
    let mut hosts: Vec<String> = Vec::new();
    for raw in &speakable.internal_link_hosts {
        let host = raw.trim().to_ascii_lowercase();
        let host = host.strip_prefix("www.").unwrap_or(&host);
        let host = host.strip_suffix('.').unwrap_or(host);
        let valid = !host.is_empty()
            && host.len() <= 253
            && host.split('.').all(|label| {
                !label.is_empty()
                    && !label.starts_with('-')
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            });
        if !valid {
            return Err(ConfigError::Invalid {
                field: "speakable.internal_link_hosts".to_owned(),
                detail: format!("{raw:?} is not a host name (labels of letters, digits and hyphens joined by dots)"),
            });
        }
        if !hosts.iter().any(|held| held == host) {
            hosts.push(host.to_owned());
        }
    }
    Ok(SpeakableConfig {
        internal_link_hosts: hosts,
        ..speakable
    })
}

/// `[render]`: how message bodies are drawn on the page. `markdown-tables-render`.
///
/// `single_newline` is what a single newline inside a paragraph is: `"soft"` (a space; the lines of
/// a paragraph are joined and the screen wraps them, as standard Markdown has it) or `"hard"` (a
/// line break, chat's old rule). Soft by default since 2026-10-26, when the owner chose it for every
/// message after agents' hard-wrapped Markdown drew as lines broken mid-sentence; to be revisited,
/// perhaps per sender or per message. See [`crate::render::SingleNewline`].
///
/// `reference_links` draws a reference id written in a message as a link (`#730 reference-links`):
/// each entry a regular expression `pattern` and a `url` template naming its groups, `$1` or
/// `${name}`, for example `{ pattern = '\bD([0-9]{6,})\b', url = 'https://review.example.invalid/D$1'
/// }`. Empty by default; a rule that cannot be used refuses the configuration when it loads. See
/// [`crate::render::references`].
///
/// `pr_names` (on unless `false`) lets a GitHub thread drawn as `REPO#N` carry the thread's
/// name, learned in the background and cached beside the store; `pr_names_file` names an
/// operator's file of curated short names that win over fetched titles. See
/// [`crate::pr_names`].
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RenderConfig {
    /// What a single newline inside a paragraph is. Defaults to soft.
    #[serde(default)]
    pub single_newline: crate::render::SingleNewline,
    /// Reference ids drawn as links, checked when the configuration loads. Defaults to none.
    #[serde(default)]
    pub reference_links: Vec<crate::render::references::ReferenceLinkRule>,
    /// The chat bridges' `short-refs.json` files (`agentctl-short-refs/v1`), read-only and
    /// re-read when one changes, resolving `:thread:NNNN` and `:email:NNNN` in message text
    /// (`#1565 vibe-talk-short-ref-links`). Each path names one bridge's file, in that
    /// bridge's state directory; the path is configured, never hard-coded. Empty by
    /// default, when short references stay plain text. See [`crate::short_refs`].
    #[serde(default)]
    pub short_refs_files: Vec<PathBuf>,
    /// Where snapshots a bridge pushes (`#3196`) land, one file per channel,
    /// written only by `POST /api/v1/live/short-refs` and read by the same
    /// reader as `short_refs_files`. Absent, the route refuses: a deployment
    /// that hasn't chosen a place hasn't asked for remote numbers. Never name
    /// a local file for a channel that also pushes, because the reader merges
    /// per `(channel, n)` and a stale local copy keeps pruned entries alive.
    #[serde(default)]
    pub short_refs_received_dir: Option<PathBuf>,
    /// Where `:issue:NNNN` in message text points: an https template holding exactly one
    /// `{n}` for the number, for example `https://tracker.example.invalid/issues/{n}`
    /// (`#1565 vibe-talk-short-ref-links`). Absent, issue references stay plain text.
    /// Checked when the configuration loads. See [`crate::short_refs`].
    #[serde(default)]
    pub issue_url_template: Option<String>,
    /// Whether a GitHub thread link drawn as `REPO#N` also carries the thread's name
    /// (`#1058 pr-name-enrichment`): the server learns names in the background through the
    /// `[documents]` GitHub token and proxy, under a strict request budget. On by default,
    /// and off-network safe either way — a name not yet learned is the plain label of
    /// `#227 github-link-abbrev`. Off means no name is ever looked up, fetched or drawn;
    /// the address-derived short labels stand either way.
    #[serde(default = "yes")]
    pub pr_names: bool,
    /// A file of curated short names for threads, a JSON object from `OWNER/REPO#N` to a
    /// name, winning over any fetched title. Read at startup, never written by the server.
    #[serde(default)]
    pub pr_names_file: Option<PathBuf>,
    /// Where the learned thread names persist. Absent, beside the store
    /// (`pr-names-cache.json` next to `storage.path`), and in memory only when there is no
    /// store. Named, it is the shared file other readers of the format look in —
    /// conventionally `${XDG_STATE_HOME:-~/.local/state}/agent-utils/pr-names-cache.json`.
    /// This server is its only writer, whichever place is named.
    #[serde(default)]
    pub pr_names_cache_file: Option<PathBuf>,
}

impl Default for RenderConfig {
    fn default() -> Self {
        Self {
            single_newline: crate::render::SingleNewline::default(),
            reference_links: Vec::new(),
            short_refs_files: Vec::new(),
            short_refs_received_dir: None,
            issue_url_template: None,
            pr_names: true,
            pr_names_file: None,
            pr_names_cache_file: None,
        }
    }
}

/// `[render]` as the file says it, once every reference link rule is one the renderer can use.
/// `#730 reference-links`.
fn render_checked(render: RenderConfig) -> Result<RenderConfig, ConfigError> {
    crate::render::references::ReferenceLinks::compile(&render.reference_links).map_err(
        |detail| ConfigError::Invalid {
            field: "render.reference_links".to_owned(),
            detail,
        },
    )?;
    if let Some(template) = &render.issue_url_template {
        if let Some(detail) = crate::short_refs::issue_template_problem(template) {
            return Err(ConfigError::Invalid {
                field: "render.issue_url_template".to_owned(),
                detail,
            });
        }
    }
    Ok(render)
}

/// `serde` needs a function, not a literal, for a field that defaults to on.
fn yes() -> bool {
    true
}

/// Warm-up files for the channels one rule names. `vibe-talk-discuss-glossary-per-channel`.
///
/// Each `channels` entry is a channel id or a name pattern matched
/// case-insensitively against the channel id and its configured label; `*`
/// matches any run of characters, so `*kernel*` names every channel whose id
/// or label contains that word. A channel matching several rules gets every
/// matching rule's `files`, in configuration order, after the default
/// `catchup_warmup_files`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelGlossary {
    /// Channel ids or `*` name patterns this rule applies to.
    pub channels: Vec<String>,
    /// Warm-up files loaded for a matching channel, in order.
    pub files: Vec<String>,
}

/// What a summary is, in numbers.
///
/// Every field that changes what a summary SAYS is folded into
/// [`crate::summarize::policy_version`] and therefore into the cache key; `threshold_chars`,
/// `reply_timeout_seconds` and `thread_naming_interval_seconds` change no word of one and are not
/// (`#208 persistent-cache`, remote-ops-audit W5). A field
/// added later must be decided one way or the other there, and the unit test that enumerates every
/// field fails until it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummariesConfig {
    /// Below this many characters a message is not summarised at all — it is already short
    /// enough to read, and summarising it would spend a model call to produce something longer
    /// than the original.
    pub threshold_chars: usize,
    /// How long a summary should be.
    pub target_chars: usize,
    /// How many preceding messages ride along as context.
    pub context_messages: usize,
    /// A model name, folded into the cache key and read by no backend.
    ///
    /// The ElevenLabs agent backend is maintained and first-class; WHICH model its configured
    /// agent runs is a property of the agent, set in the vendor's dashboard, not something
    /// this server can choose per request. Setting this therefore changes nothing about a summary
    /// except that every previously cached one becomes unreachable. It is folded into
    /// [`crate::summarize::policy_version`] anyway, as a model name would change the wording.
    /// Per-kind model choice for the direct-LLM backends lives in `[summaries.llm.models]`
    /// (`#1324 per-kind-summarizer-model`), not here.
    pub model: Option<String>,
    /// How many summaries share one conversation with the agent before it is recycled.
    ///
    /// It lives here rather than beside the summariser that reads it because it
    /// changes what a summary SAYS: a conversation carries every earlier summary in its context,
    /// so the answer to the eighth question is written in front of seven other people's messages.
    /// See [`crate::summarize::agent`] for the arithmetic behind the default.
    pub max_per_socket: usize,
    /// How long a conversation with the agent may sit unused before it is closed.
    pub socket_idle_seconds: u64,
    /// How long one turn with the agent, or one opening handshake, may take.
    pub reply_timeout_seconds: u64,
    /// The least time between two thread-naming reads in one channel, in seconds; `0` spaces them
    /// not at all. remote-ops-audit W5: on a bridge one thread read can cost many upstream calls,
    /// and a list of due threads used to read them all back to back. It changes WHEN a thread is
    /// named, never what it is named, so it is not in the cache key. See
    /// [`crate::summarize::threads`].
    pub thread_naming_interval_seconds: u64,
    /// How many of a channel's newest messages one Discuss (catch-up) read covers.
    /// `catchup-side-agent`. It decides how much context the side agent is shown, never what a
    /// one-message summary says, so it is not in the summary cache key.
    pub catchup_window_messages: usize,
    /// Files a Discuss read shows the model as warm-up reference (project READMEs, a
    /// glossary, the last weekly summary), in order. `discuss-warmup-context`. Empty
    /// (the default) means no warm-up, exactly as before.
    pub catchup_warmup_files: Vec<String>,
    /// Extra warm-up files for matching channels, after `catchup_warmup_files`.
    /// `vibe-talk-discuss-glossary-per-channel` (#2069). Empty (the default)
    /// means every channel gets exactly `catchup_warmup_files`, as before.
    pub catchup_glossaries: Vec<ChannelGlossary>,
    /// The most warm-up text one Discuss read carries, in characters, across all
    /// `catchup_warmup_files` together. `discuss-warmup-context`.
    pub catchup_warmup_max_chars: usize,
    /// Debug switch: append one JSONL record per Discuss run to
    /// `<state>/unknown-terms/unknown-terms.jsonl`. `discuss-unknown-terms-log`.
    /// Default off; changes no word of a summary, so not in the cache key.
    pub catchup_unknown_terms_log: bool,
    /// Private lookup log: append one JSONL record per WTF lookup under
    /// `<state>/wtf-lookups/` (`0700`/`0600`, one file per UTC day, size and age
    /// capped). `#2232 vibe-talk-wtf-lookup-log-and-replay`. Default on; changes
    /// no word of a summary, so not in the cache key.
    pub wtf_lookup_log: bool,
    /// Operator switch: honour `?probe=retrieval|full` on the glossary lookup
    /// route, which skips the learned-entry short-circuit, never saves an entry
    /// and returns the lookup's diagnostics (`#2232`). Default off; set it only on
    /// a local test server that `vibe-talk wtf-replay` drives.
    pub wtf_probe: bool,
    /// Channels that get one unattended daily Discuss summary, by id or `*`
    /// name pattern against the id and configured label (`#3233
    /// vibe-talk-glossary-calibration`). Empty, the default, means the daily
    /// job spends nothing at all. Naming a channel is the operator's explicit
    /// decision to spend at most four summary chunks plus a merge per channel per 24 hours,
    /// plus the bounded glossary lookups below and at most one repair
    /// call carrying the draft and a few verified definitions, never
    /// the window again (`#3464 daily-repair-pass`).
    pub daily_channels: Vec<String>,
    /// The most messages one daily summary reads from its channel's cache.
    /// The context builder caps the body text again, so this bounds both the
    /// cache walk and what one model call can carry.
    pub daily_max_messages: usize,
    /// The most terms one daily run looks up for one channel — the
    /// unknowns the model reported first, then registered terms its
    /// draft used without cheap grounding (`#3464 daily-repair-pass`) —
    /// and also the size of the separate budget that run spends reading
    /// standing terms' prose answers (`#3455`). A run can therefore
    /// work on twice this many terms: the whole cap for learning, plus
    /// up to a cap of standing terms at three model calls each for
    /// prose extraction, so one unanswered batch can't stall the next
    /// day's learning. Reading an answer fence and checking whether a
    /// term already settled are free for every standing term, however
    /// many stand, because neither spends a model call. Checking the
    /// draft against its own terms is free in the same way, and its
    /// one repair call runs only where a grounded definition the
    /// warm-up didn't keep can gloss a term the draft used bare. Zero keeps the
    /// summary and skips the glossary cycle, repair included.
    pub daily_glossary_terms: usize,
    /// Whether terms Discuss couldn't ground cheaply may be put to the
    /// channel's coding agent, in one weekly thread per channel with a
    /// daily batch of validated requests (`#3455`).
    ///
    /// Absent isn't a boolean, because enabling Daily enables the whole
    /// cycle now and this switch is the kill switch rather than a second
    /// opt-in. A deployment whose Daily state already exists was enabled
    /// under the old default, though, so an absent key there keeps
    /// asking off until an operator writes it; Daily records which
    /// default a fresh state file began under, and no upgrade starts
    /// posting unattended on its own. Asking still needs a writable
    /// channel, a classable thread and the sender class below.
    pub daily_ask_coding_agent: Option<bool>,
    /// Daily channels whose chat bridge configures this bot in its
    /// system sender class (`#3454 chat-system-sender-class`), by id or
    /// `*` pattern as `daily_channels` names them. This is the
    /// operator's assertion about the other side, because chat carries
    /// no handshake: without it, asking posts nothing and the terms
    /// stay unattempted for that stated reason, so an older bridge
    /// beside a newer vibe-talk never receives a request it can't
    /// classify. Naming a channel here while its bridge lacks the
    /// class posts into silence, which the pending bound then clears.
    pub daily_definition_request_channels: Vec<String>,
    /// The most definition-request envelopes one UTC day may put in
    /// front of the bridge for one channel, backlog and today's
    /// batch together (`#3455`).
    ///
    /// This is the producer's model of the bridge's daily admission
    /// cap, so it's counted the bridge's way and must not exceed its
    /// `daily_request_cap`: a persisted ledger charges each UTC day
    /// for fresh posts, failures that may have landed, and adopted
    /// copies nobody had charged, because attempts stand 24 hours
    /// apart by their frozen start while a slow pass can post after
    /// midnight. An envelope the bridge refuses isn't re-offered, and
    /// its terms would stand out their bound having spent an attempt.
    /// Oldest work posts first and the rest stands unposted. It isn't
    /// a guarantee either way — a bridge that was down yesterday
    /// admits yesterday's posts against today's cap — but variable
    /// pass latency is normal operation, and the ledger makes that
    /// case right. Excerpts in an envelope stay
    /// in the asking channel whatever this says: retrieval may cross
    /// channels for a model, while a readable weekly thread may not
    /// repost another channel's words.
    pub daily_definition_request_envelopes: usize,
    /// A direct Messages API summariser, when `[summaries.llm]` is present. `#233 llm-summarizer`.
    ///
    /// When present it is THE summariser, and it is also the one that names threads; see
    /// [`crate::summarize::summarizer_for`]. Only the parts of it that change what a summary says
    /// (dialect, model, output budget) reach the cache key; see [`LlmConfig`].
    pub llm: Option<LlmConfig>,
}

impl Default for SummariesConfig {
    fn default() -> Self {
        Self {
            threshold_chars: DEFAULT_SUMMARY_THRESHOLD_CHARS,
            target_chars: crate::summary::DEFAULT_SUMMARY_CHARS,
            context_messages: DEFAULT_SUMMARY_CONTEXT_MESSAGES,
            model: None,
            max_per_socket: crate::summarize::agent::DEFAULT_MAX_PER_SOCKET,
            socket_idle_seconds: crate::summarize::agent::DEFAULT_SOCKET_IDLE_SECONDS,
            reply_timeout_seconds: crate::summarize::agent::DEFAULT_REPLY_TIMEOUT_SECONDS,
            thread_naming_interval_seconds:
                crate::summarize::threads::DEFAULT_NAMING_INTERVAL_SECONDS,
            catchup_window_messages: DEFAULT_CATCHUP_WINDOW_MESSAGES,
            catchup_warmup_files: Vec::new(),
            catchup_glossaries: Vec::new(),
            catchup_warmup_max_chars: DEFAULT_CATCHUP_WARMUP_MAX_CHARS,
            catchup_unknown_terms_log: false,
            wtf_lookup_log: true,
            wtf_probe: false,
            daily_channels: Vec::new(),
            daily_max_messages: DEFAULT_DAILY_MAX_MESSAGES,
            daily_glossary_terms: DEFAULT_DAILY_GLOSSARY_TERMS,
            daily_ask_coding_agent: None,
            daily_definition_request_channels: Vec::new(),
            daily_definition_request_envelopes: DEFAULT_DAILY_DEFINITION_REQUEST_ENVELOPES,
            llm: None,
        }
    }
}

/// Which summariser a [`LlmConfig`] builds. `#1027 vibe-talk-spark-summarizer`.
///
/// `messages_api` is the summariser `#233 llm-summarizer` shipped and stays the default, so a
/// section written before this key existed means exactly what it always meant. `meta_gateway`
/// is the AI-gateway caller in [`crate::summarize::meta_gateway`], whose wire shape is not a
/// Messages API dialect at all — which is why this is a key of its own rather than a third
/// [`LlmDialect`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmBackend {
    /// One Messages API call per summary, in the [`LlmDialect`] named beside it.
    MessagesApi,
    /// One AI-gateway chat-completions call per summary, authenticated by client certificate.
    MetaGateway,
    /// A warm persistent Claude Code session per pool slot. `#1331 claude-session-summarizer`.
    ClaudeSession,
    /// A warm persistent Codex (`codex app-server`) session per pool slot.
    CodexSession,
    /// One isolated `muse exec` harness process per call, bounded by a pool.
    /// `#2964 vibe-talk-summariser-gateway-403`.
    MuseExec,
    /// One direct Google Gemini `generateContent` HTTP call per summary, tools off.
    GeminiApi,
}

impl LlmBackend {
    /// The spelling used in the configuration file, the startup log and the cache key.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MessagesApi => "messages_api",
            Self::MetaGateway => "meta_gateway",
            Self::ClaudeSession => "claude_session",
            Self::CodexSession => "codex_session",
            Self::MuseExec => "muse_exec",
            Self::GeminiApi => "gemini_api",
        }
    }

    /// The `agent-usage` provider name for quota-reset reading, when this backend uses a
    /// subscription harness CLI.
    #[must_use]
    pub fn quota_provider(self) -> Option<&'static str> {
        match self {
            Self::ClaudeSession => Some("claude"),
            Self::CodexSession => Some("codex"),
            Self::MessagesApi | Self::MetaGateway | Self::MuseExec | Self::GeminiApi => None,
        }
    }
}

/// How hard a gateway model thinks before it writes, as the gateway spells it.
/// `#1027 vibe-talk-spark-summarizer`.
///
/// A reasoning model spends its output budget on reasoning first, so the effort is part of what
/// a summary SAYS (and of whether any text survives the budget at all), not transport. Only the
/// `meta_gateway` and `muse_exec` backends send it; naming it on `messages_api` is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
    /// The least reasoning the gateway accepts.
    Minimal,
    /// A little reasoning: the default, for one-sentence work.
    Low,
    /// The gateway's middle setting.
    Medium,
    /// More reasoning than a one-sentence summary can use.
    High,
    /// More still.
    Xhigh,
    /// The most the gateway accepts.
    Max,
    /// Send no `reasoning_effort` field at all, for a gateway model that refuses one (a model
    /// that does not reason separately, whose gateway rejects the parameter rather than
    /// ignoring it). Deliberately not spelled as an effort level the gateway might read as
    /// one: this server omits the key, it does not ask for no reasoning.
    Off,
}

impl ReasoningEffort {
    /// The effort a `meta_gateway` section asks for when it names none: enough to read the
    /// message, little enough that the answer is not mostly reasoning.
    pub const DEFAULT: Self = Self::Low;

    /// The spelling in the configuration file and the cache key. For every level but
    /// [`ReasoningEffort::Off`] it is also the spelling sent to the gateway; see
    /// [`ReasoningEffort::sent`].
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
            Self::Off => "off",
        }
    }

    /// The `reasoning_effort` value to SEND, or `None` to omit the field
    /// ([`ReasoningEffort::Off`]).
    #[must_use]
    pub fn sent(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            level => Some(level.as_str()),
        }
    }
}

/// Which wire dialect of the Messages API a [`LlmConfig`] speaks. `#233 llm-summarizer`.
///
/// One request body, two ways of addressing it: see [`crate::summarize::messages_api`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LlmDialect {
    /// `POST {base_url}/v1/messages`, authenticated with an `x-api-key` read from a file.
    Anthropic,
    /// `POST {base_url}/projects/{project}/locations/{region}/publishers/anthropic/models/{model}:rawPredict`,
    /// authenticated with an optional bearer token and/or an mTLS client identity.
    Vertex,
}

impl LlmDialect {
    /// The spelling used in the configuration file, the startup log and the cache key.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Vertex => "vertex",
        }
    }
}

/// One kind of summary a per-kind model can be chosen for. `#1324 per-kind-summarizer-model`.
///
/// `message` and `thread_name` are served by this server's summariser; `digest` (the
/// per-message lines a catch-up is built from) and `side_agent` (the catch-up side agent)
/// are read from the same `[summaries.llm.models]` table by the catch-up consumers, so one
/// deployment names every kind's model in one place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SummaryKind {
    /// One message summary.
    Message,
    /// A thread name and its sentence.
    ThreadName,
    /// The per-message digest lines of a catch-up.
    Digest,
    /// The catch-up side agent.
    SideAgent,
}

impl SummaryKind {
    /// Every kind, in configuration order.
    pub const ALL: [Self; 4] = [
        Self::Message,
        Self::ThreadName,
        Self::Digest,
        Self::SideAgent,
    ];

    /// The `[summaries.llm.models]` key spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::ThreadName => "thread_name",
            Self::Digest => "digest",
            Self::SideAgent => "side_agent",
        }
    }
}

/// Per-kind model overrides from `[summaries.llm.models]`. `#1324 per-kind-summarizer-model`,
/// `#1564 summarizer-loud-failure-and-fallback-chain`.
///
/// Each value is an ordered FALLBACK CHAIN: a single string is a one-element chain, and
/// `["small-elk-internal", "muse-spark-1.4-internal"]` tries the first and falls back to
/// the next on failure. Each absent kind falls back to [`LlmConfig::model`], so a section
/// without the table means exactly what it always meant.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KindModels {
    /// Chain for [`SummaryKind::Message`]; empty means no override.
    pub message: Vec<String>,
    /// Chain for [`SummaryKind::ThreadName`]; empty means no override.
    pub thread_name: Vec<String>,
    /// Chain for [`SummaryKind::Digest`]; empty means no override.
    pub digest: Vec<String>,
    /// Chain for [`SummaryKind::SideAgent`]; empty means no override.
    pub side_agent: Vec<String>,
}

impl KindModels {
    /// The override chain named for `kind` (empty when absent).
    #[must_use]
    pub fn chain(&self, kind: SummaryKind) -> &[String] {
        match kind {
            SummaryKind::Message => &self.message,
            SummaryKind::ThreadName => &self.thread_name,
            SummaryKind::Digest => &self.digest,
            SummaryKind::SideAgent => &self.side_agent,
        }
    }

    /// The primary override named for `kind`, if any.
    #[must_use]
    pub fn get(&self, kind: SummaryKind) -> Option<&str> {
        self.chain(kind).first().map(String::as_str)
    }

    /// Whether any kind names its own model.
    #[must_use]
    pub fn any(&self) -> bool {
        SummaryKind::ALL
            .iter()
            .any(|kind| !self.chain(*kind).is_empty())
    }
}

/// `[summaries.llm]`: summaries from one plain Messages API call, with no agent harness and no
/// tools. `#233 llm-summarizer`.
///
/// **No secret is ever written in this section.** The API key and the bearer token are read from
/// FILES (or, for the bearer token, from a command's output) at call time, so a key rotated on
/// disk is picked up without a restart and nothing secret sits in a file that is shared, copied
/// into a ticket or printed by `--help`. A key written inline is refused by name at load.
///
/// Only what changes the WORDING is folded into the cache key (through the summariser's
/// [`crate::summarize::Summarizer::policy_input`]): for `messages_api` that is dialect, model
/// and output budget, exactly as before `#1027 vibe-talk-spark-summarizer`; for `meta_gateway`
/// it is model, output budget and reasoning effort. Everything else here is transport:
/// endpoints, credentials, timeouts and the rate limit. Folding those in would throw every
/// cached summary away on a key rotation, and would write a deployment's file layout into a
/// cache key on disk.
/// The resolved `[summaries.llm]` section: see the module-level note above [`SummaryKind`]
/// for the secret-handling and cache-key rules this type follows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LlmConfig {
    /// Which summariser this section builds. Default [`LlmBackend::MessagesApi`].
    pub backend: LlmBackend,
    /// Which wire dialect to speak. `messages_api` only: a `meta_gateway` section that names
    /// one is refused at load, and the value held here for that backend is never read.
    pub dialect: LlmDialect,
    /// Where the API lives, without a trailing slash. Defaults per dialect: the Anthropic API, or
    /// the public Google Vertex endpoint for [`LlmConfig::region`]. The `meta_gateway` backend
    /// has NO default: a deployment names the gateway it may call, so no gateway address is
    /// baked into the binary.
    pub base_url: String,
    /// The model to ask. Default [`DEFAULT_LLM_MODEL`], which is a valid name in both Messages
    /// dialects. The `meta_gateway` backend has no default either — no model name is valid on
    /// every gateway — so a section using it names its model.
    pub model: String,
    /// Per-kind model overrides (`[summaries.llm.models]`); an absent kind uses `model`.
    /// `#1324 per-kind-summarizer-model`.
    pub models: KindModels,
    /// How hard the model reasons before writing. `meta_gateway` and `muse_exec`; held at
    /// [`ReasoningEffort::DEFAULT`] and never sent by `messages_api`.
    pub reasoning_effort: ReasoningEffort,
    /// Google Cloud project. Vertex only, and required there.
    pub project: Option<String>,
    /// Google Cloud region, or `global`. Vertex only, and required there.
    pub region: Option<String>,
    /// File holding the API key sent as `x-api-key`. Required for the Anthropic dialect; on the
    /// Vertex dialect it is sent only when it is configured here explicitly.
    pub api_key_file: Option<PathBuf>,
    /// File holding a bearer token, re-read on every call. Vertex only.
    pub bearer_token_file: Option<PathBuf>,
    /// A command (argv, no shell) whose standard output is a bearer token, cached briefly.
    /// Vertex only, and not together with `bearer_token_file`.
    pub bearer_token_command: Option<Vec<String>>,
    /// PEM file holding a client certificate chain and its private key, for a gateway that
    /// authenticates by client certificate. Re-read whenever its modification time changes,
    /// because such identities are short-lived and rotate on disk.
    pub client_identity_file: Option<PathBuf>,
    /// PEM bundle of extra root certificates to trust, for a gateway that chains to a private
    /// root. Added to the bundled public roots, never replacing them.
    pub ca_bundle_file: Option<PathBuf>,
    /// Extra request headers, sent on every call. NOT for secrets: they are written inline.
    pub extra_headers: BTreeMap<String, String>,
    /// The output budget of one call, in tokens.
    pub max_tokens: u32,
    /// How long one call may take, in seconds.
    pub timeout_secs: u64,
    /// The `claude` program for the `claude_session` backend. `#1331 claude-session-summarizer`.
    pub claude_program: String,
    /// The `codex` program for the `codex_session` backend.
    pub codex_program: String,
    /// The `muse` launcher for the `muse_exec` backend, never a binary it starts.
    /// `#2964 vibe-talk-summariser-gateway-403`.
    pub muse_program: String,
    /// Ordered failover backends (`[[summaries.llm.backends]]`). When non-empty, requests try
    /// each backend in order and fail over when one hits a quota / rate-limit wall.
    pub backends: Vec<LlmConfig>,
    /// Harness processes at once: warm `claude_session` sessions (1-2), or isolated
    /// `muse_exec` calls in flight (1-4).
    pub pool_size: u32,
    /// Turns one `claude_session` process serves before it is recycled.
    pub recycle_turns: u64,
    /// Tokens one `claude_session` process serves before it is recycled.
    pub recycle_tokens: u64,
    /// Effort sent as `--effort` by the `claude_session` backend, when named.
    pub effort: Option<String>,
    /// Client-side ceiling on calls per minute, across every summary and thread name.
    pub requests_per_minute: u32,
    /// How many calls may go out back to back before the per-minute pace applies.
    pub burst: u32,
    /// How long a failed chain model is skipped before it is retried, in seconds.
    /// `#1564 summarizer-loud-failure-and-fallback-chain`.
    pub fallback_cooldown_seconds: u64,
}

/// Default cool-down for a failed fallback-chain model, in seconds. `#1564`.
pub const DEFAULT_FALLBACK_COOLDOWN_SECONDS: u64 = 300;

impl LlmConfig {
    /// The model to ask first for `kind`: its `[summaries.llm.models]` primary, else `model`.
    /// `#1324 per-kind-summarizer-model`.
    #[must_use]
    pub fn model_for(&self, kind: SummaryKind) -> &str {
        self.models.get(kind).unwrap_or(&self.model)
    }

    /// The ordered fallback chain for `kind`: its override chain, else `[model]`.
    /// `#1564 summarizer-loud-failure-and-fallback-chain`.
    #[must_use]
    pub fn chain_for(&self, kind: SummaryKind) -> Vec<String> {
        let chain = self.models.chain(kind);
        if chain.is_empty() {
            vec![self.model.clone()]
        } else {
            chain.to_vec()
        }
    }

    /// The per-kind models as one cache-key segment, or `None` when no kind is overridden
    /// (so a section without `[summaries.llm.models]` keeps its existing cache keys).
    ///
    /// `#1564`: the segment renders the CONFIGURED chain (`message=a>b`), never the runtime
    /// active model, so a fallback switch keeps every cached summary reachable; only editing
    /// the chain in configuration changes the version. A one-element chain renders as
    /// `message=a`, byte-identical to the pre-chain form.
    #[must_use]
    pub fn models_segment(&self) -> Option<String> {
        if !self.models.any() {
            return None;
        }
        Some(
            SummaryKind::ALL
                .iter()
                .map(|kind| format!("{}={}", kind.as_str(), self.chain_for(*kind).join(">")))
                .collect::<Vec<_>>()
                .join("|"),
        )
    }
}

/// How many of a channel's newest messages one Discuss read covers when `[summaries]` names
/// no `catchup_window_messages`. `catchup-side-agent`.
pub const DEFAULT_CATCHUP_WINDOW_MESSAGES: usize = 150;

/// The most messages one daily summary reads when `[summaries]` names no
/// `daily_max_messages`. A busy day can pass it, and the saved window then
/// says it was truncated rather than pretending it covered the whole day.
pub const DEFAULT_DAILY_MAX_MESSAGES: usize = 500;
/// The hardest bound on `daily_max_messages`: the recap walk's own ceiling.
pub const MAX_DAILY_MESSAGES: usize = 2_000;
/// Unknown terms one daily run looks up per channel, by default. The
/// same number sizes the run's separate prose-extraction budget, so
/// read `daily_glossary_terms` before treating it as the whole cost.
pub const DEFAULT_DAILY_GLOSSARY_TERMS: usize = 3;
/// The hardest bound on `daily_glossary_terms`, so one noisy day can't turn
/// the glossary cycle into the expensive part of the job.
pub const MAX_DAILY_GLOSSARY_TERMS: usize = 10;
/// Definition-request envelopes one UTC day may carry per channel,
/// by default: the bridge's own default daily admission cap.
pub const DEFAULT_DAILY_DEFINITION_REQUEST_ENVELOPES: usize = 16;
/// The hardest bound on `daily_definition_request_envelopes`, which
/// is the largest daily cap the bridge's configuration may ask for.
pub const MAX_DAILY_DEFINITION_REQUEST_ENVELOPES: usize = 32;

/// The most warm-up reference one Discuss read carries when `[summaries]` names no
/// `catchup_warmup_max_chars`: about 1,500 tokens of READMEs and glossary — small
/// against the window, and the size #1352 discuss-warmup-context measured against
/// the unknown-terms count.
pub const DEFAULT_CATCHUP_WARMUP_MAX_CHARS: usize = 6_000;

/// The model `[summaries.llm]` asks when none is named: a small, fast model whose alias is
/// valid on both the Anthropic API and Google Vertex.
pub const DEFAULT_LLM_MODEL: &str = "claude-haiku-4-5";
/// The model the `claude_session` backend asks when none is named. `#1331`.
pub const DEFAULT_CLAUDE_SESSION_MODEL: &str = "claude-haiku-5-5";
/// Default cheapest model for the `codex_session` backend.
pub const DEFAULT_CODEX_SESSION_MODEL: &str = "gpt-5.4-mini";
/// Default cheapest model for the `gemini_api` backend.
pub const DEFAULT_GEMINI_API_MODEL: &str = "gemini-2.5-flash-lite";
/// Default base URL for the Google Gemini `generateContent` API.
pub const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
/// Warm sessions the `claude_session` backend keeps when unnamed. `#1331`.
pub const DEFAULT_CLAUDE_POOL_SIZE: u32 = 1;
/// Turns one warm session serves before recycling when unnamed. `#1331`.
pub const DEFAULT_CLAUDE_RECYCLE_TURNS: u64 = 50;
/// Tokens one warm session serves before recycling when unnamed. `#1331`.
pub const DEFAULT_CLAUDE_RECYCLE_TOKENS: u64 = 100_000;
/// Isolated Muse harness calls in flight when unnamed. `#2964`.
pub const DEFAULT_MUSE_POOL_SIZE: u32 = 2;
/// Where the Anthropic dialect sends requests by default.
pub const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
/// Default output budget: a slug and a sentence, or one sentence, with room to spare.
pub const DEFAULT_LLM_MAX_TOKENS: u32 = 120;
/// Default output budget for the `meta_gateway` backend. `#1027 vibe-talk-spark-summarizer`.
///
/// Larger because a reasoning model spends this budget thinking before it writes: at the
/// Messages budget a trivial prompt can return no text at all, its whole allowance spent on
/// reasoning. On the sample measured for `#1027 vibe-talk-spark-summarizer` a one-sentence
/// summary at the default effort averaged a few hundred reasoning tokens and peaked near a
/// thousand on short inputs, so the default leaves that peak — and a longer real message with
/// its context — room to spare. The budget is a ceiling, not a target: the model stops when
/// the sentence is written.
pub const DEFAULT_META_GATEWAY_MAX_TOKENS: u32 = 2048;
/// Default ceiling on one call, in seconds.
pub const DEFAULT_LLM_TIMEOUT_SECS: u64 = 30;
/// Default client-side rate limit: conservative, because a thread list can ask for dozens of
/// names at once and the model provider's own limit is the operator's to spend, not ours.
pub const DEFAULT_LLM_REQUESTS_PER_MINUTE: u32 = 15;
/// Default burst before the per-minute pace applies.
pub const DEFAULT_LLM_BURST: u32 = 3;

/// The public Google Vertex endpoint for `region`.
#[must_use]
pub fn vertex_base_url(region: &str) -> String {
    if region == "global" {
        "https://aiplatform.googleapis.com/v1".to_owned()
    } else {
        format!("https://{region}-aiplatform.googleapis.com/v1")
    }
}

/// Below this, a message is left alone.
pub const DEFAULT_SUMMARY_THRESHOLD_CHARS: usize = 400;
/// How many preceding messages ride along as context by default.
///
/// Three, and the honest note is that there is no offline oracle for this number: it was chosen,
/// not measured. It is configuration precisely so a deployment can disagree.
pub const DEFAULT_SUMMARY_CONTEXT_MESSAGES: usize = 3;

/// Where durable state lives, and how much of it is kept.
///
/// See [`crate::store`] for what is stored and why the absent case is a refusal rather than an
/// in-memory fallback.
#[derive(Debug, Default)]
pub struct StorageConfig {
    /// Absolute path to the SQLite file. `None` means this server keeps nothing.
    pub path: Option<PathBuf>,
    /// Bounds on what is kept.
    pub retention: Retention,
}

/// Default ceiling on a replayed transcript, in characters.
///
/// A guess, and labelled as one. It is billed per call and the model's window is finite; nothing
/// in this crate can measure whether it is right. `scripts/smoke-agent.py --replay-check` can.
pub const DEFAULT_REPLAY_MAX_CHARS: usize = 6000;
/// Default ceiling on a replayed transcript, in turns.
pub const DEFAULT_REPLAY_MAX_TURNS: usize = 40;
/// Default ceiling on journalled tool results in one profile recap, in characters, apart from
/// the transcript budget. `voice-full-context-restore`; a guess like the transcript's.
pub const DEFAULT_REPLAY_TOOL_MAX_CHARS: usize = 24_000;

/// Reconstructing continuity across a hang-up. See [`crate::replay`].
#[derive(Debug)]
pub struct ReplayConfig {
    /// Whether the page may ask for a replay at all.
    ///
    /// **Off by default, and the reason is privacy rather than caution.** Every new call re-sends
    /// earlier conversation content — including Discord text written by other people — to the
    /// voice vendor. That is a decision an operator makes deliberately.
    pub enabled: bool,
    /// The budget.
    pub policy: crate::replay::ReplayPolicy,
    /// How the payload reaches the vendor.
    pub transport: crate::replay::Transport,
    /// Whether the `vibe-talk-v1` bridge fetches `GET /api/v1/voice-agent` with the write token
    /// as each of its sessions opens, reconnects included, and uses `prompt.text` verbatim. `#512
    /// voice-recap-private-stack`.
    ///
    /// The operator's statement of fact about the bridge, because this server cannot learn it the
    /// way it learns `replay` from the hello. On, and with a bridge that does not list `replay`,
    /// a new call or a reconnect is handed its recap in that prompt ([`crate::voice_recap`]), and
    /// the page says per call whether the bridge took it. Off by default: a switch drawn live over
    /// a bridge that fetches nothing would do nothing on every call. Only the config file sets it.
    pub bridge_fetches_profile: bool,
    /// Whether tool results a relayed call was handed are journalled and restored in its profile
    /// recap. `voice-full-context-restore`. Off by default, separately from `enabled`: this keeps
    /// channel text nobody said aloud at rest and re-sends it, so it is its own decision. Only the
    /// config file sets it.
    pub tool_results: bool,
    /// Ceiling on those results in one recap, in characters; see [`DEFAULT_REPLAY_TOOL_MAX_CHARS`].
    pub tool_max_chars: usize,
}

impl Default for ReplayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            policy: crate::replay::ReplayPolicy {
                max_chars: DEFAULT_REPLAY_MAX_CHARS,
                max_turns: DEFAULT_REPLAY_MAX_TURNS,
            },
            transport: crate::replay::Transport::ContextualUpdate,
            bridge_fetches_profile: false,
            tool_results: false,
            tool_max_chars: DEFAULT_REPLAY_TOOL_MAX_CHARS,
        }
    }
}

/// Discord access parameters.
#[derive(Debug)]
pub struct DiscordConfig {
    /// Source service's display name. Bridges set this to the service they represent.
    pub provider_name: String,
    /// Thread protocol: `native` (default), normalized `bridge`, or `off`.
    pub thread_api: crate::threads::ThreadApi,
    /// Bot token. Sent as `Authorization: Bot <token>`.
    pub bot_token: Secret,
    /// The reader's own Discord user id, when they have said what it is.
    ///
    /// THIS CANNOT BE DERIVED, and that is why it is a setting. The bot token identifies the BOT
    /// -- `self_user_id_from_token` reads that straight out of it -- and a bot's account has no
    /// relationship to the human reading the channel. So the bridge's own posts are recognised for
    /// free, and messages the owner typed into Discord HIMSELF are just somebody else's until he
    /// says otherwise. The web app can also be told per-account in Settings, which needs no
    /// restart; this is the answer for a deployment that would rather state it once.
    ///
    /// Public: a user id is visible on every message that account has ever sent.
    pub owner_user_id: Option<String>,
    /// The Discord server (guild) these channels live in, when the operator has said it: what
    /// a message's Discord address needs for its first segment, for the page's "Open in
    /// Discord" link. `#408 copy-upstream-link`. Only ever stamped onto a channel no head read has
    /// placed — a learned server is that channel's own and stands over this — and only against
    /// Discord itself, never a bridge. Unset, a link is formed only for a channel whose server
    /// a head read has learned.
    pub guild_id: Option<String>,
    /// API base, so a test or a proxy can point elsewhere.
    pub api_base: String,
    /// Deadline for one ordinary provider HTTP request, in seconds.
    pub request_timeout_seconds: u64,
    /// Whether the configured HTTP bridge manages channel registration.
    ///
    /// Off by default because Discord itself does not provide these endpoints. An operator opts in
    /// only when `api_base` names a compatible bridge.
    pub channel_registration: bool,
    /// Whether the configured HTTP bridge implements the optional upstream read endpoint.
    ///
    /// Off by default because Discord itself does not provide this operation. An operator must
    /// opt in only when `api_base` names a compatible bridge.
    pub upstream_read_marks: bool,
    /// How this provider's messages are written, for the page's renderer. `#217 markdown-blocks`.
    ///
    /// Discord's own Markdown unless the operator says otherwise. A bridge for another service
    /// passes that service's text through, and the one difference worth a setting is whether a
    /// single asterisk means bold: it does in Google Chat. See [`crate::render::Markup`].
    pub markup: crate::render::Markup,
    /// The most characters one post may hold, when the operator has said. `#263
    /// post-split-per-provider`; see [`DiscordConfig::post_limit`].
    pub max_post_chars: Option<usize>,
    /// The most UTF-8 bytes one post may hold, when the operator has said.
    pub max_post_bytes: Option<usize>,
    /// How a bridge answers a read of a channel's most recent messages, and whether that read is
    /// checked against the other way. `#208 persistent-cache`. Only `thread_api = "bridge"`
    /// accepts a setting here; everywhere else it is the default.
    pub recent: RecentReads,
    /// Whether the bridge answers a read of a span of time itself, with
    /// `GET /channels/{id}/messages?since=&until=&order=&limit=&cursor=`. remote-ops-audit W10
    /// `#287 bulk-reads`; see [`crate::discord::http::range_request`]. Only `thread_api = "bridge"`
    /// accepts it; off by default.
    pub range_reads: bool,
    /// Whether the bridge looks several messages up by id itself, with
    /// `GET /channels/{id}/messages?ids=&ids=&thread=`. remote-ops-audit W11 `#287 bulk-reads`; see
    /// [`crate::discord::http::ids_request`]. Only `thread_api = "bridge"` accepts it; off by
    /// default.
    pub id_reads: bool,
    /// Whether the bridge answers the newest message of several channels itself, with
    /// `GET /heads?channels=&channels=`. remote-ops-audit W12 `#287 bulk-reads`; see
    /// [`crate::discord::http::heads_request`]. Only `thread_api = "bridge"` accepts it; off by
    /// default.
    pub head_reads: bool,
    /// Whether the bridge answers a read of the newest messages of several channels itself, with
    /// `GET /recent?channels=&channels=&limit=`. remote-ops-audit W13 `#287 bulk-reads`; see
    /// [`crate::discord::http::recent_request`]. Only `thread_api = "bridge"` accepts it; off by
    /// default.
    pub recent_many_reads: bool,
    /// Whether the bridge answers a read of the newest messages of several threads of a channel
    /// itself, with `GET /channels/{id}/threads?ids=&ids=&limit=`. remote-ops-audit W14
    /// `#287 bulk-reads`; see [`crate::discord::http::threads_request`]. Only
    /// `thread_api = "bridge"` accepts it; off by default. Nothing reads several threads at once
    /// yet (thread naming reads each thread at its own turn, `#286 naming-budget`), so on, it
    /// changes only what diagnostics say the bridge answers.
    pub thread_reads: bool,
}

impl DiscordConfig {
    /// The most text one post through this provider may carry. `#263 post-split-per-provider`.
    ///
    /// Discord itself takes its own 2000 characters, or fewer when configured. A bridge takes
    /// what the operator said it accepts (`max_post_chars`, `max_post_bytes`), and when the
    /// operator said nothing, 2000 characters: the most any bridge has been sent since posts were
    /// first split, so an upgrade never sends a bridge a longer post than it has accepted before.
    /// A bridge serving Google Chat is held to Google Chat's own
    /// [`crate::discord::http::GOOGLE_CHAT_MAX_MESSAGE_BYTES`] as well, whatever it was told.
    #[must_use]
    pub fn post_limit(&self) -> crate::chat::PostLimit {
        use crate::discord::http::{DISCORD_MAX_CONTENT_LEN, GOOGLE_CHAT_MAX_MESSAGE_BYTES};
        let official = is_official_discord_api_base(&self.api_base);
        let stated = self.max_post_chars.is_some() || self.max_post_bytes.is_some();
        let max_chars = match self.max_post_chars {
            Some(max) if official => Some(max.min(DISCORD_MAX_CONTENT_LEN)),
            Some(max) => Some(max),
            None if official || !stated => Some(DISCORD_MAX_CONTENT_LEN),
            None => None,
        };
        let max_bytes = if !official && self.markup == crate::render::Markup::GoogleChat {
            Some(
                self.max_post_bytes
                    .map_or(GOOGLE_CHAT_MAX_MESSAGE_BYTES, |max| {
                        max.min(GOOGLE_CHAT_MAX_MESSAGE_BYTES)
                    }),
            )
        } else {
            self.max_post_bytes
        };
        crate::chat::PostLimit {
            max_chars,
            max_bytes,
            escaping: crate::chat::PostEscaping::Verbatim,
        }
    }

    /// Whether posts through this provider go with their mention syntax defused. `#445
    /// gchat-mention-defuse`; see [`crate::mention_defuse`].
    ///
    /// A bridge serving Google Chat, as its markup says, and nothing else. Google Chat turns
    /// `<users/…>` in a post into a mention that notifies that person, and a bridge for it refuses
    /// a post holding such syntax, a bare `@word` included, rather than risk it; the words read
    /// the same defused, so there is nothing for an operator to choose. Discord itself and any
    /// other bridge post the text as written: Discord's own `<@id>` mentions are deliberate, and
    /// governed by `allowed_mentions`.
    #[must_use]
    pub fn defuses_mentions(&self) -> bool {
        !is_official_discord_api_base(&self.api_base)
            && self.markup == crate::render::Markup::GoogleChat
    }
}

/// Which bridge endpoint answers a read of a channel's most recent messages. `#208
/// persistent-cache`, milestone `bridge-recent-flat`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecentView {
    /// `GET /channels/{id}/messages`, as every Discord-protocol provider has always been read.
    /// The default.
    #[default]
    Messages,
    /// The newest page of `GET /channels/{id}/timeline?view=flat`: every message in the channel,
    /// replies included, in one chronological history. A bridge that keeps a copy of the channel
    /// answers it from that copy, and says with `as_of` when the copy is not current.
    Flat,
}

/// A bridge's recent-read settings. `#208 persistent-cache`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecentReads {
    /// Which endpoint answers. `recent_view`, default `messages`.
    pub view: RecentView,
    /// With `messages`: check such reads against a later read of the Flat view and count where
    /// the two disagree, for diagnostics. The checks run one at a time, after recent reads have
    /// stopped, because a bridge may serve a Flat read ahead of `/messages`. `recent_view_shadow`,
    /// default off. See [`crate::recent_view`].
    pub shadow: bool,
}

/// Read limits shared by every chat provider.
///
/// They bound what one request to THIS server may cost, whichever provider then answers it, so
/// they are one setting rather than one per provider. They are read from `[chat]`, or from the
/// legacy `[discord]` section where older configurations put them.
#[derive(Clone, Copy, Debug)]
pub struct ChatLimits {
    /// Default number of messages a fetch returns.
    pub default_fetch_limit: u16,
    /// Hard ceiling on a caller-requested fetch size.
    pub max_fetch_limit: u16,
    /// How many messages a count may walk before it gives up and answers "at least this many".
    ///
    /// A cost ceiling, not a preference. Discord has no message-count endpoint, so counting means
    /// paginating at a hundred messages per request against a shared rate limit; without a cap, a
    /// single spoken "how many messages are in there?" could fire dozens of requests at a busy
    /// channel and stall every other read behind it.
    pub max_count_scan: u32,
}

/// The first key of a multi-provider deployment, and the only one of a legacy configuration.
pub const LEGACY_DISCORD_PROVIDER_KEY: &str = "discord";

/// Slack access parameters for one `[[providers]]` entry of kind `slack`.
///
/// Mirrors [`crate::slack::SlackConfig`]; the provider router converts one into the other.
#[derive(Debug)]
pub struct SlackSettings {
    /// Slack Web API base, or a compatible bridge implementing the same method subset.
    pub api_base: String,
    /// Bearer token: a bot (`xoxb-`) or user (`xoxp-`) token, or a compatible bridge's credential.
    pub token: Secret,
    /// The owner's own Slack user id, when the deployment has said what it is.
    pub owner_user_id: Option<String>,
    /// Deadline for one ordinary provider HTTP request, in seconds.
    pub request_timeout_seconds: u64,
    /// Whether the app may add a Slack conversation or thread by pasting its link.
    pub channel_registration: bool,
    /// The write policy given to a conversation added from the app.
    pub registered_channels_writable: bool,
    /// Whether the app may list the conversations the token's account belongs to.
    pub channel_discovery: bool,
    /// Whether Settings may offer "Clear unread in Slack" for this provider's channels, moving the
    /// token's own read cursor with `conversations.mark`. Off by default. `#258 slack-clear-unread`.
    pub upstream_clear: bool,
    /// The most characters one post may hold, as Slack is sent it, when the operator has said.
    /// `#263 post-split-per-provider`; see [`crate::slack::SlackConfig::post_limit`].
    pub max_post_chars: Option<usize>,
    /// The most UTF-8 bytes one post may hold, as Slack is sent it, when the operator has said.
    pub max_post_bytes: Option<usize>,
    /// The workspace's own address (`https://acme.slack.com`), when the operator has said it:
    /// where a message's permalink lives, for the page's "Open in Slack" link. `#408
    /// copy-upstream-link`; see [`crate::slack::SlackConfig::workspace_url`].
    pub workspace_url: Option<String>,
    /// The most requests of each Web API method sent a minute, where the operator set one. `#617
    /// cold-load-first-paint`.
    pub calls_per_minute: std::collections::BTreeMap<String, u32>,
}

/// How one provider is reached.
#[derive(Debug)]
pub enum ProviderKind {
    /// Discord itself, or a bridge speaking Discord's HTTP API (for example, for Google Chat).
    Discord(DiscordConfig),
    /// Slack's Web API, or a bridge speaking the same method subset.
    Slack(SlackSettings),
}

/// One configured chat provider.
#[derive(Debug)]
pub struct ProviderConfig {
    /// Short, path-safe key that channels use to name this provider.
    pub key: String,
    /// Display name of the source service, used in errors, diagnostics, and the app.
    pub name: String,
    /// How often each configured channel is polled for messages nobody asked for. `0` is OFF.
    ///
    /// **Off by default.** Every tick is one Discord request per channel against a shared rate
    /// limit. The client now obeys `Retry-After` within a bounded budget
    /// ([`crate::discord::ratelimit`]), so a burst is waited out rather than surfaced as a gateway
    /// error — but waiting is not extra quota, and a poll that runs whether or not anybody is
    /// listening spends the same quota the questions do. Turning it on is a decision an operator
    /// makes with that in front of them, not a thing that happens because they upgraded. Refused
    /// below [`crate::live::MIN_POLL_SECONDS`].
    pub live_poll_seconds: u64,
    /// The most requests the message cache's backfill sends this provider in any minute, all its
    /// walks together: 1 to [`MAX_BACKFILL_REQUESTS_PER_MINUTE`], by default
    /// [`DEFAULT_SLACK_BACKFILL_REQUESTS_PER_MINUTE`] or [`DEFAULT_DISCORD_BACKFILL_REQUESTS_PER_MINUTE`]
    /// by kind. A ceiling under the provider's published limits; the provider's own signals
    /// (`Retry-After`, a rate limit answered to any request) slow it further. `#602
    /// history-settings-and-limits`.
    pub backfill_requests_per_minute: u32,
    /// The accounts the coding agents post as at this provider, `coding_agent_user_ids`, when the
    /// operator has named them. `#323 slack-system-bots`.
    ///
    /// The page draws these as the coding agent and no other bot, so a system bot — a Slack
    /// workspace's welcome bot, an integration — is drawn as another bot, with its own name and a
    /// bot label. Unset, a Discord-protocol provider keeps the page's guess that the one bot in a
    /// channel besides this server is the coding agent; a Slack provider makes no such guess (see
    /// [`ProviderConfig::coding_agents_named_only`]). The reader's own choice in Settings beats
    /// both. Public: an account id is on every message that account has sent.
    pub coding_agent_user_ids: Vec<String>,
    /// How this provider is reached.
    pub kind: ProviderKind,
}

impl ProviderConfig {
    /// Whether the page may take only an account named here, or by the reader in Settings, to be
    /// the coding agent, rather than guessing that a channel's one other bot is. `#323
    /// slack-system-bots`.
    ///
    /// True wherever `coding_agent_user_ids` names any account, and always for a Slack provider:
    /// a Slack workspace's channels carry system and app bots (a welcome bot when the workspace
    /// moves, integrations), so a lone bot there says nothing about who the coding agent is.
    #[must_use]
    pub fn coding_agents_named_only(&self) -> bool {
        !self.coding_agent_user_ids.is_empty() || matches!(self.kind, ProviderKind::Slack(_))
    }

    /// The namespace recorded beside a channel this provider registered.
    ///
    /// For a Discord-protocol provider it is the API base, exactly as single-provider deployments
    /// have always recorded it, so their stored registrations keep resolving after an upgrade.
    #[must_use]
    pub fn namespace(&self) -> String {
        match &self.kind {
            ProviderKind::Discord(discord) => discord.api_base.trim_end_matches('/').to_owned(),
            ProviderKind::Slack(slack) => {
                format!("slack:{}", slack.api_base.trim_end_matches('/'))
            }
        }
    }

    /// Whether this provider manages channel registration for links pasted into the app.
    #[must_use]
    pub fn channel_registration(&self) -> bool {
        match &self.kind {
            ProviderKind::Discord(discord) => discord.channel_registration,
            ProviderKind::Slack(slack) => slack.channel_registration,
        }
    }

    /// The configured owner account at this provider.
    #[must_use]
    pub fn owner_user_id(&self) -> Option<&str> {
        match &self.kind {
            ProviderKind::Discord(discord) => discord.owner_user_id.as_deref(),
            ProviderKind::Slack(slack) => slack.owner_user_id.as_deref(),
        }
    }

    /// How this provider's messages are written, for the page's renderer: the configured
    /// `markup` of a Discord-protocol provider, and always Slack's for a Slack provider.
    #[must_use]
    pub fn markup(&self) -> crate::render::Markup {
        match &self.kind {
            ProviderKind::Discord(discord) => discord.markup,
            ProviderKind::Slack(_) => crate::render::Markup::Slack,
        }
    }

    /// The provider's credential, for redaction.
    #[must_use]
    pub fn token(&self) -> &Secret {
        match &self.kind {
            ProviderKind::Discord(discord) => &discord.bot_token,
            ProviderKind::Slack(slack) => &slack.token,
        }
    }
}

/// The read-only test credential (`#2060 vibe-talk-realistic-testing` Part B).
///
/// Issued for live-server testing only. The server refuses every mutating
/// route, server-side speech, and any read that would call the chat
/// provider for this credential (see [`crate::auth::Scope::TestRead`]).
/// Stored as a plain secret because the auth layer has no hashed-storage
/// support; revocation is deleting it from the configuration, or the
/// kill file below, which is checked on every request and needs no
/// restart.
#[derive(Debug)]
pub struct TestCredential {
    /// The token itself.
    pub token: Secret,
    /// Kill switch: while this file exists, the credential is refused.
    /// Absolute path, or `None` for no switch.
    pub kill_file: Option<std::path::PathBuf>,
}

/// API credentials this server requires of its callers.
#[derive(Debug)]
pub struct AuthConfig {
    /// Token permitting reads.
    pub read_token: Secret,
    /// Token permitting reads AND posting.
    pub write_token: Secret,
    /// Token permitting ONLY the voice-socket relay, without its chat tools. `#553
    /// voice-ws-relay-auth`. Handed to another server that reads messages aloud through this
    /// one's bridge, so it opens no `/api/` route and no `/mcp`. `None`: nothing holds it.
    pub voice_token: Option<Secret>,
    /// Read-only test credential, or `None` when none is issued.
    pub test_token: Option<TestCredential>,
}

/// Authentication for provider-neutral live-event and change-hint ingestion.
#[derive(Debug)]
pub struct IngestConfig {
    /// Dedicated bearer token. `None` means every live-adapter route is disabled.
    pub token: Option<Secret>,
    /// How often, in seconds, each channel a provider's event stream feeds has its newest page
    /// and its recently active threads read again, to publish the edits and deletions the stream
    /// never carries. `0` (the default) turns the relist off. `#452 slack-live-ingest`; see
    /// [`crate::relist`].
    pub relist_seconds: u64,
    /// The most recently active threads of one channel each relist reads, besides its newest
    /// page.
    pub relist_threads: usize,
    /// Seconds between background refreshes of one view behind cache answers
    /// (`#3235`). Push is primary, so the default is an hour; crank it to
    /// hours to take background refresh off the rate limit almost entirely.
    pub refresh_seconds: u64,
    /// The in-server event-stream tail (`#709 vt-live-tail-rust`): the command this server runs
    /// itself, with `{channels}` and `{catchup}` filled in argument by argument. Empty (the
    /// default) supervises no tail. See [`crate::live_tail_supervisor`].
    pub tail_command: Vec<String>,
    /// Fixed conversations to tail. Empty (the default) tails every conversation
    /// [`crate::live_tail::conversations`] names, refreshed on
    /// [`IngestConfig::tail_channels_refresh_seconds`].
    pub tail_channels: Vec<String>,
    /// Where the stream position of the last record this server applied is kept. `None` after
    /// resolution means beside `[storage] path`; resolution refuses a tail with neither.
    pub tail_state_file: Option<PathBuf>,
    /// Where a stream with no saved position starts: `none` (from now) or `oldest`.
    pub tail_initial_catchup: String,
    /// Seconds between asking which conversations to tail, when `tail_channels` is empty.
    pub tail_channels_refresh_seconds: u64,
}

/// The shortest relist interval the configuration accepts, in seconds.
pub const MIN_RELIST_SECONDS: u64 = 30;
/// The longest relist interval the configuration accepts, in seconds: a day.
pub const MAX_RELIST_SECONDS: u64 = 86_400;
/// Default `[ingest] relist_threads`.
pub const DEFAULT_RELIST_THREADS: usize = 4;
/// The most threads one relist of a channel may read.
pub const MAX_RELIST_THREADS: usize = 16;
/// Default `[ingest] tail_channels_refresh_seconds` (`#709 vt-live-tail-rust`).
pub const DEFAULT_TAIL_CHANNELS_REFRESH_SECONDS: u64 = 300;
/// The shortest `[ingest] tail_channels_refresh_seconds` the configuration accepts.
pub const MIN_TAIL_CHANNELS_REFRESH_SECONDS: u64 = 10;
/// `[ingest] tail_initial_catchup` when unset: from now; the poller reads what came before.
pub const DEFAULT_TAIL_INITIAL_CATCHUP: &str = "none";

impl Default for IngestConfig {
    fn default() -> Self {
        Self {
            token: None,
            relist_seconds: 0,
            relist_threads: DEFAULT_RELIST_THREADS,
            refresh_seconds: 3600,
            tail_command: Vec::new(),
            tail_channels: Vec::new(),
            tail_state_file: None,
            tail_initial_catchup: DEFAULT_TAIL_INITIAL_CATCHUP.to_owned(),
            tail_channels_refresh_seconds: DEFAULT_TAIL_CHANNELS_REFRESH_SECONDS,
        }
    }
}

impl IngestConfig {
    /// Whether an adapter may deliver events or change hints to this server.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.token.is_some()
    }

    /// Whether this server supervises an event-stream tail itself. `#709 vt-live-tail-rust`.
    #[must_use]
    pub fn tail_enabled(&self) -> bool {
        !self.tail_command.is_empty()
    }
}

/// ElevenLabs wiring.
///
/// Both credentials are optional: the Discord half of this server is useful on its own, and a
/// deployment that has not wired a voice agent yet should still start. What is NOT optional is
/// what happens when something asks for a signed conversation URL without them — that is a loud,
/// specific refusal naming the absent setting, never a silent fallback. See
/// [`crate::elevenlabs::credentials`].
// Clone because the agent summariser has to HOLD this: `Summarizer::summarize` takes no
// configuration, unlike the signed-URL client, so a backend that talks to ElevenLabs
// cannot be handed the settings at call time and must be built with them.
#[derive(Clone, Debug)]
pub struct ElevenLabsConfig {
    /// Agent id, recorded so the deployment is self-describing. Public: it names an agent, not an
    /// account.
    pub agent_id: Option<String>,
    /// Account API key, used to mint short-lived signed conversation URLs. A secret.
    pub api_key: Option<Secret>,
    /// API base, so a test or a proxy can point elsewhere.
    pub api_base: String,
    /// Which catalogue voice reads a message aloud.
    ///
    /// Optional and separate from `agent_id`: a deployment can have a conversational agent and no
    /// reading voice, or a reading voice and no agent, and the two failures have different fixes.
    /// Absent means read-aloud is unavailable, which is a loud refusal naming this setting rather
    /// than a silent fallback to whichever voice the account happens to list first -- an account's
    /// first voice is not a decision anybody made.
    pub voice_id: Option<String>,
}

impl Default for ElevenLabsConfig {
    fn default() -> Self {
        Self {
            agent_id: None,
            api_key: None,
            api_base: DEFAULT_ELEVENLABS_API_BASE.to_owned(),
            voice_id: None,
        }
    }
}

/// Default Wit.ai API base: the public speech service, no path suffix.
pub const DEFAULT_WIT_API_BASE: &str = "https://api.wit.ai";

/// `[wit]`: the public Wit.ai speech service, for `read_aloud.backend = "wit"`.
/// `#552 wit-tts-provider`.
///
/// The app token is optional in the same way ElevenLabs' key is: a
/// deployment that has not wired it still starts, and asking it to read is
/// a loud refusal naming `wit.token_file`. What is never optional is the
/// token's route in — a file this server reads, never a value written in
/// the configuration or an environment variable, and never logged.
#[derive(Clone, Debug)]
pub struct WitConfig {
    /// App (server access) token, read from `wit.token_file` at startup. A secret.
    pub token: Option<Secret>,
    /// Which catalogue voice reads a message aloud, for example `wit$Remi`.
    ///
    /// Optional because the reader may choose one in Settings instead;
    /// with neither, reading is a loud refusal naming this setting rather
    /// than a silent guess at the catalogue's first voice.
    pub voice: Option<String>,
    /// Default pace as a multiplier (0.5 to 2.0), when the reader has not
    /// chosen one for a read. `None` is the voice's own pace.
    pub speed: Option<f64>,
    /// API base, so a test or a proxy can point elsewhere.
    pub api_base: String,
}

/// `[local_tts]`: a TTS model on this machine's CPU, for
/// `read_aloud.backend = "local"`. `#561 local-tts-provider`.
///
/// The model runs in a sidecar process (see `scripts/local_tts_sidecar.py`);
/// this server only knows where it listens. Every field is optional in the
/// same way Wit.ai's are: an unwired deployment starts, and asking it to
/// read is a loud refusal naming `local_tts.endpoint`.
#[derive(Clone, Debug, Default)]
pub struct LocalTtsConfig {
    /// The sidecar's loopback base URL, for example `http://127.0.0.1:18771`.
    pub endpoint: Option<String>,
    /// Which model voice reads a message aloud, for example `af_heart`.
    ///
    /// Optional because the reader may choose one in Settings instead;
    /// with neither, reading is a loud refusal naming this setting.
    pub voice: Option<String>,
    /// Default pace as a multiplier (0.5 to 2.0), when the reader has not
    /// chosen one for a read. `None` is the voice's own pace.
    pub speed: Option<f64>,
}

impl Default for WitConfig {
    fn default() -> Self {
        Self {
            token: None,
            voice: None,
            speed: None,
            api_base: DEFAULT_WIT_API_BASE.to_owned(),
        }
    }
}

/// Conversational voice backend selected by this deployment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConversationBackend {
    /// Mint a short-lived URL using the existing ElevenLabs integration.
    #[default]
    ElevenLabs,
    /// Connect the browser to a deployment-managed `vibe-talk-v1` WebSocket.
    WebSocket,
    /// Connect the browser to a deployment-managed `vibe-talk-v1` WebSocket whose
    /// server side is a native speech-to-speech (S2S) stack instead of a cascaded
    /// ASR/LLM/TTS one. The wire protocol to the page is identical to
    /// [`ConversationBackend::WebSocket`]; only the deployment behind the socket
    /// differs (an Allentown S2S backend behind the Cosmos shim, in place of a
    /// kepler cascade), plus the S2S session identity and tier the deployment
    /// presents to Cosmos (see `s2s_client_id` / `s2s_tier`).
    S2s,
}

/// Provider-neutral live conversation configuration.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationConfig {
    /// Which provider opens live voice sessions.
    #[serde(default)]
    pub backend: ConversationBackend,
    /// Stable WebSocket endpoint used by [`ConversationBackend::WebSocket`].
    pub websocket_url: Option<String>,
    /// The bridge this server relays the voice socket to: an absolute `ws://` or `wss://` URL it
    /// can reach (on loopback, typically) and nobody else need. `#553 voice-ws-relay-auth`.
    ///
    /// Set, the page is handed `/api/v1/voice-socket` with a single-use ticket in place of
    /// `websocket_url` (whose query, such as `mode` or `tools`, is kept), and that route admits a
    /// ticket or a bearer token before it dials this URL. A bridge that authenticates nobody can
    /// then stay off the network. Unset: the page opens `websocket_url` itself, as before.
    #[serde(default)]
    pub relay_upstream: Option<String>,
    /// Cosmos `client_id` the S2S deployment presents when it opens sessions
    /// ([`ConversationBackend::S2s`] only). Cosmos checks this against
    /// `realtimeai/cosmos/client_registry` (per-client rate limits; rejection
    /// when the registry's enforcement JK is on for the client). A deployment
    /// must use its OWN registered id (for the host-a prototype:
    /// `vibe-talk-host-a`); never borrow another service's. Registration is
    /// an RTAI-owned configerator change and is NOT done by this codebase.
    /// Unset: the deployment's bridge uses its own default identity.
    #[serde(default)]
    pub s2s_client_id: Option<String>,
    /// ServiceRouter tier serving the S2S checkpoint the deployment opens
    /// sessions against ([`ConversationBackend::S2s`] only), e.g. an
    /// `realtimeai.llm.<checkpoint>_v2` tier. Which tier a devserver tool may
    /// use in production is an open question for the S2S owners; the prototype
    /// was validated against a test checkpoint tier only. Unset: the
    /// deployment's backend uses its own default tier.
    #[serde(default)]
    pub s2s_tier: Option<String>,
    /// Human-readable label shown in connection details.
    #[serde(default = "default_conversation_label")]
    pub label: String,
    /// The SHIPPED default of "Ask me before the voice agent sends". `#264 voice-send-approval`.
    ///
    /// On unless the operator turns it off here. The owner's own choice, made in Settings, is kept
    /// in the store and wins over this; this value is what applies until he makes one, and again
    /// after a purge. See [`crate::send_approval`].
    #[serde(default = "default_ask_before_send")]
    pub ask_before_send: bool,
    /// Whether the voice agent's `post_reply` needs the user's own explicit ask. `#511
    /// voice-explicit-send-only`.
    ///
    /// On unless the operator turns it off here, and nothing else can: no setting the owner or a
    /// model reaches changes it. On, a `post_reply` whose `user_request` does not match an explicit
    /// ask the user made lately, as the voice page heard it, is refused, in both send modes. See
    /// [`crate::send_intent`].
    #[serde(default = "default_explicit_send_only")]
    pub explicit_send_only: bool,
    /// The microphone level, in dBFS (the RMS of one capture buffer against full scale), at or
    /// above which the voice page takes the owner to be speaking. `#512 voice-recap-private-stack`.
    ///
    /// While it is, the page holds its own messages — a relayed chat message, its word on a send
    /// card — rather than close the microphone's segment under him to say them: the speech service
    /// may have dropped his transcript, which is all the page judged speech by before. Between
    /// [`SPEECH_HOLD_DBFS_RANGE`]'s ends; default [`DEFAULT_SPEECH_HOLD_DBFS`].
    #[serde(default = "default_speech_hold_dbfs")]
    pub speech_hold_dbfs: i32,
    /// The longest the page holds one of its messages for the owner's speech, in seconds, so road
    /// noise above the level cannot keep a relay from ever going. `0` turns the hold off. At most
    /// [`SPEECH_HOLD_CAP_SECONDS_MAX`]; default [`DEFAULT_SPEECH_HOLD_CAP_SECONDS`].
    #[serde(default = "default_speech_hold_cap_seconds")]
    pub speech_hold_cap_seconds: u32,
}

/// `conversation.speech_hold_dbfs` when unset. `#512 voice-recap-private-stack`. Speech close to a
/// phone with the browser's noise suppression and gain control on reads about -30 to -20 dBFS, and
/// a quiet room under -60; a judgement between them until in-car numbers say otherwise.
pub const DEFAULT_SPEECH_HOLD_DBFS: i32 = -42;
/// The levels `conversation.speech_hold_dbfs` may take: quieter than -90 dBFS is every buffer, and
/// louder than -10 none.
pub const SPEECH_HOLD_DBFS_RANGE: std::ops::RangeInclusive<i32> = -90..=-10;
/// `conversation.speech_hold_cap_seconds` when unset.
pub const DEFAULT_SPEECH_HOLD_CAP_SECONDS: u32 = 20;
/// The longest `conversation.speech_hold_cap_seconds` may be.
pub const SPEECH_HOLD_CAP_SECONDS_MAX: u32 = 60;

const fn default_speech_hold_dbfs() -> i32 {
    DEFAULT_SPEECH_HOLD_DBFS
}

const fn default_speech_hold_cap_seconds() -> u32 {
    DEFAULT_SPEECH_HOLD_CAP_SECONDS
}

fn default_conversation_label() -> String {
    "WebSocket voice provider".to_owned()
}

const fn default_ask_before_send() -> bool {
    true
}

const fn default_explicit_send_only() -> bool {
    true
}

impl Default for ConversationConfig {
    fn default() -> Self {
        Self {
            backend: ConversationBackend::ElevenLabs,
            websocket_url: None,
            relay_upstream: None,
            s2s_client_id: None,
            s2s_tier: None,
            label: default_conversation_label(),
            ask_before_send: default_ask_before_send(),
            explicit_send_only: default_explicit_send_only(),
            speech_hold_dbfs: default_speech_hold_dbfs(),
            speech_hold_cap_seconds: default_speech_hold_cap_seconds(),
        }
    }
}

/// Configuration could not be assembled.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The TOML file did not parse.
    #[error("configuration file did not parse: {0}")]
    Parse(#[from] toml::de::Error),
    /// The configuration file could not be read.
    #[error("configuration file {path} could not be read: {source}")]
    Read {
        /// Path that was attempted.
        path: String,
        /// Underlying I/O failure.
        source: std::io::Error,
    },
    /// A required value was absent from both the file and the environment.
    #[error("{0} is required: set it in the configuration file or in the environment")]
    Missing(String),
    /// A value was present but unusable.
    #[error("{field} is invalid: {detail}")]
    Invalid {
        /// Field name as the operator would write it.
        field: String,
        /// Why it was rejected.
        detail: String,
    },
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    #[serde(default)]
    server: FileServer,
    #[serde(default)]
    discord: FileDiscord,
    #[serde(default)]
    chat: FileChat,
    #[serde(default)]
    providers: Vec<FileProvider>,
    #[serde(default)]
    auth: FileAuth,
    #[serde(default)]
    ingest: FileIngest,
    #[serde(default)]
    channels: Vec<FileChannel>,
    #[serde(default)]
    elevenlabs: FileElevenLabs,
    #[serde(default)]
    wit: FileWit,
    #[serde(default)]
    local_tts: FileLocalTts,
    #[serde(default)]
    conversation: ConversationConfig,
    #[serde(default)]
    read_aloud: ReadAloudConfig,
    #[serde(default)]
    speakable: SpeakableConfig,
    #[serde(default)]
    render: RenderConfig,
    #[serde(default)]
    owner: FileOwner,
    #[serde(default)]
    storage: FileStorage,
    #[serde(default)]
    summaries: FileSummaries,
    #[serde(default)]
    replay: FileReplay,
    /// `#208 persistent-cache`. `None` when the table is absent, which is not `enabled = false`.
    message_cache: Option<FileMessageCache>,
    #[serde(default)]
    documents: FileDocuments,
}

/// `[documents]` as written. `#628 documents-index-server`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileDocuments {
    github_token_file: Option<String>,
    github_token_files: Option<BTreeMap<String, String>>,
    github_allowed_repositories: Option<Vec<String>>,
    #[serde(default)]
    github_token_command: Vec<String>,
    github_token_helper_fallbacks: Option<Vec<String>>,
    #[serde(default)]
    github_token_helper_denylist: Vec<String>,
    github_raw_base: Option<String>,
    https_proxy: Option<String>,
    #[serde(default)]
    paste_url_prefixes: Vec<String>,
    #[serde(default)]
    paste_command: Vec<String>,
    max_cached_documents: Option<i64>,
    max_cached_bytes: Option<i64>,
    index_path: Option<String>,
}

/// `[message_cache]` as written. Integers are read wide so that an out-of-range value is refused
/// with its range named, rather than as a type error that does not say what would be accepted.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileMessageCache {
    enabled: Option<bool>,
    serve: Option<bool>,
    path: Option<String>,
    max_days: Option<i64>,
    max_megabytes: Option<i64>,
    backfill: Option<CacheBackfill>,
    recent_days: Option<i64>,
    rewalk_hot_hours: Option<i64>,
    rewalk_hot_minutes: Option<i64>,
    rewalk_recent_hours: Option<i64>,
    full_reads_per_minute: Option<i64>,
    full_cycle_hours: Option<i64>,
    timeline_fallback_ms: Option<i64>,
    #[serde(default)]
    channel: Vec<FileCacheChannel>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileCacheChannel {
    id: String,
    max_days: i64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileReplay {
    enabled: Option<bool>,
    max_chars: Option<usize>,
    max_turns: Option<usize>,
    transport: Option<String>,
    bridge_fetches_profile: Option<bool>,
    tool_results: Option<bool>,
    tool_max_chars: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileServer {
    bind: Option<String>,
    // `public_url` is the same setting under the name `vibe-talk pair-link` documents
    // (`#369 pairing-link`); naming both is refused as a duplicate.
    #[serde(alias = "public_url")]
    public_base_url: Option<String>,
    timezone: Option<String>,
    app_name: Option<String>,
    short_name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileDiscord {
    provider_name: Option<String>,
    thread_api: Option<crate::threads::ThreadApi>,
    bot_token: Option<Secret>,
    owner_user_id: Option<String>,
    guild_id: Option<String>,
    coding_agent_user_ids: Option<Vec<String>>,
    api_base: Option<String>,
    request_timeout_seconds: Option<u64>,
    default_fetch_limit: Option<u16>,
    max_fetch_limit: Option<u16>,
    max_count_scan: Option<u32>,
    live_poll_seconds: Option<u64>,
    channel_registration: Option<bool>,
    upstream_read_marks: Option<bool>,
    markup: Option<crate::render::Markup>,
    max_post_chars: Option<usize>,
    max_post_bytes: Option<usize>,
    recent_view: Option<RecentView>,
    recent_view_shadow: Option<bool>,
    range_reads: Option<bool>,
    id_reads: Option<bool>,
    head_reads: Option<bool>,
    recent_many_reads: Option<bool>,
    thread_reads: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileChat {
    default_fetch_limit: Option<u16>,
    max_fetch_limit: Option<u16>,
    max_count_scan: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileProvider {
    key: String,
    kind: String,
    name: Option<String>,
    api_base: Option<String>,
    token: Option<Secret>,
    owner_user_id: Option<String>,
    // Discord-protocol providers only: the server their channels live in, for a message's link.
    guild_id: Option<String>,
    // Slack providers only: the workspace's own address, for a message's permalink.
    workspace_url: Option<String>,
    // Slack providers only: the most requests of each Web API method a minute.
    calls_per_minute: Option<std::collections::BTreeMap<String, u32>>,
    coding_agent_user_ids: Option<Vec<String>>,
    request_timeout_seconds: Option<u64>,
    live_poll_seconds: Option<u64>,
    backfill_requests_per_minute: Option<i64>,
    channel_registration: Option<bool>,
    max_post_chars: Option<usize>,
    max_post_bytes: Option<usize>,
    // Discord-protocol providers only.
    thread_api: Option<crate::threads::ThreadApi>,
    upstream_read_marks: Option<bool>,
    markup: Option<crate::render::Markup>,
    // Discord-protocol providers with `thread_api = "bridge"` only.
    recent_view: Option<RecentView>,
    recent_view_shadow: Option<bool>,
    range_reads: Option<bool>,
    id_reads: Option<bool>,
    head_reads: Option<bool>,
    recent_many_reads: Option<bool>,
    thread_reads: Option<bool>,
    // Slack providers only.
    registered_channels_writable: Option<bool>,
    channel_discovery: Option<bool>,
    upstream_clear: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileAuth {
    read_token: Option<Secret>,
    write_token: Option<Secret>,
    voice_token: Option<Secret>,
    test_token: Option<Secret>,
    test_token_kill_file: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileIngest {
    token: Option<Secret>,
    relist_seconds: Option<u64>,
    refresh_seconds: Option<u64>,
    relist_threads: Option<usize>,
    #[serde(default)]
    tail_command: Vec<String>,
    #[serde(default)]
    tail_channels: Vec<String>,
    tail_state_file: Option<String>,
    tail_initial_catchup: Option<String>,
    tail_channels_refresh_seconds: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileChannel {
    id: String,
    label: String,
    #[serde(default)]
    writable: bool,
    provider: Option<String>,
}

/// `[local_tts]` as written. No secret exists to refuse: a loopback URL
/// and a voice name are all this section holds.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileLocalTts {
    endpoint: Option<String>,
    voice: Option<String>,
    speed: Option<f64>,
}

/// `[wit]` as written. `token` is declared only to be REFUSED by name: a
/// secret does not belong inline (the `summaries.llm` rule), so it is typed
/// as a raw value the refusal never has to hold or print.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileWit {
    token_file: Option<String>,
    token: Option<toml::Value>,
    voice: Option<String>,
    speed: Option<f64>,
    api_base: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileElevenLabs {
    agent_id: Option<String>,
    api_key: Option<Secret>,
    api_base: Option<String>,
    voice_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileSummaries {
    threshold_chars: Option<usize>,
    target_chars: Option<usize>,
    context_messages: Option<usize>,
    model: Option<String>,
    /// DEPRECATED and selects nothing. Still declared so that a configuration naming it gets the
    /// refusal in [`summaries_config`] rather than `deny_unknown_fields`' "unknown field
    /// `backend`", which reads as "this binary is too old" and sends the operator to a rollback.
    backend: Option<String>,
    max_per_socket: Option<usize>,
    socket_idle_seconds: Option<u64>,
    reply_timeout_seconds: Option<u64>,
    thread_naming_interval_seconds: Option<u64>,
    catchup_window_messages: Option<usize>,
    catchup_warmup_files: Option<Vec<String>>,
    catchup_glossaries: Option<Vec<FileChannelGlossary>>,
    catchup_warmup_max_chars: Option<usize>,
    catchup_unknown_terms_log: Option<bool>,
    wtf_lookup_log: Option<bool>,
    wtf_probe: Option<bool>,
    daily_channels: Option<Vec<String>>,
    daily_max_messages: Option<usize>,
    daily_glossary_terms: Option<usize>,
    daily_ask_coding_agent: Option<bool>,
    daily_definition_request_channels: Option<Vec<String>>,
    daily_definition_request_envelopes: Option<usize>,
    llm: Option<FileLlm>,
}

/// One `[[summaries.catchup_glossaries]]` table as written. See [`ChannelGlossary`].
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileChannelGlossary {
    channels: Option<Vec<String>>,
    files: Option<Vec<String>>,
}

/// `[summaries.llm]` as written. See [`LlmConfig`].
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileLlm {
    backend: Option<LlmBackend>,
    dialect: Option<LlmDialect>,
    base_url: Option<String>,
    model: Option<String>,
    reasoning_effort: Option<ReasoningEffort>,
    project: Option<String>,
    region: Option<String>,
    api_key_file: Option<String>,
    bearer_token_file: Option<String>,
    bearer_token_command: Option<Vec<String>>,
    client_identity_file: Option<String>,
    ca_bundle_file: Option<String>,
    extra_headers: Option<BTreeMap<String, String>>,
    models: Option<FileKindModels>,
    claude_program: Option<String>,
    codex_program: Option<String>,
    muse_program: Option<String>,
    backends: Option<Vec<FileLlm>>,
    pool_size: Option<u32>,
    recycle_turns: Option<u64>,
    recycle_tokens: Option<u64>,
    effort: Option<String>,
    max_tokens: Option<u32>,
    timeout_secs: Option<u64>,
    requests_per_minute: Option<u32>,
    burst: Option<u32>,
    fallback_cooldown_seconds: Option<u64>,
    /// Declared only to be REFUSED by name: a secret does not belong inline. Typed as a raw value
    /// so the refusal never has to parse, hold or print it.
    api_key: Option<toml::Value>,
    /// As `api_key`.
    bearer_token: Option<toml::Value>,
}

/// One `[summaries.llm.models]` value as written: a name or an ordered chain. `#1564`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum FileChain {
    One(String),
    Many(Vec<String>),
}

/// `[summaries.llm.models]` as written. See [`KindModels`].
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileKindModels {
    message: Option<FileChain>,
    thread_name: Option<FileChain>,
    digest: Option<FileChain>,
    side_agent: Option<FileChain>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileStorage {
    path: Option<String>,
    max_conversations: Option<u16>,
    max_turns_per_conversation: Option<u16>,
    max_summaries: Option<u32>,
    max_dismissals: Option<u32>,
    retain_days: Option<u16>,
    summary_retain_days: Option<u16>,
}

/// Default bind address: every interface inside a container, port 8080.
const DEFAULT_BIND: &str = "0.0.0.0:8080";
/// Default Discord API base.
pub const DEFAULT_DISCORD_API_BASE: &str = "https://discord.com/api/v10";
pub(crate) fn is_official_discord_api_base(api_base: &str) -> bool {
    reqwest::Url::parse(api_base)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .is_some_and(|host| matches!(host.as_str(), "discord.com" | "discordapp.com"))
}

/// Default Slack Web API base.
pub const DEFAULT_SLACK_API_BASE: &str = crate::slack::DEFAULT_SLACK_API_BASE;

/// Default ElevenLabs API base.
pub const DEFAULT_ELEVENLABS_API_BASE: &str = "https://api.elevenlabs.io/v1";
/// Default operator time zone.
///
/// UTC because it is the one zone that is right for nobody in particular and therefore cannot be
/// mistaken for a considered choice — an operator who leaves it alone hears the same instant
/// Discord reported, correctly labelled, rather than a plausible-looking local time from whichever
/// datacentre the container happens to run in.
pub const DEFAULT_TIMEZONE: &str = "UTC";
/// Default `[server] app_name`, and so `short_name` too: the name every deployment had before it
/// could choose one, so one that sets nothing serves exactly the manifest it always did.
/// `#343 pwa-app-name`.
pub const DEFAULT_APP_NAME: &str = "vibe-talk";
/// The longest `[server] app_name` or `short_name`, in characters. `#343 pwa-app-name`.
///
/// Room for any name a person would give an app, and still a bound: the name rides on every
/// client-config answer and into the page's title. A launcher shows about a dozen characters under
/// an icon and cuts the rest, which is a matter of display rather than something to refuse; one
/// limit for both keys, because `short_name` defaults to `app_name`.
pub const MAX_APP_NAME_CHARS: usize = 64;
const DEFAULT_FETCH_LIMIT: u16 = 50;
const DEFAULT_MAX_FETCH_LIMIT: u16 = 100;
const DEFAULT_PROVIDER_REQUEST_TIMEOUT_SECONDS: u64 = 20;
/// Default cost ceiling for a count: five Discord requests' worth.
const DEFAULT_MAX_COUNT_SCAN: u32 = 500;

impl Config {
    /// Read the configuration file at `path`, then apply process-environment overrides.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when the file cannot be read or parsed, or when the assembled
    /// configuration is incomplete or invalid.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.display().to_string(),
            source,
        })?;
        let env: BTreeMap<String, String> = std::env::vars().collect();
        Self::from_toml_and_env(&text, &env)
    }

    /// Assemble a configuration from TOML text plus an environment map.
    ///
    /// Environment values take precedence over file values, so a container can be given its
    /// secrets without ever writing them to disk.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when the text does not parse, a required value is absent, or a
    /// present value is unusable.
    pub fn from_toml_and_env(
        text: &str,
        env: &BTreeMap<String, String>,
    ) -> Result<Self, ConfigError> {
        let file: FileConfig = toml::from_str(text)?;
        let get = |key: &str| env.get(key).map(String::as_str).filter(|v| !v.is_empty());

        let bind_text = get(ENV_BIND)
            .map(str::to_owned)
            .or(file.server.bind)
            .unwrap_or_else(|| DEFAULT_BIND.to_owned());
        let bind = bind_text
            .parse::<SocketAddr>()
            .map_err(|e| ConfigError::Invalid {
                field: "server.bind".to_owned(),
                detail: format!("{bind_text:?} is not an address:port ({e})"),
            })?;

        let timezone_name = get(ENV_TIMEZONE)
            .map(str::to_owned)
            .or(file.server.timezone)
            .unwrap_or_else(|| DEFAULT_TIMEZONE.to_owned());
        let timezone =
            crate::clock::zone(&timezone_name).map_err(|detail| ConfigError::Invalid {
                field: "server.timezone".to_owned(),
                detail,
            })?;

        // `#343 pwa-app-name`. The short name follows the name unless it is set itself, from
        // either place: a deployment that names its app once gets that name under the icon too.
        let app_name = get(ENV_APP_NAME)
            .map(str::to_owned)
            .or(file.server.app_name)
            .unwrap_or_else(|| DEFAULT_APP_NAME.to_owned());
        validate_app_name("server.app_name", &app_name)?;
        let app_short_name = get(ENV_APP_SHORT_NAME)
            .map(str::to_owned)
            .or(file.server.short_name)
            .unwrap_or_else(|| app_name.clone());
        validate_app_name("server.short_name", &app_short_name)?;

        let FileConfig {
            discord: file_discord,
            chat: file_chat,
            providers: file_providers,
            ..
        } = file;
        let chat = chat_limits(&file_chat, &file_discord)?;
        let mut providers = Vec::new();
        if let Some(legacy) =
            legacy_discord_provider(file_discord, &get, !file_providers.is_empty())?
        {
            providers.push(legacy);
        }
        for entry in file_providers {
            let provider = provider_entry(entry, &get)?;
            if providers
                .iter()
                .any(|p: &ProviderConfig| p.key == provider.key)
            {
                return Err(ConfigError::Invalid {
                    field: "providers.key".to_owned(),
                    detail: format!("{:?} names two providers", provider.key),
                });
            }
            providers.push(provider);
        }

        let read_token = get(ENV_READ_TOKEN)
            .map(Secret::new)
            .or(file.auth.read_token)
            .ok_or_else(|| ConfigError::Missing("auth.read_token".to_owned()))?;
        let write_token = get(ENV_WRITE_TOKEN)
            .map(Secret::new)
            .or(file.auth.write_token)
            .ok_or_else(|| ConfigError::Missing("auth.write_token".to_owned()))?;
        check_token_strength("auth.read_token", &read_token)?;
        check_token_strength("auth.write_token", &write_token)?;
        if read_token == write_token {
            return Err(ConfigError::Invalid {
                field: "auth.write_token".to_owned(),
                detail: "must differ from auth.read_token, or the read scope grants posting"
                    .to_owned(),
            });
        }
        let voice_token = get(ENV_VOICE_TOKEN)
            .map(Secret::new)
            .or(file.auth.voice_token);
        if let Some(token) = voice_token.as_ref() {
            check_token_strength("auth.voice_token", token)?;
            if token == &read_token || token == &write_token {
                return Err(ConfigError::Invalid {
                    field: "auth.voice_token".to_owned(),
                    detail: "must differ from both API tokens, or the voice scope grants reading \
                             or posting"
                        .to_owned(),
                });
            }
        }
        let test_token = get(ENV_TEST_TOKEN)
            .map(Secret::new)
            .or(file.auth.test_token)
            .map(|token| -> Result<TestCredential, ConfigError> {
                check_token_strength("auth.test_token", &token)?;
                if token == read_token || token == write_token {
                    return Err(ConfigError::Invalid {
                        field: "auth.test_token".to_owned(),
                        detail: "must differ from both API tokens, or the test scope grants \
                                 reading as the owner or posting"
                            .to_owned(),
                    });
                }
                if Some(&token) == voice_token.as_ref() {
                    return Err(ConfigError::Invalid {
                        field: "auth.test_token".to_owned(),
                        detail: "must differ from auth.voice_token, or the test credential \
                                 opens the voice-socket relay"
                            .to_owned(),
                    });
                }
                let kill_raw = get(ENV_TEST_TOKEN_KILL_FILE)
                    .map(|value| value.to_string())
                    .or_else(|| file.auth.test_token_kill_file.clone());
                let kill_file = match kill_raw.as_deref() {
                    Some(raw) if std::path::Path::new(raw).is_absolute() => {
                        // The parent must exist at load: a kill file in a
                        // directory that is not there can never be created,
                        // so the switch would silently never fire.
                        let path = std::path::PathBuf::from(raw);
                        match path.parent() {
                            Some(parent) if parent.is_dir() => {}
                            _ => {
                                return Err(ConfigError::Invalid {
                                    field: "auth.test_token_kill_file".to_owned(),
                                    detail: "its parent directory does not exist, so the \
                                             kill file could never be created"
                                        .to_owned(),
                                });
                            }
                        }
                        Some(path)
                    }
                    Some(_) => {
                        return Err(ConfigError::Invalid {
                            field: "auth.test_token_kill_file".to_owned(),
                            detail: "must be an absolute path".to_owned(),
                        });
                    }
                    None => None,
                };
                Ok(TestCredential { token, kill_file })
            })
            .transpose()?;
        if test_token.is_none()
            && (get(ENV_TEST_TOKEN_KILL_FILE).is_some() || file.auth.test_token_kill_file.is_some())
        {
            return Err(ConfigError::Invalid {
                field: "auth.test_token_kill_file".to_owned(),
                detail: "names a kill file but no auth.test_token is configured; the switch \
                         would silently do nothing"
                    .to_owned(),
            });
        }
        let ingest_token = get(ENV_INGEST_TOKEN).map(Secret::new).or(file.ingest.token);
        if let (Some(test), Some(ingest)) = (test_token.as_ref(), ingest_token.as_ref()) {
            if &test.token == ingest {
                return Err(ConfigError::Invalid {
                    field: "auth.test_token".to_owned(),
                    detail: "must differ from ingest.token, or the test credential is \
                             accepted on the live-ingest routes"
                        .to_owned(),
                });
            }
        }
        if let Some(token) = ingest_token.as_ref() {
            check_token_strength("ingest.token", token)?;
            if token == &read_token || token == &write_token || Some(token) == voice_token.as_ref()
            {
                return Err(ConfigError::Invalid {
                    field: "ingest.token".to_owned(),
                    detail: "must differ from both API tokens, because an adapter credential has \
                             no browser read or write scope"
                        .to_owned(),
                });
            }
        }
        // `#452 slack-live-ingest`. The relist reads every channel a provider's stream feeds
        // once an interval, forever, so its floor is a rate limit's and its ceiling a day's.
        let relist_seconds = file.ingest.relist_seconds.unwrap_or(0);
        if relist_seconds != 0
            && !(MIN_RELIST_SECONDS..=MAX_RELIST_SECONDS).contains(&relist_seconds)
        {
            return Err(ConfigError::Invalid {
                field: "ingest.relist_seconds".to_owned(),
                detail: format!(
                    "must be 0 (off) or from {MIN_RELIST_SECONDS} to {MAX_RELIST_SECONDS} seconds"
                ),
            });
        }
        let refresh_seconds = file.ingest.refresh_seconds.unwrap_or(3600);
        if !(45..=86_400).contains(&refresh_seconds) {
            return Err(ConfigError::Invalid {
                field: "ingest.refresh_seconds".to_owned(),
                detail:
                    "must be from 45 seconds to a day; push is primary, so an hour is the default"
                        .to_owned(),
            });
        }
        let relist_threads = file.ingest.relist_threads.unwrap_or(DEFAULT_RELIST_THREADS);
        if relist_threads > MAX_RELIST_THREADS {
            return Err(ConfigError::Invalid {
                field: "ingest.relist_threads".to_owned(),
                detail: format!("must be from 0 to {MAX_RELIST_THREADS}"),
            });
        }
        // `#709 vt-live-tail-rust`. The in-server tail: the command is an argv template, never
        // a shell line, and both placeholders are required so this server really chooses the
        // channels and the resume position (the retired adapter's rule).
        let tail_command = file.ingest.tail_command.clone();
        if !tail_command.is_empty() {
            if tail_command.iter().any(|arg| arg.is_empty()) {
                return Err(ConfigError::Invalid {
                    field: "ingest.tail_command".to_owned(),
                    detail: "holds an empty argument; remove it".to_owned(),
                });
            }
            let joined = tail_command.join("\0");
            for placeholder in ["{channels}", "{catchup}"] {
                if !joined.contains(placeholder) {
                    return Err(ConfigError::Invalid {
                        field: "ingest.tail_command".to_owned(),
                        detail: format!(
                            "must contain {placeholder} in some argument, so the server chooses \
                             the channels and the resume position"
                        ),
                    });
                }
            }
        }
        let mut tail_channels: Vec<String> = Vec::new();
        for raw in &file.ingest.tail_channels {
            let id = raw.trim().to_owned();
            if !crate::slack::ids::is_conversation_id(&id) {
                return Err(ConfigError::Invalid {
                    field: "ingest.tail_channels".to_owned(),
                    detail: format!(
                        "{raw:?} is not a conversation id such as C0123ABCD; name conversations, \
                         not channel ids with a thread"
                    ),
                });
            }
            if !tail_channels.contains(&id) {
                tail_channels.push(id);
            }
        }
        tail_channels.sort_unstable();
        let tail_initial_catchup = file
            .ingest
            .tail_initial_catchup
            .clone()
            .unwrap_or_else(|| DEFAULT_TAIL_INITIAL_CATCHUP.to_owned());
        if tail_initial_catchup != "none" && tail_initial_catchup != "oldest" {
            return Err(ConfigError::Invalid {
                field: "ingest.tail_initial_catchup".to_owned(),
                detail: "must be \"none\" (from now) or \"oldest\"".to_owned(),
            });
        }
        let tail_channels_refresh_seconds = file
            .ingest
            .tail_channels_refresh_seconds
            .unwrap_or(DEFAULT_TAIL_CHANNELS_REFRESH_SECONDS);
        if tail_channels_refresh_seconds < MIN_TAIL_CHANNELS_REFRESH_SECONDS {
            return Err(ConfigError::Invalid {
                field: "ingest.tail_channels_refresh_seconds".to_owned(),
                detail: format!("must be at least {MIN_TAIL_CHANNELS_REFRESH_SECONDS} seconds"),
            });
        }
        let tail_state_file = match file
            .ingest
            .tail_state_file
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            None => None,
            Some(raw) if Path::new(raw).is_absolute() => Some(PathBuf::from(raw)),
            Some(raw) => {
                return Err(ConfigError::Invalid {
                    field: "ingest.tail_state_file".to_owned(),
                    detail: format!("{raw} is relative; give an absolute path"),
                })
            }
        };
        if tail_state_file.is_some() && tail_command.is_empty() {
            return Err(ConfigError::Invalid {
                field: "ingest.tail_state_file".to_owned(),
                detail: "names a resume file but ingest.tail_command is empty; set the command \
                         or remove the file"
                    .to_owned(),
            });
        }
        // Full pushed EVENTS and polling remain mutually exclusive PER CHANNEL: the event route
        // refuses a polled provider's channels below. The token may nevertheless coexist with a
        // polling provider because `/live/hints` carries no message — it wakes that provider's
        // one authoritative cursor, so there is still exactly one producer.

        let channels = match get(ENV_CHANNELS) {
            Some(spec) => parse_channel_spec(spec)?,
            None => file
                .channels
                .into_iter()
                .map(|c| ChannelInfo {
                    id: ChannelId(c.id),
                    label: c.label,
                    writable: c.writable,
                    // Configuration carries no alias: the operator's local name lives in the
                    // store, and `crate::ops` overlays it. `#39 channel-alias`.
                    alias: None,
                    // From the file, so not removable from the app.
                    added: false,
                    provider: c.provider,
                    // The entry's own `writable`, whatever any provider's policy for channels
                    // added in the app. `#374 registered-writable-follows-policy`.
                    write_source: Some(crate::model::WriteSource::Configuration),
                })
                .collect(),
        };
        let channels = resolve_channel_providers(channels, &providers)?;
        validate_channels(&channels)?;
        let speakable = speakable_checked(SpeakableConfig {
            enabled: match get(ENV_SPEAKABLE) {
                None => file.speakable.enabled,
                Some(raw) => switch(raw, "speakable.enabled")?,
            },
            internal_link_hosts: file.speakable.internal_link_hosts.clone(),
        })?;

        let storage = storage_config(get(ENV_STORAGE_PATH), file.storage)?;
        // `#709 vt-live-tail-rust`. A tail with no named resume file keeps its position beside
        // the store; with neither, there is nowhere durable to keep it, so starting would
        // silently replay or skip on every restart.
        let tail_state_file = if !tail_command.is_empty() && tail_state_file.is_none() {
            match storage.path.as_deref().and_then(Path::parent) {
                Some(directory) => Some(directory.join("live-tail.json")),
                None => {
                    return Err(ConfigError::Invalid {
                        field: "ingest.tail_state_file".to_owned(),
                        detail: "is required when ingest.tail_command is set and storage.path \
                                 is unset; give an absolute path for the resume position"
                            .to_owned(),
                    })
                }
            }
        } else {
            tail_state_file
        };
        let message_cache = message_cache_config(
            file.message_cache.unwrap_or_default(),
            storage.path.as_deref(),
        )?;
        let summaries = summaries_config(
            get(ENV_SUMMARY_MODEL),
            get(ENV_SUMMARY_BACKEND),
            file.summaries,
        )?;
        let read_aloud_backend = match get(ENV_READ_ALOUD_BACKEND) {
            None => file.read_aloud.backend,
            Some("browser") => ReadAloudBackend::Browser,
            Some("elevenlabs") => ReadAloudBackend::ElevenLabs,
            Some("conversation") => ReadAloudBackend::Conversation,
            Some("wit") => ReadAloudBackend::Wit,
            Some("local") => ReadAloudBackend::Local,
            Some(other) => {
                return Err(ConfigError::Invalid {
                    field: "read_aloud.backend".to_owned(),
                    detail: format!(
                    "unknown backend {other:?}; choose browser, elevenlabs, conversation, wit, or local"
                ),
                })
            }
        };
        let wit = wit_config(
            file.wit,
            get(ENV_WIT_TOKEN_FILE),
            get(ENV_WIT_VOICE),
            get(ENV_WIT_API_BASE),
            read_aloud_backend == ReadAloudBackend::Wit
                || file.read_aloud.fallback.contains(&ReadAloudBackend::Wit),
        )?;
        let local_tts = local_tts_config(
            file.local_tts,
            get(ENV_LOCAL_TTS_ENDPOINT),
            get(ENV_LOCAL_TTS_VOICE),
        )?;
        let conversation = speech_hold_checked(file.conversation)?;
        let replay = replay_config(
            [
                get(ENV_REPLAY_ENABLED),
                get(ENV_REPLAY_MAX_CHARS),
                get(ENV_REPLAY_MAX_TURNS),
                get(ENV_REPLAY_TRANSPORT),
            ],
            file.replay,
        )?;

        Ok(Self {
            bind,
            public_base_url: get(ENV_PUBLIC_BASE_URL)
                .map(str::to_owned)
                .or(file.server.public_base_url),
            timezone,
            app_name,
            app_short_name,
            chat,
            providers,
            auth: AuthConfig {
                read_token,
                write_token,
                voice_token,
                test_token,
            },
            ingest: IngestConfig {
                token: ingest_token,
                relist_seconds,
                relist_threads,
                refresh_seconds,
                tail_command,
                tail_channels,
                tail_state_file,
                tail_initial_catchup,
                tail_channels_refresh_seconds,
            },
            channels,
            read_aloud: ReadAloudConfig {
                backend: read_aloud_backend,
                websocket_url: file.read_aloud.websocket_url,
                websocket_token_file: file.read_aloud.websocket_token_file,
                websocket_ca_file: file.read_aloud.websocket_ca_file,
                fallback: fallback_checked(file.read_aloud.fallback, read_aloud_backend)?,
            },
            speakable,
            render: render_checked(file.render)?,
            owner: owner_config(file.owner)?,
            elevenlabs: ElevenLabsConfig {
                agent_id: get(ENV_ELEVENLABS_AGENT_ID)
                    .map(str::to_owned)
                    .or(file.elevenlabs.agent_id),
                api_key: get(ENV_ELEVENLABS_API_KEY)
                    .map(Secret::new)
                    .or(file.elevenlabs.api_key),
                api_base: get(ENV_ELEVENLABS_API_BASE)
                    .map(str::to_owned)
                    .or(file.elevenlabs.api_base)
                    .unwrap_or_else(|| DEFAULT_ELEVENLABS_API_BASE.to_owned()),
                voice_id: get(ENV_ELEVENLABS_VOICE_ID)
                    .map(str::to_owned)
                    .or(file.elevenlabs.voice_id),
            },
            wit,
            local_tts,
            conversation,
            storage,
            summaries,
            replay,
            message_cache,
            documents: documents_config(file.documents, proxy_from_env(env))?,
        })
    }
}

/// The proxy the server environment names, in the standard order
/// (`HTTPS_PROXY`, `https_proxy`, `HTTP_PROXY`, `http_proxy`), trimmed, or
/// `None` when it names none. An unusable address names none: the
/// environment is shared with other tools, and a value they tolerate must
/// not stop this server starting (`#2634`).
fn proxy_from_env(env: &BTreeMap<String, String>) -> Option<String> {
    for name in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
        if let Some(value) = env.get(name) {
            let value = value.trim().to_owned();
            if !value.is_empty() && reqwest::Proxy::https(&value).is_ok() {
                return Some(value);
            }
        }
    }
    None
}

/// Which proxy the documents fetcher uses: the file setting when it set
/// one, else the environment's (`#2634`).
fn choose_documents_proxy(file: Option<String>, env: Option<String>) -> Option<String> {
    file.or(env)
}

/// Resolve and check `[documents]`. `#628 documents-index-server`.
///
/// # Errors
///
/// [`ConfigError::Invalid`] naming the field to fix.
fn documents_config(
    file: FileDocuments,
    env_proxy: Option<String>,
) -> Result<DocumentsConfig, ConfigError> {
    let invalid = |field: &str, detail: String| ConfigError::Invalid {
        field: format!("documents.{field}"),
        detail,
    };
    let defaults = DocumentsConfig::default();
    let path = |field: &str, value: Option<String>| -> Result<Option<PathBuf>, ConfigError> {
        match value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()) {
            None => Ok(None),
            Some(v) if PathBuf::from(&v).is_absolute() => Ok(Some(PathBuf::from(v))),
            Some(v) => Err(invalid(
                field,
                format!("{v} is relative; give an absolute path"),
            )),
        }
    };
    if !file.paste_command.is_empty() {
        // A standalone `--` argument must precede the argument holding `{}`.
        let placeholder = file.paste_command.iter().position(|arg| arg.contains("{}"));
        let dashdash = file.paste_command.iter().position(|arg| arg == "--");
        if placeholder.is_none() || dashdash.is_none_or(|d| placeholder.is_some_and(|p| d > p)) {
            return Err(invalid(
                "paste_command",
                "must contain {} for the paste id with a standalone -- argument before it"
                    .to_owned(),
            ));
        }
        if file.paste_url_prefixes.is_empty() {
            return Err(invalid(
                "paste_command",
                "names a fetcher but no paste_url_prefixes recognise any paste".to_owned(),
            ));
        }
    }
    let ranged = |field: &str, value: Option<i64>, default: usize| -> Result<usize, ConfigError> {
        match value {
            None => Ok(default),
            Some(v) if (1..=1_000_000_000).contains(&v) => {
                usize::try_from(v).map_err(|_| invalid(field, "too large".to_owned()))
            }
            Some(v) => Err(invalid(
                field,
                format!("{v} is out of range; give at least 1"),
            )),
        }
    };
    if [
        file.github_token_file.is_some(),
        file.github_token_files.is_some(),
        !file.github_token_command.is_empty(),
    ]
    .into_iter()
    .filter(|set| *set)
    .count()
        > 1
    {
        return Err(invalid(
            "github_token_command",
            "set only one of github_token_file, github_token_files, or github_token_command"
                .to_owned(),
        ));
    }
    let mut owner_files = BTreeMap::new();
    for (owner, value) in file.github_token_files.unwrap_or_default() {
        if !crate::documents::valid_repository_part(&owner) {
            return Err(invalid(
                "github_token_files",
                "expected an owner name".to_owned(),
            ));
        }
        let token_path = path("github_token_files", Some(value))?.ok_or_else(|| {
            invalid(
                "github_token_files",
                "expected a nonempty absolute path".to_owned(),
            )
        })?;
        if owner_files
            .insert(owner.to_ascii_lowercase(), token_path)
            .is_some()
        {
            return Err(invalid(
                "github_token_files",
                "duplicate owner name".to_owned(),
            ));
        }
    }
    let allowed_repositories = file
        .github_allowed_repositories
        .map(|entries| {
            entries
                .into_iter()
                .map(|entry| {
                    let valid = entry.split_once('/').is_some_and(|(owner, repo)| {
                        crate::documents::valid_repository_part(owner)
                            && crate::documents::valid_repository_part(repo)
                    });
                    if !valid {
                        return Err(invalid(
                            "github_allowed_repositories",
                            "expected owner/repository".to_owned(),
                        ));
                    }
                    Ok(entry.to_ascii_lowercase())
                })
                .collect::<Result<BTreeSet<_>, _>>()
        })
        .transpose()?;
    let helper_fallbacks = match file.github_token_helper_fallbacks {
        None => None,
        Some(list) => {
            let mut fallbacks = Vec::new();
            for entry in list {
                let entry = entry.trim().to_owned();
                if entry.is_empty() {
                    return Err(invalid(
                        "github_token_helper_fallbacks",
                        "an entry is empty; name a helper program or drop the entry".to_owned(),
                    ));
                }
                fallbacks.push(PathBuf::from(entry));
            }
            Some(fallbacks)
        }
    };
    Ok(DocumentsConfig {
        github_token_file: path("github_token_file", file.github_token_file)?,
        github_token_files: owner_files,
        github_allowed_repositories: allowed_repositories,
        github_token_command: file.github_token_command,
        github_token_helper_fallbacks: helper_fallbacks,
        github_token_helper_denylist: file
            .github_token_helper_denylist
            .iter()
            .map(|entry| entry.trim().to_owned())
            .filter(|entry| !entry.is_empty())
            .collect(),
        github_raw_base: file
            .github_raw_base
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty()),
        https_proxy: {
            let from_file = match file.https_proxy {
                None => None,
                Some(v) => {
                    let v = v.trim().to_owned();
                    if v.is_empty() {
                        None
                    } else if reqwest::Proxy::https(&v).is_err() {
                        return Err(invalid(
                            "https_proxy",
                            format!("{v} is not a usable proxy address"),
                        ));
                    } else {
                        Some(v)
                    }
                }
            };
            choose_documents_proxy(from_file, env_proxy)
        },
        paste_url_prefixes: file.paste_url_prefixes,
        paste_command: file.paste_command,
        max_cached_documents: ranged(
            "max_cached_documents",
            file.max_cached_documents,
            defaults.max_cached_documents,
        )?,
        max_cached_bytes: ranged(
            "max_cached_bytes",
            file.max_cached_bytes,
            defaults.max_cached_bytes,
        )?,
        index_path: path("index_path", file.index_path)?,
    })
}

/// Resolve and check `[wit]`. `#552 wit-tts-provider`.
///
/// An inline token is refused by name, as in [`llm_config`]: the token
/// belongs in a file only this server reads, named by `token_file` (or by
/// [`ENV_WIT_TOKEN_FILE`], which wins). A named file that cannot be read
/// or holds nothing stops startup: the operator named it, and starting
/// without it would surface later as a read that fails in the browser.
/// No file named at all is not an error here — reading then refuses
/// loudly, naming `wit.token_file`, as an unwired ElevenLabs key does.
///
/// # Errors
///
/// [`ConfigError::Invalid`] naming the field to fix.
fn wit_config(
    file: FileWit,
    token_file_env: Option<&str>,
    voice_env: Option<&str>,
    api_base_env: Option<&str>,
    active: bool,
) -> Result<WitConfig, ConfigError> {
    let invalid = |field: &str, detail: String| ConfigError::Invalid {
        field: format!("wit.{field}"),
        detail,
    };
    if file.token.is_some() {
        return Err(invalid(
            "token",
            "a secret must not be written in the configuration file; put it in a file \
             readable only by this server and name that file with token_file"
                .to_owned(),
        ));
    }
    let text = |value: Option<String>| value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    let token_file = token_file_env
        .map(str::to_owned)
        .or_else(|| text(file.token_file));
    // The token file is read when Wit.ai is primary or a fallback:
    // a deployment reading through another voice is not stopped at
    // startup by a Wit.ai file it never uses. An inline token is refused
    // either way — a secret in the file is wrong whoever reads aloud.
    let token = match token_file.filter(|_| active) {
        None => None,
        Some(named) => {
            let path = PathBuf::from(&named);
            if !path.is_absolute() {
                return Err(invalid(
                    "token_file",
                    format!("{} is relative; give an absolute path", path.display()),
                ));
            }
            let read = std::fs::read_to_string(&path).map_err(|source| {
                invalid(
                    "token_file",
                    format!("{} could not be read: {source}", path.display()),
                )
            })?;
            let value = read.trim().to_owned();
            if value.is_empty() {
                return Err(invalid(
                    "token_file",
                    format!(
                        "{} holds no token; put the Wit.ai app token in it",
                        path.display()
                    ),
                ));
            }
            Some(Secret::new(value))
        }
    };
    if let Some(speed) = file.speed {
        if let Err(detail) = crate::wit::PACING.check(speed) {
            return Err(invalid("speed", detail));
        }
    }
    Ok(WitConfig {
        token,
        voice: voice_env.map(str::to_owned).or_else(|| text(file.voice)),
        speed: file.speed,
        api_base: api_base_env
            .map(str::to_owned)
            .or_else(|| text(file.api_base))
            .unwrap_or_else(|| DEFAULT_WIT_API_BASE.to_owned()),
    })
}

/// Check a read-aloud fallback list. `#563 read-aloud-fallback-chain`.
///
/// Refused, rather than silently tidied: a backend named twice (a list
/// that tries the same voice again after it just refused), the primary
/// named again among its own fallbacks, and the device voice anywhere
/// but last — it is the page's own reader, so nothing can follow it.
///
/// # Errors
///
/// [`ConfigError::Invalid`] naming `read_aloud.fallback`.
fn fallback_checked(
    fallback: Vec<ReadAloudBackend>,
    primary: ReadAloudBackend,
) -> Result<Vec<ReadAloudBackend>, ConfigError> {
    let invalid = |detail: String| ConfigError::Invalid {
        field: "read_aloud.fallback".to_owned(),
        detail,
    };
    let mut seen = vec![primary];
    for (index, backend) in fallback.iter().enumerate() {
        if seen.contains(backend) {
            return Err(invalid(format!(
                "{backend:?} is already in the chain; name each voice once, in the order to try them"
            )));
        }
        if *backend == ReadAloudBackend::Browser && index + 1 != fallback.len() {
            return Err(invalid(
                "the device voice (browser) can only be the last fallback: it is the \
                 reader's own device, so no server voice can follow it"
                    .to_owned(),
            ));
        }
        seen.push(*backend);
    }
    Ok(fallback)
}

/// Resolve and check `[local_tts]`. `#561 local-tts-provider`.
///
/// Only the pace is validated: an endpoint that does not answer is a
/// read-time failure with its own loud error, not a startup refusal, so a
/// deployment can start before its sidecar does.
///
/// # Errors
///
/// [`ConfigError::Invalid`] naming the field to fix.
fn local_tts_config(
    file: FileLocalTts,
    endpoint_env: Option<&str>,
    voice_env: Option<&str>,
) -> Result<LocalTtsConfig, ConfigError> {
    let text = |value: Option<String>| value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    if let Some(speed) = file.speed {
        if let Err(detail) = crate::local_tts::PACING.check(speed) {
            return Err(ConfigError::Invalid {
                field: "local_tts.speed".to_owned(),
                detail,
            });
        }
    }
    Ok(LocalTtsConfig {
        endpoint: endpoint_env
            .map(str::to_owned)
            .or_else(|| text(file.endpoint)),
        voice: voice_env.map(str::to_owned).or_else(|| text(file.voice)),
        speed: file.speed,
    })
}

/// Refuse a speech hold outside its bounds. `#512 voice-recap-private-stack`. Refused rather than
/// clamped, as every other bound here is: a level that silently became another is a hold nobody can
/// explain.
fn speech_hold_checked(
    conversation: ConversationConfig,
) -> Result<ConversationConfig, ConfigError> {
    if !SPEECH_HOLD_DBFS_RANGE.contains(&conversation.speech_hold_dbfs) {
        return Err(ConfigError::Invalid {
            field: "conversation.speech_hold_dbfs".to_owned(),
            detail: format!(
                "{} is outside {} to {} dBFS",
                conversation.speech_hold_dbfs,
                SPEECH_HOLD_DBFS_RANGE.start(),
                SPEECH_HOLD_DBFS_RANGE.end()
            ),
        });
    }
    if conversation.speech_hold_cap_seconds > SPEECH_HOLD_CAP_SECONDS_MAX {
        return Err(ConfigError::Invalid {
            field: "conversation.speech_hold_cap_seconds".to_owned(),
            detail: format!(
                "{} is longer than {SPEECH_HOLD_CAP_SECONDS_MAX} seconds; 0 turns the hold off",
                conversation.speech_hold_cap_seconds
            ),
        });
    }
    // `#553 voice-ws-relay-auth`: the server dials it, so it must be a URL the server can dial.
    if let Some(url) = conversation.relay_upstream.as_deref().map(str::trim) {
        if !(url.starts_with("ws://") || url.starts_with("wss://")) {
            return Err(ConfigError::Invalid {
                field: "conversation.relay_upstream".to_owned(),
                detail: format!("{url:?} is not an absolute ws:// or wss:// URL"),
            });
        }
    }
    Ok(conversation)
}

/// Resolve and check `[message_cache]`. `#208 persistent-cache`.
///
/// Every bound is refused rather than clamped, and `0` is refused rather than read as
/// "unlimited": a cache with no age or size limit is not something a typo should produce.
fn message_cache_config(
    file: FileMessageCache,
    storage_path: Option<&Path>,
) -> Result<MessageCacheConfig, ConfigError> {
    fn ranged(
        field: &str,
        value: i64,
        low: i64,
        high: i64,
        unit: &str,
    ) -> Result<i64, ConfigError> {
        if (low..=high).contains(&value) {
            Ok(value)
        } else {
            Err(ConfigError::Invalid {
                field: field.to_owned(),
                detail: format!(
                    "{value} is out of range; give {low} to {high} {unit} (0 is refused, not \
                     read as unlimited)"
                ),
            })
        }
    }
    let defaults = MessageCacheConfig::default();
    // `#2846 serve-off-upstream-first`: the cache is always on and always answers.
    // `enabled = false` is refused by name; either obsolete field at any other
    // value is warned about once and ignored.
    if file.enabled == Some(false) {
        return Err(ConfigError::Invalid {
            field: "message_cache.enabled".to_owned(),
            detail: "the message cache is always on; remove this field. To throw the copy \
                     away, erase it (DELETE /api/v1/message-cache), and bound it with \
                     max_days and max_megabytes"
                .to_owned(),
        });
    }
    if file.enabled == Some(true) {
        tracing::warn!(
            "message_cache.enabled is obsolete and ignored: the message cache is always on"
        );
    }
    if file.serve.is_some() {
        tracing::warn!(
            "message_cache.serve is obsolete and ignored: reads are always answered from \
             the message cache when it holds them"
        );
    }
    let path = file
        .path
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    if let Some(path) = &path {
        if !path.is_absolute() {
            return Err(ConfigError::Invalid {
                field: "message_cache.path".to_owned(),
                detail: format!("{} is relative; give an absolute path", path.display()),
            });
        }
        // Compared once `.` and `..` are resolved, so `/data/./s.sqlite3` is caught too. A
        // symbolic link is resolved when the cache opens, which checks again.
        let normalized = crate::cache::file::normalize_lexically;
        if storage_path.is_some_and(|store| normalized(store) == normalized(path)) {
            return Err(ConfigError::Invalid {
                field: "message_cache.path".to_owned(),
                detail: "is the same file as storage.path; the cache is a separate, disposable \
                         file, and erasing it must never touch the store"
                    .to_owned(),
            });
        }
    }
    let narrow = |value: i64| u16::try_from(value).unwrap_or(u16::MAX);
    let backfill = file.backfill.unwrap_or(defaults.backfill);
    let full = backfill == CacheBackfill::Full;
    // `#595 cache-full-history`. A full history keeps every day unless the table says otherwise,
    // and may say more than a year; its storage bound may be larger too.
    let max_days = match file.max_days {
        None if full => NO_AGE_LIMIT_DAYS,
        days => narrow(ranged(
            "message_cache.max_days",
            days.unwrap_or(i64::from(defaults.max_days)),
            1,
            if full { FULL_HISTORY_MAX_DAYS } else { 365 },
            "days",
        )?),
    };
    let max_megabytes = u32::try_from(ranged(
        "message_cache.max_megabytes",
        file.max_megabytes
            .unwrap_or(i64::from(defaults.max_megabytes)),
        16,
        if full {
            FULL_HISTORY_MAX_MEGABYTES
        } else {
            4096
        },
        "megabytes",
    )?)
    .unwrap_or(u32::MAX);
    let recent_days = match file.recent_days {
        Some(days) => narrow(ranged("message_cache.recent_days", days, 1, 365, "days")?),
        None if full => FULL_HISTORY_RECENT_DAYS,
        None => max_days,
    };
    let rewalk_hot_hours = narrow(ranged(
        "message_cache.rewalk_hot_hours",
        file.rewalk_hot_hours
            .unwrap_or(i64::from(defaults.rewalk_hot_hours)),
        1,
        168,
        "hours",
    )?);
    let wide = |value: i64| u32::try_from(value).unwrap_or(u32::MAX);
    let rewalk_hot_minutes = wide(ranged(
        "message_cache.rewalk_hot_minutes",
        file.rewalk_hot_minutes
            .unwrap_or(i64::from(defaults.rewalk_hot_minutes)),
        5,
        1440,
        "minutes",
    )?);
    let rewalk_recent_hours = wide(ranged(
        "message_cache.rewalk_recent_hours",
        file.rewalk_recent_hours
            .unwrap_or(i64::from(defaults.rewalk_recent_hours)),
        1,
        168,
        "hours",
    )?);
    let full_reads_per_minute = wide(ranged(
        "message_cache.full_reads_per_minute",
        file.full_reads_per_minute
            .unwrap_or(i64::from(defaults.full_reads_per_minute)),
        1,
        50,
        "reads a minute",
    )?);
    let full_cycle_hours = wide(ranged(
        "message_cache.full_cycle_hours",
        file.full_cycle_hours
            .unwrap_or(i64::from(defaults.full_cycle_hours)),
        24,
        144,
        "hours",
    )?);
    let timeline_fallback_ms = u64::try_from(ranged(
        "message_cache.timeline_fallback_ms",
        file.timeline_fallback_ms
            .unwrap_or(i64::try_from(defaults.timeline_fallback_ms).unwrap_or(i64::MAX)),
        1_000,
        60_000,
        "milliseconds",
    )?)
    .unwrap_or(u64::MAX);
    let mut channels: Vec<CacheChannelLimit> = Vec::new();
    for entry in file.channel {
        let id = entry.id.trim().to_owned();
        if id.is_empty() {
            return Err(ConfigError::Invalid {
                field: "message_cache.channel.id".to_owned(),
                detail: "is empty".to_owned(),
            });
        }
        if channels.iter().any(|limit| limit.id.as_str() == id) {
            return Err(ConfigError::Invalid {
                field: "message_cache.channel.id".to_owned(),
                detail: format!("{id:?} is listed twice"),
            });
        }
        let max_days = narrow(ranged(
            "message_cache.channel.max_days",
            entry.max_days,
            1,
            365,
            "days",
        )?);
        channels.push(CacheChannelLimit {
            id: ChannelId(id),
            max_days,
        });
    }
    Ok(MessageCacheConfig {
        path,
        max_days,
        max_megabytes,
        backfill,
        recent_days,
        rewalk_hot_hours,
        rewalk_hot_minutes,
        rewalk_recent_hours,
        full_reads_per_minute,
        full_cycle_hours,
        timeline_fallback_ms,
        channels,
    })
}

/// Resolve the `[replay]` section.
/// Read an environment value as a boolean, REFUSING anything that is neither.
///
/// Deliberately stricter than the `matches!(raw, "1" | "true" | …)` form used for `replay.enabled`,
/// and for a reason that only applies to a setting whose default is ON: under that form every
/// unrecognised spelling — `TRUE`, `enabled`, a stray quote — reads as false, so a typo silently
/// turns the feature off while the operator believes they turned it on. An operator reaching for
/// this switch is A/B-testing a voice agent, and a run that was quietly the wrong arm is worse
/// than a server that refused to start and said which value it could not read.
fn switch(raw: &str, field: &'static str) -> Result<bool, ConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => Err(ConfigError::Invalid {
            field: field.to_owned(),
            detail: format!("{other:?} is neither on nor off; write true or false"),
        }),
    }
}

fn replay_config(
    from_env: [Option<&str>; 4],
    file: FileReplay,
) -> Result<ReplayConfig, ConfigError> {
    let [enabled_env, chars_env, turns_env, transport_env] = from_env;
    let defaults = ReplayConfig::default();
    let number =
        |raw: Option<&str>, field: &'static str, from_file: Option<usize>, fallback| match raw {
            Some(text) => text
                .trim()
                .parse::<usize>()
                .map_err(|e| ConfigError::Invalid {
                    field: field.to_owned(),
                    detail: format!("{text:?} is not a whole number ({e})"),
                }),
            None => Ok(from_file.unwrap_or(fallback)),
        };
    let enabled = match enabled_env {
        Some(raw) => matches!(raw.trim(), "1" | "true" | "yes" | "on"),
        None => file.enabled.unwrap_or(defaults.enabled),
    };
    let max_chars = number(
        chars_env,
        "replay.max_chars",
        file.max_chars,
        defaults.policy.max_chars,
    )?;
    let max_turns = number(
        turns_env,
        "replay.max_turns",
        file.max_turns,
        defaults.policy.max_turns,
    )?;
    if max_chars == 0 || max_turns == 0 {
        // Zero is not "unlimited" and must not be readable as it. A budget of nothing produces an
        // empty replay on every call, which the page then correctly reports as "the agent starts
        // fresh" — a feature that is silently off while the setting says it is on.
        return Err(ConfigError::Invalid {
            field: if max_chars == 0 {
                "replay.max_chars".to_owned()
            } else {
                "replay.max_turns".to_owned()
            },
            detail: "must be at least 1. Zero is not 'no limit'; it is a replay that is always \
                     empty while the interface says resuming is on. Use replay.enabled = false."
                .to_owned(),
        });
    }
    let transport_text = transport_env.map(str::to_owned).or(file.transport);
    let transport = match transport_text {
        Some(text) => {
            crate::replay::Transport::parse(&text).ok_or_else(|| ConfigError::Invalid {
                field: "replay.transport".to_owned(),
                detail: format!(
                    "{text:?} is not a transport. Use \"contextual_update\" (the default) or \
                     \"client_data\"."
                ),
            })?
        }
        None => defaults.transport,
    };
    Ok(ReplayConfig {
        enabled,
        policy: crate::replay::ReplayPolicy {
            max_chars,
            max_turns,
        },
        transport,
        bridge_fetches_profile: file
            .bridge_fetches_profile
            .unwrap_or(defaults.bridge_fetches_profile),
        tool_results: file.tool_results.unwrap_or(defaults.tool_results),
        tool_max_chars: match file.tool_max_chars {
            Some(0) => {
                return Err(ConfigError::Invalid {
                    field: "replay.tool_max_chars".to_owned(),
                    detail: "must be at least 1. Zero is not 'no limit'. Use \
                             replay.tool_results = false."
                        .to_owned(),
                })
            }
            other => other.unwrap_or(defaults.tool_max_chars),
        },
    })
}

/// What `summaries.backend` does now that there is only one summariser.
///
/// Three outcomes, and the middle one is the reason this is not a blanket refusal:
///
/// * `"extractive"` — **refused.** That summariser was removed. Quietly promoting it to the agent
///   would start paying a vendor, and start sending other people's channel text to one, on a
///   deployment whose own configuration file says the opposite.
/// * `"elevenlabs_agent"` — **accepted, loudly.** One release ago this was the documented way to
///   ask for real summaries, so it is sitting in live configuration files right now, and refusing
///   it would stop those servers booting for no behavioural gain: it names exactly what they get.
///   A warning is not silent acceptance — the operator is told the key is dead and to delete it.
/// * anything else — refused as an unknown value, saying the key is deprecated so the reply to
///   "then what IS the right value?" is in the same sentence.
fn deprecated_backend(raw: &str) -> Result<(), ConfigError> {
    let refuse = |detail: String| ConfigError::Invalid {
        field: "summaries.backend".to_owned(),
        detail,
    };
    match raw.trim() {
        "extractive" => Err(refuse(
            "the extractive summariser was REMOVED. It truncated rather than comprehended, and \
             the page already shows a clamped prefix without it. Summaries now always come from \
             the ElevenLabs agent named in [elevenlabs]; a deployment with no credentials there \
             shows every long message as failed rather than as truncated. Delete this line."
                .to_owned(),
        )),
        "elevenlabs_agent" => {
            tracing::warn!(
                setting = "summaries.backend",
                env = ENV_SUMMARY_BACKEND,
                "summaries.backend IS DEPRECATED AND SELECTS NOTHING. It is being IGNORED. There \
                 is one summariser — the ElevenLabs agent named in [elevenlabs] — and it is what \
                 you get whether or not this key is present. Delete the line (and \
                 VIBE_TALK_SUMMARY_BACKEND, if it is set in the environment)."
            );
            Ok(())
        }
        other => Err(refuse(format!(
            "{other:?} is not a summariser, and summaries.backend is DEPRECATED: it selects \
             nothing. There is one summariser — the ElevenLabs agent named in [elevenlabs] — and \
             it is what you get whether or not this key is present. Delete this line."
        ))),
    }
}

/// The most `summaries.thread_naming_interval_seconds` may be: an hour.
pub const MAX_THREAD_NAMING_INTERVAL_SECONDS: u64 = 3_600;

/// Resolve the `[summaries]` section.
fn summaries_config(
    model_from_env: Option<&str>,
    backend_from_env: Option<&str>,
    file: FileSummaries,
) -> Result<SummariesConfig, ConfigError> {
    let defaults = SummariesConfig::default();
    // BOTH SOURCES, INDEPENDENTLY, AND THE FILE FIRST.
    //
    // Not `env.or(file)`. That is the right shape for a setting where one source OVERRIDES the
    // other, and this is not one: neither form selects anything any more, so each is a separate
    // statement that has to be answered on its own terms. Written as an override, a deployment
    // with `VIBE_TALK_SUMMARY_BACKEND=elevenlabs_agent` in the environment and the removed
    // `backend = "extractive"` still in its file booted on the strength of the environment and was
    // never told the file was wrong — which is verbatim the case this refusal exists to prevent.
    //
    // The file is judged first because it is the one a person edits and keeps.
    if let Some(raw) = file.backend.as_deref() {
        deprecated_backend(raw)?;
    }
    if let Some(raw) = backend_from_env {
        deprecated_backend(raw)?;
    }
    // `summaries.model` is NOT a fallback for `summaries.llm.model`. It was documented for a long
    // time as read by nothing, so a deployment may still hold a value from an older summariser
    // that no Messages API provider knows; inheriting it would fail every call. The section names
    // its own model or takes the default.
    let llm = file.llm.map(llm_config).transpose()?;
    let summaries = SummariesConfig {
        threshold_chars: file.threshold_chars.unwrap_or(defaults.threshold_chars),
        target_chars: file.target_chars.unwrap_or(defaults.target_chars),
        context_messages: file.context_messages.unwrap_or(defaults.context_messages),
        model: model_from_env
            .map(str::to_owned)
            .or(file.model)
            .map(|m| m.trim().to_owned())
            .filter(|m| !m.is_empty()),
        max_per_socket: file.max_per_socket.unwrap_or(defaults.max_per_socket),
        socket_idle_seconds: file
            .socket_idle_seconds
            .unwrap_or(defaults.socket_idle_seconds),
        reply_timeout_seconds: file
            .reply_timeout_seconds
            .unwrap_or(defaults.reply_timeout_seconds),
        thread_naming_interval_seconds: file
            .thread_naming_interval_seconds
            .unwrap_or(defaults.thread_naming_interval_seconds),
        catchup_window_messages: file
            .catchup_window_messages
            .unwrap_or(defaults.catchup_window_messages),
        catchup_warmup_files: file
            .catchup_warmup_files
            .unwrap_or(defaults.catchup_warmup_files),
        catchup_glossaries: file
            .catchup_glossaries
            .unwrap_or_default()
            .into_iter()
            .map(|rule| ChannelGlossary {
                channels: rule.channels.unwrap_or_default(),
                files: rule.files.unwrap_or_default(),
            })
            .collect(),
        catchup_warmup_max_chars: file
            .catchup_warmup_max_chars
            .unwrap_or(defaults.catchup_warmup_max_chars),
        catchup_unknown_terms_log: file
            .catchup_unknown_terms_log
            .unwrap_or(defaults.catchup_unknown_terms_log),
        wtf_lookup_log: file.wtf_lookup_log.unwrap_or(defaults.wtf_lookup_log),
        wtf_probe: file.wtf_probe.unwrap_or(defaults.wtf_probe),
        daily_channels: file
            .daily_channels
            .unwrap_or_default()
            .into_iter()
            .map(|channel| channel.trim().to_owned())
            .collect(),
        daily_max_messages: file
            .daily_max_messages
            .unwrap_or(defaults.daily_max_messages),
        daily_glossary_terms: file
            .daily_glossary_terms
            .unwrap_or(defaults.daily_glossary_terms),
        daily_ask_coding_agent: file.daily_ask_coding_agent,
        daily_definition_request_channels: file
            .daily_definition_request_channels
            .unwrap_or_default()
            .into_iter()
            .map(|channel| channel.trim().to_owned())
            .collect(),
        daily_definition_request_envelopes: file
            .daily_definition_request_envelopes
            .unwrap_or(defaults.daily_definition_request_envelopes),
        llm,
    };
    for (index, rule) in summaries.catchup_glossaries.iter().enumerate() {
        if rule.channels.is_empty() || rule.files.is_empty() {
            return Err(ConfigError::Invalid {
                field: format!("summaries.catchup_glossaries[{index}]"),
                detail: "needs at least one channel (id or * pattern) and one file, or the \
                         rule can never load anything"
                    .to_owned(),
            });
        }
    }
    if summaries.catchup_window_messages == 0 {
        return Err(ConfigError::Invalid {
            field: "summaries.catchup_window_messages".to_owned(),
            detail: "must be at least 1, or a Discuss read covers no messages at all".to_owned(),
        });
    }
    if summaries
        .daily_channels
        .iter()
        .any(|channel| channel.is_empty())
    {
        return Err(ConfigError::Invalid {
            field: "summaries.daily_channels".to_owned(),
            detail: "every entry must name a channel id or a * name pattern".to_owned(),
        });
    }
    if summaries.daily_max_messages == 0 || summaries.daily_max_messages > MAX_DAILY_MESSAGES {
        return Err(ConfigError::Invalid {
            field: "summaries.daily_max_messages".to_owned(),
            detail: format!(
                "must be from 1 to {MAX_DAILY_MESSAGES} messages for one daily summary, not {}",
                summaries.daily_max_messages
            ),
        });
    }
    if summaries.daily_glossary_terms > MAX_DAILY_GLOSSARY_TERMS {
        return Err(ConfigError::Invalid {
            field: "summaries.daily_glossary_terms".to_owned(),
            detail: format!(
                "must be at most {MAX_DAILY_GLOSSARY_TERMS} terms per channel per day, not {}",
                summaries.daily_glossary_terms
            ),
        });
    }
    if summaries
        .daily_definition_request_channels
        .iter()
        .any(|channel| channel.is_empty())
    {
        return Err(ConfigError::Invalid {
            field: "summaries.daily_definition_request_channels".to_owned(),
            detail: "every entry must name a channel id or a * name pattern".to_owned(),
        });
    }
    if summaries.daily_definition_request_envelopes == 0
        || summaries.daily_definition_request_envelopes > MAX_DAILY_DEFINITION_REQUEST_ENVELOPES
    {
        return Err(ConfigError::Invalid {
            field: "summaries.daily_definition_request_envelopes".to_owned(),
            detail: format!(
                "must be from 1 to {MAX_DAILY_DEFINITION_REQUEST_ENVELOPES} envelopes per \
                 channel per UTC day, and no more than the bridge's daily_request_cap, \
                 not {}",
                summaries.daily_definition_request_envelopes
            ),
        });
    }
    if summaries.daily_ask_coding_agent == Some(true)
        && (summaries.daily_channels.is_empty() || summaries.daily_glossary_terms == 0)
    {
        return Err(ConfigError::Invalid {
            field: "summaries.daily_ask_coding_agent".to_owned(),
            detail: "needs named daily channels and a non-zero daily_glossary_terms, or the \
                     switch would look live while no daily run could ever ask anything"
                .to_owned(),
        });
    }
    if summaries.thread_naming_interval_seconds > MAX_THREAD_NAMING_INTERVAL_SECONDS {
        return Err(ConfigError::Invalid {
            field: "summaries.thread_naming_interval_seconds".to_owned(),
            detail: format!(
                "must be from 0 to {MAX_THREAD_NAMING_INTERVAL_SECONDS} seconds between two \
                 thread-naming reads in one channel, not {}",
                summaries.thread_naming_interval_seconds
            ),
        });
    }
    if summaries.max_per_socket == 0 {
        // Zero is not "unlimited" and must not read as it. A conversation that may serve no
        // summaries is one that is opened and immediately recycled, for ever, at a mint and a
        // handshake apiece.
        return Err(ConfigError::Invalid {
            field: "summaries.max_per_socket".to_owned(),
            detail: "must be at least 1. Zero is not 'no limit'; it is a conversation opened and \
                     thrown away without asking it anything."
                .to_owned(),
        });
    }
    if summaries.reply_timeout_seconds == 0 {
        return Err(ConfigError::Invalid {
            field: "summaries.reply_timeout_seconds".to_owned(),
            detail: "must be at least 1, or every turn is abandoned before the agent can answer"
                .to_owned(),
        });
    }
    if summaries.target_chars == 0 {
        return Err(ConfigError::Invalid {
            field: "summaries.target_chars".to_owned(),
            detail: "must be at least 1, or every summary is the empty string".to_owned(),
        });
    }
    if summaries.threshold_chars < summaries.target_chars {
        // Otherwise the summary of a message just over the threshold is LONGER than the message,
        // which is a cost with a negative benefit and reads on screen as the page padding things
        // out.
        return Err(ConfigError::Invalid {
            field: "summaries.threshold_chars".to_owned(),
            detail: format!(
                "{} is below summaries.target_chars {}, so a summarised message would come back \
                 longer than it started",
                summaries.threshold_chars, summaries.target_chars
            ),
        });
    }
    Ok(summaries)
}

/// Request headers `[summaries.llm].extra_headers` may not set, because this server sets them
/// itself and a second copy would either be ignored or override a credential.
const RESERVED_LLM_HEADERS: &[&str] = &[
    "anthropic-version",
    "authorization",
    "content-length",
    "content-type",
    "host",
    "x-api-key",
];

/// Fragments that mark a request header as one that carries a credential. An `extra_headers` value
/// is written INLINE in the configuration file — a file that is shared, copied and pasted — so a
/// header whose name contains one of these is refused rather than trusted to hold no secret.
/// Credentials have their own settings, which read files.
const SECRET_HEADER_FRAGMENTS: &[&str] = &[
    "auth",
    "cookie",
    "credential",
    "key",
    "passwd",
    "password",
    "secret",
    "session",
    "signature",
    "token",
];

/// Resolve `[summaries.llm]`. `#233 llm-summarizer`.
fn llm_config(file: FileLlm) -> Result<LlmConfig, ConfigError> {
    llm_config_inner(file, false)
}

fn llm_config_inner(file: FileLlm, is_nested: bool) -> Result<LlmConfig, ConfigError> {
    let invalid = |field: &str, detail: String| ConfigError::Invalid {
        field: format!("summaries.llm.{field}"),
        detail,
    };
    if let Some(entries) = file.backends {
        if is_nested {
            return Err(invalid(
                "backends",
                "nested [[summaries.llm.backends]] entries are not allowed".to_owned(),
            ));
        }
        if entries.is_empty() {
            return Err(invalid(
                "backends",
                "must contain at least one backend entry when present".to_owned(),
            ));
        }
        let parent_cooldown = file
            .fallback_cooldown_seconds
            .unwrap_or(DEFAULT_FALLBACK_COOLDOWN_SECONDS);
        let parent_timeout = file.timeout_secs;
        let parent_pool_size = file.pool_size;
        let parent_recycle_turns = file.recycle_turns;
        let parent_recycle_tokens = file.recycle_tokens;
        let parent_rpm = file.requests_per_minute;
        let parent_burst = file.burst;
        let mut resolved = Vec::with_capacity(entries.len());
        for mut entry in entries {
            if entry.fallback_cooldown_seconds.is_none() {
                entry.fallback_cooldown_seconds = Some(parent_cooldown);
            }
            if entry.timeout_secs.is_none() {
                entry.timeout_secs = parent_timeout;
            }
            if entry.pool_size.is_none() {
                entry.pool_size = parent_pool_size;
            }
            if entry.recycle_turns.is_none() {
                entry.recycle_turns = parent_recycle_turns;
            }
            if entry.recycle_tokens.is_none() {
                entry.recycle_tokens = parent_recycle_tokens;
            }
            if entry.backend != Some(LlmBackend::MuseExec) {
                if entry.requests_per_minute.is_none() {
                    entry.requests_per_minute = parent_rpm;
                }
                if entry.burst.is_none() {
                    entry.burst = parent_burst;
                }
            }
            resolved.push(llm_config_inner(entry, true)?);
        }
        let mut primary = resolved[0].clone();
        primary.fallback_cooldown_seconds = parent_cooldown;
        primary.backends = resolved;
        return Ok(primary);
    }
    for (written, field, instead) in [
        (file.api_key.is_some(), "api_key", "api_key_file"),
        (
            file.bearer_token.is_some(),
            "bearer_token",
            "bearer_token_file or bearer_token_command",
        ),
    ] {
        if written {
            return Err(invalid(
                field,
                format!(
                    "a secret must not be written in the configuration file; put it in a file \
                     readable only by this server and name that file with {instead}"
                ),
            ));
        }
    }
    // `#1027 vibe-talk-spark-summarizer`. Absent means the summariser every existing section
    // already gets; each backend refuses the other's keys by name below, so a section copied
    // from one to the other fails loudly instead of half-applying.
    let backend = file.backend.unwrap_or(LlmBackend::MessagesApi);
    let reasoning_effort = file.reasoning_effort.unwrap_or(ReasoningEffort::DEFAULT);
    if matches!(backend, LlmBackend::MessagesApi | LlmBackend::GeminiApi)
        && file.reasoning_effort.is_some()
    {
        return Err(invalid(
            "reasoning_effort",
            "is a meta_gateway or muse_exec setting and this section says neither; \
             this backend sends no reasoning effort"
                .to_owned(),
        ));
    }
    if matches!(backend, LlmBackend::MetaGateway | LlmBackend::GeminiApi) && file.dialect.is_some()
    {
        return Err(invalid(
            "dialect",
            "names a messages_api wire dialect and this section does not use messages_api; \
             delete this line"
                .to_owned(),
        ));
    }
    let dialect = file.dialect.unwrap_or(LlmDialect::Anthropic);
    let text = |value: Option<String>| value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    let model = match text(file.model) {
        Some(model) => model,
        None if backend == LlmBackend::MetaGateway => {
            return Err(ConfigError::Missing(
                "summaries.llm.model (the meta_gateway backend has no default model; name the \
                 model the gateway should be asked for)"
                    .to_owned(),
            ));
        }
        None if backend == LlmBackend::MuseExec => {
            return Err(ConfigError::Missing(
                "summaries.llm.model (the muse_exec backend has no default model; name the \
                 Muse model the harness should be asked for)"
                    .to_owned(),
            ));
        }
        None if backend == LlmBackend::ClaudeSession => DEFAULT_CLAUDE_SESSION_MODEL.to_owned(),
        None if backend == LlmBackend::CodexSession => DEFAULT_CODEX_SESSION_MODEL.to_owned(),
        None if backend == LlmBackend::GeminiApi => DEFAULT_GEMINI_API_MODEL.to_owned(),
        None => DEFAULT_LLM_MODEL.to_owned(),
    };
    // Each of these is spliced into a URL path on the Vertex dialect, so each is held to the
    // characters its real values use. Anything else is a typo at best and a path injection at worst.
    let identifier = |field: &str, value: &str, extra: &str| -> Result<(), ConfigError> {
        if value.len() > 128
            || !value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || extra.contains(c))
        {
            return Err(invalid(
                field,
                format!(
                    "{value:?} is not a {field} name: use letters, digits, '-' and {extra:?}, at \
                     most 128 characters"
                ),
            ));
        }
        Ok(())
    };
    identifier("model", &model, "._@")?;
    // `#1324 per-kind-summarizer-model`, `#1564`: each override is a chain of model names on
    // the same terms; a single string is a one-element chain.
    let kind_chain =
        |kind: SummaryKind, value: Option<FileChain>| -> Result<Vec<String>, ConfigError> {
            let names: Vec<String> = match value {
                None => return Ok(Vec::new()),
                Some(FileChain::One(one)) => vec![one],
                Some(FileChain::Many(many)) => many,
            };
            if names.is_empty() {
                return Err(invalid(
                    &format!("models.{}", kind.as_str()),
                    "names no model; give one model name or a non-empty fallback chain".to_owned(),
                ));
            }
            let mut chain = Vec::with_capacity(names.len());
            for name in names {
                let Some(name) = text(Some(name)) else {
                    return Err(invalid(
                        &format!("models.{}", kind.as_str()),
                        "names an empty model; every chain entry must name a model".to_owned(),
                    ));
                };
                identifier(&format!("models.{}", kind.as_str()), &name, "._@")?;
                chain.push(name);
            }
            Ok(chain)
        };
    let file_models = file.models.unwrap_or_default();
    let models = KindModels {
        message: kind_chain(SummaryKind::Message, file_models.message)?,
        thread_name: kind_chain(SummaryKind::ThreadName, file_models.thread_name)?,
        digest: kind_chain(SummaryKind::Digest, file_models.digest)?,
        side_agent: kind_chain(SummaryKind::SideAgent, file_models.side_agent)?,
    };
    let project = text(file.project);
    let region = text(file.region);
    if let Some(project) = &project {
        identifier("project", project, "._:")?;
    }
    if let Some(region) = &region {
        identifier("region", region, "")?;
    }
    let path = |field: &str, value: Option<String>| -> Result<Option<PathBuf>, ConfigError> {
        let Some(value) = text(value) else {
            return Ok(None);
        };
        let path = PathBuf::from(value);
        if !path.is_absolute() {
            // The `storage.path` rule, for the same reason: a relative path is resolved against
            // whatever directory the process happened to start in.
            return Err(invalid(
                field,
                format!("{} is relative; give an absolute path", path.display()),
            ));
        }
        Ok(Some(path))
    };
    let api_key_file = path("api_key_file", file.api_key_file)?;
    let bearer_token_file = path("bearer_token_file", file.bearer_token_file)?;
    let client_identity_file = path("client_identity_file", file.client_identity_file)?;
    let ca_bundle_file = path("ca_bundle_file", file.ca_bundle_file)?;
    let bearer_token_command = match file.bearer_token_command {
        Some(argv) if argv.first().is_none_or(|program| program.trim().is_empty()) => {
            return Err(invalid(
                "bearer_token_command",
                "must name a program, as an argument list such as [\"gcloud\", \"auth\", \
                 \"print-access-token\"]; it is run without a shell"
                    .to_owned(),
            ))
        }
        other => other,
    };

    if backend == LlmBackend::MetaGateway {
        // The gateway authenticates by client certificate and nothing else: a key or a bearer
        // token configured here would never be sent, and a credential that is read but unused
        // is a lie in the configuration file.
        for (field, set) in [
            ("project", project.is_some()),
            ("region", region.is_some()),
            ("api_key_file", api_key_file.is_some()),
            ("bearer_token_file", bearer_token_file.is_some()),
            ("bearer_token_command", bearer_token_command.is_some()),
        ] {
            if set {
                return Err(invalid(
                    field,
                    "is a messages_api setting and this section says backend = \"meta_gateway\"; \
                     the gateway backend authenticates with client_identity_file alone"
                        .to_owned(),
                ));
            }
        }
        if client_identity_file.is_none() {
            return Err(ConfigError::Missing(
                "summaries.llm.client_identity_file (the meta_gateway backend authenticates by \
                 client certificate, from a PEM file holding the certificate chain and its key)"
                    .to_owned(),
            ));
        }
    } else if backend == LlmBackend::GeminiApi {
        for (field, set) in [
            ("project", project.is_some()),
            ("region", region.is_some()),
            ("bearer_token_file", bearer_token_file.is_some()),
            ("bearer_token_command", bearer_token_command.is_some()),
            ("client_identity_file", client_identity_file.is_some()),
        ] {
            if set {
                return Err(invalid(
                    field,
                    "is not a gemini_api setting; the Gemini API backend authenticates with \
                     api_key_file alone"
                        .to_owned(),
                ));
            }
        }
        if api_key_file.is_none() {
            return Err(ConfigError::Missing(
                "summaries.llm.api_key_file (the gemini_api backend requires a file holding the \
                 Google AI Studio / Gemini API key)"
                    .to_owned(),
            ));
        }
    } else if !matches!(
        backend,
        LlmBackend::ClaudeSession | LlmBackend::CodexSession | LlmBackend::MuseExec
    ) {
        match dialect {
            LlmDialect::Anthropic => {
                for (field, set) in [
                    ("project", project.is_some()),
                    ("region", region.is_some()),
                    ("bearer_token_file", bearer_token_file.is_some()),
                    ("bearer_token_command", bearer_token_command.is_some()),
                ] {
                    if set {
                        return Err(invalid(
                            field,
                            "is a Vertex setting and this section says dialect = \"anthropic\""
                                .to_owned(),
                        ));
                    }
                }
                if api_key_file.is_none() {
                    return Err(ConfigError::Missing(
                    "summaries.llm.api_key_file (the anthropic dialect authenticates with an API \
                     key read from a file)"
                        .to_owned(),
                ));
                }
            }
            LlmDialect::Vertex => {
                if project.is_none() {
                    return Err(ConfigError::Missing(
                    "summaries.llm.project (the vertex dialect addresses a Google Cloud project)"
                        .to_owned(),
                ));
                }
                if region.is_none() {
                    return Err(ConfigError::Missing(
                    "summaries.llm.region (the vertex dialect addresses a region, or \"global\")"
                        .to_owned(),
                ));
                }
                if bearer_token_file.is_some() && bearer_token_command.is_some() {
                    return Err(invalid(
                    "bearer_token_command",
                    "set bearer_token_file OR bearer_token_command, not both: two sources for one \
                     credential is a question about which one won"
                        .to_owned(),
                ));
                }
                if bearer_token_file.is_none()
                    && bearer_token_command.is_none()
                    && client_identity_file.is_none()
                    && api_key_file.is_none()
                {
                    return Err(ConfigError::Missing(
                        "a credential for summaries.llm: bearer_token_file, bearer_token_command, \
                     client_identity_file or api_key_file"
                            .to_owned(),
                    ));
                }
            }
        }
    }

    // `#1331 claude-session-summarizer`, `#2964 vibe-talk-summariser-gateway-403`:
    // each harness backend refuses the other backends' keys by name, and the HTTP
    // backends refuse the harness keys, so a copied section fails loudly instead
    // of half-applying. `pool_size` is the one key both harness backends share.
    let claude_keys = [
        ("claude_program", file.claude_program.is_some()),
        ("recycle_turns", file.recycle_turns.is_some()),
        ("recycle_tokens", file.recycle_tokens.is_some()),
        ("effort", file.effort.is_some()),
    ];
    let http_keys = [
        ("dialect", file.dialect.is_some()),
        ("base_url", file.base_url.is_some()),
        ("project", project.is_some()),
        ("region", region.is_some()),
        ("api_key_file", api_key_file.is_some()),
        ("bearer_token_file", bearer_token_file.is_some()),
        ("bearer_token_command", bearer_token_command.is_some()),
        ("client_identity_file", client_identity_file.is_some()),
        ("ca_bundle_file", ca_bundle_file.is_some()),
    ];
    let refuse = |keys: &[(&str, bool)], why: String| -> Result<(), ConfigError> {
        for (field, set) in keys {
            if *set {
                return Err(invalid(field, why.clone()));
            }
        }
        Ok(())
    };
    match backend {
        LlmBackend::ClaudeSession => {
            refuse(
                &http_keys,
                "is an HTTP-backend setting and this section says backend = \
                 \"claude_session\"; the session backend starts a local claude process"
                    .to_owned(),
            )?;
            refuse(
                &[
                    ("reasoning_effort", file.reasoning_effort.is_some()),
                    ("muse_program", file.muse_program.is_some()),
                    ("codex_program", file.codex_program.is_some()),
                ],
                "is not a claude_session setting; the session backend takes effort \
                 and claude_program"
                    .to_owned(),
            )?;
        }
        LlmBackend::CodexSession => {
            refuse(
                &http_keys,
                "is an HTTP-backend setting and this section says backend = \
                 \"codex_session\"; the session backend starts a local codex app-server process"
                    .to_owned(),
            )?;
            refuse(
                &[
                    ("reasoning_effort", file.reasoning_effort.is_some()),
                    ("claude_program", file.claude_program.is_some()),
                    ("muse_program", file.muse_program.is_some()),
                ],
                "is not a codex_session setting; the session backend takes effort \
                 and codex_program"
                    .to_owned(),
            )?;
        }
        LlmBackend::MuseExec => {
            refuse(
                &http_keys,
                "is an HTTP-backend setting and this section says backend = \
                 \"muse_exec\"; the harness launcher owns the gateway and its identity, \
                 so this server holds no credential for it"
                    .to_owned(),
            )?;
            refuse(
                &claude_keys,
                "is a claude_session setting and this section says backend = \
                 \"muse_exec\", whose calls are fresh processes with nothing to recycle"
                    .to_owned(),
            )?;
            // Keys the harness call would silently ignore are a lie in the file:
            // `muse exec` takes no output budget, and the pool, not a request
            // pace, bounds how much harness work runs at once.
            refuse(
                &[
                    ("extra_headers", file.extra_headers.is_some()),
                    ("max_tokens", file.max_tokens.is_some()),
                    ("requests_per_minute", file.requests_per_minute.is_some()),
                    ("burst", file.burst.is_some()),
                ],
                "is not a muse_exec setting; pool_size bounds the harness calls \
                 and the harness owns its own output budget"
                    .to_owned(),
            )?;
        }
        LlmBackend::MessagesApi | LlmBackend::MetaGateway | LlmBackend::GeminiApi => {
            refuse(
                &claude_keys,
                "is a claude_session setting and this section does not say backend = \
                 \"claude_session\""
                    .to_owned(),
            )?;
            refuse(
                &[
                    ("muse_program", file.muse_program.is_some()),
                    ("pool_size", file.pool_size.is_some()),
                ],
                "is a harness-backend setting and this section names an HTTP backend".to_owned(),
            )?;
        }
    }
    let claude_program = text(file.claude_program).unwrap_or_else(|| "claude".to_owned());
    let codex_program = text(file.codex_program).unwrap_or_else(|| "codex".to_owned());
    let muse_program = text(file.muse_program).unwrap_or_else(|| "muse".to_owned());
    let pool_size = file.pool_size.unwrap_or(match backend {
        LlmBackend::MuseExec => DEFAULT_MUSE_POOL_SIZE,
        _ => DEFAULT_CLAUDE_POOL_SIZE,
    });
    let pool_max = match backend {
        LlmBackend::MuseExec => 4,
        _ => 2,
    };
    if !(1..=pool_max).contains(&pool_size) {
        return Err(invalid(
            "pool_size",
            format!("{pool_size} is outside 1 to {pool_max} harness processes"),
        ));
    }
    let recycle_turns = file.recycle_turns.unwrap_or(DEFAULT_CLAUDE_RECYCLE_TURNS);
    let recycle_tokens = file.recycle_tokens.unwrap_or(DEFAULT_CLAUDE_RECYCLE_TOKENS);
    if recycle_turns == 0 || recycle_tokens == 0 {
        return Err(invalid(
            if recycle_turns == 0 {
                "recycle_turns"
            } else {
                "recycle_tokens"
            },
            "must be at least 1; zero would recycle every session before its first turn".to_owned(),
        ));
    }
    let effort = text(file.effort);
    let base_url = match text(file.base_url) {
        Some(url) => url.trim_end_matches('/').to_owned(),
        None if backend == LlmBackend::MetaGateway => {
            return Err(ConfigError::Missing(
                "summaries.llm.base_url (the meta_gateway backend has no default gateway; name \
                 the base URL of the AI gateway this deployment may call)"
                    .to_owned(),
            ));
        }
        None if backend == LlmBackend::GeminiApi => DEFAULT_GEMINI_BASE_URL.to_owned(),
        None => match dialect {
            LlmDialect::Anthropic => DEFAULT_ANTHROPIC_BASE_URL.to_owned(),
            LlmDialect::Vertex => vertex_base_url(region.as_deref().unwrap_or("global")),
        },
    };
    let parsed = reqwest::Url::parse(&base_url)
        .map_err(|_| invalid("base_url", "is not a valid URL".to_owned()))?;
    let loopback = matches!(
        parsed.host(),
        Some(url::Host::Ipv4(ip)) if ip.is_loopback()
    ) || matches!(parsed.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback())
        || parsed.host_str() == Some("localhost");
    match parsed.scheme() {
        "https" => {}
        // Plain HTTP only to this machine, which is what a local mock or a sidecar is. Anywhere
        // else it would carry the credential and other people's channel text in the clear.
        "http" if loopback => {}
        other => {
            return Err(invalid(
                "base_url",
                format!(
                    "uses {other:?}; use https (plain http is accepted only for a loopback address)"
                ),
            ))
        }
    }
    if parsed.query().is_some()
        || parsed.fragment().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(invalid(
            "base_url",
            "must be a plain base URL, with no credentials, query or fragment".to_owned(),
        ));
    }

    let mut extra_headers = BTreeMap::new();
    for (name, value) in file.extra_headers.unwrap_or_default() {
        let lower = name.trim().to_ascii_lowercase();
        if RESERVED_LLM_HEADERS.contains(&lower.as_str()) {
            return Err(invalid(
                "extra_headers",
                format!("{name:?} is set by this server and cannot be overridden here"),
            ));
        }
        if let Some(fragment) = SECRET_HEADER_FRAGMENTS
            .iter()
            .find(|fragment| lower.contains(*fragment))
        {
            // The value is not echoed: by the header's own name, it may be a credential.
            return Err(invalid(
                "extra_headers",
                format!(
                    "{name:?} looks like a header that carries a credential (its name contains \
                     {fragment:?}), and a value here is written in the configuration file itself. \
                     Put credentials in a file and name it with api_key_file, bearer_token_file or \
                     bearer_token_command"
                ),
            ));
        }
        if reqwest::header::HeaderName::from_bytes(lower.as_bytes()).is_err()
            || reqwest::header::HeaderValue::from_str(&value).is_err()
        {
            // The value is not echoed: it is not meant to be a secret, but a header is exactly
            // where somebody would paste one.
            return Err(invalid(
                "extra_headers",
                format!("{name:?} is not a valid header name, or its value is not a valid value"),
            ));
        }
        extra_headers.insert(lower, value);
    }

    let max_tokens = file.max_tokens.unwrap_or(match backend {
        LlmBackend::MessagesApi | LlmBackend::GeminiApi => DEFAULT_LLM_MAX_TOKENS,
        LlmBackend::MetaGateway => DEFAULT_META_GATEWAY_MAX_TOKENS,
        LlmBackend::ClaudeSession | LlmBackend::CodexSession | LlmBackend::MuseExec => {
            DEFAULT_LLM_MAX_TOKENS
        }
    });
    if !(1..=4096).contains(&max_tokens) {
        return Err(invalid(
            "max_tokens",
            format!("{max_tokens} is outside 1 to 4096; a summary is one sentence"),
        ));
    }
    let timeout_secs = file.timeout_secs.unwrap_or(DEFAULT_LLM_TIMEOUT_SECS);
    if !(1..=600).contains(&timeout_secs) {
        return Err(invalid(
            "timeout_secs",
            format!("{timeout_secs} is outside 1 to 600 seconds"),
        ));
    }
    let fallback_cooldown_seconds = file
        .fallback_cooldown_seconds
        .unwrap_or(DEFAULT_FALLBACK_COOLDOWN_SECONDS);
    if fallback_cooldown_seconds > 86_400 {
        return Err(invalid(
            "fallback_cooldown_seconds",
            format!("{fallback_cooldown_seconds} is over a day; a failed model must be retried within a day"),
        ));
    }
    let requests_per_minute = file
        .requests_per_minute
        .unwrap_or(DEFAULT_LLM_REQUESTS_PER_MINUTE);
    let burst = file.burst.unwrap_or(DEFAULT_LLM_BURST);
    if requests_per_minute == 0 || burst == 0 {
        return Err(invalid(
            if requests_per_minute == 0 {
                "requests_per_minute"
            } else {
                "burst"
            },
            "must be at least 1. Zero is not 'unlimited'; it is a summariser that never calls"
                .to_owned(),
        ));
    }
    Ok(LlmConfig {
        backend,
        dialect,
        base_url,
        model,
        models,
        reasoning_effort,
        project,
        region,
        api_key_file,
        bearer_token_file,
        bearer_token_command,
        client_identity_file,
        ca_bundle_file,
        extra_headers,
        claude_program,
        codex_program,
        muse_program,
        backends: Vec::new(),
        pool_size,
        recycle_turns,
        recycle_tokens,
        effort,
        max_tokens,
        timeout_secs,
        requests_per_minute,
        burst,
        fallback_cooldown_seconds,
    })
}

#[cfg(test)]
mod llm_tests;

/// Environment variable naming configuration OVERLAY files, separated by `:`, applied after any
/// `--config-overlay` flags. See [`merge_overlays`].
pub const ENV_CONFIG_OVERLAY: &str = "VIBE_TALK_CONFIG_OVERLAY";

/// Tables an overlay REPLACES whole instead of merging into, as paths from the document root.
///
/// `[summaries.llm]` is one because its keys only make sense together: a host that moves from the
/// shared file's `dialect = "anthropic"` to its own Vertex gateway must not inherit the shared
/// file's `api_key_file`, or that key would be sent as `x-api-key` to a gateway it was never
/// meant for. A merge has no way to say "and drop that key", so the section is taken from the
/// last layer that names it, exactly as written there.
pub const OVERLAY_REPLACES_WHOLE: &[&[&str]] = &[&["summaries", "llm"]];

/// Lay overlay TOML documents over a base document, table by table, and return the merged text.
///
/// The problem it solves: one configuration file shared by two hosts, where one host needs its own
/// `[summaries.llm]` (a different credential path, a different gateway) without editing the shared
/// file. Each overlay is a TOML document whose tables MERGE into the base: a key it sets replaces
/// the base's value, a table it names is merged key by key, and everything it does not mention is
/// left as the base has it. An ARRAY is a value like any other and is replaced whole, so an
/// overlay that writes `[[channels]]` replaces the channel list rather than appending to it. A
/// table in [`OVERLAY_REPLACES_WHOLE`] — `[summaries.llm]` — is replaced whole too: an overlay that
/// names it carries the whole section.
///
/// Overlays apply in order, each over the result of the last. Every document is parsed AND checked
/// against the configuration's shape on its own first, so a syntax error, a mistyped value or an
/// unknown key is reported against the file that has it, at its own line and column, rather than
/// against the merged text, which nobody has seen.
///
/// # Errors
///
/// [`ConfigError::Parse`] when the base does not parse or does not fit the configuration's shape;
/// [`ConfigError::Invalid`] naming the overlay when one does not, or when the merged document
/// cannot be written back out.
pub fn merge_overlays(base: &str, overlays: &[(String, String)]) -> Result<String, ConfigError> {
    toml::from_str::<FileConfig>(base)?;
    let mut merged: toml::Table = toml::from_str(base)?;
    for (label, text) in overlays {
        let refuse = |error: toml::de::Error| ConfigError::Invalid {
            field: format!("configuration overlay {label}"),
            detail: format!("did not parse: {error}"),
        };
        toml::from_str::<FileConfig>(text).map_err(refuse)?;
        let overlay: toml::Table = toml::from_str(text).map_err(refuse)?;
        merge_table(&mut merged, overlay, &mut Vec::new());
    }
    toml::to_string(&merged).map_err(|error| ConfigError::Invalid {
        field: "configuration overlay".to_owned(),
        detail: format!("the merged configuration could not be written back out: {error}"),
    })
}

fn merge_table(base: &mut toml::Table, overlay: toml::Table, path: &mut Vec<String>) {
    for (key, value) in overlay {
        path.push(key.clone());
        let whole = OVERLAY_REPLACES_WHOLE
            .iter()
            .any(|table| table.iter().copied().eq(path.iter().map(String::as_str)));
        match (base.get_mut(&key), value) {
            (Some(toml::Value::Table(into)), toml::Value::Table(from)) if !whole => {
                merge_table(into, from, path);
            }
            (_, value) => {
                base.insert(key, value);
            }
        }
        path.pop();
    }
}

impl Config {
    /// Find and load the configuration the way the server does, so `vibe-talk pair-link` reads the
    /// same file and environment as the server it asks (`#369 pairing-link`).
    ///
    /// The file is `explicit` (`--config`), else `$VIBE_TALK_CONFIG`, else `./vibe-talk.toml`. An
    /// explicitly named file must exist; a defaulted one need not, because a container is often
    /// given everything through the environment. Overlays are `overlays` (`--config-overlay`, in
    /// order) and then `$VIBE_TALK_CONFIG_OVERLAY`'s, and each must exist. Every choice is logged,
    /// because running on a different configuration than the operator believes is the failure
    /// worth preventing.
    ///
    /// # Errors
    ///
    /// A named file or overlay that does not exist, and anything [`Config::load_layered`] refuses.
    pub fn discover(explicit: Option<PathBuf>, mut overlays: Vec<PathBuf>) -> anyhow::Result<Self> {
        use anyhow::Context as _;
        let named = explicit.is_some();
        let config_path = explicit
            .or_else(|| std::env::var_os(ENV_CONFIG_PATH).map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("vibe-talk.toml"));
        if let Some(listed) = std::env::var_os(ENV_CONFIG_OVERLAY) {
            overlays
                .extend(std::env::split_paths(&listed).filter(|path| !path.as_os_str().is_empty()));
        }
        for overlay in &overlays {
            if !overlay.exists() {
                anyhow::bail!("configuration overlay {} does not exist", overlay.display());
            }
            tracing::info!(path = %overlay.display(), "laying a configuration overlay over the base");
        }
        if config_path.exists() {
            tracing::info!(path = %config_path.display(), "reading configuration file");
            Self::load_layered(Some(&config_path), &overlays)
                .with_context(|| format!("loading configuration from {}", config_path.display()))
        } else if named {
            anyhow::bail!(
                "configuration file {} does not exist",
                config_path.display()
            );
        } else {
            tracing::warn!(
                path = %config_path.display(),
                "no configuration file found; taking the ENTIRE configuration from the environment"
            );
            Self::load_layered(None, &overlays)
                .context("assembling configuration from the environment alone")
        }
    }

    /// [`Config::load`], with overlay files laid over the base before anything is resolved.
    ///
    /// `base` is `None` for a deployment configured from the environment alone. See
    /// [`merge_overlays`] for the merge rule.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Read`] when a file cannot be read, and anything [`Config::from_toml_and_env`]
    /// or [`merge_overlays`] refuses.
    pub fn load_layered(base: Option<&Path>, overlays: &[PathBuf]) -> Result<Self, ConfigError> {
        let read = |path: &Path| {
            std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
                path: path.display().to_string(),
                source,
            })
        };
        let text = base.map(read).transpose()?.unwrap_or_default();
        let mut layers = Vec::new();
        for overlay in overlays {
            layers.push((overlay.display().to_string(), read(overlay)?));
        }
        let env: BTreeMap<String, String> = std::env::vars().collect();
        if layers.is_empty() {
            return Self::from_toml_and_env(&text, &env);
        }
        Self::from_toml_and_env(&merge_overlays(&text, &layers)?, &env)
    }
}

/// Resolve the `[storage]` section.
///
/// The one rule worth spelling out is that the path must be **absolute**. A relative path is
/// resolved against the process's working directory, which inside a container is a directory in
/// the image — so a store configured that way works perfectly until the image is rebuilt and then
/// silently loses everything. That is the exact failure this setting exists to prevent, so it is
/// refused at load rather than warned about at runtime.
fn storage_config(from_env: Option<&str>, file: FileStorage) -> Result<StorageConfig, ConfigError> {
    let path = from_env
        .map(str::to_owned)
        .or(file.path)
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    if let Some(path) = &path {
        if !path.is_absolute() {
            return Err(ConfigError::Invalid {
                field: "storage.path".to_owned(),
                detail: format!(
                    "{} is relative; give an absolute path on a mounted volume, or a rebuild of \
                     the image silently discards everything stored so far",
                    path.display()
                ),
            });
        }
    }

    let retain_days = file
        .retain_days
        .unwrap_or(crate::store::DEFAULT_RETAIN_DAYS);
    let retention = Retention {
        max_conversations: file
            .max_conversations
            .unwrap_or(crate::store::DEFAULT_MAX_CONVERSATIONS),
        max_turns_per_conversation: file
            .max_turns_per_conversation
            .unwrap_or(crate::store::DEFAULT_MAX_TURNS_PER_CONVERSATION),
        max_summaries: file
            .max_summaries
            .unwrap_or(crate::store::DEFAULT_MAX_SUMMARIES),
        max_dismissals: file
            .max_dismissals
            .unwrap_or(crate::store::DEFAULT_MAX_DISMISSALS),
        retain_days,
        // `#208 persistent-cache`. Until it was its own setting, a cached summary lived for
        // `retain_days` from when it was made; unset, it still lives that long, now counted from
        // its last use, so a host that lowered `retain_days` for privacy keeps summaries no longer.
        summary_retain_days: file.summary_retain_days.unwrap_or(retain_days),
    };
    if retention.max_conversations == 0 {
        return Err(ConfigError::Invalid {
            field: "storage.max_conversations".to_owned(),
            detail: "must be at least 1; zero would delete every conversation as it was written"
                .to_owned(),
        });
    }
    if retention.max_turns_per_conversation == 0 {
        return Err(ConfigError::Invalid {
            field: "storage.max_turns_per_conversation".to_owned(),
            detail: "must be at least 1, or no turn can ever be recorded".to_owned(),
        });
    }
    if retention.max_summaries == 0 {
        return Err(ConfigError::Invalid {
            field: "storage.max_summaries".to_owned(),
            detail: "must be at least 1; zero would delete every cached summary as it was written"
                .to_owned(),
        });
    }
    if retention.max_dismissals == 0 {
        return Err(ConfigError::Invalid {
            field: "storage.max_dismissals".to_owned(),
            detail: "must be at least 1; zero would put every message the owner dealt with back \
                     in front of him the moment he cleared it"
                .to_owned(),
        });
    }
    Ok(StorageConfig { path, retention })
}

fn check_token_strength(field: &str, token: &Secret) -> Result<(), ConfigError> {
    if token.expose().len() < MIN_TOKEN_LEN {
        return Err(ConfigError::Invalid {
            field: field.to_owned(),
            detail: format!(
                "must be at least {MIN_TOKEN_LEN} characters; this token guards a bot that can \
                 post to your channels"
            ),
        });
    }
    Ok(())
}

impl Config {
    /// The first Discord-protocol provider, when there is one.
    #[must_use]
    pub fn discord(&self) -> Option<&DiscordConfig> {
        self.providers
            .iter()
            .find_map(|provider| match &provider.kind {
                ProviderKind::Discord(discord) => Some(discord),
                ProviderKind::Slack(_) => None,
            })
    }

    /// Mutable access to the first Discord-protocol provider, for tests and tools.
    pub fn discord_mut(&mut self) -> Option<&mut DiscordConfig> {
        self.providers
            .iter_mut()
            .find_map(|provider| match &mut provider.kind {
                ProviderKind::Discord(discord) => Some(discord),
                ProviderKind::Slack(_) => None,
            })
    }

    /// The provider configured under `key`.
    #[must_use]
    pub fn provider(&self, key: &str) -> Option<&ProviderConfig> {
        self.providers.iter().find(|provider| provider.key == key)
    }

    /// The provider a channel belongs to when nothing says otherwise.
    #[must_use]
    pub fn default_provider_key(&self) -> Option<&str> {
        default_provider_key(&self.providers)
    }

    /// The shortest live poll interval of any provider, or `0` when none polls.
    #[must_use]
    pub fn live_poll_seconds(&self) -> u64 {
        self.providers
            .iter()
            .map(|provider| provider.live_poll_seconds)
            .filter(|seconds| *seconds > 0)
            .min()
            .unwrap_or(0)
    }
}

/// The provider a channel belongs to when it does not say: the only one, or the legacy section.
#[must_use]
pub fn default_provider_key(providers: &[ProviderConfig]) -> Option<&str> {
    match providers {
        [only] => Some(only.key.as_str()),
        _ => providers
            .iter()
            .find(|provider| provider.key == LEGACY_DISCORD_PROVIDER_KEY)
            .map(|provider| provider.key.as_str()),
    }
}

fn validate_poll_seconds(field: &str, seconds: u64) -> Result<(), ConfigError> {
    if seconds != 0 && seconds < crate::live::MIN_POLL_SECONDS {
        return Err(ConfigError::Invalid {
            field: field.to_owned(),
            detail: format!(
                "{seconds} is below the {} second floor. Every tick is one request to the chat provider \
                 per channel against a shared rate limit, and obeying Retry-After \
                 buys time, not quota; use 0 to turn live ingestion off.",
                crate::live::MIN_POLL_SECONDS
            ),
        });
    }
    Ok(())
}

fn validate_request_timeout(field: &str, seconds: u64) -> Result<(), ConfigError> {
    if !(1..=120).contains(&seconds) {
        return Err(ConfigError::Invalid {
            field: field.to_owned(),
            detail: "must be between 1 and 120 seconds".to_owned(),
        });
    }
    Ok(())
}

fn validate_display_name(field: &str, name: &str) -> Result<(), ConfigError> {
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err(ConfigError::Invalid {
            field: field.to_owned(),
            detail: "use a non-empty display name without control characters".to_owned(),
        });
    }
    Ok(())
}

/// Validate `[server] app_name` or `short_name`: not blank, no whitespace at either end, at most
/// [`MAX_APP_NAME_CHARS`] characters, and nothing invisible that would change how it is shown.
/// `#343 pwa-app-name`.
///
/// Refused rather than tidied, as every other value here is. A control character in a launcher
/// label is a typo or worse; a line break or a text-direction override makes a name that reads
/// differently from what it is.
fn validate_app_name(field: &str, name: &str) -> Result<(), ConfigError> {
    let refuse = |detail: String| {
        Err(ConfigError::Invalid {
            field: field.to_owned(),
            detail,
        })
    };
    if name.trim().is_empty() {
        return refuse(
            "must not be empty: it is what the installed app is called on the home screen"
                .to_owned(),
        );
    }
    if name.trim() != name {
        return refuse(format!(
            "{name:?} begins or ends with whitespace; write the name without it"
        ));
    }
    let chars = name.chars().count();
    if chars > MAX_APP_NAME_CHARS {
        return refuse(format!(
            "is {chars} characters; at most {MAX_APP_NAME_CHARS}"
        ));
    }
    if let Some(hidden) = name.chars().find(|c| changes_how_text_shows(*c)) {
        return refuse(format!(
            "contains U+{:04X}, a control character; use visible text only",
            u32::from(hidden)
        ));
    }
    Ok(())
}

/// A control character, a line or paragraph separator, or a text-direction mark, embedding,
/// override or isolate: characters that are not drawn but change how the rest is shown.
fn changes_how_text_shows(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{2028}'
                | '\u{2029}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
        )
}

/// The most accounts `coding_agent_user_ids` may name. A deployment has a handful of agents; the
/// bound keeps a mistyped list from riding on every client-config answer.
pub const MAX_CODING_AGENT_IDS: usize = 32;

/// The longest account id `coding_agent_user_ids` may hold, in bytes. Discord snowflakes and Slack
/// member ids are a fraction of it.
const MAX_ACCOUNT_ID_BYTES: usize = 64;

/// Validate `coding_agent_user_ids`: each id trimmed, none empty, none with a space or a control
/// character, none longer than [`MAX_ACCOUNT_ID_BYTES`], at most [`MAX_CODING_AGENT_IDS`] of them,
/// each once. `#323 slack-system-bots`.
fn coding_agent_ids(field: &str, ids: Option<Vec<String>>) -> Result<Vec<String>, ConfigError> {
    let ids = ids.unwrap_or_default();
    if ids.len() > MAX_CODING_AGENT_IDS {
        return Err(ConfigError::Invalid {
            field: field.to_owned(),
            detail: format!(
                "names {} accounts; at most {MAX_CODING_AGENT_IDS}",
                ids.len()
            ),
        });
    }
    let mut kept: Vec<String> = Vec::with_capacity(ids.len());
    for id in ids {
        let id = id.trim().to_owned();
        if id.is_empty()
            || id.len() > MAX_ACCOUNT_ID_BYTES
            || id.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(ConfigError::Invalid {
                field: field.to_owned(),
                detail: format!(
                    "{id:?} is not an account id: give each as the provider writes it, such as \
                     U0123ABCD or a Discord snowflake, at most {MAX_ACCOUNT_ID_BYTES} bytes"
                ),
            });
        }
        if !kept.contains(&id) {
            kept.push(id);
        }
    }
    Ok(kept)
}

/// Read the shared limits from `[chat]`, or from `[discord]` where older files keep them.
fn chat_limits(chat: &FileChat, discord: &FileDiscord) -> Result<ChatLimits, ConfigError> {
    fn pick<T: Copy>(
        name: &str,
        chat: Option<T>,
        discord: Option<T>,
    ) -> Result<Option<T>, ConfigError> {
        match (chat, discord) {
            (Some(_), Some(_)) => Err(ConfigError::Invalid {
                field: format!("chat.{name}"),
                detail: format!("is also set as discord.{name}; keep exactly one"),
            }),
            (chat, discord) => Ok(chat.or(discord)),
        }
    }
    let default_fetch_limit = pick(
        "default_fetch_limit",
        chat.default_fetch_limit,
        discord.default_fetch_limit,
    )?
    .unwrap_or(DEFAULT_FETCH_LIMIT);
    let max_fetch_limit = pick(
        "max_fetch_limit",
        chat.max_fetch_limit,
        discord.max_fetch_limit,
    )?
    .unwrap_or(DEFAULT_MAX_FETCH_LIMIT);
    let max_count_scan = pick(
        "max_count_scan",
        chat.max_count_scan,
        discord.max_count_scan,
    )?
    .unwrap_or(DEFAULT_MAX_COUNT_SCAN);
    if default_fetch_limit == 0 || max_fetch_limit == 0 {
        return Err(ConfigError::Invalid {
            field: "discord.max_fetch_limit".to_owned(),
            detail: "fetch limits must be at least 1".to_owned(),
        });
    }
    if max_count_scan == 0 {
        return Err(ConfigError::Invalid {
            field: "discord.max_count_scan".to_owned(),
            detail: "must be at least 1, or counting can never answer anything".to_owned(),
        });
    }
    if default_fetch_limit > max_fetch_limit {
        return Err(ConfigError::Invalid {
            field: "discord.default_fetch_limit".to_owned(),
            detail: format!("{default_fetch_limit} exceeds max_fetch_limit {max_fetch_limit}"),
        });
    }
    Ok(ChatLimits {
        default_fetch_limit,
        max_fetch_limit,
        max_count_scan,
    })
}

/// Build the provider the legacy `[discord]` section describes, when it describes one.
///
/// Required when there is no `[[providers]]` entry, exactly as before multi-provider support.
/// Alongside other providers it is optional, but a section that configures a provider without a
/// credential is refused rather than silently ignored.
fn legacy_discord_provider<'e>(
    file: FileDiscord,
    get: &impl Fn(&str) -> Option<&'e str>,
    has_other_providers: bool,
) -> Result<Option<ProviderConfig>, ConfigError> {
    let Some(bot_token) = get(ENV_DISCORD_BOT_TOKEN)
        .map(Secret::new)
        .or(file.bot_token)
    else {
        if !has_other_providers {
            return Err(ConfigError::Missing("discord.bot_token".to_owned()));
        }
        let configures_a_provider = file.provider_name.is_some()
            || file.thread_api.is_some()
            || file.owner_user_id.is_some()
            || file.coding_agent_user_ids.is_some()
            || file.api_base.is_some()
            || file.request_timeout_seconds.is_some()
            || file.live_poll_seconds.is_some()
            || file.channel_registration.is_some()
            || file.upstream_read_marks.is_some()
            || file.markup.is_some()
            || file.max_post_chars.is_some()
            || file.max_post_bytes.is_some()
            || file.recent_view.is_some()
            || file.recent_view_shadow.is_some()
            || file.range_reads.is_some()
            || file.id_reads.is_some()
            || file.head_reads.is_some()
            || file.recent_many_reads.is_some()
            || file.thread_reads.is_some()
            || get(ENV_DISCORD_OWNER_USER_ID).is_some()
            || get(ENV_LIVE_POLL_SECONDS).is_some();
        if configures_a_provider {
            return Err(ConfigError::Invalid {
                field: "discord.bot_token".to_owned(),
                detail: "the [discord] section configures a provider but has no bot token; set \
                         one, or move those settings to a [[providers]] entry"
                    .to_owned(),
            });
        }
        return Ok(None);
    };
    if bot_token.expose().trim().is_empty() {
        return Err(ConfigError::Invalid {
            field: "discord.bot_token".to_owned(),
            detail: "is blank".to_owned(),
        });
    }

    let provider_name = file
        .provider_name
        .unwrap_or_else(|| "Discord".to_owned())
        .trim()
        .to_owned();
    validate_display_name("discord.provider_name", &provider_name)?;
    let request_timeout_seconds = file
        .request_timeout_seconds
        .unwrap_or(DEFAULT_PROVIDER_REQUEST_TIMEOUT_SECONDS);
    validate_request_timeout("discord.request_timeout_seconds", request_timeout_seconds)?;
    let live_poll_seconds = match get(ENV_LIVE_POLL_SECONDS) {
        Some(raw) => raw
            .trim()
            .parse::<u64>()
            .map_err(|e| ConfigError::Invalid {
                field: "discord.live_poll_seconds".to_owned(),
                detail: format!("{raw:?} is not a whole number of seconds ({e})"),
            })?,
        None => file.live_poll_seconds.unwrap_or(0),
    };
    validate_poll_seconds("discord.live_poll_seconds", live_poll_seconds)?;
    let coding_agent_user_ids =
        coding_agent_ids("discord.coding_agent_user_ids", file.coding_agent_user_ids)?;

    let discord = discord_protocol(
        "discord",
        provider_name.clone(),
        bot_token,
        get(ENV_DISCORD_OWNER_USER_ID)
            .map(str::to_owned)
            .or(file.owner_user_id),
        file.guild_id,
        file.api_base,
        request_timeout_seconds,
        file.channel_registration,
        file.thread_api,
        file.upstream_read_marks,
        file.markup,
        PostSize {
            chars: file.max_post_chars,
            bytes: file.max_post_bytes,
        },
        (file.recent_view, file.recent_view_shadow),
        BridgeReads {
            range: file.range_reads,
            ids: file.id_reads,
            heads: file.head_reads,
            recent_many: file.recent_many_reads,
            threads: file.thread_reads,
        },
    )?;
    Ok(Some(ProviderConfig {
        key: LEGACY_DISCORD_PROVIDER_KEY.to_owned(),
        name: provider_name,
        live_poll_seconds,
        backfill_requests_per_minute: DEFAULT_DISCORD_BACKFILL_REQUESTS_PER_MINUTE,
        coding_agent_user_ids,
        kind: ProviderKind::Discord(discord),
    }))
}

/// Validate and assemble one Discord-protocol provider; `prefix` names its section in errors.
#[allow(clippy::too_many_arguments)]
fn discord_protocol(
    prefix: &str,
    provider_name: String,
    bot_token: Secret,
    owner_user_id: Option<String>,
    guild_id: Option<String>,
    api_base: Option<String>,
    request_timeout_seconds: u64,
    channel_registration: Option<bool>,
    thread_api: Option<crate::threads::ThreadApi>,
    upstream_read_marks: Option<bool>,
    markup: Option<crate::render::Markup>,
    post_size: PostSize,
    (recent_view, recent_view_shadow): (Option<RecentView>, Option<bool>),
    bridge_reads: BridgeReads,
) -> Result<DiscordConfig, ConfigError> {
    let BridgeReads {
        range: range_reads,
        ids: id_reads,
        heads: head_reads,
        recent_many: recent_many_reads,
        threads: thread_reads,
    } = bridge_reads;
    let channel_registration = channel_registration.unwrap_or(false);
    let api_base = api_base.unwrap_or_else(|| DEFAULT_DISCORD_API_BASE.to_owned());
    let official_discord_host = is_official_discord_api_base(&api_base);
    if channel_registration && official_discord_host {
        return Err(ConfigError::Invalid {
            field: format!("{prefix}.channel_registration"),
            detail: "cannot be enabled with Discord's official API base: Discord does not implement the managed POST /channels and DELETE /channels/{id} contract; set the api_base to a compatible bridge"
                .to_owned(),
        });
    }
    if thread_api == Some(crate::threads::ThreadApi::Bridge) && official_discord_host {
        return Err(ConfigError::Invalid {
            field: format!("{prefix}.thread_api"),
            detail: "bridge threading requires the API base of a compatible bridge".to_owned(),
        });
    }
    let markup = markup.unwrap_or_default();
    let ceiling = if official_discord_host {
        Some((
            crate::discord::http::DISCORD_MAX_CONTENT_LEN,
            "characters",
            "Discord accepts",
        ))
    } else if markup == crate::render::Markup::GoogleChat {
        Some((
            crate::discord::http::GOOGLE_CHAT_MAX_MESSAGE_BYTES,
            "bytes",
            "Google Chat accepts",
        ))
    } else {
        None
    };
    validate_post_size(prefix, post_size, ceiling)?;
    let recent = recent_reads(
        prefix,
        thread_api.unwrap_or_default(),
        recent_view,
        recent_view_shadow,
    )?;
    // remote-ops-audit W10 `#287 bulk-reads`: a request only a compatible bridge serves, so any
    // other thread protocol refuses it by name rather than ignoring it.
    if range_reads.is_some() && thread_api != Some(crate::threads::ThreadApi::Bridge) {
        return Err(ConfigError::Invalid {
            field: format!("{prefix}.range_reads"),
            detail: "applies only with thread_api = \"bridge\": it asks a compatible bridge to \
                     read a span of time itself"
                .to_owned(),
        });
    }
    // remote-ops-audit W11 `#287 bulk-reads`: likewise a request only a compatible bridge serves.
    if id_reads.is_some() && thread_api != Some(crate::threads::ThreadApi::Bridge) {
        return Err(ConfigError::Invalid {
            field: format!("{prefix}.id_reads"),
            detail: "applies only with thread_api = \"bridge\": it asks a compatible bridge to \
                     look several messages up by id itself"
                .to_owned(),
        });
    }
    // remote-ops-audit W12 `#287 bulk-reads`: likewise a request only a compatible bridge serves.
    // Discord itself (`thread_api = "native"`) reads heads from its server channel lists anyway.
    if head_reads.is_some() && thread_api != Some(crate::threads::ThreadApi::Bridge) {
        return Err(ConfigError::Invalid {
            field: format!("{prefix}.head_reads"),
            detail: "applies only with thread_api = \"bridge\": it asks a compatible bridge for \
                     the newest message of several channels itself"
                .to_owned(),
        });
    }
    // remote-ops-audit W13 `#287 bulk-reads`: likewise. Discord itself has no read of several
    // channels.
    if recent_many_reads.is_some() && thread_api != Some(crate::threads::ThreadApi::Bridge) {
        return Err(ConfigError::Invalid {
            field: format!("{prefix}.recent_many_reads"),
            detail: "applies only with thread_api = \"bridge\": it asks a compatible bridge for \
                     the newest messages of several channels in one request"
                .to_owned(),
        });
    }
    // remote-ops-audit W14 `#287 bulk-reads`: likewise. Discord itself reads several threads its
    // own way (`thread_api = "native"`), with no setting.
    if thread_reads.is_some() && thread_api != Some(crate::threads::ThreadApi::Bridge) {
        return Err(ConfigError::Invalid {
            field: format!("{prefix}.thread_reads"),
            detail: "applies only with thread_api = \"bridge\": it asks a compatible bridge for \
                     the newest messages of several threads of a channel in one request"
                .to_owned(),
        });
    }
    // `#408 copy-upstream-link`: a guild that is not a snowflake could only form links that open
    // nothing, so it is refused here rather than at every copy.
    let guild_id = guild_id
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty());
    if let Some(guild) = &guild_id {
        if !(17..=20).contains(&guild.len()) || !guild.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(ConfigError::Invalid {
                field: format!("{prefix}.guild_id"),
                detail: format!("{guild:?} is not a Discord server (guild) id"),
            });
        }
    }
    Ok(DiscordConfig {
        provider_name,
        thread_api: thread_api.unwrap_or_default(),
        bot_token,
        owner_user_id: owner_user_id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty()),
        guild_id,
        api_base,
        request_timeout_seconds,
        channel_registration,
        upstream_read_marks: upstream_read_marks.unwrap_or(false),
        markup,
        max_post_chars: post_size.chars,
        max_post_bytes: post_size.bytes,
        recent,
        range_reads: range_reads.unwrap_or(false),
        id_reads: id_reads.unwrap_or(false),
        head_reads: head_reads.unwrap_or(false),
        recent_many_reads: recent_many_reads.unwrap_or(false),
        thread_reads: thread_reads.unwrap_or(false),
    })
}

/// Which reads a bridge has said it answers itself: `range_reads`, `id_reads`, `head_reads`,
/// `recent_many_reads` and `thread_reads`. remote-ops-audit W10 to W14 `#287 bulk-reads`.
#[derive(Clone, Copy, Debug, Default)]
struct BridgeReads {
    range: Option<bool>,
    ids: Option<bool>,
    heads: Option<bool>,
    recent_many: Option<bool>,
    threads: Option<bool>,
}

/// The smallest post size an operator may configure. Below it a reopened code fence and its
/// closing marker take most of a part, and a long message becomes dozens of posts.
pub const MIN_POST_SIZE: usize = 500;

/// A provider's configured post size: `max_post_chars` and `max_post_bytes`.
#[derive(Clone, Copy, Debug, Default)]
struct PostSize {
    chars: Option<usize>,
    bytes: Option<usize>,
}

/// Refuse a post size below [`MIN_POST_SIZE`], or above what the service behind the provider
/// accepts: `ceiling` is that service's maximum, the unit it counts, and how to say whose it is.
///
/// A ceiling in bytes bounds a character limit too: a character is at least one byte, so more
/// characters than the byte ceiling can never fit.
fn validate_post_size(
    prefix: &str,
    size: PostSize,
    ceiling: Option<(usize, &str, &str)>,
) -> Result<(), ConfigError> {
    for (name, value, unit) in [
        ("max_post_chars", size.chars, "characters"),
        ("max_post_bytes", size.bytes, "bytes"),
    ] {
        let Some(value) = value else { continue };
        let field = format!("{prefix}.{name}");
        if value < MIN_POST_SIZE {
            return Err(ConfigError::Invalid {
                field,
                detail: format!("must be at least {MIN_POST_SIZE}"),
            });
        }
        if let Some((max, ceiling_unit, whose)) = ceiling {
            if value > max && (unit == ceiling_unit || ceiling_unit == "bytes") {
                return Err(ConfigError::Invalid {
                    field,
                    detail: format!("{whose} at most {max} {ceiling_unit} in one message"),
                });
            }
        }
    }
    Ok(())
}

/// Validate a Discord-protocol provider's recent-read settings. `#208 persistent-cache`.
///
/// Both choose between two endpoints only a compatible bridge serves, so any other thread
/// protocol refuses them by name rather than ignoring them. A shadow compares the `/messages`
/// read with the Flat view, so it means nothing once Flat answers the read itself.
fn recent_reads(
    prefix: &str,
    thread_api: crate::threads::ThreadApi,
    view: Option<RecentView>,
    shadow: Option<bool>,
) -> Result<RecentReads, ConfigError> {
    if thread_api != crate::threads::ThreadApi::Bridge {
        for (name, set) in [
            ("recent_view", view.is_some()),
            ("recent_view_shadow", shadow.is_some()),
        ] {
            if set {
                return Err(ConfigError::Invalid {
                    field: format!("{prefix}.{name}"),
                    detail: "applies only with thread_api = \"bridge\": it chooses between two \
                             endpoints of a compatible bridge"
                        .to_owned(),
                });
            }
        }
    }
    let recent = RecentReads {
        view: view.unwrap_or_default(),
        shadow: shadow.unwrap_or(false),
    };
    if recent.shadow && recent.view == RecentView::Flat {
        return Err(ConfigError::Invalid {
            field: format!("{prefix}.recent_view_shadow"),
            detail: "compares the /messages read with the Flat view, so it does not apply with \
                     recent_view = \"flat\"; remove it"
                .to_owned(),
        });
    }
    Ok(recent)
}

/// Whether `key` may name a provider: short, lowercase, and safe in a setting or env var name.
fn valid_provider_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    (1..=32).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// The environment variable that supplies one `[[providers]]` entry's token.
#[must_use]
pub fn provider_token_env(key: &str) -> String {
    format!(
        "VIBE_TALK_PROVIDER_{}_TOKEN",
        key.to_ascii_uppercase().replace('-', "_")
    )
}

/// Validate and assemble one `[[providers]]` entry.
fn provider_entry<'e>(
    entry: FileProvider,
    get: &impl Fn(&str) -> Option<&'e str>,
) -> Result<ProviderConfig, ConfigError> {
    let key = entry.key.trim().to_owned();
    if !valid_provider_key(&key) {
        return Err(ConfigError::Invalid {
            field: "providers.key".to_owned(),
            detail: format!(
                "{key:?} must be 1 to 32 lowercase letters, digits, or hyphens, starting with a \
                 letter or digit"
            ),
        });
    }
    let field = |name: &str| format!("providers.{key}.{name}");
    let token = get(&provider_token_env(&key))
        .map(Secret::new)
        .or(entry.token)
        .ok_or_else(|| ConfigError::Missing(field("token")))?;
    if token.expose().trim().is_empty() {
        return Err(ConfigError::Invalid {
            field: field("token"),
            detail: "is blank".to_owned(),
        });
    }
    let request_timeout_seconds = entry
        .request_timeout_seconds
        .unwrap_or(DEFAULT_PROVIDER_REQUEST_TIMEOUT_SECONDS);
    validate_request_timeout(&field("request_timeout_seconds"), request_timeout_seconds)?;
    let live_poll_seconds = entry.live_poll_seconds.unwrap_or(0);
    validate_poll_seconds(&field("live_poll_seconds"), live_poll_seconds)?;
    let entry_backfill_reads = entry.backfill_requests_per_minute;
    let coding_agent_user_ids =
        coding_agent_ids(&field("coding_agent_user_ids"), entry.coding_agent_user_ids)?;
    let refuse = |name: &str, kind: &str| ConfigError::Invalid {
        field: field(name),
        detail: format!("does not apply to a provider of kind {kind:?}"),
    };
    let kind_name = entry.kind.trim().to_owned();
    let name = entry
        .name
        .unwrap_or_else(|| {
            if kind_name == "slack" {
                "Slack".to_owned()
            } else {
                "Discord".to_owned()
            }
        })
        .trim()
        .to_owned();
    validate_display_name(&field("name"), &name)?;
    let kind = match kind_name.as_str() {
        "discord" => {
            if entry.registered_channels_writable.is_some() {
                return Err(refuse("registered_channels_writable", "discord"));
            }
            if entry.channel_discovery.is_some() {
                return Err(refuse("channel_discovery", "discord"));
            }
            // A Discord-protocol bridge opts in to clearing with `upstream_read_marks`.
            if entry.upstream_clear.is_some() {
                return Err(refuse("upstream_clear", "discord"));
            }
            if entry.workspace_url.is_some() {
                return Err(refuse("workspace_url", "discord"));
            }
            if entry.calls_per_minute.is_some() {
                return Err(refuse("calls_per_minute", "discord"));
            }
            ProviderKind::Discord(discord_protocol(
                &format!("providers.{key}"),
                name.clone(),
                token,
                entry.owner_user_id,
                entry.guild_id,
                entry.api_base,
                request_timeout_seconds,
                entry.channel_registration,
                entry.thread_api,
                entry.upstream_read_marks,
                entry.markup,
                PostSize {
                    chars: entry.max_post_chars,
                    bytes: entry.max_post_bytes,
                },
                (entry.recent_view, entry.recent_view_shadow),
                BridgeReads {
                    range: entry.range_reads,
                    ids: entry.id_reads,
                    heads: entry.head_reads,
                    recent_many: entry.recent_many_reads,
                    threads: entry.thread_reads,
                },
            )?)
        }
        "slack" => {
            if entry.thread_api.is_some() {
                return Err(refuse("thread_api", "slack"));
            }
            if entry.recent_view.is_some() {
                return Err(refuse("recent_view", "slack"));
            }
            if entry.recent_view_shadow.is_some() {
                return Err(refuse("recent_view_shadow", "slack"));
            }
            if entry.range_reads.is_some() {
                return Err(refuse("range_reads", "slack"));
            }
            if entry.id_reads.is_some() {
                return Err(refuse("id_reads", "slack"));
            }
            if entry.head_reads.is_some() {
                return Err(refuse("head_reads", "slack"));
            }
            if entry.recent_many_reads.is_some() {
                return Err(refuse("recent_many_reads", "slack"));
            }
            if entry.thread_reads.is_some() {
                return Err(refuse("thread_reads", "slack"));
            }
            if entry.upstream_read_marks.is_some() {
                return Err(refuse("upstream_read_marks", "slack"));
            }
            // A Slack provider's text is Slack's by definition; there is nothing to choose.
            if entry.markup.is_some() {
                return Err(refuse("markup", "slack"));
            }
            if entry.guild_id.is_some() {
                return Err(refuse("guild_id", "slack"));
            }
            // `#408 copy-upstream-link`: a workspace address no permalink can be formed on is
            // refused here, as a bad API base is, rather than silently forming no link.
            let workspace_url = entry
                .workspace_url
                .map(|url| url.trim().to_owned())
                .filter(|url| !url.is_empty());
            if let Some(url) = &workspace_url {
                if crate::upstream_url::workspace_origin(url).is_none() {
                    return Err(ConfigError::Invalid {
                        field: field("workspace_url"),
                        detail: format!(
                            "{url:?} is not an https workspace address (https://acme.slack.com)"
                        ),
                    });
                }
            }
            let api_base = entry
                .api_base
                .unwrap_or_else(|| DEFAULT_SLACK_API_BASE.to_owned());
            if !reqwest::Url::parse(&api_base)
                .is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
            {
                return Err(ConfigError::Invalid {
                    field: field("api_base"),
                    detail: format!("{api_base:?} is not an http or https URL"),
                });
            }
            let post_size = PostSize {
                chars: entry.max_post_chars,
                bytes: entry.max_post_bytes,
            };
            let ceiling = crate::slack::is_official_slack_api_base(&api_base).then_some((
                crate::slack::SLACK_MAX_TEXT_CHARS,
                "characters",
                "Slack keeps",
            ));
            validate_post_size(&format!("providers.{key}"), post_size, ceiling)?;
            let calls_per_minute = entry.calls_per_minute.unwrap_or_default();
            for (method, n) in &calls_per_minute {
                if !method.contains('.') || method.chars().any(char::is_whitespace) {
                    return Err(ConfigError::Invalid {
                        field: field("calls_per_minute"),
                        detail: format!(
                            "{method:?} is not a Slack Web API method (conversations.history)"
                        ),
                    });
                }
                if !(1..=1000).contains(n) {
                    return Err(ConfigError::Invalid {
                        field: field("calls_per_minute"),
                        detail: format!("{method} = {n}: choose 1 to 1000 requests a minute"),
                    });
                }
            }
            ProviderKind::Slack(SlackSettings {
                api_base,
                token,
                owner_user_id: entry
                    .owner_user_id
                    .map(|id| id.trim().to_owned())
                    .filter(|id| !id.is_empty()),
                request_timeout_seconds,
                channel_registration: entry.channel_registration.unwrap_or(true),
                registered_channels_writable: entry.registered_channels_writable.unwrap_or(false),
                channel_discovery: entry.channel_discovery.unwrap_or(true),
                upstream_clear: entry.upstream_clear.unwrap_or(false),
                max_post_chars: post_size.chars,
                max_post_bytes: post_size.bytes,
                workspace_url,
                calls_per_minute,
            })
        }
        other => {
            return Err(ConfigError::Invalid {
                field: field("kind"),
                detail: format!("unknown kind {other:?}; choose discord or slack"),
            })
        }
    };
    let default_reads = match &kind {
        ProviderKind::Slack(_) => DEFAULT_SLACK_BACKFILL_REQUESTS_PER_MINUTE,
        ProviderKind::Discord(_) => DEFAULT_DISCORD_BACKFILL_REQUESTS_PER_MINUTE,
    };
    let backfill_requests_per_minute = match entry_backfill_reads {
        Some(value) => match u32::try_from(value) {
            Ok(reads) if (1..=MAX_BACKFILL_REQUESTS_PER_MINUTE).contains(&reads) => reads,
            _ => {
                return Err(ConfigError::Invalid {
                    field: field("backfill_requests_per_minute"),
                    detail: format!(
                    "must be 1 to {MAX_BACKFILL_REQUESTS_PER_MINUTE} reads a minute; got {value}"
                ),
                })
            }
        },
        None => default_reads,
    };
    Ok(ProviderConfig {
        key,
        name,
        live_poll_seconds,
        backfill_requests_per_minute,
        coding_agent_user_ids,
        kind,
    })
}

/// Give every channel the key of the provider it belongs to, refusing any that cannot be placed.
fn resolve_channel_providers(
    channels: Vec<ChannelInfo>,
    providers: &[ProviderConfig],
) -> Result<Vec<ChannelInfo>, ConfigError> {
    let default = default_provider_key(providers);
    channels
        .into_iter()
        .map(|mut channel| {
            let key = match channel.provider.take() {
                Some(named) => {
                    let named = named.trim().to_owned();
                    if !providers.iter().any(|provider| provider.key == named) {
                        return Err(ConfigError::Invalid {
                            field: "channels.provider".to_owned(),
                            detail: format!(
                                "channel {} names provider {named:?}, which is not configured",
                                channel.id
                            ),
                        });
                    }
                    named
                }
                None => default
                    .ok_or_else(|| ConfigError::Invalid {
                        field: "channels.provider".to_owned(),
                        detail: format!(
                            "channel {} must name its provider: this deployment has several and \
                             no legacy [discord] section to default to",
                            channel.id
                        ),
                    })?
                    .to_owned(),
            };
            channel.provider = Some(key);
            Ok(channel)
        })
        .collect()
}

fn validate_channels(channels: &[ChannelInfo]) -> Result<(), ConfigError> {
    if channels.is_empty() {
        return Err(ConfigError::Missing("channels".to_owned()));
    }
    let mut seen = std::collections::BTreeSet::new();
    for channel in channels {
        if channel.id.as_str().is_empty() {
            return Err(ConfigError::Invalid {
                field: "channels.id".to_owned(),
                detail: "is blank".to_owned(),
            });
        }
        if !seen.insert(channel.id.clone()) {
            return Err(ConfigError::Invalid {
                field: "channels.id".to_owned(),
                detail: format!("{} is listed twice", channel.id),
            });
        }
    }
    Ok(())
}

/// Parse the `VIBE_TALK_CHANNELS` form: `id:label[:rw|:ro[:provider]]`, comma-separated.
///
/// A missing mode means read-only; a missing provider means the deployment's default provider.
fn parse_channel_spec(spec: &str) -> Result<Vec<ChannelInfo>, ConfigError> {
    let mut out = Vec::new();
    for entry in spec.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let mut parts = entry.split(':');
        let id = parts.next().unwrap_or_default().trim();
        let label = parts.next().unwrap_or_default().trim();
        let mode = parts.next().unwrap_or("ro").trim();
        let provider = parts
            .next()
            .map(str::trim)
            .filter(|provider| !provider.is_empty())
            .map(str::to_owned);
        if parts.next().is_some() {
            return Err(ConfigError::Invalid {
                field: ENV_CHANNELS.to_owned(),
                detail: format!("{entry:?} has more than four colon-separated fields"),
            });
        }
        if id.is_empty() || label.is_empty() {
            return Err(ConfigError::Invalid {
                field: ENV_CHANNELS.to_owned(),
                detail: format!("{entry:?} must be id:label[:rw|:ro[:provider]]"),
            });
        }
        let writable = match mode {
            "rw" => true,
            "ro" => false,
            other => {
                return Err(ConfigError::Invalid {
                    field: ENV_CHANNELS.to_owned(),
                    detail: format!("{other:?} is not rw or ro"),
                })
            }
        };
        out.push(ChannelInfo {
            id: ChannelId(id.to_owned()),
            label: label.to_owned(),
            writable,
            alias: None,
            added: false,
            provider,
            write_source: Some(crate::model::WriteSource::Configuration),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    const FULL: &str = r#"
[server]
bind = "127.0.0.1:9000"

[discord]
bot_token = "file-discord-token"

[auth]
read_token = "read-token-that-is-long-enough"
write_token = "write-token-that-is-long-enough"

[[channels]]
id = "111"
label = "lead"
writable = true
"#;

    /// Slack alongside a Google Chat bridge, with no legacy `[discord]` section.
    const MULTI: &str = r#"
[auth]
read_token = "read-token-that-is-long-enough"
write_token = "write-token-that-is-long-enough"

[chat]
default_fetch_limit = 30

[[providers]]
key = "gchat"
kind = "discord"
name = "Google Chat"
api_base = "http://127.0.0.1:18765/api/v10"
token = "bridge-token"
channel_registration = true
thread_api = "off"

[[providers]]
key = "slack"
kind = "slack"
token = "xoxb-slack-token"
owner_user_id = " U0OWNER001 "
live_poll_seconds = 15

[[channels]]
id = "900000000000000201"
label = "homebase"
provider = "gchat"

[[channels]]
id = "C0123ABCDE"
label = "team"
writable = true
provider = "slack"
"#;

    #[test]
    fn documents_token_sources_are_alternatives() {
        let base = format!(
            "{FULL}\n[documents]\ngithub_token_command = [\"/bin/echo\", \"tok\"]\nhttps_proxy = \"http://fwdproxy:8080\"\n"
        );
        let cfg = Config::from_toml_and_env(&base, &env(&[])).expect("valid");
        assert_eq!(cfg.documents.github_token_command, ["/bin/echo", "tok"]);
        assert_eq!(
            cfg.documents.https_proxy.as_deref(),
            Some("http://fwdproxy:8080")
        );
        let both = format!("{base}github_token_file = \"/tmp/token\"\n");
        let error = Config::from_toml_and_env(&both, &env(&[])).expect_err("both refused");
        assert!(
            error.to_string().contains("github_token_command"),
            "{error}"
        );
    }

    #[test]
    fn documents_scoped_github_configuration_validates_and_normalizes_names() {
        let documents = r#"
[documents]
github_token_files = { Octo = "/run/secrets/octo", Widgets = "/run/secrets/widgets" }
github_allowed_repositories = ["Octo/Notes", "Widgets/Docs"]
"#;
        let parse =
            |documents: &str| Config::from_toml_and_env(&format!("{FULL}{documents}"), &env(&[]));
        let config = parse(documents).expect("valid scoped config").documents;
        assert_eq!(
            config.github_token_files["octo"],
            Path::new("/run/secrets/octo")
        );
        assert_eq!(
            config
                .github_allowed_repositories
                .expect("repository allowlist"),
            ["octo/notes".to_owned(), "widgets/docs".to_owned()].into()
        );
        for invalid in [
            format!("{documents}github_token_file = \"/run/secrets/shared\""),
            format!("{documents}github_token_command = [\"gh\", \"auth\", \"token\"]"),
            documents.replace("/run/secrets/octo", "relative"),
            documents.replace("Octo/Notes", "Octo/../Notes"),
            documents.replace("Widgets =", "octo ="),
        ] {
            assert!(parse(&invalid).is_err(), "invalid scoped config accepted");
        }
    }

    #[test]
    fn documents_proxy_comes_from_the_environment_and_the_file_wins() {
        // `#2634`: no file setting: the environment's proxy is used.
        let cfg = Config::from_toml_and_env(FULL, &env(&[("HTTPS_PROXY", "http://envproxy:8080")]))
            .expect("valid");
        assert_eq!(
            cfg.documents.https_proxy.as_deref(),
            Some("http://envproxy:8080")
        );
        // The file setting wins over the environment.
        let text = format!("{FULL}\n[documents]\nhttps_proxy = \"http://fwdproxy:8080\"\n");
        let cfg =
            Config::from_toml_and_env(&text, &env(&[("HTTPS_PROXY", "http://envproxy:8080")]))
                .expect("valid");
        assert_eq!(
            cfg.documents.https_proxy.as_deref(),
            Some("http://fwdproxy:8080")
        );
        // No proxy anywhere: none.
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid");
        assert_eq!(cfg.documents.https_proxy, None);
    }

    #[test]
    fn documents_helper_fallbacks_load_and_can_be_turned_off() {
        let text = format!(
            "{FULL}\n[documents]\ngithub_token_command = [\"/placeholder/bin/gh\", \"auth\", \"token\"]\ngithub_token_helper_fallbacks = [\"/placeholder/home/.local/opt/gh/usr/bin/gh\", \"gh\"]\ngithub_token_helper_denylist = [\"/placeholder/bin/gh-wrapper\"]\n"
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid");
        assert_eq!(
            cfg.documents.github_token_helper_fallbacks,
            Some(vec![
                PathBuf::from("/placeholder/home/.local/opt/gh/usr/bin/gh"),
                PathBuf::from("gh"),
            ])
        );
        assert_eq!(
            cfg.documents.github_token_helper_denylist,
            ["/placeholder/bin/gh-wrapper"]
        );
        let off = format!(
            "{FULL}\n[documents]\ngithub_token_command = [\"/placeholder/bin/gh\", \"auth\", \"token\"]\ngithub_token_helper_fallbacks = []\n"
        );
        let cfg = Config::from_toml_and_env(&off, &env(&[])).expect("valid");
        assert_eq!(
            cfg.documents.github_token_helper_fallbacks,
            Some(Vec::new())
        );
        assert!(
            crate::documents::HelperFallbacks::from_config(&cfg.documents)
                .candidates
                .is_empty()
        );
    }

    /// `#408 copy-upstream-link`: the two settings a message's own link is formed from load on
    /// their own kinds, are refused on the other, and a value no link can be formed from is
    /// refused by name.
    #[test]
    fn a_guild_and_a_workspace_load_for_copy_upstream_link() {
        let text = MULTI
            .replace(
                "channel_registration = true\nthread_api = \"off\"",
                "channel_registration = true\nthread_api = \"off\"\nguild_id = \"900000000000000001\"",
            )
            .replace(
                "live_poll_seconds = 15",
                "live_poll_seconds = 15\nworkspace_url = \"https://acme.slack.com/\"",
            );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid");
        let ProviderKind::Discord(gchat) = &cfg.provider("gchat").expect("gchat").kind else {
            panic!("gchat is a Discord-protocol bridge");
        };
        assert_eq!(gchat.guild_id.as_deref(), Some("900000000000000001"));
        let ProviderKind::Slack(slack) = &cfg.provider("slack").expect("slack").kind else {
            panic!("slack is a Slack provider");
        };
        assert_eq!(
            slack.workspace_url.as_deref(),
            Some("https://acme.slack.com/")
        );

        for (bad, field) in [
            (
                MULTI.replace(
                    "thread_api = \"off\"",
                    "thread_api = \"off\"\nguild_id = \"general\"",
                ),
                "providers.gchat.guild_id",
            ),
            (
                MULTI.replace(
                    "thread_api = \"off\"",
                    "thread_api = \"off\"\nworkspace_url = \"https://acme.slack.com\"",
                ),
                "providers.gchat.workspace_url",
            ),
            (
                MULTI.replace(
                    "live_poll_seconds = 15",
                    "live_poll_seconds = 15\nguild_id = \"900000000000000001\"",
                ),
                "providers.slack.guild_id",
            ),
            (
                MULTI.replace(
                    "live_poll_seconds = 15",
                    "live_poll_seconds = 15\nworkspace_url = \"acme.slack.com\"",
                ),
                "providers.slack.workspace_url",
            ),
        ] {
            let refused = Config::from_toml_and_env(&bad, &env(&[])).expect_err("refused");
            match refused {
                ConfigError::Invalid { field: named, .. } => assert_eq!(named, field),
                other => panic!("{other:?} is not the refusal of {field}"),
            }
        }
    }

    /// `#617 cold-load-first-paint`: a Slack provider's ceilings per method load, and a value out
    /// of range, a name that is no method, or the key on a Discord-protocol provider is refused.
    #[test]
    fn a_slack_provider_s_calls_per_minute_load_and_bad_ones_are_refused() {
        let text = MULTI.replace(
            "live_poll_seconds = 15",
            "live_poll_seconds = 15\ncalls_per_minute = { \"conversations.history\" = 12 }",
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid");
        let ProviderKind::Slack(slack) = &cfg.provider("slack").expect("slack").kind else {
            panic!("slack is a Slack provider");
        };
        assert_eq!(
            slack.calls_per_minute.get("conversations.history"),
            Some(&12)
        );
        for (bad, field) in [
            (
                MULTI.replace(
                    "live_poll_seconds = 15",
                    "live_poll_seconds = 15\ncalls_per_minute = { \"conversations.history\" = 0 }",
                ),
                "providers.slack.calls_per_minute",
            ),
            (
                MULTI.replace(
                    "live_poll_seconds = 15",
                    "live_poll_seconds = 15\ncalls_per_minute = { history = 10 }",
                ),
                "providers.slack.calls_per_minute",
            ),
            (
                MULTI.replace(
                    "thread_api = \"off\"",
                    "thread_api = \"off\"\ncalls_per_minute = { \"conversations.history\" = 10 }",
                ),
                "providers.gchat.calls_per_minute",
            ),
        ] {
            let refused = Config::from_toml_and_env(&bad, &env(&[])).expect_err("refused");
            match refused {
                ConfigError::Invalid { field: named, .. } => assert_eq!(named, field),
                other => panic!("{other:?} is not the refusal of {field}"),
            }
        }
    }

    #[test]
    fn several_providers_load_without_a_legacy_discord_section() {
        let cfg = Config::from_toml_and_env(MULTI, &env(&[])).expect("valid multi config");
        let keys: Vec<&str> = cfg.providers.iter().map(|p| p.key.as_str()).collect();
        assert_eq!(keys, ["gchat", "slack"]);
        assert_eq!(cfg.default_provider_key(), None);
        assert_eq!(cfg.chat.default_fetch_limit, 30);
        assert_eq!(cfg.live_poll_seconds(), 15);

        let gchat = cfg.provider("gchat").expect("gchat");
        assert_eq!(gchat.name, "Google Chat");
        assert_eq!(gchat.namespace(), "http://127.0.0.1:18765/api/v10");
        let ProviderKind::Discord(bridge) = &gchat.kind else {
            panic!("gchat is a Discord-protocol bridge");
        };
        assert!(bridge.channel_registration);
        assert_eq!(bridge.thread_api, crate::threads::ThreadApi::Off);
        assert_eq!(bridge.bot_token.expose(), "bridge-token");

        let slack = cfg.provider("slack").expect("slack");
        assert_eq!(slack.name, "Slack");
        assert_eq!(slack.namespace(), "slack:https://slack.com/api");
        assert_eq!(slack.owner_user_id(), Some("U0OWNER001"));
        let ProviderKind::Slack(settings) = &slack.kind else {
            panic!("slack is a Slack provider");
        };
        assert_eq!(settings.api_base, DEFAULT_SLACK_API_BASE);
        assert!(
            settings.channel_registration,
            "Slack links are accepted by default"
        );
        assert!(settings.channel_discovery);
        assert!(!settings.registered_channels_writable);
        assert!(
            !settings.upstream_clear,
            "clearing unread in Slack is off unless the deployment turns it on"
        );

        let providers: Vec<Option<&str>> = cfg
            .channels
            .iter()
            .map(|channel| channel.provider.as_deref())
            .collect();
        assert_eq!(providers, [Some("gchat"), Some("slack")]);
    }

    /// The limit a Slack provider's client is built with, from its settings.
    fn slack_post_limit(cfg: &Config, key: &str) -> crate::chat::PostLimit {
        let ProviderKind::Slack(settings) = &cfg.provider(key).expect("slack").kind else {
            panic!("{key} is a Slack provider");
        };
        crate::slack::SlackConfig {
            provider_name: "Slack".to_owned(),
            api_base: settings.api_base.clone(),
            token: settings.token.clone(),
            owner_user_id: None,
            request_timeout_seconds: settings.request_timeout_seconds,
            channel_registration: settings.channel_registration,
            registered_channels_writable: settings.registered_channels_writable,
            channel_discovery: settings.channel_discovery,
            upstream_clear: settings.upstream_clear,
            max_post_chars: settings.max_post_chars,
            max_post_bytes: settings.max_post_bytes,
            workspace_url: settings.workspace_url.clone(),
        }
        .post_limit()
    }

    /// The limit a Discord-protocol provider's client is built with.
    fn bridge_post_limit(cfg: &Config, key: &str) -> crate::chat::PostLimit {
        let ProviderKind::Discord(discord) = &cfg.provider(key).expect("provider").kind else {
            panic!("{key} is a Discord-protocol provider");
        };
        discord.post_limit()
    }

    /// `#263 post-split-per-provider`. Every post used to be cut at Discord's 2000 characters;
    /// each provider now says how much one post may carry, counted as that provider counts it.
    #[test]
    fn each_provider_says_how_much_one_post_may_carry() {
        use crate::chat::{PostEscaping, PostLimit};

        // Discord itself takes its own 2000 characters, and a byte limit only adds to that.
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert_eq!(bridge_post_limit(&cfg, "discord"), PostLimit::chars(2000));
        let text = FULL.replace("[discord]", "[discord]\nmax_post_bytes = 1500");
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("a byte limit for Discord");
        assert_eq!(
            bridge_post_limit(&cfg, "discord"),
            PostLimit {
                max_chars: Some(2000),
                max_bytes: Some(1500),
                escaping: PostEscaping::Verbatim,
            }
        );

        // A bridge that says nothing is sent what bridges have always been sent: nothing longer
        // than it has accepted before. Slack itself, its own ceiling less a margin, escaped.
        let cfg = Config::from_toml_and_env(MULTI, &env(&[])).expect("valid multi config");
        assert_eq!(bridge_post_limit(&cfg, "gchat"), PostLimit::chars(2000));
        assert_eq!(
            slack_post_limit(&cfg, "slack"),
            PostLimit::chars(crate::slack::SLACK_DEFAULT_POST_CHARS)
                .escaped(PostEscaping::HtmlEntities)
        );

        // A bridge that says what it accepts is held to exactly that, in the unit it gave.
        let text = MULTI.replace(
            "thread_api = \"off\"",
            "thread_api = \"off\"\nmax_post_bytes = 30000",
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("a bridge byte limit");
        assert_eq!(bridge_post_limit(&cfg, "gchat"), PostLimit::bytes(30_000));

        // A bridge serving Google Chat is held to Google Chat's own ceiling as well, so a limit
        // in characters cannot carry more bytes than Google Chat takes.
        let text = MULTI.replace(
            "thread_api = \"off\"",
            "thread_api = \"off\"\nmarkup = \"google-chat\"\nmax_post_chars = 20000",
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("a Google Chat bridge");
        assert_eq!(
            bridge_post_limit(&cfg, "gchat"),
            PostLimit {
                max_chars: Some(20_000),
                max_bytes: Some(crate::discord::http::GOOGLE_CHAT_MAX_MESSAGE_BYTES),
                escaping: PostEscaping::Verbatim,
            }
        );

        // A Slack bridge that says nothing is cut to what Slack recommends for one message, in
        // bytes as sent (`#463 slack-text-fidelity`); one that says what it takes is held to that.
        let bridged = MULTI.replace(
            "kind = \"slack\"\n",
            "kind = \"slack\"\napi_base = \"http://127.0.0.1:18766/api\"\n",
        );
        let cfg = Config::from_toml_and_env(&bridged, &env(&[])).expect("a Slack bridge");
        assert_eq!(
            slack_post_limit(&cfg, "slack"),
            PostLimit::bytes(crate::slack::SLACK_BRIDGE_DEFAULT_POST_BYTES)
                .escaped(PostEscaping::HtmlEntities)
        );
        let text = bridged.replace(
            "live_poll_seconds = 15",
            "live_poll_seconds = 15\nmax_post_bytes = 3000",
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("a Slack bridge limit");
        assert_eq!(
            slack_post_limit(&cfg, "slack"),
            PostLimit::bytes(3000).escaped(PostEscaping::HtmlEntities)
        );
        let text = bridged.replace(
            "live_poll_seconds = 15",
            "live_poll_seconds = 15\nmax_post_chars = 12000",
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("a Slack bridge limit");
        assert_eq!(
            slack_post_limit(&cfg, "slack"),
            PostLimit::chars(12_000).escaped(PostEscaping::HtmlEntities)
        );
    }

    #[test]
    fn a_post_size_the_service_would_not_accept_is_refused_by_name() {
        let refused = |text: &str, expected: &str| {
            let error = Config::from_toml_and_env(text, &env(&[]))
                .expect_err("a post size out of range must not start the server");
            assert!(
                matches!(&error, ConfigError::Invalid { field, .. } if field == expected),
                "{expected}: {error}"
            );
        };
        refused(
            &FULL.replace("[discord]", "[discord]\nmax_post_chars = 2001"),
            "discord.max_post_chars",
        );
        refused(
            &FULL.replace("[discord]", "[discord]\nmax_post_bytes = 499"),
            "discord.max_post_bytes",
        );
        refused(
            &MULTI.replace(
                "thread_api = \"off\"",
                "thread_api = \"off\"\nmarkup = \"google-chat\"\nmax_post_bytes = 32001",
            ),
            "providers.gchat.max_post_bytes",
        );
        refused(
            &MULTI.replace(
                "live_poll_seconds = 15",
                "live_poll_seconds = 15\nmax_post_chars = 40001",
            ),
            "providers.slack.max_post_chars",
        );
        // Within range is accepted, and a bridge's own ceiling is the operator's to know.
        for text in [
            MULTI.replace(
                "thread_api = \"off\"",
                "thread_api = \"off\"\nmax_post_chars = 100000",
            ),
            MULTI.replace(
                "live_poll_seconds = 15",
                "live_poll_seconds = 15\nmax_post_chars = 40000\nmax_post_bytes = 90000",
            ),
        ] {
            Config::from_toml_and_env(&text, &env(&[])).expect("within range");
        }
    }

    #[test]
    fn a_provider_token_can_come_from_the_environment() {
        let text = MULTI.replace("token = \"xoxb-slack-token\"\n", "");
        assert!(matches!(
            Config::from_toml_and_env(&text, &env(&[])),
            Err(ConfigError::Missing(field)) if field == "providers.slack.token"
        ));
        let cfg = Config::from_toml_and_env(
            &text,
            &env(&[("VIBE_TALK_PROVIDER_SLACK_TOKEN", "xoxp-from-env")]),
        )
        .expect("token from the environment");
        assert_eq!(
            cfg.provider("slack").expect("slack").token().expose(),
            "xoxp-from-env"
        );
        assert_eq!(
            provider_token_env("google-chat"),
            "VIBE_TALK_PROVIDER_GOOGLE_CHAT_TOKEN"
        );
    }

    #[test]
    fn the_legacy_section_is_the_default_provider_beside_new_ones() {
        let text = format!(
            "{FULL}\n[[providers]]\nkey = \"slack\"\nkind = \"slack\"\ntoken = \"xoxb-t\"\n\n\
             [[channels]]\nid = \"C0123ABCDE\"\nlabel = \"team\"\nprovider = \"slack\"\n"
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("legacy plus slack");
        assert_eq!(cfg.providers[0].key, LEGACY_DISCORD_PROVIDER_KEY);
        assert_eq!(
            cfg.default_provider_key(),
            Some(LEGACY_DISCORD_PROVIDER_KEY)
        );
        assert_eq!(cfg.channels[0].provider.as_deref(), Some("discord"));
        assert_eq!(cfg.channels[1].provider.as_deref(), Some("slack"));
        assert!(cfg.discord().is_some());
    }

    #[test]
    fn coding_agents_are_named_per_provider_and_a_slack_provider_never_guesses() {
        // `#323 slack-system-bots`.
        let cfg = Config::from_toml_and_env(MULTI, &env(&[])).expect("valid");
        let gchat = cfg.provider("gchat").expect("gchat");
        let slack = cfg.provider("slack").expect("slack");
        assert!(gchat.coding_agent_user_ids.is_empty());
        assert!(
            !gchat.coding_agents_named_only(),
            "a Discord-protocol provider that names nobody keeps the guess"
        );
        assert!(slack.coding_agent_user_ids.is_empty());
        assert!(
            slack.coding_agents_named_only(),
            "a Slack provider's channels carry system bots: no guess"
        );

        let named = MULTI
            .replace(
                "thread_api = \"off\"",
                "thread_api = \"off\"\ncoding_agent_user_ids = [\"900000000000000001\"]",
            )
            .replace(
                "live_poll_seconds = 15",
                "live_poll_seconds = 15\ncoding_agent_user_ids = [\" U0AGENT001\", \"W0AGENT002 \", \"U0AGENT001\"]",
            );
        let cfg = Config::from_toml_and_env(&named, &env(&[])).expect("valid");
        let gchat = cfg.provider("gchat").expect("gchat");
        assert_eq!(gchat.coding_agent_user_ids, ["900000000000000001"]);
        assert!(
            gchat.coding_agents_named_only(),
            "named agents end the guess"
        );
        assert_eq!(
            cfg.provider("slack").expect("slack").coding_agent_user_ids,
            ["U0AGENT001", "W0AGENT002"],
            "trimmed, each once, in order"
        );

        let refused = |list: &str| {
            let text = MULTI.replace(
                "live_poll_seconds = 15",
                &format!("live_poll_seconds = 15\ncoding_agent_user_ids = {list}"),
            );
            match Config::from_toml_and_env(&text, &env(&[])) {
                Err(ConfigError::Invalid { field, .. }) => {
                    assert_eq!(field, "providers.slack.coding_agent_user_ids", "{list}");
                }
                other => panic!("{list} was not refused: {other:?}"),
            }
        };
        refused("[\"\"]");
        refused("[\"U0 AGENT\"]");
        refused("[\"U0\\nAGENT\"]");
        refused(&format!("[\"{}\"]", "U".repeat(65)));
        refused(&format!(
            "[{}]",
            (0..=MAX_CODING_AGENT_IDS)
                .map(|n| format!("\"U{n:08}\""))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    #[test]
    fn the_legacy_discord_section_may_name_its_coding_agents() {
        let text = crate::testing::config_toml().replace(
            "[discord]\n",
            "[discord]\ncoding_agent_user_ids = [\"20\"]\n",
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid");
        let discord = cfg
            .provider(LEGACY_DISCORD_PROVIDER_KEY)
            .expect("the legacy provider");
        assert_eq!(discord.coding_agent_user_ids, ["20"]);
        assert!(discord.coding_agents_named_only());
        // Beside other providers, a [discord] section with only this and no token configures a
        // provider it cannot reach, and is refused as every such section is.
        let orphan = MULTI.replace(
            "[chat]",
            "[discord]\ncoding_agent_user_ids = [\"20\"]\n\n[chat]",
        );
        assert!(matches!(
            Config::from_toml_and_env(&orphan, &env(&[])),
            Err(ConfigError::Invalid { field, .. }) if field == "discord.bot_token"
        ));
    }

    #[test]
    fn a_slack_provider_may_opt_in_to_clearing_unread_in_slack() {
        // `#258 slack-clear-unread`.
        let text = MULTI.replace(
            "live_poll_seconds = 15",
            "live_poll_seconds = 15\nupstream_clear = true",
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid");
        let ProviderKind::Slack(settings) = &cfg.provider("slack").expect("slack").kind else {
            panic!("slack is a Slack provider");
        };
        assert!(settings.upstream_clear);
        let router = crate::providers::ChatRouter::from_config(&cfg).expect("clients");
        assert!(crate::chat::ChatClient::supports_upstream_clear(&router));
        let wrong = MULTI.replace(
            "live_poll_seconds = 15",
            "live_poll_seconds = 15\nupstream_clear = \"yes\"",
        );
        assert!(matches!(
            Config::from_toml_and_env(&wrong, &env(&[])),
            Err(ConfigError::Parse(_))
        ));
    }

    #[test]
    fn provider_mistakes_are_refused_by_name() {
        let invalid = |text: String, wanted: &str| match Config::from_toml_and_env(&text, &env(&[]))
        {
            Err(ConfigError::Invalid { field, .. }) => assert_eq!(field, wanted, "{text}"),
            other => panic!("expected {wanted} to be refused, got {other:?}"),
        };
        // A channel with no provider, in a deployment with several and no legacy default.
        invalid(
            MULTI.replace("provider = \"gchat\"\n", ""),
            "channels.provider",
        );
        // A channel naming a provider that does not exist.
        invalid(
            MULTI.replace("provider = \"slack\"\n", "provider = \"teams\"\n"),
            "channels.provider",
        );
        invalid(
            MULTI.replace("key = \"slack\"", "key = \"Slack\""),
            "providers.key",
        );
        invalid(
            MULTI.replace("key = \"slack\"", "key = \"gchat\""),
            "providers.key",
        );
        invalid(
            MULTI.replace("kind = \"slack\"", "kind = \"teams\""),
            "providers.slack.kind",
        );
        invalid(
            MULTI.replace("live_poll_seconds = 15", "live_poll_seconds = 2"),
            "providers.slack.live_poll_seconds",
        );
        invalid(
            MULTI.replace(
                "live_poll_seconds = 15",
                "live_poll_seconds = 15\nthread_api = \"off\"",
            ),
            "providers.slack.thread_api",
        );
        invalid(
            MULTI.replace(
                "thread_api = \"off\"",
                "thread_api = \"off\"\nchannel_discovery = true",
            ),
            "providers.gchat.channel_discovery",
        );
        // A Discord-protocol bridge opts in to clearing with `upstream_read_marks` instead.
        invalid(
            MULTI.replace(
                "thread_api = \"off\"",
                "thread_api = \"off\"\nupstream_clear = true",
            ),
            "providers.gchat.upstream_clear",
        );
        invalid(
            MULTI.replace(
                "live_poll_seconds = 15",
                "live_poll_seconds = 15\napi_base = \"ftp://x\"",
            ),
            "providers.slack.api_base",
        );
        // A [discord] section that configures a provider but forgot its credential.
        invalid(
            format!("[discord]\nprovider_name = \"Discord\"\n{MULTI}"),
            "discord.bot_token",
        );
        // The shared limits may live in one place, not both.
        invalid(
            format!("[discord]\ndefault_fetch_limit = 20\n{MULTI}"),
            "chat.default_fetch_limit",
        );
    }

    #[test]
    fn a_legacy_discord_section_may_carry_only_the_shared_limits() {
        let text = format!(
            "[discord]\nmax_count_scan = 900\n{}",
            MULTI.replace("[chat]\ndefault_fetch_limit = 30\n", "")
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("limits only");
        assert_eq!(cfg.chat.max_count_scan, 900);
        assert!(cfg
            .discord()
            .is_some_and(|discord| discord.provider_name == "Google Chat"));
    }

    #[test]
    fn an_ingest_token_may_wake_a_polled_provider_without_becoming_a_second_source() {
        let with_ingest = MULTI.replace(
            "[chat]",
            "[ingest]\ntoken = \"ingest-token-that-is-long-enough\"\n\n[chat]",
        );
        Config::from_toml_and_env(&with_ingest, &env(&[]))
            .expect("the bridge pushes while Slack is polled");

        let single = FULL.replace("[discord]", "[discord]\nlive_poll_seconds = 30")
            + "\n[ingest]\ntoken = \"ingest-token-that-is-long-enough\"\n";
        let config = Config::from_toml_and_env(&single, &env(&[]))
            .expect("the token carries content-free hints beside the one poll cursor");
        assert!(config.ingest.enabled());
        assert_eq!(config.providers[0].live_poll_seconds, 30);
    }

    #[test]
    fn the_channel_environment_form_may_name_a_provider() {
        let cfg = Config::from_toml_and_env(
            MULTI,
            &env(&[(
                ENV_CHANNELS,
                "900000000000000201:homebase:ro:gchat,C0123ABCDE:team:rw:slack",
            )]),
        )
        .expect("environment channels");
        assert_eq!(cfg.channels[1].provider.as_deref(), Some("slack"));
        assert!(cfg.channels[1].writable);
        assert!(matches!(
            Config::from_toml_and_env(MULTI, &env(&[(ENV_CHANNELS, "1:a:rw:slack:extra")])),
            Err(ConfigError::Invalid { .. })
        ));
    }

    #[test]
    fn file_only_configuration_loads() {
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert_eq!(cfg.bind.to_string(), "127.0.0.1:9000");
        assert_eq!(
            cfg.discord().expect("discord provider").bot_token.expose(),
            "file-discord-token"
        );
        assert_eq!(cfg.channels.len(), 1);
        assert!(cfg.channels[0].writable);
        assert_eq!(
            cfg.discord().expect("discord provider").api_base,
            DEFAULT_DISCORD_API_BASE
        );
    }

    #[test]
    fn environment_overrides_the_file() {
        let cfg = Config::from_toml_and_env(
            FULL,
            &env(&[
                (ENV_BIND, "0.0.0.0:1234"),
                (ENV_DISCORD_BOT_TOKEN, "env-discord-token"),
            ]),
        )
        .expect("valid config");
        assert_eq!(cfg.bind.to_string(), "0.0.0.0:1234");
        assert_eq!(
            cfg.discord().expect("discord provider").bot_token.expose(),
            "env-discord-token"
        );
    }

    #[test]
    fn empty_environment_value_does_not_override() {
        // An unset variable rendered as "" by a container runtime must not blank out the file.
        let cfg = Config::from_toml_and_env(FULL, &env(&[(ENV_DISCORD_BOT_TOKEN, "")]))
            .expect("valid config");
        assert_eq!(
            cfg.discord().expect("discord provider").bot_token.expose(),
            "file-discord-token"
        );
    }

    #[test]
    fn missing_bot_token_is_refused() {
        let text = FULL.replace("bot_token = \"file-discord-token\"", "");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Missing(field) if field == "discord.bot_token"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn short_api_token_is_refused() {
        let text = FULL.replace("read-token-that-is-long-enough", "short");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == "auth.read_token"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn identical_read_and_write_tokens_are_refused() {
        let text = FULL.replace(
            "write-token-that-is-long-enough",
            "read-token-that-is-long-enough",
        );
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == "auth.write_token"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn no_channels_is_refused() {
        let text = FULL
            .split("[[channels]]")
            .next()
            .expect("prefix")
            .to_owned();
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Missing(field) if field == "channels"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn duplicate_channel_ids_are_refused() {
        let err = Config::from_toml_and_env(
            FULL,
            &env(&[(ENV_CHANNELS, "111:lead:rw,111:lead-again:ro")]),
        )
        .expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == "channels.id"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn channel_spec_defaults_to_read_only() {
        let cfg =
            Config::from_toml_and_env(FULL, &env(&[(ENV_CHANNELS, "222:ops , 333:build:rw")]))
                .expect("valid config");
        assert_eq!(cfg.channels.len(), 2);
        assert_eq!(cfg.channels[0].label, "ops");
        assert!(
            !cfg.channels[0].writable,
            "a channel with no mode must default to read-only"
        );
        assert!(cfg.channels[1].writable);
    }

    #[test]
    fn channel_spec_rejects_an_unknown_mode() {
        let err = Config::from_toml_and_env(FULL, &env(&[(ENV_CHANNELS, "222:ops:writable")]))
            .expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == ENV_CHANNELS),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn fetch_limits_must_be_ordered() {
        let text = format!("{FULL}\ndefault_fetch_limit_placeholder = 0\n")
            .replace(
                "[discord]",
                "[discord]\ndefault_fetch_limit = 90\nmax_fetch_limit = 20",
            )
            .replace("default_fetch_limit_placeholder = 0\n", "");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == "discord.default_fetch_limit"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn provider_request_timeout_is_bounded_and_configurable() {
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert_eq!(
            cfg.discord()
                .expect("discord provider")
                .request_timeout_seconds,
            DEFAULT_PROVIDER_REQUEST_TIMEOUT_SECONDS
        );

        let text = FULL.replace("[discord]", "[discord]\nrequest_timeout_seconds = 75");
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert_eq!(
            cfg.discord()
                .expect("discord provider")
                .request_timeout_seconds,
            75
        );

        for seconds in [0, 121] {
            let text = FULL.replace(
                "[discord]",
                &format!("[discord]\nrequest_timeout_seconds = {seconds}"),
            );
            let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
            assert!(
                matches!(&err, ConfigError::Invalid { field, .. }
                    if field == "discord.request_timeout_seconds"),
                "unexpected error: {err}"
            );
        }
    }

    #[test]
    fn the_timezone_defaults_to_utc_and_can_be_set_from_file_or_environment() {
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert_eq!(cfg.timezone.name(), DEFAULT_TIMEZONE);

        let text = FULL.replace("[server]", "[server]\ntimezone = \"America/New_York\"");
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert_eq!(cfg.timezone.name(), "America/New_York");

        let cfg = Config::from_toml_and_env(&text, &env(&[(ENV_TIMEZONE, "Europe/Berlin")]))
            .expect("valid config");
        assert_eq!(
            cfg.timezone.name(),
            "Europe/Berlin",
            "the environment must win, so a container can be told its operator's zone"
        );
    }

    #[test]
    fn an_unknown_timezone_stops_the_server_instead_of_becoming_utc() {
        // Silently defaulting is the failure this whole feature exists to prevent: the operator
        // would hear confidently-labelled times in the wrong zone and have no way to notice.
        let text = FULL.replace("[server]", "[server]\ntimezone = \"America/Nowhere\"");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, detail }
                if field == "server.timezone" && detail.contains("America/Nowhere")),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn the_app_name_defaults_to_vibe_talk_and_the_short_name_follows_it() {
        // `#343 pwa-app-name`. Nothing set is the name every deployment had before it could choose.
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert_eq!(cfg.app_name, DEFAULT_APP_NAME);
        assert_eq!(cfg.app_name, "vibe-talk");
        assert_eq!(cfg.app_short_name, "vibe-talk");

        // A name set once is the name under the icon too.
        let text = FULL.replace("[server]", "[server]\napp_name = \"vibe-talk work\"");
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert_eq!(cfg.app_name, "vibe-talk work");
        assert_eq!(cfg.app_short_name, "vibe-talk work");

        let text = FULL.replace(
            "[server]",
            "[server]\napp_name = \"vibe-talk at work\"\nshort_name = \"Work\"",
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert_eq!(cfg.app_name, "vibe-talk at work");
        assert_eq!(cfg.app_short_name, "Work");

        // Counted in characters, not bytes, and anything visible is a name.
        let text = FULL.replace(
            "[server]",
            "[server]\napp_name = \"Работа · chat \u{1f4ac}\"",
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert_eq!(cfg.app_name, "Работа · chat \u{1f4ac}");
        let longest = "é".repeat(MAX_APP_NAME_CHARS);
        let cfg = Config::from_toml_and_env(FULL, &env(&[(ENV_APP_NAME, &longest)]))
            .expect("the longest name is accepted");
        assert_eq!(cfg.app_name, longest);
    }

    /// `#438 voice-owner-identity`.
    #[test]
    fn the_owner_is_named_once_and_his_accounts_are_trimmed_and_kept_once() {
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert_eq!(
            cfg.owner,
            OwnerConfig::default(),
            "absent means nobody named"
        );

        let text = format!(
            "{FULL}\n[owner]\nname = \"  Ada Lovelace \"\nuser_ids = [\" U0ADA \", \"U0ADA\", \"900\"]\n"
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert_eq!(cfg.owner.name.as_deref(), Some("Ada Lovelace"));
        assert_eq!(cfg.owner.user_ids, ["U0ADA", "900"]);

        let blank = format!("{FULL}\n[owner]\nname = \"   \"\n");
        let cfg = Config::from_toml_and_env(&blank, &env(&[])).expect("valid config");
        assert_eq!(cfg.owner.name, None, "a blank name is no name");

        let too_long = "x".repeat(MAX_OWNER_NAME_CHARS + 1);
        for (owner, field) in [
            ("user_ids = [\"\"]".to_owned(), "owner.user_ids"),
            (
                "expected_posting_account = \"\"".to_owned(),
                "owner.expected_posting_account",
            ),
            (format!("name = \"{too_long}\""), "owner.name"),
            ("name = \"Ada\\nLovelace\"".to_owned(), "owner.name"),
        ] {
            let text = format!("{FULL}\n[owner]\n{owner}\n");
            let err = Config::from_toml_and_env(&text, &env(&[])).expect_err(&owner);
            assert!(err.to_string().contains(field), "{owner}: {err}");
        }
        let unknown = format!("{FULL}\n[owner]\nemail = \"ada@example.com\"\n");
        assert!(Config::from_toml_and_env(&unknown, &env(&[])).is_err());
    }

    #[test]
    fn the_environment_names_the_app_over_the_file() {
        let text = FULL.replace(
            "[server]",
            "[server]\napp_name = \"from the file\"\nshort_name = \"File\"",
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[(ENV_APP_NAME, "from the env")]))
            .expect("valid config");
        assert_eq!(cfg.app_name, "from the env");
        assert_eq!(
            cfg.app_short_name, "File",
            "a short name set in the file is kept when only the name comes from the environment"
        );

        let cfg = Config::from_toml_and_env(
            &text,
            &env(&[(ENV_APP_NAME, "from the env"), (ENV_APP_SHORT_NAME, "Env")]),
        )
        .expect("valid config");
        assert_eq!(cfg.app_short_name, "Env");

        // With no short name anywhere, it follows the name, wherever the name came from.
        let cfg =
            Config::from_toml_and_env(FULL, &env(&[(ENV_APP_NAME, "Home")])).expect("valid config");
        assert_eq!(
            (cfg.app_name.as_str(), cfg.app_short_name.as_str()),
            ("Home", "Home")
        );

        // An empty variable is unset, as every other one is, so it cannot blank the file's name.
        let cfg =
            Config::from_toml_and_env(&text, &env(&[(ENV_APP_NAME, ""), (ENV_APP_SHORT_NAME, "")]))
                .expect("valid config");
        assert_eq!(cfg.app_name, "from the file");
        assert_eq!(cfg.app_short_name, "File");
    }

    #[test]
    fn an_unusable_app_name_stops_the_server_and_names_the_key() {
        let too_long = "x".repeat(MAX_APP_NAME_CHARS + 1);
        for (field, variable, value, says) in [
            ("server.app_name", ENV_APP_NAME, "   ", "must not be empty"),
            (
                "server.app_name",
                ENV_APP_NAME,
                " Work",
                "begins or ends with whitespace",
            ),
            (
                "server.app_name",
                ENV_APP_NAME,
                "Work\t",
                "begins or ends with whitespace",
            ),
            (
                "server.app_name",
                ENV_APP_NAME,
                too_long.as_str(),
                "at most 64",
            ),
            ("server.app_name", ENV_APP_NAME, "Work\nchat", "U+000A"),
            ("server.app_name", ENV_APP_NAME, "Work\u{7}chat", "U+0007"),
            ("server.app_name", ENV_APP_NAME, "Work\u{9b}chat", "U+009B"),
            (
                "server.app_name",
                ENV_APP_NAME,
                "krow\u{202e}chat",
                "U+202E",
            ),
            (
                "server.app_name",
                ENV_APP_NAME,
                "Work\u{2028}chat",
                "U+2028",
            ),
            (
                "server.short_name",
                ENV_APP_SHORT_NAME,
                "Wo\u{2067}rk",
                "U+2067",
            ),
            (
                "server.short_name",
                ENV_APP_SHORT_NAME,
                too_long.as_str(),
                "is 65 characters",
            ),
        ] {
            let err = Config::from_toml_and_env(FULL, &env(&[(variable, value)]))
                .expect_err("must refuse");
            assert!(
                matches!(&err, ConfigError::Invalid { field: f, detail }
                    if f == field && detail.contains(says)),
                "{value:?}: unexpected error: {err}"
            );
        }

        // From the file too, including the empty string an environment variable cannot carry.
        for (line, field) in [
            ("app_name = \"\"", "server.app_name"),
            ("short_name = \"\"", "server.short_name"),
            ("app_name = \"tab\\there\"", "server.app_name"),
        ] {
            let text = FULL.replace("[server]", &format!("[server]\n{line}"));
            let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
            assert!(
                matches!(&err, ConfigError::Invalid { field: f, .. } if f == field),
                "{line}: unexpected error: {err}"
            );
        }

        // A name too long to be its own short name is refused as the name, not as a short name
        // nobody wrote.
        let err = Config::from_toml_and_env(FULL, &env(&[(ENV_APP_NAME, &too_long)]))
            .expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == "server.app_name"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn the_count_scan_ceiling_defaults_and_must_be_usable() {
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert_eq!(cfg.chat.max_count_scan, DEFAULT_MAX_COUNT_SCAN);

        let text = FULL.replace("[discord]", "[discord]\nmax_count_scan = 1200");
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert_eq!(cfg.chat.max_count_scan, 1200);

        let text = FULL.replace("[discord]", "[discord]\nmax_count_scan = 0");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == "discord.max_count_scan"),
            "a zero ceiling means every count answers \"at least zero\": {err}"
        );
    }

    #[test]
    fn live_ingestion_is_off_unless_asked_for_and_refuses_a_reckless_interval() {
        // OFF by default is the whole safety property here: upgrading this server must not start
        // a new, permanent stream of Discord requests on an operator's account without them
        // having typed anything.
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert_eq!(cfg.providers[0].live_poll_seconds, 0);

        let text = FULL.replace("[discord]", "[discord]\nlive_poll_seconds = 30");
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert_eq!(cfg.providers[0].live_poll_seconds, 30);

        // The environment wins over the file, like every other setting here.
        let cfg = Config::from_toml_and_env(&text, &env(&[(ENV_LIVE_POLL_SECONDS, "60")]))
            .expect("valid config");
        assert_eq!(cfg.providers[0].live_poll_seconds, 60);

        // ...including turning it back OFF, which is the one an operator reaches for in a hurry.
        let cfg = Config::from_toml_and_env(&text, &env(&[(ENV_LIVE_POLL_SECONDS, "0")]))
            .expect("valid config");
        assert_eq!(cfg.providers[0].live_poll_seconds, 0);

        // Refused, not clamped. A silently-corrected 1 would look like it was honoured.
        let text = FULL.replace("[discord]", "[discord]\nlive_poll_seconds = 1");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, detail }
                if field == "discord.live_poll_seconds" && detail.contains("rate limit")),
            "unexpected error: {err}"
        );

        let err = Config::from_toml_and_env(FULL, &env(&[(ENV_LIVE_POLL_SECONDS, "soon")]))
            .expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. }
                if field == "discord.live_poll_seconds"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn adapter_ingestion_is_opt_in_with_a_dedicated_strong_token() {
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert!(!cfg.ingest.enabled());

        let text = format!("{FULL}\n[ingest]\ntoken = \"adapter-token-that-is-long-enough\"\n");
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert!(cfg.ingest.enabled());
        assert_eq!(
            cfg.ingest.token.as_ref().map(Secret::expose),
            Some("adapter-token-that-is-long-enough")
        );

        let cfg = Config::from_toml_and_env(
            FULL,
            &env(&[(ENV_INGEST_TOKEN, "environment-adapter-token-long-enough")]),
        )
        .expect("valid config");
        assert_eq!(
            cfg.ingest.token.as_ref().map(Secret::expose),
            Some("environment-adapter-token-long-enough")
        );
    }

    #[test]
    fn the_in_server_tail_is_opt_in_and_checked() {
        // Off by default: no command, no tail.
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert!(!cfg.ingest.tail_enabled());

        // On: command, fixed channels (sorted, deduplicated), state file, defaults filled.
        let text = format!(
            "{FULL}\n[storage]\npath = \"/var/lib/vibe-talk/store.sqlite3\"\n\n[ingest]\n\
             tail_command = [\"meta\", \"slack.conversation\", \"tail\", \"--channel-id={{channels}}\", \"--catchup={{catchup}}\"]\n\
             tail_channels = [\"C0000BBBB2\", \"C0000AAAA1\", \"C0000AAAA1\"]\n"
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert!(cfg.ingest.tail_enabled());
        assert_eq!(cfg.ingest.tail_channels, ["C0000AAAA1", "C0000BBBB2"]);
        assert_eq!(
            cfg.ingest.tail_state_file.as_deref(),
            Some(std::path::Path::new("/var/lib/vibe-talk/live-tail.json")),
            "beside the store by default"
        );
        assert_eq!(cfg.ingest.tail_initial_catchup, "none");
        assert_eq!(cfg.ingest.tail_channels_refresh_seconds, 300);

        // Both placeholders are required, the catchup word is checked, and a tail with no
        // store and no state file has nowhere to keep its position.
        for (bad, field) in [
            (
                "tail_command = [\"meta\", \"tail\", \"--channel-id={channels}\"]",
                "ingest.tail_command",
            ),
            (
                "tail_initial_catchup = \"middle\"",
                "ingest.tail_initial_catchup",
            ),
            ("tail_channels = [\"general\"]", "ingest.tail_channels"),
            (
                "tail_state_file = \"relative.json\"",
                "ingest.tail_state_file",
            ),
        ] {
            let command = if bad.starts_with("tail_command") {
                String::new()
            } else {
                "tail_command = [\"meta\", \"tail\", \"--channel-id={channels}\", \"--catchup={catchup}\"]\n".to_owned()
            };
            let text = format!("{FULL}\n[ingest]\n{command}{bad}\n");
            let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
            assert!(
                matches!(&err, ConfigError::Invalid { field: got, .. } if got == field),
                "{bad}: unexpected error: {err}"
            );
        }
        let text = format!(
            "{FULL}\n[ingest]\ntail_command = [\"meta\", \"tail\", \"--channel-id={{channels}}\", \"--catchup={{catchup}}\"]\n"
        );
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == "ingest.tail_state_file"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn adapter_token_cannot_reuse_a_browser_token() {
        let weak = format!("{FULL}\n[ingest]\ntoken = \"too-short\"\n");
        let err = Config::from_toml_and_env(&weak, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == "ingest.token"),
            "unexpected error: {err}"
        );

        let reused = format!("{FULL}\n[ingest]\ntoken = \"read-token-that-is-long-enough\"\n");
        let err = Config::from_toml_and_env(&reused, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == "ingest.token"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn preparing_a_body_for_speech_is_on_until_somebody_turns_it_off() {
        // The default is the load-bearing half. A deployment that never heard of this section is
        // the common case, and it is the one the complaint came from.
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert!(cfg.speakable.enabled, "a silent config must still prepare");

        let text = format!("{FULL}\n[speakable]\nenabled = false\n");
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert!(!cfg.speakable.enabled);

        // Present but empty: the section exists and says nothing, which is still "on".
        let text = format!("{FULL}\n[speakable]\n");
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert!(cfg.speakable.enabled);
    }

    fn toml_with(extra_auth: &str) -> String {
        format!(
            "[server]\nbind = \"127.0.0.1:9000\"\n\n[discord]\nbot_token = \"file-discord-token\"\n\n[auth]\nread_token = \"read-token-that-is-long-enough\"\nwrite_token = \"write-token-that-is-long-enough\"\n{extra_auth}\n[[channels]]\nid = \"111\"\nlabel = \"lead\"\nwritable = true\n"
        )
    }

    #[test]
    fn a_test_token_equal_to_the_voice_token_is_refused() {
        let text = toml_with(
            "voice_token = \"test-token-that-is-long-enough\"\ntest_token = \"test-token-that-is-long-enough\"\n",
        );
        let error = Config::from_toml_and_env(&text, &env(&[]))
            .expect_err("a test token equal to the voice token is refused");
        assert!(
            matches!(&error, ConfigError::Invalid { field, .. } if field == "auth.test_token"),
            "{error}"
        );
    }

    #[test]
    fn a_test_token_equal_to_the_ingest_token_is_refused() {
        let text = format!(
            "{}\n[ingest]\ntoken = \"test-token-that-is-long-enough\"\n",
            toml_with("test_token = \"test-token-that-is-long-enough\"\n")
        );
        let error = Config::from_toml_and_env(&text, &env(&[]))
            .expect_err("a test token equal to the ingest token is refused");
        assert!(
            matches!(&error, ConfigError::Invalid { field, .. } if field == "auth.test_token"),
            "{error}"
        );
    }

    #[test]
    fn a_kill_file_without_a_test_token_is_refused() {
        let text = toml_with("test_token_kill_file = \"/tmp/vibe-talk-kill\"\n");
        let error = Config::from_toml_and_env(&text, &env(&[]))
            .expect_err("a kill file with no test token is refused");
        assert!(
            matches!(&error, ConfigError::Invalid { field, .. } if field == "auth.test_token_kill_file"),
            "{error}"
        );
    }

    #[test]
    fn a_kill_file_in_a_missing_directory_is_refused() {
        let text = toml_with(
            "test_token = \"test-token-that-is-long-enough\"\ntest_token_kill_file = \"/nonexistent-vibe-talk-dir/kill\"\n",
        );
        let error = Config::from_toml_and_env(&text, &env(&[]))
            .expect_err("a kill file whose directory is missing is refused");
        assert!(
            matches!(&error, ConfigError::Invalid { field, .. } if field == "auth.test_token_kill_file"),
            "{error}"
        );
    }

    #[test]
    fn internal_link_hosts_are_the_deployments_and_empty_by_default() {
        // `#2007 vibe-talk-speech-short-links`: no internal host is named in code.
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert!(cfg.speakable.internal_link_hosts.is_empty());
        // Fake hosts only in tests; case, a `www.` prefix and duplicates settle.
        let text = format!(
            "{FULL}\n[speakable]\ninternal_link_hosts = [\"Intranet.Example\", \"www.links.example.\", \"intranet.example\"]\n"
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert_eq!(
            cfg.speakable.internal_link_hosts,
            ["intranet.example", "links.example"]
        );
        for bad in [
            "https://intranet.example/x",
            "intra net.example",
            "-bad.example",
            "",
        ] {
            let text = format!("{FULL}\n[speakable]\ninternal_link_hosts = [\"{bad}\"]\n");
            assert!(
                Config::from_toml_and_env(&text, &env(&[])).is_err(),
                "{bad:?} was accepted"
            );
        }
    }

    #[test]
    fn reference_links_are_read_and_a_rule_that_cannot_be_used_refuses_the_configuration() {
        // `#730 reference-links`. None by default.
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert!(cfg.render.reference_links.is_empty());
        let good = "reference_links = [{ pattern = '\\bD(\\d{6,})\\b', url = 'https://review.example.invalid/D$1' }]";
        let text = format!("{FULL}\n[render]\n{good}\n");
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert_eq!(cfg.render.reference_links.len(), 1);
        assert_eq!(
            cfg.render.reference_links[0].url,
            "https://review.example.invalid/D$1"
        );
        for bad in [
            "reference_links = [{ pattern = '\\bD(\\d+', url = 'https://x.example.invalid/$1' }]",
            "reference_links = [{ pattern = '\\bD\\d+', url = 'javascript:x' }]",
            "reference_links = [{ pattern = '\\bD\\d+', url = 'https://x.example.invalid/', label = 'D' }]",
        ] {
            let text = format!("{FULL}\n[render]\n{bad}\n");
            let refused = Config::from_toml_and_env(&text, &env(&[]));
            assert!(refused.is_err(), "{bad} was accepted");
        }
        let text = format!("{FULL}\n[render]\nreference_links = [{{ pattern = '(', url = 'https://x.example.invalid/' }}]\n");
        let message = Config::from_toml_and_env(&text, &env(&[]))
            .expect_err("refused")
            .to_string();
        assert!(
            message.contains("render.reference_links") && message.contains("reference link 1"),
            "{message}"
        );
    }

    #[test]
    fn a_single_newline_is_soft_unless_the_render_section_says_hard() {
        use crate::render::SingleNewline;
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert_eq!(cfg.render.single_newline, SingleNewline::Soft);
        for (raw, expected) in [("soft", SingleNewline::Soft), ("hard", SingleNewline::Hard)] {
            let text = format!("{FULL}\n[render]\nsingle_newline = \"{raw}\"\n");
            let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
            assert_eq!(cfg.render.single_newline, expected);
        }
        for bad in ["single_newline = \"wrap\"", "newlines = \"hard\""] {
            let text = format!("{FULL}\n[render]\n{bad}\n");
            assert!(
                Config::from_toml_and_env(&text, &env(&[])).is_err(),
                "{bad} was accepted"
            );
        }
    }

    #[test]
    fn the_environment_can_flip_the_speech_switch_both_ways() {
        for (raw, expected) in [
            ("0", false),
            ("false", false),
            ("off", false),
            ("No", false),
            ("1", true),
            ("TRUE", true),
            ("on", true),
        ] {
            // Set the FILE to the opposite of what the environment says, so a pass could not come
            // from the override being ignored.
            let text = format!("{FULL}\n[speakable]\nenabled = {}\n", !expected);
            let cfg = Config::from_toml_and_env(&text, &env(&[(ENV_SPEAKABLE, raw)]))
                .expect("valid config");
            assert_eq!(cfg.speakable.enabled, expected, "{raw:?} read wrong");
        }
    }

    #[test]
    fn a_speech_switch_that_is_neither_on_nor_off_stops_the_server() {
        // The reason this one refuses where `replay.enabled` shrugs: its default is ON, so the
        // shrugging form turns a typo into a silently disabled feature, and the operator setting
        // it is comparing two runs and would attribute the difference to their prompt.
        let error = Config::from_toml_and_env(FULL, &env(&[(ENV_SPEAKABLE, "enabled")]))
            .expect_err("a value that is neither must not be read as off");
        assert!(
            matches!(&error, ConfigError::Invalid { field, detail }
                if field == "speakable.enabled" && detail.contains("neither on nor off")),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn channel_registration_is_an_explicit_bridge_opt_in() {
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert!(
            !cfg.discord()
                .expect("discord provider")
                .channel_registration
        );

        let text = FULL.replace(
            "[discord]",
            "[discord]\nchannel_registration = true\napi_base = \"https://bridge.example/v1\"",
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid bridge config");
        assert!(
            cfg.discord()
                .expect("discord provider")
                .channel_registration
        );
    }

    #[test]
    fn channel_registration_refuses_the_official_discord_api_base() {
        for api_base in [
            None,
            Some("https://discord.com/api/v10/"),
            Some("https://discord.com/api/v9"),
            Some("https://discordapp.com/api/v10"),
        ] {
            let replacement = match api_base {
                Some(api_base) => {
                    format!("[discord]\nchannel_registration = true\napi_base = \"{api_base}\"")
                }
                None => "[discord]\nchannel_registration = true".to_owned(),
            };
            let text = FULL.replace("[discord]", &replacement);
            let error = Config::from_toml_and_env(&text, &env(&[]))
                .expect_err("the official API must never receive managed lifecycle requests");
            assert!(
                matches!(&error, ConfigError::Invalid { field, detail }
                    if field == "discord.channel_registration"
                        && detail.contains("official API base")
                        && detail.contains("compatible bridge")),
                "unexpected error: {error}"
            );
        }
    }

    #[test]
    fn upstream_read_marks_are_an_explicit_bridge_opt_in() {
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert!(!cfg.discord().expect("discord provider").upstream_read_marks);

        let text = FULL.replace("[discord]", "[discord]\nupstream_read_marks = true");
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert!(cfg.discord().expect("discord provider").upstream_read_marks);
    }

    #[test]
    fn resuming_is_off_by_default_and_its_budget_cannot_be_configured_into_a_lie() {
        // OFF by default is the safety property, and it is about privacy: every new call re-sends
        // prior conversation content to a vendor, so an upgrade must not start doing that.
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert!(!cfg.replay.enabled);
        assert!(
            !cfg.replay.tool_results,
            "tool results are their own opt-in"
        );
        assert_eq!(cfg.replay.tool_max_chars, DEFAULT_REPLAY_TOOL_MAX_CHARS);
        assert_eq!(cfg.replay.policy.max_chars, DEFAULT_REPLAY_MAX_CHARS);
        assert_eq!(cfg.replay.policy.max_turns, DEFAULT_REPLAY_MAX_TURNS);
        assert_eq!(
            cfg.replay.transport,
            crate::replay::Transport::ContextualUpdate,
            "the transport that does not depend on a dashboard setting is the default"
        );

        let text = format!(
            "{FULL}\n[replay]\nenabled = true\nmax_turns = 5\ntool_results = true\ntool_max_chars = 900\n"
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert!(cfg.replay.enabled);
        assert!(cfg.replay.tool_results);
        assert_eq!(cfg.replay.tool_max_chars, 900);
        assert_eq!(cfg.replay.policy.max_turns, 5);

        let cfg = Config::from_toml_and_env(&text, &env(&[(ENV_REPLAY_ENABLED, "0")]))
            .expect("valid config");
        assert!(
            !cfg.replay.enabled,
            "the environment has to be able to turn it back OFF, which is the direction an \
             operator reaches for in a hurry"
        );

        // Zero is not "no limit". It is a replay that is always empty while the interface says
        // resuming is on, which is the silent-nothing this feature must not be able to become.
        let text = format!("{FULL}\n[replay]\nenabled = true\nmax_chars = 0\n");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, detail }
                if field == "replay.max_chars" && detail.contains("not 'no limit'")),
            "unexpected error: {err}"
        );

        // An unknown transport is refused rather than silently defaulted: a typo'd
        // "prompt_override" that quietly became contextual_update would be a deployment behaving
        // differently from its own configuration file.
        let text = format!("{FULL}\n[replay]\ntransport = \"prompt_override\"\n");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == "replay.transport"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn the_shipped_example_configuration_is_one_this_server_would_actually_accept() {
        // Both example files are the first thing an operator copies, and `deny_unknown_fields`
        // means a section documented but never wired up is a server that refuses to start. Nothing
        // checked either of them until `#46 conversation-replay` added a section to both.
        let example = include_str!("../vibe-talk.example.toml")
            .replace(
                "REPLACE-ME-at-least-24-characters",
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            )
            .replace(
                "REPLACE-ME-different-and-at-least-24-characters",
                "bbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            );
        Config::from_toml_and_env(&example, &env(&[])).expect("the shipped example must parse");
    }

    #[test]
    fn the_example_message_cache_table_parses_once_uncommented_and_states_the_defaults() {
        // `#208 persistent-cache`. The example ships `[message_cache]` commented out, because an
        // absent table is the default; an operator turning the cache on uncomments it. A block that
        // does not parse once uncommented is a server that refuses to start on the day the cache
        // is turned on, and a default it states that the code does not have is a wrong number an
        // operator copies.
        let example = include_str!("../vibe-talk.example.toml")
            .replace(
                "REPLACE-ME-at-least-24-characters",
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            )
            .replace(
                "REPLACE-ME-different-and-at-least-24-characters",
                "bbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            );
        let shipped = Config::from_toml_and_env(&example, &env(&[])).expect("the example parses");
        assert_eq!(shipped.message_cache.backfill, CacheBackfill::Full);
        assert_eq!(shipped.message_cache.max_days, NO_AGE_LIMIT_DAYS);
        assert_eq!(
            shipped.message_cache.recent_days, FULL_HISTORY_RECENT_DAYS,
            "the example ships the table commented out: absent is the defaults, cache on"
        );
        assert_eq!(shipped.message_cache.path, None);

        // Uncomment the block's settings: from `# [message_cache]` to the first line that is not
        // a comment, every `# [...]` header and every `# key = value`, and no prose.
        let is_setting = |rest: &str| {
            rest.starts_with('[')
                || rest.split_once(" = ").is_some_and(|(key, _)| {
                    !key.is_empty() && key.chars().all(|c| c.is_ascii_lowercase() || c == '_')
                })
        };
        let mut inside = false;
        let mut uncommented: Vec<&str> = Vec::new();
        let mut text = String::new();
        for line in example.lines() {
            if line == "# [message_cache]" {
                inside = true;
            } else if !line.starts_with('#') {
                inside = false;
            }
            match line
                .strip_prefix("# ")
                .filter(|rest| inside && is_setting(rest))
            {
                Some(rest) => {
                    uncommented.push(rest.split_once(" = ").map_or(rest, |(key, _)| key));
                    text.push_str(rest);
                }
                None => text.push_str(line),
            }
            text.push('\n');
        }
        // Every key `FileMessageCache` and `FileCacheChannel` accept, in the order they are read.
        assert_eq!(
            uncommented,
            [
                "[message_cache]",
                "path",
                "max_days",
                "max_megabytes",
                "backfill",
                "recent_days",
                "rewalk_hot_hours",
                "rewalk_hot_minutes",
                "rewalk_recent_hours",
                "full_reads_per_minute",
                "full_cycle_hours",
                "timeline_fallback_ms",
                "[[message_cache.channel]]",
                "id",
                "max_days",
            ],
            "the example must carry a commented [message_cache] block naming every key"
        );

        let cfg = Config::from_toml_and_env(&text, &env(&[]))
            .expect("the example's [message_cache] block must parse once uncommented");
        assert_eq!(
            cfg.message_cache,
            MessageCacheConfig {
                path: Some(PathBuf::from(
                    "/srv/vibe-talk-cache/vibe-talk.message-cache-web1.sqlite3"
                )),
                backfill: CacheBackfill::Recent,
                channels: vec![CacheChannelLimit {
                    id: ChannelId("123456789012345678".to_owned()),
                    max_days: 1,
                }],
                ..MessageCacheConfig::default()
            },
            "every value the example states, except its path, its backfill and its one channel, is the default"
        );
    }

    #[test]
    fn unknown_configuration_keys_are_refused() {
        let text = format!("{FULL}\n[nonsense]\nkey = 1\n");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(err, ConfigError::Parse(_)),
            "a typo'd section must fail loudly, not be ignored"
        );
    }

    #[test]
    fn the_elevenlabs_credentials_come_from_file_or_environment() {
        let text = format!(
            "{FULL}\n[elevenlabs]\nagent_id = \"agent_from_file\"\napi_key = \"key-from-file\"\n"
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert_eq!(cfg.elevenlabs.agent_id.as_deref(), Some("agent_from_file"));
        assert_eq!(
            cfg.elevenlabs.api_key.as_ref().map(Secret::expose),
            Some("key-from-file")
        );
        assert_eq!(cfg.elevenlabs.api_base, DEFAULT_ELEVENLABS_API_BASE);

        let cfg = Config::from_toml_and_env(
            &text,
            &env(&[
                (ENV_ELEVENLABS_AGENT_ID, "agent_from_env"),
                (ENV_ELEVENLABS_API_KEY, "key-from-env"),
                (ENV_ELEVENLABS_API_BASE, "https://proxy.test/v1"),
            ]),
        )
        .expect("valid config");
        assert_eq!(cfg.elevenlabs.agent_id.as_deref(), Some("agent_from_env"));
        assert_eq!(
            cfg.elevenlabs.api_key.as_ref().map(Secret::expose),
            Some("key-from-env")
        );
        assert_eq!(cfg.elevenlabs.api_base, "https://proxy.test/v1");
    }

    #[test]
    fn an_s2s_conversation_backend_carries_its_own_identity_and_tier() {
        let text = format!(
            "{FULL}\n[conversation]\nbackend = \"s2s\"\nwebsocket_url = \
             \"ws://127.0.0.1:9000/ws\"\ns2s_client_id = \"vibe-talk-host-a\"\n\
             s2s_tier = \"realtimeai.llm.test_v2\"\n"
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert_eq!(cfg.conversation.backend, ConversationBackend::S2s);
        assert_eq!(
            cfg.conversation.s2s_client_id.as_deref(),
            Some("vibe-talk-host-a")
        );
        assert_eq!(
            cfg.conversation.s2s_tier.as_deref(),
            Some("realtimeai.llm.test_v2")
        );
    }

    #[test]
    fn a_conversation_provider_can_be_selected_without_naming_it_in_source() {
        let text = format!(
            "{FULL}\n[conversation]\nbackend = \"websocket\"\nwebsocket_url = \
             \"wss://voice-provider.example/ws\"\nlabel = \"Private preview\"\n"
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert_eq!(cfg.conversation.backend, ConversationBackend::WebSocket);
        assert_eq!(
            cfg.conversation.websocket_url.as_deref(),
            Some("wss://voice-provider.example/ws")
        );
        assert_eq!(cfg.conversation.label, "Private preview");
        assert!(
            cfg.conversation.ask_before_send,
            "confirmation must be on unless the operator turns it off"
        );
    }

    #[test]
    fn asking_before_a_voice_send_is_on_by_default_and_can_be_turned_off() {
        // `#264 voice-send-approval`. The shipped default; the owner's saved choice is separate.
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert!(cfg.conversation.ask_before_send);
        let text = format!("{FULL}\n[conversation]\nask_before_send = false\n");
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert!(!cfg.conversation.ask_before_send);
    }

    #[test]
    fn an_explicit_ask_to_send_is_required_by_default_whatever_confirmation_says() {
        // `#511 voice-explicit-send-only`. Independent of `ask_before_send`: turning confirmation
        // off does not turn this off.
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert!(cfg.conversation.explicit_send_only);
        let text = format!("{FULL}\n[conversation]\nask_before_send = false\n");
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert!(cfg.conversation.explicit_send_only);
        let text = format!("{FULL}\n[conversation]\nexplicit_send_only = false\n");
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert!(!cfg.conversation.explicit_send_only);
    }

    /// `#512 voice-recap-private-stack`. The speech hold has defaults, takes the operator's values
    /// within its bounds, and refuses anything outside them by name; the profile route is off until
    /// the file says the bridge fetches it.
    #[test]
    fn the_speech_hold_and_the_profile_recap_are_read_and_bounded() {
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert_eq!(cfg.conversation.speech_hold_dbfs, DEFAULT_SPEECH_HOLD_DBFS);
        assert_eq!(
            cfg.conversation.speech_hold_cap_seconds,
            DEFAULT_SPEECH_HOLD_CAP_SECONDS
        );
        assert!(!cfg.replay.bridge_fetches_profile);

        let text = format!(
            "{FULL}\n[conversation]\nspeech_hold_dbfs = -50\nspeech_hold_cap_seconds = 0\n\
             [replay]\nenabled = true\nbridge_fetches_profile = true\n"
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert_eq!(cfg.conversation.speech_hold_dbfs, -50);
        assert_eq!(cfg.conversation.speech_hold_cap_seconds, 0);
        assert!(cfg.replay.bridge_fetches_profile);

        for (setting, field) in [
            ("speech_hold_dbfs = -91", "conversation.speech_hold_dbfs"),
            ("speech_hold_dbfs = -9", "conversation.speech_hold_dbfs"),
            (
                "speech_hold_cap_seconds = 61",
                "conversation.speech_hold_cap_seconds",
            ),
        ] {
            let text = format!("{FULL}\n[conversation]\n{setting}\n");
            match Config::from_toml_and_env(&text, &env(&[])) {
                Err(ConfigError::Invalid { field: named, .. }) => {
                    assert_eq!(named, field, "{setting}")
                }
                other => panic!("{setting} was not refused: {other:?}"),
            }
        }
    }

    #[test]
    fn an_unconfigured_elevenlabs_section_still_loads() {
        // The Discord half of this server is useful on its own; a deployment with no voice agent
        // must still start, and fail only when something actually asks for a signed URL.
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert!(cfg.elevenlabs.agent_id.is_none());
        assert!(cfg.elevenlabs.api_key.is_none());
    }

    #[test]
    fn storage_is_off_unless_a_path_is_given() {
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert!(
            cfg.storage.path.is_none(),
            "a server with no storage configured must not invent a path for the owner's speech"
        );
        assert_eq!(
            cfg.storage.retention,
            crate::store::Retention::default(),
            "the bounds still have to be defined, so the absent case is one decision not two"
        );
    }

    #[test]
    fn the_storage_path_comes_from_file_or_environment() {
        let text = format!("{FULL}\n[storage]\npath = \"/var/lib/vibe-talk/from-file.sqlite3\"\n");
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert_eq!(
            cfg.storage.path.as_deref(),
            Some(Path::new("/var/lib/vibe-talk/from-file.sqlite3"))
        );

        let cfg =
            Config::from_toml_and_env(&text, &env(&[(ENV_STORAGE_PATH, "/data/from-env.sqlite3")]))
                .expect("valid config");
        assert_eq!(
            cfg.storage.path.as_deref(),
            Some(Path::new("/data/from-env.sqlite3")),
            "the environment must win, so a container can be told where its volume is"
        );
    }

    #[test]
    fn a_relative_storage_path_is_refused() {
        // A relative path inside a container points into the IMAGE, so the store works until the
        // next rebuild and then is gone. Refusing is the whole point of the setting.
        let text = format!("{FULL}\n[storage]\npath = \"state/vibe-talk.sqlite3\"\n");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == "storage.path"),
            "unexpected error: {err}"
        );

        let err = Config::from_toml_and_env(FULL, &env(&[(ENV_STORAGE_PATH, "./state.sqlite3")]))
            .expect_err("must refuse the environment form too");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == "storage.path"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn the_summary_age_limit_is_its_own_setting_and_defaults_to_the_record_age_limit() {
        // `#208 persistent-cache`. Unset, a summary lives as long as it always did: `retain_days`,
        // so a host that lowered that for privacy keeps summaries no longer than before.
        let unset = format!("{FULL}\n[storage]\nretain_days = 9\n");
        let cfg = Config::from_toml_and_env(&unset, &env(&[])).expect("valid config");
        assert_eq!(cfg.storage.retention.summary_retain_days, 9);
        let set = format!("{FULL}\n[storage]\nretain_days = 9\nsummary_retain_days = 4\n");
        let cfg = Config::from_toml_and_env(&set, &env(&[])).expect("valid config");
        assert_eq!(cfg.storage.retention.summary_retain_days, 4);
        assert_eq!(cfg.storage.retention.retain_days, 9, "the two are separate");
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert_eq!(
            cfg.storage.retention.summary_retain_days,
            crate::store::DEFAULT_RETAIN_DAYS
        );
    }

    #[test]
    fn a_message_cache_table_is_read_with_its_defaults_and_absent_is_not_off() {
        // `#2846 serve-off-upstream-first`: absent and an empty table are
        // the same answer — the defaults, cache on, full backfill.
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        let text = format!("{FULL}\n[message_cache]\n");
        let empty = Config::from_toml_and_env(&text, &env(&[])).expect("an empty table is valid");
        assert_eq!(cfg.message_cache, empty.message_cache);
        let defaults = cfg.message_cache.clone();
        assert_eq!(defaults.max_days, NO_AGE_LIMIT_DAYS, "full: no age limit");
        assert_eq!(defaults.max_megabytes, 256);
        assert_eq!(defaults.backfill, CacheBackfill::Full);
        assert_eq!(defaults.recent_days, FULL_HISTORY_RECENT_DAYS);
        // `enabled = false` is refused by name, naming the erase path.
        let text = format!("{FULL}\n[message_cache]\nenabled = false\n");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("enabled=false refused");
        match err {
            ConfigError::Invalid { field, detail } => {
                assert_eq!(field, "message_cache.enabled");
                assert!(detail.contains("erase"), "{detail}");
            }
            other => panic!("{other}"),
        }
        assert_eq!(defaults.rewalk_hot_hours, 24);
        assert_eq!(defaults.rewalk_hot_minutes, 60);
        assert_eq!(defaults.rewalk_recent_hours, 24);
        assert_eq!(defaults.full_reads_per_minute, 6);
        assert_eq!(defaults.full_cycle_hours, 72);
        assert_eq!(defaults.timeline_fallback_ms, 10_000);
        assert_eq!(defaults.path, None);

        let text = format!(
            "{FULL}\n[storage]\npath = \"/data/state.sqlite3\"\n\
             [message_cache]\nenabled = true\nserve = true\nmax_days = 14\nmax_megabytes = 64\n\
             backfill = \"off\"\ntimeline_fallback_ms = 2500\n\
             path = \"/data/cache/c.sqlite3\"\n\
             [[message_cache.channel]]\nid = \"111\"\nmax_days = 1\n"
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid");
        let cache = cfg.message_cache;
        assert_eq!(cache.max_days, 14);
        assert_eq!(cache.max_megabytes, 64);
        assert_eq!(cache.backfill, CacheBackfill::Off);
        assert_eq!(cache.timeline_fallback_ms, 2500);
        assert_eq!(
            cache.path.as_deref(),
            Some(Path::new("/data/cache/c.sqlite3"))
        );
        assert_eq!(cache.max_days_for("111"), 1);
        assert_eq!(cache.max_days_for("222"), 14);
        // ...and the rest of the configuration is read exactly as without it.
        assert_eq!(
            cfg.storage.retention,
            Config::from_toml_and_env(FULL, &env(&[]))
                .expect("valid config")
                .storage
                .retention
        );
    }

    #[test]
    fn a_full_history_keeps_every_day_unless_told_and_its_walks_are_configurable() {
        // `#595 cache-full-history`.
        let read = |table: &str| -> Result<MessageCacheConfig, String> {
            let text =
                format!("{FULL}\n[storage]\npath = \"/data/s.sqlite3\"\n[message_cache]\n{table}");
            match Config::from_toml_and_env(&text, &env(&[])) {
                Ok(cfg) => Ok(cfg.message_cache),
                Err(ConfigError::Invalid { field, .. }) => Err(field),
                Err(ConfigError::Parse(_)) => Err("parse".to_owned()),
                Err(other) => panic!("{table:?}: {other}"),
            }
        };
        let full = read("backfill = \"full\"\n").expect("valid");
        assert_eq!(full.backfill, CacheBackfill::Full);
        assert_eq!(
            full.max_days, NO_AGE_LIMIT_DAYS,
            "no age limit unless one is given"
        );
        assert_eq!(full.max_days_for("any"), NO_AGE_LIMIT_DAYS);
        assert_eq!(full.recent_days, FULL_HISTORY_RECENT_DAYS);
        assert_eq!(
            read("max_days = 14\n").expect("valid").recent_days,
            14,
            "the recent walk goes as far back as max_days, as the walk it replaced did"
        );
        assert_eq!(
            read("backfill = \"adaptive\"\n").expect("valid").backfill,
            CacheBackfill::Recent
        );
        assert_eq!(read("backfill = \"recent\"\n").expect("valid").max_days, 90);
        let kept =
            read("backfill = \"full\"\nmax_days = 730\nmax_megabytes = 16384\n").expect("valid");
        assert_eq!((kept.max_days, kept.max_megabytes), (730, 16_384));
        let tuned = read(
            "recent_days = 7\nrewalk_hot_hours = 6\nrewalk_hot_minutes = 30\n\
             rewalk_recent_hours = 12\nfull_reads_per_minute = 20\nfull_cycle_hours = 48\n",
        )
        .expect("valid");
        assert_eq!(
            (
                tuned.recent_days,
                tuned.rewalk_hot_hours,
                tuned.rewalk_hot_minutes,
                tuned.rewalk_recent_hours,
                tuned.full_reads_per_minute,
                tuned.full_cycle_hours
            ),
            (7, 6, 30, 12, 20, 48)
        );
        for (table, field) in [
            (
                "backfill = \"recent\"\nmax_days = 730\n",
                "message_cache.max_days",
            ),
            (
                "backfill = \"full\"\nmax_days = 36501\n",
                "message_cache.max_days",
            ),
            (
                "backfill = \"full\"\nmax_days = 0\n",
                "message_cache.max_days",
            ),
            (
                "backfill = \"recent\"\nmax_megabytes = 16384\n",
                "message_cache.max_megabytes",
            ),
            (
                "backfill = \"full\"\nmax_megabytes = 16385\n",
                "message_cache.max_megabytes",
            ),
            ("recent_days = 0\n", "message_cache.recent_days"),
            ("rewalk_hot_hours = 169\n", "message_cache.rewalk_hot_hours"),
            (
                "rewalk_hot_minutes = 4\n",
                "message_cache.rewalk_hot_minutes",
            ),
            (
                "rewalk_recent_hours = 0\n",
                "message_cache.rewalk_recent_hours",
            ),
            (
                "full_reads_per_minute = 51\n",
                "message_cache.full_reads_per_minute",
            ),
            ("full_cycle_hours = 145\n", "message_cache.full_cycle_hours"),
            ("full_cycle_hours = 23\n", "message_cache.full_cycle_hours"),
        ] {
            assert_eq!(read(table).expect_err(table), field, "{table:?}");
        }
    }

    #[test]
    fn a_message_cache_table_refuses_bad_bounds_unknown_keys_and_the_store_path() {
        // `#208 persistent-cache`, milestone `cache-store`.
        let refused = |table: &str| -> String {
            let text = format!("{FULL}\n[storage]\npath = \"/data/s.sqlite3\"\n{table}");
            match Config::from_toml_and_env(&text, &env(&[])) {
                Err(ConfigError::Invalid { field, .. }) => field,
                Err(ConfigError::Parse(_)) => "parse".to_owned(),
                other => panic!("{table:?} was not refused: {other:?}"),
            }
        };
        for (table, field) in [
            ("[message_cache]\nmax_days = 0\n", "message_cache.max_days"),
            (
                "[message_cache]\nbackfill = \"recent\"\nmax_days = 366\n",
                "message_cache.max_days",
            ),
            ("[message_cache]\nmax_days = -1\n", "message_cache.max_days"),
            (
                "[message_cache]\nmax_megabytes = 15\n",
                "message_cache.max_megabytes",
            ),
            (
                "[message_cache]\nbackfill = \"recent\"\nmax_megabytes = 4097\n",
                "message_cache.max_megabytes",
            ),
            (
                "[message_cache]\ntimeline_fallback_ms = 0\n",
                "message_cache.timeline_fallback_ms",
            ),
            (
                "[message_cache]\npath = \"relative.sqlite3\"\n",
                "message_cache.path",
            ),
            (
                "[message_cache]\npath = \"/data/s.sqlite3\"\n",
                "message_cache.path",
            ),
            (
                "[message_cache]\npath = \"/data/./x/../s.sqlite3\"\n",
                "message_cache.path",
            ),
            (
                "[[message_cache.channel]]\nid = \"111\"\nmax_days = 0\n",
                "message_cache.channel.max_days",
            ),
            (
                "[[message_cache.channel]]\nid = \" \"\nmax_days = 3\n",
                "message_cache.channel.id",
            ),
            (
                "[[message_cache.channel]]\nid = \"111\"\nmax_days = 3\n\
                 [[message_cache.channel]]\nid = \"111\"\nmax_days = 4\n",
                "message_cache.channel.id",
            ),
            // A typo must fail loudly rather than leave a bound at its default.
            ("[message_cache]\nmax_megabyte = 64\n", "parse"),
            ("[message_cache]\nbackfill = \"eager\"\n", "parse"),
        ] {
            assert_eq!(refused(table), field, "{table:?}");
        }
        // `#2846 delete-the-mode`: saving is always on. `enabled = true` is
        // obsolete and ignored, store or no store; `enabled = false` is
        // refused by name, because an operator may mean "never store".
        let text = format!("{FULL}\n[message_cache]\nenabled = true\n");
        Config::from_toml_and_env(&text, &env(&[])).expect("always on needs no store");
        let text = format!("{FULL}\n[message_cache]\nenabled = false\nmax_days = 7\n");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("off is refused");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == "message_cache.enabled"),
            "{err}"
        );
    }

    #[test]
    fn retention_bounds_are_configurable_and_must_be_usable() {
        let text = format!(
            "{FULL}\n[storage]\npath = \"/data/s.sqlite3\"\nmax_conversations = 3\n\
             max_turns_per_conversation = 7\nmax_summaries = 11\nretain_days = 0\n"
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert_eq!(cfg.storage.retention.max_conversations, 3);
        assert_eq!(cfg.storage.retention.max_turns_per_conversation, 7);
        assert_eq!(
            cfg.storage.retention.max_summaries, 11,
            "the summary cache is bounded too, and the bound has to be settable"
        );
        assert_eq!(
            cfg.storage.retention.retain_days, 0,
            "zero days must mean no age limit, not immediate deletion"
        );

        let text = format!("{FULL}\n[storage]\nmax_conversations = 0\n");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == "storage.max_conversations"),
            "unexpected error: {err}"
        );

        let text = format!("{FULL}\n[storage]\nmax_turns_per_conversation = 0\n");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == "storage.max_turns_per_conversation"),
            "unexpected error: {err}"
        );

        let text = format!("{FULL}\n[storage]\nmax_summaries = 0\n");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == "storage.max_summaries"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn a_typo_in_the_storage_section_is_refused_rather_than_ignored() {
        let text = format!("{FULL}\n[storage]\npth = \"/data/s.sqlite3\"\n");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(err, ConfigError::Parse(_)),
            "a misspelled key must not silently leave storage off: {err}"
        );
    }

    #[test]
    fn the_summary_policy_defaults_and_is_configurable() {
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert_eq!(cfg.summaries, SummariesConfig::default());

        let text = format!(
            "{FULL}\n[summaries]\nthreshold_chars = 500\ntarget_chars = 80\n\
             context_messages = 1\nmodel = \"some-model\"\n"
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert_eq!(cfg.summaries.threshold_chars, 500);
        assert_eq!(cfg.summaries.target_chars, 80);
        assert_eq!(cfg.summaries.context_messages, 1);
        assert_eq!(cfg.summaries.model.as_deref(), Some("some-model"));

        let cfg = Config::from_toml_and_env(&text, &env(&[(ENV_SUMMARY_MODEL, "from-env")]))
            .expect("valid config");
        assert_eq!(cfg.summaries.model.as_deref(), Some("from-env"));
    }

    #[test]
    fn the_thread_naming_interval_defaults_to_thirty_seconds_and_is_bounded() {
        // remote-ops-audit W5. At most one thread-naming read per channel per this many seconds.
        let cfg = Config::from_toml_and_env(FULL, &env(&[])).expect("valid config");
        assert_eq!(cfg.summaries.thread_naming_interval_seconds, 30);
        for value in [0, 90, MAX_THREAD_NAMING_INTERVAL_SECONDS] {
            let text = format!("{FULL}\n[summaries]\nthread_naming_interval_seconds = {value}\n");
            let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
            assert_eq!(cfg.summaries.thread_naming_interval_seconds, value);
        }
        let text = format!(
            "{FULL}\n[summaries]\nthread_naming_interval_seconds = {}\n",
            MAX_THREAD_NAMING_INTERVAL_SECONDS + 1
        );
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("past an hour");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. }
                if field == "summaries.thread_naming_interval_seconds"),
            "{err}"
        );
    }

    #[test]
    fn a_configuration_that_still_names_the_removed_summariser_is_refused_by_name() {
        // `deny_unknown_fields` would answer "unknown field `backend`", which reads as "this
        // binary is too old" and sends the operator to a rollback. The field is kept declared
        // precisely so this sentence can be said instead — and from BOTH sources, or
        // VIBE_TALK_SUMMARY_BACKEND=extractive is a silent no-op.
        let named = |err: ConfigError| match err {
            ConfigError::Invalid { field, detail } => {
                assert_eq!(field, "summaries.backend");
                assert!(
                    detail.contains("REMOVED"),
                    "the refusal has to say the summariser is gone, not merely that the value is \
                     wrong: {detail}"
                );
                assert!(
                    detail.contains("ElevenLabs"),
                    "the refusal has to say what runs instead: {detail}"
                );
            }
            other => panic!("unexpected error: {other}"),
        };

        let text = format!("{FULL}\n[summaries]\nbackend = \"extractive\"\n");
        named(Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse the file form"));
        named(
            Config::from_toml_and_env(FULL, &env(&[(ENV_SUMMARY_BACKEND, "extractive")]))
                .expect_err("must refuse the environment form"),
        );

        // AND NEITHER SOURCE CAN COVER FOR THE OTHER. Written as `env.or(file)` — the shape that
        // is correct for a setting where one source overrides the other — the blessed environment
        // spelling consumed the slot and the removed value in the FILE was never examined at all.
        // That deployment booted with a generic deprecation warning and was never told the line it
        // had actually written was refused, which is the exact outcome the refusal exists to
        // prevent. Both orders, because either can be the one that short-circuits.
        named(
            Config::from_toml_and_env(&text, &env(&[(ENV_SUMMARY_BACKEND, "elevenlabs_agent")]))
                .expect_err("a blessed environment value must not hide a removed file value"),
        );
        let blessed_file = format!("{FULL}\n[summaries]\nbackend = \"elevenlabs_agent\"\n");
        named(
            Config::from_toml_and_env(&blessed_file, &env(&[(ENV_SUMMARY_BACKEND, "extractive")]))
                .expect_err("a blessed file value must not hide a removed environment value"),
        );
    }

    #[test]
    fn the_one_surviving_spelling_still_boots_and_is_told_it_selects_nothing() {
        // `backend = "elevenlabs_agent"` was, one release ago, the documented way to ask for real
        // summaries, so it is in live configuration files right now. Refusing it would stop those
        // servers booting for no behavioural gain — they already get exactly what it names. What
        // it must NOT do is be accepted in silence, which is how a dead setting survives for
        // years.
        let text = format!("{FULL}\n[summaries]\nbackend = \"elevenlabs_agent\"\n");
        for source in [None, Some((ENV_SUMMARY_BACKEND, "elevenlabs_agent"))] {
            let logs = crate::testing::LogCapture::info_only();
            let cfg = match source {
                None => Config::from_toml_and_env(&text, &env(&[])),
                Some(pair) => Config::from_toml_and_env(FULL, &env(&[pair])),
            }
            .expect("a deployment that spelled it right must still boot");
            assert_eq!(
                cfg.summaries,
                SummariesConfig::default(),
                "the dead key must not perturb anything else in [summaries]"
            );
            let said = logs.text();
            assert!(
                said.contains("summaries.backend") && said.contains("DEPRECATED"),
                "an ignored setting that says nothing is how a dead key survives for years: \
                 {said:?}"
            );
            assert!(
                said.contains("IGNORED"),
                "the warning has to say the key had no effect, not merely that it is old: {said:?}"
            );
        }
    }

    #[test]
    fn an_unknown_summariser_is_refused_and_told_the_key_is_deprecated() {
        // A typo is still refused rather than ignored — but the useful half of the answer is that
        // there is nothing to spell correctly any more.
        let text = format!("{FULL}\n[summaries]\nbackend = \"elevenlabs-agent\"\n");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        match &err {
            ConfigError::Invalid { field, detail } => {
                assert_eq!(field, "summaries.backend");
                assert!(detail.contains("DEPRECATED"), "{detail}");
                assert!(
                    detail.contains("elevenlabs-agent"),
                    "the refusal has to quote what was actually written: {detail}"
                );
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn a_conversation_budget_of_zero_is_refused_rather_than_read_as_unlimited() {
        let text = format!("{FULL}\n[summaries]\nmax_per_socket = 0\n");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == "summaries.max_per_socket"),
            "unexpected error: {err}"
        );
        assert!(
            err.to_string().contains("not 'no limit'"),
            "the refusal has to say WHY zero is not unlimited: {err}"
        );

        let text = format!("{FULL}\n[summaries]\nreply_timeout_seconds = 0\n");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == "summaries.reply_timeout_seconds"),
            "unexpected error: {err}"
        );

        let text = format!(
            "{FULL}\n[summaries]\nmax_per_socket = 3\nsocket_idle_seconds = 5\n\
             reply_timeout_seconds = 45\n"
        );
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        assert_eq!(cfg.summaries.max_per_socket, 3);
        assert_eq!(cfg.summaries.socket_idle_seconds, 5);
        assert_eq!(cfg.summaries.reply_timeout_seconds, 45);
    }

    #[test]
    fn a_summary_longer_than_the_message_it_replaces_is_refused() {
        // Otherwise a message just over the threshold comes back LONGER than it started, which is
        // a cost with a negative benefit and reads on screen as the page padding things out.
        let text = format!("{FULL}\n[summaries]\nthreshold_chars = 50\ntarget_chars = 160\n");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == "summaries.threshold_chars"),
            "unexpected error: {err}"
        );

        let text = format!("{FULL}\n[summaries]\ntarget_chars = 0\n");
        let err = Config::from_toml_and_env(&text, &env(&[])).expect_err("must refuse");
        assert!(
            matches!(&err, ConfigError::Invalid { field, .. } if field == "summaries.target_chars"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn secret_debug_output_is_redacted() {
        let secret = Secret::new("hunter2-hunter2-hunter2");
        let rendered = format!("{secret:?}");
        assert!(
            !rendered.contains("hunter2"),
            "Secret leaked in Debug: {rendered}"
        );
        assert_eq!(rendered, "Secret(<redacted>)");
    }

    #[test]
    fn config_debug_output_does_not_leak_tokens() {
        let text = format!("{FULL}\n[elevenlabs]\napi_key = \"xi-key-in-the-file\"\n");
        let cfg = Config::from_toml_and_env(&text, &env(&[])).expect("valid config");
        let rendered = format!("{cfg:?}");
        assert!(!rendered.contains("file-discord-token"), "leak: {rendered}");
        assert!(
            !rendered.contains("write-token-that-is-long-enough"),
            "leak: {rendered}"
        );
        assert!(
            !rendered.contains("xi-key-in-the-file"),
            "the ElevenLabs key leaked through Debug: {rendered}"
        );
    }

    #[test]
    fn secret_matches_only_the_exact_value() {
        let secret = Secret::new("abcdefgh");
        assert!(secret.matches("abcdefgh"));
        assert!(!secret.matches("abcdefg"));
        assert!(!secret.matches("abcdefghi"));
        assert!(!secret.matches("abcdefgH"));
        assert!(!secret.matches(""));
    }

    #[test]
    fn thread_protocol_is_explicit_and_bridge_routes_cannot_target_the_native_api() {
        use crate::threads::ThreadApi;
        assert_eq!(
            Config::from_toml_and_env(FULL, &env(&[]))
                .expect("default")
                .discord()
                .expect("discord provider")
                .thread_api,
            ThreadApi::Native
        );
        for (mode, expected) in [
            ("native", ThreadApi::Native),
            ("bridge", ThreadApi::Bridge),
            ("off", ThreadApi::Off),
        ] {
            let text = FULL.replace(
                "[discord]",
                &format!(
                    "[discord]\nthread_api = \"{mode}\"\napi_base = \"http://127.0.0.1:9876\""
                ),
            );
            assert_eq!(
                Config::from_toml_and_env(&text, &env(&[]))
                    .expect("explicit mode")
                    .discord()
                    .expect("discord provider")
                    .thread_api,
                expected
            );
        }
        let invalid = FULL.replace("[discord]", "[discord]\nthread_api = \"bridge\"");
        assert!(
            matches!(Config::from_toml_and_env(&invalid,&env(&[])),Err(ConfigError::Invalid{field,..}) if field=="discord.thread_api")
        );
        let invalid = FULL.replace("[discord]", "[discord]\nthread_api = \"guess\"");
        assert!(Config::from_toml_and_env(&invalid, &env(&[])).is_err());
    }

    /// remote-ops-audit W10 `#287 bulk-reads`: a bridge reads a span of time itself only when the
    /// operator says it can, and only a bridge may be told so.
    #[test]
    fn a_bridges_range_reads_are_off_by_default_and_only_a_bridge_may_turn_them_on() {
        let bridge = |extra: &str| {
            FULL.replace(
                "[discord]",
                &format!(
                    "[discord]\nthread_api = \"bridge\"\napi_base = \"http://127.0.0.1:9876\"\n{extra}"
                ),
            )
        };
        let range_reads = |text: &str| {
            Config::from_toml_and_env(text, &env(&[]))
                .expect("valid")
                .discord()
                .expect("discord provider")
                .range_reads
        };
        assert!(!range_reads(FULL));
        assert!(!range_reads(&bridge("")));
        assert!(!range_reads(&bridge("range_reads = false")));
        assert!(range_reads(&bridge("range_reads = true")));

        let refused = |text: &str, wanted: &str| match Config::from_toml_and_env(text, &env(&[])) {
            Err(ConfigError::Invalid { field, .. }) => assert_eq!(field, wanted, "{text}"),
            other => panic!("expected {wanted} to be refused, got {other:?}"),
        };
        refused(
            &FULL.replace("[discord]", "[discord]\nrange_reads = true"),
            "discord.range_reads",
        );
        refused(
            &FULL.replace(
                "[discord]",
                "[discord]\nthread_api = \"off\"\nrange_reads = false",
            ),
            "discord.range_reads",
        );
        refused(
            &MULTI.replace(
                "live_poll_seconds = 15",
                "live_poll_seconds = 15\nrange_reads = true",
            ),
            "providers.slack.range_reads",
        );
        refused(
            &MULTI.replace(
                "thread_api = \"off\"",
                "thread_api = \"off\"\nrange_reads = true",
            ),
            "providers.gchat.range_reads",
        );
        let gchat = MULTI.replace(
            "thread_api = \"off\"",
            "thread_api = \"bridge\"\nrange_reads = true",
        );
        let config = Config::from_toml_and_env(&gchat, &env(&[])).expect("a bridge may");
        let on = config
            .providers
            .iter()
            .any(|provider| matches!(&provider.kind, ProviderKind::Discord(d) if d.range_reads));
        assert!(on, "the gchat bridge reads by time");
    }

    /// remote-ops-audit W11 `#287 bulk-reads`: a bridge looks several messages up by id itself only
    /// when the operator says it can, and only a bridge may be told so.
    #[test]
    fn a_bridges_lookups_by_id_are_off_by_default_and_only_a_bridge_may_turn_them_on() {
        let bridge = |extra: &str| {
            FULL.replace(
                "[discord]",
                &format!(
                    "[discord]\nthread_api = \"bridge\"\napi_base = \"http://127.0.0.1:9876\"\n{extra}"
                ),
            )
        };
        let id_reads = |text: &str| {
            Config::from_toml_and_env(text, &env(&[]))
                .expect("valid")
                .discord()
                .expect("discord provider")
                .id_reads
        };
        assert!(!id_reads(FULL));
        assert!(!id_reads(&bridge("")));
        assert!(!id_reads(&bridge("id_reads = false")));
        assert!(id_reads(&bridge("id_reads = true")));
        assert!(
            !id_reads(&bridge("range_reads = true")),
            "the two settings are separate"
        );

        let refused = |text: &str, wanted: &str| match Config::from_toml_and_env(text, &env(&[])) {
            Err(ConfigError::Invalid { field, .. }) => assert_eq!(field, wanted, "{text}"),
            other => panic!("expected {wanted} to be refused, got {other:?}"),
        };
        refused(
            &FULL.replace("[discord]", "[discord]\nid_reads = true"),
            "discord.id_reads",
        );
        refused(
            &FULL.replace(
                "[discord]",
                "[discord]\nthread_api = \"off\"\nid_reads = false",
            ),
            "discord.id_reads",
        );
        refused(
            &MULTI.replace(
                "live_poll_seconds = 15",
                "live_poll_seconds = 15\nid_reads = true",
            ),
            "providers.slack.id_reads",
        );
        refused(
            &MULTI.replace(
                "thread_api = \"off\"",
                "thread_api = \"off\"\nid_reads = true",
            ),
            "providers.gchat.id_reads",
        );
        let gchat = MULTI.replace(
            "thread_api = \"off\"",
            "thread_api = \"bridge\"\nid_reads = true",
        );
        let config = Config::from_toml_and_env(&gchat, &env(&[])).expect("a bridge may");
        let on = config
            .providers
            .iter()
            .any(|provider| matches!(&provider.kind, ProviderKind::Discord(d) if d.id_reads));
        assert!(on, "the gchat bridge looks messages up by id");
    }

    /// remote-ops-audit W12 `#287 bulk-reads`: a bridge answers channel heads itself only when the
    /// operator says it can, and only a bridge may be told so.
    #[test]
    fn a_bridges_head_reads_are_off_by_default_and_only_a_bridge_may_turn_them_on() {
        let bridge = |extra: &str| {
            FULL.replace(
                "[discord]",
                &format!(
                    "[discord]\nthread_api = \"bridge\"\napi_base = \"http://127.0.0.1:9876\"\n{extra}"
                ),
            )
        };
        let head_reads = |text: &str| {
            Config::from_toml_and_env(text, &env(&[]))
                .expect("valid")
                .discord()
                .expect("discord provider")
                .head_reads
        };
        assert!(!head_reads(FULL));
        assert!(!head_reads(&bridge("")));
        assert!(!head_reads(&bridge("head_reads = false")));
        assert!(head_reads(&bridge("head_reads = true")));
        assert!(
            !head_reads(&bridge("range_reads = true\nid_reads = true")),
            "the settings are separate"
        );

        let refused = |text: &str, wanted: &str| match Config::from_toml_and_env(text, &env(&[])) {
            Err(ConfigError::Invalid { field, .. }) => assert_eq!(field, wanted, "{text}"),
            other => panic!("expected {wanted} to be refused, got {other:?}"),
        };
        refused(
            &FULL.replace("[discord]", "[discord]\nhead_reads = true"),
            "discord.head_reads",
        );
        refused(
            &FULL.replace(
                "[discord]",
                "[discord]\nthread_api = \"native\"\nhead_reads = true",
            ),
            "discord.head_reads",
        );
        refused(
            &MULTI.replace(
                "live_poll_seconds = 15",
                "live_poll_seconds = 15\nhead_reads = true",
            ),
            "providers.slack.head_reads",
        );
        refused(
            &MULTI.replace(
                "thread_api = \"off\"",
                "thread_api = \"off\"\nhead_reads = true",
            ),
            "providers.gchat.head_reads",
        );
        let gchat = MULTI.replace(
            "thread_api = \"off\"",
            "thread_api = \"bridge\"\nhead_reads = true",
        );
        let config = Config::from_toml_and_env(&gchat, &env(&[])).expect("a bridge may");
        let on = config
            .providers
            .iter()
            .any(|provider| matches!(&provider.kind, ProviderKind::Discord(d) if d.head_reads));
        assert!(on, "the gchat bridge answers channel heads");
    }

    /// remote-ops-audit W13 `#287 bulk-reads`: a bridge reads several channels itself only when the
    /// operator says it can, and only a bridge may be told so.
    #[test]
    fn a_bridges_recent_many_reads_are_off_by_default_and_only_a_bridge_may_turn_them_on() {
        let bridge = |extra: &str| {
            FULL.replace(
                "[discord]",
                &format!(
                    "[discord]\nthread_api = \"bridge\"\napi_base = \"http://127.0.0.1:9876\"\n{extra}"
                ),
            )
        };
        let recent_many_reads = |text: &str| {
            Config::from_toml_and_env(text, &env(&[]))
                .expect("valid")
                .discord()
                .expect("discord provider")
                .recent_many_reads
        };
        assert!(!recent_many_reads(FULL));
        assert!(!recent_many_reads(&bridge("")));
        assert!(!recent_many_reads(&bridge("recent_many_reads = false")));
        assert!(recent_many_reads(&bridge("recent_many_reads = true")));
        assert!(
            !recent_many_reads(&bridge(
                "range_reads = true\nid_reads = true\nhead_reads = true"
            )),
            "the settings are separate"
        );

        let refused = |text: &str, wanted: &str| match Config::from_toml_and_env(text, &env(&[])) {
            Err(ConfigError::Invalid { field, .. }) => assert_eq!(field, wanted, "{text}"),
            other => panic!("expected {wanted} to be refused, got {other:?}"),
        };
        refused(
            &FULL.replace("[discord]", "[discord]\nrecent_many_reads = true"),
            "discord.recent_many_reads",
        );
        refused(
            &FULL.replace(
                "[discord]",
                "[discord]\nthread_api = \"native\"\nrecent_many_reads = true",
            ),
            "discord.recent_many_reads",
        );
        refused(
            &MULTI.replace(
                "live_poll_seconds = 15",
                "live_poll_seconds = 15\nrecent_many_reads = true",
            ),
            "providers.slack.recent_many_reads",
        );
        refused(
            &MULTI.replace(
                "thread_api = \"off\"",
                "thread_api = \"off\"\nrecent_many_reads = true",
            ),
            "providers.gchat.recent_many_reads",
        );
        let gchat = MULTI.replace(
            "thread_api = \"off\"",
            "thread_api = \"bridge\"\nrecent_many_reads = true",
        );
        let config = Config::from_toml_and_env(&gchat, &env(&[])).expect("a bridge may");
        let on = config.providers.iter().any(
            |provider| matches!(&provider.kind, ProviderKind::Discord(d) if d.recent_many_reads),
        );
        assert!(on, "the gchat bridge reads several channels at once");
    }

    /// remote-ops-audit W14 `#287 bulk-reads`: a bridge reads several threads of a channel itself
    /// only when the operator says it can, and only a bridge may be told so.
    #[test]
    fn a_bridges_thread_reads_are_off_by_default_and_only_a_bridge_may_turn_them_on() {
        let bridge = |extra: &str| {
            FULL.replace(
                "[discord]",
                &format!(
                    "[discord]\nthread_api = \"bridge\"\napi_base = \"http://127.0.0.1:9876\"\n{extra}"
                ),
            )
        };
        let thread_reads = |text: &str| {
            Config::from_toml_and_env(text, &env(&[]))
                .expect("valid")
                .discord()
                .expect("discord provider")
                .thread_reads
        };
        assert!(!thread_reads(FULL));
        assert!(!thread_reads(&bridge("")));
        assert!(!thread_reads(&bridge("thread_reads = false")));
        assert!(thread_reads(&bridge("thread_reads = true")));
        assert!(
            !thread_reads(&bridge(
                "range_reads = true\nid_reads = true\nhead_reads = true\nrecent_many_reads = true"
            )),
            "the settings are separate"
        );

        let refused = |text: &str, wanted: &str| match Config::from_toml_and_env(text, &env(&[])) {
            Err(ConfigError::Invalid { field, .. }) => assert_eq!(field, wanted, "{text}"),
            other => panic!("expected {wanted} to be refused, got {other:?}"),
        };
        refused(
            &FULL.replace("[discord]", "[discord]\nthread_reads = true"),
            "discord.thread_reads",
        );
        refused(
            &FULL.replace(
                "[discord]",
                "[discord]\nthread_api = \"native\"\nthread_reads = true",
            ),
            "discord.thread_reads",
        );
        refused(
            &MULTI.replace(
                "live_poll_seconds = 15",
                "live_poll_seconds = 15\nthread_reads = true",
            ),
            "providers.slack.thread_reads",
        );
        refused(
            &MULTI.replace(
                "thread_api = \"off\"",
                "thread_api = \"off\"\nthread_reads = true",
            ),
            "providers.gchat.thread_reads",
        );
        let gchat = MULTI.replace(
            "thread_api = \"off\"",
            "thread_api = \"bridge\"\nthread_reads = true",
        );
        let config = Config::from_toml_and_env(&gchat, &env(&[])).expect("a bridge may");
        let on = config
            .providers
            .iter()
            .any(|provider| matches!(&provider.kind, ProviderKind::Discord(d) if d.thread_reads));
        assert!(on, "the gchat bridge reads several threads at once");
    }

    /// `#208 persistent-cache`, milestone `bridge-recent-flat`: a bridge's recent read is
    /// `/messages`, unshadowed, unless the operator says otherwise, and only a bridge may say so.
    #[test]
    fn a_bridges_recent_read_is_messages_by_default_and_flat_only_on_request() {
        let bridge = |extra: &str| {
            FULL.replace(
                "[discord]",
                &format!(
                    "[discord]\nthread_api = \"bridge\"\napi_base = \"http://127.0.0.1:9876\"\n{extra}"
                ),
            )
        };
        let recent = |text: &str| {
            Config::from_toml_and_env(text, &env(&[]))
                .expect("valid")
                .discord()
                .expect("discord provider")
                .recent
        };
        assert_eq!(recent(FULL), RecentReads::default());
        assert_eq!(recent(&bridge("")), RecentReads::default());
        assert_eq!(
            RecentReads::default(),
            RecentReads {
                view: RecentView::Messages,
                shadow: false,
            }
        );
        assert_eq!(
            recent(&bridge("recent_view = \"flat\"")),
            RecentReads {
                view: RecentView::Flat,
                shadow: false,
            }
        );
        assert_eq!(
            recent(&bridge(
                "recent_view = \"messages\"\nrecent_view_shadow = true"
            )),
            RecentReads {
                view: RecentView::Messages,
                shadow: true,
            }
        );

        let refused = |text: &str, wanted: &str| match Config::from_toml_and_env(text, &env(&[])) {
            Err(ConfigError::Invalid { field, .. }) => assert_eq!(field, wanted, "{text}"),
            other => panic!("expected {wanted} to be refused, got {other:?}"),
        };
        refused(
            &FULL.replace("[discord]", "[discord]\nrecent_view = \"flat\""),
            "discord.recent_view",
        );
        refused(
            &FULL.replace(
                "[discord]",
                "[discord]\nthread_api = \"off\"\nrecent_view_shadow = false",
            ),
            "discord.recent_view_shadow",
        );
        refused(
            &bridge("recent_view = \"flat\"\nrecent_view_shadow = true"),
            "discord.recent_view_shadow",
        );
        refused(
            &MULTI.replace(
                "live_poll_seconds = 15",
                "live_poll_seconds = 15\nrecent_view = \"messages\"",
            ),
            "providers.slack.recent_view",
        );
        refused(
            &MULTI.replace(
                "live_poll_seconds = 15",
                "live_poll_seconds = 15\nrecent_view_shadow = true",
            ),
            "providers.slack.recent_view_shadow",
        );
        refused(
            &MULTI.replace(
                "thread_api = \"off\"",
                "thread_api = \"off\"\nrecent_view = \"flat\"",
            ),
            "providers.gchat.recent_view",
        );
        let gchat = MULTI.replace(
            "thread_api = \"off\"",
            "thread_api = \"bridge\"\nrecent_view = \"flat\"",
        );
        let cfg = Config::from_toml_and_env(&gchat, &env(&[])).expect("a bridge may read flat");
        assert!(
            Config::from_toml_and_env(&bridge("recent_view = \"sideways\""), &env(&[])).is_err()
        );
        let ProviderKind::Discord(gchat) = &cfg.provider("gchat").expect("gchat").kind else {
            panic!("gchat is a Discord-protocol bridge");
        };
        assert_eq!(gchat.recent.view, RecentView::Flat);
    }
}
