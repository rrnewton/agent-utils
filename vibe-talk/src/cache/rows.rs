//! The cache's own names for channels, scopes and messages, and how a [`Message`] is stored.
//!
//! # What is stored of a message, and what is not
//!
//! Stored: the provider's [`Message`] as the client normalised it, minus every field that is
//! derived when it is served. Reading a row back gives exactly the message the client produced,
//! with those fields empty: `spoken_time`, `spoken_content`, `content_html`, `heading`,
//! `noise` and `upstream_url` are never stored, so a row served from the cache goes through stamping, the noise
//! rules and rendering exactly as an upstream one does. Provider JSON as received, headers,
//! cursors and tokens are never stored either.

use serde::{Deserialize, Serialize};

use crate::model::{ChannelId, MentionName, Message, MessageId, Reaction, UserId};
use crate::threads::MessageThread;

/// A channel as the cache names it: the provider it belongs to, and its id there.
///
/// The provider key is part of the name because one server can hold several providers, and two
/// providers' channel ids are different channels even when the text is the same.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChanKey {
    /// `[[providers]] key`.
    pub provider_key: String,
    /// The channel id in the application namespace, as [`Message::channel_id`] carries it.
    pub channel_id: String,
}

impl ChanKey {
    /// Name a channel.
    #[must_use]
    pub fn new(provider_key: impl Into<String>, channel_id: impl Into<String>) -> Self {
        Self {
            provider_key: provider_key.into(),
            channel_id: channel_id.into(),
        }
    }
}

/// A view of a channel that lists messages: the channel's own messages, everything flat, or one
/// thread.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Scope {
    /// Top-level messages (and, on Slack, replies also sent to the channel).
    Main,
    /// Everything in time order, replies included: the bridge's space-level list.
    Flat,
    /// The replies of one thread, by its opaque id.
    Thread(String),
}

impl Scope {
    /// The stored `scope_key`: `main`, `flat` or `thread:<id>`.
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Self::Main => "main".to_owned(),
            Self::Flat => "flat".to_owned(),
            Self::Thread(id) => format!("thread:{id}"),
        }
    }

    /// Read a stored `scope_key`.
    #[must_use]
    pub fn parse(key: &str) -> Option<Self> {
        match key {
            "main" => Some(Self::Main),
            "flat" => Some(Self::Flat),
            other => other
                .strip_prefix("thread:")
                .filter(|id| !id.is_empty())
                .map(|id| Self::Thread(id.to_owned())),
        }
    }

    /// The stored `home_scope` kind: `main`, `flat` or `thread`.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Flat => "flat",
            Self::Thread(_) => "thread",
        }
    }
}

/// One message offered to the cache by a read or a push.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Incoming {
    /// The message as the provider client normalised it. Derived fields are ignored.
    pub message: Message,
    /// The scope this message belongs to by nature: where an exhaustive listing that lacks it
    /// means it was deleted.
    pub home: Scope,
    /// The provider's edit time, when it reports one: [`Message::edited_timestamp`], read as an
    /// instant.
    pub edited_ms: Option<i64>,
    /// Whether every copy of this message its provider gives reports its edits, so that a copy
    /// with no edit time is of a message not edited when it was read ([`super::merge`], rule 2).
    /// Set by [`super::observe`] for the providers that do.
    pub reports_edits: bool,
    /// Whether this copy is the live poller's own read, published on the feed, rather than a
    /// change the feed carried: it is the message as the poller's read found it, never one held
    /// back behind a later edit. Set by [`super::observe::pushed`]. `#469
    /// replication-model-tests`.
    pub polled: bool,
}

impl Incoming {
    /// Offer `message`, whose home scope is `home`. The fields derived when a message is served
    /// (spoken forms, rendered HTML, the heading, the noise mark) are dropped here: the cache never
    /// stores them, and they would only make the queued copy larger than its byte budget counts.
    #[must_use]
    pub fn new(mut message: Message, home: Scope) -> Self {
        message.spoken_time = String::new();
        message.spoken_content = String::new();
        message.content_html = String::new();
        message.heading = None;
        message.noise = false;
        message.bridge_warning = false;
        // `#408 copy-upstream-link`: formed when served, from the deployment's current
        // configuration, so a stored one is never read back stale.
        message.upstream_url = None;
        // `#3453`: a system stamp isn't written in the first place. This is
        // firmer than the transcript precedent on purpose — a held stamp can
        // outlive surfacing if nothing re-reads that root, and nothing loses
        // information by dropping it, since the store row and the root text
        // both survive.
        message.system = None;
        if let Some(thread) = &mut message.thread {
            thread.system = None;
        }
        let edited_ms = message
            .edited_timestamp
            .as_deref()
            .and_then(crate::clock::instant_ms);
        Self {
            message,
            home,
            edited_ms,
            reports_edits: false,
            polled: false,
        }
    }

    /// The same copy, from a provider whose every copy reports the message's edits or not.
    #[must_use]
    pub fn reporting_edits(mut self, reports_edits: bool) -> Self {
        self.reports_edits = reports_edits;
        self
    }
}

/// A message read back from the cache, with what the cache knows about that copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedMessage {
    /// The message, with every derived field empty: stamp, mark and render it as an upstream one.
    pub message: Message,
    /// Provider creation time, as the cache orders by it.
    pub created_ms: i64,
    /// Local time of the observation that set this content.
    pub observed_ms: i64,
    /// Whether the content came from a push, so that it may be only a snippet, and no read has
    /// proven it whole since (merge rule 5). Such a text is never served as the message.
    pub content_partial: bool,
    /// For a row read through one scope: when the latest read of that scope's newest end to list
    /// it while it lay at or above the head's settled top began, local time. `None` when no such
    /// read listed it, and for a row read by id.
    pub vouched_ms: Option<i64>,
}

/// The JSON `extra` column: what a message carries beyond the indexed columns.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Extra {
    /// The provider's exact instant, as [`Message::timestamp`].
    pub(crate) timestamp: String,
    /// The provider's thread record for this message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) thread: Option<MessageThread>,
    /// Reaction tallies, when the source could see them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reactions: Option<Vec<Reaction>>,
    /// Who the message's mentions name, as [`Message::mentions`]. `#318 slack-mention-names`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) mentions: Vec<MentionName>,
    /// When the provider says the message was last edited, as [`Message::edited_timestamp`].
    /// `#320 slack-edited-mark`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) edited_timestamp: Option<String>,
    /// The operation key the provider carried on the message, as [`Message::op_key`]. `#465 replication-c6-op-key-marker`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) op_key: Option<String>,
    /// A trace entry's v2 `sent` references, as [`Message::sent_refs`]
    /// (`#1886` part C): kept so a day served from the cache resolves
    /// the same sent messages a fresh read would.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) sent_refs: Vec<crate::transcripts::SentRef>,
}

/// Provider creation time, derived as `ops::message_ms` derives it: the id's own time first (a
/// snowflake carries it), then the timestamp. `None` when neither says.
#[must_use]
pub fn created_ms(message: &Message) -> Option<i64> {
    message
        .id
        .created_at_ms()
        .or_else(|| crate::clock::instant_ms(&message.timestamp))
}

/// The numeric id, when the id is a number that fits: the tiebreak inside one millisecond.
pub(crate) fn numeric_id(message: &Message) -> Option<i64> {
    message.id.numeric().and_then(|n| i64::try_from(n).ok())
}

/// The content hash as the store's summaries key spells it, so a cached row can be joined to
/// its summary.
pub(crate) fn content_hash(content: &str) -> String {
    format!("{:016x}", crate::summarize::content_hash(content))
}

/// The `thread_id` column for an incoming message: set for a reply, and for a root only once a
/// listing shows it has replies. An unanswered top-level message names itself the root of its
/// own thread on several providers, and must not look like a thread to thread search.
pub(crate) fn thread_id(message: &Message) -> Option<String> {
    let thread = message.thread.as_ref()?;
    if thread.is_root && thread.reply_count.unwrap_or(0) == 0 {
        None
    } else {
        Some(thread.id.clone())
    }
}

/// Rebuild a message from its stored columns.
#[allow(clippy::too_many_arguments)]
pub(crate) fn reconstruct(
    channel_id: &str,
    message_id: &str,
    author_id: &str,
    author: &str,
    author_is_bot: bool,
    reply_to: Option<String>,
    content: String,
    extra: &str,
) -> Message {
    let mut extra: Extra = serde_json::from_str(extra).unwrap_or_default();
    // `#2812`: binding is a serve-time fact, never a held one — a row written by any path
    // serves with it uncomputed, and the facts pass recomputes it. `#3453`:
    // a system stamp is the same kind of fact, and a row an older or a
    // different path wrote with one shouldn't outlive the thread surfacing.
    if let Some(thread) = extra.thread.as_mut() {
        thread.binding = None;
        thread.system = None;
    }
    Message {
        system: None,
        thread: extra.thread,
        id: MessageId(message_id.to_owned()),
        channel_id: ChannelId(channel_id.to_owned()),
        author: author.to_owned(),
        author_id: UserId(author_id.to_owned()),
        author_is_bot,
        timestamp: extra.timestamp,
        spoken_time: String::new(),
        edited_timestamp: extra.edited_timestamp,
        reply_to: reply_to.map(MessageId),
        content,
        spoken_content: String::new(),
        content_html: String::new(),
        noise: false,
        bridge_warning: false,
        labels: Vec::new(),
        plain_labels: Vec::new(),
        manual_labels: Vec::new(),
        sent_refs: extra.sent_refs,
        sent_vestigial: false,
        reactions: extra.reactions,
        heading: None,
        mentions: extra.mentions,
        upstream_url: None,
        upstream_app_url: None,
        op_key: extra.op_key,
        observed_ms: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_keys_round_trip_and_a_bare_thread_prefix_is_not_a_scope() {
        for scope in [Scope::Main, Scope::Flat, Scope::Thread("17.5".to_owned())] {
            assert_eq!(Scope::parse(&scope.key()), Some(scope.clone()));
        }
        assert_eq!(Scope::parse("thread:"), None);
        assert_eq!(Scope::parse("other"), None);
        assert_eq!(Scope::Thread("x".to_owned()).kind(), "thread");
    }

    #[test]
    fn an_unanswered_root_has_no_thread_id_and_a_reply_or_an_answered_root_does() {
        let mut message = crate::cache::fixtures::message("1", "a", "x", 5);
        assert_eq!(thread_id(&message), None);
        message.thread = Some(MessageThread {
            class: None,
            system: None,
            hue: None,
            display_name: None,
            summary: None,
            id: "t1".to_owned(),
            root_message_id: Some(MessageId("1".to_owned())),
            is_root: true,
            broadcast: false,
            reply_count: Some(0),
            reply_count_exact: true,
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
        assert_eq!(thread_id(&message), None);
        if let Some(thread) = message.thread.as_mut() {
            thread.reply_count = Some(2);
        }
        assert_eq!(thread_id(&message).as_deref(), Some("t1"));
        if let Some(thread) = message.thread.as_mut() {
            thread.is_root = false;
            thread.reply_count = None;
        }
        assert_eq!(thread_id(&message).as_deref(), Some("t1"));
    }

    #[test]
    fn an_incoming_message_keeps_no_field_derived_when_it_is_served() {
        let mut message = crate::cache::fixtures::message("1", "a", "hello", 5);
        message.spoken_time = "09:51".to_owned();
        message.spoken_content = "hello there".to_owned();
        message.content_html = "<p>hello</p>".to_owned();
        message.noise = true;
        message.bridge_warning = true;
        message.heading = Some(crate::model::Heading::default());
        let incoming = Incoming::new(message, Scope::Main);
        assert_eq!(
            incoming.message,
            crate::cache::fixtures::message("1", "a", "hello", 5)
        );
    }

    #[test]
    fn the_cache_neither_writes_nor_serves_a_system_stamp() {
        // `#3453`: firmer than the transcript class beside it, which the
        // cache does hold. A held system stamp can outlive surfacing if
        // nothing re-reads that root, so the store row and the root text are
        // the only authorities and this copy isn't a hint at all.
        let stamp = crate::system_threads::SystemThread {
            kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
            source: crate::system_threads::SOURCE_OWN_RECORD.to_owned(),
        };
        let mut message = crate::cache::fixtures::reply("2", "t1", "a definition", 5);
        message.thread.as_mut().expect("thread").system = Some(stamp);
        let incoming = Incoming::new(message.clone(), Scope::Thread("t1".to_owned()));
        assert_eq!(incoming.message.thread.expect("thread").system, None);

        // A row some other path wrote with one serves without it.
        let extra = Extra {
            timestamp: message.timestamp.clone(),
            thread: message.thread.clone(),
            ..Extra::default()
        };
        let rebuilt = reconstruct(
            "C1",
            "2",
            "U-a",
            "a",
            false,
            None,
            "a definition".to_owned(),
            &serde_json::to_string(&extra).expect("extra"),
        );
        assert_eq!(rebuilt.thread.expect("thread").system, None);
    }

    #[test]
    fn the_creation_time_comes_from_the_id_first_then_the_timestamp() {
        let message = crate::cache::fixtures::message("not-a-number", "a", "x", 1_700_000_000_000);
        assert_eq!(created_ms(&message), Some(1_700_000_000_000));
        let snowflake = Message {
            id: MessageId(((1_000_u64) << 22).to_string()),
            ..message.clone()
        };
        assert_eq!(created_ms(&snowflake), Some(1_420_070_401_000));
        let neither = Message {
            timestamp: "yesterday".to_owned(),
            ..message
        };
        assert_eq!(created_ms(&neither), None);
    }
}
