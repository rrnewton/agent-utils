//! The real Discord client, over Discord's HTTP API.
//!
//! The parts with judgment in them — which URL, which headers, which body, and how a Discord
//! payload maps onto [`Message`] — are pure functions below, and they are unit-tested. The async
//! wrapper around them is deliberately thin, because it is the only part that cannot be tested
//! without a live token.
//!
//! The one piece of judgment that used to live in that thin wrapper — what to do about a **429** —
//! has been moved out into [`super::ratelimit`], which is transport-agnostic and is exercised both
//! by its own tests and by [`super::fake::FakeDiscord`]. What remains here is reading the headers
//! off a reqwest response and handing them over.

#[path = "threads.rs"]
mod threading;

#[path = "heads.rs"]
mod heads;

#[path = "recent_many.rs"]
mod recent_many;

#[path = "thread_reads.rs"]
mod thread_reads;

pub use heads::{heads_request, parse_heads, BRIDGE_HEAD_CHANNELS};
pub use recent_many::{parse_recent, recent_request, BRIDGE_RECENT_CHANNELS};
pub use thread_reads::{parse_threads, threads_request, BRIDGE_THREAD_IDS};

use async_trait::async_trait;
use serde_json::json;

use super::ratelimit::{parse_rate_limit, Attempt, Headers, RateLimiter};
#[cfg(test)]
use crate::chat::ChatError as DiscordError;
use crate::chat::{ChatClient, ChatError, ChatIdentity, RegisteredChannel};
use crate::config::{DiscordConfig, Secret};
use crate::model::{ChannelId, Message, MessageId, Reaction, UserId};

/// Discord's own ceiling on `GET /channels/{id}/messages?limit=`.
pub const DISCORD_MAX_LIMIT: u16 = 100;
/// Discord's ceiling on a single message body, in characters: "Message contents (up to 2000
/// characters)", <https://discord.com/developers/docs/resources/message#create-message>.
pub const DISCORD_MAX_CONTENT_LEN: usize = 2000;
/// Google Chat's ceiling on one message, in bytes: "The maximum message size (including any text
/// or cards) is 32,000 bytes. To send a message that exceeds this size, your Chat app must send
/// multiple messages instead." <https://developers.google.com/workspace/chat/create-messages>,
/// read 2026-10-12. Google Chat is reached through a bridge speaking Discord's HTTP API, so the
/// limit lives beside Discord's. `#263 post-split-per-provider`.
pub const GOOGLE_CHAT_MAX_MESSAGE_BYTES: usize = 32_000;
/// Discord's ceiling on `allowed_mentions.users`.
pub const DISCORD_MAX_MENTIONED_USERS: usize = 100;
/// Discord's ceiling on a thread's name, in characters (`#2858`).
pub(super) const DISCORD_MAX_THREAD_NAME_LEN: usize = 100;
/// What a thread-container channel says where a message stream would be.
pub(super) const THREAD_CONTAINER_NOTICE: &str = "This channel contains threads.";
/// The one sentence a missing thread permission surfaces (`#2858`), whether the thread was
/// started from a root or opened with its first message, naming what the bot needs.
// `#3471`: the wrapper names the backend that refused; the permissions are this
// protocol's own, whoever serves it.
pub(super) const THREAD_PERMISSION_REFUSAL: &str = "starting the thread was refused. The bot needs CREATE_PUBLIC_THREADS and SEND_MESSAGES_IN_THREADS in this channel.";

/// The user snowflakes a message body mentions, in order of first appearance, without duplicates.
///
/// This reads Discord's own mention syntax — `<@123>`, and `<@!123>` for the legacy nickname form
/// — and nothing else. A bare `@name` is not a mention to Discord and is not treated as one here.
#[must_use]
pub fn mentioned_user_ids(content: &str) -> Vec<UserId> {
    let mut found: Vec<UserId> = Vec::new();
    let mut rest = content;
    while let Some(start) = rest.find("<@") {
        let after = &rest[start + 2..];
        // Skip the legacy nickname marker, and refuse `<@&…>`, which is a ROLE mention: allowing
        // one through here would page a whole team.
        let digits_start = usize::from(after.starts_with('!'));
        let body = &after[digits_start..];
        let end = body
            .find('>')
            .filter(|end| *end > 0 && body[..*end].chars().all(|c| c.is_ascii_digit()));
        match end {
            Some(end) => {
                let id = UserId(body[..end].to_owned());
                if !found.contains(&id) {
                    found.push(id);
                }
                rest = &body[end + 1..];
            }
            None => rest = after,
        }
    }
    found
}

/// A request, described independently of any HTTP client.
#[derive(Debug, PartialEq, Eq)]
pub struct PreparedRequest {
    /// HTTP method.
    pub method: &'static str,
    /// Fully qualified URL.
    pub url: String,
    /// JSON body, when the method carries one.
    pub body: Option<serde_json::Value>,
}

/// Build the `Authorization` header value for a bot token.
///
/// The `Bot ` prefix is mandatory; without it Discord answers 401 for a perfectly good token.
#[must_use]
pub fn authorization_header(token: &Secret) -> String {
    format!("Bot {}", token.expose())
}

/// Build the request that reads one page of messages.
///
/// `before` and `after` are Discord's own cursors and are mutually exclusive; sending both is
/// undefined, so it is refused here rather than resolved by a coin flip.
///
/// # Errors
///
/// Returns [`DiscordError::Refused`] when both cursors are supplied.
pub fn page_request(
    api_base: &str,
    channel: &ChannelId,
    limit: u16,
    before: Option<&MessageId>,
    after: Option<&MessageId>,
) -> Result<PreparedRequest, ChatError> {
    if before.is_some() && after.is_some() {
        return Err(ChatError::Refused(
            "before and after cannot both be given: the chat API does not define what that means"
                .to_owned(),
        ));
    }
    let limit = limit.clamp(1, DISCORD_MAX_LIMIT);
    let mut url = format!(
        "{}/channels/{}/messages?limit={}",
        api_base.trim_end_matches('/'),
        channel.as_str(),
        limit
    );
    if let Some(cursor) = before {
        url.push_str(&format!("&before={}", cursor.as_str()));
    }
    if let Some(cursor) = after {
        url.push_str(&format!("&after={}", cursor.as_str()));
    }
    Ok(PreparedRequest {
        method: "GET",
        url,
        body: None,
    })
}

/// The most messages one bridge range read asks for. remote-ops-audit W10 `#287 bulk-reads`.
pub const BRIDGE_RANGE_ROWS: u16 = 200;

/// How long a bridge that showed it does not serve a range read or a lookup by id, though
/// configured to, is read as before without being asked for one. Fix round 1 of remote-ops-audit
/// W10 and W11 `#287 bulk-reads`.
pub const UNSERVED_RETRY: std::time::Duration = std::time::Duration::from_secs(600);

/// Whether a bridge's failure of a range read or a lookup by id says it does not serve that read
/// at all, rather than that the read failed: `404`, `405` or `501`, as an adapter without the
/// route (one rolled back to an older version, say) answers. Fix round 1 of remote-ops-audit W10
/// and W11 `#287 bulk-reads`.
///
/// A `404` can also be a channel or a thread the bridge does not know. The read made instead then
/// fails as it always did, and nothing is remembered: see [`Unserved`].
fn unserved(error: &ChatError) -> bool {
    matches!(
        error.cause(),
        ChatError::Status {
            status: 404 | 405 | 501,
            ..
        }
    )
}

/// A bulk read a bridge may show it does not serve. Fix round 1 of remote-ops-audit W10 and W11
/// `#287 bulk-reads`.
#[derive(Clone, Copy, Debug)]
enum BulkRead {
    /// A range read, `range_reads`.
    Range,
    /// A lookup by id, `id_reads`.
    Ids,
}

impl BulkRead {
    fn setting(self) -> &'static str {
        match self {
            Self::Range => "range_reads",
            Self::Ids => "id_reads",
        }
    }
}

/// The bulk reads a bridge showed it does not serve, though configured to, each with the instant
/// until which it is read as before without being asked for one. Fix round 1 of remote-ops-audit
/// W10 and W11 `#287 bulk-reads`.
///
/// Noted only once the read made instead succeeded, so a channel or a thread the bridge does not
/// know (a `404` too) is not taken for a bridge without the route. While noted,
/// [`HttpDiscordClient::read_caps`] says the read is emulated, so callers read the bridge exactly
/// as they do with the setting off and diagnostics show it; after [`UNSERVED_RETRY`] the bridge is
/// asked again, so an adapter brought back up to date is used without a restart.
#[derive(Debug, Default)]
pub(super) struct Unserved {
    range: std::sync::Mutex<Option<std::time::Instant>>,
    ids: std::sync::Mutex<Option<std::time::Instant>>,
}

impl Unserved {
    fn slot(&self, read: BulkRead) -> std::sync::MutexGuard<'_, Option<std::time::Instant>> {
        match read {
            BulkRead::Range => &self.range,
            BulkRead::Ids => &self.ids,
        }
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether `read` is to be made as before just now.
    fn holds(&self, read: BulkRead) -> bool {
        self.slot(read)
            .is_some_and(|until| std::time::Instant::now() < until)
    }

    /// Make `read` as before for [`UNSERVED_RETRY`].
    fn note(&self, read: BulkRead, provider: &str) {
        let mut slot = self.slot(read);
        if slot.is_none_or(|until| std::time::Instant::now() >= until) {
            tracing::warn!(
                provider,
                setting = read.setting(),
                "the bridge does not serve this read; reading it as before for ten minutes \
                 (turn the setting off if the bridge will not serve it)"
            );
        }
        *slot = Some(std::time::Instant::now() + UNSERVED_RETRY);
    }

    /// Forget every miss, as [`UNSERVED_RETRY`] does.
    #[cfg(test)]
    fn forget(&self) {
        *self.slot(BulkRead::Range) = None;
        *self.slot(BulkRead::Ids) = None;
    }
}

/// Build a compatible bridge's range read: one step through the messages of a channel created
/// inside `range`, from the end `order` names. remote-ops-audit W10 `#287 bulk-reads`.
///
/// `GET /channels/{id}/messages?since=&until=&order=oldest|newest&limit=&cursor=`, the instants in
/// RFC 3339 and `until` absent for a window that runs to now. Sent only to a bridge configured
/// with `range_reads`; the README's "A bridge's range reads" is the contract.
///
/// # Errors
///
/// [`ChatError::Shape`] when the configured API base is not a URL that can take a path.
pub fn range_request(
    api_base: &str,
    channel: &ChannelId,
    range: crate::chat::TimeRange,
    order: crate::chat::RangeOrder,
    limit: u16,
    cursor: Option<&str>,
) -> Result<PreparedRequest, ChatError> {
    let mut url = reqwest::Url::parse(api_base.trim_end_matches('/'))
        .map_err(|_| ChatError::Shape("invalid chat API base".to_owned()))?;
    url.path_segments_mut()
        .map_err(|_| ChatError::Shape("chat API base cannot contain path segments".to_owned()))?
        .pop_if_empty()
        .extend(["channels", channel.as_str(), "messages"]);
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("since", &crate::clock::iso_from_ms(range.since_ms));
        if let Some(until) = range.until_ms {
            query.append_pair("until", &crate::clock::iso_from_ms(until));
        }
        query.append_pair(
            "order",
            match order {
                crate::chat::RangeOrder::OldestFirst => "oldest",
                crate::chat::RangeOrder::NewestFirst => "newest",
            },
        );
        query.append_pair("limit", &limit.clamp(1, BRIDGE_RANGE_ROWS).to_string());
        if let Some(cursor) = cursor {
            query.append_pair("cursor", cursor);
        }
    }
    Ok(PreparedRequest {
        method: "GET",
        url: url.into(),
        body: None,
    })
}

/// The longest `next` a bridge may hand back, as for its forward cursors.
const MAX_RANGE_CURSOR_LEN: usize = 2048;

/// Read a bridge's answer to [`range_request`]. remote-ops-audit W10 `#287 bulk-reads`.
///
/// Strict, because the request is sent only on the operator's word that the bridge serves it: a
/// bridge that does not would answer with a plain message list, and that must never pass the
/// newest messages off as the span. [`HttpDiscordClient`] makes the read it made without
/// `range_reads` instead of reading such an answer at all. Messages outside the window are
/// dropped, as Slack's answers are bounded here as well as upstream.
///
/// # Errors
///
/// [`ChatError::Shape`] for anything but `{messages: [...], next: string|null, exhausted: bool}`
/// with an optional string `as_of`, and for an answer that is exhausted yet gives a `next`.
pub fn parse_range_read(
    value: &serde_json::Value,
    range: crate::chat::TimeRange,
) -> Result<crate::chat::RangeRead, ChatError> {
    use serde_json::Value;
    let shape = |detail: &str| ChatError::Shape(format!("range read answer: {detail}"));
    let object = value.as_object().ok_or_else(|| {
        shape(
            "expected an object with messages, next and exhausted; a bridge that answers a plain \
             message list does not serve range reads, so turn range_reads off for it",
        )
    })?;
    let messages = parse_message_list(object.get("messages").unwrap_or(&Value::Null))?;
    let exhausted = object
        .get("exhausted")
        .and_then(Value::as_bool)
        .ok_or_else(|| shape("exhausted must be true or false"))?;
    let next = match object.get("next") {
        None | Some(Value::Null) => None,
        Some(Value::String(next)) if !next.is_empty() && next.len() <= MAX_RANGE_CURSOR_LEN => {
            Some(next.clone())
        }
        Some(_) => {
            return Err(shape(
                "next must be null or a string of 1 to 2048 characters",
            ))
        }
    };
    if exhausted && next.is_some() {
        return Err(shape(
            "an exhausted answer has nowhere further to go, yet gave a next",
        ));
    }
    let as_of = match object.get("as_of") {
        None | Some(Value::Null) => None,
        Some(Value::String(as_of)) => Some(as_of.clone()),
        Some(_) => return Err(shape("as_of must be a string")),
    };
    Ok(crate::chat::RangeRead {
        messages: messages
            .into_iter()
            .filter(|m| m.created_ms().is_none_or(|ms| range.contains(ms)))
            .collect(),
        next,
        exhausted,
        as_of,
        emulated: false,
    })
}

/// The most ids one bridge lookup names; a longer list is several requests. remote-ops-audit W11
/// `#287 bulk-reads`.
pub const BRIDGE_LOOKUP_IDS: usize = 50;

/// Build a compatible bridge's lookup of several messages by id. remote-ops-audit W11
/// `#287 bulk-reads`.
///
/// `GET /channels/{id}/messages?ids=…&ids=…&thread=…`, one `ids` per message (opaque ids may hold
/// any character, so they are never joined), and `thread` only for a lookup inside one thread.
/// Sent only to a bridge configured with `id_reads`; the README's "A bridge's lookups by id" is
/// the contract.
///
/// # Errors
///
/// [`ChatError::Shape`] when the configured API base is not a URL that can take a path.
pub fn ids_request(
    api_base: &str,
    channel: &ChannelId,
    thread: Option<&str>,
    ids: &[MessageId],
) -> Result<PreparedRequest, ChatError> {
    let mut url = reqwest::Url::parse(api_base.trim_end_matches('/'))
        .map_err(|_| ChatError::Shape("invalid chat API base".to_owned()))?;
    url.path_segments_mut()
        .map_err(|_| ChatError::Shape("chat API base cannot contain path segments".to_owned()))?
        .pop_if_empty()
        .extend(["channels", channel.as_str(), "messages"]);
    {
        let mut query = url.query_pairs_mut();
        for id in ids {
            query.append_pair("ids", id.as_str());
        }
        if let Some(thread) = thread {
            query.append_pair("thread", thread);
        }
    }
    Ok(PreparedRequest {
        method: "GET",
        url: url.into(),
        body: None,
    })
}

/// Read a bridge's answer to [`ids_request`]: each id it answered for, and what it found.
/// remote-ops-audit W11 `#287 bulk-reads`.
///
/// Strict, because the request is sent only on the operator's word that the bridge serves it: a
/// bridge that does not would answer with a plain message list, and that must never pass the
/// newest messages off as the ones asked for. [`HttpDiscordClient`] makes the lookups it made
/// without `id_reads` instead of reading such an answer at all. Every message must be one
/// asked for, in the channel (and the thread) asked about, answered once; every id in `missing`
/// one asked for and not also answered. An answer that carries `as_of` came from a copy older
/// than now, which may lack an edit or a deletion since: everything in it is
/// [`crate::chat::Lookup::Unseen`], so the caller looks each one up as before. An id the bridge
/// does not mention is left out, and so unseen.
///
/// # Errors
///
/// [`ChatError::Shape`] for anything but `{messages: [...], missing: [...]}` with an optional
/// string `as_of`, read as above.
pub fn parse_id_lookup(
    value: &serde_json::Value,
    channel: &ChannelId,
    thread: Option<&str>,
    asked: &[MessageId],
) -> Result<Vec<(MessageId, crate::chat::Lookup)>, ChatError> {
    use crate::chat::Lookup;
    use serde_json::Value;
    let shape = |detail: &str| ChatError::Shape(format!("lookup by id answer: {detail}"));
    let object = value.as_object().ok_or_else(|| {
        shape(
            "expected an object with messages and missing; a bridge that answers a plain message \
             list does not serve lookups by id, so turn id_reads off for it",
        )
    })?;
    let messages = object
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| shape("messages must be an array"))?;
    let missing = object
        .get("missing")
        .and_then(Value::as_array)
        .ok_or_else(|| shape("missing must be an array of ids"))?;
    let current = match object.get("as_of") {
        None | Some(Value::Null) => true,
        Some(Value::String(_)) => false,
        Some(_) => return Err(shape("as_of must be a string")),
    };
    let asked: std::collections::HashSet<&str> = asked.iter().map(MessageId::as_str).collect();
    let mut answered = std::collections::HashSet::new();
    let mut answers = Vec::with_capacity(messages.len() + missing.len());
    for value in messages {
        let message = parse_message(value)?;
        if message.channel_id != *channel {
            return Err(shape("a message of a different channel"));
        }
        if let Some(thread) = thread {
            if message.thread.as_ref().map(|member| member.id.as_str()) != Some(thread) {
                return Err(shape("a message of a different thread"));
            }
        }
        if !asked.contains(message.id.as_str()) {
            return Err(shape("a message that was not asked for"));
        }
        if !answered.insert(message.id.0.clone()) {
            return Err(shape("a message answered twice"));
        }
        let id = message.id.clone();
        let answer = if current {
            Lookup::Found(Box::new(message))
        } else {
            Lookup::Unseen
        };
        answers.push((id, answer));
    }
    for id in missing {
        let id = id
            .as_str()
            .ok_or_else(|| shape("missing must be an array of ids"))?;
        if !asked.contains(id) {
            return Err(shape("missing names an id that was not asked for"));
        }
        if !answered.insert(id.to_owned()) {
            return Err(shape("an id both answered and missing"));
        }
        let answer = if current {
            Lookup::Absent
        } else {
            Lookup::Unseen
        };
        answers.push((MessageId(id.to_owned()), answer));
    }
    Ok(answers)
}

/// Build the request that reads the most recent messages, with no cursor.
#[must_use]
pub fn fetch_request(api_base: &str, channel: &ChannelId, limit: u16) -> PreparedRequest {
    page_request(api_base, channel, limit, None, None)
        .expect("a request with neither cursor is always buildable")
}

/// Build the request that asks Discord who this token belongs to.
///
/// Documented as `GET /users/@me`. It names no channel and needs no permission beyond a valid
/// token, which is exactly what makes it able to separate a bad credential from an unreachable
/// channel.
#[must_use]
pub fn identity_request(api_base: &str) -> PreparedRequest {
    PreparedRequest {
        method: "GET",
        url: format!("{}/users/@me", api_base.trim_end_matches('/')),
        body: None,
    }
}

/// Build the optional bridge request that registers a provider-neutral channel reference.
#[must_use]
pub fn register_channel_request(api_base: &str, source: &str, label: &str) -> PreparedRequest {
    PreparedRequest {
        method: "POST",
        url: format!("{}/channels", api_base.trim_end_matches('/')),
        body: Some(serde_json::json!({ "source": source, "label": label })),
    }
}

fn parse_registration_identity(value: &serde_json::Value) -> Result<(ChannelId, bool), ChatError> {
    let id = value
        .get("id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|id| crate::directory::path_safe_id(id))
        .ok_or_else(|| {
            ChatError::Shape(
                "channel registration answer has no path-safe string \"id\" field".to_owned(),
            )
        })?;
    let created = value
        .get("created")
        .and_then(serde_json::Value::as_bool)
        .ok_or_else(|| {
            ChatError::Shape(
                "channel registration answer has no boolean \"created\" field".to_owned(),
            )
        })?;
    Ok((ChannelId(id.to_owned()), created))
}

/// Read the stable channel id, creation status, and optional write policy returned by a registration
/// bridge. An omitted `writable` field remains false for compatibility with older bridges.
///
/// # Errors
///
/// Returns [`ChatError::Shape`] when a required field or the optional write policy is malformed.
pub fn parse_registered_channel(value: &serde_json::Value) -> Result<RegisteredChannel, ChatError> {
    let (id, created) = parse_registration_identity(value)?;
    let writable = match value.get("writable") {
        None => false,
        Some(value) => value.as_bool().ok_or_else(|| {
            ChatError::Shape(
                "channel registration answer has a non-boolean \"writable\" field".to_owned(),
            )
        })?,
    };
    Ok(RegisteredChannel {
        id,
        created,
        writable,
    })
}

/// Build the bridge request that reads one page of the channel directory. `#19 channel-browser`.
///
/// # Errors
///
/// Returns [`ChatError::Shape`] when the configured API base is not a URL that can take a path.
pub fn channel_directory_request(
    api_base: &str,
    request: &crate::directory::DirectoryRequest,
) -> Result<PreparedRequest, ChatError> {
    let mut url = reqwest::Url::parse(api_base.trim_end_matches('/'))
        .map_err(|_| ChatError::Shape("invalid chat API base".to_owned()))?;
    url.path_segments_mut()
        .map_err(|_| ChatError::Shape("chat API base cannot contain path segments".to_owned()))?
        .pop_if_empty()
        .push("channel-directory");
    {
        let mut query = url.query_pairs_mut();
        // The bridge matches names in any case; it is never sent the `#` a channel is written
        // with. `#371 channel-search-hash`.
        if let Some(text) = request
            .query
            .as_deref()
            .and_then(crate::directory::name_filter)
        {
            query.append_pair("query", &text);
        }
        query.append_pair("limit", &request.limit.to_string());
        if let Some(cursor) = request.cursor.as_deref() {
            query.append_pair("cursor", cursor);
        }
    }
    Ok(PreparedRequest {
        method: "GET",
        url: url.into(),
        body: None,
    })
}

/// Build the optional bridge request that removes a registered channel.
#[must_use]
pub fn unregister_channel_request(api_base: &str, channel: &ChannelId) -> PreparedRequest {
    PreparedRequest {
        method: "DELETE",
        url: format!(
            "{}/channels/{}",
            api_base.trim_end_matches('/'),
            channel.as_str()
        ),
        body: None,
    }
}

/// Build the optional bridge request that moves its provider read cursor through one message.
#[must_use]
pub fn mark_read_request(
    api_base: &str,
    channel: &ChannelId,
    through: &MessageId,
) -> PreparedRequest {
    PreparedRequest {
        method: "POST",
        url: format!(
            "{}/channels/{}/read",
            api_base.trim_end_matches('/'),
            channel.as_str()
        ),
        body: Some(serde_json::json!({ "message_id": through.as_str() })),
    }
}

/// Build the optional bridge request that clears its provider's unread state through one message,
/// automatically, as vibe-talk ingests it. `#232 upstream-mark-read`.
///
/// A separate route from [`mark_read_request`], which is the owner's own action: this one runs
/// with nobody waiting on it, so the bridge serves it behind the owner's actions without making
/// them wait long, answers a dry run (saying whether a real run would have moved the cursor), and
/// refuses a channel where moving the provider's cursor would clear messages vibe-talk never
/// received.
#[must_use]
pub fn upstream_clear_request(
    api_base: &str,
    channel: &ChannelId,
    through: &MessageId,
    dry_run: bool,
) -> PreparedRequest {
    PreparedRequest {
        method: "POST",
        url: format!(
            "{}/channels/{}/upstream-clear",
            api_base.trim_end_matches('/'),
            channel.as_str()
        ),
        body: Some(serde_json::json!({ "message_id": through.as_str(), "dry_run": dry_run })),
    }
}

/// Read the bridge's answer to [`upstream_clear_request`].
///
/// # Errors
///
/// [`ChatError::Shape`] when `target`, `advanced` or `dry_run` is missing, or `previous` is neither
/// a string nor null. `scope` defaults to `space`. `dry_run` is required because the loop checks it
/// against what it asked: a bridge that does not say cannot be trusted with a dry run.
pub fn parse_upstream_clear(
    value: &serde_json::Value,
) -> Result<crate::chat::UpstreamClearOutcome, ChatError> {
    let shape = |what: &str| ChatError::Shape(format!("upstream clear answer {what}"));
    let target = value
        .get("target")
        .and_then(serde_json::Value::as_str)
        .filter(|target| !target.is_empty())
        .ok_or_else(|| shape("has no target"))?;
    let advanced = value
        .get("advanced")
        .and_then(serde_json::Value::as_bool)
        .ok_or_else(|| shape("does not say whether the cursor advanced"))?;
    let previous = match value.get("previous") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(previous)) => Some(previous.clone()),
        Some(_) => return Err(shape("has a previous cursor that is not a string")),
    };
    Ok(crate::chat::UpstreamClearOutcome {
        scope: value
            .get("scope")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("space")
            .to_owned(),
        target: target.to_owned(),
        previous,
        advanced,
        dry_run: value
            .get("dry_run")
            .and_then(serde_json::Value::as_bool)
            .ok_or_else(|| shape("does not say whether it was a dry run"))?,
    })
}

/// Read a [`BotIdentity`] out of Discord's answer to [`identity_request`].
///
/// # Errors
///
/// Returns [`DiscordError::Shape`] when the payload carries no string `id`. The username is
/// allowed to be absent — it is a label, and refusing an otherwise perfectly good identity over a
/// missing display name would turn a cosmetic difference into a failed credential check.
pub fn parse_identity(value: &serde_json::Value) -> Result<ChatIdentity, ChatError> {
    let id = value
        .get("id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            ChatError::Shape("the identity answer has no string \"id\" field".to_owned())
        })?;
    Ok(ChatIdentity {
        id: id.to_owned(),
        username: value
            .get("username")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("(no username)")
            .to_owned(),
        workspace: None,
    })
}

/// Build the request that posts a message.
///
/// # Errors
///
/// Returns [`DiscordError::Refused`] when the content is empty or longer than Discord accepts, so
/// the rejection happens here rather than as an opaque 400 from Discord.
pub fn post_request(
    api_base: &str,
    channel: &ChannelId,
    content: &str,
    reply_to: Option<&MessageId>,
) -> Result<PreparedRequest, ChatError> {
    post_request_with_nonce(
        api_base,
        channel,
        content,
        reply_to,
        None,
        &crate::chat::PostLimit::chars(DISCORD_MAX_CONTENT_LEN),
    )
}

/// [`post_request`], with a nonce and the provider's own post limit: Discord's 2000 characters,
/// or what a bridge was configured to accept. `#263 post-split-per-provider`.
fn post_request_with_nonce(
    api_base: &str,
    channel: &ChannelId,
    content: &str,
    reply_to: Option<&MessageId>,
    nonce: Option<&str>,
    limit: &crate::chat::PostLimit,
) -> Result<PreparedRequest, ChatError> {
    if content.trim().is_empty() {
        return Err(ChatError::Refused("message content is empty".to_owned()));
    }
    if let Some(refusal) = limit.refusal(content) {
        return Err(ChatError::Refused(refusal));
    }
    // Mentions, exactly and only the ones the text itself names.
    //
    // `parse: []` disables Discord's own scan of the body, which is what keeps a model that
    // repeated "@everyone" back from paging the whole server. But it disables user pings too, so
    // an empty `allowed_mentions` would make `<@123>` render as a mention and notify nobody —
    // silently, which is the worst of both. Listing the ids found in the body restores the ping
    // for those users while leaving @everyone, @here, and roles unreachable.
    let mut mentioned = mentioned_user_ids(content);
    // Discord's own ceiling; over it the whole request is rejected, so cut here instead.
    mentioned.truncate(DISCORD_MAX_MENTIONED_USERS);
    let mut body = json!({
        "content": content,
        "allowed_mentions": {
            "parse": [],
            "users": mentioned.iter().map(UserId::as_str).collect::<Vec<_>>(),
        },
    });
    if let Some(target) = reply_to {
        body["message_reference"] = json!({ "message_id": target.as_str() });
    }
    if let Some(nonce) = nonce {
        if nonce.is_empty()
            || nonce.len() > 128
            || !nonce.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
            })
        {
            return Err(ChatError::Refused(
                "message nonce must be 1 to 128 path-safe ASCII characters".to_owned(),
            ));
        }
        body["nonce"] = json!(nonce);
    }
    Ok(PreparedRequest {
        method: "POST",
        url: format!(
            "{}/channels/{}/messages",
            api_base.trim_end_matches('/'),
            channel.as_str()
        ),
        body: Some(body),
    })
}

/// Adapt Discord attachments and embeds to the existing bounded, escaped file-line formatter.
/// The links are only rendered; no attachment or preview is fetched.
fn discord_body(value: &serde_json::Value) -> String {
    use serde_json::{json, Value};
    let text = value
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let attachments = value
        .get("attachments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|file| file.is_object())
        .map(|file| {
            json!({
                "name": file.get("filename"), "mimetype": file.get("content_type"),
                "permalink": file.get("url"),
            })
        });
    let embeds = value
        .get("embeds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|embed| embed.is_object())
        .map(|embed| {
            let url = embed
                .get("url")
                .and_then(Value::as_str)
                .or_else(|| embed.get("image")?.get("url")?.as_str());
            let name = embed
                .get("title")
                .and_then(Value::as_str)
                .filter(|name| !name.trim().is_empty())
                .or(url)
                .or_else(|| embed.get("description")?.as_str())
                .unwrap_or("an embed");
            json!({"name": name, "pretty_type": "embed", "permalink": url})
        });
    let files = Value::Array(attachments.chain(embeds).collect());
    crate::slack::files::body(text.to_owned(), Some(&files))
}

/// Convert one Discord message object into this server's [`Message`].
///
/// # Errors
///
/// Returns [`DiscordError::Shape`] when a required field is absent or the wrong type.
pub fn parse_message(value: &serde_json::Value) -> Result<Message, ChatError> {
    let field = |name: &str| -> Result<String, ChatError> {
        value
            .get(name)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| ChatError::Shape(format!("message is missing a string {name:?}")))
    };
    let author = value
        .get("author")
        .ok_or_else(|| ChatError::Shape("message is missing an author".to_owned()))?;
    let name = author
        .get("global_name")
        .and_then(serde_json::Value::as_str)
        .or_else(|| author.get("username").and_then(serde_json::Value::as_str))
        .ok_or_else(|| ChatError::Shape("author has no username".to_owned()))?;
    let author_id = author
        .get("id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| ChatError::Shape("author has no id".to_owned()))?;
    Ok(Message {
        system: None,
        thread: value
            .get("thread")
            .filter(|thread| !thread.is_null())
            .map(|thread| {
                if thread.get("is_root").is_some() {
                    // `#2812`: binding is this server's serve-time fact; a bridge copy's
                    // claim is stripped at ingest, as hue is overwritten at serve time.
                    // `#3453`: the system class goes the same way, which covers
                    // bridge pages as well as bridge messages.
                    serde_json::from_value::<crate::threads::MessageThread>(thread.clone())
                        .map(|mut thread| {
                            thread.binding = None;
                            thread.system = None;
                            thread
                        })
                        .map_err(|error| {
                            ChatError::Shape(format!("invalid thread membership: {error}"))
                        })
                } else {
                    let id = thread
                        .get("id")
                        .and_then(serde_json::Value::as_str)
                        .ok_or_else(|| ChatError::Shape("thread object has no id".to_owned()))?;
                    let mut membership = native_membership(
                        id,
                        true,
                        thread
                            .get("message_count")
                            .and_then(serde_json::Value::as_u64),
                    );
                    membership.root_message_id = Some(MessageId(field("id")?));
                    Ok(membership)
                }
            })
            .transpose()?,
        id: MessageId(field("id")?),
        channel_id: ChannelId(field("channel_id")?),
        author: name.to_owned(),
        author_id: UserId(author_id.to_owned()),
        author_is_bot: author
            .get("bot")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        timestamp: field("timestamp")?,
        // Discord's `edited_timestamp`, null on a message never edited, which the Google Chat bridge
        // may send too. `#320 slack-edited-mark`.
        edited_timestamp: value
            .get("edited_timestamp")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|at| !at.is_empty())
            .map(str::to_owned),
        // Left EMPTY on purpose. This layer holds no configuration and therefore does not know the
        // operator's zone; `crate::ops::stamp` is the single place that fills it in. See
        // `crate::model::Message::spoken_time`.
        spoken_time: String::new(),
        // `message_reference.message_id`. Discord uses this object for several kinds of reference
        // — a reply, a forward, a crosspost — and only reports the id we care about on the ones
        // that have one, so a missing or non-string value is an ordinary message rather than a
        // shape error. This is deliberately NOT read from `referenced_message`: that is the whole
        // embedded parent object, it is absent when the parent was deleted, and this server needs
        // only the id.
        reply_to: value
            .get("message_reference")
            .and_then(|reference| reference.get("message_id"))
            .and_then(serde_json::Value::as_str)
            .map(|id| MessageId(id.to_owned())),
        // Attachment/embed-only posts must remain visible under the empty-message filter.
        content: discord_body(value),
        // Empty for the same reason as `spoken_time` above, and one more: how this server's voice
        // reads a message is an application decision, not something a chat adapter gets a say in.
        // See `crate::model::Message::spoken_content`.
        spoken_content: String::new(),
        content_html: String::new(),
        noise: false,
        bridge_warning: false,
        labels: Vec::new(),
        plain_labels: Vec::new(),
        manual_labels: Vec::new(),
        reactions: parse_reactions(value.get("reactions")),
        heading: None,
        mentions: Vec::new(),
        upstream_url: None,
        upstream_app_url: None,
        op_key: None,
        observed_ms: None,
        sent_refs: Vec::new(),
        sent_vestigial: false,
    })
}

/// Discord uses the starter's message id as the thread id.
pub(super) fn native_membership(
    id: &str,
    root: bool,
    replies: Option<u64>,
) -> crate::threads::MessageThread {
    crate::threads::MessageThread {
        class: None,
        system: None,
        hue: None,
        display_name: None,
        summary: None,
        id: id.to_owned(),
        root_message_id: Some(MessageId(id.to_owned())),
        is_root: root,
        broadcast: false,
        reply_count: replies,
        // Threads created before July 2022 have counters capped at 50. The wire count does
        // not promise exactness for every thread, so do not promote it to an exact count.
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
    }
}

/// The most distinct emoji one message keeps. `#219 emoji-reactions`. Channel content sets the
/// number, so it is bounded; past it the rest are dropped, in the order the provider listed them.
pub const MAX_REACTIONS: usize = 50;

/// The longest emoji or custom name kept, in characters. A standard emoji is a handful of code
/// points even as a family or with a skin tone; a custom name is a short word.
pub const MAX_REACTION_CHARS: usize = 64;

/// The tallies of a Discord message's `reactions` array, which the Google Chat bridge speaks too.
/// `#219 emoji-reactions`.
///
/// Absent or null is `None`, and so is anything that is not an array: this copy says nothing
/// about reactions, which is not the same as saying there are none. Lenient inside the array,
/// because no reaction is worth failing a message read for: an entry without a count above zero,
/// or with neither a name nor an id, is skipped. A custom emoji is one with an `id`; it keeps its
/// name, colons trimmed, as the text to show, or `emoji` when its name is gone (Discord sends
/// null for a deleted one).
#[must_use]
pub fn parse_reactions(value: Option<&serde_json::Value>) -> Option<Vec<Reaction>> {
    fn text(value: Option<&serde_json::Value>) -> Option<&str> {
        value
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
    }
    let items = value?.as_array()?;
    let bounded = |text: &str| text.chars().take(MAX_REACTION_CHARS).collect::<String>();
    let reactions = items
        .iter()
        .filter_map(|item| {
            let count = item.get("count").and_then(serde_json::Value::as_u64)?;
            if count == 0 {
                return None;
            }
            let emoji = item.get("emoji");
            let name = text(emoji.and_then(|emoji| emoji.get("name")));
            let id = text(emoji.and_then(|emoji| emoji.get("id")));
            let (emoji, custom) = match (id, name) {
                (Some(_), name) => (
                    name.map(|name| name.trim_matches(':'))
                        .filter(|name| !name.is_empty())
                        .unwrap_or("emoji"),
                    true,
                ),
                (None, Some(name)) => (name, false),
                (None, None) => return None,
            };
            Some(Reaction {
                emoji: bounded(emoji),
                custom,
                custom_id: id.map(bounded),
                count: u32::try_from(count).unwrap_or(u32::MAX),
                // Discord's `me` is the token's own account, which need not be the owner's.
                owner_reacted: false,
            })
        })
        .take(MAX_REACTIONS)
        .collect();
    Some(reactions)
}

/// Convert a Discord message-list payload, normalizing to oldest-first.
///
/// # Errors
///
/// Returns [`DiscordError::Shape`] when the payload is not an array of understandable messages.
pub fn parse_message_list(value: &serde_json::Value) -> Result<Vec<Message>, ChatError> {
    let items = value
        .as_array()
        .ok_or_else(|| ChatError::Shape("expected a JSON array of messages".to_owned()))?;
    let mut messages = items
        .iter()
        .map(parse_message)
        .collect::<Result<Vec<_>, _>>()?;
    crate::model::sort_oldest_first(&mut messages);
    Ok(messages)
}

/// Copy the headers this client reads out of a reqwest response.
///
/// Only the rate-limit family, and only when the value is valid ASCII — nothing else here has any
/// use for a header, and copying the whole map would put an `Authorization` echo or a cookie into
/// a struct that ends up in a log line.
fn rate_limit_headers(headers: &reqwest::header::HeaderMap) -> Headers {
    const READ: [&str; 6] = [
        "retry-after",
        "x-ratelimit-bucket",
        "x-ratelimit-global",
        "x-ratelimit-remaining",
        "x-ratelimit-reset-after",
        "x-ratelimit-scope",
    ];
    let mut out = Headers::new();
    for name in READ {
        if let Some(value) = headers.get(name).and_then(|value| value.to_str().ok()) {
            out = out.with(name, value);
        }
    }
    out
}

/// Discord's own `nonce` for an operation key. `#465 replication-c6-op-key-marker`.
///
/// Discord takes a nonce of at most 25 characters and, with `enforce_nonce`, answers a repeat
/// from the same author within a few minutes with the first message instead of posting again.
/// A key (a part's key especially, [`crate::ops::part_key`]) is longer than that, so it is folded
/// to `vt` and the 16 hex digits of its 64-bit FNV-1a hash: the same key gives the same nonce on
/// every attempt, and two keys of one author's posts in one window do not meet by chance.
#[must_use]
pub fn discord_op_nonce(key: &str) -> String {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let hash = key.bytes().fold(OFFSET, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(PRIME)
    });
    format!("vt{hash:016x}")
}

/// How long Discord recognises a repeated `nonce` under `enforce_nonce`: "the past few minutes",
/// read as two. `#465 replication-c6-op-key-marker`.
pub const DISCORD_NONCE_WINDOW_SECONDS: u64 = 120;

/// Ask Discord itself to post at most once per `nonce` within its window. `#465 replication-c6-op-key-marker`.
fn enforce_nonce(request: &mut PreparedRequest) {
    if let Some(body) = request.body.as_mut() {
        body["enforce_nonce"] = json!(true);
    }
}

fn fresh_post_nonce() -> String {
    use base64::Engine as _;

    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).expect("the system CSPRNG must be available to mint a post nonce");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn redact_provider_text(text: &str, bot_token: &Secret) -> String {
    let secret = bot_token.expose();
    if secret.is_empty() {
        text.to_owned()
    } else {
        text.replace(secret, "<redacted>")
    }
}

/// A live Discord client.
#[derive(Debug)]
pub struct HttpDiscordClient {
    provider_name: String,
    thread_api: crate::threads::ThreadApi,
    thread_inventory: threading::InventoryCache,
    client: reqwest::Client,
    api_base: String,
    bot_token: Secret,
    request_timeout: std::time::Duration,
    channel_registration: bool,
    upstream_read_marks: bool,
    owner_user_id: Option<String>,
    /// The account this client posts as, as `identity` last reported it (`#2723`).
    posting: std::sync::Mutex<Option<crate::chat::ChatIdentity>>,
    /// The most one post may carry; see [`DiscordConfig::post_limit`].
    post_limit: crate::chat::PostLimit,
    /// Whether posts go with their mention syntax defused; see [`DiscordConfig::defuses_mentions`].
    defuses_mentions: bool,
    /// Which bridge endpoint answers a read of the newest messages. `#208 persistent-cache`.
    recent: crate::config::RecentReads,
    /// Whether the bridge reads a span of time itself; see [`range_request`]. remote-ops-audit
    /// W10 `#287 bulk-reads`.
    range_reads: bool,
    /// Whether the bridge looks several messages up by id itself; see [`ids_request`].
    /// remote-ops-audit W11 `#287 bulk-reads`.
    id_reads: bool,
    /// Whether the bridge answers channel heads itself; see [`heads_request`]. remote-ops-audit
    /// W12 `#287 bulk-reads`.
    head_reads: bool,
    /// Whether the bridge reads the newest messages of several channels itself; see
    /// [`recent_request`]. remote-ops-audit W13 `#287 bulk-reads`.
    recent_many_reads: bool,
    /// Whether the bridge reads the newest messages of several threads of a channel itself; see
    /// [`threads_request`]. remote-ops-audit W14 `#287 bulk-reads`.
    thread_reads: bool,
    /// Which Discord server each channel belongs to, learned the first time its head is read, so
    /// every later head read of a server's channels is one request. remote-ops-audit W12
    /// `#287 bulk-reads`; see `heads`.
    guilds: heads::GuildCache,
    /// The Discord server (guild) the operator said these channels live in, when they have:
    /// what a message's Discord address needs for its first segment. `#408 copy-upstream-link`.
    guild_id: Option<String>,
    /// The bulk reads the bridge showed it does not serve, though configured to. Fix round 1 of
    /// remote-ops-audit W10 and W11 `#287 bulk-reads`.
    unserved: Unserved,
    /// Discord's rate limits, obeyed. Shared by every request this client makes, which is what
    /// lets one channel's 429 stop the *next* request on that channel before it is sent, and a
    /// global 429 stop all of them. See [`super::ratelimit`].
    limiter: RateLimiter,
    /// The bridge's channel-directory pages, by search, cursor and size, so the same search asked
    /// again while it is kept answers at once. `#371 channel-search-hash`.
    directory_pages: crate::directory::Kept<DirectoryKey, crate::directory::DirectoryPage>,
}

/// What one channel-directory page was asked for: the search (as the bridge is sent it), the
/// cursor and the size.
type DirectoryKey = (Option<String>, Option<String>, u16);

impl HttpDiscordClient {
    /// Whether this client talks to Discord's own API rather than a compatible bridge: only then
    /// does a post carry Discord's `nonce` and `enforce_nonce`, fields a bridge's contract does not
    /// name. `#465 replication-c6-op-key-marker`.
    pub(super) fn is_discord_itself(&self) -> bool {
        crate::config::is_official_discord_api_base(&self.api_base)
    }

    /// Build a client from the Discord section of the configuration.
    ///
    /// # Errors
    ///
    /// Returns [`DiscordError::Transport`] when the underlying HTTP client cannot be built.
    pub fn new(config: &DiscordConfig) -> Result<Self, ChatError> {
        if config.channel_registration
            && crate::config::is_official_discord_api_base(&config.api_base)
        {
            return Err(ChatError::Refused(
                "channel registration cannot target Discord's official API".to_owned(),
            ));
        }
        if config.thread_api == crate::threads::ThreadApi::Bridge
            && crate::config::is_official_discord_api_base(&config.api_base)
        {
            return Err(ChatError::Refused(
                "bridge threading requires the API base of a compatible bridge".to_owned(),
            )
            .with_provider(&config.provider_name));
        }
        let client = crate::egress::client_builder()
            .user_agent(concat!(
                "vibe-talk (https://github.com/rrnewton/agent-utils, ",
                env!("CARGO_PKG_VERSION"),
                ")"
            ))
            .timeout(std::time::Duration::from_secs(
                config.request_timeout_seconds,
            ))
            .build()
            .map_err(|e| {
                ChatError::Transport(e.to_string()).with_provider(&config.provider_name)
            })?;
        Ok(Self {
            directory_pages: crate::directory::Kept::default(),
            provider_name: config.provider_name.clone(),
            thread_api: config.thread_api,
            thread_inventory: threading::InventoryCache::default(),
            client,
            api_base: config.api_base.clone(),
            bot_token: config.bot_token.clone(),
            request_timeout: std::time::Duration::from_secs(config.request_timeout_seconds),
            channel_registration: config.channel_registration,
            upstream_read_marks: config.upstream_read_marks,
            owner_user_id: config.owner_user_id.clone(),
            post_limit: config.post_limit(),
            defuses_mentions: config.defuses_mentions(),
            recent: config.recent,
            range_reads: config.range_reads,
            id_reads: config.id_reads,
            head_reads: config.head_reads,
            recent_many_reads: config.recent_many_reads,
            thread_reads: config.thread_reads,
            guilds: heads::GuildCache::default(),
            guild_id: config
                .guild_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned),
            unserved: Unserved::default(),
            limiter: RateLimiter::new(),
            posting: std::sync::Mutex::new(None),
        })
    }

    /// The rate-limit state this client shares across every request.
    #[must_use]
    pub fn limiter(&self) -> &RateLimiter {
        &self.limiter
    }

    /// Send a prepared request, obeying Discord's rate limits within a bounded budget.
    ///
    /// The retry lives here rather than in the caller because the bucket state has to be shared:
    /// a per-caller retry would have every route rediscovering the same closed window one rejected
    /// request at a time.
    async fn send(&self, request: PreparedRequest) -> Result<serde_json::Value, ChatError> {
        self.send_with_timeout(request, self.request_timeout).await
    }

    async fn send_with_timeout(
        &self,
        request: PreparedRequest,
        timeout: std::time::Duration,
    ) -> Result<serde_json::Value, ChatError> {
        let method = match request.method {
            "GET" => reqwest::Method::GET,
            "POST" => reqwest::Method::POST,
            "DELETE" => reqwest::Method::DELETE,
            other => return Err(ChatError::Refused(format!("unsupported method {other}"))),
        };
        let url = &request.url;
        let body = request.body.as_ref();
        self.limiter
            .run(request.method, url, || async {
                // Each attempt is one request to the far end, counted against the operation
                // sending it; the limiter calls this only for a request it lets go.
                crate::upstream_profile::count_call();
                let mut builder = self
                    .client
                    .request(method.clone(), url)
                    .timeout(timeout)
                    .header(
                        reqwest::header::AUTHORIZATION,
                        authorization_header(&self.bot_token),
                    );
                if let Some(body) = body {
                    builder = builder.json(body);
                }
                let response = builder
                    .send()
                    .await
                    .map_err(|e| ChatError::Transport(e.to_string()))?;
                let status = response.status();
                let headers = rate_limit_headers(response.headers());
                let text = response
                    .text()
                    .await
                    .map_err(|e| ChatError::Transport(e.to_string()))?;
                // Before the generic failure path: a 429 is an instruction to wait, not an error
                // to report. Surfacing it as one is what used to turn a transient burst into an
                // HTTP 502 for whoever asked the question.
                if let Some(limit) = parse_rate_limit(status.as_u16(), &headers, &text) {
                    return Ok(Attempt::Limited(limit));
                }
                if !status.is_success() {
                    // Truncate: a Discord error body is short, but an intermediary's error page is
                    // not, and this string ends up in a log.
                    let body = redact_provider_text(&text, &self.bot_token)
                        .chars()
                        .take(500)
                        .collect();
                    return Err(ChatError::Status {
                        status: status.as_u16(),
                        body,
                    });
                }
                // Write-only provider operations commonly answer with 204 No Content. Represent
                // an empty successful body as JSON null: callers that need a payload will still
                // reject it in their shape parser, while actions such as an upstream read mark can
                // accept the success without inventing a response-body requirement.
                let value = if text.trim().is_empty() {
                    serde_json::Value::Null
                } else {
                    serde_json::from_str(&text).map_err(|e| ChatError::Shape(e.to_string()))?
                };
                Ok(Attempt::Done(value, headers))
            })
            .await
    }
}

#[async_trait]
impl ChatClient for HttpDiscordClient {
    fn provider_name(&self) -> &str {
        &self.provider_name
    }

    fn is_discord_itself(&self) -> bool {
        HttpDiscordClient::is_discord_itself(self)
    }

    fn claims_source(&self, source: &str) -> crate::chat::SourceClaim {
        // A registration bridge resolves references upstream, so only it can say what it accepts.
        // Direct Discord accepts nothing but its own decimal snowflakes.
        if self.channel_registration {
            crate::chat::SourceClaim::Possible
        } else if !source.is_empty() && source.bytes().all(|byte| byte.is_ascii_digit()) {
            crate::chat::SourceClaim::Certain
        } else {
            crate::chat::SourceClaim::Never
        }
    }

    fn self_author_id(&self) -> Option<String> {
        super::self_user_id_from_token(self.bot_token.expose())
    }

    fn self_author(&self) -> crate::chat::SelfAuthor {
        // The token answers at once for a native client, and an identity
        // read the server already made answers where it doesn't (`#3470`).
        // Past that, only Discord itself is pending: its identity read
        // names the account, where a bridge's token isn't a snowflake and
        // nothing promises its `/users/@me` will name one either. Threads
        // turned off against a bridge's address is a bridge for this
        // question, whatever its thread setting says.
        if let Some(id) = self.self_author_id() {
            return crate::chat::SelfAuthor::Known(id);
        }
        if let Some(identity) = self.posting_identity() {
            return crate::chat::SelfAuthor::Known(identity.id);
        }
        if self.is_discord_itself() || self.thread_api == crate::threads::ThreadApi::Native {
            crate::chat::SelfAuthor::Pending
        } else {
            crate::chat::SelfAuthor::Unavailable
        }
    }

    fn owner_author_id(&self) -> Option<String> {
        self.owner_user_id.clone()
    }

    /// The message's address in the service behind this client. `#408 copy-upstream-link`.
    ///
    /// The two shapes are told apart by the ids themselves, as they never overlap: a Google
    /// Chat bridge's channels and threads are Chat resource names (`spaces/…`), which
    /// [`crate::upstream_url::google_chat_url`] forms the web client's address from, and
    /// Discord's are snowflakes, whose address needs the guild. A `discord.com` address is
    /// formed only against Discord itself: a bridge for another service may present its own
    /// numeric ids, and stamping Discord's host onto them would hand the reader a confident
    /// link to a message that does not exist there.
    ///
    /// A thread reply's segment is its THREAD channel, as Discord's own copy-link writes it:
    /// a native thread read serves its replies under the parent channel's id with the thread
    /// in the thread record, and a link naming the parent finds no such message. The guild is
    /// the server a head read has learned the channel belongs to — that channel's own, over a
    /// configured one (a bot in two servers), and a channel a head read found in NO server (a
    /// direct message) forms none however the guild is configured. A thread read as a channel
    /// of its own is in no server's list either and forms none — absent, never wrong.
    fn upstream_url(
        &self,
        channel: &ChannelId,
        id: &MessageId,
        thread: Option<&crate::threads::MessageThread>,
    ) -> Option<String> {
        if let Some(url) =
            crate::upstream_url::google_chat_url(channel.as_str(), id.as_str(), thread)
        {
            return Some(url);
        }
        if !crate::config::is_official_discord_api_base(&self.api_base) {
            return None;
        }
        let in_thread = thread.is_some_and(|thread| !thread.is_root);
        let segment = match thread.filter(|_| in_thread) {
            Some(thread) if crate::upstream_url::is_snowflake(&thread.id) => thread.id.as_str(),
            _ => channel.as_str(),
        };
        let guild = match self.guilds.home_of(channel.as_str()) {
            Some(heads::Home::Server(guild)) => Some(guild),
            Some(heads::Home::Alone) if !in_thread => None,
            _ => self.guild_id.clone(),
        }?;
        crate::upstream_url::discord_message_url(&guild, segment, id.as_str())
    }

    fn supports_threading(&self) -> bool {
        self.thread_api != crate::threads::ThreadApi::Off
    }

    fn post_limit(&self, _channel: &ChannelId) -> crate::chat::PostLimit {
        self.post_limit
    }

    fn defuses_mentions(&self, _channel: &ChannelId) -> bool {
        self.defuses_mentions
    }

    /// A bridge's own thread for the first part, as its answer reported it. `#263
    /// post-split-per-provider`. Every Google Chat message carries one, so the rest of a long
    /// post goes under the first part rather than after it.
    ///
    /// None from Discord itself, natively threaded or not: a message posted here is not a thread
    /// until one is started from it, which this route does not do, so a long post stays a run of
    /// consecutive messages there, as it always was.
    fn continuation_thread(&self, _channel: &ChannelId, first: &Message) -> Option<String> {
        if self.thread_api != crate::threads::ThreadApi::Bridge {
            return None;
        }
        first.thread.as_ref().map(|thread| thread.id.clone())
    }

    async fn fetch_timeline(
        &self,
        channel: &ChannelId,
        request: &crate::threads::TimelineRequest,
    ) -> Result<crate::threads::TimelinePage, ChatError> {
        self.timeline(channel, request)
            .await
            .map_err(|error| error.with_provider(self.provider_name()))
    }

    async fn post_in_thread(
        &self,
        channel: &ChannelId,
        thread_id: &str,
        content: &str,
        reply_to: Option<&MessageId>,
    ) -> Result<Message, ChatError> {
        self.post_in_thread_keyed(channel, thread_id, content, reply_to, None)
            .await
    }

    /// `#195 send-resilience`. Both post routes carry the nonce the bridge contract makes its
    /// provider request id — main posts under registration, thread posts on the bridge thread
    /// API — so a key given as that nonce names one post however often it is sent. A native
    /// thread post goes to Discord itself, which honours no such field, so it is excluded.
    fn supports_idempotent_posts(&self) -> bool {
        self.channel_registration && self.thread_api != crate::threads::ThreadApi::Native
    }

    /// `#465 replication-c6-op-key-marker`. A registration bridge makes the key its provider request id — a client-assigned
    /// message id on Google Chat — so a repeat can never post twice ([`Self::supports_idempotent_posts`]).
    /// Discord itself recognises a repeated `nonce` for a few minutes. Neither returns the key on
    /// a later read. Anything else (a bridge without registration, or one whose thread posts go
    /// to Discord's own threads) carries nothing it can promise.
    fn op_key_carrier(&self, _channel: &ChannelId) -> crate::chat::OpKeyCarrier {
        let dedupes = if self.supports_idempotent_posts() {
            crate::chat::OpKeyDedupe::Always
        } else if !self.channel_registration && self.is_discord_itself() {
            crate::chat::OpKeyDedupe::Within {
                seconds: DISCORD_NONCE_WINDOW_SECONDS,
            }
        } else {
            crate::chat::OpKeyDedupe::Never
        };
        crate::chat::OpKeyCarrier {
            carried: dedupes != crate::chat::OpKeyDedupe::Never,
            dedupes,
            readable: false,
        }
    }

    async fn post_in_thread_keyed(
        &self,
        channel: &ChannelId,
        thread_id: &str,
        content: &str,
        reply_to: Option<&MessageId>,
        key: Option<&str>,
    ) -> Result<Message, ChatError> {
        self.thread_post(channel, thread_id, content, reply_to, key)
            .await
            .map_err(|error| error.with_provider(self.provider_name()))
    }

    async fn open_thread(
        &self,
        channel: &ChannelId,
        title: &str,
        content: &str,
        key: Option<&str>,
    ) -> Result<Message, ChatError> {
        self.thread_open(channel, title, content, key)
            .await
            .map_err(|error| error.with_provider(self.provider_name()))
    }

    fn thread_container(&self, channel: &ChannelId) -> bool {
        self.known_thread_container(channel)
    }

    async fn fetch_thread_message(
        &self,
        channel: &ChannelId,
        thread_id: &str,
        message_id: &MessageId,
    ) -> Result<Message, ChatError> {
        self.thread_message(channel, thread_id, message_id)
            .await
            .map_err(|error| error.with_provider(self.provider_name()))
    }

    fn supports_channel_registration(&self) -> bool {
        self.channel_registration
    }

    async fn register_channel(
        &self,
        source: &str,
        label: &str,
    ) -> Result<RegisteredChannel, ChatError> {
        async {
            if !self.channel_registration {
                return Err(ChatError::Refused(
                    "channel registration is disabled; ask the deployment operator to enable it for this backend"
                        .to_owned(),
                ));
            }
            let value = self
                .send(register_channel_request(&self.api_base, source, label))
                .await?;
            match parse_registered_channel(&value) {
                Ok(registered) => {
                    if registered.id.as_str() == self.bot_token.expose() {
                        return Err(ChatError::Shape(
                            "channel registration answer used the configured credential as its id"
                                .to_owned(),
                        ));
                    }
                    Ok(registered)
                }
                Err(error) => {
                    // A bridge can create the registration and then answer with a malformed optional
                    // policy. Once the stable id and `created` bit are trustworthy, compensate before
                    // returning the shape error so the failed local add does not leak an upstream row.
                    if let Ok((id, true)) = parse_registration_identity(&value) {
                        if id.as_str() != self.bot_token.expose() {
                            if let Err(cleanup) = self
                                .send(unregister_channel_request(&self.api_base, &id))
                                .await
                            {
                                tracing::warn!(channel = %id, %cleanup, "could not roll back malformed channel registration response");
                            }
                        }
                    }
                    Err(error)
                }
            }
        }
        .await
        .map_err(|error| error.with_provider(self.provider_name()))
    }

    fn supports_channel_discovery(&self) -> bool {
        self.channel_registration
    }

    fn forget_channel_directory(&self) {
        self.directory_pages.forget();
    }

    async fn discover_channels(
        &self,
        request: &crate::directory::DirectoryRequest,
    ) -> Result<crate::directory::DirectoryPage, ChatError> {
        // Local state only (`#3201 vibe-talk-directory-pending-first`): a kept
        // page at any age, dated past its keep with its refresh recorded; a
        // missing one empty `pending`, or its stored behind failure, consumed.
        async {
            if !self.channel_registration {
                return Err(ChatError::Refused(
                    "channel discovery needs channel registration, which is disabled for this backend"
                        .to_owned(),
                ));
            }
            let key = (
                request
                    .query
                    .as_deref()
                    .and_then(crate::directory::name_filter),
                request.cursor.clone(),
                request.limit,
            );
            if let Some((mut kept, age)) = self.directory_pages.get_kept(&key) {
                if age >= self.directory_pages.keep() {
                    self.directory_pages.want(key);
                    kept.as_of_ms = Some(
                        crate::ops::now_ms()
                            .saturating_sub(i64::try_from(age.as_millis()).unwrap_or(i64::MAX)),
                    );
                }
                return Ok(kept);
            }
            if let Some(error) = self.directory_pages.take_failure(&key) {
                return Err(error);
            }
            self.directory_pages.want(key);
            Ok(crate::directory::DirectoryPage {
                partial: true,
                pending: true,
                ..Default::default()
            })
        }
        .await
        .map_err(|error| error.with_provider(self.provider_name()))
    }

    /// Fetch the directory pages answers recorded, behind them, newest first
    /// (typing supersedes: the current search never queues behind abandoned
    /// ones), filing each page or its failure by key. No warm override: a
    /// startup guess at a query would leave its failure lying in wait for the
    /// first browse. `#3201 vibe-talk-directory-pending-first`.
    async fn refresh_channel_directory(&self) {
        if !self.channel_registration || !self.directory_pages.claim_refresh() {
            return;
        }
        loop {
            while let Some(key) = self.directory_pages.take_wanted() {
                if self.directory_pages.get(&key).is_some() {
                    self.directory_pages.done(&key);
                    continue;
                }
                let request = crate::directory::DirectoryRequest {
                    query: key.0.clone(),
                    cursor: key.1.clone(),
                    limit: key.2,
                };
                let generation = self.directory_pages.generation();
                let result = async {
                    let value = self
                        .send(channel_directory_request(&self.api_base, &request)?)
                        .await?;
                    crate::directory::parse_directory_page(&value, request.limit)
                }
                .await;
                self.directory_pages.finish(&key, generation, result);
            }
            if !self.directory_pages.refresh_done() {
                break;
            }
        }
    }

    async fn unregister_channel(&self, channel: &ChannelId) -> Result<(), ChatError> {
        async {
            if !self.channel_registration {
                return Err(ChatError::Refused(
                    "channel registration is disabled; ask the deployment operator to enable it for this backend"
                        .to_owned(),
                ));
            }
            let _ = self
                .send(unregister_channel_request(&self.api_base, channel))
                .await?;
            Ok(())
        }
        .await
        .map_err(|error| error.with_provider(self.provider_name()))
    }

    fn supports_upstream_read_mark(&self) -> bool {
        self.upstream_read_marks
    }

    async fn probe_channel(
        &self,
        channel: &ChannelId,
        limit: u16,
    ) -> Result<Vec<Message>, ChatError> {
        if self.thread_api == crate::threads::ThreadApi::Native {
            self.native_probe(channel, limit)
                .await
                .map_err(|error| error.with_provider(self.provider_name()))
        } else {
            self.fetch_recent(channel, limit).await
        }
    }

    fn credential_fingerprint(
        &self,
        salt: &[u8],
        provider_key: &str,
        account_id: &str,
        workspace_id: Option<&str>,
    ) -> Option<String> {
        // Everything the identity request depends on: the bot token and the API
        // base it is asked at (`#2962`).
        Some(crate::chat::credential_fingerprint_hmac(
            salt,
            provider_key,
            account_id,
            workspace_id,
            &[self.bot_token.expose().as_bytes(), self.api_base.as_bytes()],
        ))
    }

    async fn identity(&self) -> Result<ChatIdentity, ChatError> {
        let identity = async {
            let value = self.send(identity_request(&self.api_base)).await?;
            parse_identity(&value)
        }
        .await
        .map_err(|error| error.with_provider(self.provider_name()))?;
        *self
            .posting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(identity.clone());
        Ok(identity)
    }

    fn posting_identity(&self) -> Option<crate::chat::ChatIdentity> {
        self.posting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    async fn fetch_page(
        &self,
        channel: &ChannelId,
        limit: u16,
        before: Option<&MessageId>,
        after: Option<&MessageId>,
    ) -> Result<Vec<Message>, ChatError> {
        async {
            let request = page_request(&self.api_base, channel, limit, before, after)?;
            let value = self.send(request).await?;
            parse_message_list(&value)
        }
        .await
        .map_err(|error| error.with_provider(self.provider_name()))
    }

    /// `#208 persistent-cache`. With `recent_view = "flat"` the bridge's Flat view answers;
    /// otherwise `/messages`, exactly as before.
    async fn fetch_recent(
        &self,
        channel: &ChannelId,
        limit: u16,
    ) -> Result<Vec<Message>, ChatError> {
        Ok(self.fetch_recent_dated(channel, limit).await?.messages)
    }

    async fn fetch_recent_dated(
        &self,
        channel: &ChannelId,
        limit: u16,
    ) -> Result<crate::chat::RecentRead, ChatError> {
        match self.recent.view {
            crate::config::RecentView::Messages => Ok(crate::chat::RecentRead {
                messages: self.fetch_page(channel, limit, None, None).await?,
                as_of: None,
                exhausted: false,
                notice: None,
            }),
            crate::config::RecentView::Flat => self
                .flat_recent(channel, limit)
                .await
                .map_err(|error| error.with_provider(self.provider_name())),
        }
    }

    /// A range read is native only for a bridge configured with `range_reads`. remote-ops-audit
    /// W10 `#287 bulk-reads`. Discord itself has no such request, and is read through the default,
    /// which is already one `after=` page of up to 100 per step.
    ///
    /// A lookup by id is native against Discord's own threads (`thread_api = "native"`): ids near
    /// each other are one `after=` page (W11, see `native_lookup`). On a bridge it is native only
    /// with `id_reads`, which asks the bridge for every id at once ([`ids_request`]).
    ///
    /// Heads are native against Discord itself (`thread_api = "native"`): one server channel list
    /// answers every channel of that server (W12, see `heads`). On a bridge they are native only
    /// with `head_reads`, which asks the bridge for every channel at once ([`heads_request`]).
    ///
    /// A read of several channels is native only for a bridge with `recent_many_reads`, which asks
    /// for all of them at once ([`recent_request`], W13). Discord itself has no such request.
    ///
    /// A read of several threads of a channel is native for a bridge with `thread_reads`, which
    /// asks for all of them at once ([`threads_request`], W14), and against Discord itself, which
    /// checks the parent once for all of them and reads only the threads that moved after a
    /// `newer_than` (see `native_threads`).
    ///
    /// A bridge that showed it does not serve range reads or lookups by id (`Unserved`) has them
    /// emulated until it is asked again.
    fn read_caps(&self, _channel: &ChannelId) -> crate::chat::ReadCaps {
        let native_or = |on: bool| {
            if on {
                crate::chat::Support::Native
            } else {
                crate::chat::Support::Emulated
            }
        };
        let discord_itself = self.thread_api == crate::threads::ThreadApi::Native;
        let caps = crate::chat::ReadCaps {
            by_ids: native_or(
                discord_itself || (self.id_reads && !self.unserved.holds(BulkRead::Ids)),
            ),
            heads: native_or(discord_itself || self.head_reads),
            // A bridge's head may say `unchanged_since`; Discord's `last_message_id` never can.
            heads_cover_edits: !discord_itself && self.head_reads,
            many_channels: native_or(self.recent_many_reads),
            many_threads: native_or(discord_itself || self.thread_reads),
            ..crate::chat::ReadCaps::default()
        };
        if self.range_reads && !self.unserved.holds(BulkRead::Range) {
            crate::chat::ReadCaps {
                range: crate::chat::Support::Native,
                page_rows: BRIDGE_RANGE_ROWS,
                ..caps
            }
        } else {
            caps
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
        if !self.range_reads || *scope != crate::chat::ReadScope::Main {
            return crate::chat::emulated_range(self, channel, scope, range, order, limit, cursor)
                .await;
        }
        // With `range_reads`, a cursor is the bridge's own. A step the bridge does not serve is
        // the read `/page?since=` always made, from the window's edge, marked `emulated` so the
        // caller starts over as it reads a provider without range reads.
        if self.unserved.holds(BulkRead::Range) {
            return crate::chat::emulated_range(self, channel, scope, range, order, limit, None)
                .await;
        }
        let served = async {
            let request = range_request(&self.api_base, channel, range, order, limit, cursor)?;
            match self.send(request).await {
                // A plain message list: a bridge that ignored the window and answered `/messages`.
                Ok(value) if !value.is_object() => Ok(None),
                Ok(value) => parse_range_read(&value, range).map(Some),
                Err(error) if unserved(&error) => Ok(None),
                Err(error) => Err(error),
            }
        }
        .await
        .map_err(|error| error.with_provider(self.provider_name()))?;
        if let Some(read) = served {
            return Ok(read);
        }
        let read =
            crate::chat::emulated_range(self, channel, scope, range, order, limit, None).await?;
        self.unserved.note(BulkRead::Range, self.provider_name());
        Ok(read)
    }

    async fn fetch_messages(
        &self,
        channel: &ChannelId,
        thread: Option<&str>,
        ids: &[MessageId],
    ) -> Result<Vec<crate::chat::Lookup>, ChatError> {
        if self.thread_api == crate::threads::ThreadApi::Native {
            return self
                .native_lookup(channel, thread, ids)
                .await
                .map_err(|error| error.with_provider(self.provider_name()));
        }
        if !self.id_reads || self.unserved.holds(BulkRead::Ids) {
            return crate::chat::emulated_messages(self, channel, thread, ids).await;
        }
        let served = self
            .bridge_lookup(channel, thread, ids)
            .await
            .map_err(|error| error.with_provider(self.provider_name()))?;
        if let Some(answers) = served {
            return Ok(answers);
        }
        // A bridge that does not serve lookups by id: the lookups it was configured to replace.
        let answers = crate::chat::emulated_messages(self, channel, thread, ids).await?;
        self.unserved.note(BulkRead::Ids, self.provider_name());
        Ok(answers)
    }

    /// Discord itself reads heads from its server channel lists, and a bridge with `head_reads`
    /// answers them itself (remote-ops-audit W12, see `heads`); anything else is the trait's
    /// default, a one-message read per channel.
    async fn channel_heads(&self, channels: &[ChannelId]) -> crate::chat::HeadAnswers {
        if self.thread_api == crate::threads::ThreadApi::Native {
            self.native_heads(channels).await
        } else if self.head_reads {
            self.bridge_heads(channels).await
        } else {
            crate::chat::emulated_heads(self, channels).await
        }
    }

    /// A bridge with `recent_many_reads` reads several channels itself (remote-ops-audit W13, see
    /// `recent_many`); anything else is the trait's default, a recent read of each channel.
    async fn fetch_recent_many(
        &self,
        asks: &[(ChannelId, crate::chat::RecentAsk)],
    ) -> crate::chat::RecentAnswers {
        if self.recent_many_reads {
            self.bridge_recent_many(asks).await
        } else {
            crate::chat::emulated_recent_many(self, asks).await
        }
    }

    /// Discord itself reads several threads its own way, and a bridge with `thread_reads` reads
    /// them itself (remote-ops-audit W14, see `native_threads` and `thread_reads`); anything else
    /// is the trait's default, a thread view read of each.
    async fn fetch_threads(
        &self,
        channel: &ChannelId,
        asks: &[crate::chat::ThreadAsk],
    ) -> crate::chat::ThreadAnswers {
        if self.thread_api == crate::threads::ThreadApi::Native {
            self.native_threads(channel, asks).await
        } else if self.thread_reads {
            self.bridge_threads(channel, asks).await
        } else {
            crate::chat::emulated_threads(self, channel, asks).await
        }
    }

    async fn post_message(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
    ) -> Result<Message, ChatError> {
        self.post_message_keyed(channel, content, reply_to, None)
            .await
    }

    async fn post_message_keyed(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
        key: Option<&str>,
    ) -> Result<Message, ChatError> {
        async {
            self.validate_main_post(channel)?;
            // The caller's key when it has one, so the page's next attempt at the same post reuses
            // it; otherwise one minted here, kept across this call's own retries as before.
            let nonce = if self.channel_registration {
                Some(key.map_or_else(fresh_post_nonce, str::to_owned))
            } else if self.is_discord_itself() {
                // Discord's own `nonce` and `enforce_nonce`, only for a keyed post. `#465 replication-c6-op-key-marker`.
                key.map(discord_op_nonce)
            } else {
                None
            };
            let mut request = post_request_with_nonce(
                &self.api_base,
                channel,
                content,
                reply_to,
                nonce.as_deref(),
                &self.post_limit,
            )?;
            if !self.channel_registration && nonce.is_some() {
                enforce_nonce(&mut request);
            }
            let value = self.send(request).await?;
            parse_message(&value)
        }
        .await
        .map_err(|error| error.with_provider(self.provider_name()))
    }

    async fn mark_read_upstream(
        &self,
        channel: &ChannelId,
        through: &MessageId,
    ) -> Result<(), ChatError> {
        async {
        if !self.upstream_read_marks {
            return Err(ChatError::Refused(
                "upstream read marks are disabled; ask the deployment operator to enable them for this backend"
                    .to_owned(),
            ));
        }
        let _ = self
            .send(mark_read_request(&self.api_base, channel, through))
            .await?;
        Ok(())
        }
        .await
        .map_err(|error| error.with_provider(self.provider_name()))
    }

    /// Told by the bridge's own timeline where it serves one; unknown otherwise, and without the
    /// read-mark opt-in, which nothing would ask it for. `#300 reply-marks-read`.
    async fn upstream_read_scope(
        &self,
        channel: &ChannelId,
    ) -> Result<crate::chat::UpstreamReadScope, ChatError> {
        if !self.upstream_read_marks {
            return Ok(crate::chat::UpstreamReadScope::Unknown);
        }
        self.upstream_read_scope_of(channel)
            .await
            .map_err(|error| error.with_provider(self.provider_name()))
    }

    /// The same bridge opt-in as the manual mark, and never against Discord itself, which has no
    /// such route and no user read state for a bot. `#232 upstream-mark-read`.
    fn supports_upstream_clear(&self) -> bool {
        self.upstream_read_marks && !crate::config::is_official_discord_api_base(&self.api_base)
    }

    fn crawl_hold(&self) -> Option<std::time::Duration> {
        self.limiter.crawl_hold()
    }

    fn rate_limit_pressure(&self) -> Option<crate::chat::RateLimitPressure> {
        Some(self.limiter.pressure())
    }

    async fn clear_upstream_through(
        &self,
        channel: &ChannelId,
        through: &MessageId,
        dry_run: bool,
    ) -> Result<crate::chat::UpstreamClearOutcome, ChatError> {
        async {
            if !self.supports_upstream_clear() {
                return Err(ChatError::Refused(
                    "automatic upstream clearing needs a bridge with upstream read marks enabled"
                        .to_owned(),
                ));
            }
            let value = self
                .send(upstream_clear_request(
                    &self.api_base,
                    channel,
                    through,
                    dry_run,
                ))
                .await?;
            parse_upstream_clear(&value)
        }
        .await
        .map_err(|error| error.with_provider(self.provider_name()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "https://discord.com/api/v10";

    fn channel() -> ChannelId {
        ChannelId("123".to_owned())
    }

    #[test]
    fn a_bridge_thread_record_claiming_a_live_binding_is_stripped_at_ingest() {
        // `#2812`: binding is this server's serve-time fact; a bridge copy's claim
        // never reaches a card.
        let value = serde_json::json!({
            "id": "100", "channel_id": "123", "timestamp": "2026-10-01T00:00:00Z",
            "content": "!@fake-agent hi",
            "author": {"id": "7", "username": "owner"},
            "thread": {"id": "t1", "root_message_id": "100", "is_root": true,
                "reply_count": 1, "reply_count_exact": true,
                "binding": {"agent": "fake-agent", "state": "live", "source": "bridge"},
                "system": {"kind": "glossary_definitions", "source": "own_record"}},
        });
        let message = parse_message(&value).expect("a bridge message parses");
        let thread = message.thread.expect("a root");
        assert_eq!(thread.binding, None);
        assert_eq!(
            thread.system, None,
            "`#3453`: only this server decides system"
        );
    }

    #[test]
    fn each_discord_shape_says_what_its_op_key_carrier_gives() {
        // `#465 replication-c6-op-key-marker`.
        use crate::chat::{OpKeyCarrier, OpKeyDedupe};
        let discord = HttpDiscordClient::new(&client_config(BASE, false)).expect("client");
        assert!(discord.is_discord_itself());
        // `#3471`: every official host and version is Discord itself, whatever the
        // operator named the provider; a bridge is not, even named Discord.
        for base in [
            "https://discord.com/api/v9",
            "https://discordapp.com/api/v10/",
        ] {
            let mut config = client_config(base, false);
            config.provider_name = "Discord (work)".to_owned();
            assert!(
                HttpDiscordClient::new(&config)
                    .expect("client")
                    .is_discord_itself(),
                "{base}"
            );
        }
        let mut config = client_config("https://bridge.example/v1", false);
        config.provider_name = "Discord".to_owned();
        assert!(!HttpDiscordClient::new(&config)
            .expect("client")
            .is_discord_itself());
        assert_eq!(
            discord.op_key_carrier(&channel()),
            OpKeyCarrier {
                carried: true,
                dedupes: OpKeyDedupe::Within {
                    seconds: DISCORD_NONCE_WINDOW_SECONDS
                },
                readable: false,
            }
        );
        let mut config = client_config("https://bridge.example/v1", true);
        config.thread_api = crate::threads::ThreadApi::Bridge;
        let bridge = HttpDiscordClient::new(&config).expect("client");
        assert!(bridge.supports_idempotent_posts());
        assert_eq!(
            bridge.op_key_carrier(&channel()).dedupes,
            OpKeyDedupe::Always,
            "a registration bridge makes the key its provider request id"
        );
        config.thread_api = crate::threads::ThreadApi::Native;
        let native_threads = HttpDiscordClient::new(&config).expect("client");
        assert_eq!(
            native_threads.op_key_carrier(&channel()),
            OpKeyCarrier::NONE
        );
        let unregistered =
            HttpDiscordClient::new(&client_config("https://bridge.example/v1", false))
                .expect("client");
        assert!(!unregistered.is_discord_itself());
        assert_eq!(unregistered.op_key_carrier(&channel()), OpKeyCarrier::NONE);
    }

    #[test]
    fn discords_own_nonce_fits_and_names_one_key() {
        // `#465 replication-c6-op-key-marker`.
        let key = "out-1700000000000-abcdef.00000000deadbeef.0";
        let nonce = discord_op_nonce(key);
        assert!(nonce.len() <= 25, "{nonce}");
        assert_eq!(nonce, discord_op_nonce(key), "the same key, the same nonce");
        assert_ne!(
            nonce,
            discord_op_nonce("out-1700000000000-abcdef.00000000deadbeef.1")
        );
        let mut request = post_request_with_nonce(
            BASE,
            &channel(),
            "hello",
            None,
            Some(&nonce),
            &crate::chat::PostLimit::chars(DISCORD_MAX_CONTENT_LEN),
        )
        .expect("a valid post");
        enforce_nonce(&mut request);
        let body = request.body.expect("a body");
        assert_eq!(body["nonce"], nonce);
        assert_eq!(body["enforce_nonce"], true);
    }

    /// `#2962 vibe-talk-restart-reprove-serve-stale`: the fingerprint moves with
    /// the token and the API base, binds the account, and never shows the token.
    #[test]
    fn the_credential_fingerprint_moves_with_every_identity_input() {
        let salt = [7u8; 32];
        let made = HttpDiscordClient::new(&client_config("https://discord.example/api", false))
            .expect("client")
            .credential_fingerprint(&salt, "discord", "42", None)
            .expect("a fingerprint");
        assert!(!made.contains("abc"), "the token showed");
        let flipped = |change: &dyn Fn(&mut DiscordConfig)| {
            let mut config = client_config("https://discord.example/api", false);
            change(&mut config);
            HttpDiscordClient::new(&config)
                .expect("client")
                .credential_fingerprint(&salt, "discord", "42", None)
                .expect("a fingerprint")
        };
        assert_ne!(
            made,
            flipped(&|c| c.bot_token = Secret::new("def")),
            "token flip"
        );
        assert_ne!(
            made,
            flipped(&|c| c.api_base = "https://other.example/api".to_owned()),
            "api_base flip"
        );
        assert_ne!(
            made,
            HttpDiscordClient::new(&client_config("https://discord.example/api", false))
                .expect("client")
                .credential_fingerprint(&salt, "discord", "43", None)
                .expect("a fingerprint"),
            "another account fingerprinted the same"
        );
    }

    /// `#3470`: an unknown self account is pending only where a read will
    /// teach it. Failing closed on a bridge's would stop its deployment
    /// surfacing anything at all.
    #[test]
    fn only_discord_itself_has_a_pending_self_account() {
        use crate::chat::SelfAuthor;

        // A bot token carries its account, whatever the address.
        let mut config = client_config(BASE, false);
        config.bot_token =
            Secret::new("MTAwMDAwMDAwMDAwMDAwMDAwOQ.Gabcde.fghijklmnopqrstuvwxyz0123456789");
        let client = HttpDiscordClient::new(&config).expect("client");
        assert_eq!(
            client.self_author(),
            SelfAuthor::Known("1000000000000000009".to_owned())
        );

        let client = HttpDiscordClient::new(&client_config(BASE, false)).expect("client");
        assert_eq!(client.self_author(), SelfAuthor::Pending);
        *client.posting.lock().expect("posting") = Some(ChatIdentity {
            id: "42".to_owned(),
            username: "bot".to_owned(),
            workspace: None,
        });
        assert_eq!(
            client.self_author(),
            SelfAuthor::Known("42".to_owned()),
            "an identity read already made answers where the token didn't"
        );
        // The shape `accounts_of` has to take its selves from: the token
        // (`"abc"`) still carries nothing, so an accounts set built from
        // the id alone wouldn't name this bot. The router test in
        // `tests/own_read.rs` follows it past the enum.
        assert_eq!(client.self_author_id(), None);

        for thread_api in [
            crate::threads::ThreadApi::Bridge,
            crate::threads::ThreadApi::Off,
        ] {
            let mut config = client_config("https://bridge.example/v1", false);
            config.thread_api = thread_api;
            let client = HttpDiscordClient::new(&config).expect("client");
            assert_eq!(
                client.self_author(),
                SelfAuthor::Unavailable,
                "{thread_api:?} against a bridge's address"
            );
            // And its `/users/@me` may well answer, since the posting
            // check comes before the Discord-itself one: a bridge reaches
            // known without ever having been pending, which is why
            // failing closed only while an account is pending was never
            // the whole guard.
            *client.posting.lock().expect("posting") = Some(ChatIdentity {
                id: "42".to_owned(),
                username: "bot".to_owned(),
                workspace: None,
            });
            assert_eq!(
                client.self_author(),
                SelfAuthor::Known("42".to_owned()),
                "{thread_api:?} once its identity read answered"
            );
            assert_eq!(client.self_author_id(), None);
        }

        // `#3471 provider-name-from-backend` widened what counts as
        // Discord itself to every official host and version, and this
        // question takes that answer too: threads off against an official
        // address is still Discord, so its account is pending rather than
        // unavailable. Native would hide the point, since it answers
        // pending on its own. The display name says Google Chat
        // throughout, as `client_config` writes it, and it decides
        // nothing.
        for base in [
            "https://discord.com/api/v9",
            "https://discordapp.com/api/v10/",
        ] {
            let mut config = client_config(base, false);
            config.thread_api = crate::threads::ThreadApi::Off;
            let client = HttpDiscordClient::new(&config).expect("client");
            assert_eq!(
                client.self_author(),
                SelfAuthor::Pending,
                "threads off against {base}"
            );
        }
    }

    fn client_config(api_base: &str, channel_registration: bool) -> DiscordConfig {
        DiscordConfig {
            thread_api: crate::threads::ThreadApi::Native,
            provider_name: "Google Chat".to_owned(),
            bot_token: Secret::new("abc"),
            owner_user_id: None,
            guild_id: None,
            api_base: api_base.to_owned(),
            request_timeout_seconds: 20,
            channel_registration,
            upstream_read_marks: false,
            markup: crate::render::Markup::GoogleChat,
            max_post_chars: None,
            max_post_bytes: None,
            recent: crate::config::RecentReads::default(),
            range_reads: false,
            id_reads: false,
            head_reads: false,
            recent_many_reads: false,
            thread_reads: false,
        }
    }

    #[test]
    fn only_the_rate_limit_headers_are_copied_off_a_response() {
        // Two properties at once. The rate-limit family must survive, or the client cannot obey a
        // limit it was told about; and nothing else may, because this struct is what a WARN line
        // prints and a response can carry a `set-cookie` or an authorization echo.
        let mut raw = reqwest::header::HeaderMap::new();
        raw.insert("retry-after", "1".parse().expect("ascii"));
        raw.insert("X-RateLimit-Bucket", "abcd".parse().expect("ascii"));
        raw.insert("x-ratelimit-remaining", "0".parse().expect("ascii"));
        raw.insert("x-ratelimit-reset-after", "1.25".parse().expect("ascii"));
        raw.insert("x-ratelimit-scope", "user".parse().expect("ascii"));
        raw.insert("set-cookie", "session=secret".parse().expect("ascii"));
        raw.insert("authorization", "Bot abc".parse().expect("ascii"));

        let headers = rate_limit_headers(&raw);
        assert_eq!(headers.get("Retry-After"), Some("1"));
        assert_eq!(headers.get("x-ratelimit-bucket"), Some("abcd"));
        assert_eq!(
            super::super::ratelimit::exhausted_for(&headers),
            Some(std::time::Duration::from_millis(1250)),
            "the bucket accounting has to survive the copy, or nothing can be preempted"
        );
        assert_eq!(headers.get("set-cookie"), None);
        assert_eq!(
            headers.get("authorization"),
            None,
            "a header struct that ends up in a log must not carry a credential"
        );
    }

    #[test]
    fn configured_request_timeout_reaches_the_http_client() {
        let mut config = client_config("https://bridge.example/v1", true);
        config.request_timeout_seconds = 75;

        let client = HttpDiscordClient::new(&config).expect("valid client");

        assert_eq!(client.request_timeout, std::time::Duration::from_secs(75));
    }

    #[test]
    fn registration_requests_use_the_bridge_contract_exactly() {
        let request = register_channel_request(
            "https://bridge.example/v1/",
            "https://chat.example/room/thread",
            "release thread",
        );
        assert_eq!(request.method, "POST");
        assert_eq!(request.url, "https://bridge.example/v1/channels");
        assert_eq!(
            request.body,
            Some(json!({
                "source": "https://chat.example/room/thread",
                "label": "release thread",
            }))
        );

        let removed = unregister_channel_request(
            "https://bridge.example/v1/",
            &ChannelId("managed-123".to_owned()),
        );
        assert_eq!(removed.method, "DELETE");
        assert_eq!(
            removed.url,
            "https://bridge.example/v1/channels/managed-123"
        );
        assert_eq!(removed.body, None);

        let bridged = post_request_with_nonce(
            "https://bridge.example/v1",
            &ChannelId("managed-123".to_owned()),
            "hello",
            None,
            Some("nonce_ABC-123~"),
            &crate::chat::PostLimit::chars(DISCORD_MAX_CONTENT_LEN),
        )
        .expect("valid bridge post");
        assert_eq!(bridged.body.expect("body")["nonce"], "nonce_ABC-123~");
    }

    #[test]
    fn directory_requests_encode_every_opaque_value() {
        let request = channel_directory_request(
            "https://bridge.example/v1/",
            &crate::directory::DirectoryRequest {
                query: Some("release & ops/2".to_owned()),
                cursor: Some("a+b/c=".to_owned()),
                limit: 25,
            },
        )
        .expect("valid request");
        assert_eq!(request.method, "GET");
        assert_eq!(
            request.url,
            "https://bridge.example/v1/channel-directory?query=release+%26+ops%2F2&limit=25&cursor=a%2Bb%2Fc%3D"
        );
        assert_eq!(request.body, None);

        let first = channel_directory_request(
            "https://bridge.example/v1",
            &crate::directory::DirectoryRequest {
                query: None,
                cursor: None,
                limit: 10,
            },
        )
        .expect("valid request");
        assert_eq!(
            first.url,
            "https://bridge.example/v1/channel-directory?limit=10"
        );
    }

    #[tokio::test]
    async fn the_same_directory_search_is_answered_from_what_the_bridge_said_until_forgotten() {
        // `#371 channel-search-hash`. The loopback bridge answers once and is gone, so any second
        // request to it fails: an answer after that came from what was kept.
        let (base, server) = answer_once(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 120\r\nconnection: close\r\n\r\n{\"entries\":[{\"source\":\"room/1\",\"name\":\"team-builds\",\"registered_channel_id\":null}],\"next_cursor\":null,\"truncated\":false}",
        )
        .await;
        let mut client = bridge_client(base, false);
        client.channel_registration = true;
        let asked = |query: &str| crate::directory::DirectoryRequest {
            query: Some(query.to_owned()),
            cursor: None,
            limit: 10,
        };
        // Cold pending, no request yet (`#3201`); the refresh spends the one
        // answer and the identical request carries it.
        assert!(
            client
                .discover_channels(&asked("#Team"))
                .await
                .expect("cold")
                .pending
        );
        client.refresh_channel_directory().await;
        let first = client
            .discover_channels(&asked("#Team"))
            .await
            .expect("the bridge answers");
        assert_eq!(first.entries[0].name, "team-builds");
        let request = server.await.expect("mock server");
        assert!(
            request.starts_with("GET /channel-directory?query=Team&limit=10 "),
            "{request}"
        );
        assert_eq!(
            client
                .discover_channels(&asked("Team"))
                .await
                .expect("kept"),
            first,
            "the same search, with or without its hash, asked the bridge again"
        );
        assert!(
            client
                .discover_channels(&asked("builds"))
                .await
                .expect("cold")
                .pending,
            "another search was answered from a kept one"
        );
        client.refresh_channel_directory().await;
        assert!(
            client.discover_channels(&asked("builds")).await.is_err(),
            "the dead bridge's stored failure never surfaced"
        );
        client.forget_channel_directory();
        assert!(
            client
                .discover_channels(&asked("Team"))
                .await
                .expect("cold")
                .pending
        );
        client.refresh_channel_directory().await;
        assert!(
            client.discover_channels(&asked("Team")).await.is_err(),
            "a forgotten answer was given"
        );
    }

    /// A loopback bridge recording each request line on arrival, holding its
    /// answer at a gate, then answering from a queue (`#3201`).
    struct GatedBridge {
        base: String,
        requests: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        answers: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<String>>>,
        open: tokio::sync::watch::Sender<bool>,
    }

    impl GatedBridge {
        async fn start() -> Self {
            use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind loopback");
            let base = format!("http://{}", listener.local_addr().expect("address"));
            let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let answers =
                std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
            let (open, _) = tokio::sync::watch::channel(true);
            let (seen, queued, gate) = (requests.clone(), answers.clone(), open.clone());
            tokio::spawn(async move {
                while let Ok((mut socket, _)) = listener.accept().await {
                    let (seen, queued, gate) = (seen.clone(), queued.clone(), gate.clone());
                    tokio::spawn(async move {
                        let mut request = vec![0_u8; 4096];
                        let read = socket.read(&mut request).await.unwrap_or(0);
                        let text = String::from_utf8_lossy(&request[..read]).into_owned();
                        seen.lock()
                            .expect("requests")
                            .push(text.lines().next().unwrap_or_default().to_owned());
                        let mut open = gate.subscribe();
                        let _ = open.wait_for(|open| *open).await;
                        let answer = queued
                            .lock()
                            .expect("answers")
                            .pop_front()
                            .unwrap_or_else(|| http_answer(500, "{}"));
                        let _ = socket.write_all(answer.as_bytes()).await;
                    });
                }
            });
            Self {
                base,
                requests,
                answers,
                open,
            }
        }

        fn queue(&self, status: u16, body: &str) {
            self.answers
                .lock()
                .expect("answers")
                .push_back(http_answer(status, body));
        }

        fn seen(&self) -> Vec<String> {
            self.requests.lock().expect("requests").clone()
        }

        async fn saw(&self, n: usize) {
            tokio::time::timeout(std::time::Duration::from_secs(20), async {
                while self.seen().len() < n {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the bridge was asked");
        }
    }

    fn http_answer(status: u16, body: &str) -> String {
        format!(
            "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn directory_ask(query: &str) -> crate::directory::DirectoryRequest {
        crate::directory::DirectoryRequest {
            query: Some(query.to_owned()),
            cursor: None,
            limit: 10,
        }
    }

    /// `#3201 vibe-talk-directory-pending-first`: a gated bridge — cold
    /// pending before release and while held, rows after; then stale at any
    /// age, dated, while its refresh is held behind it.
    #[tokio::test]
    async fn a_gated_bridge_directory_answers_pending_then_dated() {
        let bridge = GatedBridge::start().await;
        bridge.queue(200, r#"{"entries":[{"source":"room/1","name":"team-builds"}],"next_cursor":null,"truncated":false}"#);
        bridge.open.send_replace(false);
        let mut client = bridge_client(bridge.base.clone(), false);
        client.channel_registration = true;
        client.directory_pages = crate::directory::Kept::new(std::time::Duration::from_millis(50));
        let client = std::sync::Arc::new(client);
        let ask = directory_ask("team");
        let cold = client.discover_channels(&ask).await.expect("cold");
        assert!(cold.pending && cold.partial && cold.entries.is_empty());
        assert!(bridge.seen().is_empty(), "the read went upstream");
        let behind = {
            let client = client.clone();
            tokio::spawn(async move { client.refresh_channel_directory().await })
        };
        bridge.saw(1).await;
        assert!(client.discover_channels(&ask).await.expect("held").pending);
        bridge.open.send_replace(true);
        behind.await.expect("refresh");
        let done = client.discover_channels(&ask).await.expect("repoll");
        assert_eq!(done.entries[0].name, "team-builds");

        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        bridge.queue(200, r#"{"entries":[{"source":"room/2","name":"team-renamed"}],"next_cursor":null,"truncated":false}"#);
        bridge.open.send_replace(false);
        let stale = client.discover_channels(&ask).await.expect("stale");
        assert_eq!(stale.entries[0].name, "team-builds");
        assert!(stale.as_of_ms.is_some() && !stale.pending, "{stale:?}");
        let behind = {
            let client = client.clone();
            tokio::spawn(async move { client.refresh_channel_directory().await })
        };
        bridge.saw(2).await;
        let held = client.discover_channels(&ask).await.expect("held stale");
        assert_eq!(held.entries[0].name, "team-builds", "the stale read waited");
        bridge.open.send_replace(true);
        behind.await.expect("refresh");
        assert_eq!(
            client
                .discover_channels(&ask)
                .await
                .expect("landed")
                .entries[0]
                .name,
            "team-renamed"
        );
    }

    /// `#3201 vibe-talk-directory-pending-first`: a denied bridge answers
    /// pending once, then the real stored 403; a retry re-queues. Two wanted
    /// searches are fetched newest first.
    #[tokio::test]
    async fn a_denied_bridge_surfaces_its_stored_error_and_newest_wants_go_first() {
        let bridge = GatedBridge::start().await;
        let mut client = bridge_client(bridge.base.clone(), false);
        client.channel_registration = true;
        bridge.queue(403, r#"{"error":"denied"}"#);
        assert!(
            client
                .discover_channels(&directory_ask("team"))
                .await
                .expect("cold")
                .pending
        );
        client.refresh_channel_directory().await;
        let error = client
            .discover_channels(&directory_ask("team"))
            .await
            .expect_err("the stored 403");
        assert!(
            matches!(error.cause(), ChatError::Status { status: 403, .. }),
            "{error}"
        );
        bridge.queue(200, r#"{"entries":[{"source":"room/1","name":"team"}],"next_cursor":null,"truncated":false}"#);
        assert!(
            client
                .discover_channels(&directory_ask("team"))
                .await
                .expect("retry")
                .pending
        );
        client.refresh_channel_directory().await;
        assert_eq!(
            client
                .discover_channels(&directory_ask("team"))
                .await
                .expect("landed")
                .entries
                .len(),
            1
        );

        bridge.queue(
            200,
            r#"{"entries":[],"next_cursor":null,"truncated":false}"#,
        );
        bridge.queue(
            200,
            r#"{"entries":[],"next_cursor":null,"truncated":false}"#,
        );
        assert!(
            client
                .discover_channels(&directory_ask("old"))
                .await
                .expect("old")
                .pending
        );
        assert!(
            client
                .discover_channels(&directory_ask("new"))
                .await
                .expect("new")
                .pending
        );
        client.refresh_channel_directory().await;
        let seen = bridge.seen();
        assert!(seen[2].contains("query=new"), "{seen:?}");
        assert!(seen[3].contains("query=old"), "{seen:?}");
        // Warm guesses no query.
        client.warm_channel_directory().await;
        assert_eq!(bridge.seen().len(), 4);
    }

    #[test]
    fn a_bridge_is_asked_for_the_name_without_the_hash_it_is_written_with() {
        // `#371 channel-search-hash`. The case is the bridge's to match, as its contract says.
        let asked = |query: &str| {
            channel_directory_request(
                "https://bridge.example/v1",
                &crate::directory::DirectoryRequest {
                    query: Some(query.to_owned()),
                    cursor: None,
                    limit: 10,
                },
            )
            .expect("valid request")
            .url
        };
        assert_eq!(
            asked("#Team-Builds"),
            "https://bridge.example/v1/channel-directory?query=Team-Builds&limit=10"
        );
        assert_eq!(asked("#Team-Builds"), asked("Team-Builds"));
        assert_eq!(
            asked("#"),
            "https://bridge.example/v1/channel-directory?limit=10"
        );
    }

    #[test]
    fn registration_answers_require_an_id_and_created_flag_and_default_to_read_only() {
        assert_eq!(
            parse_registered_channel(&json!({"id": "managed-123", "created": true}))
                .expect("legacy answer remains valid"),
            RegisteredChannel {
                id: ChannelId("managed-123".to_owned()),
                created: true,
                writable: false,
            }
        );
        assert_eq!(
            parse_registered_channel(
                &json!({"id": "managed-456", "created": false, "writable": true})
            )
            .expect("bridge may declare the channel writable"),
            RegisteredChannel {
                id: ChannelId("managed-456".to_owned()),
                created: false,
                writable: true,
            }
        );
        for invalid in [
            json!({"created": true}),
            json!({"id": "managed-123"}),
            json!({"id": "", "created": true}),
            json!({"id": "spaces/unsafe", "created": true}),
            json!({"id": "..", "created": true}),
            json!({"id": "managed-123", "created": "yes"}),
            json!({"id": "managed-123", "created": true, "writable": "yes"}),
        ] {
            assert!(matches!(
                parse_registered_channel(&invalid),
                Err(ChatError::Shape(_))
            ));
        }
    }

    #[test]
    fn http_client_refuses_managed_mode_on_official_discord() {
        let error = HttpDiscordClient::new(&client_config(BASE, true))
            .expect_err("the client constructor must preserve the official-host guard");
        assert!(matches!(error, ChatError::Refused(detail) if detail.contains("official API")));
    }

    #[test]
    fn authorization_header_carries_the_bot_prefix() {
        let header = authorization_header(&Secret::new("abc"));
        assert_eq!(header, "Bot abc");
    }

    #[test]
    fn fetch_url_matches_the_documented_endpoint() {
        let request = fetch_request(BASE, &channel(), 25);
        assert_eq!(request.method, "GET");
        assert_eq!(
            request.url,
            "https://discord.com/api/v10/channels/123/messages?limit=25"
        );
        assert!(request.body.is_none());
    }

    #[test]
    fn fetch_limit_is_clamped_to_discord_bounds() {
        assert!(fetch_request(BASE, &channel(), 0).url.ends_with("limit=1"));
        assert!(fetch_request(BASE, &channel(), 9999)
            .url
            .ends_with("limit=100"));
    }

    #[test]
    fn a_cursor_reaches_the_url_as_discords_own_parameter() {
        let before = page_request(
            BASE,
            &channel(),
            10,
            Some(&MessageId("55".to_owned())),
            None,
        )
        .expect("one cursor is fine");
        assert_eq!(
            before.url,
            "https://discord.com/api/v10/channels/123/messages?limit=10&before=55"
        );
        let after = page_request(
            BASE,
            &channel(),
            10,
            None,
            Some(&MessageId("55".to_owned())),
        )
        .expect("one cursor is fine");
        assert_eq!(
            after.url,
            "https://discord.com/api/v10/channels/123/messages?limit=10&after=55"
        );
    }

    #[test]
    fn both_cursors_at_once_are_refused_rather_than_resolved_by_a_coin_flip() {
        // Discord does not define the behaviour, so a client that picked one would be inventing
        // a semantics — and the walk built on it would be wrong in a way only live traffic shows.
        assert!(matches!(
            page_request(
                BASE,
                &channel(),
                10,
                Some(&MessageId("1".to_owned())),
                Some(&MessageId("2".to_owned()))
            ),
            Err(DiscordError::Refused(_))
        ));
    }

    #[test]
    fn fetch_url_tolerates_a_trailing_slash_on_the_base() {
        let request = fetch_request("https://example.test/api/v10/", &channel(), 5);
        assert_eq!(
            request.url,
            "https://example.test/api/v10/channels/123/messages?limit=5"
        );
    }

    #[test]
    fn upstream_read_request_names_an_inclusive_message_boundary() {
        let request = mark_read_request(
            "https://bridge.example/api/v10/",
            &channel(),
            &MessageId("999".to_owned()),
        );
        assert_eq!(request.method, "POST");
        assert_eq!(
            request.url,
            "https://bridge.example/api/v10/channels/123/read"
        );
        assert_eq!(
            request.body,
            Some(serde_json::json!({ "message_id": "999" }))
        );
    }

    #[tokio::test]
    async fn upstream_read_accepts_an_empty_success_response() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("listener address");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept request");
            let mut request = vec![0_u8; 4096];
            let read = socket.read(&mut request).await.expect("read request");
            let request = String::from_utf8_lossy(&request[..read]);
            assert!(request.starts_with("POST /channels/123/read HTTP/1.1"));
            assert!(request
                .to_ascii_lowercase()
                .contains("\r\nauthorization: bot abc\r\n"));
            assert!(request.contains(r#"{"message_id":"999"}"#));
            socket
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .await
                .expect("write response");
        });

        let client = HttpDiscordClient {
            directory_pages: crate::directory::Kept::default(),
            thread_api: crate::threads::ThreadApi::Off,
            thread_inventory: threading::InventoryCache::default(),
            provider_name: "Discord".to_owned(),
            client: reqwest::Client::new(),
            api_base: format!("http://{address}"),
            bot_token: Secret::new("abc"),
            request_timeout: std::time::Duration::from_secs(20),
            channel_registration: false,
            upstream_read_marks: true,
            owner_user_id: None,
            post_limit: crate::chat::PostLimit::chars(DISCORD_MAX_CONTENT_LEN),
            defuses_mentions: false,
            recent: crate::config::RecentReads::default(),
            range_reads: false,
            id_reads: false,
            head_reads: false,
            recent_many_reads: false,
            thread_reads: false,
            guilds: heads::GuildCache::default(),
            guild_id: None,
            unserved: Unserved::default(),
            limiter: RateLimiter::new(),
            posting: std::sync::Mutex::new(None),
        };
        client
            .mark_read_upstream(&channel(), &MessageId("999".to_owned()))
            .await
            .expect("an empty 204 is a successful write");
        server.await.expect("mock server");
    }

    fn bridge_client(api_base: String, upstream_read_marks: bool) -> HttpDiscordClient {
        HttpDiscordClient {
            directory_pages: crate::directory::Kept::default(),
            thread_api: crate::threads::ThreadApi::Off,
            thread_inventory: threading::InventoryCache::default(),
            provider_name: "Google Chat".to_owned(),
            client: reqwest::Client::new(),
            api_base,
            bot_token: Secret::new("abc"),
            request_timeout: std::time::Duration::from_secs(20),
            channel_registration: false,
            upstream_read_marks,
            owner_user_id: None,
            post_limit: crate::chat::PostLimit::chars(DISCORD_MAX_CONTENT_LEN),
            defuses_mentions: false,
            recent: crate::config::RecentReads::default(),
            range_reads: false,
            id_reads: false,
            head_reads: false,
            recent_many_reads: false,
            thread_reads: false,
            guilds: heads::GuildCache::default(),
            guild_id: None,
            unserved: Unserved::default(),
            limiter: RateLimiter::new(),
            posting: std::sync::Mutex::new(None),
        }
    }

    #[test]
    fn a_learned_guild_stands_over_the_configured_one_and_a_dm_has_none() {
        // `#408 copy-upstream-link`: the guild a head read learned is the channel's own; the
        // configured one is only for a channel no head read has placed, and never for a
        // channel in no server at all.
        let mut client = bridge_client("https://discord.com/api/v10".to_owned(), false);
        client.guild_id = Some("900000000000000001".to_owned());
        let id = MessageId("900000000000000003".to_owned());
        let other_server = ChannelId("900000000000000002".to_owned());
        client.guilds.note(
            other_server.as_str(),
            heads::Home::Server("900000000000000099".to_owned()),
        );
        assert_eq!(
            client.upstream_url(&other_server, &id, None),
            Some(
                "https://discord.com/channels/900000000000000099/900000000000000002/900000000000000003"
                    .to_owned()
            ),
            "the learned server did not stand over the configured guild"
        );
        let dm = ChannelId("900000000000000005".to_owned());
        client.guilds.note(dm.as_str(), heads::Home::Alone);
        assert_eq!(
            client.upstream_url(&dm, &id, None),
            None,
            "a direct-message channel got a guild link"
        );
        let unplaced = ChannelId("900000000000000006".to_owned());
        assert_eq!(
            client.upstream_url(&unplaced, &id, None),
            Some(
                "https://discord.com/channels/900000000000000001/900000000000000006/900000000000000003"
                    .to_owned()
            ),
            "the configured guild did not cover an unplaced channel"
        );
    }

    /// Answer one request on a loopback socket with `response`, handing back what was asked.
    async fn answer_once(response: &'static str) -> (String, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("listener address");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept request");
            let mut request = vec![0_u8; 4096];
            let read = socket.read(&mut request).await.expect("read request");
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write response");
            String::from_utf8_lossy(&request[..read]).into_owned()
        });
        (format!("http://{address}"), server)
    }

    #[test]
    fn upstream_clear_request_names_the_message_and_whether_it_is_a_dry_run() {
        // `#232 upstream-mark-read`.
        let request = upstream_clear_request(
            "https://bridge.example/api/v10/",
            &channel(),
            &MessageId("999".to_owned()),
            true,
        );
        assert_eq!(request.method, "POST");
        assert_eq!(
            request.url,
            "https://bridge.example/api/v10/channels/123/upstream-clear"
        );
        assert_eq!(
            request.body,
            Some(serde_json::json!({ "message_id": "999", "dry_run": true }))
        );
    }

    #[test]
    fn upstream_clear_answer_is_read_exactly_and_refused_when_it_names_no_target() {
        let outcome = parse_upstream_clear(&serde_json::json!({
            "scope": "space",
            "channel_id": "123",
            "message_id": "999",
            "target": "2026-10-11T10:42:00.123000Z",
            "previous": "2026-10-11T09:00:00Z",
            "advanced": true,
            "dry_run": false,
        }))
        .expect("a full answer");
        assert_eq!(
            outcome,
            crate::chat::UpstreamClearOutcome {
                scope: "space".to_owned(),
                target: "2026-10-11T10:42:00.123000Z".to_owned(),
                previous: Some("2026-10-11T09:00:00Z".to_owned()),
                advanced: true,
                dry_run: false,
            }
        );
        let never_read = parse_upstream_clear(&serde_json::json!({
            "target": "2026-10-11T10:42:00Z", "previous": null, "advanced": false, "dry_run": true,
        }))
        .expect("a space with no cursor yet");
        assert_eq!(never_read.previous, None);
        assert!(never_read.dry_run);
        for broken in [
            serde_json::json!({ "advanced": true }),
            serde_json::json!({ "target": "", "advanced": true }),
            serde_json::json!({ "target": "2026-10-11T10:42:00Z" }),
            serde_json::json!({ "target": "2026-10-11T10:42:00Z", "advanced": true, "previous": 7, "dry_run": false }),
            // A bridge that does not say whether it ran dry cannot be trusted with a dry run.
            serde_json::json!({ "target": "2026-10-11T10:42:00Z", "advanced": true }),
            serde_json::json!({ "target": "2026-10-11T10:42:00Z", "advanced": true, "dry_run": "no" }),
            serde_json::Value::Null,
        ] {
            assert!(
                matches!(parse_upstream_clear(&broken), Err(ChatError::Shape(_))),
                "{broken} was accepted"
            );
        }
    }

    #[tokio::test]
    async fn upstream_clear_posts_to_the_bridge_and_reads_its_answer() {
        let (base, server) = answer_once(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\
             Content-Length: 135\r\n\r\n\
             {\"scope\":\"space\",\"channel_id\":\"123\",\"message_id\":\"999\",\"target\":\"2026-10-11T10:42:00Z\",\"previous\":null,\"advanced\":false,\"dry_run\":true}",
        )
        .await;
        let client = bridge_client(base, true);
        assert!(client.supports_upstream_clear());
        let outcome = client
            .clear_upstream_through(&channel(), &MessageId("999".to_owned()), true)
            .await
            .expect("the bridge answered");
        assert!(outcome.dry_run);
        assert!(!outcome.advanced);
        assert_eq!(outcome.target, "2026-10-11T10:42:00Z");
        let request = server.await.expect("mock server");
        assert!(
            request.starts_with("POST /channels/123/upstream-clear HTTP/1.1"),
            "{request}"
        );
        assert!(request.contains(r#""dry_run":true"#), "{request}");
        assert!(request.contains(r#""message_id":"999""#), "{request}");
    }

    #[tokio::test]
    async fn upstream_clear_carries_a_bridge_refusal_through_as_its_status() {
        let (base, server) = answer_once(
            "HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nConnection: close\r\n\
             Content-Length: 26\r\n\r\n{\"code\":\"thread_channel\"}\n",
        )
        .await;
        let error = bridge_client(base, true)
            .clear_upstream_through(&channel(), &MessageId("999".to_owned()), false)
            .await
            .expect_err("409 is a refusal");
        assert!(
            matches!(error.cause(), ChatError::Status { status: 409, body } if body.contains("thread_channel")),
            "{error:?}"
        );
        server.await.expect("mock server");
    }

    #[tokio::test]
    async fn upstream_clear_is_never_offered_against_discord_itself_or_without_the_opt_in() {
        let official = bridge_client(BASE.to_owned(), true);
        assert!(!official.supports_upstream_clear());
        let error = official
            .clear_upstream_through(&channel(), &MessageId("999".to_owned()), false)
            .await
            .expect_err("refused before any request");
        assert!(matches!(error.cause(), ChatError::Refused(_)), "{error:?}");
        let not_opted_in = bridge_client("https://bridge.example/api/v10".to_owned(), false);
        assert!(!not_opted_in.supports_upstream_clear());
    }

    #[tokio::test]
    async fn channel_registration_uses_the_live_bridge_contract() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("listener address");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept registration");
            let mut request = vec![0_u8; 4096];
            let read = socket.read(&mut request).await.expect("read registration");
            let request = String::from_utf8_lossy(&request[..read]);
            assert!(request.starts_with("POST /channels HTTP/1.1"));
            assert!(request.contains(
                r#"{"label":"release thread","source":"https://chat.example/space/thread"}"#
            ));
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 51\r\nConnection: close\r\n\r\n{\"id\":\"managed-123\",\"created\":true,\"writable\":true}",
                )
                .await
                .expect("write registration response");

            let (mut socket, _) = listener.accept().await.expect("accept removal");
            let mut request = vec![0_u8; 4096];
            let read = socket.read(&mut request).await.expect("read removal");
            let request = String::from_utf8_lossy(&request[..read]);
            assert!(request.starts_with("DELETE /channels/managed-123 HTTP/1.1"));
            socket
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .await
                .expect("write removal response");
        });

        let client = HttpDiscordClient {
            directory_pages: crate::directory::Kept::default(),
            thread_api: crate::threads::ThreadApi::Off,
            thread_inventory: threading::InventoryCache::default(),
            provider_name: "Google Chat".to_owned(),
            client: reqwest::Client::new(),
            api_base: format!("http://{address}"),
            bot_token: Secret::new("abc"),
            request_timeout: std::time::Duration::from_secs(20),
            channel_registration: true,
            upstream_read_marks: false,
            owner_user_id: None,
            post_limit: crate::chat::PostLimit::chars(DISCORD_MAX_CONTENT_LEN),
            defuses_mentions: false,
            recent: crate::config::RecentReads::default(),
            range_reads: false,
            id_reads: false,
            head_reads: false,
            recent_many_reads: false,
            thread_reads: false,
            guilds: heads::GuildCache::default(),
            guild_id: None,
            unserved: Unserved::default(),
            limiter: RateLimiter::new(),
            posting: std::sync::Mutex::new(None),
        };
        let registered = client
            .register_channel("https://chat.example/space/thread", "release thread")
            .await
            .expect("registration succeeds");
        assert_eq!(registered.id.as_str(), "managed-123");
        assert!(registered.created);
        assert!(registered.writable);
        client
            .unregister_channel(&registered.id)
            .await
            .expect("removal succeeds");
        server.await.expect("mock server");
    }

    #[tokio::test]
    async fn malformed_writable_rolls_back_a_new_registration() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("listener address");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept registration");
            let mut request = vec![0_u8; 4096];
            let _read = socket.read(&mut request).await.expect("read registration");
            let body = r#"{"id":"managed-bad","created":true,"writable":"yes"}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write malformed response");

            let (mut socket, _) = listener.accept().await.expect("accept compensation");
            let mut request = vec![0_u8; 4096];
            let read = socket.read(&mut request).await.expect("read compensation");
            let request = String::from_utf8_lossy(&request[..read]);
            assert!(request.starts_with("DELETE /channels/managed-bad HTTP/1.1"));
            socket
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .await
                .expect("write compensation response");
        });

        let client = HttpDiscordClient {
            directory_pages: crate::directory::Kept::default(),
            thread_api: crate::threads::ThreadApi::Off,
            thread_inventory: threading::InventoryCache::default(),
            provider_name: "Google Chat".to_owned(),
            client: reqwest::Client::new(),
            api_base: format!("http://{address}"),
            bot_token: Secret::new("abc"),
            request_timeout: std::time::Duration::from_secs(20),
            channel_registration: true,
            upstream_read_marks: false,
            owner_user_id: None,
            post_limit: crate::chat::PostLimit::chars(DISCORD_MAX_CONTENT_LEN),
            defuses_mentions: false,
            recent: crate::config::RecentReads::default(),
            range_reads: false,
            id_reads: false,
            head_reads: false,
            recent_many_reads: false,
            thread_reads: false,
            guilds: heads::GuildCache::default(),
            guild_id: None,
            unserved: Unserved::default(),
            limiter: RateLimiter::new(),
            posting: std::sync::Mutex::new(None),
        };
        assert!(matches!(
            client.register_channel("source", "label").await.expect_err("invalid policy").cause(),
            ChatError::Shape(detail) if detail.contains("writable")
        ));
        server.await.expect("mock server");
    }

    #[tokio::test]
    async fn malformed_policy_does_not_delete_a_reused_registration() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("listener address");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept registration");
            let mut request = vec![0_u8; 4096];
            let _read = socket.read(&mut request).await.expect("read registration");
            let body = r#"{"id":"managed-existing","created":false,"writable":"yes"}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write malformed response");
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(100), listener.accept())
                    .await
                    .is_err(),
                "a reused registration was deleted"
            );
        });

        let client = HttpDiscordClient {
            directory_pages: crate::directory::Kept::default(),
            thread_api: crate::threads::ThreadApi::Off,
            thread_inventory: threading::InventoryCache::default(),
            provider_name: "Google Chat".to_owned(),
            client: reqwest::Client::new(),
            api_base: format!("http://{address}"),
            bot_token: Secret::new("abc"),
            request_timeout: std::time::Duration::from_secs(20),
            channel_registration: true,
            upstream_read_marks: false,
            owner_user_id: None,
            post_limit: crate::chat::PostLimit::chars(DISCORD_MAX_CONTENT_LEN),
            defuses_mentions: false,
            recent: crate::config::RecentReads::default(),
            range_reads: false,
            id_reads: false,
            head_reads: false,
            recent_many_reads: false,
            thread_reads: false,
            guilds: heads::GuildCache::default(),
            guild_id: None,
            unserved: Unserved::default(),
            limiter: RateLimiter::new(),
            posting: std::sync::Mutex::new(None),
        };
        assert!(matches!(
            client.register_channel("source", "label").await.expect_err("invalid policy").cause(),
            ChatError::Shape(detail) if detail.contains("writable")
        ));
        server.await.expect("mock server");
    }

    #[tokio::test]
    async fn registration_ids_cannot_equal_the_bot_token() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        const TOKEN: &str = "path-safe-bot-token-123456789";
        for body in [
            format!(r#"{{"id":"{TOKEN}","created":false,"writable":true}}"#),
            format!(r#"{{"id":"{TOKEN}","created":true,"writable":"yes"}}"#),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind loopback");
            let address = listener.local_addr().expect("listener address");
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.expect("accept registration");
                let mut request = vec![0_u8; 4096];
                let _read = socket.read(&mut request).await.expect("read registration");
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket
                    .write_all(response.as_bytes())
                    .await
                    .expect("write response");
                assert!(
                    tokio::time::timeout(std::time::Duration::from_millis(100), listener.accept())
                        .await
                        .is_err(),
                    "the credential-shaped id was sent back in a DELETE path"
                );
            });

            let client = HttpDiscordClient {
                directory_pages: crate::directory::Kept::default(),
                thread_api: crate::threads::ThreadApi::Off,
                thread_inventory: threading::InventoryCache::default(),
                provider_name: "Google Chat".to_owned(),
                client: reqwest::Client::new(),
                api_base: format!("http://{address}"),
                bot_token: Secret::new(TOKEN),
                request_timeout: std::time::Duration::from_secs(20),
                channel_registration: true,
                upstream_read_marks: false,
                owner_user_id: None,
                post_limit: crate::chat::PostLimit::chars(DISCORD_MAX_CONTENT_LEN),
                defuses_mentions: false,
                recent: crate::config::RecentReads::default(),
                range_reads: false,
                id_reads: false,
                head_reads: false,
                recent_many_reads: false,
                thread_reads: false,
                guilds: heads::GuildCache::default(),
                guild_id: None,
                unserved: Unserved::default(),
                limiter: RateLimiter::new(),
                posting: std::sync::Mutex::new(None),
            };
            let error = client
                .register_channel("source", "label")
                .await
                .expect_err("credential-shaped ids must be rejected");
            assert!(!error.to_string().contains(TOKEN));
            server.await.expect("mock server");
        }
    }

    #[tokio::test]
    async fn bridge_error_bodies_cannot_echo_the_bot_token() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        const TOKEN: &str = "bridge-secret-token-123456789";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("listener address");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept registration");
            let mut request = vec![0_u8; 4096];
            let _read = socket.read(&mut request).await.expect("read registration");
            let body = format!("bridge rejected Authorization: Bot {TOKEN}; token={TOKEN}");
            let response = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write rejection");
        });

        let client = HttpDiscordClient {
            directory_pages: crate::directory::Kept::default(),
            thread_api: crate::threads::ThreadApi::Off,
            thread_inventory: threading::InventoryCache::default(),
            provider_name: "Google Chat".to_owned(),
            client: reqwest::Client::new(),
            api_base: format!("http://{address}"),
            bot_token: Secret::new(TOKEN),
            request_timeout: std::time::Duration::from_secs(20),
            channel_registration: true,
            upstream_read_marks: false,
            owner_user_id: None,
            post_limit: crate::chat::PostLimit::chars(DISCORD_MAX_CONTENT_LEN),
            defuses_mentions: false,
            recent: crate::config::RecentReads::default(),
            range_reads: false,
            id_reads: false,
            head_reads: false,
            recent_many_reads: false,
            thread_reads: false,
            guilds: heads::GuildCache::default(),
            guild_id: None,
            unserved: Unserved::default(),
            limiter: RateLimiter::new(),
            posting: std::sync::Mutex::new(None),
        };
        let error = client
            .register_channel("source", "label")
            .await
            .expect_err("bridge rejects registration");
        let rendered = error.to_string();
        assert!(rendered.contains("HTTP 401"), "{rendered}");
        assert!(rendered.contains("<redacted>"), "{rendered}");
        assert!(!rendered.contains(TOKEN), "token leaked: {rendered}");
        server.await.expect("mock server");
    }

    #[tokio::test]
    async fn bridge_post_retries_reuse_one_path_safe_nonce() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("listener address");
        let server = tokio::spawn(async move {
            let mut bodies = Vec::new();
            for attempt in 0..2 {
                let (mut socket, _) = listener.accept().await.expect("accept post");
                let mut request = vec![0_u8; 4096];
                let read = socket.read(&mut request).await.expect("read post");
                let request = String::from_utf8_lossy(&request[..read]);
                assert!(request.starts_with("POST /channels/managed-123/messages HTTP/1.1"));
                bodies.push(
                    request
                        .split("\r\n\r\n")
                        .nth(1)
                        .expect("request body")
                        .to_owned(),
                );
                if attempt == 0 {
                    let body = r#"{"retry_after":0.001,"global":false}"#;
                    let response = format!(
                        "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    socket
                        .write_all(response.as_bytes())
                        .await
                        .expect("write rate limit");
                } else {
                    let body = r#"{"id":"9001","channel_id":"managed-123","content":"hello","timestamp":"2026-09-19T00:00:00Z","author":{"id":"7","username":"bot","bot":true}}"#;
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    socket
                        .write_all(response.as_bytes())
                        .await
                        .expect("write post response");
                }
            }
            bodies
        });

        let client = HttpDiscordClient {
            directory_pages: crate::directory::Kept::default(),
            thread_api: crate::threads::ThreadApi::Off,
            thread_inventory: threading::InventoryCache::default(),
            provider_name: "Google Chat".to_owned(),
            client: reqwest::Client::new(),
            api_base: format!("http://{address}"),
            bot_token: Secret::new("abc"),
            request_timeout: std::time::Duration::from_secs(20),
            channel_registration: true,
            upstream_read_marks: false,
            owner_user_id: None,
            post_limit: crate::chat::PostLimit::chars(DISCORD_MAX_CONTENT_LEN),
            defuses_mentions: false,
            recent: crate::config::RecentReads::default(),
            range_reads: false,
            id_reads: false,
            head_reads: false,
            recent_many_reads: false,
            thread_reads: false,
            guilds: heads::GuildCache::default(),
            guild_id: None,
            unserved: Unserved::default(),
            limiter: RateLimiter::new(),
            posting: std::sync::Mutex::new(None),
        };
        client
            .post_message(&ChannelId("managed-123".to_owned()), "hello", None)
            .await
            .expect("retry succeeds");
        let bodies = server.await.expect("mock server");
        let first: serde_json::Value = serde_json::from_str(&bodies[0]).expect("first JSON");
        let second: serde_json::Value = serde_json::from_str(&bodies[1]).expect("second JSON");
        let nonce = first["nonce"].as_str().expect("bridge nonce");
        assert_eq!(second["nonce"], nonce, "a retry minted a different nonce");
        assert!(
            !nonce.is_empty()
                && nonce.len() <= 128
                && nonce.bytes().all(|byte| byte.is_ascii_alphanumeric()
                    || matches!(byte, b'-' | b'.' | b'_' | b'~')),
            "nonce is not path-safe: {nonce:?}"
        );
    }

    #[test]
    fn post_body_suppresses_mentions() {
        let request =
            post_request(BASE, &channel(), "@everyone deploy is green", None).expect("valid post");
        let body = request.body.expect("post has a body");
        assert_eq!(body["content"], "@everyone deploy is green");
        assert_eq!(
            body["allowed_mentions"]["parse"],
            serde_json::json!([]),
            "a posted message must never be able to ping the server"
        );
        assert_eq!(
            body["allowed_mentions"]["users"],
            serde_json::json!([]),
            "a message that mentions nobody must not authorize any ping"
        );
        assert!(body.get("message_reference").is_none());
        assert!(
            body.get("nonce").is_none(),
            "official Discord must not receive the provider bridge nonce"
        );
        assert_eq!(
            request.url,
            "https://discord.com/api/v10/channels/123/messages"
        );
    }

    #[test]
    fn a_user_mention_in_the_body_is_authorized_so_it_actually_notifies() {
        // The end of the feature: an id read off a message, written back as `<@id>`, has to ping.
        let request = post_request(
            BASE,
            &channel(),
            "<@1532416065114607829> the mac runner is back",
            None,
        )
        .expect("valid post");
        let body = request.body.expect("post has a body");
        assert_eq!(
            body["allowed_mentions"]["users"],
            serde_json::json!(["1532416065114607829"]),
            "the mentioned user must be authorized, or the ping is silently dropped"
        );
        assert_eq!(
            body["allowed_mentions"]["parse"],
            serde_json::json!([]),
            "authorizing one user must not re-enable Discord's own scan of the body"
        );
    }

    #[test]
    fn everyone_here_and_role_mentions_stay_unreachable() {
        let request = post_request(
            BASE,
            &channel(),
            "@everyone @here <@&999888777> deploy is green",
            None,
        )
        .expect("valid post");
        let body = request.body.expect("post has a body");
        assert_eq!(
            body["allowed_mentions"]["parse"],
            serde_json::json!([]),
            "the whole-server ping must stay off"
        );
        assert_eq!(
            body["allowed_mentions"]["users"],
            serde_json::json!([]),
            "a ROLE mention must not be smuggled through the user allowlist"
        );
    }

    #[test]
    fn mention_scanning_reads_discord_syntax_and_nothing_else() {
        assert_eq!(mentioned_user_ids("hello @coding_agent"), vec![]);
        assert_eq!(
            mentioned_user_ids("<@1> and <@!2> and <@1> again"),
            vec![UserId("1".to_owned()), UserId("2".to_owned())],
            "the legacy nickname form counts, and duplicates are not repeated"
        );
        assert_eq!(
            mentioned_user_ids("<@notanid> <@> <@12x> <@#5>"),
            vec![],
            "only decimal snowflakes are mentions"
        );
        assert_eq!(
            mentioned_user_ids("<@&7>"),
            vec![],
            "a role mention is not a user mention"
        );
    }

    #[test]
    fn the_mention_list_is_capped_at_discords_own_ceiling() {
        // Over the ceiling Discord rejects the whole message, so the post would fail entirely.
        let body_text = (0..DISCORD_MAX_MENTIONED_USERS + 20)
            .map(|i| format!("<@{}>", 1000 + i))
            .collect::<Vec<_>>()
            .join(" ");
        let request = post_request(BASE, &channel(), &body_text, None).expect("valid post");
        let body = request.body.expect("post has a body");
        assert_eq!(
            body["allowed_mentions"]["users"]
                .as_array()
                .expect("a list")
                .len(),
            DISCORD_MAX_MENTIONED_USERS
        );
    }

    #[test]
    fn post_body_carries_the_reply_target() {
        let request = post_request(BASE, &channel(), "ack", Some(&MessageId("999".to_owned())))
            .expect("valid post");
        let body = request.body.expect("post has a body");
        assert_eq!(body["message_reference"]["message_id"], "999");
    }

    /// `#263 post-split-per-provider`. Only a bridge continues a long post in the thread its
    /// first part is in; Discord itself keeps consecutive messages, threads or not. And a
    /// bridge's post is held to the size it was configured with, not to Discord's.
    #[test]
    fn only_a_bridge_continues_a_long_post_and_each_is_held_to_its_own_size() {
        let first = parse_message(&serde_json::json!({
            "id": "1000000000000000002", "channel_id": "123", "content": "part one",
            "timestamp": "2026-10-12T12:00:00.000000+00:00",
            "author": { "id": "7", "username": "bridge", "bot": true },
            "thread": { "id": "t_1", "root_message_id": "1000000000000000002", "is_root": true,
                        "reply_count": null, "reply_count_exact": false },
        }))
        .expect("message");
        let mut config = client_config("https://bridge.example/v1", true);
        for (thread_api, expected) in [
            (crate::threads::ThreadApi::Bridge, Some("t_1")),
            (crate::threads::ThreadApi::Native, None),
            (crate::threads::ThreadApi::Off, None),
        ] {
            config.thread_api = thread_api;
            let client = HttpDiscordClient::new(&config).expect("client");
            assert_eq!(
                client.continuation_thread(&channel(), &first).as_deref(),
                expected,
                "{thread_api:?}"
            );
        }
        let native = HttpDiscordClient::new(&client_config(BASE, false)).expect("client");
        assert_eq!(native.continuation_thread(&channel(), &first), None);
        assert_eq!(
            native.post_limit(&channel()),
            crate::chat::PostLimit::chars(DISCORD_MAX_CONTENT_LEN)
        );

        config.max_post_bytes = Some(30_000);
        let bridge = HttpDiscordClient::new(&config).expect("client");
        let long = "y".repeat(10_000);
        let request = post_request_with_nonce(
            "https://bridge.example/v1",
            &channel(),
            &long,
            None,
            None,
            &bridge.post_limit(&channel()),
        );
        assert!(request.is_ok(), "a bridge was refused a post it takes");
        let too_long = "y".repeat(30_001);
        assert!(matches!(
            post_request_with_nonce(
                "https://bridge.example/v1",
                &channel(),
                &too_long,
                None,
                None,
                &bridge.post_limit(&channel()),
            ),
            Err(DiscordError::Refused(detail)) if detail.contains("30000")
        ));
    }

    #[test]
    fn empty_and_oversized_posts_are_refused_before_discord_sees_them() {
        assert!(matches!(
            post_request(BASE, &channel(), "   ", None),
            Err(DiscordError::Refused(_))
        ));
        let long = "x".repeat(DISCORD_MAX_CONTENT_LEN + 1);
        assert!(matches!(
            post_request(BASE, &channel(), &long, None),
            Err(DiscordError::Refused(_))
        ));
        let exact = "x".repeat(DISCORD_MAX_CONTENT_LEN);
        assert!(post_request(BASE, &channel(), &exact, None).is_ok());
    }

    fn sample_payload() -> serde_json::Value {
        // Shaped after Discord's documented message object, newest first as Discord returns it.
        serde_json::json!([
          {
            "id": "1000000000000000002",
            "channel_id": "123",
            "content": "second",
            "timestamp": "2026-08-18T12:01:00.000000+00:00",
            "author": { "id": "300000000000000003", "username": "coder-bot", "global_name": null, "bot": true }
          },
          {
            "id": "1000000000000000001",
            "channel_id": "123",
            "content": "first",
            "timestamp": "2026-08-18T12:00:00.000000+00:00",
            "author": { "id": "400000000000000004", "username": "alice", "global_name": "Alice Doe", "bot": false }
          }
        ])
    }

    #[test]
    fn a_reply_carries_the_id_of_what_it_answers_and_an_ordinary_message_carries_none() {
        // Discord records a reply on the ANSWERING message, as `message_reference.message_id`, and
        // there is no field at all on the message being answered. Everything the inbox view does
        // with "this has been replied to" is derived from this one pointer, so it has to survive
        // the mapping.
        let payload = serde_json::json!([
          {
            "id": "1000000000000000002",
            "channel_id": "123",
            "content": "answering you",
            "timestamp": "2026-08-18T12:01:00.000000+00:00",
            "author": { "id": "3", "username": "coder-bot", "global_name": null, "bot": true },
            "message_reference": { "message_id": "1000000000000000001", "channel_id": "123" }
          },
          {
            "id": "1000000000000000001",
            "channel_id": "123",
            "content": "asking you",
            "timestamp": "2026-08-18T12:00:00.000000+00:00",
            "author": { "id": "4", "username": "alice", "global_name": "Alice Doe", "bot": false }
          }
        ]);
        let messages = parse_message_list(&payload).expect("parses");
        assert_eq!(messages[0].content, "asking you");
        assert_eq!(
            messages[0].reply_to, None,
            "the message being ANSWERED must not claim to be a reply; Discord marks only the answer"
        );
        assert_eq!(
            messages[1].reply_to.as_ref().map(MessageId::as_str),
            Some("1000000000000000001"),
            "the reply lost the id of what it answers"
        );
    }

    #[test]
    fn a_reference_without_a_message_id_is_an_ordinary_message_rather_than_a_shape_error() {
        // Discord uses `message_reference` for forwards and crossposts too, and those need not
        // carry the field this server reads. A missing pointer is "not a reply we can resolve",
        // never a refusal to parse the channel.
        let payload = serde_json::json!([{
            "id": "1000000000000000009",
            "channel_id": "123",
            "content": "forwarded",
            "timestamp": "2026-08-18T12:02:00.000000+00:00",
            "author": { "id": "5", "username": "someone", "global_name": null, "bot": false },
            "message_reference": { "channel_id": "456" }
        }]);
        let messages = parse_message_list(&payload).expect("parses");
        assert_eq!(messages[0].reply_to, None);
    }

    #[test]
    fn payload_is_mapped_and_reordered_oldest_first() {
        let messages = parse_message_list(&sample_payload()).expect("parses");
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].content, "first");
        assert_eq!(
            messages[0].author, "Alice Doe",
            "global_name wins over username"
        );
        assert!(!messages[0].author_is_bot);
        assert_eq!(messages[1].content, "second");
        assert_eq!(
            messages[1].author, "coder-bot",
            "null global_name falls back to username"
        );
        assert!(messages[1].author_is_bot);
        assert_eq!(messages[1].channel_id.as_str(), "123");
        assert_eq!(
            messages[0].author_id.as_str(),
            "400000000000000004",
            "the author snowflake must survive the mapping; it is what a mention is built from"
        );
        assert_eq!(
            messages[1].author_id.as_str(),
            "300000000000000003",
            "a BOT author carries an id too: addressing another agent is a legitimate reply"
        );
    }

    #[test]
    fn a_message_whose_author_has_no_id_fails_loudly() {
        // Defaulting to an empty id would mint `<@>`, which is not a mention and not an error
        // either — it would just quietly fail to notify anyone.
        let value = serde_json::json!({
            "id": "5", "channel_id": "123", "timestamp": "t",
            "author": { "username": "u" }
        });
        assert!(matches!(parse_message(&value), Err(DiscordError::Shape(_))));
    }

    #[test]
    fn discord_file_posts_keep_attachment_and_embed_only_bodies_visible() {
        let base = serde_json::json!({"id":"5", "channel_id":"123", "timestamp":"t",
            "author":{"id":"7", "username":"u"}});
        for (extra, expected) in [
            (
                serde_json::json!({"attachments":[{"filename":"photo.png", "content_type":"image/png", "url":"https://cdn.discordapp.com/photo.png"}]}),
                "📎 [photo.png](<https://cdn.discordapp.com/photo.png>) · image/png",
            ),
            (
                serde_json::json!({"embeds":[{"title":"A preview", "url":"https://example.org/article"}]}),
                "📎 [A preview](<https://example.org/article>) · embed",
            ),
            (
                serde_json::json!({"content":"words", "attachments":[{"filename":"log.txt"}, {"filename":"other.txt"}]}),
                "words\n\n📎 log.txt\n📎 other.txt",
            ),
            (
                serde_json::json!({"embeds":[{"url":"https://example.org/only"}]}),
                "📎 [https://example.org/only](<https://example.org/only>) · embed",
            ),
            (
                serde_json::json!({"attachments":[{"filename":"evil*[name]\n.txt", "url":"javascript:alert(1)"}]}),
                "📎 evil\\*\\[name\\] .txt",
            ),
        ] {
            let mut wire = base.clone();
            wire.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            assert_eq!(parse_message(&wire).unwrap().content, expected);
        }
        assert_eq!(
            parse_message(&base).unwrap().content,
            "",
            "truly empty posts stay empty"
        );
    }

    #[test]
    fn a_message_with_no_content_is_kept_not_dropped() {
        let value = serde_json::json!({
            "id": "5", "channel_id": "123", "timestamp": "t",
            "author": { "id": "500000000000000005", "username": "u" }
        });
        let message = parse_message(&value).expect("attachment-only messages still parse");
        assert_eq!(message.content, "");
        assert!(!message.author_is_bot);
    }

    #[test]
    fn an_edit_time_is_read_as_discord_and_the_bridge_send_it() {
        // `#320 slack-edited-mark`: `edited_timestamp`, null on a message never edited.
        let with = |edited: serde_json::Value| {
            parse_message(&serde_json::json!({
                "id": "5", "channel_id": "123", "timestamp": "2026-10-14T10:00:00.000000+00:00",
                "content": "fixed", "edited_timestamp": edited,
                "author": { "id": "500000000000000005", "username": "u" }
            }))
            .expect("parses")
            .edited_timestamp
        };
        assert_eq!(
            with(serde_json::json!("2026-10-14T10:05:00.123000+00:00")).as_deref(),
            Some("2026-10-14T10:05:00.123000+00:00")
        );
        assert_eq!(with(serde_json::Value::Null), None);
        assert_eq!(with(serde_json::json!("")), None);
        assert_eq!(
            with(serde_json::json!(17)),
            None,
            "not a time is not an edit"
        );
        let never = parse_message(&serde_json::json!({
            "id": "5", "channel_id": "123", "timestamp": "t",
            "author": { "id": "500000000000000005", "username": "u" }
        }))
        .expect("parses");
        assert_eq!(never.edited_timestamp, None);
    }

    fn reacted(reactions: serde_json::Value) -> Message {
        parse_message(&serde_json::json!({
            "id": "5", "channel_id": "123", "timestamp": "t", "content": "ack me",
            "author": { "id": "500000000000000005", "username": "u" },
            "reactions": reactions,
        }))
        .expect("a message with reactions parses")
    }

    #[test]
    fn reactions_are_read_as_discord_and_the_bridge_send_them() {
        // `#219 emoji-reactions`. The shape both Discord's message object and the Google Chat
        // bridge carry: a standard emoji is its glyph with a null id, a custom one has an id.
        let message = reacted(serde_json::json!([
            {"emoji": {"id": null, "name": "👀"}, "count": 1, "me": false,
             "count_details": {"burst": 0, "normal": 1}, "burst_colors": []},
            {"emoji": {"name": "✅"}, "count": 1},
            {"emoji": {"id": "112233", "name": "party-parrot", "animated": false}, "count": 3},
            {"emoji": {"id": "customEmojis/abc", "name": ":ack-claim:"}, "count": 1},
            {"emoji": {"id": "998877", "name": null}, "count": 2},
        ]));
        let reactions = message.reactions.expect("an array is an answer");
        let shown: Vec<(&str, bool, Option<&str>, u32)> = reactions
            .iter()
            .map(|r| (r.emoji.as_str(), r.custom, r.custom_id.as_deref(), r.count))
            .collect();
        assert_eq!(
            shown,
            [
                ("👀", false, None, 1),
                ("✅", false, None, 1),
                ("party-parrot", true, Some("112233"), 3),
                // The bridge may pass a name with its colons; the page adds its own.
                ("ack-claim", true, Some("customEmojis/abc"), 1),
                // A deleted custom emoji has no name left, and is still a reaction.
                ("emoji", true, Some("998877"), 2),
            ]
        );
    }

    #[test]
    fn no_reactions_array_is_not_the_same_answer_as_an_empty_one() {
        // Absent or not an array: this copy says nothing about reactions. Empty: there are none.
        let value = serde_json::json!({
            "id": "5", "channel_id": "123", "timestamp": "t",
            "author": { "id": "500000000000000005", "username": "u" }
        });
        assert_eq!(parse_message(&value).expect("parses").reactions, None);
        assert_eq!(reacted(serde_json::Value::Null).reactions, None);
        assert_eq!(reacted(serde_json::json!({"👀": 1})).reactions, None);
        assert_eq!(reacted(serde_json::json!([])).reactions, Some(Vec::new()));
    }

    #[test]
    fn a_malformed_reaction_is_skipped_and_never_fails_the_message() {
        let message = reacted(serde_json::json!([
            {"emoji": {"name": "👀"}, "count": 0},
            {"emoji": {"name": "👀"}, "count": -1},
            {"emoji": {"name": "👀"}, "count": "1"},
            {"emoji": {"name": "  "}, "count": 1},
            {"emoji": {}, "count": 1},
            {"count": 1},
            "👀",
            {"emoji": {"name": "✅"}, "count": 5_000_000_000_u64},
        ]));
        let reactions = message.reactions.expect("an array is an answer");
        assert_eq!(reactions.len(), 1, "{reactions:?}");
        assert_eq!(reactions[0].emoji, "✅");
        assert_eq!(reactions[0].count, u32::MAX, "a count past u32 saturates");
        assert_eq!(message.content, "ack me", "the message itself survived");
    }

    #[test]
    fn reactions_are_bounded_in_number_and_length() {
        let many: Vec<serde_json::Value> = (0..MAX_REACTIONS + 10)
            .map(|i| serde_json::json!({"emoji": {"id": i.to_string(), "name": format!("e{i}")}, "count": 1}))
            .collect();
        let reactions = reacted(serde_json::Value::Array(many))
            .reactions
            .expect("an answer");
        assert_eq!(reactions.len(), MAX_REACTIONS);
        assert_eq!(reactions[0].emoji, "e0", "the provider's order is kept");
        let long = "x".repeat(MAX_REACTION_CHARS * 3);
        let reactions =
            reacted(serde_json::json!([{"emoji": {"id": long, "name": long}, "count": 1}]))
                .reactions
                .expect("an answer");
        assert_eq!(reactions[0].emoji.chars().count(), MAX_REACTION_CHARS);
        assert_eq!(
            reactions[0]
                .custom_id
                .as_deref()
                .map(|id| id.chars().count()),
            Some(MAX_REACTION_CHARS)
        );
    }

    /// A JSON answer on a loopback socket, with its length worked out.
    fn json_response(body: &str) -> &'static str {
        Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\
                 Content-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .into_boxed_str(),
        )
    }

    /// A message wire object created at `ms`, its snowflake and timestamp agreeing.
    fn wire_at(ms: i64, content: &str) -> serde_json::Value {
        serde_json::json!({
            "id": MessageId::at_time_ms(ms).as_str(),
            "channel_id": "123",
            "content": content,
            "timestamp": crate::clock::iso_from_ms(ms),
            "author": { "id": "7", "username": "bridge", "bot": false }
        })
    }

    const RANGE_BASE_MS: i64 = 1_787_000_000_000;

    fn window() -> crate::chat::TimeRange {
        crate::chat::TimeRange {
            since_ms: RANGE_BASE_MS,
            until_ms: Some(RANGE_BASE_MS + 60_000),
        }
    }

    /// remote-ops-audit W10 `#287 bulk-reads`: with `range_reads`, a span is one request naming the
    /// window, the order, the page size and the cursor, and the answer's own word on exhaustion
    /// is what comes back.
    #[tokio::test]
    async fn a_bridge_with_range_reads_asks_for_the_window_in_one_request() {
        let body = serde_json::json!({
            "messages": [
                wire_at(RANGE_BASE_MS + 1_000, "inside"),
                wire_at(RANGE_BASE_MS + 60_000, "at the end, so outside"),
            ],
            "next": "after-inside",
            "exhausted": false,
            "as_of": "2026-10-13T12:00:00Z",
        });
        let (base, server) = answer_once(json_response(&body.to_string())).await;
        let client = HttpDiscordClient {
            directory_pages: crate::directory::Kept::default(),
            range_reads: true,
            ..bridge_client(base, false)
        };
        assert_eq!(
            client.read_caps(&channel()),
            crate::chat::ReadCaps {
                range: crate::chat::Support::Native,
                page_rows: BRIDGE_RANGE_ROWS,
                ..crate::chat::ReadCaps::default()
            }
        );
        let read = client
            .fetch_range(
                &channel(),
                &crate::chat::ReadScope::Main,
                window(),
                crate::chat::RangeOrder::NewestFirst,
                500,
                Some("c/1+="),
            )
            .await
            .expect("range read");
        let request = server.await.expect("mock server");
        assert!(
            request.starts_with(
                "GET /channels/123/messages?since=2026-08-17T20%3A53%3A20Z\
                 &until=2026-08-17T20%3A54%3A20Z&order=newest&limit=200&cursor=c%2F1%2B%3D HTTP/1.1"
            ),
            "{request}"
        );
        let contents: Vec<&str> = read.messages.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(
            contents,
            ["inside"],
            "the bridge's answer is held to the window"
        );
        assert_eq!(read.next.as_deref(), Some("after-inside"));
        assert!(!read.exhausted);
        assert_eq!(read.as_of.as_deref(), Some("2026-10-13T12:00:00Z"));
    }

    /// Off, the default: the bridge is read exactly as before, one `/messages` page after the
    /// millisecond before the window, and nothing claims to be cheap.
    #[tokio::test]
    async fn a_bridge_without_range_reads_is_read_as_it_always_was() {
        let body = serde_json::json!([wire_at(RANGE_BASE_MS + 1_000, "inside")]);
        let (base, server) = answer_once(json_response(&body.to_string())).await;
        let client = bridge_client(base, false);
        assert_eq!(
            client.read_caps(&channel()),
            crate::chat::ReadCaps::default()
        );
        let read = client
            .fetch_range(
                &channel(),
                &crate::chat::ReadScope::Main,
                window(),
                crate::chat::RangeOrder::OldestFirst,
                11,
                None,
            )
            .await
            .expect("range read");
        let request = server.await.expect("mock server");
        let after = MessageId::at_time_ms(RANGE_BASE_MS - 1);
        assert!(
            request.starts_with(&format!(
                "GET /channels/123/messages?limit=11&after={} HTTP/1.1",
                after.as_str()
            )),
            "{request}"
        );
        assert_eq!(read.messages.len(), 1);
        assert!(!read.exhausted);
    }

    #[test]
    fn a_range_read_answer_is_read_strictly() {
        let good = parse_range_read(
            &serde_json::json!({"messages": [], "next": null, "exhausted": true}),
            window(),
        )
        .expect("an empty, exhausted window");
        assert!(good.exhausted && good.next.is_none() && good.as_of.is_none());
        for broken in [
            // A bridge that ignored the parameters and answered the newest messages.
            serde_json::json!([wire_at(RANGE_BASE_MS + 1_000, "newest")]),
            serde_json::json!({"messages": [], "next": null}),
            serde_json::json!({"messages": [], "next": null, "exhausted": "yes"}),
            serde_json::json!({"next": null, "exhausted": false}),
            serde_json::json!({"messages": [], "next": "more", "exhausted": true}),
            serde_json::json!({"messages": [], "next": 7, "exhausted": false}),
            serde_json::json!({"messages": [], "next": "", "exhausted": false}),
            serde_json::json!({"messages": [], "next": "x".repeat(2049), "exhausted": false}),
            serde_json::json!({"messages": [], "next": null, "exhausted": false, "as_of": 5}),
        ] {
            assert!(
                matches!(
                    parse_range_read(&broken, window()),
                    Err(ChatError::Shape(_))
                ),
                "{broken} was accepted"
            );
        }
    }

    #[test]
    fn a_malformed_payload_fails_loudly() {
        assert!(matches!(
            parse_message_list(&serde_json::json!({"not": "an array"})),
            Err(DiscordError::Shape(_))
        ));
        assert!(matches!(
            parse_message(&serde_json::json!({"id": "5"})),
            Err(DiscordError::Shape(_))
        ));
    }
}
