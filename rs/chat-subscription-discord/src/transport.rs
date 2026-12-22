//! Discord REST access.
//!
//! [`DiscordRest`] is the seven calls the provider needs. [`CurlTransport`] implements them with
//! the system `curl`, passing the whole request configuration — URL, method, headers including
//! `Authorization: Bot <token>`, and the JSON body — as a curl config file on standard input
//! (`curl -K -`). The token therefore never appears in an argument list (visible to every
//! local user through `/proc`), and no error or log line in this crate ever includes it.
//! [`FakeRest`] is the deterministic in-memory transport the tests use.
//!
//! # Rate limits
//!
//! Discord publishes a per-route bucket on every response (`X-RateLimit-Remaining`,
//! `X-RateLimit-Reset-After`) and answers an exceeded bucket with HTTP 429 and a JSON
//! `retry_after` in seconds (<https://discord.com/developers/docs/topics/rate-limits>). The
//! curl transport reads both. When a response says the bucket is empty, or a 429 names a wait,
//! the transport refuses every later call until that wait has passed, without contacting
//! Discord, as `rate_limited` with [`RestError::retry_after`] set. Callers schedule around it:
//! the subscription delays its next poll ([`crate::plugin`]) and the outbound helper waits a
//! short `retry_after` once and retries ([`crate::outbound`]). The transport never sleeps
//! itself, so a cancelled subscription is not held up by a rate-limit wait. Refusing early also
//! keeps a misbehaving caller away from Discord's invalid-request limit (10,000 responses of
//! 401, 403 or 429 per 10 minutes, after which Discord blocks the address).

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::ids::Snowflake;

/// Discord's default REST base.
pub const DEFAULT_API_BASE: &str = "https://discord.com/api/v10";
/// Discord's per-message content limit, in characters.
pub const MAX_CONTENT_CHARS: usize = 2000;
/// Discord's message `nonce` limit, in characters.
pub const MAX_NONCE_CHARS: usize = 25;
/// The longest rate-limit wait honoured as given; a longer `retry_after` is clamped to this.
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(3600);
/// Message types that carry a person's or bot's own text: `DEFAULT` (0) and `REPLY` (19).
/// Every other type is a system notice (joins, pins, thread events, ...).
pub const USER_MESSAGE_TYPES: [u64; 2] = [0, 19];
/// The type given to a listed message that has an id but does not otherwise parse: it is never
/// a user message, so the subscription checkpoints past it instead of failing the whole page.
pub const UNPARSABLE_MESSAGE_TYPE: u64 = u64::MAX;

/// One Discord message, reduced to what the provider uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscordMessage {
    /// Message id.
    pub id: Snowflake,
    /// Channel id.
    pub channel_id: Snowflake,
    /// Author user id.
    pub author_id: Snowflake,
    /// Whether the author is a bot account.
    pub author_is_bot: bool,
    /// Whether Discord marks the author as an official system user.
    pub author_is_system: bool,
    /// Whether a webhook posted it (its author is then not a real account).
    pub webhook: bool,
    /// Discord's message type ([`USER_MESSAGE_TYPES`] for ordinary posts).
    pub kind: u64,
    /// Reactions this bot has already added (`me: true`): the emoji's name, and `name:id` for
    /// a custom emoji.
    pub own_reactions: Vec<String>,
    /// Text content (empty when the bot lacks the message-content intent).
    pub content: String,
    /// ISO 8601 creation time as Discord reports it.
    pub timestamp: String,
    /// The message this one replies to, if any. Used for thread mapping only; a reply never
    /// addresses a post (see [`crate::addressing`]).
    pub reply_to: Option<Snowflake>,
}

/// Parse one Discord message object.
///
/// # Errors
///
/// Returns a description of the first missing or invalid field.
pub fn parse_message(value: &Value) -> Result<DiscordMessage, String> {
    let id = snowflake_field(value, "id")?;
    let channel_id = snowflake_field(value, "channel_id")?;
    let author = value.get("author").ok_or("message has no author")?;
    let author_id = snowflake_field(author, "id")?;
    let author_is_bot = author.get("bot").and_then(Value::as_bool).unwrap_or(false);
    let author_is_system = author
        .get("system")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let webhook = value.get("webhook_id").is_some_and(|id| !id.is_null());
    let kind = value
        .get("type")
        .and_then(Value::as_u64)
        .ok_or("message has no numeric type")?;
    let mut own_reactions = Vec::new();
    for reaction in value
        .get("reactions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if reaction.get("me").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let emoji = reaction.get("emoji");
        if let Some(name) = emoji.and_then(|e| e.get("name")).and_then(Value::as_str) {
            own_reactions.push(name.to_owned());
            if let Some(id) = emoji.and_then(|e| e.get("id")).and_then(Value::as_str) {
                own_reactions.push(format!("{name}:{id}"));
            }
        }
    }
    let content = value
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let timestamp = value
        .get("timestamp")
        .and_then(Value::as_str)
        .ok_or("message has no timestamp")?
        .to_owned();
    let reply_to = value
        .get("message_reference")
        .and_then(|reference| reference.get("message_id"))
        .and_then(Value::as_str)
        .and_then(Snowflake::parse);
    Ok(DiscordMessage {
        id,
        channel_id,
        author_id,
        author_is_bot,
        author_is_system,
        webhook,
        kind,
        own_reactions,
        content,
        timestamp,
        reply_to,
    })
}

impl DiscordMessage {
    /// An ordinary post with no bot, system or webhook marks: the fields tests and fixtures
    /// usually vary.
    #[must_use]
    pub fn new(
        id: Snowflake,
        channel_id: Snowflake,
        author_id: Snowflake,
        content: &str,
        reply_to: Option<Snowflake>,
    ) -> Self {
        Self {
            id,
            channel_id,
            author_id,
            author_is_bot: false,
            author_is_system: false,
            webhook: false,
            kind: if reply_to.is_some() { 19 } else { 0 },
            own_reactions: Vec::new(),
            content: content.to_owned(),
            timestamp: "2026-11-15T16:45:00.123000+00:00".to_owned(),
            reply_to,
        }
    }

    /// Whether this is an ordinary user post (not a system notice).
    #[must_use]
    pub fn is_user_message(&self) -> bool {
        USER_MESSAGE_TYPES.contains(&self.kind)
    }

    /// Whether the author is verifiably a person: an ordinary post by a real account that
    /// Discord marks neither bot nor system, and not a webhook. Discord omits `bot` and
    /// `system` for people, so their absence is the human case.
    #[must_use]
    pub fn author_is_human(&self) -> bool {
        self.is_user_message() && !self.author_is_bot && !self.author_is_system && !self.webhook
    }
}

/// Discord channel types that are native threads: announcement (10), public (11) and
/// private (12) threads.
pub const THREAD_CHANNEL_TYPES: [u64; 3] = [10, 11, 12];
/// Discord's error code for a channel (or thread) that does not exist.
pub const UNKNOWN_CHANNEL: u64 = 10_003;
/// Discord's error code for a message that already has a thread.
pub const THREAD_ALREADY_EXISTS: u64 = 160_004;

/// One Discord channel or native thread, reduced to what the provider uses. A thread is a
/// channel of its own in Discord: its messages, reactions and reads are addressed to the
/// thread's id, and a thread opened from a message carries that message's id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscordChannel {
    /// Channel or thread id.
    pub id: Snowflake,
    /// Discord's channel type ([`THREAD_CHANNEL_TYPES`] for a native thread).
    pub kind: u64,
    /// Channel or thread name, when Discord gives one.
    pub name: Option<String>,
    /// The guild it belongs to; `None` for a direct-message channel.
    pub guild_id: Option<Snowflake>,
    /// For a thread, the channel it belongs to.
    pub parent_id: Option<Snowflake>,
    /// The newest message Discord vouches for, or `None` when none was ever sent there.
    pub last_message_id: Option<Snowflake>,
    /// Whether a thread is archived (`thread_metadata.archived`).
    pub archived: bool,
}

impl DiscordChannel {
    /// Whether this is a native thread.
    #[must_use]
    pub fn is_thread(&self) -> bool {
        THREAD_CHANNEL_TYPES.contains(&self.kind)
    }
}

fn optional_snowflake_field(value: &Value, field: &str) -> Result<Option<Snowflake>, String> {
    match value.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => snowflake_field(value, field).map(Some),
    }
}

/// Parse one Discord channel (or thread) object.
///
/// # Errors
///
/// Returns a description of the first missing or invalid field.
pub fn parse_channel(value: &Value) -> Result<DiscordChannel, String> {
    Ok(DiscordChannel {
        id: snowflake_field(value, "id")?,
        kind: value
            .get("type")
            .and_then(Value::as_u64)
            .ok_or("channel has no numeric type")?,
        name: value.get("name").and_then(Value::as_str).map(str::to_owned),
        guild_id: optional_snowflake_field(value, "guild_id")?,
        parent_id: optional_snowflake_field(value, "parent_id")?,
        last_message_id: optional_snowflake_field(value, "last_message_id")?,
        archived: value
            .get("thread_metadata")
            .and_then(|metadata| metadata.get("archived"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

/// Parse one listed message; one that has valid `id` and `channel_id` but is otherwise invalid
/// becomes a placeholder of [`UNPARSABLE_MESSAGE_TYPE`] (logged), so a single malformed item can
/// never wedge the cursor. `None` only when even the id is unusable; later ids still advance
/// the cursor past it.
#[must_use]
pub fn parse_listed_message(value: &Value) -> Option<DiscordMessage> {
    match parse_message(value) {
        Ok(message) => Some(message),
        Err(problem) => {
            let id = snowflake_field(value, "id").ok();
            let channel = snowflake_field(value, "channel_id").ok();
            eprintln!(
                "agentctl-discord: skipping an unparsable message ({}): {problem}",
                id.map_or_else(|| "no id".to_owned(), |id| id.to_string())
            );
            let (id, channel) = (id?, channel?);
            let mut placeholder = DiscordMessage::new(id, channel, id, "", None);
            placeholder.kind = UNPARSABLE_MESSAGE_TYPE;
            Some(placeholder)
        }
    }
}

fn snowflake_field(value: &Value, field: &str) -> Result<Snowflake, String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .and_then(Snowflake::parse)
        .ok_or_else(|| format!("message field {field} is not a snowflake"))
}

/// Whether a failed write may have taken effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    /// Discord answered and the answer proves nothing was written.
    NotApplied,
    /// No definitive answer (timeout, transport failure, server error): it may have happened.
    Unknown,
}

/// A failed REST call. Never contains the token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestError {
    /// HTTP status, when one was received.
    pub status: Option<u16>,
    /// Lowercase machine code.
    pub code: String,
    /// Bounded detail.
    pub detail: String,
    /// Whether retrying may succeed.
    pub retryable: bool,
    /// Whether the call may have taken effect.
    pub applied: Applied,
    /// For `rate_limited`: how long Discord asked us to wait before the next call.
    pub retry_after: Option<Duration>,
    /// Discord's own numeric error code from the body (`code`), when it gave one: for
    /// example [`UNKNOWN_CHANNEL`] or [`THREAD_ALREADY_EXISTS`]. The HTTP status alone
    /// cannot tell those from any other 404 or 400.
    pub discord_code: Option<u64>,
}

impl RestError {
    fn new(code: &str, detail: impl Into<String>, retryable: bool, applied: Applied) -> Self {
        let mut detail = detail.into();
        if detail.len() > 400 {
            let mut end = 400;
            while !detail.is_char_boundary(end) {
                end -= 1;
            }
            detail.truncate(end);
        }
        Self {
            status: None,
            code: code.to_owned(),
            detail,
            retryable,
            applied,
            retry_after: None,
            discord_code: None,
        }
    }

    /// A refusal issued without contacting Discord because a rate-limit wait is in force.
    #[must_use]
    pub fn rate_limited(wait: Duration) -> Self {
        let mut error = Self::new(
            "rate_limited",
            format!(
                "rate limited; retry after {} ms (not sent)",
                wait.as_millis()
            ),
            true,
            Applied::NotApplied,
        );
        error.status = Some(429);
        error.retry_after = Some(wait);
        error
    }

    /// Classify an HTTP error status.
    #[must_use]
    pub fn from_status(status: u16, body: &str) -> Self {
        let (code, retryable, applied) = match status {
            429 => ("rate_limited", true, Applied::NotApplied),
            401 | 403 => ("forbidden", false, Applied::NotApplied),
            404 => ("not_found", false, Applied::NotApplied),
            400..=499 => ("request_refused", false, Applied::NotApplied),
            _ => ("server_error", true, Applied::Unknown),
        };
        let mut error = Self::new(code, format!("HTTP {status}: {body}"), retryable, applied);
        error.status = Some(status);
        error.discord_code = serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|value| value.get("code").and_then(Value::as_u64));
        if status == 429 {
            error.retry_after = Some(retry_after_from_body(body).unwrap_or(Duration::from_secs(1)));
        }
        error
    }
}

/// The `retry_after` (seconds, fractional) from a 429 body, clamped to [`MAX_RETRY_AFTER`].
#[must_use]
pub fn retry_after_from_body(body: &str) -> Option<Duration> {
    serde_json::from_str::<Value>(body)
        .ok()?
        .get("retry_after")
        .and_then(Value::as_f64)
        .and_then(seconds)
}

fn seconds(value: f64) -> Option<Duration> {
    (value.is_finite() && value >= 0.0)
        .then(|| Duration::from_secs_f64(value.min(MAX_RETRY_AFTER.as_secs_f64())))
}

/// The rate-limit headers of one response, as curl's `--write-out` reports them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RateHeaders {
    /// `X-RateLimit-Remaining`: calls left in this route's bucket.
    pub remaining: Option<u64>,
    /// `X-RateLimit-Reset-After`: seconds until the bucket refills.
    pub reset_after: Option<f64>,
    /// `Retry-After`: seconds to wait (429 only).
    pub retry_after: Option<f64>,
}

impl RateHeaders {
    /// How long to hold every later call after a response with this `status` and `body`:
    /// a 429's `retry_after` (body, then header), or the bucket's reset time once it is empty.
    #[must_use]
    pub fn hold(&self, status: u16, body: &str) -> Option<Duration> {
        if status == 429 {
            return retry_after_from_body(body)
                .or_else(|| self.retry_after.and_then(seconds))
                .or(Some(Duration::from_secs(1)));
        }
        if self.remaining == Some(0) {
            return self.reset_after.and_then(seconds);
        }
        None
    }
}

/// The `--write-out` trailer: status and rate headers on the last line, `|`-separated.
const WRITE_OUT: &str = "\n%{http_code}|%header{x-ratelimit-remaining}|%header{x-ratelimit-reset-after}|%header{retry-after}";

/// Split curl's output into the body, the HTTP status (0 when none) and the rate headers.
#[must_use]
pub fn parse_curl_output(stdout: &str) -> (&str, u16, RateHeaders) {
    let (body, trailer) = stdout.rsplit_once('\n').unwrap_or(("", stdout));
    let mut fields = trailer.trim().split('|');
    let status = fields
        .next()
        .and_then(|status| status.trim().parse::<u16>().ok())
        .unwrap_or(0);
    let mut next = || {
        fields
            .next()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let remaining = next().and_then(|value| value.parse().ok());
    let reset_after = next().and_then(|value| value.parse().ok());
    let retry_after = next().and_then(|value| value.parse().ok());
    (
        body,
        status,
        RateHeaders {
            remaining,
            reset_after,
            retry_after,
        },
    )
}

impl fmt::Display for RestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.detail)
    }
}

/// The REST calls the provider makes.
pub trait DiscordRest: Send {
    /// Messages in `channel` strictly after `after` (or the newest ones when `None`), at most
    /// `limit` (1-100), in ascending id order.
    ///
    /// # Errors
    ///
    /// Any REST failure.
    fn list_messages(
        &mut self,
        channel: Snowflake,
        after: Option<Snowflake>,
        limit: u8,
    ) -> Result<Vec<DiscordMessage>, RestError>;

    /// Post `content` (at most [`MAX_CONTENT_CHARS`]) to `channel`, as a reply to `reply_to`
    /// when given. `nonce` makes Discord refuse a duplicate of a recent post with the same
    /// nonce (`enforce_nonce`), so a retried helper run does not post twice.
    ///
    /// # Errors
    ///
    /// Any REST failure.
    fn create_message(
        &mut self,
        channel: Snowflake,
        content: &str,
        reply_to: Option<Snowflake>,
        nonce: &str,
    ) -> Result<Snowflake, RestError>;

    /// Add this bot's `emoji` reaction (idempotent on Discord's side).
    ///
    /// # Errors
    ///
    /// Any REST failure.
    fn add_reaction(
        &mut self,
        channel: Snowflake,
        message: Snowflake,
        emoji: &str,
    ) -> Result<(), RestError>;

    /// Bound each later call to `seconds` (at least 1). Transports without a per-call timeout
    /// ignore it.
    fn set_timeout(&mut self, seconds: u32) {
        let _ = seconds;
    }

    /// Read one message, as the authority on who wrote it.
    ///
    /// # Errors
    ///
    /// Any REST failure, including `not_found` for a deleted message.
    fn get_message(
        &mut self,
        channel: Snowflake,
        message: Snowflake,
    ) -> Result<DiscordMessage, RestError>;

    /// Read one channel or native thread (they share Discord's channel route), as the
    /// authority on its guild, its parent and whether it is a thread at all.
    ///
    /// # Errors
    ///
    /// Any REST failure, including `not_found` with [`UNKNOWN_CHANNEL`] when no such
    /// channel or thread exists.
    fn get_channel(&mut self, channel: Snowflake) -> Result<DiscordChannel, RestError>;

    /// Open a native public thread from `message` in `channel`, named `name`. The thread
    /// carries the message's own id.
    ///
    /// # Errors
    ///
    /// Any REST failure: [`THREAD_ALREADY_EXISTS`] when the message already has a thread,
    /// HTTP 403 when the bot lacks the create-threads permission.
    fn create_thread_from_message(
        &mut self,
        channel: Snowflake,
        message: Snowflake,
        name: &str,
    ) -> Result<DiscordChannel, RestError>;

    /// Every active (unarchived) native thread of `guild`, whatever channel it belongs
    /// to; the caller keeps only its own channels' threads.
    ///
    /// # Errors
    ///
    /// Any REST failure.
    fn list_active_threads(&mut self, guild: Snowflake) -> Result<Vec<DiscordChannel>, RestError>;
}

/// A bot token. Its `Debug` never shows the value.
#[derive(Clone)]
pub struct Token(String);

impl Token {
    /// Wrap a token value.
    ///
    /// # Errors
    ///
    /// Refuses an empty token or one containing whitespace, quotes or backslashes (it would
    /// break the curl config line; real Discord tokens contain none).
    pub fn new(value: String) -> Result<Self, String> {
        if value.is_empty()
            || value
                .chars()
                .any(|c| c.is_whitespace() || c == '"' || c == '\\')
        {
            return Err("bot token is empty or contains invalid characters".to_owned());
        }
        Ok(Self(value))
    }

    /// Read `name` from the environment.
    ///
    /// # Errors
    ///
    /// The variable is unset or invalid. The message names the variable, never the value.
    pub fn from_env(name: &str) -> Result<Self, String> {
        let value = std::env::var(name).map_err(|_| format!("{name} is not set"))?;
        Self::new(value).map_err(|problem| format!("{name}: {problem}"))
    }

    /// Read `KEY=value` from a dotenv-style file (for example the Discord channel plugin's
    /// `.env`). Surrounding quotes are removed.
    ///
    /// # Errors
    ///
    /// The file is unreadable or has no valid `KEY=`. The message never includes the value.
    pub fn from_dotenv(path: &Path, key: &str) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("reading {}: {error}", path.display()))?;
        for line in text.lines() {
            let line = line.trim();
            let line = line.strip_prefix("export ").unwrap_or(line);
            if let Some(value) = line
                .strip_prefix(key)
                .and_then(|rest| rest.strip_prefix('='))
            {
                let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
                return Self::new(value.to_owned())
                    .map_err(|problem| format!("{key} in {}: {problem}", path.display()));
            }
        }
        Err(format!("{key} not found in {}", path.display()))
    }
}

impl Token {
    /// The token value, for the one place that must send it (the gateway's IDENTIFY/RESUME
    /// payload, written straight to the TLS socket). Never log or format it.
    #[must_use]
    pub fn secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Token(<redacted>)")
    }
}

/// Where the bot token comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenSource {
    /// An environment variable.
    Env(String),
    /// A `KEY=value` line in a dotenv file.
    DotEnv {
        /// File path.
        path: PathBuf,
        /// Variable name.
        key: String,
    },
}

impl TokenSource {
    /// Load the token.
    ///
    /// # Errors
    ///
    /// See [`Token::from_env`] and [`Token::from_dotenv`].
    pub fn load(&self) -> Result<Token, String> {
        match self {
            Self::Env(name) => Token::from_env(name),
            Self::DotEnv { path, key } => Token::from_dotenv(path, key),
        }
    }
}

/// The `curl`-backed transport.
#[derive(Debug)]
pub struct CurlTransport {
    curl: PathBuf,
    api_base: String,
    token: Token,
    timeout_seconds: u32,
    hold_until: Option<Instant>,
}

impl CurlTransport {
    /// Build a transport. `curl` must be an absolute path.
    ///
    /// # Errors
    ///
    /// A relative `curl` path or a non-https API base.
    pub fn new(
        curl: PathBuf,
        api_base: String,
        token: Token,
        timeout_seconds: u32,
    ) -> Result<Self, String> {
        if !curl.is_absolute() {
            return Err("curl path must be absolute".to_owned());
        }
        if !api_base.starts_with("https://") {
            return Err("api base must be an https URL".to_owned());
        }
        Ok(Self {
            curl,
            api_base: api_base.trim_end_matches('/').to_owned(),
            token,
            timeout_seconds: timeout_seconds.clamp(1, 120),
            hold_until: None,
        })
    }

    /// The curl config text for one request. Public for tests; it CONTAINS THE TOKEN and must
    /// never be logged.
    #[must_use]
    pub fn config_text(&self, method: &str, path: &str, body: Option<&Value>) -> String {
        let mut config = String::new();
        config.push_str(&format!(
            "url = \"{}\"\n",
            curl_quote(&format!("{}{path}", self.api_base))
        ));
        config.push_str(&format!("request = \"{method}\"\n"));
        config.push_str(&format!(
            "header = \"Authorization: Bot {}\"\n",
            self.token.0
        ));
        config.push_str("header = \"User-Agent: DiscordBot (agent-utils, 0.1)\"\n");
        if let Some(body) = body {
            config.push_str("header = \"Content-Type: application/json\"\n");
            config.push_str(&format!(
                "data-binary = \"{}\"\n",
                curl_quote(&body.to_string())
            ));
        } else if method == "PUT" {
            config.push_str("header = \"Content-Length: 0\"\n");
        }
        config
    }

    fn call(&mut self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, RestError> {
        if let Some(until) = self.hold_until {
            let wait = until.saturating_duration_since(Instant::now());
            if !wait.is_zero() {
                return Err(RestError::rate_limited(wait));
            }
            self.hold_until = None;
        }
        let config = self.config_text(method, path, body);
        let mut child = Command::new(&self.curl)
            .args([
                "--silent",
                "--show-error",
                "--max-time",
                &self.timeout_seconds.to_string(),
                "--write-out",
                WRITE_OUT,
                "--config",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| {
                RestError::new(
                    "curl_unavailable",
                    error.to_string(),
                    true,
                    Applied::NotApplied,
                )
            })?;
        let written = child
            .stdin
            .take()
            .map(|mut stdin| stdin.write_all(config.as_bytes()));
        let output = child.wait_with_output().map_err(|error| {
            RestError::new("curl_failed", error.to_string(), true, Applied::Unknown)
        })?;
        if let Some(Err(error)) = written {
            return Err(RestError::new(
                "curl_failed",
                format!("writing the request: {error}"),
                true,
                Applied::NotApplied,
            ));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let (body_text, status, headers) = parse_curl_output(&stdout);
        if let Some(hold) = headers.hold(status, body_text) {
            self.hold_until = Some(Instant::now() + hold);
        }
        if status == 0 {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(RestError::new(
                "transport_failed",
                format!("curl exit {:?}: {}", output.status.code(), stderr.trim()),
                true,
                Applied::Unknown,
            ));
        }
        if !(200..300).contains(&status) {
            let mut error = RestError::from_status(status, body_text.trim());
            if status == 429 {
                error.retry_after = headers.hold(status, body_text);
            }
            return Err(error);
        }
        if body_text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(body_text).map_err(|error| {
            RestError::new(
                "invalid_response",
                format!("HTTP {status} body is not JSON: {error}"),
                false,
                Applied::Unknown,
            )
        })
    }
}

impl DiscordRest for CurlTransport {
    fn list_messages(
        &mut self,
        channel: Snowflake,
        after: Option<Snowflake>,
        limit: u8,
    ) -> Result<Vec<DiscordMessage>, RestError> {
        let limit = limit.clamp(1, 100);
        let path = match after {
            Some(after) => format!("/channels/{channel}/messages?after={after}&limit={limit}"),
            None => format!("/channels/{channel}/messages?limit={limit}"),
        };
        let value = self.call("GET", &path, None)?;
        let array = value.as_array().ok_or_else(|| {
            RestError::new(
                "invalid_response",
                "message list is not an array",
                false,
                Applied::NotApplied,
            )
        })?;
        let mut messages: Vec<DiscordMessage> =
            array.iter().filter_map(parse_listed_message).collect();
        messages.retain(|message| message.channel_id == channel);
        messages.sort_by_key(|message| message.id);
        Ok(messages)
    }

    fn create_message(
        &mut self,
        channel: Snowflake,
        content: &str,
        reply_to: Option<Snowflake>,
        nonce: &str,
    ) -> Result<Snowflake, RestError> {
        let body = create_message_body(content, reply_to, nonce);
        let value = self.call(
            "POST",
            &format!("/channels/{channel}/messages"),
            Some(&body),
        )?;
        value
            .get("id")
            .and_then(Value::as_str)
            .and_then(Snowflake::parse)
            .ok_or_else(|| {
                RestError::new(
                    "invalid_response",
                    "created message has no id",
                    false,
                    Applied::Unknown,
                )
            })
    }

    fn add_reaction(
        &mut self,
        channel: Snowflake,
        message: Snowflake,
        emoji: &str,
    ) -> Result<(), RestError> {
        let path = format!(
            "/channels/{channel}/messages/{message}/reactions/{}/@me",
            percent_encode(emoji)
        );
        self.call("PUT", &path, None).map(|_| ())
    }

    fn set_timeout(&mut self, seconds: u32) {
        self.timeout_seconds = seconds.clamp(1, 120);
    }

    fn get_message(
        &mut self,
        channel: Snowflake,
        message: Snowflake,
    ) -> Result<DiscordMessage, RestError> {
        let value = self.call(
            "GET",
            &format!("/channels/{channel}/messages/{message}"),
            None,
        )?;
        let parsed = parse_message(&value).map_err(|problem| {
            RestError::new("invalid_response", problem, false, Applied::NotApplied)
        })?;
        if parsed.id != message || parsed.channel_id != channel {
            return Err(RestError::new(
                "invalid_response",
                "Discord returned a different message",
                false,
                Applied::NotApplied,
            ));
        }
        Ok(parsed)
    }

    fn get_channel(&mut self, channel: Snowflake) -> Result<DiscordChannel, RestError> {
        let value = self.call("GET", &format!("/channels/{channel}"), None)?;
        let parsed = parse_channel(&value).map_err(|problem| {
            RestError::new("invalid_response", problem, false, Applied::NotApplied)
        })?;
        if parsed.id != channel {
            return Err(RestError::new(
                "invalid_response",
                "Discord returned a different channel",
                false,
                Applied::NotApplied,
            ));
        }
        Ok(parsed)
    }

    fn create_thread_from_message(
        &mut self,
        channel: Snowflake,
        message: Snowflake,
        name: &str,
    ) -> Result<DiscordChannel, RestError> {
        let body = json!({"name": name});
        let value = self.call(
            "POST",
            &format!("/channels/{channel}/messages/{message}/threads"),
            Some(&body),
        )?;
        parse_channel(&value).map_err(|problem| {
            // The thread may have been created; only its description was unreadable.
            RestError::new("invalid_response", problem, false, Applied::Unknown)
        })
    }

    fn list_active_threads(&mut self, guild: Snowflake) -> Result<Vec<DiscordChannel>, RestError> {
        let value = self.call("GET", &format!("/guilds/{guild}/threads/active"), None)?;
        let array = value
            .get("threads")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                RestError::new(
                    "invalid_response",
                    "active thread list has no threads array",
                    false,
                    Applied::NotApplied,
                )
            })?;
        // One unparsable thread is skipped, never fatal, as with a listed message: it
        // cannot wedge every poll of the channels that did parse.
        Ok(array
            .iter()
            .filter_map(|thread| match parse_channel(thread) {
                Ok(thread) if thread.is_thread() => Some(thread),
                Ok(_) => None,
                Err(problem) => {
                    eprintln!("agentctl-discord: skipping an unparsable active thread: {problem}");
                    None
                }
            })
            .collect())
    }
}

/// The JSON body of a create-message call. Mentions in replies never ping anyone
/// (`allowed_mentions.parse = []`, `replied_user = false`): a bot reply that pinged the other
/// bot would read, to a careless filter, like addressing it.
#[must_use]
pub fn create_message_body(content: &str, reply_to: Option<Snowflake>, nonce: &str) -> Value {
    let mut body = json!({
        "content": content,
        "nonce": nonce.chars().take(MAX_NONCE_CHARS).collect::<String>(),
        "enforce_nonce": true,
        "allowed_mentions": {"parse": [], "replied_user": false},
    });
    if let Some(reply_to) = reply_to {
        body["message_reference"] =
            json!({"message_id": reply_to.to_string(), "fail_if_not_exists": false});
    }
    body
}

/// Escape for a double-quoted curl config value.
fn curl_quote(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            other => quoted.push(other),
        }
    }
    quoted
}

fn percent_encode(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b':') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// One post recorded by [`FakeRest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakePost {
    /// Channel.
    pub channel: Snowflake,
    /// Content.
    pub content: String,
    /// Replied-to message.
    pub reply_to: Option<Snowflake>,
    /// Nonce.
    pub nonce: String,
}

/// Deterministic in-memory Discord for tests.
#[derive(Debug, Default)]
pub struct FakeRest {
    /// Messages per channel.
    pub channels: BTreeMap<Snowflake, Vec<DiscordMessage>>,
    /// Posts made through [`DiscordRest::create_message`].
    pub posts: Vec<FakePost>,
    /// Reactions added: (channel, message, emoji).
    pub reactions: Vec<(Snowflake, Snowflake, String)>,
    /// Number of list calls.
    pub list_calls: usize,
    /// Next id handed to a created message.
    pub next_id: u64,
    /// When set, every call fails with this error.
    pub fail_with: Option<RestError>,
    /// One-shot failures, consumed one per call before `fail_with` is consulted.
    pub fail_next: VecDeque<RestError>,
    /// Number of calls of any kind.
    pub calls: usize,
    /// Every per-call timeout set, in order.
    pub timeouts: Vec<u32>,
    /// One-shot failures for `get_message` only, consumed before the shared ones.
    pub fail_get: VecDeque<RestError>,
    /// Channels and native threads Discord knows, by id. A channel never described here
    /// reads back as [`UNKNOWN_CHANNEL`], so a test that says nothing about guilds gets
    /// the reply-chain behaviour alone.
    pub channel_info: BTreeMap<Snowflake, DiscordChannel>,
    /// One-shot failures for `create_thread_from_message` only. A
    /// [`THREAD_ALREADY_EXISTS`] failure first opens the thread, as the race it models
    /// (someone else created it between the read and the create) would.
    pub fail_create_thread: VecDeque<RestError>,
    /// One-shot failures for `create_message` only, consumed before the shared ones.
    pub fail_create_message: VecDeque<RestError>,
    /// Every call, in order (`get-channel 102`, `list-messages 9`, ...), so a test can
    /// count and order the calls one send or poll makes.
    pub call_log: Vec<String>,
}

impl FakeRest {
    /// Add a message to its channel, moving that channel's or thread's newest-message
    /// word with it, as Discord's `last_message_id` moves.
    pub fn push(&mut self, message: DiscordMessage) {
        if let Some(info) = self.channel_info.get_mut(&message.channel_id) {
            info.last_message_id = Some(
                info.last_message_id
                    .map_or(message.id, |last| last.max(message.id)),
            );
        }
        self.channels
            .entry(message.channel_id)
            .or_default()
            .push(message);
    }

    /// Describe a text channel of `guild` (`None` for a direct-message channel).
    pub fn add_channel(&mut self, channel: Snowflake, guild: Option<Snowflake>) {
        self.channel_info.insert(
            channel,
            DiscordChannel {
                id: channel,
                kind: 0,
                name: None,
                guild_id: guild,
                parent_id: None,
                last_message_id: self
                    .channels
                    .get(&channel)
                    .and_then(|messages| messages.iter().map(|message| message.id).max()),
                archived: false,
            },
        );
    }

    /// Open a native public thread `thread` in `parent`, in the parent's guild.
    pub fn add_thread(&mut self, thread: Snowflake, parent: Snowflake) {
        let guild_id = self
            .channel_info
            .get(&parent)
            .and_then(|info| info.guild_id);
        self.channel_info.insert(
            thread,
            DiscordChannel {
                id: thread,
                kind: 11,
                name: None,
                guild_id,
                parent_id: Some(parent),
                last_message_id: self
                    .channels
                    .get(&thread)
                    .and_then(|messages| messages.iter().map(|message| message.id).max()),
                archived: false,
            },
        );
    }

    /// Archive a thread: it leaves the active list, as Discord's does.
    pub fn archive_thread(&mut self, thread: Snowflake) {
        if let Some(info) = self.channel_info.get_mut(&thread) {
            info.archived = true;
        }
    }

    /// How many logged calls start with `prefix`.
    #[must_use]
    pub fn call_count(&self, prefix: &str) -> usize {
        self.call_log
            .iter()
            .filter(|call| call.starts_with(prefix))
            .count()
    }

    fn failure(&mut self) -> Option<RestError> {
        self.calls += 1;
        self.fail_next
            .pop_front()
            .or_else(|| self.fail_with.clone())
    }
}

impl DiscordRest for FakeRest {
    fn list_messages(
        &mut self,
        channel: Snowflake,
        after: Option<Snowflake>,
        limit: u8,
    ) -> Result<Vec<DiscordMessage>, RestError> {
        self.list_calls += 1;
        self.call_log.push(format!("list-messages {channel}"));
        if let Some(error) = self.failure() {
            return Err(error);
        }
        let mut messages: Vec<DiscordMessage> =
            self.channels.get(&channel).cloned().unwrap_or_default();
        messages.sort_by_key(|message| message.id);
        let limit = usize::from(limit.clamp(1, 100));
        Ok(match after {
            Some(after) => messages
                .into_iter()
                .filter(|message| message.id > after)
                .take(limit)
                .collect(),
            None => {
                let skip = messages.len().saturating_sub(limit);
                messages.into_iter().skip(skip).collect()
            }
        })
    }

    fn create_message(
        &mut self,
        channel: Snowflake,
        content: &str,
        reply_to: Option<Snowflake>,
        nonce: &str,
    ) -> Result<Snowflake, RestError> {
        self.call_log.push(format!("create-message {channel}"));
        if let Some(error) = self.fail_create_message.pop_front() {
            self.calls += 1;
            return Err(error);
        }
        if let Some(error) = self.failure() {
            return Err(error);
        }
        self.next_id += 1;
        self.posts.push(FakePost {
            channel,
            content: content.to_owned(),
            reply_to,
            nonce: nonce.to_owned(),
        });
        Ok(Snowflake::from_u64(1_000_000 + self.next_id))
    }

    fn add_reaction(
        &mut self,
        channel: Snowflake,
        message: Snowflake,
        emoji: &str,
    ) -> Result<(), RestError> {
        self.call_log
            .push(format!("add-reaction {channel}/{message}"));
        if let Some(error) = self.failure() {
            return Err(error);
        }
        self.reactions.push((channel, message, emoji.to_owned()));
        if let Some(listed) = self
            .channels
            .get_mut(&channel)
            .and_then(|messages| messages.iter_mut().find(|listed| listed.id == message))
        {
            if !listed.own_reactions.iter().any(|own| own == emoji) {
                listed.own_reactions.push(emoji.to_owned());
            }
        }
        Ok(())
    }

    fn set_timeout(&mut self, seconds: u32) {
        self.timeouts.push(seconds);
    }

    fn get_message(
        &mut self,
        channel: Snowflake,
        message: Snowflake,
    ) -> Result<DiscordMessage, RestError> {
        self.call_log
            .push(format!("get-message {channel}/{message}"));
        if let Some(error) = self.fail_get.pop_front() {
            self.calls += 1;
            return Err(error);
        }
        if let Some(error) = self.failure() {
            return Err(error);
        }
        self.channels
            .get(&channel)
            .and_then(|messages| messages.iter().find(|listed| listed.id == message))
            .cloned()
            .ok_or_else(|| {
                RestError::from_status(404, "{\"message\": \"Unknown Message\", \"code\": 10008}")
            })
    }

    fn get_channel(&mut self, channel: Snowflake) -> Result<DiscordChannel, RestError> {
        self.call_log.push(format!("get-channel {channel}"));
        if let Some(error) = self.failure() {
            return Err(error);
        }
        self.channel_info.get(&channel).cloned().ok_or_else(|| {
            RestError::from_status(404, "{\"message\": \"Unknown Channel\", \"code\": 10003}")
        })
    }

    fn create_thread_from_message(
        &mut self,
        channel: Snowflake,
        message: Snowflake,
        name: &str,
    ) -> Result<DiscordChannel, RestError> {
        self.call_log
            .push(format!("create-thread {channel}/{message}"));
        if let Some(error) = self.fail_create_thread.pop_front() {
            self.calls += 1;
            if error.discord_code == Some(THREAD_ALREADY_EXISTS) {
                self.add_thread(message, channel);
            }
            return Err(error);
        }
        if let Some(error) = self.failure() {
            return Err(error);
        }
        if self
            .channel_info
            .get(&message)
            .is_some_and(DiscordChannel::is_thread)
        {
            return Err(RestError::from_status(
                400,
                "{\"message\": \"A thread has already been created for this message\", \"code\": 160004}",
            ));
        }
        self.add_thread(message, channel);
        let info = self
            .channel_info
            .get_mut(&message)
            .expect("thread just opened");
        info.name = Some(name.to_owned());
        Ok(info.clone())
    }

    fn list_active_threads(&mut self, guild: Snowflake) -> Result<Vec<DiscordChannel>, RestError> {
        self.call_log.push(format!("list-active-threads {guild}"));
        if let Some(error) = self.failure() {
            return Err(error);
        }
        Ok(self
            .channel_info
            .values()
            .filter(|info| info.is_thread() && !info.archived && info.guild_id == Some(guild))
            .cloned()
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_rest_message_and_ignores_the_mentions_array() {
        let value = json!({
            "id": "1300000000000000002",
            "channel_id": "1566504459499217097",
            "author": {"id": "111222333444555666", "username": "owner"},
            "type": 19,
            "content": "thanks",
            "timestamp": "2026-11-15T16:45:00.123000+00:00",
            "mentions": [{"id": "1545796614826889226", "bot": true}],
            "message_reference": {"message_id": "1300000000000000001"}
        });
        let message = parse_message(&value).expect("parses");
        assert_eq!(message.id, Snowflake::from_u64(1_300_000_000_000_000_002));
        assert!(!message.author_is_bot);
        assert!(message.author_is_human());
        assert_eq!(
            message.reply_to,
            Some(Snowflake::from_u64(1_300_000_000_000_000_001))
        );
        assert_eq!(message.content, "thanks");
    }

    #[test]
    fn parses_a_native_thread_and_discords_own_error_code() {
        let thread = parse_channel(&json!({
            "id": "1300000000000000001", "type": 11, "name": "rebase the lane",
            "guild_id": "1400000000000000900", "parent_id": "1566504459499217097",
            "last_message_id": "1300000000000000009",
            "thread_metadata": {"archived": false}
        }))
        .expect("parses");
        assert!(thread.is_thread() && !thread.archived);
        assert_eq!(thread.parent_id, Snowflake::parse("1566504459499217097"));
        assert_eq!(
            thread.last_message_id,
            Snowflake::parse("1300000000000000009")
        );
        let dm =
            parse_channel(&json!({"id": "7", "type": 1, "last_message_id": null})).expect("parses");
        assert!(!dm.is_thread() && dm.guild_id.is_none() && dm.last_message_id.is_none());
        assert!(parse_channel(&json!({"id": "7", "type": 11, "parent_id": "x"})).is_err());
        // The status alone cannot tell a missing thread or a creation race from any
        // other 404 or 400; Discord's code can.
        assert_eq!(
            RestError::from_status(404, r#"{"message": "Unknown Channel", "code": 10003}"#)
                .discord_code,
            Some(UNKNOWN_CHANNEL)
        );
        assert_eq!(
            RestError::from_status(400, r#"{"code": 160004}"#).discord_code,
            Some(THREAD_ALREADY_EXISTS)
        );
        assert_eq!(RestError::from_status(502, "").discord_code, None);
    }

    #[test]
    fn token_debug_is_redacted_and_config_quotes_body() {
        let token = Token::new("abc.DEF.ghi".to_owned()).expect("token");
        assert_eq!(format!("{token:?}"), "Token(<redacted>)");
        let transport = CurlTransport::new(
            PathBuf::from("/usr/bin/curl"),
            DEFAULT_API_BASE.to_owned(),
            token,
            10,
        )
        .expect("transport");
        assert!(!format!("{transport:?}").contains("abc.DEF.ghi"));
        let body = create_message_body("say \"hi\"\nnow", None, "n1");
        let config = transport.config_text("POST", "/channels/1/messages", Some(&body));
        assert!(config.contains("header = \"Authorization: Bot abc.DEF.ghi\"\n"));
        // The JSON body's quotes and the escaped newline survive curl's quoting. Key order
        // isn't part of that: this crate doesn't ask serde_json to preserve it, so it sorts
        // the keys alone and keeps insertion order in any build where another crate turns
        // `preserve_order` on (the MSRV shard carries agent-teams, which does). Decoding
        // the quoted value and comparing the JSON says more than naming the first key.
        let quoted = config
            .lines()
            .find_map(|line| line.strip_prefix("data-binary = \""))
            .and_then(|line| line.strip_suffix('"'))
            .expect("a quoted data-binary line");
        let mut decoded = String::with_capacity(quoted.len());
        let mut chars = quoted.chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                decoded.push(c);
                continue;
            }
            decoded.push(match chars.next().expect("an escape") {
                '\\' => '\\',
                '"' => '"',
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                other => panic!("curl_quote wrote an unknown escape \\{other}"),
            });
        }
        assert_eq!(
            serde_json::from_str::<Value>(&decoded).expect("the body is JSON"),
            json!({
                "content": "say \"hi\"\nnow",
                "nonce": "n1",
                "enforce_nonce": true,
                "allowed_mentions": {"parse": [], "replied_user": false},
            }),
            "{config}"
        );
        assert!(config.contains(r#"say \\\"hi\\\"\\nnow"#), "{config}");
        assert_eq!(config.lines().count(), 6);
    }

    #[test]
    fn tokens_refuse_config_breaking_characters() {
        for bad in ["", "a b", "a\"b", "a\\b", "a\nb"] {
            assert!(Token::new(bad.to_owned()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn dotenv_reads_the_named_key_without_echoing_it() {
        let dir = std::env::temp_dir().join(format!("discord-dotenv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join(".env");
        std::fs::write(&path, "OTHER=x\nDISCORD_BOT_TOKEN=\"tok.en\"\n").expect("write");
        let token = Token::from_dotenv(&path, "DISCORD_BOT_TOKEN").expect("token");
        assert_eq!(token.0, "tok.en");
        let missing = Token::from_dotenv(&path, "NOPE").expect_err("missing");
        assert!(!missing.contains("tok.en"));
        std::fs::remove_file(&path).expect("cleanup file");
        std::fs::remove_dir(&dir).expect("cleanup dir");
    }

    #[test]
    fn replies_never_ping() {
        let body = create_message_body(
            "x",
            Some(Snowflake::from_u64(5)),
            "0123456789012345678901234567",
        );
        assert_eq!(body["allowed_mentions"]["parse"], json!([]));
        assert_eq!(body["allowed_mentions"]["replied_user"], json!(false));
        assert_eq!(body["message_reference"]["message_id"], json!("5"));
        assert_eq!(body["nonce"].as_str().map(str::len), Some(MAX_NONCE_CHARS));
    }

    #[test]
    fn webhooks_system_users_and_notices_are_not_human() {
        let base = json!({
            "id": "2", "channel_id": "1", "type": 0, "content": "x",
            "timestamp": "2026-11-15T16:45:00+00:00",
            "author": {"id": "3", "username": "someone"}
        });
        assert!(parse_message(&base).expect("parses").author_is_human());
        let mut webhook = base.clone();
        webhook["webhook_id"] = json!("9");
        let mut system = base.clone();
        system["author"]["system"] = json!(true);
        let mut reacted = base.clone();
        reacted["reactions"] = json!([
            {"emoji": {"name": "👀", "id": null}, "me": true, "count": 2},
            {"emoji": {"name": "party", "id": "77"}, "me": true, "count": 1},
            {"emoji": {"name": "✅", "id": null}, "me": false, "count": 1}
        ]);
        assert_eq!(
            parse_message(&reacted).expect("parses").own_reactions,
            ["👀", "party", "party:77"],
            "only this bot's own reactions"
        );
        let mut bot = base.clone();
        bot["author"]["bot"] = json!(true);
        let mut notice = base.clone();
        notice["type"] = json!(7);
        for other in [webhook, system, bot, notice] {
            assert!(
                !parse_message(&other).expect("parses").author_is_human(),
                "{other}"
            );
        }
        let mut untyped = base;
        untyped.as_object_mut().expect("object").remove("type");
        assert!(
            parse_message(&untyped).is_err(),
            "a message with no type is refused"
        );
    }

    #[test]
    fn an_unparsable_listed_message_becomes_a_skippable_placeholder() {
        let bad = json!({"id": "7", "channel_id": "1", "content": "no author or type"});
        let placeholder = parse_listed_message(&bad).expect("placeholder");
        assert_eq!(placeholder.id, Snowflake::from_u64(7));
        assert!(!placeholder.is_user_message());
        assert!(!placeholder.author_is_human());
        assert_eq!(parse_listed_message(&json!({"content": "no id"})), None);
    }

    #[test]
    fn curl_trailer_carries_status_and_rate_headers() {
        let (body, status, headers) = parse_curl_output("[]\n200|0|1.250|");
        assert_eq!((body, status), ("[]", 200));
        assert_eq!(headers.remaining, Some(0));
        assert_eq!(
            headers.hold(status, body),
            Some(Duration::from_millis(1250)),
            "an emptied bucket holds until it resets"
        );
        let (body, status, headers) = parse_curl_output("[]\n200|4|1.250|");
        assert_eq!(headers.hold(status, body), None, "calls remain");
        let limited = "{\"message\": \"You are being rate limited.\", \"retry_after\": 0.75, \"global\": false}";
        let output = format!("{limited}\n429|0|0.5|1");
        let (body, status, headers) = parse_curl_output(&output);
        assert_eq!(status, 429);
        assert_eq!(
            headers.hold(status, body),
            Some(Duration::from_millis(750)),
            "the body's fractional retry_after wins over the whole-second header"
        );
        let (body, status, headers) = parse_curl_output("not json\n429|||2");
        assert_eq!(headers.hold(status, body), Some(Duration::from_secs(2)));
        let error = RestError::from_status(429, limited);
        assert_eq!(error.retry_after, Some(Duration::from_millis(750)));
        assert_eq!(error.applied, Applied::NotApplied);
        // An old curl that prints no trailer fields still yields the status.
        let (_, status, headers) = parse_curl_output("{}\n204");
        assert_eq!((status, headers), (204, RateHeaders::default()));
        assert_eq!(
            retry_after_from_body("{\"retry_after\": 1e12}"),
            Some(MAX_RETRY_AFTER)
        );
    }

    #[test]
    fn a_held_transport_refuses_without_running_curl() {
        let token = Token::new("abc".to_owned()).expect("token");
        let mut transport = CurlTransport::new(
            PathBuf::from("/nonexistent/curl"),
            DEFAULT_API_BASE.to_owned(),
            token,
            10,
        )
        .expect("transport");
        transport.hold_until = Some(Instant::now() + Duration::from_secs(30));
        let error = transport
            .list_messages(Snowflake::from_u64(1), None, 1)
            .expect_err("held");
        assert_eq!(
            error.code, "rate_limited",
            "not curl_unavailable: curl never ran"
        );
        assert!(error
            .retry_after
            .is_some_and(|wait| wait > Duration::from_secs(25)));
    }

    #[test]
    fn status_classification() {
        assert!(RestError::from_status(429, "").retryable);
        assert_eq!(RestError::from_status(403, "").applied, Applied::NotApplied);
        assert_eq!(RestError::from_status(502, "").applied, Applied::Unknown);
        assert_eq!(percent_encode("✅"), "%E2%9C%85");
    }
}
