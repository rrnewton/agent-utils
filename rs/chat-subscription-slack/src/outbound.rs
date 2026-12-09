//! The bridge's one-shot `outbound_command` helper.
//!
//! Each run reads one request line and writes one response line, in the bridge's v1 outbound
//! contract:
//!
//! ```json
//! {"version":1,"id":"<uuid>","action":"send","channel_id":"C…","thread_id":"C…/threads/<ts>","text":"…"}
//! {"version":1,"id":"<uuid>","action":"update","channel_id":"C…","message_id":"C…/messages/<ts>","text":"…"}
//! {"version":1,"id":"<uuid>","action":"delete","channel_id":"C…","message_id":"C…/messages/<ts>"}
//! {"version":1,"id":"<uuid>","action":"ensure_reaction","channel_id":"C…","message_id":"C…/messages/<ts>","emoji":"🤖"}
//! {"version":1,"id":"<uuid>","action":"ensure_rejection","channel_id":"C…","message_id":"C…/messages/<ts>","sender_id":"U…","emoji":"❌"}
//! {"version":1,"id":"<uuid>","action":"resolve_sender","channel_id":"C…","query":"<unixname|email|ID>"}
//! {"version":1,"id":"<uuid>","action":"list_members","channel_id":"C…"}
//! ```
//!
//! A send may also carry `"slack_format"` (`markdown` or `converted`) and `"metadata"`, Slack
//! message metadata `{"event_type":"…","event_payload":{…}}` that every post of the send carries
//! (#832 chat-trace-format-tagging). A helper older than either key refuses the request as
//! `request_invalid`.
//!
//! A success names the posted message (`C…/messages/<ts>`) or reaction
//! (`C…/messages/<ts>/reactions/<name>`), or returns `sender_id` / `sender_ids` for a read-only
//! directory request. Membership is always enumerated explicitly, never as a wildcard. A failure
//! carries a lowercase code, a bounded detail,
//! whether the operation is proven `not_applied` or `unknown`, and whether retrying the same
//! UUID may succeed.
//!
//! `ensure_rejection` first reads the exact sender's account and requires `is_bot=false` before
//! adding a reaction. Missing, ambiguous or bot account data is refused as `author_not_human`;
//! annotations on a message do not prove that its author is human. The lookup and write share
//! one deadline. Every actual write verifies the account anew; a completed operation replays
//! its saved receipt without another account lookup or Slack write.
//!
//! # Bot identity only
//!
//! Every write acts as the configured Slack app (`--app-id=A…`). Without an app id the helper
//! refuses every request as not applied and contacts nothing. By default the client holds a
//! person's credentials and each write passes `--as=<app id>`; with `--client-identity=crewmate`
//! the client runs as the app's Crewmate, which acts through its recorded app and refuses `--as`,
//! so no write passes it. `--cli-arg=ARG` (repeatable) goes before the subcommand on every client
//! run, such as the client's flag that selects the Crewmate, so no wrapper script is needed.
//!
//! # Idempotency
//!
//! Slack has no idempotency key for posts, so the helper keeps a ledger directory with one small
//! file per operation UUID. Before a post it records an intent; after Slack returns the message
//! `ts` it records the result. A retry of a finished UUID returns the recorded message without
//! posting. A retry after an uncertain outcome first lists the target thread for a message from
//! this app, created after the intent, whose text matches; if one is found it is adopted. If none
//! is found (or the listing fails), the helper reports the outcome as still unknown until
//! `--uncertain-repost-after-seconds` (default 120) have passed since the intent, and then posts
//! again. A duplicate is therefore possible only when Slack accepted a post whose response was
//! lost and the listing still does not show it after that window.
//!
//! Rejections have a separate, locked journal under the same ledger directory. It binds each
//! UUID to its app, channel, message, sender and first normalized reaction before a possible
//! write, and keeps that binding indefinitely. Changed reaction settings never change a
//! pending or completed operation's original marker. Retain this journal with the bridge.
//!
//! A body longer than `--max-chunk-bytes` (default 11,000; Slack accepts at most 12,000) is
//! posted as several consecutive messages in the same thread, split at line breaks where
//! possible. The receipt names the first message.
//!
//! # Warm worker
//!
//! With `--warm-socket=PATH`, the helper posts thread replies through a spare client that a
//! long-lived warm worker (the same executable with `--role=warm-worker`) started ahead of time,
//! and asks that worker to start one before each reaction; see [`crate::warm`]. The ledger and
//! everything above apply unchanged: the worker only replaces the client run of one post.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::cli::{CliOptions, CliTransport, ClientIdentity, TailOptions};
use crate::diag::Diagnostics;
use crate::ids::{self, AppId};
use crate::transport::{
    bounded, ListQuery, Outcome, PostMessage, SlackTransport, TextFormat, TransportError,
    UpdateMessage, WebApiTransport,
};

mod rejections;

/// Parse the switchable Slack outbound format (`markdown` or `converted`).
#[must_use]
pub fn parse_slack_format(value: &str) -> Option<TextFormat> {
    match value {
        "markdown" => Some(TextFormat::Markdown),
        "converted" => Some(TextFormat::Converted),
        _ => None,
    }
}

/// Largest request line accepted.
pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const LEDGER_VERSION: u64 = 1;
const MAX_LEDGER_BYTES: u64 = 64 * 1024;
const SLACK_MAX_BODY_BYTES: usize = 12_000;

/// What this run of the executable does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The bridge's one-shot outbound helper: one request line in, one response line out.
    Helper,
    /// The long-lived warm worker that holds spare clients: see [`crate::warm`].
    WarmWorker,
}

/// Which transport the helper uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelperTransport {
    /// An installed Slack client.
    Cli,
    /// The Slack Web API (not implemented; refuses).
    WebApi,
}

/// Validated helper arguments.
#[derive(Clone, Debug)]
pub struct OutboundConfig {
    /// Selected transport.
    pub transport: HelperTransport,
    /// Client path for the CLI transport.
    pub cli: Option<PathBuf>,
    /// Arguments placed before the subcommand on every client run.
    pub cli_arguments: Vec<String>,
    /// Who the client acts as when it writes.
    pub client_identity: ClientIdentity,
    /// Extra non-secret client environment.
    pub cli_environment: Vec<(String, String)>,
    /// The posting app; `None` refuses every request.
    pub app_id: Option<AppId>,
    /// Conversations the helper may write to.
    pub channels: Vec<String>,
    /// Operation ledger directory.
    pub ledger: Option<PathBuf>,
    /// Body format.
    pub format: TextFormat,
    /// Author IDs that identify this app's own posts during reconciliation.
    pub bot_user_ids: Vec<String>,
    /// How long an uncertain post stays unresolved before it is posted again.
    pub uncertain_repost_after: Duration,
    /// Deadline of one client invocation.
    pub timeout: Duration,
    /// Largest single message body.
    pub max_chunk_bytes: usize,
    /// Diagnostics file.
    pub diagnostics_log: Option<PathBuf>,
    /// What this run does.
    pub role: Role,
    /// The warm worker's socket, when one is used.
    pub warm_socket: Option<PathBuf>,
    /// The most spare clients the warm worker holds at once.
    pub warm_max_spares: usize,
    /// How long the warm worker keeps an unused spare.
    pub warm_ttl: Duration,
}

impl OutboundConfig {
    /// Parse `--name=value` helper arguments.
    ///
    /// # Errors
    ///
    /// Returns a description of the first invalid or unknown argument. A missing app id is not
    /// an argument error: it is reported on each request as `app_identity_required`.
    /// Parse helper arguments, with `AGENTCTL_SLACK_FORMAT` (when set) as an
    /// override of any `--format`/`--slack-format` argument.
    ///
    /// # Errors
    ///
    /// Returns a description of the first invalid or unknown argument or of an
    /// invalid environment override.
    pub fn parse_with_environment(
        arguments: &[String],
        slack_format_env: Option<&str>,
    ) -> Result<Self, String> {
        let mut config = Self::parse(arguments)?;
        if let Some(value) = slack_format_env {
            config.format = parse_slack_format(value)
                .ok_or_else(|| "AGENTCTL_SLACK_FORMAT must be markdown or converted".to_owned())?;
        }
        Ok(config)
    }

    /// Parse `--name=value` helper arguments.
    ///
    /// # Errors
    ///
    /// Returns a description of the first invalid or unknown argument. A missing app id is not
    /// an argument error: it is reported on each request as `app_identity_required`.
    pub fn parse(arguments: &[String]) -> Result<Self, String> {
        let mut config = Self {
            transport: HelperTransport::Cli,
            cli: None,
            cli_arguments: Vec::new(),
            client_identity: ClientIdentity::User,
            cli_environment: Vec::new(),
            app_id: None,
            channels: Vec::new(),
            ledger: None,
            format: TextFormat::Markdown,
            bot_user_ids: Vec::new(),
            uncertain_repost_after: Duration::from_secs(120),
            timeout: Duration::from_millis(25_000),
            max_chunk_bytes: 11_000,
            diagnostics_log: None,
            role: Role::Helper,
            warm_socket: None,
            warm_max_spares: 2,
            warm_ttl: Duration::from_secs(300),
        };
        for argument in arguments {
            let (name, value) = argument
                .split_once('=')
                .ok_or_else(|| format!("argument {argument:?} is not --name=value"))?;
            match name {
                "--transport" => {
                    config.transport = match value {
                        "cli" => HelperTransport::Cli,
                        "web-api" => HelperTransport::WebApi,
                        _ => return Err("--transport must be cli or web-api".to_owned()),
                    };
                }
                "--cli" => {
                    let path = PathBuf::from(value);
                    if !path.is_absolute() {
                        return Err("--cli must be an absolute path".to_owned());
                    }
                    config.cli = Some(path);
                }
                "--cli-arg" => {
                    if value.is_empty() || value.chars().any(char::is_control) {
                        return Err("--cli-arg must be a nonempty single-line argument".to_owned());
                    }
                    if config.cli_arguments.len() >= 16 {
                        return Err("at most 16 --cli-arg arguments are accepted".to_owned());
                    }
                    config.cli_arguments.push(value.to_owned());
                }
                "--client-identity" => {
                    config.client_identity = match value {
                        "user" => ClientIdentity::User,
                        "crewmate" => ClientIdentity::Crewmate,
                        _ => return Err("--client-identity must be user or crewmate".to_owned()),
                    };
                }
                "--cli-env" => {
                    let (key, item) = value
                        .split_once('=')
                        .ok_or_else(|| "--cli-env takes NAME=VALUE".to_owned())?;
                    if key.is_empty()
                        || !key
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                    {
                        return Err("--cli-env name must match [A-Za-z0-9_]+".to_owned());
                    }
                    config
                        .cli_environment
                        .push((key.to_owned(), item.to_owned()));
                }
                "--app-id" => config.app_id = Some(AppId::new(value)?),
                "--channel" => {
                    if !ids::valid_channel_id(value) {
                        return Err(format!(
                            "--channel {value:?} is not a Slack conversation ID"
                        ));
                    }
                    config.channels.push(value.to_owned());
                }
                "--ledger" => {
                    let path = PathBuf::from(value);
                    if !path.is_absolute() {
                        return Err("--ledger must be an absolute path".to_owned());
                    }
                    config.ledger = Some(path);
                }
                "--format" => {
                    config.format = match value {
                        "markdown" => TextFormat::Markdown,
                        "text" => TextFormat::Text,
                        "slack-mrkdwn" => TextFormat::SlackMrkdwn,
                        "converted" => TextFormat::Converted,
                        _ => {
                            return Err(
                                "--format must be markdown, text, slack-mrkdwn or converted"
                                    .to_owned(),
                            )
                        }
                    };
                }
                "--slack-format" => {
                    config.format = parse_slack_format(value)
                        .ok_or_else(|| "--slack-format must be markdown or converted".to_owned())?;
                }
                "--bot-user-id" => {
                    if !ids::valid_author_id(value) {
                        return Err("--bot-user-id must be a Slack U…, W… or B… id".to_owned());
                    }
                    config.bot_user_ids.push(value.to_owned());
                }
                "--uncertain-repost-after-seconds" => {
                    let seconds: u64 = value
                        .parse()
                        .ok()
                        .filter(|seconds| (30..=86_400).contains(seconds))
                        .ok_or_else(|| {
                            "--uncertain-repost-after-seconds must be 30 to 86400".to_owned()
                        })?;
                    config.uncertain_repost_after = Duration::from_secs(seconds);
                }
                "--timeout-ms" => {
                    let millis: u64 = value
                        .parse()
                        .ok()
                        .filter(|millis| (1_000..=29_000).contains(millis))
                        .ok_or_else(|| "--timeout-ms must be 1000 to 29000".to_owned())?;
                    config.timeout = Duration::from_millis(millis);
                }
                "--max-chunk-bytes" => {
                    config.max_chunk_bytes = value
                        .parse()
                        .ok()
                        .filter(|bytes| (1_000..=SLACK_MAX_BODY_BYTES).contains(bytes))
                        .ok_or_else(|| "--max-chunk-bytes must be 1000 to 12000".to_owned())?;
                }
                "--diagnostics-log" => config.diagnostics_log = Some(PathBuf::from(value)),
                "--role" => {
                    config.role = match value {
                        "helper" => Role::Helper,
                        "warm-worker" => Role::WarmWorker,
                        _ => return Err("--role must be helper or warm-worker".to_owned()),
                    };
                }
                "--warm-socket" => {
                    let path = PathBuf::from(value);
                    if !path.is_absolute() {
                        return Err("--warm-socket must be an absolute path".to_owned());
                    }
                    if value.len() > crate::warm::MAX_SOCKET_PATH_BYTES {
                        return Err(format!(
                            "--warm-socket must be at most {} bytes",
                            crate::warm::MAX_SOCKET_PATH_BYTES
                        ));
                    }
                    config.warm_socket = Some(path);
                }
                "--warm-max-spares" => {
                    config.warm_max_spares = value
                        .parse()
                        .ok()
                        .filter(|count| (1..=8).contains(count))
                        .ok_or_else(|| "--warm-max-spares must be 1 to 8".to_owned())?;
                }
                "--warm-ttl-seconds" => {
                    let seconds: u64 = value
                        .parse()
                        .ok()
                        .filter(|seconds| (1..=3_600).contains(seconds))
                        .ok_or_else(|| "--warm-ttl-seconds must be 1 to 3600".to_owned())?;
                    config.warm_ttl = Duration::from_secs(seconds);
                }
                _ => return Err(format!("unknown argument {name}")),
            }
        }
        if config.channels.is_empty() {
            return Err("at least one --channel is required".to_owned());
        }
        if config.ledger.is_none() {
            return Err("--ledger is required so uncertain posts can be reconciled".to_owned());
        }
        if config.transport == HelperTransport::Cli && config.cli.is_none() {
            return Err("--cli is required for the cli transport".to_owned());
        }
        if config.role == Role::WarmWorker {
            if config.warm_socket.is_none() {
                return Err("--role=warm-worker requires --warm-socket".to_owned());
            }
            if config.transport != HelperTransport::Cli {
                return Err("--role=warm-worker requires the cli transport".to_owned());
            }
            if config.app_id.is_none() {
                return Err("--role=warm-worker requires --app-id".to_owned());
            }
        }
        Ok(config)
    }

    fn cli_transport(&self) -> Result<CliTransport, String> {
        CliTransport::new(CliOptions {
            program: self.cli.clone().ok_or("--cli is required")?,
            prefix_arguments: self.cli_arguments.clone(),
            identity: self.client_identity,
            environment: self.cli_environment.clone(),
            timeout: self.timeout,
            tail: TailOptions::default(),
            diagnostics_log: self.diagnostics_log.clone(),
        })
    }

    /// Run the warm worker these arguments describe until it fails.
    ///
    /// # Errors
    ///
    /// Returns a description when the arguments are not a warm worker's or its socket cannot be
    /// served.
    pub fn serve_warm(&self) -> Result<(), String> {
        let (Role::WarmWorker, Some(socket), Some(app_id), Some(cli)) = (
            self.role,
            self.warm_socket.clone(),
            self.app_id.clone(),
            self.cli.clone(),
        ) else {
            return Err("these arguments do not describe a warm worker".to_owned());
        };
        crate::warm::serve(
            self.cli_transport()?,
            cli,
            app_id,
            self.format.wire_format(),
            self.channels.clone(),
            self.timeout,
            crate::warm::WarmSettings {
                socket,
                max_spares: self.warm_max_spares,
                ttl: self.warm_ttl,
            },
            Diagnostics::new(self.diagnostics_log.clone(), "slack-warm"),
        )
    }

    /// Build the selected transport.
    ///
    /// # Errors
    ///
    /// Returns a description when the CLI transport cannot be configured.
    pub fn transport(&self) -> Result<Box<dyn SlackTransport>, String> {
        match self.transport {
            HelperTransport::WebApi => Ok(Box::new(WebApiTransport)),
            HelperTransport::Cli => {
                let inner = Box::new(self.cli_transport()?) as Box<dyn SlackTransport>;
                match (&self.warm_socket, &self.app_id, &self.cli) {
                    (Some(socket), Some(app_id), Some(cli)) => {
                        Ok(Box::new(crate::warm::WarmTransport::new(
                            inner,
                            crate::warm::WarmClient::new(
                                socket.clone(),
                                cli.clone(),
                                app_id.clone(),
                                self.format.wire_format(),
                                self.timeout,
                                Diagnostics::new(self.diagnostics_log.clone(), "slack-outbound"),
                            )
                            .with_client(self.client_identity, self.cli_arguments.clone()),
                        )))
                    }
                    _ => Ok(inner),
                }
            }
        }
    }
}

/// A failure response before or instead of contacting Slack.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Refusal {
    code: String,
    detail: String,
    outcome: Outcome,
    retryable: bool,
}

impl Refusal {
    fn not_applied(code: &str, detail: impl Into<String>, retryable: bool) -> Self {
        Self {
            code: code.to_owned(),
            detail: bounded(&detail.into()),
            outcome: Outcome::NotApplied,
            retryable,
        }
    }

    fn unknown(code: &str, detail: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            detail: bounded(&detail.into()),
            outcome: Outcome::Unknown,
            retryable: true,
        }
    }
}

impl From<TransportError> for Refusal {
    fn from(error: TransportError) -> Self {
        Self {
            code: error.code,
            detail: error.detail,
            outcome: error.outcome,
            retryable: error.retryable,
        }
    }
}

fn failure_line(id: Value, action: Value, refusal: &Refusal) -> Vec<u8> {
    let outcome = match refusal.outcome {
        Outcome::NotApplied => "not_applied",
        Outcome::Unknown => "unknown",
    };
    line(&json!({
        "version": 1,
        "id": id,
        "action": action,
        "ok": false,
        "error": {
            "code": crate::transport::slug(&refusal.code),
            "detail": bounded(&refusal.detail),
            "outcome": outcome,
            "retryable": refusal.retryable,
        }
    }))
}

fn line(value: &Value) -> Vec<u8> {
    let mut encoded = serde_json::to_vec(value).unwrap_or_default();
    encoded.push(b'\n');
    encoded
}

/// A lowercase RFC 4122 version-4 UUID, as the bridge issues.
#[must_use]
pub fn valid_operation_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            14 => byte == b'4',
            19 => matches!(byte, b'8' | b'9' | b'a' | b'b'),
            _ => byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase(),
        })
}

enum Request {
    Send {
        channel_id: String,
        thread_ts: Option<String>,
        text: String,
        slack_format: Option<TextFormat>,
        /// The bridge's `long_markdown_route` switch (#1712).
        long_markdown_route: bool,
        /// Message metadata, compact JSON (#832 chat-trace-format-tagging).
        metadata: Option<String>,
    },
    Reaction {
        channel_id: String,
        message_ts: String,
        emoji: String,
    },
    Rejection {
        channel_id: String,
        message_ts: String,
        sender_id: String,
        emoji: String,
    },
    Update {
        channel_id: String,
        message_ts: String,
        text: String,
        slack_format: Option<TextFormat>,
    },
    Delete {
        channel_id: String,
        message_ts: String,
    },
    ResolveSender {
        channel_id: String,
        query: String,
    },
    ListMembers {
        channel_id: String,
    },
}

/// The keys a send request may carry beyond the required ones.
const SEND_OPTIONAL: [&str; 3] = ["slack_format", "metadata", "long_markdown_route"];

/// The most bytes of compact metadata JSON a send accepts.
pub const MAX_METADATA_BYTES: usize = 4_096;

/// Check a send's `metadata`, Slack's message metadata: exactly `event_type`, a name of
/// lowercase letters, digits, `_` and `.` up to 255 characters, and `event_payload`, an object;
/// at most [`MAX_METADATA_BYTES`] as compact JSON. Returns that compact JSON.
fn validate_metadata(value: &Value) -> Result<String, String> {
    let Value::Object(metadata) = value else {
        return Err("metadata must be an object".to_owned());
    };
    if !exact_keys(metadata, &["event_type", "event_payload"]) {
        return Err("metadata has exactly event_type and event_payload".to_owned());
    }
    let valid_type = metadata["event_type"].as_str().is_some_and(|name| {
        !name.is_empty()
            && name.len() <= 255
            && name.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.')
            })
    });
    if !valid_type {
        return Err(
            "metadata event_type must be 1 to 255 lowercase letters, digits, _ or .".to_owned(),
        );
    }
    if !metadata["event_payload"].is_object() {
        return Err("metadata event_payload must be an object".to_owned());
    }
    let compact = value.to_string();
    if compact.len() > MAX_METADATA_BYTES {
        return Err(format!("metadata is over {MAX_METADATA_BYTES} bytes"));
    }
    Ok(compact)
}

fn exact_keys(object: &Map<String, Value>, keys: &[&str]) -> bool {
    object.len() == keys.len() && keys.iter().all(|key| object.contains_key(*key))
}

fn parse_request(object: &Map<String, Value>, action: &str) -> Result<Request, Refusal> {
    let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_owned);
    let invalid = |detail: &str| Refusal::not_applied("request_invalid", detail, false);
    match action {
        "send" => {
            let required = ["version", "id", "action", "channel_id", "thread_id", "text"];
            if !required.iter().all(|key| object.contains_key(*key))
                || !object
                    .keys()
                    .all(|key| required.contains(&key.as_str()) || SEND_OPTIONAL.contains(&key.as_str()))
            {
                return Err(invalid("a send request has exactly version, id, action, channel_id, thread_id and text, plus an optional slack_format and metadata"));
            }
            let metadata = match object.get("metadata") {
                None => None,
                Some(value) => Some(validate_metadata(value).map_err(|detail| invalid(&detail))?),
            };
            let slack_format = match object.get("slack_format") {
                None => None,
                Some(Value::String(value)) => Some(parse_slack_format(value).ok_or_else(|| {
                    invalid("slack_format must be markdown or converted")
                })?),
                Some(_) => return Err(invalid("slack_format must be a string")),
            };
            let channel_id =
                text("channel_id").ok_or_else(|| invalid("channel_id must be a string"))?;
            let thread_ts = match object.get("thread_id") {
                Some(Value::Null) => None,
                Some(Value::String(thread)) => {
                    let (channel, ts) = ids::parse_resource(thread, "threads")
                        .ok_or_else(|| invalid("thread_id is not <channel>/threads/<ts>"))?;
                    if channel != channel_id {
                        return Err(invalid("thread_id belongs to another channel"));
                    }
                    Some(ts.to_owned())
                }
                _ => return Err(invalid("thread_id must be a string or null")),
            };
            let long_markdown_route = match object.get("long_markdown_route") {
                None => false,
                Some(Value::Bool(route)) => *route,
                Some(_) => return Err(invalid("long_markdown_route must be a boolean")),
            };
            let body = text("text").ok_or_else(|| invalid("text must be a string"))?;
            if body.trim().is_empty() {
                return Err(invalid("text is empty"));
            }
            Ok(Request::Send {
                channel_id,
                thread_ts,
                text: body,
                slack_format,
                long_markdown_route,
                metadata,
            })
        }
        "update" => {
            let required = ["version", "id", "action", "channel_id", "message_id", "text"];
            if !required.iter().all(|key| object.contains_key(*key))
                || !object
                    .keys()
                    .all(|key| required.contains(&key.as_str()) || key == "slack_format")
            {
                return Err(invalid("an update request has exactly version, id, action, channel_id, message_id and text, plus an optional slack_format"));
            }
            let slack_format = match object.get("slack_format") {
                None => None,
                Some(Value::String(value)) => Some(parse_slack_format(value).ok_or_else(|| {
                    invalid("slack_format must be markdown or converted")
                })?),
                Some(_) => return Err(invalid("slack_format must be a string")),
            };
            let channel_id =
                text("channel_id").ok_or_else(|| invalid("channel_id must be a string"))?;
            let message =
                text("message_id").ok_or_else(|| invalid("message_id must be a string"))?;
            let (channel, ts) = ids::parse_resource(&message, "messages")
                .ok_or_else(|| invalid("message_id is not <channel>/messages/<ts>"))?;
            if channel != channel_id {
                return Err(invalid("message_id belongs to another channel"));
            }
            let body = text("text").ok_or_else(|| invalid("text must be a string"))?;
            if body.trim().is_empty() {
                return Err(invalid("text is empty"));
            }
            Ok(Request::Update {
                channel_id,
                message_ts: ts.to_owned(),
                text: body,
                slack_format,
            })
        }
        "delete" => {
            if !exact_keys(
                object,
                &["version", "id", "action", "channel_id", "message_id"],
            ) {
                return Err(invalid("a delete request has exactly version, id, action, channel_id and message_id"));
            }
            let channel_id =
                text("channel_id").ok_or_else(|| invalid("channel_id must be a string"))?;
            let message =
                text("message_id").ok_or_else(|| invalid("message_id must be a string"))?;
            let (channel, ts) = ids::parse_resource(&message, "messages")
                .ok_or_else(|| invalid("message_id is not <channel>/messages/<ts>"))?;
            if channel != channel_id {
                return Err(invalid("message_id belongs to another channel"));
            }
            Ok(Request::Delete {
                channel_id,
                message_ts: ts.to_owned(),
            })
        }
        "ensure_reaction" => {
            if !exact_keys(
                object,
                &[
                    "version",
                    "id",
                    "action",
                    "channel_id",
                    "message_id",
                    "emoji",
                ],
            ) {
                return Err(invalid("a reaction request has exactly version, id, action, channel_id, message_id and emoji"));
            }
            let channel_id =
                text("channel_id").ok_or_else(|| invalid("channel_id must be a string"))?;
            let message =
                text("message_id").ok_or_else(|| invalid("message_id must be a string"))?;
            let (channel, ts) = ids::parse_resource(&message, "messages")
                .ok_or_else(|| invalid("message_id is not <channel>/messages/<ts>"))?;
            if channel != channel_id {
                return Err(invalid("message_id belongs to another channel"));
            }
            Ok(Request::Reaction {
                channel_id,
                message_ts: ts.to_owned(),
                emoji: text("emoji").ok_or_else(|| invalid("emoji must be a string"))?,
            })
        }
        "ensure_rejection" => {
            if !exact_keys(
                object,
                &[
                    "version",
                    "id",
                    "action",
                    "channel_id",
                    "message_id",
                    "sender_id",
                    "emoji",
                ],
            ) {
                return Err(invalid("a rejection request has exactly version, id, action, channel_id, message_id, sender_id and emoji"));
            }
            let channel_id =
                text("channel_id").ok_or_else(|| invalid("channel_id must be a string"))?;
            let message =
                text("message_id").ok_or_else(|| invalid("message_id must be a string"))?;
            let (channel, ts) = ids::parse_resource(&message, "messages")
                .ok_or_else(|| invalid("message_id is not <channel>/messages/<ts>"))?;
            if channel != channel_id {
                return Err(invalid("message_id belongs to another channel"));
            }
            let sender_id =
                text("sender_id").ok_or_else(|| invalid("sender_id must be a string"))?;
            if !ids::valid_user_id(&sender_id) {
                return Err(invalid("sender_id must be a Slack user ID"));
            }
            Ok(Request::Rejection {
                channel_id,
                message_ts: ts.to_owned(),
                sender_id,
                emoji: text("emoji").ok_or_else(|| invalid("emoji must be a string"))?,
            })
        }
        "resolve_sender" => {
            if !exact_keys(object, &["version", "id", "action", "channel_id", "query"]) {
                return Err(invalid(
                    "a sender lookup has exactly version, id, action, channel_id and query",
                ));
            }
            let query = text("query").ok_or_else(|| invalid("query must be a string"))?;
            if query.is_empty()
                || query.len() > 320
                || query.chars().any(char::is_whitespace)
                || query.chars().any(char::is_control)
            {
                return Err(invalid("query must be one unixname, email address or Slack user ID, at most 320 bytes without whitespace"));
            }
            Ok(Request::ResolveSender {
                channel_id: text("channel_id")
                    .ok_or_else(|| invalid("channel_id must be a string"))?,
                query,
            })
        }
        "list_members" => {
            if !exact_keys(object, &["version", "id", "action", "channel_id"]) {
                return Err(invalid(
                    "a member listing has exactly version, id, action and channel_id",
                ));
            }
            Ok(Request::ListMembers {
                channel_id: text("channel_id")
                    .ok_or_else(|| invalid("channel_id must be a string"))?,
            })
        }
        _ => Err(invalid(
            "action must be send, update, delete, ensure_reaction, ensure_rejection, resolve_sender or list_members",
        )),
    }
}

/// Handle one request line and return exactly one response line.
///
/// `config` is the parsed helper configuration or the argument error. `transport` is built only
/// for a request that passed every local check, so a refused request never starts the client.
pub fn handle_request(
    input: &[u8],
    config: Result<&OutboundConfig, &str>,
    transport: &mut dyn FnMut() -> Result<Box<dyn SlackTransport>, String>,
    now_millis: &dyn Fn() -> u64,
) -> Vec<u8> {
    let parsed = (input.len() <= MAX_REQUEST_BYTES)
        .then(|| chat_subscription_plugin::decode_strict_json::<Value>(trim_newline(input)).ok())
        .flatten();
    let Some(Value::Object(object)) = parsed else {
        return failure_line(
            Value::Null,
            Value::Null,
            &Refusal::not_applied(
                "request_invalid",
                "the request is not one strict JSON object line",
                false,
            ),
        );
    };
    let id = object
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| valid_operation_uuid(id));
    let action = object
        .get("action")
        .and_then(Value::as_str)
        .filter(|action| {
            matches!(
                *action,
                "send"
                    | "update"
                    | "delete"
                    | "ensure_reaction"
                    | "ensure_rejection"
                    | "resolve_sender"
                    | "list_members"
            )
        });
    let (Some(id), Some(action)) = (id, action) else {
        return failure_line(
            Value::Null,
            Value::Null,
            &Refusal::not_applied(
                "request_invalid",
                "the request lacks a valid UUID id or a known action",
                false,
            ),
        );
    };
    let respond_error = |refusal: &Refusal| failure_line(json!(id), json!(action), refusal);
    if object.get("version").and_then(Value::as_u64) != Some(1) {
        return respond_error(&Refusal::not_applied(
            "request_invalid",
            "only version 1 is supported",
            false,
        ));
    }
    let config = match config {
        Ok(config) => config,
        Err(problem) => {
            return respond_error(&Refusal::not_applied(
                "helper_misconfigured",
                format!("the outbound helper arguments are invalid: {problem}"),
                true,
            ));
        }
    };
    let diagnostics = Diagnostics::new(config.diagnostics_log.clone(), "slack-outbound");
    let Some(app_id) = config.app_id.as_ref() else {
        diagnostics.log(&format!("refused {action} {id}: no --app-id configured"));
        return respond_error(&Refusal::not_applied(
            "app_identity_required",
            "no Slack app id is configured; the helper never posts as a user",
            true,
        ));
    };
    let request = match parse_request(&object, action) {
        Ok(request) => request,
        Err(refusal) => return respond_error(&refusal),
    };
    let channel = match &request {
        Request::Send { channel_id, .. }
        | Request::Update { channel_id, .. }
        | Request::Delete { channel_id, .. }
        | Request::Reaction { channel_id, .. }
        | Request::Rejection { channel_id, .. }
        | Request::ResolveSender { channel_id, .. }
        | Request::ListMembers { channel_id } => channel_id.clone(),
    };
    if !config.channels.contains(&channel) {
        return respond_error(&Refusal::not_applied(
            "channel_not_allowed",
            format!("channel {channel} is not in this helper's --channel list"),
            false,
        ));
    }
    if let Request::Rejection {
        channel_id,
        message_ts,
        sender_id,
        emoji,
    } = &request
    {
        return match rejections::ensure(
            config,
            app_id,
            id,
            channel_id,
            message_ts,
            sender_id,
            emoji,
            transport,
            &diagnostics,
        ) {
            Ok(receipt) => line(&json!({
                "version": 1, "id": id, "action": action, "ok": true, "receipt": receipt,
            })),
            Err(refusal) => respond_error(&refusal),
        };
    }
    let mut transport = match transport() {
        Ok(transport) => transport,
        Err(problem) => {
            return respond_error(&Refusal::not_applied("helper_misconfigured", problem, true));
        }
    };
    let result = match request {
        Request::Send {
            channel_id,
            thread_ts,
            text,
            slack_format,
            long_markdown_route,
            metadata,
        } => send(
            config,
            app_id,
            transport.as_mut(),
            id,
            &channel_id,
            thread_ts.as_deref(),
            &text,
            slack_format,
            long_markdown_route,
            metadata.as_deref(),
            now_millis,
            &diagnostics,
        )
        .map(|message_id| json!({"message_id": message_id})),
        Request::Update {
            channel_id,
            message_ts,
            text,
            slack_format,
        } => {
            // An edit replaces one message, so it is never chunked: a body that would need
            // chunks is refused as not applied, and the caller deletes and reposts instead
            // (#981 chat-bridge-alarm-coalesce).
            let format = slack_format.unwrap_or(config.format);
            let converted;
            let (body, wire_format) = match format {
                TextFormat::Converted => {
                    converted = crate::mrkdwn::convert_markdown(&text);
                    (converted.as_str(), TextFormat::SlackMrkdwn)
                }
                other => (text.as_str(), other),
            };
            if body.len() > config.max_chunk_bytes.min(SLACK_MAX_BODY_BYTES) {
                Err(Refusal::not_applied(
                    "message_too_long",
                    "the replacement body does not fit in one message; delete and repost instead",
                    false,
                ))
            } else {
                transport
                    .update_message(&UpdateMessage {
                        app_id,
                        channel_id: &channel_id,
                        message_ts: &message_ts,
                        text: body,
                        format: wire_format,
                    })
                    .map(|()| {
                        json!({"message_id": ids::message_resource(&channel_id, &message_ts)})
                    })
                    .map_err(|error| {
                        diagnostics.log(&format!("update {id} failed: {error}"));
                        Refusal::from(error)
                    })
            }
        }
        Request::Delete {
            channel_id,
            message_ts,
        } => transport
            .delete_message(app_id, &channel_id, &message_ts)
            .map(|()| json!({"message_id": ids::message_resource(&channel_id, &message_ts)}))
            .map_err(|error| {
                diagnostics.log(&format!("delete {id} failed: {error}"));
                Refusal::from(error)
            }),
        Request::Reaction {
            channel_id,
            message_ts,
            emoji,
        } => match ids::reaction_name(&emoji) {
            None => Err(Refusal::not_applied(
                "reaction_unsupported",
                "the configured reaction has no Slack shortcode mapping; configure a shortcode",
                false,
            )),
            Some(name) => transport
                .add_reaction(app_id, &channel_id, &message_ts, &name)
                .map(|already_present| {
                    diagnostics.log(&format!("reaction {id}: {name} already_present={already_present}"));
                    json!({
                        "reaction_id": format!("{}/reactions/{name}", ids::message_resource(&channel_id, &message_ts)),
                        "already_present": already_present,
                    })
                })
                .map_err(|error| {
                    diagnostics.log(&format!("reaction {id} failed: {error}"));
                    Refusal::from(error)
                }),
        },
        Request::Rejection { .. } => unreachable!("rejections use the durable guarded path"),
        Request::ResolveSender { query, .. } => transport
            .resolve_sender(app_id, &query)
            .map_err(Refusal::from)
            .and_then(|sender_id| {
                if !ids::valid_user_id(&sender_id) {
                    // The lookup completed but returned no usable
                    // Slack user ID: a definitive no-unique-person
                    // answer, not an unreadable response (#2953).
                    return Err(Refusal::not_applied(
                        "directory_no_unique_person",
                        "the sender lookup did not return a Slack user ID; find the ID in the person's Slack profile and pass it explicitly",
                        false,
                    ));
                }
                Ok(json!({"sender_id": sender_id}))
            }),
        Request::ListMembers { channel_id } => transport
            .list_members(app_id, &channel_id)
            .map_err(Refusal::from)
            .and_then(|mut sender_ids| {
                if sender_ids.iter().any(|sender| !ids::valid_user_id(sender)) {
                    return Err(Refusal::not_applied(
                        "directory_unreadable",
                        "the member listing contained an invalid Slack user ID; no partial listing is returned",
                        false,
                    ));
                }
                sender_ids.sort();
                sender_ids.dedup();
                if sender_ids.len() > chat_subscription::MAX_ALLOWED_SENDERS {
                    return Err(Refusal::not_applied(
                        "member_limit_exceeded",
                        format!("the channel has more than {} members; pass explicit sender IDs instead", chat_subscription::MAX_ALLOWED_SENDERS),
                        false,
                    ));
                }
                Ok(json!({"sender_ids": sender_ids}))
            }),
    };
    match result {
        Ok(receipt) => line(&json!({
            "version": 1,
            "id": id,
            "action": action,
            "ok": true,
            "receipt": receipt,
        })),
        Err(refusal) => respond_error(&refusal),
    }
}

fn trim_newline(input: &[u8]) -> &[u8] {
    let mut end = input.len();
    while end > 0 && matches!(input[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    &input[..end]
}

/// The converted path's chunks, each with its Block Kit blocks where it has
/// them, and the wire format they post under. At or under the vendor's
/// 4,000-byte `--slack-mrkdwn` cap the body posts as locally converted
/// mrkdwn as today. Over it, with `long_markdown_route` on, the ORIGINAL
/// Markdown posts via `--markdown` instead (the vendor refuses a longer
/// `--slack-mrkdwn` body and names that flag; its cap is 12,000 bytes), so
/// a long body is one post up to that cap and splits only above it (#1712).
fn converted_chunks(
    text: &str,
    max_chunk_bytes: usize,
    long_markdown_route: bool,
) -> (Vec<(String, Option<String>)>, TextFormat) {
    if long_markdown_route
        && crate::mrkdwn::convert_markdown(text).len() > crate::mrkdwn::MAX_MRKDWN_BYTES
    {
        return (
            split_body(text, max_chunk_bytes.min(SLACK_MAX_BODY_BYTES))
                .into_iter()
                .map(|chunk| (chunk, None))
                .collect(),
            TextFormat::Markdown,
        );
    }
    (
        crate::mrkdwn::convert_and_split_parts(
            text,
            max_chunk_bytes.min(crate::mrkdwn::MAX_MRKDWN_BYTES),
        )
        .into_iter()
        .map(|part| (part.text, part.blocks))
        .collect(),
        TextFormat::SlackMrkdwn,
    )
}

/// Split a body into chunks of at most `limit` bytes, preferring line breaks.
#[must_use]
pub fn split_body(text: &str, limit: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut rest = text;
    while rest.len() > limit {
        let mut boundary = limit;
        while !rest.is_char_boundary(boundary) {
            boundary -= 1;
        }
        let cut = rest[..boundary]
            .rfind('\n')
            .filter(|index| *index >= limit / 2)
            .map_or(boundary, |index| index + 1);
        chunks.push(rest[..cut].to_owned());
        rest = &rest[cut..];
    }
    if !rest.trim().is_empty() || chunks.is_empty() {
        chunks.push(rest.to_owned());
    }
    chunks
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LedgerChunk {
    ts: Option<String>,
    intent_millis: Option<u64>,
    /// Set once Slack refused this chunk as too long (#2439 chat-never-truncate, S8): the chunk
    /// is posted as pieces of at most `bytes` (cut by [`split_body`], so the same pieces come back
    /// on a retry), each with its own post record. The chunk's `ts` is its first piece's.
    split: Option<LedgerSplit>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LedgerSplit {
    bytes: usize,
    pieces: Vec<LedgerChunk>,
}

impl LedgerChunk {
    fn empty() -> Self {
        LedgerChunk {
            ts: None,
            intent_millis: None,
            split: None,
        }
    }

    fn to_json(&self) -> Value {
        let mut value = json!({"ts": self.ts, "intent_millis": self.intent_millis});
        if let Some(split) = &self.split {
            value["split"] = json!({
                "bytes": split.bytes,
                "pieces": split.pieces.iter().map(LedgerChunk::to_json).collect::<Vec<_>>(),
            });
        }
        value
    }

    fn from_json(chunk: &Value) -> Option<Self> {
        Some(LedgerChunk {
            ts: match chunk.get("ts")? {
                Value::Null => None,
                Value::String(ts) if ids::valid_ts(ts) => Some(ts.clone()),
                _ => return None,
            },
            intent_millis: match chunk.get("intent_millis")? {
                Value::Null => None,
                other => Some(other.as_u64()?),
            },
            split: match chunk.get("split") {
                None | Some(Value::Null) => None,
                Some(split) => Some(LedgerSplit {
                    bytes: usize::try_from(split.get("bytes")?.as_u64()?).ok()?,
                    pieces: split
                        .get("pieces")?
                        .as_array()?
                        .iter()
                        .map(LedgerChunk::from_json)
                        .collect::<Option<Vec<_>>>()?,
                }),
            },
        })
    }
}

/// The smallest piece a chunk Slack refuses as too long is cut into (#2439 S8).
const MIN_SPLIT_PIECE_BYTES: usize = 2_000;

#[derive(Clone, Debug, PartialEq, Eq)]
struct LedgerRecord {
    channel_id: String,
    thread_ts: Option<String>,
    text_bytes: usize,
    format: Option<String>,
    chunks: Vec<LedgerChunk>,
}

impl LedgerRecord {
    fn to_json(&self) -> Value {
        json!({
            "version": LEDGER_VERSION,
            "channel_id": self.channel_id,
            "thread_ts": self.thread_ts,
            "text_bytes": self.text_bytes,
            "format": self.format,
            "chunks": self.chunks.iter().map(LedgerChunk::to_json).collect::<Vec<_>>(),
        })
    }

    fn from_json(value: &Value) -> Option<Self> {
        if value.get("version")?.as_u64()? != LEDGER_VERSION {
            return None;
        }
        let chunks = value
            .get("chunks")?
            .as_array()?
            .iter()
            .map(LedgerChunk::from_json)
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            channel_id: value.get("channel_id")?.as_str()?.to_owned(),
            thread_ts: match value.get("thread_ts")? {
                Value::Null => None,
                other => Some(other.as_str()?.to_owned()),
            },
            text_bytes: usize::try_from(value.get("text_bytes")?.as_u64()?).ok()?,
            format: match value.get("format") {
                Some(Value::String(format)) => Some(format.clone()),
                _ => None,
            },
            chunks,
        })
    }
}

fn ledger_path(directory: &Path, id: &str) -> PathBuf {
    directory.join(format!("{id}.json"))
}

fn load_ledger(directory: &Path, id: &str) -> Result<Option<LedgerRecord>, Refusal> {
    let path = ledger_path(directory, id);
    match fs::metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(Refusal::not_applied(
                "ledger_unreadable",
                error.to_string(),
                true,
            ))
        }
        Ok(metadata) if metadata.len() > MAX_LEDGER_BYTES => {
            return Err(Refusal::unknown(
                "ledger_unreadable",
                "the operation ledger record is oversized",
            ));
        }
        Ok(_) => {}
    }
    let bytes = fs::read(&path)
        .map_err(|error| Refusal::unknown("ledger_unreadable", error.to_string()))?;
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .as_ref()
        .and_then(LedgerRecord::from_json)
        .map(Some)
        .ok_or_else(|| {
            Refusal::unknown(
                "ledger_unreadable",
                "the operation ledger record is malformed",
            )
        })
}

fn save_ledger(directory: &Path, id: &str, record: &LedgerRecord) -> Result<(), Refusal> {
    let fail =
        |error: std::io::Error| Refusal::not_applied("ledger_unwritable", error.to_string(), true);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .map_err(fail)?;
    let path = ledger_path(directory, id);
    let temporary = directory.join(format!(".{id}.json.{}", std::process::id()));
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(fail)?;
        file.write_all(&serde_json::to_vec(&record.to_json()).unwrap_or_default())
            .and_then(|()| file.sync_all())
            .map_err(fail)?;
    }
    fs::rename(&temporary, &path).map_err(fail)
}

/// Letters and digits of the first `limit` characters' worth of visible text, lowercase, with
/// Markdown and Slack link targets removed, so a body can be compared with its plain rendering.
fn fingerprint(text: &str, limit: usize) -> String {
    let mut visible = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("](") {
        visible.push_str(&rest[..start]);
        rest = &rest[start + 2..];
        rest = rest.find(')').map_or("", |end| &rest[end + 1..]);
    }
    visible.push_str(rest);
    // Slack mrkdwn links `<url|label>`: keep only the label.
    let mut slack_visible = String::with_capacity(visible.len());
    let mut rest = visible.as_str();
    while let Some(start) = rest.find('<') {
        slack_visible.push_str(&rest[..start]);
        rest = &rest[start + 1..];
        match rest.find('>') {
            Some(end) => {
                let inner = &rest[..end];
                if let Some((_, label)) = inner.split_once('|') {
                    slack_visible.push_str(label);
                } else if !inner.contains("://")
                    && !inner.starts_with('#')
                    && !inner.starts_with('@')
                {
                    slack_visible.push_str(inner);
                }
                rest = &rest[end + 1..];
            }
            None => {
                slack_visible.push_str(rest);
                rest = "";
            }
        }
    }
    slack_visible.push_str(rest);
    let visible = slack_visible
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">");
    visible
        .chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .take(limit)
        .collect()
}

/// One post the send loop makes: a whole chunk, or a piece of one Slack refused as too long.
struct PieceTarget<'a> {
    label: String,
    text: &'a str,
    blocks: Option<&'a str>,
}

/// What posting one piece came to.
enum PieceResult {
    /// Posted, or an earlier post adopted; its ts is in the ledger.
    Done,
    /// Slack refused it as too long (`msg_too_long`), and nothing was posted.
    TooLong(TransportError),
}

/// The ledger entry at `path`: `[chunk]` or `[chunk, piece]`.
fn piece_ledger<'r>(record: &'r mut LedgerRecord, path: &[usize]) -> &'r mut LedgerChunk {
    let chunk = &mut record.chunks[path[0]];
    match path.get(1) {
        Some(piece) => {
            &mut chunk
                .split
                .as_mut()
                .expect("a piece path names a split chunk")
                .pieces[*piece]
        }
        None => chunk,
    }
}

/// Every ts the ledger already holds (chunks and pieces), so an earlier post is adopted once.
fn taken_ts(record: &LedgerRecord) -> Vec<String> {
    let mut taken = Vec::new();
    for chunk in &record.chunks {
        taken.extend(chunk.ts.clone());
        if let Some(split) = &chunk.split {
            taken.extend(split.pieces.iter().filter_map(|piece| piece.ts.clone()));
        }
    }
    taken
}

/// Post one piece with the crash-safe intent record: an earlier attempt's post is adopted when
/// the channel lists it, the intent is saved before the post, and the ts after it.
#[allow(clippy::too_many_arguments)]
fn post_piece(
    config: &OutboundConfig,
    app_id: &AppId,
    transport: &mut dyn SlackTransport,
    id: &str,
    channel_id: &str,
    thread_ts: Option<&str>,
    post_format: TextFormat,
    metadata: Option<&str>,
    now_millis: &dyn Fn() -> u64,
    diagnostics: &Diagnostics,
    piece: &PieceTarget<'_>,
    directory: &Path,
    record: &mut LedgerRecord,
    path: &[usize],
) -> Result<PieceResult, Refusal> {
    let label = &piece.label;
    if let Some(intent) = piece_ledger(record, path).intent_millis {
        let oldest = ids::ts_from_millis(intent.saturating_sub(2_000));
        // A listing failure (for example an app without history scope) is treated like an
        // empty listing: the uncertainty window below still bounds how long the reply waits.
        let listed = match transport.list_messages(&ListQuery {
            app_id,
            channel_id,
            thread_ts,
            oldest: &oldest,
        }) {
            Ok(listed) => listed,
            Err(error) => {
                diagnostics.log(&format!(
                    "send {id} {label}: reconciliation listing failed: {error}"
                ));
                Vec::new()
            }
        };
        let wanted = fingerprint(piece.text, 48);
        let taken = taken_ts(record);
        let adopted = listed.into_iter().find(|message| {
            (message.is_author_bot
                || message
                    .author_user_id
                    .as_ref()
                    .is_some_and(|author| config.bot_user_ids.contains(author)))
                && !taken.contains(&message.ts)
                && fingerprint(&message.content, 48) == wanted
        });
        if let Some(message) = adopted {
            diagnostics.log(&format!(
                "send {id} {label}: adopted earlier post {}",
                message.ts
            ));
            let entry = piece_ledger(record, path);
            entry.ts = Some(message.ts);
            entry.intent_millis = None;
            save_ledger(directory, id, record)?;
            return Ok(PieceResult::Done);
        }
        let age = now_millis().saturating_sub(intent);
        if u128::from(age) < config.uncertain_repost_after.as_millis() {
            return Err(Refusal::unknown(
                "outcome_unresolved",
                format!(
                    "an earlier attempt's outcome is unknown and no matching post is listed yet ({} s old)",
                    age / 1_000
                ),
            ));
        }
        diagnostics.log(&format!(
            "send {id} {label}: no earlier post found after {} s; posting again",
            age / 1_000
        ));
    }
    piece_ledger(record, path).intent_millis = Some(now_millis());
    save_ledger(directory, id, record)?;
    let mut posted = transport.post_message(&PostMessage {
        app_id,
        channel_id,
        thread_ts,
        text: piece.text,
        format: post_format,
        blocks: piece.blocks,
        metadata,
    });
    // Blocks Slack refuses (a limit it counts differently, say) were not posted, and the
    // text alone always is a valid post: say the chunk as text rather than lose it.
    if piece.blocks.is_some()
        && matches!(&posted, Err(error) if error.outcome == Outcome::NotApplied && error.code == "invalid_blocks")
    {
        diagnostics.log(&format!(
            "send {id} {label}: blocks refused; posting the text alone"
        ));
        posted = transport.post_message(&PostMessage {
            app_id,
            channel_id,
            thread_ts,
            text: piece.text,
            format: post_format,
            blocks: None,
            metadata,
        });
    }
    match posted {
        Ok(ts) if ids::valid_ts(&ts) => {
            diagnostics.log(&format!(
                "send {id} {label}: posted {channel_id} {ts} slack_format={}",
                post_format.name()
            ));
            let entry = piece_ledger(record, path);
            entry.ts = Some(ts);
            entry.intent_millis = None;
            save_ledger(directory, id, record)?;
            Ok(PieceResult::Done)
        }
        Ok(_) => Err(Refusal::unknown(
            "receipt_invalid",
            "the transport returned an invalid message ts",
        )),
        Err(error) => {
            diagnostics.log(&format!("send {id} {label} failed: {error}"));
            if error.outcome == Outcome::NotApplied {
                piece_ledger(record, path).intent_millis = None;
                save_ledger(directory, id, record)?;
                if error.code == "msg_too_long" || error.code == "invalid_blocks" {
                    return Ok(PieceResult::TooLong(error));
                }
            }
            Err(Refusal::from(error))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn send(
    config: &OutboundConfig,
    app_id: &AppId,
    transport: &mut dyn SlackTransport,
    id: &str,
    channel_id: &str,
    thread_ts: Option<&str>,
    text: &str,
    slack_format: Option<TextFormat>,
    long_markdown_route: bool,
    metadata: Option<&str>,
    now_millis: &dyn Fn() -> u64,
    diagnostics: &Diagnostics,
) -> Result<String, Refusal> {
    let directory = config.ledger.as_deref().ok_or_else(|| {
        Refusal::not_applied("helper_misconfigured", "--ledger is required", true)
    })?;
    // The per-request format (from the bridge) wins over the helper's own
    // configured format; the helper's format already reflects any
    // `AGENTCTL_SLACK_FORMAT` environment override.
    let format = slack_format.unwrap_or(config.format);
    // Each chunk's Block Kit blocks, where the converted path gives it headings
    // (`#551 headings-real-headings`); every other chunk posts its text alone.
    let mut chunk_blocks: Vec<Option<String>> = Vec::new();
    let (chunks, post_format) = match format {
        TextFormat::Converted => {
            let (planned, planned_format) =
                converted_chunks(text, config.max_chunk_bytes, long_markdown_route);
            let mut chunks = Vec::with_capacity(planned.len());
            for (chunk, blocks) in planned {
                chunks.push(chunk);
                chunk_blocks.push(blocks);
            }
            (chunks, planned_format)
        }
        TextFormat::SlackMrkdwn => (
            split_body(
                text,
                config.max_chunk_bytes.min(crate::mrkdwn::MAX_MRKDWN_BYTES),
            ),
            TextFormat::SlackMrkdwn,
        ),
        other => (split_body(text, config.max_chunk_bytes), other),
    };
    diagnostics.log(&format!(
        "send {id}: slack_format={} chunks={} with_blocks={}",
        format.name(),
        chunks.len(),
        chunk_blocks
            .iter()
            .filter(|blocks| blocks.is_some())
            .count()
    ));
    let mut record = match load_ledger(directory, id)? {
        Some(record) => {
            if record.channel_id != channel_id
                || record.thread_ts.as_deref() != thread_ts
                || record.text_bytes != text.len()
                || record.chunks.len() != chunks.len()
                || record
                    .format
                    .as_deref()
                    .is_some_and(|saved| saved != format.name())
            {
                return Err(Refusal::not_applied(
                    "operation_conflict",
                    "this operation id was already used for a different message",
                    false,
                ));
            }
            record
        }
        None => LedgerRecord {
            channel_id: channel_id.to_owned(),
            thread_ts: thread_ts.map(str::to_owned),
            text_bytes: text.len(),
            format: Some(format.name().to_owned()),
            chunks: vec![LedgerChunk::empty(); chunks.len()],
        },
    };
    for (index, chunk) in chunks.iter().enumerate() {
        if record.chunks[index].ts.is_some() {
            continue;
        }
        let blocks = chunk_blocks.get(index).and_then(Option::as_deref);
        if record.chunks[index].split.is_none() {
            let piece = PieceTarget {
                label: format!("chunk {index}"),
                text: chunk,
                blocks,
            };
            let outcome = post_piece(
                config,
                app_id,
                transport,
                id,
                channel_id,
                thread_ts,
                post_format,
                metadata,
                now_millis,
                diagnostics,
                &piece,
                directory,
                &mut record,
                &[index],
            )?;
            match outcome {
                PieceResult::Done => continue,
                PieceResult::TooLong(error) => {
                    // Slack refused the chunk as too long (#2439 chat-never-truncate, S8): post
                    // it as smaller pieces instead of giving up, halving down to 2 KB.
                    let bytes = (chunk.len() / 2).max(MIN_SPLIT_PIECE_BYTES);
                    if bytes >= chunk.len() {
                        return Err(Refusal::from(error));
                    }
                    diagnostics.log(&format!(
                        "send {id} chunk {index}: refused as too long; posting it in pieces of {bytes} bytes"
                    ));
                    let pieces = split_body(chunk, bytes).len();
                    record.chunks[index].split = Some(LedgerSplit {
                        bytes,
                        pieces: vec![LedgerChunk::empty(); pieces],
                    });
                    save_ledger(directory, id, &record)?;
                }
            }
        }
        while let Some(split) = record.chunks[index].split.clone() {
            let pieces = split_body(chunk, split.bytes);
            if pieces.len() != split.pieces.len() {
                return Err(Refusal::not_applied(
                    "operation_conflict",
                    "this operation id's saved pieces do not match the message",
                    false,
                ));
            }
            let mut halve = None;
            for (piece_index, text) in pieces.iter().enumerate() {
                if split.pieces[piece_index].ts.is_some() {
                    continue;
                }
                let piece = PieceTarget {
                    label: format!("chunk {index} piece {piece_index}"),
                    text,
                    blocks: None,
                };
                match post_piece(
                    config,
                    app_id,
                    transport,
                    id,
                    channel_id,
                    thread_ts,
                    post_format,
                    metadata,
                    now_millis,
                    diagnostics,
                    &piece,
                    directory,
                    &mut record,
                    &[index, piece_index],
                )? {
                    PieceResult::Done => {}
                    PieceResult::TooLong(error) => {
                        halve = Some(error);
                        break;
                    }
                }
            }
            match halve {
                None => {
                    let first = record.chunks[index]
                        .split
                        .as_ref()
                        .and_then(|split| split.pieces.first())
                        .and_then(|piece| piece.ts.clone());
                    record.chunks[index].ts = first;
                    save_ledger(directory, id, &record)?;
                    break;
                }
                Some(error) => {
                    // A piece still too long: cut every piece smaller, but only while none has
                    // been posted (a posted piece keeps its boundaries) and above 2 KB.
                    let posted = split.pieces.iter().any(|piece| piece.ts.is_some());
                    let bytes = (split.bytes / 2).max(MIN_SPLIT_PIECE_BYTES);
                    if posted || bytes >= split.bytes {
                        diagnostics.log(&format!(
                            "send {id} chunk {index}: a piece of {} bytes is still refused as too long",
                            split.bytes
                        ));
                        return Err(Refusal::from(error));
                    }
                    let pieces = split_body(chunk, bytes).len();
                    record.chunks[index].split = Some(LedgerSplit {
                        bytes,
                        pieces: vec![LedgerChunk::empty(); pieces],
                    });
                    save_ledger(directory, id, &record)?;
                }
            }
        }
    }
    let first = record.chunks[0]
        .ts
        .as_deref()
        .ok_or_else(|| Refusal::unknown("receipt_invalid", "no message ts was recorded"))?;
    Ok(ids::message_resource(channel_id, first))
}

#[cfg(test)]
mod tests {
    use super::*;

    // #2629: a reply-to post's metadata passes; oversize and wrong shapes refuse.
    #[test]
    fn reply_to_metadata_is_accepted_within_the_cap() {
        let value = serde_json::json!({
            "event_type": "vibe_talk_op_key",
            "event_payload": {"reply_to": "1571613355846664481"}
        });
        let compact = validate_metadata(&value).expect("reply-to metadata");
        assert!(compact.len() <= MAX_METADATA_BYTES, "{compact}");
        let oversize = serde_json::json!({
            "event_type": "vibe_talk_op_key",
            "event_payload": {"reply_to": "x".repeat(MAX_METADATA_BYTES)}
        });
        assert!(validate_metadata(&oversize).is_err());
        let wrong_type = serde_json::json!({
            "event_type": "Vibe Talk",
            "event_payload": {"reply_to": "1"}
        });
        assert!(validate_metadata(&wrong_type).is_err());
    }

    #[test]
    fn converted_chunks_route_long_bodies_to_markdown_only_when_switched_on() {
        // #1712: ~6.5 KB of Markdown whose converted form exceeds 4,000.
        let body = format!("# Status\n\n{}", "detail line with some text\n".repeat(250));
        let (chunks, format) = converted_chunks(&body, 11_000, true);
        assert_eq!(format, TextFormat::Markdown);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].0, body);
        assert!(chunks[0].1.is_none());
        // Off (the default): today's locally converted parts at 4,000.
        let (chunks, format) = converted_chunks(&body, 11_000, false);
        assert_eq!(format, TextFormat::SlackMrkdwn);
        assert!(chunks.len() > 1);
        assert!(chunks.iter().all(|(chunk, _)| chunk.len() <= 4_000));
        // Over the 12,000 vendor Markdown cap the routed body still splits.
        let big = "word ".repeat(5_000);
        let (chunks, format) = converted_chunks(&big, 11_000, true);
        assert_eq!(format, TextFormat::Markdown);
        assert!(chunks.len() > 1);
        assert!(chunks.iter().all(|(chunk, _)| chunk.len() <= 11_000));
        // A short body is unchanged with the route on.
        let (chunks, format) = converted_chunks("hello **there**", 11_000, true);
        assert_eq!(format, TextFormat::SlackMrkdwn);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].0, "hello *there*");
    }

    #[test]
    fn splits_long_bodies_at_line_breaks() {
        let body = format!("{}\n{}", "a".repeat(1_500), "b".repeat(1_500));
        let chunks = split_body(&body, 2_000);
        assert_eq!(chunks.len(), 2);
        assert!(chunks.iter().all(|chunk| chunk.len() <= 2_000));
        assert_eq!(chunks.concat(), body);
        assert_eq!(split_body("short", 2_000), vec!["short".to_owned()]);
    }

    #[test]
    fn fingerprints_ignore_markdown() {
        assert_eq!(
            fingerprint("**[label]** see [docs](https://example.com/x) now", 48),
            fingerprint("[label] see docs now", 48)
        );
    }

    #[test]
    fn parses_arguments() {
        let arguments = [
            "--cli=/usr/bin/slack",
            "--app-id=A0BRVKV248L",
            "--channel=C0C91RW5FAR",
            "--ledger=/var/lib/x",
        ]
        .map(str::to_owned);
        let config = OutboundConfig::parse(&arguments).expect("valid");
        assert_eq!(
            config.app_id.as_ref().map(AppId::as_str),
            Some("A0BRVKV248L")
        );
        assert!(OutboundConfig::parse(&["--as-user=1".to_owned()]).is_err());
        assert!(OutboundConfig::parse(&arguments[..3]).is_err());
        assert_eq!(config.role, Role::Helper);
        assert_eq!(config.warm_socket, None);
    }

    #[test]
    fn parses_crewmate_arguments() {
        let base = [
            "--cli=/usr/bin/slack",
            "--app-id=A0BRVKV248L",
            "--channel=C0C91RW5FAR",
            "--ledger=/var/lib/x",
        ]
        .map(str::to_owned);
        let with = |extra: &[&str]| {
            let mut arguments = base.to_vec();
            arguments.extend(extra.iter().map(|argument| (*argument).to_owned()));
            OutboundConfig::parse(&arguments)
        };
        let default = with(&[]).expect("valid");
        assert_eq!(default.client_identity, ClientIdentity::User);
        assert!(default.cli_arguments.is_empty());
        let crewmate = with(&[
            "--client-identity=crewmate",
            "--cli-arg=--act-as=1234",
            "--cli-arg=--quiet",
        ])
        .expect("valid");
        assert_eq!(crewmate.client_identity, ClientIdentity::Crewmate);
        assert_eq!(crewmate.cli_arguments, ["--act-as=1234", "--quiet"]);
        assert!(with(&["--client-identity=app"]).is_err());
        assert!(with(&["--cli-arg="]).is_err());
        assert!(with(&["--cli-arg=a\nb"]).is_err());
        assert!(with(&["--cli-arg=x"; 17]).is_err());
    }

    #[test]
    fn parses_warm_worker_arguments() {
        let base = [
            "--cli=/usr/bin/slack",
            "--app-id=A0BRVKV248L",
            "--channel=C0C91RW5FAR",
            "--ledger=/var/lib/x",
        ]
        .map(str::to_owned);
        let with = |extra: &[&str]| {
            let mut arguments = base.to_vec();
            arguments.extend(extra.iter().map(|argument| (*argument).to_owned()));
            OutboundConfig::parse(&arguments)
        };
        let worker = with(&[
            "--role=warm-worker",
            "--warm-socket=/run/user/1/slack-warm.sock",
            "--warm-max-spares=3",
            "--warm-ttl-seconds=120",
        ])
        .expect("a warm worker");
        assert_eq!(worker.role, Role::WarmWorker);
        assert_eq!(worker.warm_max_spares, 3);
        assert_eq!(worker.warm_ttl, Duration::from_secs(120));
        // A helper may name the socket; a worker must.
        assert!(with(&["--warm-socket=/run/user/1/slack-warm.sock"]).is_ok());
        assert!(with(&["--role=warm-worker"]).is_err());
        assert!(with(&["--warm-socket=relative.sock"]).is_err());
        assert!(with(&[&format!("--warm-socket=/{}", "s".repeat(107))]).is_err());
        assert!(with(&["--warm-max-spares=0"]).is_err());
        assert!(with(&["--warm-max-spares=9"]).is_err());
        assert!(with(&["--warm-ttl-seconds=0"]).is_err());
        assert!(with(&["--warm-ttl-seconds=3601"]).is_err());
        assert!(with(&["--role=other"]).is_err());
        let mut no_app = base.to_vec();
        no_app.remove(1);
        no_app.extend([
            "--role=warm-worker".to_owned(),
            "--warm-socket=/run/user/1/slack-warm.sock".to_owned(),
        ]);
        assert!(OutboundConfig::parse(&no_app).is_err());
    }
}
