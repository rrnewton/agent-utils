//! The operations behind BOTH the JSON API and the MCP tools.
//!
//! There are now two front doors onto the same capability — `/api/v1/...` for the phone web app,
//! and `/mcp` for a hosted voice agent — and the dangerous failure mode is that they drift: one
//! of them forgets the channel allowlist, or the read/write split, or the untrusted-content
//! boundary. So the policy lives here, once, and both transports call it.
//!
//! What is deliberately NOT here: authentication. Deciding whether a caller may act at all is the
//! transport's job, because the two transports present credentials differently (a bearer header
//! on a REST route, a bearer header on a JSON-RPC POST) even though they check the same tokens.
//! Every function below assumes the caller has already been authorized for the scope it needs;
//! the scope each one needs is stated in its documentation and enforced by its only callers.

use std::sync::Arc;

use crate::cache::shadow::{Ask, Consumer, Upstream, View, Wants};
use crate::cache::{PendingServe, RefreshClaim, RefreshKey, ServeOutcome, ServedAnswer};
use crate::chat::ChatError;
use crate::classification::Excluded;
use crate::model::{ChannelId, ChannelInfo, Message, MessageId};
use crate::retrieval::{self, Resolution};
use crate::state::AppState;
use crate::summary::{self, DigestEntry, DEFAULT_SUMMARY_CHARS};

/// Why an operation could not be carried out.
///
/// These are the refusals a *correctly authenticated* caller can hit. Authentication failures do
/// not appear here at all — see [`crate::auth`].
#[derive(Debug, thiserror::Error)]
pub enum OpError {
    /// The channel is not in the configured allowlist. This is the same answer a caller gets for
    /// a channel that does not exist, on purpose: the allowlist is not a directory to probe.
    #[error("that channel is not configured on this server")]
    UnknownChannel,
    /// The message is not in the window this server fetched.
    #[error("that message is not in the recent window for this channel")]
    UnknownMessage,
    /// A resolve call arrived with nothing to resolve.
    #[error("query must not be empty")]
    EmptyQuery,
    /// The channel is configured, but read-only.
    #[error("this channel is configured read-only")]
    ChannelNotWritable,
    /// A cursor argument was not a Discord message id.
    #[error("that cursor is not a message id; use the one the previous page handed back")]
    InvalidCursor,
    /// A forward cursor that does not decode, or was issued for another channel, view or thread.
    /// `#203 incremental-refresh`. The caller reads the newest page again, which issues one that
    /// fits.
    #[error(
        "that forward cursor was not issued for this channel and view; read the newest page again"
    )]
    CursorMismatch,
    /// The requested span could not be turned into a single walk.
    #[error(
        "that is not a span this server can walk: give either a cursor to step back from, or a \
         start time and an optional end time, but not both"
    )]
    InvalidRange,
    /// A relative window (`hours`) that is not a whole number of hours inside the allowed range.
    /// `#190 voice-agent-tools`.
    #[error("hours must be a whole number from 1 to {MAX_WINDOW_HOURS}")]
    InvalidHours,
    /// A relative window given together with an absolute one. `hours` already says where the span
    /// starts, so combining it with `since`, `until` or `before` would leave the caller unable to
    /// know which of the two it got.
    #[error(
        "give hours on its own: it already says where the span starts, so it cannot be combined \
         with since, until or before"
    )]
    HoursWithSpan,
    /// Some parts of a split message reached the chat provider and the rest did not.
    ///
    /// A distinct variant rather than a plain [`ChatError`], because the two call for opposite things
    /// from the caller. A plain failure means "nothing happened, send it again". This means "half
    /// of it is in the channel and cannot be unsent" — sending the whole thing again would post
    /// the first half twice. `unsent` is the remainder, and once the caller has cleared their
    /// draft it is the only copy of that text in existence, so it travels with the error rather
    /// than being reconstructable from it.
    #[error("posted {posted} part(s) and then failed: {cause}")]
    PartiallyPosted {
        /// How many parts the provider accepted before the failure.
        posted: usize,
        /// The text that did not reach the provider, ready to be sent on its own.
        unsent: String,
        /// Why the next part failed.
        cause: String,
        /// Whether that failure was a moment rather than an answer; see [`ChatError::is_transient`].
        retryable: bool,
        /// Whether sending `unsent` again, with the same key, to `thread_id`, and with the reply
        /// target only when `thread_id` is the request's own, asks the provider for the part that
        /// failed under the very words and key it had, and for nothing already posted. See
        /// [`unsent_remainder`].
        resumable: bool,
        /// The thread `unsent` belongs in: the request's own, or — `#263
        /// post-split-per-provider` — the thread the first part started, where the rest of a
        /// post to the conversation was going. `None` for the conversation itself.
        thread_id: Option<String>,
        /// Whether the part that failed may have been posted anyway, so `posted` counts only the
        /// parts known to have landed; see [`ChatError::may_have_delivered`]. `#264
        /// voice-send-approval`: what lets a voice agent say "not confirmed" rather than "not
        /// sent" about a post whose answer was lost.
        uncertain: bool,
        /// The provider's refusal of the part that failed, when it refused it: its status, its
        /// reason, and that reason in the reader's words. `#444 send-refusal-reason`. `None` for
        /// a failure that is not a refusal, which [`ChatError::is_transient`] may call a moment.
        refusal: Option<Box<crate::send_refusal::SendRefusal>>,
        /// The first part as the provider accepted it, when any part was. `#270
        /// voice-transcript-markers`: what lets a card for a partial send open the message.
        first: Option<Box<Message>>,
    },

    /// A catch-up's deadline passed before this channel was read, and nothing earlier is held.
    /// `#210 voice-catchup-speed`. The read carries on without the caller, so asking again in a
    /// moment is answered from what it brings.
    #[error(
        "the chat service did not answer in time and this server holds no earlier copy; it is \
         still being read, so ask again in a moment"
    )]
    NotReadInTime,

    /// An idempotency key already names another post — other words, or another channel — which
    /// this request neither repeats nor continues. Nothing was posted. `#448 send-dedupe`: a new
    /// message needs a new key.
    #[error("that idempotency_key already names another post; send a new message under a new key")]
    KeyReused,

    /// The test credential asked for a read the cache cannot answer, and
    /// answering it would call the chat provider. `#2060
    /// vibe-talk-realistic-testing` Part B (B2): refused, never fetched.
    #[error(
        "this read is not held in the message cache, and the test credential is never \
         answered from the chat provider"
    )]
    TestReadCacheOnly,

    /// A typed reference resolved to nothing: the words are the whole
    /// refusal, written for the reader who typed it. `#2927 goto-message`.
    #[error("{0}")]
    UnresolvedRef(String),

    /// The configured chat provider failed, or refused the request before it was sent.
    #[error(transparent)]
    Chat(#[from] ChatError),
    /// The durable state store failed, or is not configured at all.
    #[error(transparent)]
    Store(#[from] crate::store::StoreError),
    /// The summariser could not produce a summary.
    #[error(transparent)]
    Summarizer(#[from] crate::summarize::SummaryError),
}

impl OpError {
    /// Stable machine-readable code, shared by both transports so a client can branch on it.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownChannel => "unknown_channel",
            Self::UnknownMessage => "unknown_message",
            Self::EmptyQuery => "empty_query",
            Self::ChannelNotWritable => "channel_not_writable",
            Self::InvalidCursor => "invalid_cursor",
            Self::InvalidRange | Self::HoursWithSpan => "invalid_range",
            Self::InvalidHours => "invalid_hours",
            Self::CursorMismatch => "cursor_mismatch",
            Self::PartiallyPosted { .. } => "partially_posted",
            Self::NotReadInTime => "not_read_in_time",
            Self::KeyReused => "key_reused",
            Self::TestReadCacheOnly => "test_read_cache_only",
            Self::UnresolvedRef(_) => "unresolved_ref",
            Self::Chat(error) if matches!(error.cause(), ChatError::Refused(_)) => "refused",
            Self::Chat(error) if matches!(error.cause(), ChatError::CursorExpired(_)) => {
                "cursor_expired"
            }
            Self::Chat(_) => "chat_error",
            Self::Store(inner) => inner.code(),
            Self::Summarizer(inner) => inner.code(),
        }
    }
}

/// Resolve a caller-supplied channel id against the allowlist.
///
/// This is the single gate every channel-scoped operation goes through. A snowflake that is not
/// configured does not exist here, however many channels the bot is actually in.
/// The allowlist gate, with the alias overlay, for a route outside this module. `#605
/// server-side-search`.
///
/// # Errors
///
/// [`OpError::UnknownChannel`].
pub async fn allowed_channel(state: &AppState, channel_id: &str) -> Result<ChannelInfo, OpError> {
    allowed(state, channel_id).await
}

async fn allowed(state: &AppState, channel_id: &str) -> Result<ChannelInfo, OpError> {
    let mut channel = configured(state, channel_id)?;
    channel.alias = aliases(state).await.remove(channel.id.as_str());
    Ok(channel)
}

/// The allowlist gate WITHOUT the alias overlay.
///
/// Two callers, and both of them have a reason not to pay for a store read: [`watch`], which is
/// deliberately synchronous and throws the channel away, and the two alias operations themselves,
/// which are about to learn the alias from the write they are making. Everything that RENDERS a
/// channel name goes through [`allowed`] instead.
fn configured(state: &AppState, channel_id: &str) -> Result<ChannelInfo, OpError> {
    state.channel(channel_id).ok_or(OpError::UnknownChannel)
}

/// The channels this server is configured for, wearing the operator's own names. Read scope.
pub async fn channels(state: &AppState) -> Vec<ChannelInfo> {
    let aliases = aliases(state).await;
    state
        .all_channels()
        .into_iter()
        .map(|mut channel| {
            channel.alias = aliases.get(channel.id.as_str()).cloned();
            channel
        })
        .collect()
}

/// The configured channels the owner took off his list, wearing his own names, so Settings can
/// offer each one back under the name he knew it by. `#199 removable-config-channels`.
pub async fn hidden_channels(state: &AppState) -> Vec<ChannelInfo> {
    let hidden = state.hidden_configured_channels();
    if hidden.is_empty() {
        return hidden;
    }
    let aliases = aliases(state).await;
    hidden
        .into_iter()
        .map(|mut channel| {
            channel.alias = aliases.get(channel.id.as_str()).cloned();
            channel
        })
        .collect()
}

/// The configured channel a caller named, by id or by the name it was given.
///
/// A model asked about "lead team" passes "lead team", however clearly the tool description
/// said to pass an id — so an exact id wins, and failing that, a configured label or operator
/// alias matching case-insensitively (surrounding whitespace ignored) stands in for its id. This
/// only picks a channel from the allowlist; it never admits one. A name two channels share
/// names neither, so an ambiguous name resolves to nothing rather than to a guess. A leading `#`
/// is optional on either side: Slack writes `#team` for the channel called `team`
/// (`#371 channel-search-hash`).
///
/// With several services the model is told each channel as `team on Slack`
/// (`#355 provider-grouped-channels`), so that is accepted too, when no channel is called the whole
/// of it: the name before the last " on ", among the channels of the service named after it.
pub async fn channel_named(state: &AppState, name: &str) -> Option<ChannelId> {
    let name = name.trim();
    let channels = channels(state).await;
    if let Some(exact) = channels.iter().find(|c| c.id.as_str() == name) {
        return Some(exact.id.clone());
    }
    if name.is_empty() {
        return None;
    }
    let called = |channel: &ChannelInfo, name: &str| {
        let bare = |text: &str| text.trim().trim_start_matches('#').trim().to_lowercase();
        let same = |candidate: &str| bare(candidate) == bare(name);
        same(&channel.label) || channel.alias.as_deref().is_some_and(same)
    };
    let only =
        |mut found: Vec<&ChannelInfo>| (found.len() == 1).then(|| found.remove(0).id.clone());
    let named: Vec<&ChannelInfo> = channels.iter().filter(|c| called(c, name)).collect();
    if !named.is_empty() {
        return only(named);
    }
    let lower = name.to_lowercase();
    let (channel_name, service) = lower.rsplit_once(" on ")?;
    let services = state.providers.service_names();
    let keys = services.keys_named(service);
    only(
        channels
            .iter()
            .filter(|c| c.provider.as_deref().is_some_and(|key| keys.contains(&key)))
            .filter(|c| called(c, channel_name))
            .collect(),
    )
}

/// The operator's local channel names, by channel id. `#39 channel-alias`.
///
/// **A failure here is not a failure of the operation asking.** An alias is a decoration on a
/// channel, so a store that is not configured — the ordinary state of a deployment that has never
/// set `storage.path` — must not make reading a channel impossible; it degrades to the configured
/// label, which is exactly what the reader saw before there were aliases at all. A real backend
/// failure degrades the same way and says so in the log, because the alternative is that a
/// corrupt row takes the whole bridge down.
async fn aliases(state: &AppState) -> std::collections::BTreeMap<String, String> {
    match state.store.channel_aliases().await {
        Ok(found) => found
            .into_iter()
            .map(|a| (a.channel.as_str().to_owned(), a.alias))
            .collect(),
        // Expected whenever no store is configured. Not worth a line per request.
        Err(crate::store::StoreError::Unavailable(_)) => std::collections::BTreeMap::new(),
        Err(error) => {
            tracing::warn!(
                %error,
                "could not read channel aliases; falling back to the configured labels"
            );
            std::collections::BTreeMap::new()
        }
    }
}

/// Give one channel a local name. Write scope, and the OPERATOR's act alone.
///
/// Nothing about this reaches Discord: the channel keeps whatever name it has there, and no
/// caller outside this deployment can see the one set here. It is deliberately absent from the
/// MCP tool manifest — a model that could rename the channels it is also reporting on could
/// quietly make its own reports unrecognisable.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] outside the allowlist, so a snowflake nobody configured cannot be
/// used to grow the store one row at a time; [`OpError::Store`] when the text is unusable, when
/// no store is configured, or when the write fails.
pub async fn set_channel_alias(
    state: &AppState,
    channel_id: &str,
    alias: &str,
) -> Result<ChannelInfo, OpError> {
    let mut channel = configured(state, channel_id)?;
    let stored = state.store.set_channel_alias(&channel.id, alias).await?;
    channel.alias = Some(stored.alias);
    Ok(channel)
}

/// Drop one channel's local name, putting the configured label back. Write scope.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] outside the allowlist; [`OpError::Store`] when the channel had no
/// alias, when no store is configured, or when the write fails.
pub async fn clear_channel_alias(
    state: &AppState,
    channel_id: &str,
) -> Result<ChannelInfo, OpError> {
    let channel = configured(state, channel_id)?;
    state.store.clear_channel_alias(&channel.id).await?;
    Ok(channel)
}

/// Fill in the two spoken forms — [`Message::spoken_time`] and [`Message::spoken_content`] — for a
/// freshly fetched batch.
///
/// THE ONLY PLACE the zone conversion happens. It sits here rather than at the render sites
/// because there are four of those — [`crate::untrusted::render_for_model`] and three handlers in
/// [`crate::mcp::protocol`] — and both front doors already funnel through this module. Formatting
/// per render site would mean writing the conversion four times and having it drift three ways.
///
/// Preparing the BODY for speech joined it here for exactly that reason, one gap later: the browser
/// was building its own spoken text out of `content`, so the path that reads new messages aloud was
/// the one path with no preparation at all. Doing it here means every reader of a message — the
/// page, the model, the audio route — is offered the same prepared body, and no new one has to
/// remember to ask.
///
/// One clock reading for the whole batch, so two messages a millisecond apart are not described
/// relative to two different "now"s.
///
/// Everything downstream PRINTS these fields and must never compute them.
pub(crate) fn stamp(state: &AppState, messages: &mut [Message]) {
    // `#934 voice-page-reply-parent-arrow`. A reply this server posted, drawn as one wherever the
    // provider keeps no pointer of its own.
    state.reply_pointers.fill(messages);
    let now_ms = jiff::Timestamp::now().as_millisecond();
    let label_groups = state
        .label_groups
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let manual_labels = state
        .manual_labels
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for message in messages {
        // `#1825 vibe-talk-hashtag-labels`: derived from the text as it now stands, on
        // every serve, so an edit relabels at once and nothing is stored. Grouped
        // spellings show as their group's display (owner thread 167). `#2279`: the
        // labels added from the message menu merge in here, so a menu-added `#kvm` is
        // the typed one's label and a plain name rides beside it.
        let merged = crate::labels::merge(
            &label_groups,
            &message.content,
            manual_labels.of(message.channel_id.as_str(), message.id.as_str()),
        );
        message.labels = merged.labels;
        message.plain_labels = merged.plain;
        message.manual_labels = merged.manual;
        message.spoken_time = crate::clock::spoken(&message.timestamp, &state.config.timezone);
        message.spoken_content = prepared_body(state, &message.content, &message.mentions, now_ms);
        // `#408 copy-upstream-link`: the message's own address in its service, formed by its
        // provider from what it already holds. Overwritten rather than trusted, as the spoken
        // forms are: a copy an adapter or a cache supplied does not get to say where a reader's
        // copied link goes.
        message.upstream_url =
            state
                .chat
                .upstream_url(&message.channel_id, &message.id, message.thread.as_ref());
        // `#481 slack-app-deep-link`: beside it, its address in the service's own app.
        message.upstream_app_url =
            state
                .chat
                .upstream_app_url(&message.channel_id, &message.id, message.thread.as_ref());
    }
}

/// The spoken form of one body, or EMPTY when saying it and reading it are the same thing.
///
/// Most chat is a sentence with no markdown, no timestamp and no id in it, and for those the
/// rewrite is the identity. Sending the result anyway would put a second copy of every message in
/// every window, down the connection of a phone, to say nothing new. See
/// [`Message::spoken_content`] for why one empty value can mean both "unprepared" and "unchanged".
///
/// Visible to the crate because the live ingest route has to do the same thing to a message that
/// never passes through [`stamp`] — it arrives already formed, from an adapter, and goes straight
/// to the page. Two callers, one definition, for exactly the reason `stamp` gives.
///
/// This is also where [`crate::config::SpeakableConfig`] is honoured, and the only place it needs
/// to be. With the switch off the field stays empty, which every reader already handles — it is
/// the same value a message carries before anything has prepared it, and
/// [`Message::spoken_body`] answers both with the raw body. So one branch here turns the pass off
/// for the page, the digest, the model and the audio route at once, and no reader learns a second
/// way to be given nothing.
///
/// `mentions` names the people the body's mentions name ([`Message::mentions`]), and each is said
/// as the name. `#318 slack-mention-names`.
pub(crate) fn prepared_body(
    state: &AppState,
    content: &str,
    mentions: &[crate::model::MentionName],
    now_ms: i64,
) -> String {
    if !state.config.speakable.enabled {
        return String::new();
    }
    let named = crate::speakable::with_mention_names(content, mentions);
    let said = state.spoken_names.for_speech_configured(
        &named,
        now_ms,
        &state.config.timezone,
        &state.config.speakable.internal_link_hosts,
    );
    if said == content {
        String::new()
    } else {
        said
    }
}

/// Prepare one message arriving on the live path for its readers, as an adapter's event and a
/// provider's pushed stream record both are: whatever arrived in the server-owned fields is
/// overwritten, the spoken time and body are filled in, so a page relays it with no second round
/// trip, and its thread is coloured at `scope` (`#427 server-thread-hues`). `#452
/// slack-live-ingest`.
///
/// The rendered body and its heading are cleared: only this server's renderer writes HTML a page
/// inserts, and it does so on the way out to each page (`live::judge`).
///
/// Answers whether the store wouldn't answer the classification, which
/// the caller hands to the hub publish beside the message (`#3470`). That
/// bool is the whole of the recovery: the funnel holds a publish it would
/// otherwise drop, and a caller that throws the answer away gets the old
/// behaviour, where a definition answer vanished and an adapter was told
/// it had sent a duplicate.
pub(crate) async fn prepare_arrival(
    state: &AppState,
    scope: crate::auth::Scope,
    channel: &ChannelId,
    message: &mut Message,
) -> bool {
    prepare_arrival_with_thread_name(state, scope, channel, message, None).await
}

/// [`prepare_arrival`] where the provider also holds a name for the
/// message's thread, as Discord's Gateway does for every thread it syncs
/// (`#3470`). The name teaches the classification before surfacing runs,
/// so a forum reply classes from the name Discord holds rather than
/// staying unknown until a summary read fills the copy, and an owner's
/// reply in that thread still surfaces it.
pub(crate) async fn prepare_arrival_with_thread_name(
    state: &AppState,
    scope: crate::auth::Scope,
    channel: &ChannelId,
    message: &mut Message,
    thread_name: Option<&str>,
) -> bool {
    message.content_html = String::new();
    message.heading = None;
    // `#3453`: an adapter or a tail can't assert a system class. Scrubbing
    // here covers both arrivals in one place, and it's safe because a
    // message this server built carries none anyway. `thread.class` stays:
    // transcripts rely on a carried class, and changing that is its own
    // decision.
    message.system = None;
    if let Some(thread) = &mut message.thread {
        thread.system = None;
    }
    // `#3453`: the server records what the arrival proves, and stamps the
    // copy only when its thread has a system row. An adapter-pushed root
    // title that's never recorded leaves layout blind, since layout can't
    // derive one, while a store-known transcript class added to an ordinary
    // reply would change what the hub funnel drops. A system row vetoes a
    // carried trace class, though, and the stamp is what says so before the
    // funnel can drop a definition answer ahead of the cache — or go on
    // dropping an ordinary thread's messages after the owner joined it. A
    // root whose own text is the trace title still meets the funnel's title
    // check, since no stamp can rewrite its words; a later read restores the
    // thread, and that one message just doesn't arrive as an event.
    // A message this server posted itself surfaces nothing inbound — the
    // post path knows who asked for it, and this echo doesn't. A store
    // that can't answer doesn't lose the message, though not for the
    // reason this comment used to give (`#3470`): the hub doesn't take a
    // trace-classed reply at all, since the funnel drops it ahead of the
    // cache and both tails, and egress never sees it to fail closed over.
    // The caller carries the failure to the funnel instead, which holds
    // exactly the publish it would have dropped.
    let unclassed = match classification_for_message_inner(
        state,
        channel,
        message,
        Writes::Store,
        !state.live.is_self_posted(&message.id),
        false,
        thread_name,
    )
    .await
    {
        Ok(classification) => {
            if classification.has_system_row_for(message) {
                classification.stamp_message(message);
            }
            false
        }
        Err(error) => {
            tracing::warn!(%error, "a live arrival could not be classed; the funnel holds what it would drop");
            true
        }
    };
    // `#934 voice-page-reply-parent-arrow`. A reply this server posted, arriving as one.
    state.reply_pointers.fill(std::slice::from_mut(message));
    message.spoken_time = crate::clock::spoken(&message.timestamp, &state.config.timezone);
    message.spoken_content = prepared_body(
        state,
        &message.content,
        &message.mentions,
        jiff::Timestamp::now().as_millisecond(),
    );
    attach_message_hues(state, scope, channel, std::slice::from_mut(message)).await;
    unclassed
}

/// What a classification may write down (`#3470`).
///
/// A bool said this badly, because `false` carried two different callers.
/// A copy read such as layout, pins or labels doesn't write the store, and
/// the test credential mustn't write anything at all, memory included.
/// Treating both alike meant a surfacing only layout derived wasn't noted
/// anywhere, so the thread hid whole again once the owner's reply left the
/// copy. The distinction lives here rather than in
/// [`crate::classification::Classification`], whose methods only ever ask
/// whether the store may be written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Writes {
    /// A recording read or a producer: the store takes what the view
    /// proves, and a surfacing is noted in this process beside it.
    Store,
    /// A surface that doesn't record, such as a copy read or naming. The
    /// store isn't touched, but a surfacing is still noted in this
    /// process, because the reply that proved it may not stand in the
    /// copy on the next read. That note isn't just a delay, since
    /// [`surface_held_owner_replies`] records an in-process surfacing when
    /// a later caller may write the store.
    Memory,
    /// The test credential, whose reads write nothing at all. Its answer
    /// still stands in the view it was given, so it reads what an ordinary
    /// caller would without leaving anything behind.
    Nothing,
}

impl Writes {
    /// What `caller` may write on a surface that records what it proves.
    pub(crate) fn for_caller(caller: crate::auth::Scope) -> Self {
        if caller == crate::auth::Scope::TestRead {
            Self::Nothing
        } else {
            Self::Store
        }
    }

    /// What `caller` may write on a surface that doesn't record. A caller
    /// the surface knows keeps the test credential's defence in the code
    /// itself, rather than resting on which routes happen to admit it.
    pub(crate) fn in_memory_for(caller: crate::auth::Scope) -> Self {
        if caller == crate::auth::Scope::TestRead {
            Self::Nothing
        } else {
            Self::Memory
        }
    }

    /// Whether the store may be written, which is all the classification
    /// itself asks.
    pub(crate) fn store(self) -> bool {
        self == Self::Store
    }

    /// Whether a surfacing may be noted in this process.
    pub(crate) fn notes(self) -> bool {
        self != Self::Nothing
    }
}

/// One channel's classification, resolved whole (`#3470`): the store's rows,
/// the copy's title candidates judged through the typed entry points, the
/// transcript classes its whole rows carry, and surfacing re-derived from
/// the held replies of every system thread that leaves standing.
///
/// This is the one resolver every raw surface asks, including the ones
/// holding no rows at all. Without it channel layout counted a title-only
/// root the timeline hid, a Main page couldn't surface a thread whose
/// owner reply it doesn't carry, and without a store neither ever
/// happened, since nothing remembered a decision between reads. An
/// unavailable store isn't an error here: the view starts empty, the copy
/// classes what it proves, and an owner's held reply
/// surfaces its thread, noted in this process unless the caller is the
/// test credential. A configured store that
/// can't answer still propagates, because failing open would show
/// infrastructure as ordinary work exactly when something's wrong.
///
/// The copy answers one snapshot (`#3470` cold review): whole title
/// candidates from its trigram index, the provider-held names it now keeps
/// beside their roots, the transcript classes its classed rows carry, and
/// the joins its records and those rows name. A forum name therefore
/// reaches layout, pins, dismissal and egress without a store, and a
/// threadless candidate root promotes straight into the thread a held
/// reply put it in. A trace reaches them the same way, which it didn't
/// while nothing indexed its class: whichever surface the owner opened
/// first decided what they saw, since the counts beside a read that met a
/// trace row had already been made without it.
///
/// # Errors
///
/// The store's own error, when a configured store can't answer.
pub(crate) async fn resolved_classification(
    state: &AppState,
    channel: &ChannelId,
    writes: Writes,
) -> Result<crate::classification::Classification, OpError> {
    let mut classification = classification_base(state, channel, writes).await?;
    surface_all_held(state, channel, &mut classification, writes).await?;
    Ok(classification)
}

/// [`resolved_classification`] for a search of the copy itself (`#3468`):
/// the same view, except that copy evidence nobody could read refuses
/// this channel instead of standing in as empty evidence.
///
/// The two errors aren't one error. A configured store that can't answer
/// fails the search whole, as loading does everywhere, while the copy's
/// refusal is this channel's scope and the other channels can still
/// answer. Surfacing stays quiet all the same, because `thread_facts`
/// answering nothing only leaves a thread the owner joined hidden until
/// a later search, which is the safe direction; empty evidence would
/// have shown infrastructure as ordinary work.
///
/// # Errors
///
/// The outer error is the store's own. The inner one is the checked
/// evidence read's refusal, in a search scope's own words.
pub(crate) async fn resolved_classification_for_search(
    state: &AppState,
    channel: &ChannelId,
    writes: Writes,
) -> Result<
    Result<crate::classification::Classification, crate::cache::search::SearchRefusal>,
    OpError,
> {
    let (mut classification, refusal) =
        classification_base_under(state, channel, writes, CopyEvidencePolicy::Refusing).await?;
    if let Some(refusal) = refusal {
        return Ok(Err(refusal));
    }
    surface_all_held(state, channel, &mut classification, writes).await?;
    Ok(Ok(classification))
}

/// How [`classification_base_under`] treats a copy it can't read.
#[derive(Clone, Copy)]
enum CopyEvidencePolicy {
    /// A surface holding rows of its own: the store and those rows decide
    /// where the copy can't answer.
    Quiet,
    /// Search, which is about to hand out the copy's own rows: evidence
    /// nobody read refuses the channel rather than classing from nothing.
    Refusing,
}

/// [`resolved_classification`] before surfacing, for a caller that has rows
/// of its own to teach the view first.
async fn classification_base(
    state: &AppState,
    channel: &ChannelId,
    writes: Writes,
) -> Result<crate::classification::Classification, OpError> {
    Ok(
        classification_base_under(state, channel, writes, CopyEvidencePolicy::Quiet)
            .await?
            .0,
    )
}

/// [`classification_base`] under `policy`, with the copy's refusal beside
/// the view where the refusing policy met one. A refused view holds the
/// store alone and isn't one its caller may use; it travels only so the
/// quiet policy, which never refuses, needs no arm for a case it can't
/// produce.
async fn classification_base_under(
    state: &AppState,
    channel: &ChannelId,
    writes: Writes,
    policy: CopyEvidencePolicy,
) -> Result<
    (
        crate::classification::Classification,
        Option<crate::cache::search::SearchRefusal>,
    ),
    OpError,
> {
    let mut classification =
        crate::classification::Classification::load(&*state.store, channel).await?;
    let known = classification.known_thread_ids();
    let evidence = match policy {
        CopyEvidencePolicy::Quiet => {
            state
                .message_cache
                .classification_evidence(channel, &known)
                .await
        }
        CopyEvidencePolicy::Refusing => {
            match state
                .message_cache
                .try_classification_evidence(channel, &known)
                .await
            {
                Ok(evidence) => evidence,
                Err(refusal) => return Ok((classification, Some(refusal))),
            }
        }
    };
    // The shared sequence teaches the evidence, in the one order the
    // classification states (`#3468`): that order is load-bearing, since
    // system evidence has to land before the carried transcript classes
    // for the veto to refuse them, so this resolver and the cache-only CLI
    // don't each keep a copy that could drift. Surfacing still runs after
    // this whole base, in the caller, so a thread that holds both classes
    // comes back ordinary once the owner joins it.
    let held_names: Vec<(crate::threads::ThreadSummary, Option<MessageId>)> = evidence
        .held_names
        .iter()
        .map(|held| (held.summary.clone(), held.root_id.clone()))
        .collect();
    let transcripts: Vec<(String, crate::transcripts::ThreadClass)> = evidence
        .transcripts
        .iter()
        .map(|carried| (carried.thread_id.clone(), carried.class.clone()))
        .collect();
    classification
        .observe_copy_evidence(
            &*state.store,
            &crate::classification::CopyEvidence {
                candidates: &evidence.candidates,
                held_names: &held_names,
                transcripts: &transcripts,
                joins: &evidence.joins,
            },
            writes.store(),
        )
        .await?;
    Ok((classification, None))
}

/// Surface every system thread in `classification` whose held replies show
/// the owner joining. One indexed facts read, and nothing at all for a
/// channel with no infrastructure.
async fn surface_all_held(
    state: &AppState,
    channel: &ChannelId,
    classification: &mut crate::classification::Classification,
    writes: Writes,
) -> Result<(), OpError> {
    let threads: Vec<String> = classification.system_thread_ids().into_iter().collect();
    surface_held_owner_replies(state, channel, classification, &threads, writes).await?;
    Ok(())
}

/// One channel's classification for a page this server is about to serve
/// (`#3453 vibe-talk-system-messages`): load it once, teach it what the page
/// proves, and surface a system thread the page shows the owner replying
/// in. The caller stamps and excludes afterwards, so the read that first
/// meets the owner's reply answers with it rather than the read after.
/// The held replies get their say too ([`resolved_classification`]), since
/// a Main page holds roots and can't meet the owner's reply itself; one
/// this server's copy doesn't hold at all still can't surface anything
/// until some read reaches that stretch.
///
/// [`Writes::Nothing`] is the test credential, whose reads write nothing;
/// the decision still stands in this view, which is why the classification
/// travels back to the caller for its counts instead of being reloaded.
/// [`Writes::Memory`] is a surface that doesn't record, such as naming,
/// and it still notes a surfacing in this process. A store error
/// propagates, because failing open would show infrastructure as ordinary
/// unread work exactly when something's already wrong.
///
/// The internal reads don't come through here. [`timeline`], [`messages`] and
/// [`page`] stay unfiltered on purpose, since their callers own different
/// gates — catchup's isn't the caller's to undo, while recap and the agent
/// tools honour a flag (`#3468`) — and each needs the raw rows and cursors
/// before it decides; the raw
/// timeline route reads through [`timeline_classed`], which resolves this
/// same view before the copy counts anything and teaches it the page after.
/// A behind read's live events ask [`classification_for_request_page`]
/// instead, which knows whether the page is a thread detail, and they
/// stamp with [`crate::classification::Classification::stamp_page_for_hub`],
/// since adding a transcript class to a reply would change what the hub
/// funnel drops.
pub(crate) async fn classification_for_page(
    state: &AppState,
    channel: &ChannelId,
    page: &crate::threads::TimelinePage,
    writes: Writes,
) -> Result<crate::classification::Classification, OpError> {
    let mut classification = classification_base(state, channel, writes).await?;
    teach_page(state, channel, &mut classification, page, writes).await?;
    Ok(classification)
}

/// [`classification_for_page`] for a page whose request is known
/// (`#3470`), unstamped.
///
/// A thread detail needs the record's root id where bridge replies carry
/// none, and it may reach neither the root nor the owner's reply, so it
/// can't class as a channel page does. The timeline always dispatched on
/// the request; the relist and the behind page didn't, which is how a
/// trace-classed reply in a thread-detail page reached the funnel
/// unstamped even with the store healthy. Unstamped because a hub page
/// mustn't gain transcript classes, which is why these callers can't use
/// [`classify_thread_page`] as it stands.
///
/// # Errors
///
/// As [`classification_for_page`].
pub(crate) async fn classification_for_request_page(
    state: &AppState,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
    page: &crate::threads::TimelinePage,
    writes: Writes,
) -> Result<crate::classification::Classification, OpError> {
    let mut classification = classification_base(state, channel, writes).await?;
    teach_request_page(state, channel, &mut classification, request, page, writes).await?;
    Ok(classification)
}

/// Teach a classification what `page` proves, as the view `request` asked
/// for needs it taught: a thread detail from its held root as well, and
/// every other page from the roots the hub alone holds beside its own
/// rows.
async fn teach_request_page(
    state: &AppState,
    channel: &ChannelId,
    classification: &mut crate::classification::Classification,
    request: &crate::threads::TimelineRequest,
    page: &crate::threads::TimelinePage,
    writes: Writes,
) -> Result<(), OpError> {
    match (&request.thread_id, request.view) {
        (Some(thread_id), crate::threads::TimelineView::Thread) => {
            teach_thread_page(state, channel, classification, page, thread_id, writes).await
        }
        _ => teach_page(state, channel, classification, page, writes).await,
    }
}

/// Teach a classification what `page` proves, then surface what the page
/// and the held replies show the owner joining: the second half of
/// [`classification_for_page`], for a caller that resolved the view before
/// it read (`#3470`). The held replies are asked again even where the
/// resolved view already asked them, because the page may class a thread
/// the copy's evidence couldn't — a provider summary's held name the copy
/// hasn't seen yet, say —
/// and an owner's reply may have landed while the read ran.
async fn teach_page(
    state: &AppState,
    channel: &ChannelId,
    classification: &mut crate::classification::Classification,
    page: &crate::threads::TimelinePage,
    writes: Writes,
) -> Result<(), OpError> {
    // The roots only the hub holds, before the page itself (`#3470`). A
    // root published a moment ago may not have reached the copy, and a
    // relist, a behind page or a Flat read whose reply names that root
    // classed the reply as nothing and handed the funnel a trace class to
    // drop. Hub only, deliberately: the copy's title candidates and held
    // names in `classification_base` already cover a root the copy holds
    // whole, and a page's replies name dozens of ordinary threads whose
    // roots nobody should pay a cache query each for. Summary roots count
    // as in hand, so a remembered root can't win over the copy this page
    // read just now. The text is what's taught, never a hub stamp, which
    // is what keeps an ordinary read following the copy's evidence when a
    // forum thread is renamed.
    let mut evidence = page.messages.clone();
    evidence.extend(
        page.threads
            .iter()
            .chain(page.thread.iter())
            .chain(page.counted_threads.iter().flatten())
            .filter_map(|summary| summary.root.clone()),
    );
    observe_held_roots(
        state,
        channel,
        classification,
        &evidence,
        None,
        writes,
        true,
    )
    .await?;
    // What the provider counted from, before its own rows (`#3470` cold
    // review): a sole forum thread past the limit carries its held name
    // there, and a remembered Slack root shouldn't win over the copy the
    // page read just now.
    if let Some(counted) = &page.counted_threads {
        classification
            .observe_summaries(&*state.store, counted, writes.store())
            .await?;
    }
    observe_page_whole(state, classification, page, writes).await?;
    surface_owner_replies(state, channel, classification, &page.messages, writes).await?;
    surface_all_held(state, channel, classification, writes).await?;
    Ok(())
}

/// Teach a page without the rows nobody proved whole (`#3470` cold
/// review). A push snippet that happens to equal the fixed title shouldn't
/// class a conversation, and the candidates already skip partial rows for
/// that reason; teaching them here was what made a first sight hide a row
/// its counts still carried. The row stands as ordinary until a read
/// proves it, in every surface rather than right in one.
async fn observe_page_whole(
    state: &AppState,
    classification: &mut crate::classification::Classification,
    page: &crate::threads::TimelinePage,
    writes: Writes,
) -> Result<(), OpError> {
    if page.partial.is_empty() {
        classification
            .observe_page(&*state.store, page, writes.store())
            .await?;
        return Ok(());
    }
    let mut whole = page.clone();
    whole
        .messages
        .retain(|message| !page.partial.contains(&message.id));
    classification
        .observe_page(&*state.store, &whole, writes.store())
        .await?;
    Ok(())
}

/// [`classification_for_page`] for a bare list of messages: the same load, observation,
/// surfacing and stamp, for the routes that serve no summaries.
///
/// Noise is marked again from the taught view, because its callers —
/// `/messages`, `/page`, and the agent tools since `#3468` — read a window whose
/// noise was judged from the store before anyone classed it (`#3470`). A
/// placeholder in a thread this very answer surfaced therefore went out
/// without its flag, and only the second read got it right. The stamp
/// comes first, since a stale system stamp on the copy would otherwise
/// keep the noise judge from seeing an ordinary thread at all, while
/// [`noise_for`]'s own system sets keep genuine infrastructure out of
/// noise whatever the stamp says.
pub(crate) async fn classify_messages(
    state: &AppState,
    channel: &ChannelId,
    messages: &mut [Message],
    writes: Writes,
) -> Result<crate::classification::Classification, OpError> {
    let classification = classification_for_messages(state, channel, messages, writes).await?;
    classification.stamp_messages(messages);
    noise_for(state, channel, &classification)
        .await
        .mark(messages);
    Ok(classification)
}

/// [`classify_messages`] without the stamp, for a caller holding messages it
/// mustn't rewrite: read state, which only asks where they stand.
pub(crate) async fn classification_for_messages(
    state: &AppState,
    channel: &ChannelId,
    messages: &[Message],
    writes: Writes,
) -> Result<crate::classification::Classification, OpError> {
    let mut classification = classification_base(state, channel, writes).await?;
    teach_messages(state, channel, &mut classification, messages, writes).await?;
    Ok(classification)
}

/// Teach a classification what `messages` prove, then surface what they and
/// the held replies show the owner joining: the second half of
/// [`classification_for_messages`], for a caller carrying one view through
/// several reads (`#3468`).
///
/// A count and a recap read batch by batch and decide after each one
/// whether their ceiling is spent, so each batch has to teach the same
/// classification the next decision reads. Reloading per batch wouldn't
/// just cost more: without a store a fresh view forgets a title only an
/// earlier batch proved, and the walk would judge its first pages by a
/// view its last page never held. Surfacing here covers this batch and the
/// copy's held replies; a walk whose owner reply arrived in an earlier
/// batch than the root that classed its thread asks
/// [`surface_owner_replies`] over everything it has seen as well, because
/// no held reply can re-derive that where the copy doesn't hold it.
async fn teach_messages(
    state: &AppState,
    channel: &ChannelId,
    classification: &mut crate::classification::Classification,
    messages: &[Message],
    writes: Writes,
) -> Result<(), OpError> {
    // The roots only the hub holds, as a page teaches them (`#3470`): a
    // window or a page step whose reply names a root published a moment
    // ago shouldn't serve that reply as ordinary, and asking the hub in
    // one batch costs no cache read.
    observe_held_roots(state, channel, classification, messages, None, writes, true).await?;
    classification
        .observe_messages(&*state.store, messages, writes.store())
        .await?;
    surface_owner_replies(state, channel, classification, messages, writes).await?;
    surface_all_held(state, channel, classification, writes).await?;
    Ok(())
}

/// [`classify_messages`] for a surface whose window may not reach the root
/// (`#3453`): around a reply, a thread's layout below its root, one message
/// looked up by id. The copy is asked for the roots the messages name but
/// don't carry, and for the held replies of anything that classes as
/// system, so a title-only reply doesn't leak and a thread the owner joined
/// below the window isn't hidden by the surface that couldn't see them.
///
/// `extra` is a root the caller knows from somewhere else — a thread
/// record's, where bridge replies may carry no root id of their own.
///
/// The cache half isn't what every read does, on purpose. A page's replies
/// name dozens of ordinary threads, and looking each root up would cost a
/// cache read per page for threads whose roots the page's own summaries
/// already carry or nobody needs classed; every read asks the hub, which
/// answers the whole list under one lock.
///
/// # Errors
///
/// As [`classify_messages`].
pub(crate) async fn classify_messages_with_held_roots(
    state: &AppState,
    channel: &ChannelId,
    messages: &mut [Message],
    extra: Option<(&str, &MessageId)>,
    writes: Writes,
) -> Result<crate::classification::Classification, OpError> {
    let mut classification = classification_base(state, channel, writes).await?;
    teach_messages_with_held_roots(state, channel, &mut classification, messages, extra, writes)
        .await?;
    classification.stamp_messages(messages);
    Ok(classification)
}

/// [`classify_messages_with_held_roots`] for copies the live hub itself
/// holds (`#3470`): a replay tail, whose stamps this server put there.
///
/// The stamps teach the view in memory, after the text and before
/// surfacing, so a forum thread whose cache offer is still queued doesn't
/// leak to a hidden subscriber and an owner's reply in the same tail still
/// brings the whole exchange back. An ordinary read asks the function
/// above instead and goes on following the copy's evidence, which is what
/// makes a rename work there.
///
/// # Errors
///
/// As [`classify_messages_with_held_roots`].
pub(crate) async fn classify_hub_messages_with_held_roots(
    state: &AppState,
    channel: &ChannelId,
    messages: &mut [Message],
    writes: Writes,
) -> Result<crate::classification::Classification, OpError> {
    let mut classification = classification_base(state, channel, writes).await?;
    let copies = messages.to_vec();
    teach_messages_inner(
        state,
        channel,
        &mut classification,
        messages,
        None,
        writes,
        Some(&copies),
    )
    .await?;
    classification.stamp_messages(messages);
    Ok(classification)
}

/// The second half of [`classify_messages_with_held_roots`], without the
/// stamp, for a caller that resolved the view before it read (`#3470`):
/// the held roots first, then the messages, then surfacing from both.
async fn teach_messages_with_held_roots(
    state: &AppState,
    channel: &ChannelId,
    classification: &mut crate::classification::Classification,
    messages: &[Message],
    extra: Option<(&str, &MessageId)>,
    writes: Writes,
) -> Result<(), OpError> {
    teach_messages_inner(
        state,
        channel,
        classification,
        messages,
        extra,
        writes,
        None,
    )
    .await
}

/// [`teach_messages_with_held_roots`] where `hub_copies` are copies the hub
/// holds, whose text and stamps a live decision may trust (`#3470`).
/// `None` is every ordinary read, and the distinction is load-bearing
/// rather than a flag for convenience: only a hub copy can carry this
/// server's own stamp, so only these copies may teach one.
async fn teach_messages_inner(
    state: &AppState,
    channel: &ChannelId,
    classification: &mut crate::classification::Classification,
    messages: &[Message],
    extra: Option<(&str, &MessageId)>,
    writes: Writes,
    hub_copies: Option<&[Message]>,
) -> Result<(), OpError> {
    let roots = observe_held_roots(
        state,
        channel,
        classification,
        messages,
        extra,
        writes,
        false,
    )
    .await?;
    classification
        .observe_messages(&*state.store, messages, writes.store())
        .await?;
    if let Some(copies) = hub_copies {
        // Text first and stamps after, then surfacing over all of it. A
        // stamp taught before the text could be recorded by a later
        // recording sighting in this same view, and one taught after
        // surfacing would hide a thread the owner's own reply had just
        // joined. The held roots ride along because a root the copy
        // couldn't answer for came from the hub, where a root the copy
        // held carries no stamp at all.
        if !copies.is_empty() {
            classification
                .observe_messages(&*state.store, copies, writes.store())
                .await?;
        }
        observe_hub_stamps(state, classification, &roots).await?;
        observe_hub_stamps(state, classification, copies).await?;
    }
    surface_owner_replies(state, channel, classification, messages, writes).await?;
    if let Some(copies) = hub_copies {
        // An owner's reply only the hub holds counts too. Without it the
        // drain would hide an exchange the owner had joined during the
        // outage, on the strength of a stamp from before they replied.
        surface_owner_replies(state, channel, classification, copies, writes).await?;
    }
    let mut threads: Vec<String> = messages
        .iter()
        .chain(hub_copies.into_iter().flatten())
        .filter_map(|message| message.thread.as_ref().map(|thread| thread.id.clone()))
        .collect();
    if let Some((thread, _)) = extra {
        threads.push(thread.to_owned());
    }
    threads.sort();
    threads.dedup();
    surface_held_owner_replies(state, channel, classification, &threads, writes).await?;
    Ok(())
}

/// Teach a classification the stamps on copies the hub holds, in memory
/// (`#3470`). See
/// [`crate::classification::Classification::observe_hub_stamp`] for which
/// decisions may ask this and what a rename costs them.
async fn observe_hub_stamps(
    state: &AppState,
    classification: &mut crate::classification::Classification,
    copies: &[Message],
) -> Result<(), OpError> {
    for copy in copies {
        classification
            .observe_hub_stamp(&*state.store, copy)
            .await?;
    }
    Ok(())
}

/// Teach a classification what the hub holds of `thread`, stamps included,
/// then let surfacing have its say (`#3470`).
///
/// What the older and labels events ask, since neither carries a row of
/// its own to teach anything with. A walk in a thread only the hub knows
/// used to name that thread and its cursor to a hidden subscriber, and a
/// labels event resolved the channel whole without ever looking in the
/// hub. The copies are the tail's, created memory's and the held
/// window's, with the root a reply names beside them, so this costs no
/// cache read beyond the held replies surfacing already asks for.
///
/// # Errors
///
/// The store's own error, when a configured store can't answer.
pub(crate) async fn teach_hub_thread(
    state: &AppState,
    channel: &ChannelId,
    classification: &mut crate::classification::Classification,
    thread: &str,
    writes: Writes,
) -> Result<(), OpError> {
    let copies = state.live.known_thread(channel, thread);
    if copies.is_empty() {
        return Ok(());
    }
    classification
        .observe_messages(&*state.store, &copies, writes.store())
        .await?;
    observe_hub_stamps(state, classification, &copies).await?;
    surface_owner_replies(state, channel, classification, &copies, writes).await?;
    surface_held_owner_replies(state, channel, classification, &[thread.to_owned()], writes)
        .await?;
    Ok(())
}

/// [`classification_for_page`] for one thread's detail (`#3453`), where the page may
/// reach neither the root nor the owner's reply.
///
/// A small limit over a long thread holds bare replies and no summary, and
/// bare replies prove nothing: without the held root a title-only thread
/// nobody has recorded yet serves its traffic as ordinary, cursor and all.
/// The thread record names the root where bridge replies don't. Held
/// replies are then checked for the owner, since hiding the thread whole
/// leaves no cursor to walk back to a reply outside the page. What the hub
/// holds of the thread teaches it too (`#3470`), since the request names
/// one thread and asking costs no cache read: that's the root a bridge
/// reply naming none needs, and an owner's reply downtime kept out of the
/// copy. The text alone, never a hub stamp, because this is an ordinary
/// read and a rename has to keep working through the copy's evidence.
///
/// # Errors
///
/// As [`classification_for_page`].
pub(crate) async fn classify_thread_page(
    state: &AppState,
    channel: &ChannelId,
    page: &mut crate::threads::TimelinePage,
    thread_id: &str,
    writes: Writes,
) -> Result<crate::classification::Classification, OpError> {
    let mut classification = classification_base(state, channel, writes).await?;
    teach_thread_page(state, channel, &mut classification, page, thread_id, writes).await?;
    classification.stamp_page(page);
    Ok(classification)
}

/// The second half of [`classify_thread_page`], without the stamp, for a
/// caller that resolved the view before it read (`#3470`).
async fn teach_thread_page(
    state: &AppState,
    channel: &ChannelId,
    classification: &mut crate::classification::Classification,
    page: &crate::threads::TimelinePage,
    thread_id: &str,
    writes: Writes,
) -> Result<(), OpError> {
    let held_record = state.message_cache.thread_record(channel, thread_id).await;
    let extra = held_record
        .as_ref()
        .and_then(|held| held.root_id.as_ref())
        .map(|root| (thread_id, root));
    observe_held_roots(
        state,
        channel,
        classification,
        &page.messages,
        extra,
        writes,
        false,
    )
    .await?;
    // Apart from the page's own rows, whose fresh copies win over anything
    // the hub remembers of the same message.
    let in_hand: std::collections::HashSet<&str> = page
        .messages
        .iter()
        .map(|message| message.id.as_str())
        .chain(
            page.threads
                .iter()
                .chain(page.thread.iter())
                .chain(page.counted_threads.iter().flatten())
                .filter_map(|summary| summary.root.as_ref().map(|root| root.id.as_str())),
        )
        .collect();
    let hub_copies: Vec<Message> = state
        .live
        .known_thread(channel, thread_id)
        .into_iter()
        .filter(|copy| !in_hand.contains(copy.id.as_str()))
        .collect();
    if !hub_copies.is_empty() {
        classification
            .observe_messages(&*state.store, &hub_copies, writes.store())
            .await?;
    }
    if let Some(counted) = &page.counted_threads {
        classification
            .observe_summaries(&*state.store, counted, writes.store())
            .await?;
    }
    observe_page_whole(state, classification, page, writes).await?;
    surface_owner_replies(state, channel, classification, &page.messages, writes).await?;
    surface_owner_replies(state, channel, classification, &hub_copies, writes).await?;
    surface_held_owner_replies(
        state,
        channel,
        classification,
        &[thread_id.to_owned()],
        writes,
    )
    .await?;
    Ok(())
}

/// Teach `classification` what the held roots of `messages` prove, and
/// answer the roots it taught.
///
/// One indexed lookup per distinct thread whose root isn't in hand and
/// which has no system row yet, under the cache's serving gates: a push
/// snippet shouldn't class a thread from text nobody proved whole, and a
/// blocked scope's root stays unread. A root only counts when its own
/// membership names the requesting thread and says it's the root, since a
/// reply's `root_message_id` is a provider's or a bridge's claim. Absence
/// proves nothing — there's no coverage claim on a point lookup — so a
/// root the copy doesn't hold leaves the thread as the store knows it.
///
/// `hub_only` skips the copy altogether (`#3470`), for a whole page: its
/// replies name dozens of ordinary threads, the resolved base already
/// covers a root the copy holds whole through its candidates and held
/// names, and what a page was missing is exactly the root published a
/// moment ago. The roots come back for a live caller, which may trust a
/// stamp on one the hub supplied; a root the copy held carries none.
async fn observe_held_roots(
    state: &AppState,
    channel: &ChannelId,
    classification: &mut crate::classification::Classification,
    messages: &[Message],
    extra: Option<(&str, &MessageId)>,
    writes: Writes,
    hub_only: bool,
) -> Result<Vec<Message>, OpError> {
    let in_hand: std::collections::HashSet<&str> =
        messages.iter().map(|message| message.id.as_str()).collect();
    let mut wanted: Vec<(String, MessageId)> = Vec::new();
    // Every join in hand, whether or not its root needs fetching: a
    // rootless system row shouldn't stay rootless when the reply naming
    // its root stands right there.
    let mut joins: Vec<(String, MessageId)> = Vec::new();
    let mut ask = |thread: &str, root: &MessageId| {
        if !joins.iter().any(|(held, _)| held == thread) {
            joins.push((thread.to_owned(), root.clone()));
        }
        if !in_hand.contains(root.as_str())
            && !classification.has_system_row(thread)
            && !wanted.iter().any(|(held, _)| held == thread)
        {
            wanted.push((thread.to_owned(), root.clone()));
        }
    };
    for message in messages {
        if let Some(thread) = &message.thread {
            if !thread.is_root {
                if let Some(root) = &thread.root_message_id {
                    ask(&thread.id, root);
                }
            }
        }
    }
    if let Some((thread, root)) = extra {
        ask(thread, root);
    }
    if wanted.is_empty() {
        classification
            .observe_thread_roots(&*state.store, &joins, writes.store())
            .await?;
        return Ok(Vec::new());
    }
    let mut held = if hub_only {
        std::collections::HashMap::new()
    } else {
        let ids: Vec<String> = wanted
            .iter()
            .map(|(_, root)| root.as_str().to_owned())
            .collect();
        state.message_cache.held_messages(channel, None, &ids).await
    };
    // A root published a moment ago may not have reached the copy yet, and
    // the hub still knows the copy it published (`#3470`, live egress).
    // Asked for in one batch, since a page may name dozens of them and one
    // at a time cloned the held window on every miss.
    let missing: Vec<MessageId> = wanted
        .iter()
        .map(|(_, root)| root.clone())
        .filter(|root| !held.contains_key(root.as_str()))
        .collect();
    for (root, message) in state.live.known_copies(channel, &missing) {
        held.insert(root.as_str().to_owned(), message);
    }
    let roots: Vec<Message> = wanted
        .iter()
        .filter_map(|(thread, root)| {
            let root = held.get(root.as_str())?;
            // A threadless root counts too (`#3470` cold review): Discord
            // gives a top-level message no thread until one exists, and
            // throwing it away here was what left its replies ordinary.
            // The reply or record that named it joins it to the thread
            // when the messages are observed; a root whose membership
            // names a different thread, or says it isn't a root, still
            // proves nothing.
            root.thread
                .as_ref()
                .is_none_or(|membership| membership.id == *thread && membership.is_root)
                .then(|| root.clone())
        })
        .collect();
    // A root whose membership names another thread refuses its join with
    // its text; everything else joins, held root or not, so a root read
    // later in this view finds its thread.
    joins.retain(|(thread, root)| {
        held.get(root.as_str()).is_none_or(|root| {
            root.thread
                .as_ref()
                .is_none_or(|membership| membership.id == *thread && membership.is_root)
        })
    });
    classification
        .observe_thread_roots(&*state.store, &joins, writes.store())
        .await?;
    classification
        .observe_messages(&*state.store, &roots, writes.store())
        .await?;
    classification
        .observe_thread_roots(&*state.store, &joins, writes.store())
        .await?;
    Ok(roots)
}

/// Surface the system threads among `threads` whose held replies show the
/// owner joining, and answer the ones surfaced (`#3453`).
///
/// One indexed `thread_facts` read, and only threads that stand as system
/// are asked about, which is what keeps a thread detail from paying for a
/// whole thread on every open. The strict inbound test decides, as
/// everywhere, and the recorded root doesn't count even where the copy
/// holds it as a reply.
///
/// What it can't do is the downtime case in full. If the server was down
/// while the owner replied and a page of agent traffic followed, the copy
/// may never have read that stretch, and no held reply exists to find;
/// closing that means reading the thread upstream until the reply turns up
/// or the thread ends, which is real plumbing with a budget question
/// attached. A held reply since deleted upstream can also surface a thread
/// before a relist catches up, though a cached reply standing in the page
/// already carries that risk.
///
/// # Errors
///
/// The store's own error, when a configured store refuses the surfacing.
pub(crate) async fn surface_held_owner_replies(
    state: &AppState,
    channel: &ChannelId,
    classification: &mut crate::classification::Classification,
    threads: &[String],
    writes: Writes,
) -> Result<Vec<String>, OpError> {
    // A landed page or voice post surfaced its thread in this process
    // (`#3470`), and no held reply can re-derive that, since the copy went
    // out as the bot. Applying it here covers every classifier, including
    // the ones that only ask about their own window's threads.
    for (thread, at_ms) in state.live.surfaced_in_process(channel) {
        let was_system = classification.is_system(&thread);
        classification.surface_in_memory(&thread, at_ms);
        // A recording read makes it stick (`#3470` cold review): a joined
        // note for a thread only this read could class shouldn't stay a
        // process fact where a store stands ready to hold it. The same
        // goes for a surfacing a copy read derived, which is why noting
        // one in memory isn't merely putting the write off.
        if was_system && writes.store() {
            classification
                .surface_thread(&*state.store, &thread, true)
                .await?;
        }
    }
    let system: Vec<String> = threads
        .iter()
        .filter(|thread| classification.is_system(thread))
        .cloned()
        .collect();
    if system.is_empty() {
        return Ok(Vec::new());
    }
    let Some(facts) = state.message_cache.thread_facts(channel, &system).await else {
        return Ok(Vec::new());
    };
    // Surfacing is once-only, like a decision: a settings read that failed
    // mustn't stand in a default for it.
    let Some(choice) = state.own_read.read_choice(&*state.store).await else {
        return Ok(Vec::new());
    };
    let Some(accounts) = crate::own_read::accounts_for_surfacing(state, channel) else {
        return Ok(Vec::new());
    };
    // The shared loop judges the held replies (`#3468`); this process's
    // own-post notes are the one input only the running server has, so
    // they travel in as the predicate.
    let held: Vec<(String, Vec<(MessageId, String)>)> = facts
        .into_iter()
        .map(|fact| {
            (
                fact.thread_id,
                fact.replies
                    .into_iter()
                    .map(|reply| (reply.id, reply.author_id.as_str().to_owned()))
                    .collect(),
            )
        })
        .collect();
    let surfaced = classification
        .surface_held_replies(
            &*state.store,
            &held,
            &choice,
            &accounts,
            &|id| state.live.is_self_posted(id),
            writes.store(),
        )
        .await?;
    note_inbound_surfacing(state, channel, classification, &surfaced, writes);
    Ok(surfaced)
}

/// Remember an inbound surfacing in this process (`#3470` cold review), as
/// a landed post already did. Without a store, a read-scope provider read
/// could show the thread ordinary while layout and pins still hid it,
/// since the owner's reply never reached the copy, and deleting that
/// reply re-hid the thread.
///
/// A surface that doesn't record notes one too, and that's the half this
/// missed. Layout, pins, labels and naming all resolve without touching
/// the store, on the reasoning that a held reply re-derives on every
/// surface; it stops doing that the moment the reply leaves the copy, and
/// a thread only layout had met then hid whole again. So the gate is the
/// test credential alone, whose reads write nothing, memory included.
pub(crate) fn note_inbound_surfacing(
    state: &AppState,
    channel: &ChannelId,
    classification: &crate::classification::Classification,
    surfaced: &[String],
    writes: Writes,
) {
    if !writes.notes() {
        return;
    }
    for thread in surfaced {
        let at_ms = classification
            .surfaced_row(thread)
            .and_then(|row| row.surfaced_ms)
            .unwrap_or_else(crate::store::now_ms);
        state.live.note_surfaced(channel, thread, at_ms);
    }
}

/// The classification one live message needs (`#3453`): that thread's rows
/// by point lookup, what the message itself proves, and — when `surface` —
/// the owner's reply in it surfaced before anybody can suppress it.
///
/// No stamp, because the two callers want opposite things. Ingest publishes
/// the copy as it arrived, and egress stamps its own clone before the noise
/// judge sees it. `surface: false` is a message this server posted: its
/// author is the bot account, so no inbound test should read the owner into
/// it even where that account isn't known as a self.
///
/// This is egress's half, where the frame and any root the hub supplied
/// are copies the hub holds, so their stamps teach the view in memory
/// before surfacing runs (`#3470`). A producer asks the inner function
/// without that trust, deliberately: stamping each new reply from an old
/// hub copy would keep refreshing the stamp, and a renamed forum thread
/// would never come back on a live connection at all.
pub(crate) async fn classification_for_hub_message(
    state: &AppState,
    channel: &ChannelId,
    message: &Message,
    writes: Writes,
    surface: bool,
) -> Result<crate::classification::Classification, OpError> {
    classification_for_message_inner(state, channel, message, writes, surface, true, None).await
}

async fn classification_for_message_inner(
    state: &AppState,
    channel: &ChannelId,
    message: &Message,
    writes: Writes,
    surface: bool,
    trust_hub_stamps: bool,
    thread_name: Option<&str>,
) -> Result<crate::classification::Classification, OpError> {
    let mut classification =
        crate::classification::Classification::load_for_message(&*state.store, channel, message)
            .await?;
    // A reply whose root nobody has recorded still classes from that root,
    // whether the copy holds it or the hub published it a moment ago. This
    // is the whole no-store live case: the root's own decision died with
    // its message's view, so the reply has to derive it again.
    let held_record = match &message.thread {
        Some(thread) if !classification.has_system_row(&thread.id) => {
            state.message_cache.thread_record(channel, &thread.id).await
        }
        // A threadless forum root's own text usually isn't the title; the
        // record is the only thing naming its thread and its name.
        None => {
            state
                .message_cache
                .thread_record_by_root(channel, &message.id)
                .await
        }
        _ => None,
    };
    if let Some(held) = &held_record {
        if let Some(root) = &held.root_id {
            classification
                .observe_thread_root(&*state.store, &held.thread_id, root, writes.store())
                .await?;
        }
    }
    // The name doesn't wait for a record (`#3468`). `thread_record`
    // correctly refuses a blocked scope, since it serves readers of that
    // thread, while the cache keeps a doubted thread's held name for
    // classification alone. An unstamped root or reply naming its thread
    // therefore asks for the name directly where no record answered, or
    // a forum name the whole view would have classed stayed unreachable
    // from a live frame.
    let named_thread = held_record
        .as_ref()
        .map(|held| held.thread_id.clone())
        .or_else(|| {
            message
                .thread
                .as_ref()
                .map(|thread| thread.id.clone())
                .filter(|thread_id| !classification.has_system_row(thread_id))
        });
    if let Some(thread_id) = named_thread {
        if let Some(named) = state
            .message_cache
            .held_name_summary(channel, &thread_id)
            .await
        {
            // A rootless summary still names its root beside it, and the
            // join shouldn't go with the root's text where that home is
            // the one in doubt.
            if let Some(root) = &named.root_id {
                classification
                    .observe_thread_root(&*state.store, &thread_id, root, writes.store())
                    .await?;
            }
            classification
                .observe_summaries(&*state.store, &[named.summary], writes.store())
                .await?;
        }
    }
    // A reply naming no root, in a thread with no record, whose root the
    // copy holds carrying its thread: the targeted lookup, only where
    // nothing else could class it, rather than the trigram query a frame.
    if let Some(thread) = &message.thread {
        if !classification.has_system_row(&thread.id)
            && thread.root_message_id.is_none()
            && !thread.is_root
            && held_record
                .as_ref()
                .is_none_or(|held| held.root_id.is_none())
        {
            if let Some(root) = state
                .message_cache
                .held_root_for_thread(channel, &thread.id)
                .await
            {
                classification
                    .observe_thread_root(&*state.store, &thread.id, &root.id, writes.store())
                    .await?;
                classification
                    .observe_messages(&*state.store, &[root], writes.store())
                    .await?;
            }
        }
    }
    // The same rootless reply where the copy couldn't answer either
    // (`#3470`): the thread is named, so what the hub holds of it costs no
    // cache read, and this stays conditional so an ordinary frame never
    // pays for a scan of the tail.
    let mut hub_copies = Vec::new();
    if let Some(thread) = &message.thread {
        if !classification.has_system_row(&thread.id)
            && thread.root_message_id.is_none()
            && !thread.is_root
        {
            hub_copies = state
                .live
                .known_thread(channel, &thread.id)
                .into_iter()
                .filter(|copy| copy.id != message.id)
                .collect();
            if !hub_copies.is_empty() {
                classification
                    .observe_messages(&*state.store, &hub_copies, writes.store())
                    .await?;
            }
        }
    }
    let extra = message.thread.as_ref().and_then(|thread| {
        held_record
            .as_ref()
            .and_then(|held| held.root_id.as_ref())
            .map(|root| (thread.id.as_str(), root))
    });
    let roots = observe_held_roots(
        state,
        channel,
        &mut classification,
        std::slice::from_ref(message),
        extra,
        writes,
        false,
    )
    .await?;
    // The name the provider holds, beside the root where one is in hand
    // (`#3470`): this message itself when it's the root, or the held root
    // a reply named. The summary entry point lets that root answer first,
    // so a name the root explains classes nothing here either.
    if let (Some(name), Some(thread)) = (thread_name, &message.thread) {
        let root = if thread.is_root {
            Some(message.clone())
        } else {
            roots.first().cloned()
        };
        classification
            .observe_thread_name(&*state.store, &thread.id, name, root, writes.store())
            .await?;
    }
    classification
        .observe_messages(&*state.store, std::slice::from_ref(message), writes.store())
        .await?;
    if trust_hub_stamps {
        // After the text, before surfacing, as a replay tail teaches them:
        // the frame's own stamp, and the root's where the hub supplied it.
        // That second one is what an owner's unstamped reply in a forum
        // thread needs, since nothing in its own copy says the thread was
        // ever infrastructure.
        observe_hub_stamps(state, &mut classification, &roots).await?;
        observe_hub_stamps(state, &mut classification, &hub_copies).await?;
        observe_hub_stamps(state, &mut classification, std::slice::from_ref(message)).await?;
    }
    surface_owner_replies(state, channel, &mut classification, &hub_copies, writes).await?;
    if surface {
        surface_owner_replies(
            state,
            channel,
            &mut classification,
            std::slice::from_ref(message),
            writes,
        )
        .await?;
    }
    // Held replies and this process's landed posts get their say either
    // way: `surface: false` only says this message isn't inbound evidence,
    // and the owner's own landed reply mustn't go out suppressed.
    surface_all_held(state, channel, &mut classification, writes).await?;
    Ok(classification)
}

/// How long the held-publish drain waits before it asks a store that has
/// just refused again (`#3470`). Short, because a brief outage is the
/// case and the messages are already late; a store that's away for an
/// hour costs one refused load per held channel at this cadence, which is
/// less than the producers beside it are spending on the same store.
const HELD_PUBLISH_RETRY: std::time::Duration = std::time::Duration::from_secs(5);

/// Publish, in the background, whatever the funnel held while the store
/// couldn't answer (`#3470`). Spawned once at startup, beside
/// `own_read::run`, whose queue this one is shaped after.
///
/// The sleep is here rather than in the restore, which is the one part of
/// that pattern not worth copying: a drain pass that put its items back
/// and woke itself would ask the store again at once, and then again, for
/// as long as it stayed away.
pub async fn run_held_publishes(state: AppState) {
    loop {
        state.live.held_publish_wake().notified().await;
        while !drain_held_publishes(&state).await {
            tokio::time::sleep(HELD_PUBLISH_RETRY).await;
        }
    }
}

/// One drain pass over everything the funnel has held, answering whether
/// the queue is empty of what this pass took (`#3470`).
///
/// Each channel is classed whole, with the real resolved base rather than
/// anything remembered from the outage, because that's the entire point:
/// a trace reply whose system row only the store holds — an own record
/// whose root was edited away from its title, with no root anywhere —
/// classes from that row now, where a fallback view built during the
/// outage would have dropped it and looked right doing it. The hub's
/// copies of the batch's threads teach it too, stamps included, so a held
/// forum reply with no cache behind it still classes, and an owner's reply
/// that arrived during the outage surfaces the exchange instead of the
/// drain hiding it.
///
/// What goes back through the funnel is the publish as its producer
/// offered it, reconciled there against what the hub learned while it
/// waited, this pass's own classing window included. A legitimate
/// transcript drops there, a definition answer goes out under its
/// original `ReadStart`, a newer edit or reaction set that went out
/// normally isn't put back under the stale copy where the copies arrive
/// in the order they were read, and a message deleted while it waited
/// doesn't come back however much traffic followed the deletion.
/// Reconciliation orders copies by arrival, as the rest of the hub does,
/// and compares no read time anywhere: a slow read that began before an
/// edit and is held after it folds the stale copy past the fate, so the
/// drain creates that copy last, and a stale relist listing does the same
/// without any outage at all, which half predates this slice. The cache
/// isn't fooled either way, since the original `ReadStart` still dates
/// the offer, so a later relist or correction puts the page right. Safe
/// traffic will have overtaken what waited, so an answer can reach a page
/// after ordinary messages that followed it;
/// that's worth saying plainly rather than building ordering machinery
/// for an outage path, and nothing leaks meanwhile, since egress ends a
/// stream with a reset when it can't class a frame.
///
/// A channel the store still won't answer for goes back to the front of
/// the queue, ahead of anything that arrived while this pass ran.
pub(crate) async fn drain_held_publishes(state: &AppState) -> bool {
    let waiting = state.live.take_held_publishes();
    if waiting.is_empty() {
        return true;
    }
    let mut by_channel: std::collections::BTreeMap<ChannelId, Vec<crate::live::HeldPublish>> =
        std::collections::BTreeMap::new();
    for held in waiting {
        by_channel
            .entry(held.channel.clone())
            .or_default()
            .push(held);
    }
    let mut drained = true;
    for (channel, mut items) in by_channel {
        // The newest copy the hub knows for each one, so stale text
        // doesn't teach the view where the hub's own copy of the id is
        // left out below. The funnel decides again under its lock, since
        // more can arrive while this channel classes.
        state.live.refresh_held_publishes(&mut items);
        // Deleted while they waited, these teach the view nothing, as a
        // replay's deletes teach it nothing. They still go back through
        // the funnel below, which is what refuses them under its lock.
        let deleted = state.live.deleted_among(&channel, &items);
        let messages: Vec<Message> = items
            .iter()
            .map(|held| held.live.message.clone())
            .filter(|message| !deleted.contains(&message.id))
            .collect();
        let classed = async {
            let mut classification = classification_base(state, &channel, Writes::Store).await?;
            // What the hub holds of these threads, apart from the held
            // copies themselves: an older copy of a held update shouldn't
            // teach the view text the update has already replaced.
            let held_ids: std::collections::HashSet<&str> =
                messages.iter().map(|message| message.id.as_str()).collect();
            let mut threads: Vec<String> = messages
                .iter()
                .filter_map(|message| message.thread.as_ref().map(|thread| thread.id.clone()))
                .collect();
            threads.sort();
            threads.dedup();
            let copies: Vec<Message> = threads
                .iter()
                .flat_map(|thread| state.live.known_thread(&channel, thread))
                .filter(|copy| !held_ids.contains(copy.id.as_str()))
                .collect();
            teach_messages_inner(
                state,
                &channel,
                &mut classification,
                &messages,
                None,
                Writes::Store,
                Some(&copies),
            )
            .await?;
            Ok::<_, OpError>(classification)
        }
        .await;
        match classed {
            Ok(classification) => {
                let count = items.len();
                for held in &mut items {
                    classification.stamp_message_for_hub(&mut held.live.message);
                }
                for held in items {
                    state.live.publish_held(held);
                }
                tracing::info!(
                    %channel,
                    held = count,
                    "the state store answered again; the publishes held for it went back through the funnel"
                );
            }
            Err(error) => {
                drained = false;
                tracing::warn!(
                    %error,
                    %channel,
                    held = items.len(),
                    "held publishes could not be classed yet; they stay held"
                );
                state.live.restore_held_publishes(items);
            }
        }
    }
    drained
}

/// `ids` with the system ones left out, by the store's root ids and the
/// cache's mapping from a bare id to its thread (`#3453`).
///
/// What a caller holding only ids asks — a dismissal, a channel cursor, a
/// legacy mark for a reply the page doesn't hold. An id the cache can't
/// place stands, because refusing unknown ids would break the local-Done
/// promise a dismissal is built on; that does mean a system reply nobody's
/// copy holds can still be marked, and the mark then drops on its way out
/// of a timeline read once the copy can place it.
pub(crate) async fn without_system_ids(
    state: &AppState,
    channel: &ChannelId,
    classification: &crate::classification::Classification,
    ids: Vec<MessageId>,
) -> Vec<MessageId> {
    if !classification.has_system() || ids.is_empty() {
        return ids;
    }
    let roots: std::collections::HashSet<String> = ids
        .iter()
        .map(MessageId::as_str)
        .filter(|id| classification.is_system_row(None, id))
        .map(str::to_owned)
        .collect();
    let unplaced: Vec<String> = ids
        .iter()
        .filter(|id| !roots.contains(id.as_str()))
        .map(|id| id.as_str().to_owned())
        .collect();
    let unplaced: Vec<MessageId> = unplaced.into_iter().map(MessageId).collect();
    let threads = placed_threads(state, channel, &unplaced).await;
    ids.into_iter()
        .filter(|id| {
            !roots.contains(id.as_str())
                && !classification.is_system_row(
                    threads.get(id.as_str()).and_then(Option::as_deref),
                    id.as_str(),
                )
        })
        .collect()
}

/// The noise filter for a surface holding a classification (`#3470` cold
/// review). `filter_for` reads store rows alone, so a thread surfaced in
/// memory kept its placeholder unread in layout and in a pinned card's
/// count, and a title-only thread wasn't in its sets at all. The view in
/// hand overlays both.
pub(crate) async fn noise_for(
    state: &AppState,
    channel: &ChannelId,
    classification: &crate::classification::Classification,
) -> crate::noise::NoiseFilter {
    noise_with(
        crate::noise::filter_for(state, channel).await,
        classification,
    )
}

/// [`noise_for`]'s overlay over a base filter the caller already holds.
/// The catchup walk asks this after every page it teaches, and re-reading
/// the rules, exemptions and identity choice per page would make an
/// incremental walk dearer than the pages themselves; one base also keeps
/// the walk's judgment and the final marking under the same rules.
fn noise_with(
    base: crate::noise::NoiseFilter,
    classification: &crate::classification::Classification,
) -> crate::noise::NoiseFilter {
    let classed: std::collections::HashSet<String> = classification
        .system_thread_ids()
        .into_iter()
        .chain(classification.surfaced_thread_ids())
        .collect();
    base.with_transcripts(classification.transcript_thread_ids())
        .with_system(
            classification.system_thread_ids(),
            classification.system_root_message_ids(),
            classed,
        )
}

/// Whether `message` is a placeholder under `classification`, asked without
/// stamping it (`#3468`, as the catchup walk asks).
///
/// A walk can't stamp what it has seen so far, because stamping a system
/// message clears the reading facts on its thread and a later batch — an
/// owner's reply, say — can surface that thread, at which point the cleared
/// facts would be gone. It can't trust the copy's own stamps either, since
/// a stale one would keep the noise judge from seeing an ordinary thread.
/// The filter therefore takes the classification's answers as parts, which
/// is the same judgment a final stamp-and-mark makes: the stamp would put
/// exactly this system answer and this transcript class on the copy.
fn placeholder_under(
    message: &Message,
    classification: &crate::classification::Classification,
    noise: &crate::noise::NoiseFilter,
) -> bool {
    noise.kind_parts(&crate::noise::Parts {
        id: &message.id,
        author_id: &message.author_id,
        author_is_bot: message.author_is_bot,
        thread_id: message.thread.as_ref().map(|thread| thread.id.as_str()),
        transcript: message
            .thread
            .as_ref()
            .is_some_and(|thread| classification.is_transcript(&thread.id)),
        system: classification.is_system_message(message),
        partial: false,
        content: &message.content,
    }) == Some(crate::noise::NoiseKind::Placeholder)
}

/// Whether a bare id stands in unsurfaced system traffic, for a writer
/// that mustn't act on it (`#3470` cold review): the thread the caller
/// names first, then placement through the copy and the hub. `None` where
/// the classification couldn't be loaded, so a caller whose mark can't be
/// undone can skip it rather than guess.
pub(crate) async fn is_system_id(
    state: &AppState,
    channel: &ChannelId,
    id: &MessageId,
    thread_id: Option<&str>,
) -> Option<bool> {
    let classification = resolved_classification(state, channel, Writes::Store)
        .await
        .ok()?;
    Some(
        thread_id.is_some_and(|thread| classification.is_system(thread))
            || classification.is_system_row(thread_id, id.as_str())
            || without_system_ids(state, channel, &classification, vec![id.clone()])
                .await
                .is_empty(),
    )
}

/// What a surface holding the owner's own records leaves out (`#3470`
/// cold review): system traffic while it's hidden, and nothing else. A
/// pin or a menu label isn't a view -- it's a choice the owner made about
/// one message -- so a transcript class mustn't make it unreachable,
/// especially where the revision still counts a pin the page can't list
/// or unpin. System traffic keeps following the flag, which these routes
/// carry; transcripts have no flag here, and that's what made dropping
/// them a one-way door.
pub(crate) fn excluded_system(
    classification: &crate::classification::Classification,
    show_system: bool,
) -> Excluded {
    classification.excluded_system(show_system)
}

/// The threads the cache places `ids` in, by message id. An id the copy
/// doesn't hold is absent, and one it holds without a thread answers
/// `None`, which is the distinction a mark filter needs: neither is placed,
/// and a root id the store knows still covers the second.
pub(crate) async fn placed_threads(
    state: &AppState,
    channel: &ChannelId,
    ids: &[MessageId],
) -> std::collections::HashMap<String, Option<String>> {
    let wanted: Vec<String> = ids.iter().map(|id| id.as_str().to_owned()).collect();
    let mut placed = state.message_cache.threads_of(channel, &wanted).await;
    // A reply published a moment ago may not have reached the copy yet,
    // and the hub still knows it. Without this a channel cursor naming a
    // fresh system reply counts it unknown and moves past ordinary work.
    for id in ids {
        // Absent, or held without a thread: a fresher hub copy may name
        // the thread a cache row written before the reply landed can't.
        if placed.get(id.as_str()).is_none_or(Option::is_none) {
            if let Some(message) = state.live.known_copy(channel, id) {
                placed.insert(
                    id.as_str().to_owned(),
                    message.thread.map(|thread| thread.id),
                );
            }
        }
    }
    placed
}

/// Clear the way for a fresh dismissal of `targets`, each with the thread
/// its caller placed it in (`#3453`).
///
/// A timed read on its own would leave the owner unable to dismiss an
/// envelope that already carried a legacy mark, because a repeated
/// dismissal deliberately doesn't move `at_ms` — the envelope would show
/// unread, the tap would report it kept, and the next read would show it
/// unread again for good. So a mark the timed filter calls stale is removed
/// here first, narrowly, and the caller's own write then lands as a new one
/// in whichever class it belongs to. A general refresh would break the
/// idempotency an undo's count depends on.
///
/// The wait covers the equal instant. An automatic mark often lands in the
/// same millisecond as the surfacing that made its thread ordinary — an own
/// reply decided by the read that surfaced it, a voice hook marking what a
/// landed post answered — and a mark at that instant doesn't count, so this
/// holds for the clock to move past it. Only a millisecond or two: a
/// `surfaced_ms` further ahead than that means the clock went backwards, and
/// no write should hang on it.
///
/// # Errors
///
/// The store's own error, when reading the marks or removing a stale one
/// fails.
pub(crate) async fn renew_stale_dismissals(
    state: &AppState,
    channel: &ChannelId,
    classification: &crate::classification::Classification,
    targets: &[(MessageId, Option<String>)],
) -> Result<(), crate::store::StoreError> {
    let surfaced: Vec<(&MessageId, i64)> = targets
        .iter()
        .filter(|(id, thread)| !classification.is_system_row(thread.as_deref(), id.as_str()))
        .filter_map(|(id, thread)| {
            classification
                .surfaced_ms_row(thread.as_deref(), id.as_str())
                .map(|surfaced_ms| (id, surfaced_ms))
        })
        .collect();
    let Some(latest) = surfaced.iter().map(|(_, at)| *at).max() else {
        return Ok(());
    };
    loop {
        let now = crate::store::now_ms();
        if now > latest || latest - now > 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
    let held: std::collections::HashMap<String, i64> = state
        .store
        .dismissal_marks(channel)
        .await?
        .into_iter()
        .map(|mark| (mark.message.as_str().to_owned(), mark.at_ms))
        .collect();
    let stale: Vec<MessageId> = surfaced
        .into_iter()
        .filter(|(id, surfaced_ms)| {
            held.get(id.as_str())
                .is_some_and(|at_ms| at_ms <= surfaced_ms)
        })
        .map(|(id, _)| id.clone())
        .collect();
    if !stale.is_empty() {
        state.store.restore(channel, &stale).await?;
    }
    Ok(())
}

/// [`renew_stale_dismissals`] for a caller holding bare ids, placing them
/// through the cache first and skipping that lookup where nothing has
/// surfaced.
///
/// # Errors
///
/// As [`renew_stale_dismissals`].
pub(crate) async fn renew_stale_ids(
    state: &AppState,
    channel: &ChannelId,
    classification: &crate::classification::Classification,
    ids: &[MessageId],
) -> Result<(), crate::store::StoreError> {
    if !classification.has_surfaced() || ids.is_empty() {
        return Ok(());
    }
    let threads = placed_threads(state, channel, ids).await;
    let targets: Vec<(MessageId, Option<String>)> = ids
        .iter()
        .map(|id| {
            (
                id.clone(),
                threads.get(id.as_str()).cloned().unwrap_or_default(),
            )
        })
        .collect();
    renew_stale_dismissals(state, channel, classification, &targets).await
}

/// Surface the system threads `messages` show the owner replying in, by the
/// strict inbound test: the read-state one counts this server's own posts, so
/// vibe-talk's own weekly root would surface its thread the moment it posted.
async fn surface_owner_replies(
    state: &AppState,
    channel: &ChannelId,
    classification: &mut crate::classification::Classification,
    messages: &[Message],
    writes: Writes,
) -> Result<(), OpError> {
    if !classification.has_system() {
        return Ok(());
    }
    let Some(choice) = state.own_read.read_choice(&*state.store).await else {
        return Ok(());
    };
    let Some(accounts) = crate::own_read::accounts_for_surfacing(state, channel) else {
        return Ok(());
    };
    // What this server posted itself doesn't join anything inbound, as
    // own-read has it: the post path knows who asked for it, and an echo
    // read back before the self account is learned shouldn't surface a
    // thread on the strength of the owner's configured id. The memory is
    // in-process, so a cache-first read after a restart still rests on the
    // account having been learned.
    let inbound: Vec<Message> = messages
        .iter()
        .filter(|message| !state.live.is_self_posted(&message.id))
        .cloned()
        .collect();
    let surfaced = classification
        .surface_owner_replies(&*state.store, &inbound, &choice, &accounts, writes.store())
        .await?;
    note_inbound_surfacing(state, channel, classification, &surfaced, writes);
    Ok(())
}

/// One fetched window of a channel, and what it took to fetch it.
///
/// The `limit` is carried alongside the messages for one reason: without it, `messages.len()` is
/// an unlabelled number that a caller will render as a channel total. It is not one. Discord's
/// REST API offers no message count for a guild text channel — `GET /channels/{id}/messages`
/// accepts `limit` 1..=100 and returns no total, and `message_count` / `total_message_sent` exist
/// only on THREAD channels — so the only thing this server can honestly say about a full window
/// is "there are at least this many".
#[derive(Clone, Debug)]
pub struct Window {
    /// Channel that was read.
    pub channel: ChannelInfo,
    /// Messages, oldest first.
    pub messages: Vec<Message>,
    /// The size actually asked of Discord, already clamped to what Discord will honour.
    pub limit: u16,
    /// The instant, RFC 3339, up to which the provider knows `messages` is complete, when it
    /// served a copy it could not bring up to date just now. `None` means now. `#208
    /// persistent-cache`: a bridge reading its Flat view says so; see [`crate::recent_view`].
    pub as_of: Option<String>,
    /// Whether this window is the server's held copy while its refresh is still owed
    /// (a digest answered cache-only first, `#2280` S3): newer messages may be missing
    /// until a later ask. An upstream or proven-served window is never pending.
    pub pending: bool,
}

impl Window {
    /// Whether `messages` is the WHOLE channel rather than a window onto it.
    ///
    /// A fetch that comes back with fewer messages than it asked for is Discord saying there is
    /// nothing older, so the count is the channel's. A fetch that comes back full says nothing
    /// about how much more there is. This is the only case in which a precise number may be shown.
    #[must_use]
    pub fn is_whole_channel(&self) -> bool {
        self.messages.len() < usize::from(self.limit)
    }
}

/// Recent messages of one channel, oldest first. Read scope.
///
/// Unfiltered by class (`#3453`): see [`classification_for_page`] for why the route,
/// rather than this read, leaves system traffic out.
///
/// `caller` is the scope of whoever asked, which decides whether what this read sees may be
/// written to the message cache: never at read scope ([`crate::cache::grant`]). Every operation
/// here that reads takes one and passes it on, and each that reads a channel itself begins a fill
/// under it before the read and offers the provider's raw answer after (`#208
/// persistent-cache`, [`crate::cache::sink`]). With no cache behind the sink nothing is begun, and
/// nothing is copied.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] for a channel outside the allowlist; [`OpError::Chat`] when the
/// fetch fails.
pub async fn messages(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    limit: Option<u16>,
) -> Result<Window, OpError> {
    messages_for(
        state,
        caller,
        channel_id,
        limit,
        Wants::Window(Consumer::Messages),
    )
    .await
}

/// [`messages`], shadowed for what `wants` of the window: while the read goes upstream, the
/// message cache is asked what it would have answered, and that is compared with what upstream
/// answered (`#208 persistent-cache`, [`crate::cache::shadow`]). The shadow never delays the
/// answer and writes nothing, whoever asked.
///
/// # Errors
///
/// As [`messages`].
pub(crate) async fn messages_for(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    limit: Option<u16>,
    wants: Wants,
) -> Result<Window, OpError> {
    read_window(state, caller, channel_id, limit, wants, false)
        .await
        .map(|(window, _)| window)
}

/// The messages a served snapshot answers with, oldest first and unstamped exactly as the
/// cache holds them, and the instant the answer is complete to: its head's own time, said the
/// way a provider's `as_of` is. Stamp and mark the messages as an upstream read's are; keep an
/// unstamped copy for the refresh's corrections, which compare like with like.
fn served_messages(view: &View) -> (Vec<Message>, Option<String>) {
    // Each copy's version is the observation that set it, as the cache holds it. `#473
    // replication-c7-server-versions`.
    let messages = view
        .rows
        .iter()
        .map(|row| {
            let mut message = row.message.clone();
            message.observed_ms = Some(row.observed_ms);
            message
        })
        .collect();
    let as_of = view
        .head
        .map(|head| crate::clock::iso_from_ms(head.head_ms));
    (messages, as_of)
}

/// Put right, by live event, each message of `served` that the cache now holds otherwise than
/// it was served (`#384 cache-serve`): edited since, or deleted. Called by a served answer's
/// background refresh once its read has been offered, with the cache as arbiter — what it
/// holds after the writer has applied the refresh, never the refresh's raw answer, so a copy
/// the provider itself could not bring up to date corrects nothing backwards. A message the
/// cache simply no longer holds, with no tombstone saying it was deleted, is left alone: aged
/// out of the cache is not gone upstream. Nothing is published when what the refresh offered
/// has not been applied in time; the next read or poll is correct regardless.
async fn publish_serve_corrections(state: &AppState, channel: &ChannelId, served: Vec<Message>) {
    let (Some(cache), Some(chan)) = (
        state.message_cache.cache(),
        state.message_cache.chan_key(channel),
    ) else {
        return;
    };
    if !cache.barrier(std::time::Duration::from_secs(2)).await {
        // Counts only, as every cache log line: how many served rows go uncorrected on the
        // page until its next read, never which.
        tracing::warn!(
            consumer = "timeline_fallback",
            served = served.len(),
            "a page answered from the message cache was refreshed, but what the refresh \
             offered was not applied in time to correct it"
        );
        return;
    }
    let checked = tokio::task::spawn_blocking(move || {
        served
            .into_iter()
            .filter_map(|was| match cache.message(&chan, &was.id).served() {
                // Compared without its version, which the served copy carries and the held
                // one keeps beside it, not in it: a copy merely seen again since is no change,
                // where every served row used to be corrected to itself after each refresh
                // (`#510 cache-serve-every-read`).
                Some(Some(now))
                    if Message {
                        observed_ms: was.observed_ms,
                        ..now.message.clone()
                    } != was =>
                {
                    Some((crate::live::LiveKind::Update, now.message, was))
                }
                Some(None) if cache.tombstoned(&chan, &was.id).served() == Some(true) => {
                    Some((crate::live::LiveKind::Delete, was.clone(), was))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    // Nothing was corrected, so nothing here needs a classification at
    // all (`#3470`). Resolving the channel whole on every served page's
    // refresh was the cost the review named, and most refreshes correct
    // nothing.
    if checked.is_empty() {
        return;
    }
    // Class before the funnel (`#3470` cold review): the copy scrubbed
    // these stamps on the way in, and a trace-classed reply in the weekly
    // thread vanished as a correction. The update copies teach the view
    // themselves now, held roots and all, since a resolved view alone
    // never asked the hub for a root only it holds and the correction met
    // the funnel bare even with the store healthy. Deletes stay out of the
    // evidence, as a replay keeps them out: a deleted owner's reply
    // shouldn't surface its thread on its way off the page. A store that
    // can't answer doesn't stop corrections either, though egress was
    // never what saved them — the funnel holds what it would drop, and the
    // deletes beside it go out as they always may.
    let updates: Vec<Message> = checked
        .iter()
        .filter(|(kind, _, _)| *kind != crate::live::LiveKind::Delete)
        .map(|(_, message, _)| message.clone())
        .collect();
    let mut unclassed = false;
    let classification = if updates.is_empty() {
        None
    } else {
        let classed = async {
            let mut classification = classification_base(state, channel, Writes::Store).await?;
            teach_messages_with_held_roots(
                state,
                channel,
                &mut classification,
                &updates,
                None,
                Writes::Store,
            )
            .await?;
            Ok::<_, OpError>(classification)
        }
        .await;
        match classed {
            Ok(classification) => Some(classification),
            Err(error) => {
                unclassed = true;
                tracing::warn!(
                    %error,
                    %channel,
                    "serve corrections could not be classed; the funnel holds what it would drop"
                );
                None
            }
        }
    };
    for (kind, mut message, was) in checked {
        if let Some(classification) = &classification {
            classification.stamp_message_for_hub(&mut message);
        }
        state
            .live
            .publish_correction_inner(channel, kind, message, &was, unclassed);
    }
}

/// Whether the cache now refuses `channel` outright — access to it in doubt or confirmed
/// lost, an erase of it in flight — read by asking it for one served message. For a refresh
/// that failed the way a refusal fails it: what was served of such a channel comes off the
/// page at once, where an ordinary failure (a slow or silent provider) leaves it standing
/// until the next read. `#384 cache-serve`.
async fn channel_blocked(state: &AppState, channel: &ChannelId, served: &[Message]) -> bool {
    let (Some(cache), Some(chan), Some(first)) = (
        state.message_cache.cache(),
        state.message_cache.chan_key(channel),
        served.first().map(|message| message.id.clone()),
    ) else {
        return false;
    };
    tokio::task::spawn_blocking(move || {
        matches!(cache.message(&chan, &first), crate::cache::Read::Blocked)
    })
    .await
    .unwrap_or(false)
}

/// Refresh one served timeline page upstream (`#384 cache-serve`): the read the request did
/// not wait for, offered and compared exactly as [`timeline`] offers and compares its own,
/// then the served rows it proves changed are corrected by live event. One per read at a
/// time, under `claim`; a serve whose claim found a refresh already running starts none.
fn spawn_timeline_refresh(
    state: AppState,
    caller: crate::auth::Scope,
    channel: ChannelId,
    request: crate::threads::TimelineRequest,
    claim: RefreshClaim,
    served: Vec<Message>,
    pending: PendingServe,
) {
    // `#617 cold-load-first-paint`: under the reason of the read it stands behind, which a spawned
    // task does not inherit; it was counted as untagged (`#1715
    // vibe-talk-refresh-refused-stale-page`; the budget shares are `#3215 delivery-latency`'s).
    let reason = crate::read_reason::ReadReason::current();
    drop(tokio::spawn(reason.scope(async move {
        let _claim = claim;
        // The channel may have been taken off the list since it was served: then nothing is
        // read for it at all, as if the serve's request had never made one.
        if allowed(&state, channel.as_str()).await.is_err() {
            return;
        }
        let fetch_began = std::time::Instant::now();
        let began = view_read_began(&state);
        let fill = state.message_cache.begin_foreground(caller, &channel);
        // A refused or failed refresh retries in this task, waiting until the schedule
        // says it is due (a condition on the schedule, not the next owner read), as does
        // a page still owed threads' replies (`#2278`): bounded by
        // `REFRESH_REFUSAL_RETRIES`/`REFRESH_FAILURE_RETRIES` attempts in all, so a route
        // that keeps refusing is not kept busy. `#1715
        // vibe-talk-refresh-refused-stale-page`, `#2280` S2.
        let view_key = RefreshKey::view(
            channel.clone(),
            request.view,
            request.thread_id.as_deref(),
        );
        let mut attempts = 0u32;
        let mut page = loop {
            // Retries, not the first fetch, draw on the bounded retry permits.
            let _permit = if attempts > 0 {
                Some(state.refresh_schedule.retry_permit().await)
            } else {
                None
            };
            match state.chat.fetch_timeline(&channel, &request).await {
                Ok(page) if page.owed_threads.is_empty() => break page,
                Ok(_owed_page) if attempts < REFRESH_FAILURE_RETRIES => {
                    attempts += 1;
                    state.refresh_schedule.note_refusal(&view_key);
                    drop(_permit);
                    state.refresh_schedule.wait_until_due(&view_key).await;
                    continue;
                }
                Ok(page) => break page,
                Err(error) => {
                    let refused = error.never_sent();
                    let retryable = stand_in_for(&OpError::Chat(error.clone())).is_some();
                    if retryable
                        && attempts < REFRESH_REFUSAL_RETRIES.max(REFRESH_FAILURE_RETRIES)
                    {
                        attempts += 1;
                        if refused {
                            state.refresh_schedule.note_refusal(&view_key);
                        } else {
                            state.refresh_schedule.note_outcome(&view_key, false);
                            note_refresh_failure(&state, &view_key, &OpError::Chat(error.clone()));
                        }
                        drop(_permit);
                        state.refresh_schedule.wait_until_due(&view_key).await;
                        continue;
                    }
                    tracing::warn!(
                        consumer = "timeline_fallback",
                        "a page answered from the message cache could not be refreshed; it stands \
                     until the next read"
                    );
                    // Unless the failure is the provider refusing the channel, which the routed
                    // read has already reported: what was served of a channel the cache now
                    // refuses comes off the page at once.
                    if channel_blocked(&state, &channel, &served).await {
                        for was in served {
                            state.live.publish_correction(
                                &channel,
                                crate::live::LiveKind::Delete,
                                was.clone(),
                                &was,
                            );
                        }
                    }
                    return;
                }
            }
        };
        if !page.owed_threads.is_empty() {
            // Counts only: which threads, never what they say. The page's own notice
            // already told the reader; the next scheduled refresh owes them again.
            tracing::warn!(
                consumer = "timeline_fallback",
                owed = page.owed_threads.len(),
                attempts,
                "a refresh still owes threads' replies after its retries; they stand until the next scheduled refresh"
            );
        }
        state.refresh_schedule.note_outcome(&view_key, true);
        // Before the read is offered, as in `timeline`, so the comparison knows its own writes.
        pending.compare(Upstream::of(&page.messages, page.has_more));
        if let Some(fill) = fill {
            fill.offer_timeline(&request, crate::cache::observe::TimelineRead::Newest, &page);
        }
        note_view_read(&state, &channel, &request, began);
        publish_serve_corrections(&state, &channel, served).await;
        // What the page is about to draw is what it will ask to hear, as in `timeline`.
        let noise = crate::noise::filter_for(&state, &channel).await;
        stamp(&state, &mut page.messages);
        noise.mark(&mut page.messages);
        for summary in page.threads.iter_mut().chain(page.thread.iter_mut()) {
            if let Some(root) = &mut summary.root {
                stamp(&state, std::slice::from_mut(root));
                noise.mark(std::slice::from_mut(root));
                state.read_ahead.remember(
                    &channel,
                    Some(&summary.id),
                    std::slice::from_ref(root),
                    fetch_began,
                );
            }
        }
        state.read_ahead.remember(
            &channel,
            request.thread_id.as_deref(),
            &page.messages,
            fetch_began,
        );
    })));
}

/// Refresh one served window upstream (`#384 cache-serve`): [`read_window`]'s own read,
/// behind the answer, offered, compared and recorded as there. No live corrections: a
/// window's caller took a final answer, and the page never showed these rows as a window.
fn spawn_window_refresh(
    state: AppState,
    caller: crate::auth::Scope,
    channel: ChannelId,
    limit: u16,
    claim: RefreshClaim,
    pending: PendingServe,
) {
    // `#617 cold-load-first-paint`: under the reason of the read it stands behind, which a spawned
    // task does not inherit; it was counted as untagged.
    let reason = crate::read_reason::ReadReason::current();
    drop(tokio::spawn(reason.scope(async move {
        let _claim = claim;
        if allowed(&state, channel.as_str()).await.is_err() {
            return;
        }
        let fetch_began = std::time::Instant::now();
        let mark = state.live.recent().mark(&channel);
        let fill = state.message_cache.begin_foreground(caller, &channel);
        let read = match crate::recent_view::read(&state, &channel, limit).await {
            Ok(read) => read,
            Err(_) => {
                tracing::warn!(
                    consumer = "messages",
                    "a window answered from the message cache could not be refreshed; it \
                     stands until the next read"
                );
                return;
            }
        };
        pending.compare(Upstream::of(&read.messages, !read.exhausted));
        if let Some(fill) = fill {
            fill.offer_recent_dated(&read);
        }
        // A read without the threads' replies never takes the place of a window that has them.
        if !crate::recent_view::replies_apart(&state, &channel) {
            state.live.recent().record_as_of(
                &channel,
                &read.messages,
                limit,
                mark,
                read.as_of.as_deref(),
            );
        }
        let mut messages = read.messages;
        stamp(&state, &mut messages);
        crate::noise::filter_for(&state, &channel)
            .await
            .mark(&mut messages);
        state
            .read_ahead
            .remember(&channel, None, &messages, fetch_began);
    })));
}

/// [`messages_for`]. With `look_further`, a read for one message ([`Wants::Message`]) that the
/// window does not hold leaves its shadow evaluation uncompared and hands it back, noted, for the
/// caller to compare with what it finds where it looks next (`#319 slack-reply-by-id`).
async fn read_window(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    limit: Option<u16>,
    wants: Wants,
    look_further: bool,
) -> Result<(Window, Option<crate::cache::HeldShadow>), OpError> {
    let channel = allowed(state, channel_id).await?;
    // Clamped once: the size fetched, the size `crate::recent` records, and the size speech
    // preparation compares a remembered window against (`crate::read_ahead`) are one number.
    let limit = window_limit(state, limit);
    // Before the fetch, not after, like the mark below: see `ReadAhead::remember`.
    let fetch_began = std::time::Instant::now();
    // `#210 voice-catchup-speed`. Every read of a channel's newest messages is the newest copy of
    // it, whoever asked: kept raw, before anything below prepares it, with the pushes that arrived
    // while it ran applied again on top. See `crate::recent`.
    let mark = state.live.recent().mark(&channel.id);
    // `#384 cache-serve`: with serving on, the evaluation is awaited, briefly, where the
    // shadow was begun — the same evaluation, decided by the same rule — and a window it
    // serves is answered from the cache at once, with its refresh reading upstream behind it.
    // Anything else falls through with the ask's shadow in hand, exactly as before.
    let (shadow, served) = match state
        .message_cache
        .try_serve(
            &channel.id,
            wants.ask(usize::from(limit)),
            // A window carries no thread count, and this read is unfiltered.
            &Excluded::default(),
            || crate::recent::live_fed(state, &channel.id),
        )
        .await
    {
        ServeOutcome::Served(answer) => (None, Some(answer)),
        ServeOutcome::NotServed(shadow) => (shadow, None),
    };
    if let Some(answer) = served {
        let ServedAnswer { view, pending } = *answer;
        let (raw, as_of) = served_messages(&view);
        // The test credential takes no refresh claim (`#2846
        // serve-off-upstream-first`): holding it would starve an owner
        // read of the same window of its background correction.
        let claim = (caller != crate::auth::Scope::TestRead)
            .then(|| {
                state
                    .message_cache
                    .claim_refresh(RefreshKey::window(channel.id.clone(), limit))
            })
            .flatten();
        if let Some(claim) = claim {
            spawn_window_refresh(
                state.clone(),
                caller,
                channel.id.clone(),
                limit,
                claim,
                pending,
            );
        }
        // As an upstream window is prepared below, minus what only a real fetch earns: nothing
        // is recorded as the newest copy read, nor remembered for speech — the refresh does
        // both when it lands, from the provider's own answer.
        let mut messages = raw;
        stamp(state, &mut messages);
        crate::noise::filter_for(state, &channel.id)
            .await
            .mark(&mut messages);
        return Ok((
            Window {
                channel,
                messages,
                limit,
                as_of,
                pending: false,
            },
            None,
        ));
    }
    // `#649 voice-agent-tools`: a voice agent's read (a digest, a lookup by id) is answered from the
    // message cache at once, dated by its last listing, with the recent read behind it. Its size is
    // what it holds, never what was asked, so it never claims to be the whole channel.
    // `#2280` S3: a digest takes the same branch for every caller — a held window
    // answered dated and pending, never awaiting the provider read it stands in for.
    // The read behind it runs under the server's refresher grant
    // (`#2846 serve-off-upstream-first`); the test credential starts none.
    let digest_cache_first = matches!(wants, Wants::Window(Consumer::Digest));
    if tool_read() || digest_cache_first {
        // An empty set: this window serves neither the copy's counts nor
        // its doubt, and whoever classes the rows does it afterwards.
        if let Some(copy) = cached_window(state, &channel.id, limit, &Excluded::default())
            .await
            .filter(|copy| !copy.messages.is_empty())
        {
            // The evaluation is compared with the read behind this
            // answer when it lands, as a served answer's is: dropped
            // here, it would race that read's own fill and count late.
            let pending = shadow.map(|shadow| shadow.into_pending());
            let done = refresh_behind(state, caller, &channel.id);
            if let (Some(pending), Some(mut done)) = (pending, done) {
                let state = state.clone();
                let channel_id = channel.id.clone();
                drop(tokio::spawn(async move {
                    if done.wait_for(|over| *over).await.is_ok() {
                        if let Some(held) = state.live.recent().snapshot(&channel_id).held {
                            if held.limit >= limit {
                                pending.compare(Upstream::of(&held.messages, !held.whole));
                                return;
                            }
                        }
                    }
                    drop(pending);
                }));
            }
            crate::cache_first::note(crate::cache_first::Source::CacheFirst);
            let mut messages = copy.messages;
            stamp(state, &mut messages);
            crate::noise::filter_for(state, &channel.id)
                .await
                .mark(&mut messages);
            let held = u16::try_from(messages.len()).unwrap_or(u16::MAX);
            return Ok((
                Window {
                    channel,
                    messages,
                    limit: held,
                    as_of: copy.checked_ms.map(crate::clock::iso_from_ms),
                    pending: true,
                },
                None,
            ));
        }
    }
    let fill = state.message_cache.begin_foreground(caller, &channel.id);
    let read = crate::recent_view::read(state, &channel.id, limit).await?;
    // Before the read is offered, so the shadow knows which offers are this read's own.
    let mut held = None;
    if let Some(shadow) = shadow {
        let upstream = Upstream::of(&read.messages, !read.exhausted);
        match &wants {
            Wants::Message(_, id)
                if look_further && !read.messages.iter().any(|message| message.id == *id) =>
            {
                held = Some(shadow.hold(upstream));
            }
            _ => shadow.compare(upstream),
        }
    }
    if let Some(fill) = fill {
        fill.offer_recent_dated(&read);
    }
    // A read without the threads' replies never takes the place of a window that has them.
    if !crate::recent_view::replies_apart(state, &channel.id) {
        state.live.recent().record_as_of(
            &channel.id,
            &read.messages,
            limit,
            mark,
            read.as_of.as_deref(),
        );
    }
    let mut messages = read.messages;
    stamp(state, &mut messages);
    // `#196 auto-read-noise`. Decided HERE, on every read, from the text as it now stands — never
    // recorded — so every caller of this function (the digest, the to-do list, a lookup by id,
    // bankruptcy) sees the same answer the page does. See `crate::noise`.
    crate::noise::filter_for(state, &channel.id)
        .await
        .mark(&mut messages);
    // `#191 read-aloud-first-lag`: a speech preparation in the next few seconds reads these
    // rather than fetching the same window again.
    state
        .read_ahead
        .remember(&channel.id, None, &messages, fetch_began);
    Ok((
        Window {
            channel,
            messages,
            limit,
            as_of: read.as_of,
            pending: false,
        },
        held,
    ))
}

/// How many messages [`messages`] asks the chat backend for, given what the caller asked for.
///
/// Clamped to Discord's own ceiling, not merely to the configured one. Nothing in
/// `Config::from_toml_and_env` stops an operator writing `max_fetch_limit = 200`, but both the
/// real client and the fake clamp the request to 100 — so comparing against the unclamped
/// number would report a FULL 100-message window as the whole channel.
///
/// Public so speech preparation can tell whether another preparation's window was at least as
/// wide as the one it would have fetched itself (`crate::read_ahead::messages_for_speech`).
#[must_use]
pub fn window_limit(state: &AppState, limit: Option<u16>) -> u16 {
    state
        .effective_limit(limit)
        .min(crate::discord::http::DISCORD_MAX_LIMIT)
}

/// One message of an allowlisted channel as the message cache holds it whole, stamped as a fetched
/// one is, for a caller a page may be answered from the cache for; `None` when the cache does not
/// hold it (or may not answer this caller), and the caller reads it upstream. `#622
/// cache-first-reads`; see [`crate::cache::sink::Sink::held_messages`].
///
/// # Errors
///
/// [`OpError::UnknownChannel`] for a channel outside the allowlist.
pub async fn held_message(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    message_id: &str,
    thread: Option<&str>,
) -> Result<Option<Message>, OpError> {
    let channel = allowed(state, channel_id).await?;
    let _ = caller;
    let mut held: Vec<Message> = state
        .message_cache
        .held_messages(&channel.id, thread, &[message_id.to_owned()])
        .await
        .into_values()
        .collect();
    stamp(state, &mut held);
    crate::noise::filter_for(state, &channel.id)
        .await
        .mark(&mut held);
    Ok(held.pop())
}

/// The messages of an allowlisted channel this server's copy holds whole,
/// of the ids asked for, in the order they were asked for and each once.
/// `#3510 discord-short-links`: the rows behind a render-stamp catch-up,
/// answered from the copy alone with no upstream call, as an `around`
/// read is. An id the copy lacks is absent rather than fetched, because
/// a page asking about its own held rows must not become a way to read
/// the provider by id in bulk. Explicit ids are an explicit ask, so a
/// system or transcript row answers as [`message_by_id`] answers it; the
/// page only ever asks about rows a read already gave it.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] for a channel outside the allowlist.
pub async fn held_bodies(
    state: &AppState,
    channel_id: &str,
    message_ids: &[String],
) -> Result<(ChannelInfo, Vec<Message>), OpError> {
    let channel = allowed(state, channel_id).await?;
    let mut held = state
        .message_cache
        .held_messages(&channel.id, None, message_ids)
        .await;
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut messages: Vec<Message> = message_ids
        .iter()
        .filter(|id| seen.insert(id.as_str()))
        .filter_map(|id| held.remove(id))
        .collect();
    stamp(state, &mut messages);
    crate::noise::filter_for(state, &channel.id)
        .await
        .mark(&mut messages);
    Ok((channel, messages))
}

/// One message in full, by id, within the recent window. Read scope.
///
/// On a provider that looks messages up by id itself ([`looks_up_by_ids`]), anywhere in the
/// channel: one lookup, and the window only when the lookup did not see the id.
///
/// `#319 slack-reply-by-id`. A reply in a thread is not among a channel's own messages on every
/// provider: Slack's history holds no reply, so a lookup there proves a reply absent although the
/// digest, the to-do list and the catch-up all listed it. When neither the lookup nor the window
/// has the id, it is looked for once more in the thread this server already knows it to be a
/// reply in ([`known_thread`]): one read of that thread. With no thread known nothing more is read,
/// and the answer is [`OpError::UnknownMessage`] as before.
///
/// # Errors
///
/// [`OpError::UnknownChannel`], [`OpError::UnknownMessage`] when the id is not in the fetched
/// window (or the provider proved it absent) and is not a reply in a thread this server knows of,
/// or [`OpError::Chat`].
pub async fn message_by_id(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    message_id: &str,
    limit: Option<u16>,
) -> Result<(ChannelInfo, Message), OpError> {
    message_by_id_for(
        state,
        caller,
        channel_id,
        message_id,
        limit,
        Consumer::MessageById,
    )
    .await
}

/// [`message_by_id`], shadowed for `consumer` ([`crate::cache::shadow`]).
async fn message_by_id_for(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    message_id: &str,
    limit: Option<u16>,
    consumer: Consumer,
) -> Result<(ChannelInfo, Message), OpError> {
    // remote-ops-audit W11 `#287 bulk-reads`. A provider that looks messages up by id itself
    // answers for this one exactly, wherever it is in the channel; any other is read for the recent
    // window, as before.
    let wanted = MessageId(message_id.to_owned());
    // A read that did not find the id leaves its shadow evaluation uncompared (`held`): the answer
    // the request gives may yet come from the thread below.
    let (channel, held) =
        if configured(state, channel_id).is_ok_and(|channel| looks_up_by_ids(state, &channel.id)) {
            let channel = allowed(state, channel_id).await?;
            let shadow = state.message_cache.shadow(
                &channel.id,
                Ask::Message {
                    consumer,
                    id: wanted.clone(),
                },
                &Excluded::default(),
                || crate::recent::live_fed(state, &channel.id),
            );
            let looked = lookup_messages(
                state,
                caller,
                &channel,
                None,
                &[message_id.to_owned()],
                limit,
                shadow.map(|shadow| (wanted.clone(), shadow)),
                true,
            )
            .await?;
            if let Some(message) = looked.messages.into_iter().next().flatten() {
                return Ok((channel, message));
            }
            (channel, looked.unanswered)
        } else {
            let (window, held) = read_window(
                state,
                caller,
                channel_id,
                limit,
                Wants::Message(consumer, wanted.clone()),
                true,
            )
            .await?;
            if let Some(message) = window.messages.into_iter().find(|m| m.id == wanted) {
                return Ok((window.channel, message));
            }
            (window.channel, held)
        };
    let Some(thread) = known_thread(state, &channel.id, &wanted).await else {
        if let Some(held) = held {
            held.nothing_more();
        }
        return Err(OpError::UnknownMessage);
    };
    // A thread this server was told of rather than one the caller chose: a read of it that finds
    // nothing there, or refuses the id for it, is the same answer the channel gave. The read above
    // was already shadowed for this ask, so this one is not counted again: what it finds is what
    // that evaluation is compared with, the answer the request gives. A provider that looks
    // messages up by id answers a reply missing from the thread as an unknown message: the same
    // answer, so a deleted reply the cache would have served still counts as a row upstream no
    // longer lists.
    let absent = |error: &OpError| match error {
        OpError::UnknownMessage => true,
        OpError::Chat(error) => matches!(
            error.cause(),
            ChatError::Status { status: 404, .. } | ChatError::Refused(_)
        ),
        _ => false,
    };
    match message_in_thread(state, caller, channel, message_id, limit, &thread, None).await {
        Err(error) if absent(&error) => {
            if let Some(held) = held {
                held.nothing_more();
            }
            Err(OpError::UnknownMessage)
        }
        Ok((channel, message)) => {
            if let Some(held) = held {
                held.found(Upstream::of(std::slice::from_ref(&message), true));
            }
            Ok((channel, message))
        }
        failed => failed,
    }
}

/// The thread this server already knows `id` to be a reply in, in `channel`, when it knows one.
/// `#319 slack-reply-by-id`.
///
/// Asked only once a read of the channel has not found the id, and it reads nothing upstream:
/// the channel's held recent window ([`crate::recent`], what the digest, the to-do list and the
/// catch-up were drawn from, with the replies pushed since), what speech preparation fetched in the
/// last half minute ([`crate::read_ahead`]), and then the store, whose pins and bookmark keep the
/// thread of the message they name. A thread's root is not a reply in it: it is one of the
/// channel's own messages, and the read that missed it already answered for it.
async fn known_thread(state: &AppState, channel: &ChannelId, id: &MessageId) -> Option<String> {
    let reply_in = |message: &Message| message.reply_thread().map(str::to_owned);
    let held = state.live.recent().snapshot(channel).held;
    if let Some(thread) = held
        .as_ref()
        .and_then(|held| held.messages.iter().find(|message| message.id == *id))
        .and_then(reply_in)
    {
        return Some(thread);
    }
    if let Some(thread) = state
        .read_ahead
        .recall(channel, None, std::slice::from_ref(&id.0))
        .get(id.as_str())
        .and_then(reply_in)
    {
        return Some(thread);
    }
    // A store that is absent or failing knows nothing: the read answers as it did without it.
    if let Ok(pins) = state.store.pins(channel).await {
        if let Some(thread) = pins
            .pins
            .iter()
            .map(|pin| &pin.snapshot)
            .find(|pin| pin.message_id == *id && !pin.thread_root)
            .and_then(|pin| pin.thread_id.clone())
        {
            return Some(thread);
        }
    }
    let bookmark = state.store.bookmark(channel).await.ok()?;
    bookmark
        .anchor
        .filter(|anchor| anchor.message_id == *id)
        .and_then(|anchor| anchor.thread_id)
}

/// Look up a message within an explicitly selected thread, or the ordinary channel window.
///
/// The parent channel allowlist is checked before the backend verifies thread membership. Without
/// a thread, [`message_by_id`], which also finds a reply in a thread this server knows of.
pub async fn message_by_id_scoped(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    message_id: &str,
    limit: Option<u16>,
    thread_id: Option<&str>,
) -> Result<(ChannelInfo, Message), OpError> {
    message_by_id_scoped_for(
        state,
        caller,
        channel_id,
        message_id,
        limit,
        thread_id,
        Some(Consumer::MessageById),
    )
    .await
}

/// [`message_by_id_scoped`], shadowed for `consumer`, or, inside a thread, not at all with `None`
/// ([`crate::cache::shadow`]).
async fn message_by_id_scoped_for(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    message_id: &str,
    limit: Option<u16>,
    thread_id: Option<&str>,
    consumer: Option<Consumer>,
) -> Result<(ChannelInfo, Message), OpError> {
    let Some(thread_id) = thread_id else {
        let consumer = consumer.unwrap_or(Consumer::MessageById);
        return message_by_id_for(state, caller, channel_id, message_id, limit, consumer).await;
    };
    let channel = allowed(state, channel_id).await?;
    message_in_thread(
        state, caller, channel, message_id, limit, thread_id, consumer,
    )
    .await
}

/// `message_id` in `thread_id` of `channel`, which the caller has checked against the allowlist;
/// shadowed for `consumer`, or not at all with `None` ([`crate::cache::shadow`]).
async fn message_in_thread(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: ChannelInfo,
    message_id: &str,
    limit: Option<u16>,
    thread_id: &str,
    consumer: Option<Consumer>,
) -> Result<(ChannelInfo, Message), OpError> {
    validate_thread_id(thread_id)?;
    let wanted = MessageId(message_id.to_owned());
    let shadow = consumer.and_then(|consumer| {
        let ask = Ask::Message {
            consumer,
            id: wanted.clone(),
        };
        state
            .message_cache
            .shadow(&channel.id, ask, &Excluded::default(), || {
                crate::recent::live_fed(state, &channel.id)
            })
    });
    if looks_up_by_ids(state, &channel.id) {
        let looked = lookup_messages(
            state,
            caller,
            &channel,
            Some(thread_id),
            &[message_id.to_owned()],
            limit,
            shadow.map(|shadow| (wanted, shadow)),
            false,
        )
        .await?;
        let message = looked
            .messages
            .into_iter()
            .next()
            .flatten()
            .ok_or(OpError::UnknownMessage)?;
        return Ok((channel, message));
    }
    let fill = state.message_cache.begin_foreground(caller, &channel.id);
    let mut message = state
        .chat
        .fetch_thread_message(&channel.id, thread_id, &wanted)
        .await?;
    if let Some(shadow) = shadow {
        shadow.compare(Upstream::of(std::slice::from_ref(&message), true));
    }
    if let Some(fill) = fill {
        fill.offer_single(&message, thread_id);
    }
    stamp(state, std::slice::from_mut(&mut message));
    crate::noise::filter_for(state, &channel.id)
        .await
        .mark(std::slice::from_mut(&mut message));
    Ok((channel, message))
}

/// Whether `channel`'s provider looks several of its messages up by id itself. remote-ops-audit
/// W11 `#287 bulk-reads`.
///
/// A provider that does not is asked exactly what it was asked before lookups by id existed: one
/// `fetch_thread_message` per id, or the recent window. Each caller keeps its own way of making
/// those reads for it, because each has something the trait's default cannot know about: speech
/// preparation's bound on thread lookups in flight across every preparation, a summary's parts
/// read one after another, and a window that is shared, recorded and remembered for the next read.
#[must_use]
pub fn looks_up_by_ids(state: &AppState, channel: &ChannelId) -> bool {
    state.chat.read_caps(channel).by_ids == crate::chat::Support::Native
}

/// What [`lookup_messages`] found, and what finding it took.
#[derive(Debug)]
pub struct Looked {
    /// One answer per id asked for, in the order asked: the message, prepared as every read is
    /// (stamped, and marked for noise), or `None` where it is not.
    pub messages: Vec<Option<Message>>,
    /// Upstream reads made: the lookup itself, and one for each id it did not see.
    pub reads: usize,
    /// The shadow evaluation of the id the lookup did not find, when the caller asked to look
    /// further: noted, uncompared, for the caller to compare with what it finds next.
    pub unanswered: Option<crate::cache::HeldShadow>,
}

/// `ids` of `channel`, or of one `thread` of it, in one [`crate::chat::ChatClient::fetch_messages`]
/// call. remote-ops-audit W11 `#287 bulk-reads`.
///
/// For a provider that [`looks_up_by_ids`]; the caller has checked `channel` against the
/// allowlist. An id the provider PROVED absent answers `None`. An id it did not see
/// ([`crate::chat::Lookup::Unseen`]) is looked up the way it was before this lookup existed: in a
/// thread with `fetch_thread_message`, whose failure fails the lookup as it always did, and among
/// the channel's own messages in the recent window ([`messages`]), where it may be `None` as it
/// always could be. So no answer is less than it was before, and none older.
///
/// `caller` is the scope of whoever asked, as for [`messages`]: what the lookup found is offered to
/// the message cache under its grant, rows only ([`crate::cache::observe::looked_up`]). `shadow`,
/// when given, is the evaluation of what the message cache would have answered for one of `ids`
/// (`#208 persistent-cache`, [`crate::cache::shadow`]): it is handed what the provider answered for
/// that id as soon as the provider has: the message it found, or nothing at all where it proved
/// there is none; for an id it did not see, what the read that looks it up instead found. With
/// `look_further`, the caller looks for an id neither finds somewhere else afterwards (the thread
/// the server knows it to be a reply in, `#319 slack-reply-by-id`): such an id's evaluation is
/// handed back noted and uncompared in [`Looked::unanswered`], for the caller to compare with the
/// answer it ends up giving.
///
/// # Errors
///
/// [`OpError::Chat`] for an invalid thread id, a failed read, or a lookup that answered for ids it
/// was not asked; the errors of [`messages`].
#[allow(clippy::too_many_arguments)]
pub async fn lookup_messages(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelInfo,
    thread: Option<&str>,
    ids: &[String],
    limit: Option<u16>,
    shadow: Option<(MessageId, crate::cache::Shadowed)>,
    look_further: bool,
) -> Result<Looked, OpError> {
    use crate::chat::Lookup;

    if let Some(thread) = thread {
        validate_thread_id(thread)?;
    }
    let wanted: Vec<MessageId> = ids.iter().map(|id| MessageId(id.clone())).collect();
    // `#208 persistent-cache`: begun before the lookup, under the caller's grant, as every fill is.
    let fill = state.message_cache.begin_foreground(caller, &channel.id);
    let answers = state
        .chat
        .fetch_messages(&channel.id, thread, &wanted)
        .await?;
    if answers.len() != wanted.len() {
        return Err(ChatError::Shape(format!(
            "a lookup of {} messages by id answered {}",
            wanted.len(),
            answers.len()
        ))
        .into());
    }
    // Compared before anything this lookup reads is offered to the cache, as every shadowed read
    // is. An id the provider did not see waits for the read that looks it up instead.
    let mut shadow = shadow;
    let mut unanswered = None;
    if let Some((shadowed, evaluation)) = shadow.take() {
        match wanted
            .iter()
            .position(|id| *id == shadowed)
            .map(|at| &answers[at])
        {
            Some(Lookup::Found(message)) => {
                evaluation.compare(Upstream::of(std::slice::from_ref(message), true));
            }
            Some(Lookup::Absent) if look_further => {
                unanswered = Some(evaluation.hold(Upstream::of(&[], false)));
            }
            Some(Lookup::Absent) => evaluation.compare(Upstream::of(&[], false)),
            Some(Lookup::Unseen) => shadow = Some((shadowed, evaluation)),
            None => drop(evaluation),
        }
    }
    let mut reads = 1;
    let mut window: Option<Vec<Message>> = None;
    let mut answered = Vec::with_capacity(wanted.len());
    // Which answers came from the lookup or a thread read, and so still need preparing: the
    // window's were prepared by `messages`.
    let mut unprepared = Vec::new();
    for (id, answer) in wanted.iter().zip(answers) {
        let message = match answer {
            Lookup::Found(message) => {
                if message.id != *id {
                    return Err(ChatError::Shape(
                        "a lookup by id answered with a different message".to_owned(),
                    )
                    .into());
                }
                unprepared.push(answered.len());
                Some(*message)
            }
            Lookup::Absent => None,
            Lookup::Unseen => match thread {
                Some(thread) => {
                    reads += 1;
                    unprepared.push(answered.len());
                    let message = state
                        .chat
                        .fetch_thread_message(&channel.id, thread, id)
                        .await?;
                    if let Some(evaluation) = shadow_for(&mut shadow, id) {
                        evaluation.compare(Upstream::of(std::slice::from_ref(&message), true));
                    }
                    Some(message)
                }
                None => {
                    if window.is_none() {
                        reads += 1;
                        window = Some(
                            messages(state, caller, channel.id.as_str(), limit)
                                .await?
                                .messages,
                        );
                    }
                    if let (Some(evaluation), Some(window)) =
                        (shadow_for(&mut shadow, id), window.as_deref())
                    {
                        let upstream = Upstream::of(window, true);
                        if look_further && !window.iter().any(|message| message.id == *id) {
                            unanswered = Some(evaluation.hold(upstream));
                        } else {
                            evaluation.compare(upstream);
                        }
                    }
                    window
                        .as_ref()
                        .and_then(|window| window.iter().find(|m| m.id == *id))
                        .cloned()
                }
            },
        };
        answered.push(message);
    }
    // `#208 persistent-cache`. What the lookup and the thread reads found, raw, before anything
    // prepares it, and once every shadowed comparison is made. The window's rows were offered by
    // the read that took it.
    if let Some(fill) = fill {
        let found: Vec<Message> = unprepared
            .iter()
            .filter_map(|&index| answered[index].clone())
            .collect();
        fill.offer_looked_up(&found, thread);
    }
    if !unprepared.is_empty() {
        let filter = crate::noise::filter_for(state, &channel.id).await;
        for index in unprepared {
            if let Some(message) = answered[index].as_mut() {
                stamp(state, std::slice::from_mut(message));
                filter.mark(std::slice::from_mut(message));
            }
        }
    }
    Ok(Looked {
        messages: answered,
        reads,
        unanswered,
    })
}

/// The shadow evaluation waiting in `shadow`, taken when it is the one for `id`.
fn shadow_for(
    shadow: &mut Option<(MessageId, crate::cache::Shadowed)>,
    id: &MessageId,
) -> Option<crate::cache::Shadowed> {
    if shadow.as_ref().is_some_and(|(shadowed, _)| shadowed == id) {
        shadow.take().map(|(_, evaluation)| evaluation)
    } else {
        None
    }
}

/// Browse a channel or its threads through the provider's own pagination contract.
///
/// Unfiltered by class (`#3453`): catchup and recap call this, and each owns
/// what it may see — catchup always leaves infrastructure out, recap honours
/// its flag (`#3468`) and teaches every page this returns. The raw route
/// reads through [`timeline_classed`].
///
/// `request.after` is the PAGE-VISIBLE forward cursor, vibe-talk's envelope around either the
/// backend's own cursor or a generic position; see [`crate::timeline_forward`]. It is unwrapped
/// here, so a backend only ever sees a cursor it issued, and every newest page and delta leaves
/// with a fresh envelope in `next_after`. A `before` page leaves without one: it says nothing about
/// the newest end. `#203 incremental-refresh`.
///
/// `caller` is the scope of whoever asked, as for [`messages`].
///
/// # Errors
///
/// [`OpError::UnknownChannel`]; [`OpError::CursorMismatch`] for a forward cursor issued for any
/// other channel, view or thread, checked before anything is read; [`OpError::Chat`], including
/// [`ChatError::CursorExpired`] for one the backend can no longer answer for.
pub async fn timeline(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    request: &crate::threads::TimelineRequest,
) -> Result<(ChannelInfo, crate::threads::TimelinePage), OpError> {
    let checked = check_timeline(state, channel_id, request).await?;
    // An empty set, explicitly: the internal callers want the whole file's
    // rows and cursors and gate them afterwards (`#3468`), and none of them
    // serves this page's own counts or sentences, which are what the set
    // would have decided.
    timeline_counted(state, caller, request, checked, &Excluded::default()).await
}

/// [`timeline`] for the raw route, with one classification carried through
/// the whole request (`#3470`).
///
/// The view is resolved before the copy is asked anything, because by the
/// time a cache answer comes back its counts are already numbers and its
/// shortfalls are already sentences: `has_threads`, a proven-empty thread
/// list, the unlisted count and All's bounded, short, unproven and
/// outside-root threads all have to describe what this reader may see.
/// That set holds transcripts always, and system threads with their
/// roots unless `show_system`, which is exactly
/// [`crate::classification::Classification::excluded`].
///
/// The rows stay raw. Cursors and `has_more` describe the unfiltered
/// stretch on purpose, so the route drops hidden rows once this read
/// has minted them. What the page itself proves is taught to the same
/// classification afterwards — a thread detail from its held root as
/// well, and what a provider counted its `has_threads` and All notice
/// from, which the page now carries as structured evidence (`#3470` cold
/// review) — and the counts are then recounted from that taught view, so
/// a sole weekly thread doesn't answer no rows beside `has_threads: true`
/// and a first sight agrees with itself. A bridge can't name what it
/// counted, so its recount falls back to the copy beside the page's own
/// rows; an ordinary thread off the page that the copy doesn't hold is
/// the residual #3470 names. The page is stamped last, so the route loads
/// nothing twice and the read that first meets an owner's reply still
/// answers with it.
///
/// Cursors are checked before the classification is resolved, so a
/// refused request records nothing. The test credential records nothing
/// either, before or after.
///
/// # Errors
///
/// As [`timeline`], plus the store's own error where a configured store
/// can't answer the classification.
pub(crate) async fn timeline_classed(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    request: &crate::threads::TimelineRequest,
    show_system: bool,
) -> Result<
    (
        ChannelInfo,
        crate::threads::TimelinePage,
        crate::classification::Classification,
    ),
    OpError,
> {
    let checked = check_timeline(state, channel_id, request).await?;
    let writes = Writes::for_caller(caller);
    let mut classification = resolved_classification(state, &checked.channel.id, writes).await?;
    let excluded = classification.excluded(show_system);
    let (channel, mut page) = timeline_counted(state, caller, request, checked, &excluded).await?;
    // A thread detail may reach neither its root nor the owner's reply,
    // so it classes from the copy's held rows beside the page.
    teach_request_page(
        state,
        &channel.id,
        &mut classification,
        request,
        &page,
        writes,
    )
    .await?;
    recount_page(
        state,
        &channel.id,
        request.view,
        &excluded,
        &classification,
        show_system,
        &mut page,
    )
    .await;
    noise_for(state, &channel.id, &classification)
        .await
        .mark(&mut page.messages);
    classification.stamp_page(&mut page);
    Ok((channel, page, classification))
}

/// Recount `has_threads` and All's shortfall notice from the taught view
/// (`#3470` cold review).
///
/// A provider page counted before this server classed anything in it, and
/// a copy answer counted before the page taught the view what it carried,
/// so neither number can stand as read. The evidence is the union of what
/// the provider said it counted, what the page itself shows, and what the
/// copy holds for this view; a thread detail needs that last term, since
/// it knows only its own thread. Threads past a merged list's cursor stay
/// counted where nobody named them, because a cursor there really does
/// name threads past it. `has_more` alone doesn't: a miss has more
/// because nothing proves it empty, and a hidden-only forum's miss said
/// the channel had threads while its own summary counted none. Nothing
/// here touches cursors, `has_more`, or a notice that isn't a counted
/// shortfall.
async fn recount_page(
    state: &AppState,
    channel: &ChannelId,
    view: crate::threads::TimelineView,
    counted_with: &Excluded,
    classification: &crate::classification::Classification,
    show_system: bool,
    page: &mut crate::threads::TimelinePage,
) {
    let excluded = classification.excluded(show_system);
    if let Some(shortfall) = &page.flat_shortfall {
        let kept = |ids: &[String]| {
            ids.iter()
                .filter(|id| !excluded.contains_thread(id))
                .count()
        };
        page.notice = crate::threads::flat_notice(
            shortfall.cap,
            kept(&shortfall.long) + shortfall.long_anonymous,
            kept(&shortfall.unread) + shortfall.unread_anonymous,
        );
    }
    if page.counted_threads.is_none() && excluded.is_empty() && excluded == *counted_with {
        return;
    }
    // An empty basis beside a selected thread outside Thread is a channel
    // narrowed to one conversation. An empty scan or inventory isn't: the
    // copy may still hold older threads, so it gets its term below.
    if page
        .counted_threads
        .as_ref()
        .is_some_and(|counted| counted.is_empty())
        && view != crate::threads::TimelineView::Thread
        && page.thread.is_some()
    {
        page.has_threads = false;
        return;
    }
    // A channel narrowed to one conversation has no child threads, and a
    // copy answer for one names no counted list to say so with.
    if page.counted_threads.is_none()
        && !page.has_threads
        && view != crate::threads::TimelineView::Thread
        && page.thread.is_some()
        && excluded == *counted_with
    {
        return;
    }
    let summary_visible = |summary: &crate::threads::ThreadSummary| {
        !excluded.covers(
            Some(&summary.id),
            summary.root.as_ref().map_or("", |root| root.id.as_str()),
        )
    };
    let page_says = page.counted_threads.iter().flatten().any(&summary_visible)
        || page.threads.iter().any(&summary_visible)
        || (view == crate::threads::TimelineView::Thread
            && page.thread.iter().any(&summary_visible))
        || page.messages.iter().any(|message| {
            message.thread.as_ref().is_some_and(|thread| {
                (!thread.is_root || thread.reply_count.unwrap_or(0) > 0)
                    && !excluded.excludes_message(message)
            })
        });
    let copy_says = state
        .message_cache
        .thread_totals(channel, excluded)
        .await
        .is_some_and(|(total, _)| total > 0);
    // A cursor beside the claim, never the claim alone. Only a merged
    // list needs this term — a stale list with more below it already
    // shows visible threads, since its limit applies after the excluded
    // set, and a provider page carries counted threads — and a cursor is
    // exactly what a merged list has.
    let past_cursor = page.counted_threads.is_none()
        && view == crate::threads::TimelineView::Threads
        && page.has_more
        && page.next_before.is_some();
    page.has_threads = page_says || copy_says || past_cursor;
}

/// A timeline request whose channel and cursors have been checked, so
/// nothing that records a classification runs for a request this server
/// is about to refuse.
struct CheckedTimeline {
    channel: ChannelInfo,
    resumed: Option<crate::timeline_forward::Forward>,
    served_below: Option<crate::timeline_served::Below>,
}

async fn check_timeline(
    state: &AppState,
    channel_id: &str,
    request: &crate::threads::TimelineRequest,
) -> Result<CheckedTimeline, OpError> {
    use crate::timeline_forward as forward;
    let channel = allowed(state, channel_id).await?;
    request.one_direction()?;
    let thread = request.thread_id.as_deref();
    let resumed = request
        .after
        .as_deref()
        .map(|raw| forward::decode(raw, &channel.id, request.view, thread))
        .transpose()
        .map_err(|_| OpError::CursorMismatch)?;
    // `#510 cache-serve-every-read`: a step back from a page answered from the cache, whose
    // cursor this server minted. A backend's own cursor is handed to it untouched.
    let served_below = request
        .before
        .as_deref()
        .map(|raw| crate::timeline_served::decode(raw, &channel.id, request.view, thread))
        .transpose()
        .map_err(|_| OpError::CursorMismatch)?
        .flatten();
    Ok(CheckedTimeline {
        channel,
        resumed,
        served_below,
    })
}

/// The timeline read itself, with `excluded` deciding what the copy may
/// count and say and nothing about which rows it hands back. See
/// [`timeline_classed`] for why the rows and cursors stay raw, and
/// [`timeline`] for who passes an empty set.
async fn timeline_counted(
    state: &AppState,
    caller: crate::auth::Scope,
    request: &crate::threads::TimelineRequest,
    checked: CheckedTimeline,
    excluded: &Excluded,
) -> Result<(ChannelInfo, crate::threads::TimelinePage), OpError> {
    use crate::timeline_forward::{self as forward, Forward};
    let CheckedTimeline {
        channel,
        resumed,
        served_below,
    } = checked;
    let thread = request.thread_id.as_deref();
    // Before the fetch, not after: see `ReadAhead::remember`.
    let mut fetch_began = std::time::Instant::now();
    let timeline_read = if request.before.is_some() {
        crate::cache::observe::TimelineRead::Before
    } else if resumed.is_some() {
        crate::cache::observe::TimelineRead::Forward
    } else {
        crate::cache::observe::TimelineRead::Newest
    };
    // Only a newest page: what a page answered from the cache stands in for while upstream is
    // read behind it. A step back, and what changed since a cursor, are never answered from it.
    let newest_ask =
        (timeline_read == crate::cache::observe::TimelineRead::Newest).then(|| Ask::Timeline {
            view: request.view,
            thread: request.thread_id.clone(),
            limit: usize::from(request.limit.max(1)),
        });
    // `#384 cache-serve`: as in `read_window`, the newest page's evaluation is awaited where
    // its shadow was begun, and a page it serves is handed back at once — provisional, its
    // `as_of` the head it was served from, its backward cursor this server's own (`#510
    // cache-serve-every-read`) — with the read it stands in for refreshing it upstream in the
    // background.
    let mut shadow = None;
    if let Some(ask) = newest_ask {
        // A page served is refreshed, which compares it and corrects it: so the refresh's
        // claim is taken first (`#510 cache-serve-every-read`). Dropped unused when the page is
        // not served.
        //
        // `#611 timeline-read-failures`: a page whose read is already being refreshed is served
        // all the same when the rule serves it, and starts no second refresh: that one corrects
        // it. It used to go upstream beside the refresh, two reads of one page at once, and a
        // provider slow enough to keep the first refresh waiting failed the second as a 502.
        // `#2060` Part B, narrowed after the cold review of 19e8be93: the
        // test credential may be served here, on this timeline path only
        // (its route allowlist admits nothing else), and its served page
        // spawns no refresh (the claim below is filtered for it).
        // Not taken at all for the test credential (second cold review):
        // holding it, even filtered from spawning, would starve an owner
        // read of the same page of its background correction.
        let claim = (caller != crate::auth::Scope::TestRead)
            .then(|| {
                state.message_cache.claim_refresh(RefreshKey::timeline(
                    channel.id.clone(),
                    request.view,
                    thread,
                    request.limit,
                ))
            })
            .flatten();
        {
            match state
                .message_cache
                .try_serve(&channel.id, ask, excluded, || {
                    crate::recent::live_fed(state, &channel.id)
                })
                .await
            {
                ServeOutcome::Served(answer) => {
                    let ServedAnswer { view, pending } = *answer;
                    let (raw, as_of) = served_messages(&view);
                    // `#650 cache-first-older-reads`: no way back when the file proves nothing
                    // older exists.
                    let reaches_start = crate::cache::below::reaches_start(
                        &view.coverage,
                        &view.rows,
                        view.rows.len() >= usize::from(request.limit.max(1)),
                        request.view == crate::threads::TimelineView::Thread,
                    );
                    let next_before = (!reaches_start)
                        .then(|| {
                            crate::timeline_served::encode(&channel.id, request.view, thread, &raw)
                        })
                        .transpose()?;
                    if let Some(claim) = claim {
                        spawn_timeline_refresh(
                            state.clone(),
                            caller,
                            channel.id.clone(),
                            request.clone(),
                            claim,
                            raw.clone(),
                            pending,
                        );
                    }
                    let mut page = crate::threads::TimelinePage {
                        messages: raw,
                        has_threads: view.has_threads,
                        // `#473 replication-c7-server-versions`: as new as the latest read of
                        // the scope's newest end the file records, and proving what that read's
                        // settled stretch proved.
                        observed_ms: view
                            .head_checked_ms
                            .or(view.head.map(|head| head.head_listed_ms)),
                        settled_below_ms: view.head.map(|head| head.unsettled_from_ms),
                        // A claim that the scope's start is here only when the file's claims
                        // reach it from the oldest message (`crate::cache::below`): a claim is
                        // clipped at the cache's age limit, so with one, older history upstream
                        // is unknown to it, and the step back says, from the provider's own
                        // pages. `#650 cache-first-older-reads`: a page held whole from its start
                        // said there was more, the page at the top of its short list stepped back
                        // after every poll, and each step walked the provider to learn there was
                        // nothing.
                        has_more: next_before.is_some(),
                        next_before,
                        as_of,
                        partial: view
                            .rows
                            .iter()
                            .filter(|row| row.content_partial)
                            .map(|row| row.message.id.clone())
                            .collect(),
                        ..crate::threads::TimelinePage::default()
                    };
                    page.next_after = Some(forward::encode(
                        &channel.id,
                        request.view,
                        thread,
                        &forward::Forward::Generic(forward::position_of(&page, request.view)),
                    )?);
                    let noise = crate::noise::filter_for(state, &channel.id).await;
                    stamp(state, &mut page.messages);
                    noise.mark(&mut page.messages);
                    // Nothing remembered for speech from a served page, as for a served
                    // window: its head may be hours old, and the copies a real read fetched
                    // stand until the refresh banks its own.
                    crate::cache_first::note(crate::cache_first::Source::Cache);
                    return Ok((channel, page));
                }
                ServeOutcome::NotServed(not_served) => shadow = not_served,
            }
        }
    }
    // `#2060 vibe-talk-realistic-testing` Part B (B2): everything below
    // this line can call the chat provider -- including the live-fed
    // stand-in, whose thread-list refresh reads upstream. A test caller
    // is refused here, distinctly, rather than fetched for. (Moved
    // ahead of the stand-in by the cold review of 19e8be93.)
    if caller == crate::auth::Scope::TestRead {
        return Err(OpError::TestReadCacheOnly);
    }
    // `#614 timeline-read-failures`: the thread list and All's counts read of a live-fed channel,
    // from the cache, while an upstream read of the view answered lately or is running.
    if let Some(held) = live_fed_answer(state, caller, &channel.id, request, excluded).await {
        crate::cache_first::note(crate::cache_first::Source::LiveFed);
        return stood_in(state, channel, request, held, excluded).await;
    }
    // A step back from a served page offers each provider page it reads as it reads it.
    let fill = served_below
        .is_none()
        .then(|| state.message_cache.begin_foreground(caller, &channel.id))
        .flatten();
    // When the read began, on this server's clock: the page's version. `#473
    // replication-c7-server-versions`.
    let mut began_ms = crate::store::now_ms();
    // `#603 server-side-search`: All takes the replies of a thread the cache holds whole from
    // there, for a caller that may be answered from the cache at all; see `crate::held_replies`.
    let held: Option<std::sync::Arc<dyn crate::held_replies::HeldReplies>> = (request.view
        == crate::threads::TimelineView::Flat)
        .then(|| std::sync::Arc::clone(&state.message_cache) as _);
    // `#611 timeline-read-failures`. What the cache would stand in with for this read, should
    // upstream fail it or keep it waiting: the newest page of the view, for a caller that may be
    // answered from the cache at all. Never for a step back, whose rows lie below anything the
    // cache's newest page holds.
    let stand_in = request.before.is_none();
    let (mut page, position) = match (served_below.as_ref(), stand_in) {
        (Some(below), _) => {
            if let Some(page) =
                older_from_cache(state, caller, &channel, request, below, excluded).await?
            {
                // Noted inside, proven or partial (`#2066 vibe-talk-page-freeze`).
                return Ok((channel, page));
            }
            // `#2264 vibe-talk-all-view-older-load-stuck`: one walk of the view at a time,
            // re-listing the stretch where the copy steps from Main, the provider's own walk
            // elsewhere; no step waits for it (`#2850 older-step-no-wait`).
            let walk = match state.message_cache.relist_view(&channel.id, request.view) {
                Some(view) => OlderWalk::Relist {
                    below: below.clone(),
                    view,
                },
                None => OlderWalk::Served {
                    below: below.clone(),
                },
            };
            match older_step(state, caller, &channel.id, request, walk, held).await? {
                OlderAnswer::Page(read) => {
                    began_ms = read.began_ms;
                    fetch_began = read.fetch_began;
                    (read.page, read.position)
                }
                OlderAnswer::Relisted => {
                    if let Some(page) =
                        older_from_cache(state, caller, &channel, request, below, excluded).await?
                    {
                        return Ok((channel, page));
                    }
                    // Proven a moment ago and refused now (a drop in between): nothing is
                    // coming for this step, so the page offers its retry.
                    crate::cache_first::note(crate::cache_first::Source::OlderPending);
                    (older_fallback(request, false), None)
                }
                OlderAnswer::Pending => (older_fallback(request, true), None),
                OlderAnswer::BackedOff => (older_fallback(request, false), None),
            }
        }
        (None, true) => {
            let read = UpstreamTimeline {
                state: state.clone(),
                channel: channel.id.clone(),
                request: request.clone(),
                resumed,
                held,
                shadow: shadow.take(),
                fill,
                timeline_read,
            };
            // Off the request's task, so that it runs on, and still fills the cache, after the
            // request has been answered from the cache.
            match read_or_stand_in(state, &channel.id, request, read, excluded).await? {
                Answered::Upstream(answer) => {
                    crate::cache_first::note(crate::cache_first::Source::Upstream);
                    let answer = *answer;
                    spawn_owed_retry(state, &channel.id, request, &answer.0);
                    answer
                }
                // `#622 cache-first-reads`: versioned as of when that read began.
                Answered::Landed(landed) => {
                    crate::cache_first::note(crate::cache_first::Source::Landed);
                    let crate::cache_first::LandedRead {
                        page,
                        position,
                        began_ms: landed_ms,
                        fetch_began: landed_began,
                    } = *landed;
                    began_ms = landed_ms;
                    fetch_began = landed_began;
                    (page, position)
                }
                Answered::StandIn(page) => {
                    return stood_in(state, channel, request, page, excluded).await;
                }
            }
        }
        // `#1886` addendum-1, `#2264`: a step back at a provider cursor (no copy page to prove
        // from) gets the same one walk of the view at a time as one at a served cursor.
        (None, false) if request.before.is_some() => {
            match older_step(
                state,
                caller,
                &channel.id,
                request,
                OlderWalk::Provider,
                held,
            )
            .await?
            {
                OlderAnswer::Page(read) => {
                    began_ms = read.began_ms;
                    fetch_began = read.fetch_began;
                    (read.page, read.position)
                }
                OlderAnswer::Pending => (older_fallback(request, true), None),
                OlderAnswer::BackedOff | OlderAnswer::Relisted => {
                    (older_fallback(request, false), None)
                }
            }
        }
        (None, false) => {
            let answer = UpstreamTimeline {
                state: state.clone(),
                channel: channel.id.clone(),
                request: request.clone(),
                resumed,
                held,
                shadow: shadow.take(),
                fill,
                timeline_read,
            }
            .run()
            .await?;
            crate::cache_first::note(crate::cache_first::Source::Upstream);
            spawn_owed_retry(state, &channel.id, request, &answer.0);
            answer
        }
    };
    page.next_after = if request.before.is_some() {
        None
    } else {
        let next = match (page.next_after.take(), position) {
            (Some(own), _) => Forward::Native(own),
            (None, Some(position)) => Forward::Generic(position),
            (None, None) => Forward::Generic(forward::position_of(&page, request.view)),
        };
        Some(forward::encode(&channel.id, request.view, thread, &next)?)
    };
    version_page(
        &mut page,
        began_ms,
        timeline_read == crate::cache::observe::TimelineRead::Newest,
    );
    // One filter for the whole page, thread roots included: a root that is itself a placeholder
    // is drawn as one, in the thread list as much as in the conversation.
    let noise = crate::noise::filter_for(state, &channel.id).await;
    stamp(state, &mut page.messages);
    noise.mark(&mut page.messages);
    for summary in page.threads.iter_mut().chain(page.thread.iter_mut()) {
        if let Some(root) = &mut summary.root {
            stamp(state, std::slice::from_mut(root));
            noise.mark(std::slice::from_mut(root));
            state.read_ahead.remember(
                &channel.id,
                Some(&summary.id),
                std::slice::from_ref(root),
                fetch_began,
            );
        }
    }
    // `#191 read-aloud-first-lag`: what the page is about to draw is what it will ask to hear.
    // A delta carries only what changed, which is exactly what has to replace an older copy.
    // Not what the page took from the cache (`#603 server-side-search`): as for a served page,
    // nothing is remembered for speech that this read did not fetch.
    if page.held.is_empty() {
        state
            .read_ahead
            .remember(&channel.id, thread, &page.messages, fetch_began);
    } else {
        let held: std::collections::HashSet<&MessageId> = page.held.iter().collect();
        let fetched: Vec<Message> = page
            .messages
            .iter()
            .filter(|message| !held.contains(&message.id))
            .cloned()
            .collect();
        state
            .read_ahead
            .remember(&channel.id, thread, &fetched, fetch_began);
    }
    for gone in page.delta.iter().flat_map(|delta| &delta.deleted) {
        state.read_ahead.forget(&channel.id, gone);
    }
    Ok((channel, page))
}

/// How long a timeline read the cache can stand in for waits on upstream before the cache answers
/// it: `[message_cache] timeline_fallback_ms`, ten seconds unless set, inside the page's own twenty.
/// `#611 timeline-read-failures`: on a loaded host a read took 9-25 s and then failed, and the page
/// sat on its loading line all that while.
#[must_use]
pub fn stand_in_after(config: &crate::config::Config) -> std::time::Duration {
    std::time::Duration::from_millis(config.message_cache.timeline_fallback_ms)
}

/// How long a page's read on entering a view (`reason=enter`, a newest page) waits on upstream
/// before the cache stands in for it, when that is shorter than [`stand_in_after`]. `#617
/// cold-load-first-paint`: on a cold load of Slack's All, which the cache never serves at once, the
/// owner watched "Loading messages…" for the whole fallback while the cache held the page. Since
/// `#622 cache-first-reads` a page entering a view the cache holds anything of is answered from it at
/// once; this wait is left for one whose view the cache held nothing of when the read began.
pub const FIRST_PAINT_WAIT: std::time::Duration = std::time::Duration::from_millis(1_500);

/// The page a step back is answered with while no rows can be given yet (`#1886` addendum-1,
/// `#2264 vibe-talk-all-view-older-load-stuck`): empty, more above, the SAME cursor, marked as the
/// server's copy. `pending` when this server's one walk of the view is under way, so the page
/// waits for the stream's `older` event; not, when a failed walk backs the view off and nothing
/// is coming, so the page says the fetch failed and offers a retry.
fn older_fallback(
    request: &crate::threads::TimelineRequest,
    pending: bool,
) -> crate::threads::TimelinePage {
    crate::threads::TimelinePage {
        has_more: true,
        next_before: request.before.clone(),
        refresh_failed: Some(CACHE_FIRST.to_owned()),
        as_of: Some(crate::clock::iso_from_ms(crate::store::now_ms())),
        older_pending: pending,
        ..crate::threads::TimelinePage::default()
    }
}

/// How many provider pages one re-list below a step back reads at most (`#2264`): each is
/// [`crate::backfill::FULL_LIMIT`] rows of Main, one call, so a re-list reaches a thousand
/// messages below where it starts; one that has not found a step's worth below the page by
/// then hands the step to the provider's own walk.
pub const RELIST_PAGES: usize = 10;

/// How long a re-list waits for the cache's writer to apply what it offered before it asks the
/// file whether the step is now proven: a bound on a condition, not a budget.
const RELIST_SETTLE: std::time::Duration = std::time::Duration::from_secs(10);

/// What the one walk of a view behind a step back reads (`#2264
/// vibe-talk-all-view-older-load-stuck`).
enum OlderWalk {
    /// Re-list the stretch below a served page from `view`'s pages (Main), as chained listings,
    /// so the copy proves the step; the provider's own walk only if it still cannot.
    Relist {
        below: crate::timeline_served::Below,
        view: crate::threads::TimelineView,
    },
    /// The provider's own walk from a served page ([`step_back_from_served`]).
    Served {
        below: crate::timeline_served::Below,
    },
    /// The provider's own step at its own cursor.
    Provider,
    /// A page step at the provider's own cursor, read with the page
    /// route's own fetch (`#2851 page-route-cache-answer`): a provider
    /// that writes only `fetch_page` refuses timeline reads, and its
    /// page steps must still walk.
    Page { before: MessageId },
}

impl OlderWalk {
    fn word(&self) -> &'static str {
        match self {
            Self::Relist { .. } => "relist",
            Self::Served { .. } => "served",
            Self::Provider => "provider",
            Self::Page { .. } => "page",
        }
    }
}

/// How a walk ([`OlderWalk`]) ended.
enum WalkEnd {
    /// The stretch is re-listed: the copy answers the step now.
    Relisted,
    /// The provider's own page for the step.
    Page(Box<crate::cache_first::LandedRead>),
    /// It failed, or gave up after [`crate::cache_first::OLDER_REFUSAL_RETRIES`] refusals.
    Failed(OpError),
}

/// What one walk read, for its log line.
#[derive(Default)]
struct WalkTally {
    pages: usize,
    rows: usize,
    refusals: u32,
}

/// One message of an allowlisted channel and its neighbours in `view` (Main or Flat), from this
/// server's own copy only: at most `below` older and `above` newer messages, oldest first with the
/// target among them, a stretch the copy proves has no hole (see
/// [`crate::cache::sink::Sink::held_around`]). `#2426 vibe-talk-sparse-loading-program`, slice A.
///
/// Never a read upstream, before the answer or behind it: a target the copy does not hold is
/// answered `held: false` with no messages. (A later slice schedules a fill of it behind that
/// answer and tells the page by live event; nothing here begins one.) Every caller the route
/// admits is answered from the copy while serving is on, the read token and the test credential
/// included: the read begins no upstream work, and the test credential's read records no
/// classification either.
///
/// Classification happens here rather than in the copy (`#3453`): a set pushed down to decide
/// the rows could miss what the neighbours themselves prove, and the route would then remove
/// that target while `held` stayed true. The resolved view does go down first for
/// `has_threads` alone (`#3470`), since that count is made inside the copy's snapshot. The
/// returned messages are then taught to that same classification, along with the held roots a
/// reply in the window names but doesn't carry — a lone reply proves nothing on its own, and
/// its root may lie well below the stretch — so a hidden target answers unheld in full, which
/// is what the contract asks of a page with `held: false`. A recording read files what that
/// root proved, stale text and all, exactly as a root standing in the window already did. The
/// classification travels back, so the route still loads one per request.
///
/// The page's `next_before`, when more may be older, is this server's served cursor below the
/// oldest message returned ([`crate::timeline_served`]), so the page's own walk back continues
/// from the bottom of the answer; a walk up is another around read at the newest message returned
/// with `below` zero.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] for a channel outside the allowlist; [`OpError::Chat`] when the
/// backward cursor cannot be encoded.
pub async fn timeline_around(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    view: crate::threads::TimelineView,
    target: &MessageId,
    (below, above): (u16, u16),
    show_system: bool,
) -> Result<
    (
        ChannelInfo,
        crate::threads::TimelinePage,
        crate::contract::TimelineAround,
        crate::classification::Classification,
    ),
    OpError,
> {
    let channel = allowed(state, channel_id).await?;
    let writes = Writes::for_caller(caller);
    let mut classification = resolved_classification(state, &channel.id, writes).await?;
    let counted = classification.excluded(show_system);
    let mut held = state
        .message_cache
        .held_around(
            &channel.id,
            view,
            target.as_str(),
            (usize::from(below), usize::from(above)),
            &counted,
        )
        .await;
    stamp(state, &mut held.messages);
    let whole: Vec<Message> = held
        .messages
        .iter()
        .filter(|message| !held.partial.contains(&message.id))
        .cloned()
        .collect();
    teach_messages_with_held_roots(
        state,
        &channel.id,
        &mut classification,
        &whole,
        None,
        writes,
    )
    .await?;
    // Noise after teaching, from the view in hand, and the count again
    // where teaching changed it (`#3470` cold review). Around is a pure
    // copy read -- nothing claimed, nothing consumed -- so re-reading is
    // safe here in a way it isn't for the timeline, whose read takes a
    // landed page and spends a schedule.
    noise_for(state, &channel.id, &classification)
        .await
        .mark(&mut held.messages);
    classification.stamp_messages(&mut held.messages);
    let excluded = classification.excluded(show_system);
    if excluded != counted {
        held.has_threads = state
            .message_cache
            .held_around(
                &channel.id,
                view,
                target.as_str(),
                (usize::from(below), usize::from(above)),
                &excluded,
            )
            .await
            .has_threads;
    }
    if held
        .messages
        .iter()
        .any(|message| message.id == *target && excluded.excludes_message(message))
    {
        // In full, not `held: false` beside neighbours: a page that doesn't hold
        // its target carries no messages, and it shouldn't confirm the hidden
        // thread exists either. `has_threads` is the one thing that isn't
        // about the target, so it stays. The recount just above made it from
        // the ordinary threads this view may see, and throwing it away
        // answered `false` beside a channel summary counting one of them,
        // while keeping it confirms nothing about the thread being hidden.
        let has_threads = held.has_threads;
        held = crate::cache::sink::HeldAround::unheld();
        held.has_threads = has_threads;
    } else {
        held.messages
            .retain(|message| !excluded.excludes_message(message));
        held.replies_left_out
            .retain(|thread| !excluded.contains_thread(thread));
        // `more_below` and `more_above` keep their proof: removing hidden rows
        // doesn't put a hole in either claim, and "may be more" stays
        // conservative. `next_before` is encoded below from what's left, which
        // is safe because stepping under a newer oldest row covers more rather
        // than skipping anything ordinary.
    }
    // As for a step back from the copy (`older_from_cache`): a cursor needs a dated message to step
    // on from, or it would keep everything and the next step would hand back the newest page.
    let dated = held
        .messages
        .iter()
        .any(|message| crate::clock::instant_ms(&message.timestamp).is_some());
    let next_before = (held.held && held.more_below && dated)
        .then(|| crate::timeline_served::encode(&channel.id, view, None, &held.messages))
        .transpose()?;
    let around = crate::contract::TimelineAround {
        target: target.clone(),
        held: held.held,
        below,
        above,
        more_below: held.more_below,
        more_above: held.more_above,
        replies_left_out: held.replies_left_out,
    };
    let page = crate::threads::TimelinePage {
        messages: held.messages,
        has_threads: held.has_threads,
        observed_ms: held.observed_ms,
        has_more: next_before.is_some(),
        next_before,
        ..crate::threads::TimelinePage::default()
    };
    crate::cache_first::note(crate::cache_first::Source::Around);
    Ok((channel, page, around, classification))
}

/// What a step back the copy could not answer at once ([`older_from_cache`]) is answered with.
enum OlderAnswer {
    /// The provider's page kept from the view's walk that landed after an earlier request for
    /// the same cursor.
    Page(Box<crate::cache_first::LandedRead>),
    /// A server read's in-band walk re-listed the stretch: ask the copy again. The page's own
    /// step never answers this — its walk's proof arrives by event, then a re-read.
    Relisted,
    /// The view's walk is under way (begun now, or by an earlier request): no rows yet.
    Pending,
    /// A failed walk of the view backs it off: nothing begun, nothing coming.
    BackedOff,
}

/// Whether `error` is this server's own budget refusing a read it never sent: due again in
/// seconds, as for a refresh (`#1715 vibe-talk-refresh-refused-stale-page`).
fn refused_unsent(error: &OpError) -> bool {
    matches!(error, OpError::Chat(chat) if chat.never_sent())
}

/// Answer a step back the copy could not answer at once (`#2264
/// vibe-talk-all-view-older-load-stuck`). The owner's All view showed "Loading older" for good:
/// every step started its own provider walk from the newest page, none finished inside the
/// step's wait under Slack's limits, each walk's answer was dropped, and sixteen page steps
/// started sixteen walks against the owner's quota, starving live ingestion.
///
/// Now there is ONE walk of a view at a time, the message cache's backward claim, begun by the
/// first step that finds none running, and paced by the budget ([`ReadReason::OlderWalk`] holds
/// it below live work; a refusal waits and tries again, bounded). No step waits for it (`#2850
/// older-step-no-wait`): every step is answered at once, the first with the pending page, and
/// the walk's end keeps what it brought for the next step from the same cursor and says it
/// ended on the stream (`older`), so the page steps again at once. Steps while a failed walk
/// backs the view off are answered at once and begin nothing.
///
/// The page's own steps back (`reason=older`, a search walk's
/// `reason=search` — `#2850` residual — and an untagged HTTP timeline
/// step, `page-untagged`) are treated so; the server's own older reads
/// (speech preparation, naming, a tool, Discuss's in-band walk, ...)
/// read as they always have.
///
/// [`ReadReason::OlderWalk`]: crate::read_reason::ReadReason::OlderWalk
async fn older_step(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
    walk: OlderWalk,
    held: Option<std::sync::Arc<dyn crate::held_replies::HeldReplies>>,
) -> Result<OlderAnswer, OpError> {
    use crate::cache_first::{note, LandedAnswer, Source};
    use crate::read_reason::ReadReason;
    if !matches!(
        ReadReason::current(),
        ReadReason::Older | ReadReason::Search | ReadReason::PageUntagged
    ) {
        // The server's own reads keep the provider's answer, read here.
        let walk = match walk {
            OlderWalk::Relist { below, .. } => OlderWalk::Served { below },
            other => other,
        };
        let mut tally = WalkTally::default();
        return match provider_walk(state, caller, channel, request, &walk, held, &mut tally, 0)
            .await
        {
            WalkEnd::Page(read) => {
                note(Source::Upstream);
                Ok(OlderAnswer::Page(read))
            }
            WalkEnd::Failed(error) => Err(error),
            WalkEnd::Relisted => Ok(OlderAnswer::Relisted),
        };
    }
    let key =
        RefreshKey::timeline_backward(channel.clone(), request.view, request.thread_id.as_deref());
    if let Some(kept) = state.landed.take(&key, request.before.as_deref()) {
        return match kept {
            LandedAnswer::Page(read) => {
                note(Source::Landed);
                Ok(OlderAnswer::Page(read))
            }
            LandedAnswer::Refused(error) => Err(error),
        };
    }
    if state.older_walks.backed_off(&key) {
        note(Source::OlderPending);
        return Ok(OlderAnswer::BackedOff);
    }
    let before = request.before.clone().unwrap_or_default();
    let Some(claim) = state.older_walks.claim_or_wait(&key, &before, || {
        state.message_cache.claim_refresh(key.clone())
    }) else {
        note(Source::OlderPending);
        return Ok(OlderAnswer::Pending);
    };
    spawn_older_walk(
        state.clone(),
        caller,
        channel.clone(),
        request.clone(),
        walk,
        held,
        claim,
        key,
    );
    note(Source::OlderPending);
    Ok(OlderAnswer::Pending)
}

/// Begin the one walk of a view under `claim` ([`older_step`]), off the request's task. No
/// request waits on it (`#2850 older-step-no-wait`): its end is delivered unconditionally —
/// a provider page is kept for the next step from the walk's own cursor
/// ([`crate::cache_first::OLDER_KEPT`]), the stream's `older` event is published for that
/// cursor and every waiting one, and the claim is released — so a walk that completes before
/// anything could drop a receiver still lands its page and its event. One log line per walk
/// (`consumer="older_walk"`): channel, view, how it read, pages, rows, refusals, outcome and
/// milliseconds, never a message or its text.
#[allow(clippy::too_many_arguments)]
fn spawn_older_walk(
    state: AppState,
    caller: crate::auth::Scope,
    channel: ChannelId,
    request: crate::threads::TimelineRequest,
    walk: OlderWalk,
    held: Option<std::sync::Arc<dyn crate::held_replies::HeldReplies>>,
    claim: RefreshClaim,
    key: RefreshKey,
) {
    let generation = state.landed.generation();
    drop(tokio::spawn(
        crate::read_reason::ReadReason::OlderWalk.scope(crate::read_reason::hurry(
            false,
            async move {
                let started = std::time::Instant::now();
                let how = walk.word();
                let mut tally = WalkTally::default();
                let end = match walk {
                    OlderWalk::Relist { below, view } => {
                        match relist_below(
                            &state,
                            caller,
                            &channel,
                            request.clone(),
                            &below,
                            view,
                            &key,
                            &mut tally,
                        )
                        .await
                        {
                            Ok(true) => WalkEnd::Relisted,
                            // Re-listed, and the copy still cannot prove the step: the provider's own
                            // walk, so the page still gets its rows.
                            Ok(false) => {
                                provider_walk(
                                    &state,
                                    caller,
                                    &channel,
                                    &request,
                                    &OlderWalk::Served { below },
                                    held,
                                    &mut tally,
                                    crate::cache_first::OLDER_REFUSAL_RETRIES,
                                )
                                .await
                            }
                            Err(error) => WalkEnd::Failed(error),
                        }
                    }
                    other => {
                        provider_walk(
                            &state,
                            caller,
                            &channel,
                            &request,
                            &other,
                            held,
                            &mut tally,
                            crate::cache_first::OLDER_REFUSAL_RETRIES,
                        )
                        .await
                    }
                };
                let ok = !matches!(end, WalkEnd::Failed(_));
                let outcome = match &end {
                    WalkEnd::Relisted => "relisted",
                    WalkEnd::Page(_) => "page",
                    WalkEnd::Failed(error) => error.code(),
                };
                state.older_walks.note_outcome(&key, ok);
                if let WalkEnd::Page(read) = end {
                    state.landed.keep_for(
                        key.clone(),
                        request.before.clone(),
                        generation,
                        crate::cache_first::LandedAnswer::Page(read),
                        crate::cache_first::OLDER_KEPT,
                    );
                }
                // Kept before published, so an event-triggered re-read
                // always finds the landed page; published for the walk's
                // own cursor and every waiting one in a single delivery.
                let waiting = state.older_walks.release(&key, claim);
                publish_older_ends(
                    &state,
                    &channel,
                    &request,
                    std::iter::once(request.before.clone().unwrap_or_default()).chain(waiting),
                    ok,
                );
                let answered = "event";
                tracing::info!(
                    consumer = "older_walk",
                    channel = %channel,
                    view = ?request.view,
                    walk = how,
                    pages = tally.pages,
                    rows = tally.rows,
                    refusals = tally.refusals,
                    outcome,
                    answered,
                    ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    "a step back's walk of older history ended"
                );
            },
        )),
    ));
}

/// Say on the stream that the view's walk ended, for each step at `cursors` (`#2264`).
fn publish_older_ends(
    state: &AppState,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
    cursors: impl IntoIterator<Item = String>,
    ok: bool,
) {
    let mut published: Vec<String> = Vec::new();
    for before in cursors {
        // A step's cursor is held in two forms: the served-cursor
        // envelope a timeline step carries, and the plain message id
        // a page step carries (`#2851 page-route-cache-answer`). The
        // event names the cursor the stepper holds, so a served
        // cursor is also published under its oldest message's id;
        // each form matches only its own steppers.
        let alias = crate::timeline_served::decode(
            &before,
            channel,
            request.view,
            request.thread_id.as_deref(),
        )
        .ok()
        .flatten()
        .and_then(|below| below.oldest().map(|(_, id)| id.to_owned()));
        for cursor in std::iter::once(before).chain(alias) {
            if published.contains(&cursor) {
                continue;
            }
            published.push(cursor.clone());
            state.live.publish_older(crate::contract::LiveOlderEvent {
                channel_id: channel.clone(),
                view: request.view,
                thread_id: request.thread_id.clone(),
                before: cursor,
                ok,
            });
        }
    }
}

/// One page step read with the page route's own fetch (`#2851
/// page-route-cache-answer`): the over-fetch answers "is there more",
/// the rows fill the copy as a `Before` page read, and the page is
/// versioned as a step back is. What a timeline step's provider walk
/// reads through `fetch_timeline`, this reads through `fetch_page`,
/// so a provider that writes only the page fetch still steps.
async fn page_walk(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
    before: &MessageId,
) -> Result<
    (
        crate::threads::TimelinePage,
        Option<crate::timeline_forward::GenericPosition>,
    ),
    OpError,
> {
    let began_ms = crate::store::now_ms();
    let limit = usize::from(request.limit.max(1));
    let probe = u16::try_from(limit.saturating_add(1)).unwrap_or(u16::MAX);
    let fill = state.message_cache.begin_foreground(caller, channel);
    let mut fetched = state
        .chat
        .fetch_page(channel, probe, Some(before), None)
        .await?;
    let has_more = fetched.len() > limit;
    if let Some(fill) = fill {
        fill.offer_page(crate::cache::observe::PageRead::Before, &fetched, has_more);
    }
    if has_more {
        fetched.drain(..fetched.len() - limit);
    }
    let next_before = has_more
        .then(|| fetched.first().map(|message| message.id.0.clone()))
        .flatten();
    let mut page = crate::threads::TimelinePage {
        messages: fetched,
        has_more,
        next_before,
        ..crate::threads::TimelinePage::default()
    };
    version_page(&mut page, began_ms, false);
    Ok((page, None))
}

/// The provider's own step for `walk` ([`OlderWalk::Served`] or [`OlderWalk::Provider`]):
/// waiting out this server's own budget refusing a read up to `retries` times.
#[allow(clippy::too_many_arguments)]
async fn provider_walk(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
    walk: &OlderWalk,
    held: Option<std::sync::Arc<dyn crate::held_replies::HeldReplies>>,
    tally: &mut WalkTally,
    retries: u32,
) -> WalkEnd {
    loop {
        let fetch_began = std::time::Instant::now();
        let began_ms = crate::store::now_ms();
        let read = match walk {
            OlderWalk::Served { below } | OlderWalk::Relist { below, .. } => {
                let mut pages = 0;
                let read = crate::held_replies::scope(
                    held.clone(),
                    step_back_from_served(state, caller, channel, request, below, &mut pages),
                )
                .await;
                tally.pages += pages;
                read.map(|page| (page, None))
            }
            OlderWalk::Provider => {
                tally.pages += 1;
                UpstreamTimeline {
                    state: state.clone(),
                    channel: channel.clone(),
                    request: request.clone(),
                    resumed: None,
                    held: held.clone(),
                    shadow: None,
                    fill: state.message_cache.begin_foreground(caller, channel),
                    timeline_read: crate::cache::observe::TimelineRead::Before,
                }
                .run()
                .await
            }
            OlderWalk::Page { before } => {
                tally.pages += 1;
                page_walk(state, caller, channel, request, before).await
            }
        };
        match read {
            Ok((page, position)) => {
                tally.rows += page.messages.len();
                return WalkEnd::Page(Box::new(crate::cache_first::LandedRead {
                    page,
                    position,
                    began_ms,
                    fetch_began,
                }));
            }
            Err(error) if refused_unsent(&error) && tally.refusals < retries => {
                tally.refusals += 1;
                tokio::time::sleep(crate::cache_first::older_refusal_wait(tally.refusals)).await;
            }
            Err(error) => return WalkEnd::Failed(error),
        }
    }
}

/// Re-list the stretch below a served page's oldest message from `view`'s pages (`#2264
/// vibe-talk-all-view-older-load-stuck`): after any offer for the channel was dropped, the copy
/// trusts no claim listed before it, and nothing listed the older stretches again (a step back's
/// page is offered as rows only, and Slack's All page holding a thread is no Main listing), so
/// every step past the newest page went to the provider for good. This reads Main, one call a
/// page and no replies, from the newest page (or on from where the view's last re-list stopped,
/// when no drop came since), offering each page as a listing chained to the one before it, as
/// the full-history walk does, until a step's worth lies below the page or the provider has no
/// more. Then the file is asked whether it proves the step: `Ok(true)` when it does.
#[allow(clippy::too_many_arguments)]
async fn relist_below(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelId,
    request: crate::threads::TimelineRequest,
    below: &crate::timeline_served::Below,
    view: crate::threads::TimelineView,
    key: &RefreshKey,
    tally: &mut WalkTally,
) -> Result<bool, OpError> {
    use crate::cache::observe::TimelineRead;
    let Some((at_ms, id)) = below.oldest() else {
        return Ok(false);
    };
    let cache = state.message_cache.cache();
    let clock_ms = || {
        cache
            .as_ref()
            .map_or_else(crate::store::now_ms, |cache| cache.now_ms())
    };
    let dropped_ms = cache.as_ref().and_then(|cache| {
        state
            .message_cache
            .chan_key(channel)
            .and_then(|chan| cache.last_drop_ms(&chan))
    });
    // On from where the last re-list stopped only when the step lies at or below it (its rows
    // are all older than the frontier) and no offer was dropped since that re-list began: its
    // listings still stand, and chain on.
    let frontier = state.older_walks.frontier(key).filter(|frontier| {
        frontier.below_ms >= at_ms && dropped_ms.is_none_or(|dropped| dropped < frontier.began_ms)
    });
    let began_ms = frontier
        .as_ref()
        .map_or_else(clock_ms, |frontier| frontier.began_ms);
    let mut read = crate::threads::TimelineRequest {
        view,
        thread_id: None,
        before: frontier.as_ref().map(|frontier| frontier.cursor.clone()),
        after: None,
        limit: crate::backfill::FULL_LIMIT,
    };
    let mut below_ms = frontier.as_ref().map(|frontier| frontier.below_ms);
    let want = usize::from(request.limit.max(1)) + 1;
    let mut found = 0usize;
    let mut reached = None;
    for _ in 0..RELIST_PAGES {
        // Begun before the read, so its stamp is no later than what the read saw.
        let fill = state.message_cache.begin_foreground(caller, channel);
        let page = loop {
            match state.chat.fetch_timeline(channel, &read).await {
                Ok(page) => break page,
                Err(error)
                    if error.never_sent()
                        && tally.refusals < crate::cache_first::OLDER_REFUSAL_RETRIES =>
                {
                    tally.refusals += 1;
                    tokio::time::sleep(crate::cache_first::older_refusal_wait(tally.refusals))
                        .await;
                }
                Err(error) => {
                    state.older_walks.set_frontier(key, reached);
                    return Err(error.into());
                }
            }
        };
        tally.pages += 1;
        tally.rows += page.messages.len();
        if let Some(fill) = fill {
            match below_ms {
                None => fill.offer_timeline(&read, TimelineRead::Newest, &page),
                Some(below_ms) => fill.offer_older(&read, &page, below_ms),
            };
        }
        found += page
            .messages
            .iter()
            .filter(|message| below.holds(message))
            .count();
        let next = page.next_before.clone().filter(|_| page.has_more);
        let oldest = page
            .messages
            .iter()
            .filter_map(|message| crate::clock::instant_ms(&message.timestamp))
            .min();
        match (next, oldest) {
            // A continuation that does not move would read the same page for ever.
            (Some(next), Some(oldest)) if read.before.as_deref() != Some(next.as_str()) => {
                reached = Some(crate::cache_first::OlderFrontier {
                    cursor: next.clone(),
                    below_ms: oldest,
                    began_ms,
                });
                below_ms = Some(oldest);
                read.before = Some(next);
                if found >= want {
                    break;
                }
            }
            // The start of the conversation, or nowhere further to go.
            _ => {
                reached = None;
                break;
            }
        }
    }
    state.older_walks.set_frontier(key, reached);
    if let Some(cache) = &cache {
        if !cache.barrier(RELIST_SETTLE).await {
            return Ok(false);
        }
    }
    let ask = Ask::Timeline {
        view: request.view,
        thread: request.thread_id.clone(),
        limit: usize::from(request.limit.max(1)),
    };
    let reach =
        crate::timeline_served::WALK_PAGES.saturating_mul(usize::from(request.limit.max(1)));
    // Whether the raw step is provable at all; nobody is told a count.
    Ok(state
        .message_cache
        .held_below(channel, &ask, (at_ms, id), reach, &Excluded::default())
        .await
        .is_some())
}

/// How long `request` waits on upstream before the cache stands in for it: [`FIRST_PAINT_WAIT`]
/// for a page entering a view, nothing for a read placing a live message while the provider is
/// limiting ([`placing_under_limits`]), and [`stand_in_after`] for every other read.
fn stand_in_wait(
    state: &AppState,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
) -> std::time::Duration {
    let wait = stand_in_after(&state.config);
    if placing_under_limits(state, channel) {
        std::time::Duration::ZERO
    } else if request.after.is_none()
        && crate::read_reason::ReadReason::current() == crate::read_reason::ReadReason::Enter
    {
        wait.min(FIRST_PAINT_WAIT)
    } else {
        wait
    }
}

/// How lately the provider must have rate-limited one of its routes for a read placing a live
/// message to be answered from the cache at once ([`placing_under_limits`]).
pub const LIMITED_LATELY: std::time::Duration = std::time::Duration::from_secs(60);

/// Whether this read places a live message (`place`, `reply-place`) while `channel`'s provider is
/// limiting: it rate-limited a route within [`LIMITED_LATELY`]. Such a read exists to ask the
/// provider what this server does not know, so it goes to the provider first and the cache stands
/// in only after [`stand_in_after`]; but with the provider refusing reads, that wait is spent for
/// nothing, so the cache answers at once and the read runs on behind it, giving up at the first
/// rate limit. `#688 vt-timeline-latency`.
fn placing_under_limits(state: &AppState, channel: &ChannelId) -> bool {
    use crate::read_reason::ReadReason;
    matches!(
        ReadReason::current(),
        ReadReason::Place | ReadReason::ReplyPlace
    ) && state
        .providers
        .client_for(channel)
        .and_then(|client| client.rate_limit_pressure())
        .is_some_and(|pressure| {
            pressure.routes.values().any(|route| {
                route
                    .last_limited_s_ago
                    .is_some_and(|ago| ago < LIMITED_LATELY.as_secs())
            })
        })
}

/// One upstream timeline read, with what it offers the cache and compares when it lands: owned,
/// so that it can run on a task of its own and outlive the request that began it.
struct UpstreamTimeline {
    state: AppState,
    channel: ChannelId,
    request: crate::threads::TimelineRequest,
    resumed: Option<crate::timeline_forward::Forward>,
    held: Option<std::sync::Arc<dyn crate::held_replies::HeldReplies>>,
    shadow: Option<crate::cache::Shadowed>,
    fill: Option<crate::cache::sink::Fill>,
    timeline_read: crate::cache::observe::TimelineRead,
}

/// A timeline read's page, and the generic position a catch-up read reached.
type UpstreamAnswer = (
    crate::threads::TimelinePage,
    Option<crate::timeline_forward::GenericPosition>,
);

impl UpstreamTimeline {
    /// Read upstream, then compare the shadow and offer the page, as [`timeline`] always has.
    async fn run(self) -> Result<UpstreamAnswer, OpError> {
        use crate::timeline_forward::Forward;
        let Self {
            state,
            channel,
            request,
            resumed,
            held,
            shadow,
            fill,
            timeline_read,
        } = self;
        let began = view_read_began(&state);
        let mut backend = request.clone();
        let (page, position) = crate::held_replies::scope(held, async {
            Ok::<_, OpError>(match resumed {
                Some(Forward::Native(own)) => {
                    backend.after = Some(own);
                    (state.chat.fetch_timeline(&channel, &backend).await?, None)
                }
                Some(Forward::Generic(since)) => {
                    backend.after = None;
                    let read = state
                        .chat
                        .fetch_timeline_since(&channel, &backend, &since)
                        .await?;
                    (read.page, Some(read.position))
                }
                None => (state.chat.fetch_timeline(&channel, &request).await?, None),
            })
        })
        .await?;
        if let Some(shadow) = shadow {
            shadow.compare(Upstream::of(&page.messages, page.has_more));
        }
        let mut page = page;
        // `#3470`: place the delta's deleted ids while the copy still
        // holds them. The offer below applies those deletions
        // asynchronously, so a route lookup afterwards would be a race.
        if let Some(deleted) = page
            .delta
            .as_ref()
            .map(|delta| delta.deleted.clone())
            .filter(|deleted| !deleted.is_empty())
        {
            page.deleted_threads = placed_threads(&state, &channel, &deleted).await;
        }
        if let Some(fill) = fill {
            fill.offer_timeline(&request, timeline_read, &page);
        }
        note_view_read(&state, &channel, &request, began);
        Ok((page, position))
    }
}

/// When an upstream read of a view begins, for [`note_view_read`]: the message cache's clock, which
/// dates what it holds, and the read-behind memory's generation.
fn view_read_began(state: &AppState) -> (i64, u64) {
    (
        state
            .message_cache
            .cache()
            .map_or_else(crate::store::now_ms, |cache| cache.now_ms()),
        state.landed.generation(),
    )
}

/// Note that an upstream read of `request`'s view, begun at `began` ([`view_read_began`]),
/// answered: what an answer from the cache first is dated by (`#622 cache-first-reads`). Not a step
/// back, which says nothing of the newest end.
fn note_view_read(
    state: &AppState,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
    (began_ms, generation): (i64, u64),
) {
    if request.before.is_none() {
        state.landed.note_read(
            RefreshKey::view(channel.clone(), request.view, request.thread_id.as_deref()),
            began_ms,
            generation,
        );
    }
}

/// How a read the cache could stand in for was answered.
enum Answered {
    /// By upstream, as ever.
    Upstream(Box<UpstreamAnswer>),
    /// By the cache, upstream having failed or kept it waiting, or first, with upstream read
    /// behind it (`#622 cache-first-reads`): what it held, and why.
    StandIn(StoodIn),
    /// By an upstream read begun behind an earlier answer from the cache, kept for the reads
    /// after it. `#622 cache-first-reads`.
    Landed(Box<crate::cache_first::LandedRead>),
}

/// What the cache answered a read with in upstream's place.
struct StoodIn {
    held: crate::cache::sink::StaleTimeline,
    /// Why upstream did not answer, for the page; `None` for a live-fed channel's read answered
    /// from the cache while upstream was read lately ([`live_fed_answer`]), which is no failure.
    why: Option<&'static str>,
    /// Whether the page is told how old the copy is (`as_of`): for a failure, and for an answer
    /// from the cache first (`#622 cache-first-reads`), dated by the later of the cache's latest
    /// listing and the latest upstream read of the view that answered. Not for a live-fed
    /// channel's thread list between upstream reads of it ([`live_fed_answer`]).
    dated: bool,
    /// The copy held nothing to hand back (`#2848 cache-miss-at-once`): the page is dated
    /// empty, its `next_after` is the origin (or the request's own cursor, for a forward
    /// read), and `miss_has_more` says whether more may exist past it.
    miss: bool,
    /// For a miss: whether older history may exist (newest and unproven-empty thread
    /// lists), as against a thread list proven empty.
    miss_has_more: bool,
}

/// What a miss answer says in `refresh_failed` (`#2848 cache-miss-at-once`).
const CACHE_MISS: &str = "This server holds nothing of this view yet; it is being read.";

/// What a thread-list answer with no way back yet carries as its notice (`#2848
/// cache-miss-at-once`): said in the list's quiet notice line, never a toast.
const THREADS_BEING_READ: &str = "Older threads are being read.";

/// What a page answered from the cache first says in `refresh_failed`: nothing failed, but as for
/// a failure the page lets it answer for nothing it lacks and reads again soon, by when the read
/// begun behind it has usually landed. `#622 cache-first-reads`.
const CACHE_FIRST: &str = "Answered from this server's copy while the chat service is read.";

/// How long after an upstream read of a live-fed channel's thread list answered the next is begun
/// behind a side read ([`live_fed_answer`]). `#614 timeline-read-failures`.
pub const LIVE_FED_UPSTREAM_EVERY: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// The cache's answer to the right column's read of a live-fed channel's thread list
/// (`reason=side`, newest or catch-up), while an upstream read of the list answered within
/// [`UPSTREAM_LIST_KEPT`]: `None` when the read should go upstream. Past
/// [`LIVE_FED_UPSTREAM_EVERY`] it begins the next upstream read of the list behind the answer, one
/// at a time, for the reads after it. `#614 timeline-read-failures`.
///
/// The thread list scanned up to ten pages of Slack's history on every read, once a minute per tab
/// and channel: most of what kept Slack's `conversations.history` limit spent, for what live
/// ingestion had already put in the cache. A thread's activity and its root reach the cache as they
/// happen; so in between upstream reads the list is the latest upstream list brought up to date
/// from the cache ([`held_for`]), with that list's own way back and notice. Never a failure
/// (`refresh_failed` is absent). "Older threads…" (`reason=threads`) still reads upstream.
///
/// `#617 cold-load-first-paint`: every fifth minute the side read itself went upstream and, the
/// scan taking longer than [`stand_in_after`], was answered by the stand-in after exactly that
/// long: all fifteen reads slower than ten seconds in the half hour after `#614` was deployed.
async fn live_fed_answer(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
    excluded: &Excluded,
) -> Option<StoodIn> {
    use crate::read_reason::ReadReason;
    if request.view != crate::threads::TimelineView::Threads
        || ReadReason::current() != ReadReason::Side
        || request.before.is_some()
        || !crate::recent::live_fed(state, channel)
    {
        return None;
    }
    let key = RefreshKey::view(channel.clone(), request.view, None);
    state
        .message_cache
        .upstream_read_within(&key, UPSTREAM_LIST_KEPT)?;
    let held = held_for(state, channel, request, excluded).await?;
    if state
        .message_cache
        .upstream_read_within(&key, LIVE_FED_UPSTREAM_EVERY)
        .is_none()
    {
        spawn_thread_list_refresh(state, caller, channel, request);
    }
    Some(StoodIn {
        held,
        why: None,
        dated: false,
        miss: false,
        miss_has_more: false,
    })
}

/// Read `request`'s thread list upstream, newest, on a task of its own, unless a read of it is
/// already running: offered to the cache and remembered for [`held_for`] as any upstream list is.
/// Under the request's reason, giving up at the first rate limit. `#617 cold-load-first-paint`.
fn spawn_thread_list_refresh(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
) {
    let newest = crate::threads::TimelineRequest {
        after: None,
        before: None,
        ..request.clone()
    };
    let Some(claim) = state
        .message_cache
        .claim_refresh(flight_key(channel, &newest))
    else {
        return;
    };
    let reason = crate::read_reason::ReadReason::current();
    // Begun before the read, as every fill is.
    let fill = state.message_cache.begin_foreground(caller, channel);
    let (state, channel) = (state.clone(), channel.clone());
    drop(tokio::spawn(reason.scope(crate::read_reason::hurry(
        true,
        async move {
            let _claim = claim;
            let began_ms = state
                .message_cache
                .cache()
                .map_or_else(crate::store::now_ms, |cache| cache.now_ms());
            let began = view_read_began(&state);
            let Ok(page) = state.chat.fetch_timeline(&channel, &newest).await else {
                return;
            };
            note_view_read(&state, &channel, &newest, began);
            if let Some(fill) = fill {
                fill.offer_timeline(&newest, crate::cache::observe::TimelineRead::Newest, &page);
            }
            note_upstream_read(&state.message_cache, &channel, &newest, &page, began_ms);
        },
    ))));
}

/// What the cache would answer `request` with in upstream's place
/// ([`crate::cache::sink::Sink::stale_timeline`]). For the thread list, the latest upstream list
/// (at most [`UPSTREAM_LIST_KEPT`] old) brought up to date with the cache's own: each thread
/// upstream listed, as the cache holds it when its activity is later (a reply since) and as
/// upstream listed it otherwise, and the threads only the cache lists whose activity came after
/// that read began (one with none since, upstream had the chance to list); not one whose scope the
/// cache holds blocked. With an upstream list it carries that list's way back and notice, and
/// every thread on it, so "Older threads…" goes on from where it ended. `#614
/// timeline-read-failures`.
///
/// A copy that can list nothing of its own still merges that upstream list
/// (`#3470`). The cached list carries no thread counted at no replies with
/// none held, because a Slack record in that state isn't a thread any more,
/// while Discord's inventory lists an unanswered forum thread whole. Where
/// every thread was unanswered the stale list was simply absent, the merge
/// never ran, and a titled post made the miss behind it worse: its held name
/// counted where a derived title's clock record hadn't, so the miss gained
/// a shortfall nobody could date — a forum Main page carries a notice and
/// lists with no proof, so it records no head — and the empty answer lost
/// its `refresh_failed` altogether. The miss is what proves the cache's
/// gates passed here, since a gated copy answers with its gate instead, and
/// only a list carrying a thread this view may see stands in for one: a
/// channel whose only thread is hidden keeps its miss, proven empty where
/// the copy can prove it.
async fn held_for(
    state: &AppState,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
    excluded: &Excluded,
) -> Option<crate::cache::sink::StaleTimeline> {
    let limit = usize::from(request.limit.max(1));
    let ask = Ask::Timeline {
        view: request.view,
        thread: request.thread_id.clone(),
        limit,
    };
    // Every gate of the cache's holds for the list as a whole: with none passed (serving off, the
    // channel unrouted or its account unchecked, Main blocked), not even the upstream list is used.
    let list = request.view == crate::threads::TimelineView::Threads;
    let (mut held, copy_empty) = match state
        .message_cache
        .stale_timeline(channel, &ask, excluded)
        .await
    {
        Some(held) => (held, false),
        // Nothing the copy can list. A miss, rather than a gate, is the
        // proof its gates passed, and the upstream list below is then the
        // only list there is.
        None if list => {
            let Some(crate::cache::sink::MissAnswer::Miss(miss)) = state
                .message_cache
                .miss_timeline(channel, &ask, excluded)
                .await
            else {
                return None;
            };
            (
                crate::cache::sink::StaleTimeline {
                    messages: Vec::new(),
                    has_threads: miss.has_threads,
                    checked_ms: miss.checked_ms,
                    threads: Vec::new(),
                    has_more: false,
                    next_before: None,
                    notice: None,
                    reaches_start: false,
                    incomplete: miss.incomplete,
                },
                true,
            )
        }
        None => return None,
    };
    if !list {
        return Some(held);
    }
    let Some(upstream) = state.message_cache.upstream_read_within(
        &RefreshKey::view(channel.clone(), request.view, None),
        UPSTREAM_LIST_KEPT,
    ) else {
        return (!copy_empty).then_some(held);
    };
    let since = upstream.began_ms - crate::cache::coverage::SETTLE_MS;
    let mut threads =
        merge_thread_lists(upstream.threads, std::mem::take(&mut held.threads), since);
    threads.retain(|summary| !state.message_cache.thread_blocked(channel, &summary.id));
    // The copy counted its own records for this view. A thread only the
    // upstream list carries — older than anything the file holds, say —
    // still proves the channel has one, where this view may see it. The
    // notice stays the upstream list's: it names how far that scan
    // reached, which is a stretch rather than a thread count.
    let visible = threads.iter().any(|summary| {
        !excluded.covers(
            Some(&summary.id),
            summary.root.as_ref().map_or("", |root| root.id.as_str()),
        )
    });
    if copy_empty && !visible {
        return None;
    }
    held.has_threads |= visible;
    held.threads = threads;
    held.next_before = upstream.next_before;
    held.notice = upstream.notice;
    // The upstream list is authoritative for what it listed: a shortfall the copy alone had
    // is complete up to when that read began, and still said for anything newer it cannot
    // list (`#2845 discord-all-cache-answer`). A copy that could list nothing brought the
    // miss's sentence with it, and those words describe an empty answer that isn't empty
    // any more, so the merged list says what its answered twin says instead. The field
    // stays either way, because a record the copy learned after that upstream read really
    // may not be in the list and nothing here compares the two sets; the miss counted no
    // unlisted subset to name, so the sentence carries no count.
    if let Some(incomplete) = &mut held.incomplete {
        if copy_empty {
            incomplete.why =
                "This server's copy may be missing threads it cannot list yet.".to_owned();
        }
        incomplete.as_of_ms = Some(upstream.began_ms);
    }
    Some(held)
}

/// How old an upstream thread list may be and still be merged into the cache's ([`held_for`]):
/// past it, a thread that has since left the list would be put back.
const UPSTREAM_LIST_KEPT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// `upstream`, a thread list read upstream, brought up to date with `held`, the cache's: see
/// [`held_for`]. `since_ms`: activity after it is news to `upstream`. Oldest activity first.
fn merge_thread_lists(
    upstream: Vec<crate::threads::ThreadSummary>,
    held: Vec<crate::threads::ThreadSummary>,
    since_ms: i64,
) -> Vec<crate::threads::ThreadSummary> {
    let activity = |summary: &crate::threads::ThreadSummary| {
        summary
            .updated_at
            .parse::<jiff::Timestamp>()
            .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
    };
    let mut merged: Vec<crate::threads::ThreadSummary> = upstream;
    for summary in held {
        match merged.iter_mut().find(|known| known.id == summary.id) {
            Some(known) => {
                if activity(&summary) > activity(known) {
                    // A reply since: its count is at least what upstream said.
                    let count = known.reply_count.max(summary.reply_count);
                    *known = summary;
                    known.reply_count = count;
                }
            }
            None if activity(&summary).as_millisecond() > since_ms => merged.push(summary),
            None => {}
        }
    }
    merged.sort_by_key(|summary| (activity(summary), summary.id.clone()));
    merged
}

/// Remember a thread list read upstream in full, from `began_ms`, that answered with `page`, for
/// [`held_for`] and [`live_fed_answer`]. A catch-up's changes are not a list, and are not kept.
/// `#614 timeline-read-failures`.
fn note_upstream_read(
    sink: &crate::cache::sink::Sink,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
    page: &crate::threads::TimelinePage,
    began_ms: i64,
) {
    if request.view != crate::threads::TimelineView::Threads
        || request.before.is_some()
        || page.delta.is_some()
        || !sink.cache_open()
    {
        return;
    }
    sink.note_upstream_read(
        RefreshKey::view(channel.clone(), request.view, None),
        crate::cache::sink::UpstreamList {
            began_ms,
            threads: page.threads.clone(),
            next_before: page.next_before.clone().filter(|_| page.has_more),
            notice: page.notice.clone(),
        },
    );
}

/// Read `read` upstream on a task of its own, and answer from the cache instead — what it holds of
/// the request's newest page, however old ([`held_for`]) — when upstream fails the way a provider
/// fails (not a refusal, an access answer or an expired cursor), or has not answered within
/// [`stand_in_after`]. A read the cache cannot stand in for waits for upstream, and fails as
/// upstream failed; one that [`fails_fast`] fails once that wait has passed. The read upstream is
/// never abandoned: answered from the cache, the request leaves it running, and what it brings
/// fills the cache for the next read. `#611 timeline-read-failures`, `#614`.
async fn read_or_stand_in(
    state: &AppState,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
    read: UpstreamTimeline,
    excluded: &Excluded,
) -> Result<Answered, OpError> {
    let key = flight_key(channel, request);
    // `#622 cache-first-reads`: a page's read of a view the cache holds anything of is answered
    // from it at once, with the read upstream behind the answer; the next read of the view from
    // the same cursor takes how that read ended, once it has. Asked of the cache first either way,
    // so a scope it has since blocked (or a route or account that changed) hands out nothing a
    // read before that brought.
    //
    // `#688 vt-timeline-latency`: held, not listed. A view no read of its newest end has landed
    // for (a thread live ingestion or Main brought, which nobody has opened since) used to go to
    // the provider first and wait out its rate limits on the request: 33-58 s and then a 502 for a
    // new thread while Slack was limiting `conversations.replies`. Such an answer is dated by the
    // oldest observation it holds, so the page says how old it is rather than wait.
    // Twice: a fill landing between the held check and the miss check
    // makes the miss decline (whole rows) for rows the first check was
    // too early to see; the second pass answers them at once.
    for _ in 0..2 {
        if crate::cache_first::eligible(request) {
            // "Older threads…" with a held list but no way back yet: the dated,
            // cursorless being-read answer (`#2848 cache-miss-at-once`), whose one behind
            // read publishes the older threads and their way back by live event.
            let being_read = request.view == crate::threads::TimelineView::Threads
                && crate::read_reason::ReadReason::current()
                    == crate::read_reason::ReadReason::Threads;
            // `#2849` residual: held rows answer a placing read dated at
            // once, Flat or thread, root held or not; the copy's own
            // incompleteness words say what may be missing.
            let placing = matches!(
                crate::read_reason::ReadReason::current(),
                crate::read_reason::ReadReason::Place | crate::read_reason::ReadReason::ReplyPlace
            );
            if let Some(mut held) =
                held_for(state, channel, request, excluded)
                    .await
                    .filter(|held| {
                        crate::cache_first::answers(
                            request,
                            held.next_before.as_deref(),
                            being_read,
                        )
                    })
            {
                if being_read && held.next_before.is_none() && held.notice.is_none() {
                    held.notice = Some(THREADS_BEING_READ.to_owned());
                }
                match state.landed.take(&key, request.after.as_deref()) {
                    Some(crate::cache_first::LandedAnswer::Page(landed)) => {
                        return Ok(Answered::Landed(landed));
                    }
                    Some(crate::cache_first::LandedAnswer::Refused(error)) => return Err(error),
                    None => {}
                }
                if !behind_read_wanted(state, channel, request, &held) {
                    drop(read);
                    crate::cache_first::note(crate::cache_first::Source::CacheFirst);
                    return Ok(Answered::StandIn(StoodIn {
                        held,
                        why: Some(CACHE_FIRST),
                        dated: true,
                        miss: false,
                        miss_has_more: false,
                    }));
                }
                match state.message_cache.claim_refresh(key.clone()) {
                    Some(claim) => {
                        // `#1227 poll-storm-stale-thread`: the server's own schedule, not the
                        // page's read rate, starts the refresh. Inside its period (or a failure's
                        // back-off) the answer stands as it is and no upstream read begins. The
                        // schedule is spent only when a refresh really starts: a read that finds
                        // one already running leaves the schedule as it found it.
                        let view_key = RefreshKey::view(
                            channel.clone(),
                            request.view,
                            request.thread_id.as_deref(),
                        );
                        if state.refresh_schedule.try_schedule(&view_key) {
                            spawn_behind_cache_first(
                                state,
                                channel,
                                request,
                                read,
                                claim,
                                key,
                                held.messages.clone(),
                                0,
                                None,
                                false,
                            );
                        } else {
                            drop(read);
                            if placing {
                                // A placing correction is never dropped for
                                // the schedule (`#2849` residual).
                                spawn_behind_refresh_retry(
                                    state.clone(),
                                    channel.clone(),
                                    request.clone(),
                                    key,
                                    held.messages.clone(),
                                    1,
                                    false,
                                );
                            }
                        }
                    }
                    // One already running (a served page's refresh, an earlier answer's read, a read
                    // that waited): that one fills the cache. Only the read behind an answer from the
                    // cache lands for the next read; after the others the next read reads again, as it
                    // did before.
                    None => {
                        drop(read);
                        if placing {
                            // The claim holder may have begun before the live
                            // message arrived: arm the retry, never drop it.
                            spawn_behind_refresh_retry(
                                state.clone(),
                                channel.clone(),
                                request.clone(),
                                key,
                                held.messages.clone(),
                                1,
                                false,
                            );
                        }
                    }
                }
                crate::cache_first::note(crate::cache_first::Source::CacheFirst);
                return Ok(Answered::StandIn(StoodIn {
                    held,
                    why: Some(CACHE_FIRST),
                    dated: true,
                    miss: false,
                    miss_has_more: false,
                }));
            }
            // `#2848 cache-miss-at-once`, `#2847 held-gates-dated-answer`: the copy
            // holds nothing to hand back, or an identity or access gate withholds
            // what it holds. Either way the answer is dated and empty at once —
            // the gate named, never waited out upstream — with the one behind
            // read started (or its retry armed) exactly as a cache-first answer
            // starts it; what it brings is published by live event and kept for
            // the next read. Side and counts take this branch too (`#3200
            // vibe-talk-side-cold-pending`, provisional): `refresh_failed`
            // says an empty counts page is unknown, never zero, and the
            // client reads Side on its poll path, so it waits for nobody
            // only in the sense that nobody should wait on it.
            {
                let ask = Ask::Timeline {
                    view: request.view,
                    thread: request.thread_id.clone(),
                    limit: usize::from(request.limit.max(1)),
                };
                if let Some(answer) = state
                    .message_cache
                    .miss_timeline(channel, &ask, excluded)
                    .await
                {
                    let (miss, why, incomplete, gate) = match answer {
                        // With an incompleteness to name, its words carry the
                        // page (through `incompleteness`); without one, the
                        // gathering words do.
                        crate::cache::sink::MissAnswer::Miss(miss) => {
                            let why = miss.incomplete.is_none().then_some(CACHE_MISS);
                            let incomplete = miss.incomplete.clone();
                            (miss, why, incomplete, None)
                        }
                        crate::cache::sink::MissAnswer::Gated(reason) => (
                            crate::cache::sink::MissTimeline {
                                has_threads: false,
                                checked_ms: None,
                                threads_empty_proven: false,
                                incomplete: None,
                            },
                            Some(reason.words()),
                            None,
                            Some(reason),
                        ),
                    };
                    match state.landed.take_miss(&key, request.after.as_deref()) {
                        Some(crate::cache_first::LandedAnswer::Page(landed)) => {
                            return Ok(Answered::Landed(landed));
                        }
                        // A refusal already surfaced by the read that marked
                        // the doubt: a gated answer names the gate instead of
                        // repeating it (`#2847 held-gates-dated-answer`).
                        Some(crate::cache_first::LandedAnswer::Refused(error))
                            if why.is_none() || why == Some(CACHE_MISS) =>
                        {
                            return Err(error);
                        }
                        Some(crate::cache_first::LandedAnswer::Refused(_)) | None => {}
                    }
                    let view_key = RefreshKey::view(
                        channel.clone(),
                        request.view,
                        request.thread_id.as_deref(),
                    );
                    let no_copy = gate.is_some_and(|reason| reason.no_copy());
                    // A channel the router itself cannot route has no behind
                    // read to start: the doomed refusal would only be kept
                    // against the next dated answer (`#3204`).
                    let doomed = gate == Some(crate::cache::sink::GateReason::Unrouted)
                        && state.providers.client_for(channel).is_none();
                    if doomed {
                        drop(read);
                    } else {
                        match state.message_cache.claim_refresh(key.clone()) {
                            Some(claim) if state.refresh_schedule.try_schedule(&view_key) => {
                                spawn_behind_cache_first(
                                    state,
                                    channel,
                                    request,
                                    read,
                                    claim,
                                    key,
                                    Vec::new(),
                                    0,
                                    None,
                                    no_copy,
                                );
                            }
                            _ => {
                                // The schedule is not due, or a read of the view is already
                                // running: the retry waits for the due instant as a condition
                                // and reads then, so landing never depends on the next poll.
                                drop(read);
                                spawn_behind_refresh_retry(
                                    state.clone(),
                                    channel.clone(),
                                    request.clone(),
                                    key,
                                    Vec::new(),
                                    1,
                                    no_copy,
                                );
                            }
                        }
                    }
                    crate::cache_first::note(crate::cache_first::Source::CacheFirst);
                    let list = request.view == crate::threads::TimelineView::Threads;
                    return Ok(Answered::StandIn(StoodIn {
                        held: crate::cache::sink::StaleTimeline {
                            messages: Vec::new(),
                            has_threads: miss.has_threads,
                            checked_ms: miss.checked_ms,
                            threads: Vec::new(),
                            has_more: false,
                            next_before: None,
                            notice: list.then(|| THREADS_BEING_READ.to_owned()),
                            reaches_start: false,
                            incomplete,
                        },
                        why,
                        dated: true,
                        miss: true,
                        miss_has_more: !miss.threads_empty_proven,
                    }));
                }
            }
        }
    }
    let deadline = tokio::time::Instant::now() + stand_in_wait(state, channel, request);
    // One read upstream of a view at a time, whoever asks (single-flight): a read that finds one
    // already under way waits for it to end, within the same wait, and is answered from the cache
    // if it has not. Under a provider that is rate-limiting or slow, the page's polls, other tabs
    // and the counts reads of All used to add a read each beside the one still waiting, on the
    // budget that was already spent.
    let claim = loop {
        if let Some(claim) = state.message_cache.claim_refresh(key.clone()) {
            break Some(claim);
        }
        if tokio::time::Instant::now() >= deadline {
            if let Some(held) = held_for(state, channel, request, excluded).await {
                log_stand_in(request, "busy", None);
                crate::cache_first::note(crate::cache_first::Source::StandIn);
                return Ok(Answered::StandIn(StoodIn {
                    held,
                    why: Some("The chat service is still answering an earlier read."),
                    dated: true,
                    miss: false,
                    miss_has_more: false,
                }));
            }
            if fails_fast() {
                return Err(too_slow(state));
            }
            // Nothing to stand in with: go upstream beside it, as every read used to.
            break None;
        }
        tokio::time::sleep(FLIGHT_POLL).await;
    };
    let reason = crate::read_reason::ReadReason::current();
    // `#614 timeline-read-failures`: a read the cache stands in for when it fails need not wait
    // out the provider's rate limits; giving up at the first leaves the route to everyone else.
    let hurried = fails_fast() || placing_under_limits(state, channel);
    let sink = std::sync::Arc::clone(&state.message_cache);
    let (noted_channel, noted_request) = (channel.clone(), request.clone());
    let mut running = tokio::spawn(reason.scope(crate::read_reason::hurry(hurried, async move {
        let _claim = claim;
        // By the cache's clock, which dates what it holds.
        let began_ms = sink
            .cache()
            .map_or_else(crate::store::now_ms, |cache| cache.now_ms());
        let (result, failed) = crate::upstream_profile::noting_failures(read.run()).await;
        if let Ok((page, _)) = &result {
            note_upstream_read(&sink, &noted_channel, &noted_request, page, began_ms);
        }
        (result, failed)
    })));
    let joined = match tokio::time::timeout_at(deadline, &mut running).await {
        Ok(joined) => joined,
        Err(_) => {
            if let Some(held) = held_for(state, channel, request, excluded).await {
                let (upstream, why) = if hurried && !fails_fast() {
                    (
                        "limited",
                        "The chat service is limiting how fast it can be read.",
                    )
                } else {
                    ("slow", "The chat service did not answer in time.")
                };
                log_stand_in(request, upstream, None);
                crate::cache_first::note(crate::cache_first::Source::StandIn);
                return Ok(Answered::StandIn(StoodIn {
                    held,
                    why: Some(why),
                    dated: true,
                    miss: false,
                    miss_has_more: false,
                }));
            }
            if fails_fast() {
                // The read runs on, and fills the cache for the next one.
                return Err(too_slow(state));
            }
            running.await
        }
    };
    let (result, failed) = joined.map_err(|_| {
        OpError::Chat(ChatError::Transport(
            "the timeline read stopped before it answered".to_owned(),
        ))
    })?;
    if let Some(failed) = failed.clone() {
        crate::upstream_profile::note_failure_of(failed);
    }
    match result {
        Ok(answer) => Ok(Answered::Upstream(Box::new(answer))),
        Err(error) => {
            let Some(why) = stand_in_for(&error) else {
                return Err(error);
            };
            match held_for(state, channel, request, excluded).await {
                Some(held) => {
                    log_stand_in(request, "failed", Some(&error));
                    crate::cache_first::note(crate::cache_first::Source::StandIn);
                    Ok(Answered::StandIn(StoodIn {
                        held,
                        why: Some(why),
                        dated: true,
                        miss: false,
                        miss_has_more: false,
                    }))
                }
                // `#2847 held-gates-dated-answer`: a gate that closed while
                // the read ran (an erase queued, access marked in doubt)
                // answers dated and empty by name, not with the failure.
                None => {
                    let ask = Ask::Timeline {
                        view: request.view,
                        thread: request.thread_id.clone(),
                        limit: usize::from(request.limit.max(1)),
                    };
                    match state
                        .message_cache
                        .miss_timeline(channel, &ask, excluded)
                        .await
                    {
                        Some(crate::cache::sink::MissAnswer::Gated(reason)) => {
                            log_stand_in(request, "failed", Some(&error));
                            crate::cache_first::note(crate::cache_first::Source::StandIn);
                            Ok(Answered::StandIn(StoodIn {
                                held: crate::cache::sink::StaleTimeline {
                                    messages: Vec::new(),
                                    has_threads: false,
                                    checked_ms: None,
                                    threads: Vec::new(),
                                    has_more: false,
                                    next_before: None,
                                    notice: None,
                                    reaches_start: false,
                                    incomplete: None,
                                },
                                why: Some(reason.words()),
                                dated: true,
                                miss: true,
                                miss_has_more: true,
                            }))
                        }
                        _ => Err(error),
                    }
                }
            }
        }
    }
}

/// How lately the message cache must have listed a view's newest end, by any read of it (the live
/// poller's every minute, the relist's, a page's), for a page's read of a live-fed channel answered
/// from the cache to begin no upstream read behind it ([`behind_read_wanted`]). Inside the page's two
/// minutes before it calls a copy stale, so such an answer never shows as one.
pub const LISTED_FRESH: std::time::Duration = std::time::Duration::from_secs(90);

/// Whether a page's read answered from the cache first begins an upstream read of its view behind
/// the answer. Not for a live-fed channel's message view whose newest end the cache listed within
/// [`LISTED_FRESH`]: the live feed and that listing already brought what the read would, and each
/// such read spent a call of the provider's rate limit per page poll. `#695 vt-behind-reads`: on the
/// live Slack instance they were the largest single caller of a 120-a-minute budget the owner's other
/// tools share. Always for the thread list, whose way back only an upstream list gives, for a view
/// no read has listed or none lately, and for an answer the copy itself says may be missing
/// replies ([`crate::cache::sink::CopyIncomplete`]): a fresh listing of Main does not bring a
/// short thread's replies, so it must not suppress the read that would (`#2845
/// discord-all-cache-answer`). The answer is marked as the cache's either way
/// (`refresh_failed`), so the page answers for nothing it lacks.
fn behind_read_wanted(
    state: &AppState,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
    held: &crate::cache::sink::StaleTimeline,
) -> bool {
    if matches!(
        crate::read_reason::ReadReason::current(),
        crate::read_reason::ReadReason::Place | crate::read_reason::ReadReason::ReplyPlace
    ) {
        // The unplaced message may have arrived after any fresh listing.
        return true;
    }
    if request.view == crate::threads::TimelineView::Threads
        || held.incomplete.is_some()
        || !crate::recent::live_fed(state, channel)
    {
        return true;
    }
    let Some(checked_ms) = held.checked_ms else {
        return true;
    };
    let now_ms = state
        .message_cache
        .cache()
        .map_or_else(crate::store::now_ms, |cache| cache.now_ms());
    now_ms.saturating_sub(checked_ms) > i64::try_from(LISTED_FRESH.as_millis()).unwrap_or(i64::MAX)
}

/// The order [`publish_behind_page`] puts a page's messages on the live
/// stream: the page's own, oldest first, except that a root standing after
/// a reply of its thread moves to just ahead of the first such reply
/// (`#3470`).
///
/// A subscriber needs the root before its own replies, and nothing more.
/// Egress classes a live frame by point lookup, from the store and from
/// roots the copy or the hub holds, so a reply that drains before anything
/// names its thread can go out unmarked; the page likewise counts a fresh
/// reply on the root's row only where it holds that root. An oldest-first
/// page already satisfies that wherever a root predates its replies, which
/// is the ordinary shape.
///
/// Publishing every root in the page first was stronger than that need, and
/// it cost the stream its order. The page does insert each arrival by time,
/// so no row ended up drawn in the wrong place for good, but an arrival put
/// in above the foot doesn't get the chance to join the row over it the way
/// a foot arrival does, and a call is relayed messages in the order the
/// stream carries them. A newer plain message therefore shouldn't precede
/// older replies it has nothing to do with, and it doesn't here.
fn behind_page_order(messages: &[Message]) -> Vec<&Message> {
    let mut root_of_thread: std::collections::HashMap<&str, usize> =
        std::collections::HashMap::new();
    let mut by_id: std::collections::HashMap<&MessageId, usize> = std::collections::HashMap::new();
    for (at, message) in messages.iter().enumerate() {
        by_id.entry(&message.id).or_insert(at);
        if let Some(thread) = message.thread.as_ref().filter(|thread| thread.is_root) {
            root_of_thread.entry(thread.id.as_str()).or_insert(at);
        }
    }
    let mut sent = vec![false; messages.len()];
    let mut order = Vec::with_capacity(messages.len());
    for (at, message) in messages.iter().enumerate() {
        if sent[at] {
            continue;
        }
        // A reply whose root this page carries later: that root goes first.
        // The thread names it where the root carries a record, and the root
        // id where it doesn't — a bridge root can arrive threadless beside
        // replies that name it.
        if let Some(thread) = message.thread.as_ref().filter(|thread| !thread.is_root) {
            let root = root_of_thread.get(thread.id.as_str()).copied().or_else(|| {
                thread
                    .root_message_id
                    .as_ref()
                    .and_then(|id| by_id.get(id).copied())
                    .filter(|root| {
                        messages[*root]
                            .thread
                            .as_ref()
                            .is_none_or(|held| held.is_root)
                    })
            });
            if let Some(root) = root.filter(|root| !sent[*root]) {
                sent[root] = true;
                order.push(&messages[root]);
            }
        }
        sent[at] = true;
        order.push(message);
    }
    order
}

/// Publish what a behind read found that its answer did not hold: its messages by live
/// event, as the poller's read of them would put them there (`#1227 poll-storm-stale-thread`:
/// the page no longer reads again in seconds to collect them), and for a thread list its
/// summaries and way back as one `threads` event, so the list folds them in with no further
/// request (`#2848 cache-miss-at-once`). A message already out is not published again (the
/// hub remembers what it published); a summary's root goes out as a message first, so Main
/// gains the row the card stands on.
/// Publish what a behind read brought that the dated answer had not: its new messages
/// as message events, and for a Threads read the landed list as a `threads` event.
/// The page is stamped with the serve-time thread facts first (`#2919`: binding,
/// pinned, root_done), as a served list read stamps its summaries, so the event's
/// summaries order and mark exactly as the read that brought them would have.
///
/// `read` dates every message for the copy, as the poller's publishes are
/// dated. Classification and the facts run between the read landing and
/// the publish, so offering the rows as of now would move them to whenever
/// that work finished: an edit or deletion learned meanwhile could be
/// undone, and a request whose snapshot was pinned after the publish
/// would find rows observed at or after it asked and judge the whole
/// evaluation late. The read's own listing already offered these rows, so
/// the publish has nothing newer to say about when they were seen.
///
/// The messages go out in the page's own order, oldest first, with one
/// exception: a root the page carries after a reply of its thread is pulled
/// ahead of that reply ([`behind_page_order`]).
async fn publish_behind_page(
    state: &AppState,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
    page: &crate::threads::TimelinePage,
    served: &[Message],
    observed_ms: i64,
    read: Option<crate::cache::ReadStart>,
) {
    let mut stamped = page.clone();
    // `#3453`: classification first, then the stamp, then the facts. The
    // broadcast is shared, so the flag can't be applied here — each stream
    // filters for its own subscriber — but a shown system summary must
    // never have picked up an unread count or a `root_done` on its way
    // through, and only stamping ahead of the facts prevents that. The
    // stamp is the hub's own, which adds no transcript class to a message:
    // see `stamp_page_for_hub`. A behind read is this server's own read,
    // since the test credential spawns none, so what it proves gets
    // recorded; a reply published ahead of its weekly root would otherwise
    // reach egress with nothing in the store naming its thread.
    //
    // The request decides how the page classes (`#3470`), as the timeline
    // always had it: a thread detail from its held root, where bridge
    // replies may name none, and a channel page from the roots only the
    // hub holds. A store that can't answer leaves the page without facts
    // and without a threads broadcast, rather than counting infrastructure
    // as unread or listing it unmarked. Its messages still go to the hub,
    // where the funnel now holds the trace-classed ones it would have
    // dropped; the list itself waits for a later read, since a broadcast
    // nobody could class isn't something a queue can make safe.
    let classed = match classification_for_request_page(
        state,
        channel,
        request,
        &stamped,
        Writes::Store,
    )
    .await
    {
        Ok(classification) => {
            classification.stamp_page_for_hub(&mut stamped);
            attach_thread_facts(state, channel, &mut stamped, &classification, false).await;
            true
        }
        Err(error) => {
            tracing::warn!(%error, "a behind page could not be classed; its messages carry no thread facts and its list is not broadcast");
            false
        }
    };
    let page = &stamped;
    // A summary's root before the list it stands in (`#3470` cold review),
    // as a root stands before its own replies below, so a subscriber can't
    // drain either before the root that classes its thread reaches the hub.
    if request.view == crate::threads::TimelineView::Threads {
        for summary in &page.threads {
            if let Some(root) = &summary.root {
                if !served.iter().any(|was| was.id == root.id) {
                    state
                        .live
                        .publish_read(channel, root.clone(), read.clone(), !classed);
                }
            }
        }
    }
    for message in behind_page_order(&page.messages) {
        if served.iter().any(|was| was.id == message.id) {
            continue;
        }
        match &message.thread {
            Some(thread) if !thread.is_root => {
                state
                    .live
                    .publish_reply_read(channel, message.clone(), read.clone(), !classed);
            }
            _ => {
                state
                    .live
                    .publish_read(channel, message.clone(), read.clone(), !classed);
            }
        }
    }
    if request.view == crate::threads::TimelineView::Threads && classed {
        state
            .live
            .publish_threads(crate::contract::LiveThreadsEvent {
                channel_id: channel.clone(),
                threads: page.threads.clone(),
                next_before: page.next_before.clone(),
                has_more: page.has_more,
                observed_ms,
            });
    }
}

/// Read `read` upstream behind a page answered from the cache first, under `claim`, and keep its
/// answer for the page's next read of the view from the same cursor (`crate::cache_first::Landed`);
/// then put right by live event what was `served` that the read proved edited or deleted, as a
/// served page's refresh does ([`publish_serve_corrections`]). Under the request's reason, giving
/// up at the first rate limit: nobody waits on it, and live ingestion keeps the cache current
/// meanwhile. `#622 cache-first-reads`.
#[allow(clippy::too_many_arguments)]
fn spawn_behind_cache_first(
    state: &AppState,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
    read: UpstreamTimeline,
    claim: RefreshClaim,
    key: RefreshKey,
    served: Vec<Message>,
    attempt: u32,
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
    no_copy: bool,
) {
    // `#1715 vibe-talk-refresh-refused-stale-page`: an owner-facing refresh, budgeted
    // at three quarters of each ceiling (`#3215 delivery-latency`), and patient — a hurried
    // read is refused at once at the ceiling, which is how the refresh starved while
    // relist and the live poller waited for room and took it. The exception is the
    // reads that fail fast by contract (the right column's and All's counts,
    // [`fails_fast`]): they keep their reason and their hurry, as the cache answers
    // them (`#614 timeline-read-failures`).
    let standing = crate::read_reason::ReadReason::current();
    // A placement behind read keeps its Place reason and hurries only
    // while the provider limits (`#2849 slackthread-place-cache-first`):
    // hurry is the give-up-at-first-limit pacing, evaluated at spawn.
    let placing = matches!(
        standing,
        crate::read_reason::ReadReason::Place | crate::read_reason::ReadReason::ReplyPlace
    );
    let hurried = matches!(
        standing,
        crate::read_reason::ReadReason::Side | crate::read_reason::ReadReason::Counts
    ) || (placing && placing_under_limits(state, channel));
    let reason = if hurried || placing {
        standing
    } else if request.view == crate::threads::TimelineView::Thread {
        crate::read_reason::ReadReason::ThreadRefresh
    } else {
        crate::read_reason::ReadReason::Refresh
    };
    let (state, channel, request) = (state.clone(), channel.clone(), request.clone());
    // As the request's own read would have been versioned: from before it began.
    let began_ms = crate::store::now_ms();
    let fetch_began = std::time::Instant::now();
    let generation = state.landed.generation();
    drop(tokio::spawn(reason.scope(crate::read_reason::hurry(
        hurried,
        async move {
            let _claim = claim;
            let _permit = permit;
            let noted_ms = state
                .message_cache
                .cache()
                .map_or_else(crate::store::now_ms, |cache| cache.now_ms());
            let view_key = RefreshKey::view(
                channel.clone(),
                request.view,
                request.thread_id.as_deref(),
            );
            // Before the read consumes its fill: when it began is when
            // what it found was seen, however long publishing takes.
            let read_start = read.fill.as_ref().map(crate::cache::Fill::read_start);
            match read.run().await {
                Ok((page, position)) => {
                    state.refresh_schedule.note_outcome(&view_key, true);
                    note_upstream_read(&state.message_cache, &channel, &request, &page, noted_ms);
                    let owed = page.owed_threads.clone();
                    let retry_served = page.messages.clone();
                    let retry_key = key.clone();
                    // Kept before publishing: a page that folds the event and reads
                    // again at once must find the landed answer already kept.
                    let publish_page = page.clone();
                    let landed = crate::cache_first::LandedAnswer::Page(Box::new(
                        crate::cache_first::LandedRead {
                            page,
                            position,
                            began_ms,
                            fetch_began,
                        },
                    ));
                    if no_copy {
                        // Past one poll, miss-only (`#3204`): no copy will
                        // fill, so the landed page is the next poll's rows;
                        // a copy that fills meanwhile is never passed over.
                        state.landed.keep_for_miss(
                            key,
                            request.after.clone(),
                            generation,
                            landed,
                            crate::cache_first::OLDER_KEPT,
                        );
                    } else {
                        state.landed.keep(key, request.after.clone(), generation, landed);
                    }
                    publish_behind_page(
                        &state,
                        &channel,
                        &request,
                        &publish_page,
                        &served,
                        noted_ms,
                        read_start,
                    )
                    .await;
                    publish_serve_corrections(&state, &channel, served).await;
                    // `#2278`: threads this read left out are re-read on the schedule,
                    // not by the next poll happening to reach them.
                    if !owed.is_empty() {
                        state.refresh_schedule.note_refusal(&view_key);
                        spawn_behind_refresh_retry(
                            state.clone(),
                            channel.clone(),
                            request.clone(),
                            retry_key,
                            retry_served,
                            attempt + 1,
                            no_copy,
                        );
                    }
                }
                Err(error) if stand_in_for(&error).is_none() => {
                    state.refresh_schedule.note_outcome(&view_key, false);
                    note_refresh_failure(&state, &view_key, &error);
                    // An expired cursor or an access answer: the next read answers with it, as it
                    // would have read it itself, where the page learns to read the newest page or
                    // that the channel is gone. Never hidden behind the cache for good.
                    tracing::info!(
                        consumer = "cache_first",
                        view = ?request.view,
                        forward = request.after.is_some(),
                        error = error.code(),
                        "the read behind a page answered from the message cache was refused; the \
                         next read answers with the refusal"
                    );
                    if channel_blocked(&state, &channel, &served).await {
                        for was in served {
                            state.live.publish_correction(
                                &channel,
                                crate::live::LiveKind::Delete,
                                was.clone(),
                                &was,
                            );
                        }
                    }
                    // Kept past one poll (`OLDER_KEPT`, not `LANDED_KEPT`): at the
                    // page's 45s cadence a 15s refusal normally expired unseen and
                    // the view looped on stand-ins (`#2280` S2).
                    state.landed.keep_for(
                        key,
                        request.after.clone(),
                        generation,
                        crate::cache_first::LandedAnswer::Refused(error),
                        crate::cache_first::OLDER_KEPT,
                    );
                }
                Err(error) => {
                    // `#1715 vibe-talk-refresh-refused-stale-page` + `#2280` S2: a
                    // refusal by this server's own budget retries soon, an ordinary
                    // failure on its back-off — either way in a task of its own, not
                    // standing until the next owner read. Hurried reads keep their
                    // fail-fast contract and retry nothing here, except a
                    // placing correction (`#2849` residual).
                    let refused = match &error {
                        OpError::Chat(chat) => chat.never_sent(),
                        _ => false,
                    };
                    if !hurried || placing {
                        if refused {
                            state.refresh_schedule.note_refusal(&view_key);
                        } else {
                            state.refresh_schedule.note_outcome(&view_key, false);
                            note_refresh_failure(&state, &view_key, &error);
                        }
                        spawn_behind_refresh_retry(
                            state.clone(),
                            channel.clone(),
                            request.clone(),
                            key.clone(),
                            served.clone(),
                            attempt + 1,
                            no_copy,
                        );
                    } else {
                        state.refresh_schedule.note_outcome(&view_key, false);
                        note_refresh_failure(&state, &view_key, &error);
                    }
                    tracing::info!(
                        consumer = "cache_first",
                        view = ?request.view,
                        forward = request.after.is_some(),
                        error = error.code(),
                        "the read behind a page answered from the message cache failed; the next \
                         read is answered from the cache again, dated by the last read that answered"
                    );
                }
            }
        },
    ))));
}

/// Schedule the re-read a page still owed threads' replies needs (`#2278`): the same
/// bounded retry a failed refresh gets, begun from a provider-first answer whose page
/// named what it left out. Newest reads only — a step back has the older walk's own
/// retries (`#2264`).
fn spawn_owed_retry(
    state: &AppState,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
    page: &crate::threads::TimelinePage,
) {
    if page.owed_threads.is_empty() || request.before.is_some() {
        return;
    }
    // Counts only: which threads, never what they say.
    tracing::info!(
        consumer = "cache_first",
        view = ?request.view,
        owed = page.owed_threads.len(),
        "an All read left threads' replies out; re-reading owed replies on the schedule"
    );
    state.refresh_schedule.note_refusal(&RefreshKey::view(
        channel.clone(),
        request.view,
        request.thread_id.as_deref(),
    ));
    spawn_behind_refresh_retry(
        state.clone(),
        channel.clone(),
        request.clone(),
        flight_key(channel, request),
        page.messages.clone(),
        1,
        false,
    );
}

/// Retry a refused, failed or still-owed refresh behind a cache-first answer, on the
/// refresh schedule's own due instant: wait until it is due (a condition on the
/// schedule, not the next owner read), then read once more, as an owner-facing
/// refresh. Attempts of every kind together are bounded by
/// [`REFRESH_REFUSAL_RETRIES`]/[`REFRESH_FAILURE_RETRIES`], and each fetch by the
/// schedule's retry permits ([`crate::cache_first::MAX_RETRY_FETCHES`] across every
/// channel, through the provider's own budget as any read). Past the bound the copy
/// stands dated until the next scheduled refresh. `#1715
/// vibe-talk-refresh-refused-stale-page`, `#2280` S2.
fn spawn_behind_refresh_retry(
    state: AppState,
    channel: ChannelId,
    request: crate::threads::TimelineRequest,
    key: RefreshKey,
    served: Vec<Message>,
    attempt: u32,
    no_copy: bool,
) {
    if attempt > REFRESH_REFUSAL_RETRIES.max(REFRESH_FAILURE_RETRIES) {
        // Counts only: the answered page already said replies were missing.
        tracing::warn!(
            consumer = "cache_first",
            view = ?request.view,
            attempts = attempt - 1,
            "a refresh behind a page answered from the message cache exhausted its retries; it stands until the next scheduled refresh"
        );
        return;
    }
    let reason = if request.view == crate::threads::TimelineView::Thread {
        crate::read_reason::ReadReason::ThreadRefresh
    } else {
        crate::read_reason::ReadReason::Refresh
    };
    drop(tokio::spawn(reason.scope(crate::read_reason::hurry(
        false,
        async move {
            let view_key =
                RefreshKey::view(channel.clone(), request.view, request.thread_id.as_deref());
            // A claim still busy when this retry comes due is not a
            // dropped correction: the schedule this attempt spent says
            // when to look again, bounded as the attempts are.
            let mut claim = None;
            for _ in 0..=REFRESH_FAILURE_RETRIES {
                state.refresh_schedule.wait_until_due(&view_key).await;
                if !state.refresh_schedule.try_schedule(&view_key) {
                    return;
                }
                claim = state.message_cache.claim_refresh(key.clone());
                if claim.is_some() {
                    break;
                }
            }
            let Some(claim) = claim else {
                return;
            };
            if allowed(&state, channel.as_str()).await.is_err() {
                return;
            }
            // The retry reads as the refresh it retries: through the same
            // behind-read machinery, so a forward read resumes from its
            // cursor as the foreground read did (`#2848 cache-miss-at-once`:
            // a plain timeline fetch of a generic forward cursor is refused
            // by the provider, and the retry could never land), what it
            // brings fills the copy under the server's own refresher grant,
            // and its outcome — landed, refused, failed, still owed — is
            // kept, published and bounded exactly as a poll-driven refresh's
            // is, with this attempt spent.
            let resumed = match request.after.as_deref() {
                Some(raw) => match crate::timeline_forward::decode(
                    raw,
                    &channel,
                    request.view,
                    request.thread_id.as_deref(),
                ) {
                    Ok(resumed) => Some(resumed),
                    Err(_) => {
                        state.refresh_schedule.note_outcome(&view_key, false);
                        state.landed.keep_for(
                            key,
                            request.after.clone(),
                            state.landed.generation(),
                            crate::cache_first::LandedAnswer::Refused(OpError::CursorMismatch),
                            crate::cache_first::OLDER_KEPT,
                        );
                        return;
                    }
                },
                None => None,
            };
            let timeline_read = if resumed.is_some() {
                crate::cache::observe::TimelineRead::Forward
            } else {
                crate::cache::observe::TimelineRead::Newest
            };
            let read = UpstreamTimeline {
                state: state.clone(),
                channel: channel.clone(),
                request: request.clone(),
                resumed,
                held: (request.view == crate::threads::TimelineView::Flat
                    && state.message_cache.cache_open())
                .then(|| {
                    std::sync::Arc::clone(&state.message_cache)
                        as std::sync::Arc<dyn crate::held_replies::HeldReplies>
                }),
                shadow: None,
                fill: state.message_cache.begin(
                    &crate::cache::FillGrant::server(crate::cache::ServerFill::Refresher),
                    &channel,
                ),
                timeline_read,
            };
            let permit = state.refresh_schedule.retry_permit().await;
            spawn_behind_cache_first(
                &state,
                &channel,
                &request,
                read,
                claim,
                key,
                served,
                attempt,
                Some(permit),
                no_copy,
            );
        },
    ))));
}

/// Whether this read fails once [`stand_in_after`] has passed with nothing to stand in with,
/// rather than waiting for upstream: the right column's reads and All's counts read, which the
/// page makes again by itself and which nobody is waiting on. `#614 timeline-read-failures`: they
/// waited out the provider's whole rate-limit budget and then answered 502 after 16-47 s.
fn fails_fast() -> bool {
    use crate::read_reason::ReadReason;
    matches!(ReadReason::current(), ReadReason::Side | ReadReason::Counts)
}

/// The error a read that [`fails_fast`] answers with once [`stand_in_after`] has passed.
fn too_slow(state: &AppState) -> OpError {
    OpError::Chat(ChatError::Transport(format!(
        "the chat service did not answer within {} ms and this server holds nothing to answer \
         with; the read runs on and fills the cache for the next one",
        stand_in_after(&state.config).as_millis()
    )))
}

/// How often a read waiting for another read of its view to end looks again.
const FLIGHT_POLL: std::time::Duration = std::time::Duration::from_millis(50);

/// How many times one owner-facing refresh retries in its own task after this server's
/// budget refuses it, each time waiting until the refresh schedule says it is due.
/// `#1715 vibe-talk-refresh-refused-stale-page`.
const REFRESH_REFUSAL_RETRIES: u32 = 4;

/// How many times one refresh episode retries after an ordinary failure, or re-reads
/// for threads still owed (`#2278`), attempts of every kind counted together in the
/// retry task. Past it the copy stands dated (its page already said replies were
/// missing) until the next scheduled refresh owes it again. `#2280` S2.
const REFRESH_FAILURE_RETRIES: u32 = 4;

/// The single-flight key of an upstream timeline read: a newest page's is the one its serve's
/// refresh claims ([`RefreshKey::timeline`]), so a stand-in read and a refresh never run together
/// either; every catch-up of one view shares another, whatever cursor it continues from.
fn flight_key(channel: &ChannelId, request: &crate::threads::TimelineRequest) -> RefreshKey {
    if request.after.is_some() {
        RefreshKey::timeline_forward(channel.clone(), request.view, request.thread_id.as_deref())
    } else {
        RefreshKey::timeline(
            channel.clone(),
            request.view,
            request.thread_id.as_deref(),
            request.limit,
        )
    }
}

/// Why the cache may answer for a read `error` failed, in a sentence for the reader; `None` when
/// it may not. Only a provider failing as a provider fails: unreachable, slow, rate-limited, or
/// answering with a server error or an answer it cannot parse. Never a refusal of this server's own, an expired cursor
/// (the page reads the newest page instead), or an access answer — refused, forbidden, not found —
/// which says the channel may no longer be readable at all. `#611 timeline-read-failures`.
fn stand_in_for(error: &OpError) -> Option<&'static str> {
    use crate::upstream_profile::Outcome;
    let OpError::Chat(error) = error else {
        return None;
    };
    match Outcome::of(error) {
        Outcome::RateLimited => Some("The chat service is limiting how fast it can be read."),
        Outcome::Transport => Some("The chat service could not be reached."),
        Outcome::ServerError | Outcome::UnexpectedStatus | Outcome::Shape => {
            Some("The chat service answered with an error.")
        }
        // Any other 4xx may be a provider saying the channel is gone (a 410, a bridge's 400):
        // never hidden behind the cache.
        Outcome::ClientError
        | Outcome::Ok
        | Outcome::Unauthorized
        | Outcome::Forbidden
        | Outcome::NotFound
        | Outcome::Refused
        | Outcome::CursorExpired
        | Outcome::Abandoned => None,
    }
}

/// Note how a view's refresh failed, for the stale reason its next dated page carries
/// (`#2582 freshness-pill-blames-provider`): only a chat failure classifies; anything else
/// is no blame. Call after `note_outcome` with `false`, which clears the older kind first.
fn note_refresh_failure(state: &AppState, view_key: &RefreshKey, error: &OpError) {
    let kind = match error {
        OpError::Chat(chat) => crate::cache_first::RefreshFailure::of(chat),
        _ => crate::cache_first::RefreshFailure::Other,
    };
    state.refresh_schedule.note_failure(view_key, kind);
}

/// One line for a read the cache answered in upstream's place: which view, and why. Counts and
/// words only, as every cache line: never a channel's content.
fn log_stand_in(
    request: &crate::threads::TimelineRequest,
    upstream: &str,
    error: Option<&OpError>,
) {
    tracing::warn!(
        consumer = "timeline_stand_in",
        view = ?request.view,
        forward = request.after.is_some(),
        upstream,
        error = error.map(|error| error.code()).unwrap_or("-"),
        "a timeline read was answered from the message cache because upstream {upstream}; the \
         page says so, and the read upstream runs on to refresh the cache"
    );
}

/// The page a read the cache stood in for answers with: what the cache held, as of when the scope's
/// newest end was last read, saying why, and proving nothing by what it lacks. Its backward cursor
/// is this server's own, as a served page's is (`#510 cache-serve-every-read`), and so is its
/// forward one. `#611 timeline-read-failures`.
async fn stood_in(
    state: &AppState,
    channel: ChannelInfo,
    request: &crate::threads::TimelineRequest,
    stood: StoodIn,
    excluded: &Excluded,
) -> Result<(ChannelInfo, crate::threads::TimelinePage), OpError> {
    use crate::timeline_forward as forward;
    let StoodIn {
        held,
        why,
        dated,
        miss,
        miss_has_more,
    } = stood;
    let incomplete = incompleteness(state, &channel.id, request, &held, excluded).await;
    // `#622 cache-first-reads`: the copy is as new as the latest upstream read of the view that
    // answered, when that is later than the cache's latest listing of the view's newest end (a
    // catch-up read lists nothing, but brings everything that changed).
    let read_ms = state.landed.read_ms(&crate::cache::sink::RefreshKey::view(
        channel.id.clone(),
        request.view,
        request.thread_id.as_deref(),
    ));
    let checked_ms = match (held.checked_ms, read_ms) {
        (Some(checked), Some(read)) => Some(checked.max(read)),
        (checked, read) => checked.or(read),
    };
    let thread = request.thread_id.as_deref();
    // `#614 timeline-read-failures`: a thread list has no messages to step back from; its next
    // page back is read upstream, from the newest, as a page with no cursor reads it.
    let list = request.view == crate::threads::TimelineView::Threads;
    // `#650 cache-first-older-reads`: nor a page the file holds from the view's start.
    // A miss has no rows to encode a cursor from, and no way back to give: older
    // history is unknown, not absent (`#2848 cache-miss-at-once`).
    let next_before = if miss {
        None
    } else if list {
        held.next_before
    } else if held.reaches_start {
        None
    } else {
        Some(crate::timeline_served::encode(
            &channel.id,
            request.view,
            thread,
            &held.messages,
        )?)
    };
    let oldest_seen = held
        .messages
        .iter()
        .chain(
            held.threads
                .iter()
                .filter_map(|summary| summary.root.as_ref()),
        )
        .filter_map(|message| message.observed_ms)
        .min();
    // A shortfall nobody can date is still a shortfall (`#3470`).
    // `incompleteness` answers only with an instant beside its sentence,
    // and a forum channel may have none to give — its Main page carries a
    // notice, so it lists with no proof and records no head — which left
    // an empty miss with no `refresh_failed` at all, read as a list proven
    // empty. The sentence stands here, dated by whatever else the answer
    // can be dated by below.
    let (dated, why) = match &incomplete {
        Some(incomplete) => (true, Some(incomplete.why.clone())),
        None => match &held.incomplete {
            Some(incomplete) => (true, Some(incomplete.why.clone())),
            None => (dated, why.map(str::to_owned)),
        },
    };
    let as_of = match &incomplete {
        Some(incomplete) => Some(incomplete.as_of_ms),
        None => checked_ms
            .or(oldest_seen)
            .or_else(|| miss.then(crate::store::now_ms)),
    };
    let mut page = crate::threads::TimelinePage {
        messages: held.messages,
        threads: held.threads,
        has_threads: held.has_threads,
        observed_ms: held.checked_ms.or(oldest_seen),
        settled_below_ms: None,
        has_more: if miss {
            miss_has_more
        } else {
            // The cached list carries no cursor of its own (`#3470`), so
            // its own `has_more` stands beside the cursor's.
            next_before.is_some() || held.has_more
        },
        next_before,
        notice: held.notice,
        // A failure says how old the copy is. An answer beside a live feed is as new as the feed.
        as_of: dated
            .then(|| as_of.map(crate::clock::iso_from_ms))
            .flatten(),
        refresh_failed: why,
        newest_read_ms: checked_ms.filter(|_| {
            held.incomplete
                .as_ref()
                .is_some_and(|short| short.replies_only)
                && state.live.unreconciled(&channel.id).is_none()
        }),
        ..crate::threads::TimelinePage::default()
    };
    // `#2582 freshness-pill-blames-provider`: why the copy is old, when the schedule knows —
    // stamped only on a dated page, which is the only kind the pill ever explains.
    if page.as_of.is_some() {
        let view_key = RefreshKey::view(
            channel.id.clone(),
            request.view,
            request.thread_id.as_deref(),
        );
        page.stale_reason = state.refresh_schedule.stale_reason(&view_key);
        if page.stale_reason == Some(crate::threads::StaleReason::NotScheduled)
            && state
                .refresh_schedule
                .should_log_not_scheduled(&view_key, std::time::Instant::now())
        {
            tracing::warn!(
                consumer = "stale_reason",
                channel = %channel.id,
                view = ?request.view,
                "a timeline page was answered from this server's copy for a view no refresh \
                 has been scheduled for; the page says the copy is old and blames nobody"
            );
        }
    }
    if miss && request.after.is_some() {
        // A forward miss claims no progress: an empty delta at the request's own cursor,
        // so the next forward read asks from where this one did.
        page.delta = Some(crate::threads::TimelineDelta {
            more: false,
            complete: false,
            deleted: Vec::new(),
            removed_threads: Vec::new(),
        });
        page.next_after = request.after.clone();
    } else {
        page.next_after = Some(forward::encode(
            &channel.id,
            request.view,
            thread,
            &forward::Forward::Generic(forward::position_of(&page, request.view)),
        )?);
    }
    let noise = crate::noise::filter_for(state, &channel.id).await;
    stamp(state, &mut page.messages);
    noise.mark(&mut page.messages);
    for summary in &mut page.threads {
        if let Some(root) = &mut summary.root {
            stamp(state, std::slice::from_mut(root));
            noise.mark(std::slice::from_mut(root));
        }
    }
    Ok((channel, page))
}

/// Why an answer from this server's copy may be missing messages, and the instant it is complete
/// up to. `#708 vt-live-push`.
struct Incomplete {
    why: String,
    as_of_ms: i64,
}

/// Whether `held`, this server's copy answering `request`, may be missing messages: a thread
/// whose root counts more replies than the copy holds, or a channel whose latest live read failed,
/// left replies unread, or whose event stream lost or could not apply records
/// ([`crate::live::LiveHub::unreconciled`]). The owner's rule (2026-10-30): the server never
/// presents a view as complete when it knows, or cannot rule out, that messages are missing.
///
/// Such an answer says why (`refresh_failed`), and is dated (`as_of`) no later than the instant
/// it is known complete to: the latest listing of the view's newest end for a short thread, or the
/// thread's root when no listing reached it (a thread the poller's replies alone brought proves
/// nothing between them); for a channel, when its last live read that ended well began. Never by
/// when its rows were last seen: a root read again on every Main read is seen often, and dated so
/// the page took a thread missing three replies for one brought up to date a minute ago.
async fn incompleteness(
    state: &AppState,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
    held: &crate::cache::sink::StaleTimeline,
    excluded: &Excluded,
) -> Option<Incomplete> {
    // What nothing newer than is proven, when no listing dates the copy: its oldest message.
    let oldest_created = held
        .messages
        .iter()
        .filter_map(|message| message.id.created_at_ms())
        .min();
    let mut found: Option<Incomplete> = None;
    let mut add = |why: String, as_of_ms: Option<i64>| {
        let Some(as_of_ms) = as_of_ms else {
            return;
        };
        match &mut found {
            Some(held) if held.as_of_ms <= as_of_ms => {}
            _ => found = Some(Incomplete { why, as_of_ms }),
        }
    };
    // A thread this view leaves out earns no shortfall sentence (`#3470`):
    // the route clears a hidden detail's dated fields anyway, but the
    // sentence shouldn't be counted, or dated from, in the first place.
    // The channel's own doubt below stays, since an unreconciled live read
    // may have lost ordinary messages too.
    if request.view == crate::threads::TimelineView::Thread {
        if let Some(thread) = request.thread_id.as_deref().filter(|thread| {
            !excluded.contains_thread(thread)
                && !held
                    .messages
                    .iter()
                    .any(|message| excluded.excludes_message(message))
        }) {
            if let Some(short) = state.message_cache.thread_shortfall(channel, thread).await {
                add(
                    format!(
                        "This thread's first message counts {} replies and this server holds {}; \
                         the rest have not been read from the chat service yet.",
                        short.counted, short.held
                    ),
                    held.checked_ms.or(short.root_ms).or(oldest_created),
                );
            }
        }
    }
    if let Some(unreconciled) = state.live.unreconciled(channel) {
        add(
            unreconciled.why.to_owned(),
            unreconciled.since_ms.or(held.checked_ms).or(oldest_created),
        );
    }
    // What the copy itself found short putting All or the thread list together (`#2845
    // discord-all-cache-answer`): dated no later than the short piece's own instant.
    if let Some(incomplete) = &held.incomplete {
        add(
            incomplete.why.clone(),
            incomplete.as_of_ms.or(held.checked_ms).or(oldest_created),
        );
    }
    found
}

/// How long after the claims a step back answered from the file rests on were listed the step is
/// read upstream behind the answer ([`older_from_cache`]): within it, what the file holds of the
/// stretch is as fresh as the period Slack's own memory of a thread's replies is trusted for
/// (fifteen minutes, as the cache's held threads). `#650 cache-first-older-reads`.
pub const OLDER_REFRESH_AFTER_MS: i64 = 15 * 60 * 1000;

/// One step back from a page answered from the cache, answered from the file: at once, with no
/// read upstream before the answer, when its claims prove the step whole — and, since
/// `#2066 vibe-talk-page-freeze`, also when they prove only its covered suffix
/// (`crate::cache::below`): the rows down to the first coverage gap, marked
/// `refresh_failed` like a stand-in, always with more below and this server's cursor at
/// the oldest row SERVED, so the next step continues from there and no row that could
/// stand in the gap is ever claimed absent. `None` when neither holds, and the step
/// reads upstream as before ([`step_back_from_served`], raced). `#650
/// cache-first-older-reads`.
///
/// After `#622 cache-first-reads` every newest page the page read came from the cache with this
/// server's own cursor, so every step back walked the provider from its newest page, 2.6 s and once
/// 21 s, though the cache holds the channel's whole history. The answer is the scope's newest
/// messages below the page's oldest, as old as the oldest claim it rests on, with this server's
/// cursor again when more is older and none when the file proves nothing is. Slack's All is put
/// together as its stand-in is, and says so as the stand-in does (`refresh_failed`), so the page
/// takes nothing out for its absence from the replies.
///
/// The provider's step is read behind the answer ([`spawn_behind_older`]) only when it could
/// correct something and the walk can reach it: the claims were listed more than
/// [`OLDER_REFRESH_AFTER_MS`] ago, the page's oldest message is within the walk's
/// [`crate::timeline_served::WALK_PAGES`] pages of the newest end, and no such read of the view is
/// running already; giving up at the first rate limit, under the request's reason.
async fn older_from_cache(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelInfo,
    request: &crate::threads::TimelineRequest,
    below: &crate::timeline_served::Below,
    excluded: &Excluded,
) -> Result<Option<crate::threads::TimelinePage>, OpError> {
    let _ = caller;
    let Some(oldest) = below.oldest() else {
        return Ok(None);
    };
    let limit = usize::from(request.limit.max(1));
    let ask = Ask::Timeline {
        view: request.view,
        thread: request.thread_id.clone(),
        limit,
    };
    let reach = crate::timeline_served::WALK_PAGES.saturating_mul(limit);
    let Some(held) = state
        .message_cache
        .held_below(&channel.id, &ask, oldest, reach, excluded)
        .await
    else {
        return Ok(None);
    };
    // A step with more below needs a dated message to step on from: without one its cursor would
    // keep everything, and the next step would hand back the newest page as older.
    if held.has_more
        && !held
            .messages
            .iter()
            .any(|message| crate::clock::instant_ms(&message.timestamp).is_some())
    {
        return Ok(None);
    }
    let now_ms = state
        .message_cache
        .cache()
        .map_or_else(crate::store::now_ms, |cache| cache.now_ms());
    // An unproven (partial) step reads behind however fresh its claims are: the walk
    // is what fills the gap the suffix stopped at (`#2066 vibe-talk-page-freeze`). A step
    // the copy says may be missing replies reads behind for the same reason (`#2845`).
    if held.newer < reach
        && (!held.proven
            || held.incomplete.is_some()
            || now_ms - held.listed_ms > OLDER_REFRESH_AFTER_MS)
    {
        spawn_behind_older(state, caller, &channel.id, request, below, &held.messages);
    }
    crate::cache_first::note(if held.proven {
        crate::cache_first::Source::Older
    } else {
        crate::cache_first::Source::OlderPartial
    });
    let thread = request.thread_id.as_deref();
    let next_before = held
        .has_more
        .then(|| crate::timeline_served::encode(&channel.id, request.view, thread, &held.messages))
        .transpose()?;
    let mut page = crate::threads::TimelinePage {
        messages: held.messages,
        has_threads: held.has_threads,
        observed_ms: Some(held.listed_ms),
        has_more: next_before.is_some(),
        next_before,
        notice: held.notice.clone(),
        as_of: (!held.whole).then(|| {
            crate::clock::iso_from_ms(
                held.incomplete
                    .as_ref()
                    .and_then(|incomplete| incomplete.as_of_ms)
                    .unwrap_or(held.listed_ms),
            )
        }),
        refresh_failed: match &held.incomplete {
            Some(incomplete) => Some(incomplete.why.clone()),
            None => (!held.whole).then(|| CACHE_FIRST.to_owned()),
        },
        ..crate::threads::TimelinePage::default()
    };
    let noise = crate::noise::filter_for(state, &channel.id).await;
    stamp(state, &mut page.messages);
    noise.mark(&mut page.messages);
    Ok(Some(page))
}

/// Read a step back from a served page upstream ([`step_back_from_served`]) behind an answer from
/// the file ([`older_from_cache`]), one per view at a time, giving up at the first rate limit:
/// each provider page it reads fills the cache, and what was `served` that it proved edited or
/// deleted is put right by live event ([`publish_serve_corrections`]). `#650
/// cache-first-older-reads`.
fn spawn_behind_older(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
    below: &crate::timeline_served::Below,
    served: &[Message],
) {
    let Some(claim) = state
        .message_cache
        .claim_refresh(RefreshKey::timeline_backward(
            channel.clone(),
            request.view,
            request.thread_id.as_deref(),
        ))
    else {
        return;
    };
    let reason = crate::read_reason::ReadReason::current();
    let (state, channel, request, below) = (
        state.clone(),
        channel.clone(),
        request.clone(),
        below.clone(),
    );
    let served = served.to_vec();
    drop(tokio::spawn(reason.scope(crate::read_reason::hurry(
        true,
        async move {
            let ok = match step_back_from_served(&state, caller, &channel, &request, &below, &mut 0)
                .await
            {
                Ok(_) => {
                    publish_serve_corrections(&state, &channel, served).await;
                    true
                }
                Err(error) => {
                    tracing::info!(
                        consumer = "cache_older",
                        view = ?request.view,
                        error = error.code(),
                        "the step back read behind a page answered from the message cache failed; \
                         the next step is answered from the cache again"
                    );
                    false
                }
            };
            // `#2264`: a step answered pending while this read held the view's claim is told it
            // ended, and takes its step again (beginning the view's walk, if it still must).
            let key = RefreshKey::timeline_backward(
                channel.clone(),
                request.view,
                request.thread_id.as_deref(),
            );
            let waiting = state.older_walks.release(&key, claim);
            publish_older_ends(&state, &channel, &request, waiting, ok);
        },
    ))));
}

/// One step back from a timeline page answered from the cache (`#510 cache-serve-every-read`):
/// the provider's own newest page of the view, then its older pages by the provider's own
/// cursors, until one holds a message older than the served page's oldest, the provider says
/// there is nothing older, or [`crate::timeline_served::WALK_PAGES`] pages have been read; a
/// step resumed from an earlier walk's cursor starts there instead of at the newest page.
/// Each page is offered to the cache as it is read, the first as the newest read it is. The
/// answer is the last page read, holding only what lies below the served page, with the
/// provider's own `next_before`: every later step is the provider's. A walk that found nothing
/// below yet answers empty, with a served cursor that resumes where it stopped.
async fn step_back_from_served(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
    below: &crate::timeline_served::Below,
    pages_read: &mut usize,
) -> Result<crate::threads::TimelinePage, OpError> {
    use crate::cache::observe::TimelineRead;
    let mut read = crate::threads::TimelineRequest {
        before: below.resume().map(str::to_owned),
        after: None,
        ..request.clone()
    };
    let mut kind = if read.before.is_some() {
        TimelineRead::Before
    } else {
        TimelineRead::Newest
    };
    let mut pages = 0;
    loop {
        pages += 1;
        *pages_read += 1;
        let fill = state.message_cache.begin_foreground(caller, channel);
        let page = state.chat.fetch_timeline(channel, &read).await?;
        if let Some(fill) = fill {
            fill.offer_timeline(&read, kind, &page);
        }
        let found = page.messages.iter().any(|message| below.holds(message));
        match page.next_before.clone().filter(|_| page.has_more) {
            Some(next) if !found && pages < crate::timeline_served::WALK_PAGES => {
                read.before = Some(next);
                kind = TimelineRead::Before;
            }
            // Nothing below yet, and the walk's pages spent: the next step goes on from here,
            // still keeping only what lies below the served page, never the provider's bare
            // cursor, whose pages would hand the page messages newer than the ones it shows.
            Some(next) if !found => {
                let mut older = below.older(page);
                older.next_before = Some(crate::timeline_served::resume_at(
                    channel,
                    request.view,
                    request.thread_id.as_deref(),
                    below,
                    next,
                )?);
                return Ok(older);
            }
            _ => return Ok(below.older(page)),
        }
    }
}

/// Give `page`, read upstream from `began_ms`, its version on this server's clock, and every copy on
/// it that has none the same. `#473 replication-c7-server-versions`, the replication model's C7.
///
/// The version is when the read began, or the instant its answer says it is complete to (`as_of`,
/// a provider's memory answering) when that is earlier: a read reflects the provider at some instant
/// after it began, and taking the start never claims more than it saw. A newest page also says where
/// its proven stretch ends: a provider may list a message up to [`crate::cache::coverage::SETTLE_MS`]
/// after its own timestamp, so only messages created before the version less that are proven absent
/// by not being on it. A step back, or a delta, proves no absence.
fn version_page(page: &mut crate::threads::TimelinePage, began_ms: i64, newest: bool) {
    let observed = page
        .as_of
        .as_deref()
        .and_then(crate::clock::instant_ms)
        .map_or(began_ms, |complete| complete.min(began_ms));
    page.settled_below_ms = newest.then(|| observed - crate::cache::coverage::SETTLE_MS);
    let roots = page
        .threads
        .iter_mut()
        .chain(page.thread.iter_mut())
        .filter_map(|summary| summary.root.as_mut());
    for message in page.messages.iter_mut().chain(roots) {
        message.observed_ms.get_or_insert(observed);
    }
    // `#603 server-side-search`: replies taken from the cache carry the observations that put
    // them there, so the page as a whole is no newer than its oldest such copy. Its own copies
    // keep this read's version, stamped above.
    let held: std::collections::HashSet<&MessageId> = page.held.iter().collect();
    page.observed_ms = Some(
        page.messages
            .iter()
            .filter(|message| held.contains(&message.id))
            .filter_map(|message| message.observed_ms)
            .fold(observed, i64::min),
    );
}

/// One speakable line per recent message, and what was left out of it.
#[derive(Clone, Debug)]
pub struct Digest {
    /// Channel that was read.
    pub channel: ChannelInfo,
    /// One line per message, oldest first — noise excluded, and system
    /// traffic too unless the caller asked for it (`#3468`).
    pub entries: Vec<DigestEntry>,
    /// [`Window::is_whole_channel`]: true when the WINDOW was the entire channel, false when it
    /// was a window onto something larger. A caller that renders a count without consulting it is
    /// reporting the fetch size as a channel total. Taken from the raw window, before anything
    /// was left out (`#3468`), as `/messages` takes it: a full window holding one weekly root
    /// isn't the whole channel just because the root has no line.
    pub complete: bool,
    /// How many messages in the window the owner's noise rules call read, and so have no line.
    /// `#196 auto-read-noise`. Reported rather than silently dropped, so a caller can say "and
    /// three placeholders" instead of making the channel sound quieter than it is. Hidden system
    /// traffic is counted nowhere here, since naming it would give away what leaving it out was
    /// for.
    pub noise: usize,
    /// The oldest message the window reached, placeholder or not: where a step back begins.
    ///
    /// Not the first entry. When every message in the window is a placeholder there IS no entry,
    /// and a digest with no cursor leaves a caller no way past them to the older messages behind;
    /// when only the oldest is one, stepping back from the first entry hands it over again. Raw
    /// for the same reason where infrastructure is concerned (`#3468`): it's the place a walk
    /// carries on from, and a cursor moved to the oldest line shown would hand the hidden stretch
    /// back a page at a time without ever getting past it.
    pub oldest: Option<MessageId>,
    /// Which of `entries` the user has marked read on this server: Done, or
    /// their own (`#3468`).
    ///
    /// Read here, from the classification that served the window, because
    /// the runner used to read the store's dismissals raw — the one tool that
    /// did — so a mark written before a thread was classed labelled a weekly
    /// envelope read. A bridge warning isn't in it; its entry says so itself.
    pub read: std::collections::HashSet<MessageId>,
    /// [`Window::as_of`]: when set, the provider's copy was complete only up to that instant.
    pub as_of: Option<String>,
    /// [`Window::pending`]: this digest is the held copy while its refresh is still owed.
    pub pending: bool,
}

/// One speakable line per recent message. Read scope.
///
/// A placeholder the owner's noise rules call read gets no line: a digest is what the agent reads to
/// find out what is there, and nine `Working…` lines out of fifty are exactly the noise the owner
/// asked to stop hearing. [`Digest::noise`] says how many were left out. A bridge warning keeps
/// its line (`#3401`): it's useful information the agent may be asked about.
///
/// System traffic gets a line only where `include_system` asks for one
/// (`#3468`), marked on its entry and carrying no read state. The window is
/// a fixed recent scan either way, as `/messages` reads one: hidden rows
/// spend part of it, so a digest can hold fewer lines than its limit, while
/// [`Digest::complete`] and [`Digest::oldest`] stay raw and the count
/// follows the lines. Transcripts keep whatever the window carries of them,
/// because this gate is about infrastructure alone.
///
/// # Errors
///
/// As [`messages`], plus the store's own error where a configured store
/// can't answer the classification or the read state.
pub async fn digest(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    limit: Option<u16>,
    width: Option<u16>,
    include_system: bool,
) -> Result<Digest, OpError> {
    let mut window = messages_for(
        state,
        caller,
        channel_id,
        limit,
        Wants::Window(Consumer::Digest),
    )
    .await?;
    let complete = window.is_whole_channel();
    let width = usize::from(width.unwrap_or(0));
    let width = if width == 0 {
        DEFAULT_SUMMARY_CHARS
    } else {
        width
    };
    let oldest = window.messages.first().map(|m| m.id.clone());
    let classification = classify_messages(
        state,
        &window.channel.id,
        &mut window.messages,
        Writes::for_caller(caller),
    )
    .await?;
    let excluded = classification.excluded_system(include_system);
    let (noise, kept): (Vec<Message>, Vec<Message>) = window
        .messages
        .into_iter()
        .filter(|message| !excluded.excludes_message(message))
        .partition(|m| m.placeholder());
    let read = dismissed_within(
        state,
        caller,
        &window.channel.id,
        &kept,
        Some(&classification),
    )
    .await?
    .into_iter()
    .collect();
    Ok(Digest {
        channel: window.channel,
        entries: summary::digest(&kept, width),
        complete,
        noise: noise.len(),
        oldest,
        read,
        as_of: window.as_of,
        pending: window.pending,
    })
}

/// How far back [`activity`] reads when the caller does not say: one day.
pub const DEFAULT_ACTIVITY_HOURS: u64 = 24;

/// How many of each channel's most recent messages [`activity`] carries across every channel when
/// the caller does not say.
pub const DEFAULT_ACTIVITY_LINES: u16 = 10;

/// How many of its most recent messages [`activity`] carries for ONE named channel when the caller
/// does not say: as many as it will carry at all, since a catch-up on one channel is the question
/// the full text is for. `#437 voice-full-text-catchup`.
pub const DEFAULT_CHANNEL_ACTIVITY_LINES: u16 = MAX_ACTIVITY_LINES;

/// The most lines per channel [`activity`] will carry, whatever the caller asks for.
pub const MAX_ACTIVITY_LINES: u16 = 30;

/// What [`activity`] should cover. Every field but the clock is optional.
#[derive(Clone, Copy, Debug, Default)]
pub struct ActivityRequest<'a> {
    /// Hours back from `now_ms`. Absent means [`DEFAULT_ACTIVITY_HOURS`]; outside
    /// `1..=MAX_WINDOW_HOURS` it is CLAMPED, and [`Activity::asked_hours`] says so.
    pub hours: Option<u64>,
    /// Lines per channel. Absent means [`DEFAULT_ACTIVITY_LINES`], or
    /// [`DEFAULT_CHANNEL_ACTIVITY_LINES`] for one `channel`; clamped to `1..=MAX_ACTIVITY_LINES`.
    pub per_channel_limit: Option<u16>,
    /// Read only this listed channel, by id, rather than every one. `#437 voice-full-text-catchup`:
    /// "catch me up on that channel" is the same catch-up, with the same deadline and held copy, as
    /// "catch me up". A channel that is not listed is [`OpError::UnknownChannel`].
    pub channel: Option<&'a str>,
    /// Read only these listed channels, each named by its id, its name, or a part of its name
    /// ("build" for every channel whose name holds it), beside `channel`. `#649 voice-agent-tools`:
    /// asked for "the two build channels", the agent read three channels one by one, one of them
    /// not one of them at all; this makes that one call, chosen by name here.
    pub channels: &'a [String],
    /// The clock the window is resolved against: [`now_ms`] in production, a fixed instant in a
    /// test.
    pub now_ms: i64,
    /// Only messages the user has not marked read on this server (Done, or their own), counted and
    /// shown. `#649 voice-agent-tools` item 7: the owner's common request is "update me with any
    /// unread messages from the last k hours", without what they already know.
    pub unread_only: bool,
    /// Show this server's own system messages where they stand, marked and
    /// carrying no read state (`#3468`). Absent hides them from the lines,
    /// the counts and the newest message alike, and `unread_only` leaves
    /// them out whatever this says: unread never includes infrastructure in
    /// either state.
    pub include_system: bool,
}

/// Every listed channel's recent activity, read in one call. `#190 voice-agent-tools`.
#[derive(Debug)]
pub struct Activity {
    /// The window actually read, in hours.
    pub hours: u64,
    /// What the caller asked for, when that was outside `1..=MAX_WINDOW_HOURS` and so was clamped
    /// to [`Activity::hours`]. Said rather than silently corrected.
    pub asked_hours: Option<u64>,
    /// The clock reading the window was resolved against.
    pub now_ms: i64,
    /// Where the window starts: `now_ms` minus `hours`. Inclusive.
    pub since_ms: i64,
    /// Lines per channel, after clamping.
    pub per_channel_limit: u16,
    /// One entry per listed channel, in list order, each read or not on its own.
    pub channels: Vec<ChannelActivity>,
    /// [`ActivityRequest::unread_only`]: every count and line is of unread messages only.
    pub unread_only: bool,
}

/// One channel's part of an [`Activity`].
#[derive(Debug)]
pub struct ChannelActivity {
    /// The channel, wearing the operator's own name.
    pub channel: ChannelInfo,
    /// What was read, or why it could not be. One channel failing does not fail the others.
    pub read: Result<WindowActivity, OpError>,
    /// How current `read` is. Always [`Currency::Current`] beside an error.
    pub currency: Currency,
    /// The provider's `as_of`, RFC 3339, for the read that produced `read`, when the provider said
    /// that read was complete only up to then: true however recently the read itself ran. `#208
    /// persistent-cache`; see [`crate::recent::Held::as_of`].
    pub as_of: Option<String>,
    /// The local time, as every message's spoken time (`09:51`), that a copy that is not
    /// [`Currency::Current`] is as of; `None` beside a current read or an error. `#649
    /// voice-agent-tools`: "as of 09:51" is what the owner asked a stale answer to say.
    pub copied_at: Option<String>,
    /// Whether a live producer feeds the channel ([`crate::recent::live_fed`]), so that a copy
    /// has had every change since it was read merged in.
    pub fed: bool,
    /// Whether the copy is known to lack something: a thread's replies not read in full, or a gap.
    /// Nothing found in it is then not nothing in the channel, however recently it was listed.
    pub short: bool,
}

/// How current one channel's part of an [`Activity`] is. `#210 voice-catchup-speed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Currency {
    /// Read from the chat service during this call, or recently enough to stand for now.
    Current,
    /// This server's earlier copy, held in memory ([`crate::recent`]): a catch-up does not wait
    /// for the read that brings it up to date (`#649 voice-agent-tools`), which runs behind it.
    Held {
        /// How long ago this server's read of the copy began. A copy the provider dated with
        /// `as_of` is older than that: [`ChannelActivity::as_of`] says how much.
        age: std::time::Duration,
        /// The code of the newest read's failure, or `None` when that read is still running (or
        /// was not needed).
        failed: Option<&'static str>,
    },
    /// The message cache's copy, because this server held none in memory. `#649
    /// voice-agent-tools`.
    Cached {
        /// How long ago the cache last listed the channel's newest end from the chat service.
        age: std::time::Duration,
        /// As for [`Currency::Held`].
        failed: Option<&'static str>,
    },
}

/// What one channel holds inside an activity window.
#[derive(Clone, Debug)]
pub struct WindowActivity {
    /// The most recent lines inside the window, at most the request's per-channel limit, OLDEST
    /// FIRST like every digest. Placeholders excluded.
    pub entries: Vec<DigestEntry>,
    /// The same messages in full, stamped, in the same order: what a model reads. `#437
    /// voice-full-text-catchup`.
    pub messages: Vec<Message>,
    /// How many of the `counted` messages are the owner's own. `#438 voice-owner-identity`.
    pub owners: usize,
    /// Messages inside the window that are not placeholders — the number to say aloud.
    pub counted: usize,
    /// Whether `counted` is the window's whole count. False means the read stopped before it
    /// reached the start of the window, so `counted` is a LOWER BOUND, exactly as a capped
    /// `count_messages` is.
    pub complete: bool,
    /// Placeholders inside the window that the owner's noise rules call read. `#196
    /// auto-read-noise`.
    pub noise: usize,
    /// Whether the raw scan reached any message inside the window, before
    /// the class, noise and read filters decided what this reader is
    /// shown (`#3468`).
    ///
    /// A boolean and nothing more, on the line the digest's raw cursor and
    /// a page's removed-system check already drew: a renderer may
    /// tell an empty window from one holding nothing to show, because
    /// calling the second empty is false, while naming or counting what
    /// was left out would give away exactly what leaving it out was for.
    /// It stays off the REST answer for the same reason a digest's cursor
    /// does. The rows reach `window_activity` raw from every source — the
    /// held window, a waited-for read, and the cache's copy, whose
    /// exclusion set decides only what that copy counts and doubts — so
    /// this doesn't depend on which one answered.
    pub reached_in_window: bool,
    /// The newest message this read saw that is not a placeholder, inside the window or not, so
    /// "what was the last thing said, and where?" has an answer even after a quiet day.
    pub newest: Option<Newest>,
    /// Which of `messages` the user has marked read on this server: Done, or their own. `#649
    /// voice-agent-tools` item 7; the same source of truth as the page ([`dismissed_within`]).
    pub read: std::collections::HashSet<MessageId>,
}

/// A channel's newest message and the instant it was created.
#[derive(Clone, Debug)]
pub struct Newest {
    /// When it was created, in milliseconds since the Unix epoch, from its id where possible.
    pub at_ms: i64,
    /// The message, as a digest line.
    pub entry: DigestEntry,
}

/// How many channels an [`Activity`] answered current, from a held copy, or not at all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ActivitySources {
    /// Read during the call, or recently enough to stand for now.
    pub current: usize,
    /// Answered from this server's earlier copy.
    pub held: usize,
    /// Answered from the message cache. `#649 voice-agent-tools`.
    pub cached: usize,
    /// Not answered: nothing held, and the read failed or did not finish in time.
    pub unread: usize,
    /// Messages inside the window across every channel answered: the number the log says beside
    /// where they came from.
    pub rows: usize,
}

impl ActivitySources {
    /// One word for where a catch-up was answered from, for the log: `upstream` when every channel
    /// answered was read during the call or recently enough to stand for now, `memory` or `cache`
    /// when every one came from that copy, `mixed` for several, `none` when none was answered.
    /// `#649 voice-agent-tools`.
    #[must_use]
    pub fn served_from(&self) -> &'static str {
        match (self.current > 0, self.held > 0, self.cached > 0) {
            (false, false, false) => "none",
            (true, false, false) => "upstream",
            (false, true, false) => "memory",
            (false, false, true) => "cache",
            _ => "mixed",
        }
    }
}

impl Activity {
    /// The newest message any channel holds, as far as these reads saw, and its channel.
    ///
    /// A tie goes to the channel listed first, so the answer does not depend on read order.
    #[must_use]
    pub fn newest(&self) -> Option<(&ChannelInfo, &Newest)> {
        self.channels
            .iter()
            .filter_map(|c| {
                let read = c.read.as_ref().ok()?;
                read.newest.as_ref().map(|newest| (&c.channel, newest))
            })
            .reduce(|best, next| {
                if next.1.at_ms > best.1.at_ms {
                    next
                } else {
                    best
                }
            })
    }

    /// Whether an instant falls inside this window.
    #[must_use]
    pub fn covers(&self, at_ms: i64) -> bool {
        at_ms >= self.since_ms
    }

    /// How the channels were answered, for the log line. `#210 voice-catchup-speed`.
    #[must_use]
    pub fn sources(&self) -> ActivitySources {
        let mut sources = ActivitySources::default();
        for part in &self.channels {
            match (&part.read, part.currency) {
                (Err(_), _) => sources.unread += 1,
                (Ok(_), Currency::Current) => sources.current += 1,
                (Ok(_), Currency::Held { .. }) => sources.held += 1,
                (Ok(_), Currency::Cached { .. }) => sources.cached += 1,
            }
            if let Ok(read) = &part.read {
                sources.rows += read.counted;
            }
        }
        sources
    }
}

/// How many messages [`activity`] reads of each channel to show `lines` of them: as deep as a
/// default read goes, and always deep enough to say whether there is more than the lines shown,
/// clamped by [`window_limit`] as [`messages`] clamps it, so a held window's recorded size and
/// this scan compare like for like.
#[must_use]
pub fn activity_scan(state: &AppState, lines: u16) -> u16 {
    window_limit(
        state,
        Some(state.config.chat.default_fetch_limit.max(lines + 1)),
    )
}

/// Catch up on every listed channel in one call. Read scope. `#190 voice-agent-tools`.
///
/// **Why a batching operation exists at all.** The tools were thin on purpose, so a model composes
/// rather than consumes pre-chewed answers. But a voice agent pays for composition in ROUNDS — each
/// tool call is a turn of the speech model, and a runtime that speaks a filler line while a tool
/// runs gives up after a round or two with nothing but filler in it. "What happened in the last
/// day?" across three channels was list, clock, then one read per channel: up to five rounds, any
/// of which could be the one that fails. This answers it in one, with no required argument.
///
/// **It answers from what this server holds, at once.** `#649 voice-agent-tools` (after `#210
/// voice-catchup-speed`). Each channel is one read of its most recent messages — the same read,
/// noise marks and spoken times every other read gets — filtered to the window, started for every
/// channel at once and shared with any read of that channel already running (see
/// [`crate::recent`]), and NOT waited for when the channel can be answered from a copy: this
/// server's held window ([`Currency::Held`]) or, with none held, the message cache's
/// ([`Currency::Cached`]), each saying how old it is. A window young enough to reuse
/// ([`crate::recent::reuse_for`]) is current and read again not at all, nor is a channel whose
/// last read the provider rate-limited ([`crate::recent::RATE_LIMIT_BACKOFF`]). Only a channel
/// held nowhere is waited for: [`crate::recent::Timing::deadline`] when other channels can be
/// answered, [`crate::recent::Timing::cold_deadline`] when none can, and is then
/// [`OpError::NotReadInTime`].
///
/// A read this starts runs under the server's refresher grant
/// (`#2846 serve-off-upstream-first`); the test credential's starts none. A parameter rather than a field of [`ActivityRequest`], which has a
/// default, so no caller can leave it out.
///
/// # Errors
///
/// The first channel's error when EVERY channel failed outright, since an answer made only of
/// failures is a failure. A channel still being read does not count as failed, and an empty list is
/// not an error: there is simply nothing to report.
pub async fn activity(
    state: &AppState,
    caller: crate::auth::Scope,
    request: ActivityRequest<'_>,
) -> Result<Activity, OpError> {
    let asked = request.hours.unwrap_or(DEFAULT_ACTIVITY_HOURS);
    let hours = asked.clamp(1, MAX_WINDOW_HOURS);
    let since_ms = hours_before(hours, request.now_ms)?;
    let lines = request
        .per_channel_limit
        .unwrap_or(
            if request.channel.is_some() || request.channels.len() == 1 {
                DEFAULT_CHANNEL_ACTIVITY_LINES
            } else {
                DEFAULT_ACTIVITY_LINES
            },
        )
        .clamp(1, MAX_ACTIVITY_LINES);
    let scan = activity_scan(state, lines);
    let mut channels = channels(state).await;
    let wanted: Vec<&str> = request
        .channel
        .into_iter()
        .chain(request.channels.iter().map(String::as_str))
        .map(str::trim)
        .filter(|wanted| !wanted.is_empty())
        .collect();
    if !wanted.is_empty() {
        channels.retain(|channel| wanted.iter().any(|w| channel_answers_to(channel, w)));
        if channels.is_empty() {
            return Err(OpError::UnknownChannel);
        }
    }
    let owner = crate::owner::Owner::of(state);
    let recent = state.live.recent();
    let timing = recent.timing();
    let began = tokio::time::Instant::now();

    // Every read starts before any is waited for, so their waits overlap rather than add up. None
    // of a channel the provider is rate-limiting: it would only spend its retry budget again.
    let due: Vec<ChannelId> = channels
        .iter()
        .map(|channel| channel.id.clone())
        .filter(|channel| !recent.reusable(channel, scan, crate::recent::reuse_for(state, channel)))
        .filter(|channel| !recent.backing_off(channel))
        .collect();
    // remote-ops-audit W12 `#287 bulk-reads`: a held window a native head proves unchanged is kept
    // rather than read again. Every other read is started first, so the head read never delays it,
    // and the channels of a provider that reads several natively are one read (W13). Every read
    // runs under the server's refresher grant; the test credential's
    // under none.
    let grant = (caller != crate::auth::Scope::TestRead)
        .then(|| crate::cache::FillGrant::server(crate::cache::ServerFill::Refresher));
    let (candidates, now) = crate::recent::head_candidates(state, due, scan);
    let mut waits = crate::recent::refresh_all(state, &now, scan, grant);
    waits.extend(crate::recent::keep_or_refresh(state, &candidates, scan, grant).await);
    // What the message cache holds of each channel this server holds no window of as deep as the
    // catch-up reads: the copy that answers for it without waiting on the chat service.
    // With whether the cache's coverage proves the copy has no hole: only then is its count exact.
    let mut cached: std::collections::HashMap<
        ChannelId,
        (crate::cache::sink::StaleTimeline, bool),
    > = std::collections::HashMap::new();
    // The classification of each channel the cache may answer for, resolved
    // before the copy is asked anything (`#3468`), as the raw timeline
    // resolves its own. The set never touches a message row — the scan, its
    // completeness and its cursors stay raw — but it decides what a Flat
    // synthesis counts and which withheld texts its doubt may name, so
    // asking with an empty set would call a copy short of replies on the
    // strength of a weekly thread this reader isn't shown. A store that
    // can't answer is kept as that channel's own failure rather than
    // failing the catch-up whole or, worse, answering it unfiltered.
    let mut classifications: std::collections::HashMap<
        ChannelId,
        Result<crate::classification::Classification, OpError>,
    > = std::collections::HashMap::new();
    let show_system = request.include_system && !request.unread_only;
    for channel in &channels {
        if !recent.holds_deep(&channel.id, scan) {
            let classification =
                resolved_classification(state, &channel.id, Writes::for_caller(caller)).await;
            if let Ok(classification) = &classification {
                let excluded = classification.excluded_system(show_system);
                if let Some(copy) = cached_window(state, &channel.id, scan, &excluded).await {
                    let proven = cache_covers_rows(state, &channel.id, &copy.messages).await;
                    cached.insert(channel.id.clone(), (copy, proven));
                }
            }
            classifications.insert(channel.id.clone(), classification);
        }
    }
    let answerable = |id: &ChannelId| recent.holds_deep(id, scan) || cached.contains_key(id);
    let budget = if channels.iter().any(|channel| answerable(&channel.id)) {
        timing.deadline
    } else {
        timing.cold_deadline
    };
    for channel in &channels {
        let Some(mut done) = waits.remove(&channel.id) else {
            continue;
        };
        if answerable(&channel.id) || classifications.get(&channel.id).is_some_and(Result::is_err) {
            // Its read runs on behind the answer and fills what the next catch-up reads.
            // A channel whose classification already failed isn't waited for either,
            // since nothing a provider read brings can answer it (`#3468`); it doesn't
            // make the budget above any shorter for the rest, though.
            continue;
        }
        // A deadline passing is not a failure here: what was not read in time is said to be, in
        // its own words, below. Nor is a finished read's sender being gone.
        let _ = tokio::time::timeout_at(began + budget, done.wait_for(|over| *over)).await;
    }

    let mut reads: Vec<ChannelActivity> = Vec::with_capacity(channels.len());
    for channel in channels {
        let reuse = crate::recent::reuse_for(state, &channel.id);
        let copy = cached.remove(&channel.id);
        let classification = classifications.remove(&channel.id);
        reads.push(
            channel_activity(
                state,
                caller,
                channel,
                began,
                reuse,
                (lines, since_ms, request.unread_only, request.include_system),
                &owner,
                copy,
                classification,
            )
            .await,
        );
    }
    if !reads.is_empty()
        && reads
            .iter()
            .all(|c| matches!(c.read, Err(ref error) if !matches!(error, OpError::NotReadInTime)))
    {
        // Every read failed, so this returns the first channel's reason.
        reads.swap_remove(0).read?;
    }
    Ok(Activity {
        hours,
        asked_hours: (asked != hours).then_some(asked),
        now_ms: request.now_ms,
        since_ms,
        per_channel_limit: lines,
        channels: reads,
        unread_only: request.unread_only,
    })
}

/// Whether `channel` is the one `wanted` names: by its id exactly, or by a part of its name or its
/// configured label, ignoring case. `#649 voice-agent-tools`.
fn channel_answers_to(channel: &ChannelInfo, wanted: &str) -> bool {
    if channel.id.as_str() == wanted {
        return true;
    }
    let wanted = wanted.to_lowercase();
    channel.display_name().to_lowercase().contains(&wanted)
        || channel.label.to_lowercase().contains(&wanted)
}

/// What the message cache holds of `channel`'s newest `scan` messages, replies included where the
/// provider keeps them in threads (Slack's All, as a recent read lists them), when the cache has
/// listed the channel's newest end at least once and its serving gates pass. `#649
/// voice-agent-tools`: the copy a catch-up answers from at once when this server holds no window
/// of the channel in memory, as after a restart. Never a read of the chat service.
///
/// `excluded` is the reader's set where the caller serves the copy's own
/// counts or doubt beside its rows, as a catch-up does (`#3468`); a caller
/// that classes the rows itself and serves neither passes an empty one.
/// The rows are raw either way.
pub(crate) async fn cached_window(
    state: &AppState,
    channel: &ChannelId,
    scan: u16,
    excluded: &Excluded,
) -> Option<crate::cache::sink::StaleTimeline> {
    let mut views = vec![crate::threads::TimelineView::Flat];
    // Main leaves out the replies a provider keeps apart, so it does not stand in for them there.
    if !crate::recent_view::replies_apart(state, channel) {
        views.push(crate::threads::TimelineView::Main);
    }
    for view in views {
        if let Some(copy) = cached_view(state, channel, view, usize::from(scan), excluded).await {
            return Some(copy);
        }
    }
    None
}

/// What the message cache holds of the newest `limit` messages of `view` of `channel`, when it has
/// listed that view's newest end at least once and its serving gates pass; never a read of the chat
/// service. `#649 voice-agent-tools`.
async fn cached_view(
    state: &AppState,
    channel: &ChannelId,
    view: crate::threads::TimelineView,
    limit: usize,
    excluded: &Excluded,
) -> Option<crate::cache::sink::StaleTimeline> {
    let ask = Ask::Timeline {
        view,
        thread: None,
        limit,
    };
    // The rows stay whole (`#3468`): `excluded` decides only what the copy
    // counts and doubts, and the caller gates the rows once its raw scan
    // and cursors are taken.
    state
        .message_cache
        .stale_timeline(channel, &ask, excluded)
        .await
        .filter(|copy| copy.checked_ms.is_some())
}

/// Whether the read being made is a voice agent's tool call, which `#649 voice-agent-tools` answers
/// from the message cache when it holds the answer, never waiting on the chat service: the owner,
/// 2026-10-28, wants the agent's reads "answered as quickly as possible from our vibe talk server
/// cache and certainly not require any upstream slack operations."
fn tool_read() -> bool {
    crate::read_reason::ReadReason::current() == crate::read_reason::ReadReason::Tool
}

/// Whether the message cache's coverage of `channel`'s Main view says every message created in
/// `[from_ms, to_ms)`, provider time, was listed into it, with no stretch missing. A copy answered
/// without that may have a hole in it (a stretch while this server was down, say), so it is only
/// ever said to be at least what it shows. `#649 voice-agent-tools`. (Not the intervals' `complete`
/// flag, which a Slack read never sets: the question here is a hole, not a provider's paging.)
async fn cache_covers(state: &AppState, channel: &ChannelId, from_ms: i64, to_ms: i64) -> bool {
    let (Some(cache), Some(chan)) = (
        state.message_cache.cache(),
        state.message_cache.chan_key(channel),
    ) else {
        return false;
    };
    tokio::task::spawn_blocking(
        move || match cache.coverage(&chan, &crate::cache::Scope::Main) {
            crate::cache::Read::Served(intervals) => {
                crate::cache::coverage::covers(&intervals, from_ms, to_ms).is_some()
            }
            _ => false,
        },
    )
    .await
    .unwrap_or(false)
}

/// Whether the cache's coverage proves `messages` (oldest first) are every Main message from the
/// oldest of them to the newest. Empty proves nothing.
async fn cache_covers_rows(state: &AppState, channel: &ChannelId, messages: &[Message]) -> bool {
    let (Some(from), Some(to)) = (
        messages.first().and_then(message_ms),
        messages.last().and_then(message_ms),
    ) else {
        return false;
    };
    cache_covers(state, channel, from, to.saturating_add(1)).await
}

/// Start the read that brings `channel`'s recent window, and the message cache, up to date behind
/// an answer a tool call took from the cache: single-flight with every other read of it, under the
/// server's refresher grant, and not while the provider is rate-limiting it
/// ([`crate::recent::RATE_LIMIT_BACKOFF`]). `#649 voice-agent-tools`.
fn refresh_behind(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelId,
) -> Option<tokio::sync::watch::Receiver<bool>> {
    // Server-owned (`#2846 serve-off-upstream-first`): the read behind
    // the answer runs under the refresher grant, bounded by the
    // provider's rate-limit back-off below. The test credential starts
    // no provider read behind its answers.
    if caller == crate::auth::Scope::TestRead {
        return None;
    }
    if state.live.recent().backing_off(channel) {
        return None;
    }
    let scan = activity_scan(state, DEFAULT_ACTIVITY_LINES);
    Some(crate::recent::refresh_retrying(
        state,
        channel,
        scan,
        Some(crate::cache::FillGrant::server(
            crate::cache::ServerFill::Refresher,
        )),
    ))
}

/// `ms`, Unix milliseconds, as a message's spoken time is said: local, `09:51`.
fn spoken_ms(state: &AppState, ms: i64) -> String {
    crate::clock::spoken(&crate::clock::iso_from_ms(ms), &state.config.timezone)
}

/// One channel's part of [`activity`], from what this server holds once the waiting is over:
/// `cached`, the message cache's copy, when [`activity`] found the window held in memory too
/// shallow for the catch-up (or none); else that window. `classification` is the view
/// [`activity`] resolved before it asked the cache, where it resolved one (`#3468`); a
/// channel answered from memory or from a waited-for read builds its own here, once
/// there's a window to class.
#[allow(clippy::too_many_arguments)]
async fn channel_activity(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: ChannelInfo,
    began: tokio::time::Instant,
    reuse: std::time::Duration,
    (lines, since_ms, unread_only, include_system): (u16, i64, bool, bool),
    owner: &crate::owner::Owner,
    cached: Option<(crate::cache::sink::StaleTimeline, bool)>,
    classification: Option<Result<crate::classification::Classification, OpError>>,
) -> ChannelActivity {
    let known = state.live.recent().snapshot(&channel.id);
    let fed = crate::recent::live_fed(state, &channel.id);
    // A store that couldn't answer the classification is this channel's
    // failure, in its own words (`#3468`). Answering it from whatever copy
    // stands would show infrastructure as ordinary unread work exactly
    // when something's already wrong, and failing the catch-up whole would
    // lose every other channel to it.
    let classification = match classification {
        Some(Err(error)) => {
            return ChannelActivity {
                channel,
                read: Err(error),
                currency: Currency::Current,
                as_of: None,
                copied_at: None,
                fed,
                short: false,
            };
        }
        Some(Ok(classification)) => Some(classification),
        None => None,
    };
    let now_ms = now_ms();
    // Said even while another read is running: "the last read failed" is the more useful of the
    // two things that are true.
    let failed = known
        .failure
        .clone()
        .map(|error| OpError::Chat(error).code());
    // A copy the cache's coverage does not prove whole is counted as at least what it shows.
    let mut exact = true;
    let mut short = false;
    let (messages, whole, currency, as_of, copied_at) = match (known.held, cached) {
        (Some(held), None) => {
            let (currency, copied_at) =
                if held.read_finished >= began || held.since_finished() <= reuse {
                    (Currency::Current, None)
                } else {
                    let age = held.read_began.elapsed();
                    let ago = i64::try_from(age.as_millis()).unwrap_or(i64::MAX);
                    (
                        Currency::Held { age, failed },
                        Some(spoken_ms(state, now_ms.saturating_sub(ago))),
                    )
                };
            (held.messages, held.whole, currency, held.as_of, copied_at)
        }
        (_, Some((copy, proven))) => {
            short = copy.incomplete.is_some();
            exact = proven && !short;
            // On the cache's own clock, which dated the listing.
            let cache_now_ms = state
                .message_cache
                .cache()
                .map_or(now_ms, |cache| cache.now_ms());
            let checked_ms = copy.checked_ms.unwrap_or(cache_now_ms);
            let age = std::time::Duration::from_millis(
                u64::try_from(cache_now_ms.saturating_sub(checked_ms)).unwrap_or(0),
            );
            // Not `whole`: the cache's newest page says nothing of whether the channel ends below
            // it, so a count from it is exact only when it reaches past the window's start.
            (
                copy.messages,
                false,
                Currency::Cached { age, failed },
                None,
                Some(spoken_ms(state, checked_ms)),
            )
        }
        (None, None) => {
            let error = match known.failure {
                Some(error) if !known.refreshing => OpError::Chat(error),
                _ => OpError::NotReadInTime,
            };
            return ChannelActivity {
                channel,
                read: Err(error),
                currency: Currency::Current,
                as_of: None,
                copied_at: None,
                fed,
                short,
            };
        }
    };
    let mut messages = messages;
    stamp(state, &mut messages);
    // The window teaches the view before anything is counted (`#3468`), so a
    // thread this very copy first proves, and one the owner joined in it,
    // answer the same way here as on the page. The stamp comes before the
    // noise judge, which reads the taught view: a placeholder in a thread
    // this read surfaced counts as one, and a "Working…" inside
    // infrastructure takes no noise kind at all.
    let writes = Writes::for_caller(caller);
    let classed = async {
        let mut classification = match classification {
            Some(classification) => classification,
            None => classification_base(state, &channel.id, writes).await?,
        };
        teach_messages(state, &channel.id, &mut classification, &messages, writes).await?;
        Ok::<_, OpError>(classification)
    }
    .await;
    let classification = match classed {
        Ok(classification) => classification,
        Err(error) => {
            return ChannelActivity {
                channel,
                read: Err(error),
                currency: Currency::Current,
                as_of: None,
                copied_at: None,
                fed,
                short: false,
            };
        }
    };
    classification.stamp_messages(&mut messages);
    noise_for(state, &channel.id, &classification)
        .await
        .mark(&mut messages);
    // `#649 voice-agent-tools` item 7: which are read here, as the page shows them. A store that
    // cannot say leaves every message unread, as the page would.
    let read_ids: std::collections::HashSet<MessageId> =
        dismissed_within(state, caller, &channel.id, &messages, Some(&classification))
            .await
            .unwrap_or_default()
            .into_iter()
            .collect();
    let mut read = window_activity(
        messages,
        whole,
        lines,
        since_ms,
        owner,
        &read_ids,
        unread_only,
        include_system,
    );
    read.complete &= exact;
    ChannelActivity {
        channel,
        read: Ok(read),
        currency,
        as_of,
        copied_at,
        fed,
        short,
    }
}

/// What one channel's window holds inside an activity span. `whole` says the messages are the
/// entire channel.
#[allow(clippy::too_many_arguments)]
fn window_activity(
    messages: Vec<Message>,
    whole: bool,
    lines: u16,
    since_ms: i64,
    owner: &crate::owner::Owner,
    read_ids: &std::collections::HashSet<MessageId>,
    unread_only: bool,
    include_system: bool,
) -> WindowActivity {
    // The count is exact only when the read reached past the start of the window: either the
    // channel ran out, or its oldest fetched message is already older than the window. Otherwise
    // there may be more inside the window than this one fetch reached.
    //
    // Taken from the raw window, before the gate below (`#3468`): the scan is
    // a fixed recent stretch either way, so hidden rows spend part of it and
    // a channel can show fewer lines than it was asked for, while a scan
    // that reached past the span still counts it whole. Whether the scan
    // reached anything inside the span comes from the raw rows too, and
    // it's the one other thing here that does. Everything after these lines
    // follows the visible rows — the newest message, the noise, the owner's
    // own, the count and the lines — because infrastructure left in any one
    // of them would be reported as news through that one.
    let complete = whole
        || messages
            .first()
            .and_then(message_ms)
            .is_some_and(|ms| ms < since_ms);
    // A message whose time cannot be read stands inside the window, as it
    // does in the partition below.
    let in_window = |m: &Message| message_ms(m).is_none_or(|ms| ms >= since_ms);
    let reached_in_window = messages.iter().any(in_window);
    // Unread never includes infrastructure (`#3468`), so `unread_only`
    // leaves it out even where the caller asked to see it. Its marks are
    // already gone from `read_ids`, which is exactly how it used to survive
    // that filter and read as the newest unread thing in the channel.
    let show_system = include_system && !unread_only;
    let messages: Vec<Message> = messages
        .into_iter()
        .filter(|message| show_system || message.system.is_none())
        .collect();
    // The newest line follows every visible-row filter, the unread one
    // and its bridge-warning drop included, or the head promises a line
    // under a channel that isn't there. The window itself doesn't bound
    // it, since a quiet day still names the last thing said.
    let newest = messages
        .iter()
        .rev()
        .find(|m| {
            !m.placeholder() && (!unread_only || (!read_ids.contains(&m.id) && !m.bridge_warning))
        })
        .and_then(|m| {
            message_ms(m).map(|at_ms| Newest {
                at_ms,
                entry: summary::digest_entry(m, DEFAULT_SUMMARY_CHARS),
            })
        });
    let (noise, mut kept): (Vec<Message>, Vec<Message>) = messages
        .into_iter()
        .filter(|m| in_window(m))
        .partition(|m| m.placeholder());
    if unread_only {
        kept.retain(|m| !read_ids.contains(&m.id) && !m.bridge_warning);
    }
    let skip = kept.len().saturating_sub(usize::from(lines));
    let owners = kept
        .iter()
        .filter(|m| owner.is_owner(m.author_id.as_str()))
        .count();
    WindowActivity {
        entries: summary::digest(&kept[skip..], DEFAULT_SUMMARY_CHARS),
        owners,
        counted: kept.len(),
        complete,
        noise: noise.len(),
        reached_in_window,
        newest,
        read: kept[skip..]
            .iter()
            .filter(|m| read_ids.contains(&m.id) || m.bridge_warning)
            .map(|m| m.id.clone())
            .collect(),
        messages: kept.into_iter().skip(skip).collect(),
    }
}

/// The largest page this server will hand back in one step.
///
/// One less than Discord's own ceiling, and that is the whole point: the page is fetched with
/// `limit + 1` and the extra message is dropped, which is the only way to answer "is there more?"
/// exactly rather than by guessing from a full window. Allowing 100 would make the probe
/// impossible on the largest page and force `has_more` back into a guess.
pub const MAX_PAGE: u16 = crate::discord::http::DISCORD_MAX_LIMIT - 1;

/// Most range reads one step of a walk through a span makes on a provider that reads by time
/// itself ([`crate::chat::ReadCaps::range`]): the first, and the provider's own continuations of a
/// step that came back empty without being exhausted. Past that, the step is the read `/page`
/// always made, answered as that read always answered it. So a bridge that keeps answering empty
/// steps costs at most this many requests more than that read, and a range read never ends a walk
/// on a step the provider did not say ends it. That read may: on Slack, a run of system events
/// longer than its page budget leaves it an empty page, answered `has_more: false`, as it always
/// was, and asking for the same step again moves forward, since it remembers how far it proved the
/// span empty. Fix rounds 2 and 3 of remote-ops-audit W10 `#287 bulk-reads`.
pub const MAX_SPAN_STEPS: usize = 3;

/// What a caller wants one step of a walk to cover.
///
/// Two modes, and mixing them is an error rather than a precedence rule: `before` steps BACKWARDS
/// from a cursor (or from the newest message when absent), and `since`/`until` jump to a
/// half-open time span. A caller that supplied both would have no way to know which it got.
#[derive(Clone, Copy, Debug, Default)]
pub struct PageRequest<'a> {
    /// How many messages to return. Clamped by the configured ceiling and by [`MAX_PAGE`].
    pub limit: Option<u16>,
    /// Step back from this message id, exclusive. Hand back [`Page::next_before`].
    pub before: Option<&'a str>,
    /// Start of a time span, inclusive, as an ISO-8601 instant, or a [`Page::next_since`] handed
    /// back unchanged.
    pub since: Option<&'a str>,
    /// End of a time span, EXCLUSIVE, as an ISO-8601 instant. Requires `since`.
    pub until: Option<&'a str>,
    /// A span that starts this many hours before now, on this server's clock, and runs to now.
    /// Stands alone: refused with any of the three above. `#190 voice-agent-tools`.
    pub hours: Option<u64>,
}

/// The longest relative window any tool reads, in hours: one week.
pub const MAX_WINDOW_HOURS: u64 = 168;

/// Milliseconds per hour, for turning a relative window into an instant.
const HOUR_MS: i64 = 3_600_000;

/// This server's clock, in milliseconds since the Unix epoch.
///
/// The one reading a relative window is resolved against. `#190 voice-agent-tools`: a caller that
/// wants "the last 24 hours" should not have to learn the time first and do date arithmetic — at
/// the speed of a voice turn, every extra round is another chance to fail.
#[must_use]
pub fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// The instant `hours` before `now_ms`, for a span that runs to now.
///
/// # Errors
///
/// [`OpError::InvalidHours`] outside `1..=MAX_WINDOW_HOURS`.
pub fn hours_before(hours: u64, now_ms: i64) -> Result<i64, OpError> {
    if !(1..=MAX_WINDOW_HOURS).contains(&hours) {
        return Err(OpError::InvalidHours);
    }
    let span = i64::try_from(hours).map_err(|_| OpError::InvalidHours)? * HOUR_MS;
    Ok(now_ms - span)
}

/// One step of a walk through a channel, and everything needed to take the next one.
///
/// Every field here exists to stop a caller mistaking a page for the whole. The issue this comes
/// from was reported because a model asked "how many messages are in this channel?" and answered
/// **100** — the size of the page it had been handed, by a response that never said it was a page.
#[derive(Clone, Debug)]
pub struct Page {
    /// Channel that was read.
    pub channel: ChannelInfo,
    /// The messages, oldest first.
    pub messages: Vec<Message>,
    /// The page size actually used, after both ceilings.
    pub limit: u16,
    /// Whether messages exist beyond this page in the direction of travel.
    ///
    /// Decided by over-fetching one and dropping it, so it is a fact rather than an inference from
    /// a full window. A time span read from a provider that reads by time is also `true` when the
    /// provider could not prove the span ends after this page: the next step may come back empty,
    /// which is better than a walk that silently stops short. remote-ops-audit W10
    /// `#287 bulk-reads`. Such a provider's step that came back empty is continued on its own
    /// cursor, up to [`MAX_SPAN_STEPS`] range reads; one still empty after them, or one that leaves
    /// no message to resume after, is answered by the read this route made before range reads, as
    /// that read always answered it. That read may say `false` for an empty step that is not the
    /// span's end (on Slack, one stopped by a run of system events longer than its page budget), as
    /// it always could; asking for the same step again moves forward. Fix round 3 of
    /// remote-ops-audit W10 `#287 bulk-reads`.
    pub has_more: bool,
    /// The `before` cursor for the next step back. Set only when [`Page::has_more`].
    pub next_before: Option<MessageId>,
    /// Where the next step of a range walk starts, handed back as `since`. Set only when
    /// [`Page::has_more`].
    ///
    /// The instant of this page's newest message, [`RESUME_SEPARATOR`], and that message's id
    /// (`2026-08-17T20:53:20.002Z~1539014289010982913`): the next step reads from that
    /// millisecond and leaves out every message up to that one. Not the millisecond after it:
    /// two messages can be created in the same millisecond, a step can end between them (cut
    /// there by the page size, or by a provider answering fewer than it was asked for), and
    /// resuming at the next millisecond would lose the second for good. Nor that millisecond
    /// alone, which would hand back again what this page returned. The read `/page` always made
    /// resumes exactly after that message, so its over-fetch is spent on none it returned.
    ///
    /// Only where a provider's own range read answered the step, and the message it over-fetched
    /// and dropped is newer than the page's newest, is it the plain instant of the millisecond
    /// after: the page then holds every message of its last millisecond, and such a read takes
    /// the window by creation time. Fix round 1 of remote-ops-audit W10-W14 `#287 bulk-reads`.
    pub next_since: Option<String>,
    /// When the page was answered from the message cache's copy (`#649 voice-agent-tools`): when
    /// the cache last listed the channel's newest end, RFC 3339. `None` for a page read upstream.
    pub as_of: Option<String>,
    /// Why this page is dated rather than current (`#2851 page-route-cache-answer`): the doubt
    /// or gate words a timeline answer carries, said on the page itself. `None` for an upstream
    /// page and for every tool read.
    pub refresh_failed: Option<String>,
    /// A step back's walk is under way (`#2851`): the page says so instead of waiting for it,
    /// and the stream's `older` event lands the rows.
    pub older_pending: bool,
}

/// What separates the instant from the message id in a [`Page::next_since`].
pub const RESUME_SEPARATOR: char = '~';

/// Where a step of a walk through a span starts: `since`, and, for a step that resumes a walk,
/// the last message the step before it returned.
#[derive(Clone, Copy, Debug)]
struct SpanStart {
    /// The first instant read, Unix milliseconds.
    ms: i64,
    /// The numeric id of the last message already returned; only messages after it are new.
    after: Option<u64>,
}

/// Parse a caller's `since`: an instant, or a [`Page::next_since`] that names a message too.
///
/// A message is accepted only in the millisecond its own id says it was created in, as this
/// server hands it back: anything else is a resume point no step could have given.
fn span_start(value: Option<&str>) -> Result<Option<SpanStart>, OpError> {
    let Some(raw) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let (at, after) = match raw.split_once(RESUME_SEPARATOR) {
        None => (raw, None),
        Some((at, id)) => (at, Some(MessageId(id.trim().to_owned()))),
    };
    let ms = crate::clock::instant_ms(at).ok_or(OpError::InvalidRange)?;
    let after = match after {
        None => None,
        Some(id) if id.created_at_ms() == Some(ms) => id.numeric(),
        Some(_) => return Err(OpError::InvalidRange),
    };
    Ok(Some(SpanStart { ms, after }))
}

/// [`Page::next_since`] after `last`, the newest message a step through a span returned.
///
/// `beyond` is the instant of the message a provider's own range read brought past the page and
/// was dropped, `None` for none or for a step the read `/page` always made answered. A message
/// whose id is not a snowflake cannot be resumed after, and is resumed past at the next
/// millisecond, as every walk was before.
pub(crate) fn resume_point(last: &Message, beyond: Option<i64>) -> Option<String> {
    let ms = message_ms(last)?;
    if beyond.is_some_and(|beyond| beyond > ms) || last.id.numeric().is_none() {
        return Some(crate::clock::iso_from_ms(ms + 1));
    }
    Some(format!(
        "{}{RESUME_SEPARATOR}{}",
        crate::clock::iso_from_ms(ms),
        last.id
    ))
}

impl Page {
    /// How many messages this page carries.
    #[must_use]
    pub fn returned(&self) -> usize {
        self.messages.len()
    }
}

/// Parse a caller-supplied cursor into a message id.
fn cursor(value: Option<&str>) -> Result<Option<MessageId>, OpError> {
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(None),
        Some(raw) => {
            let id = MessageId(raw.to_owned());
            if id.numeric().is_none() {
                return Err(OpError::InvalidCursor);
            }
            Ok(Some(id))
        }
    }
}

/// Whether an optional argument is absent or only whitespace, which every parser here treats alike.
fn blank(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim().is_empty())
}

fn instant(value: Option<&str>) -> Result<Option<i64>, OpError> {
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(None),
        Some(raw) => crate::clock::instant_ms(raw)
            .map(Some)
            .ok_or(OpError::InvalidRange),
    }
}

/// One step of a walk: a page that knows it is a page. Read scope.
///
/// Unfiltered by class (`#3453`), as [`timeline`] is. Both callers that serve
/// a step class it themselves, which is what keeps the cursors raw: the
/// `/page` route drops transcripts always and infrastructure while it's
/// hidden, while MCP's `read_page` asks about system traffic alone
/// (`#3468`), so a trace root still stands there. That split is chosen, not
/// an accident of which door a caller used — a transcript is work the owner
/// asked an agent to do, and this slice is about infrastructure.
///
/// `caller` is the scope of whoever asked, as for [`messages`].
///
/// # Errors
///
/// [`OpError::UnknownChannel`], [`OpError::InvalidCursor`] for a cursor that is not a snowflake,
/// [`OpError::InvalidRange`] for an unparseable or contradictory span, [`OpError::InvalidHours`]
/// or [`OpError::HoursWithSpan`] for an unusable relative window, or [`OpError::Chat`].
pub async fn page(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    request: PageRequest<'_>,
) -> Result<Page, OpError> {
    let channel = allowed(state, channel_id).await?;
    let before = cursor(request.before)?;
    let until = instant(request.until)?;
    let start = match request.hours {
        None => span_start(request.since)?,
        // A blank `since` is absent, as everywhere else here: a model that sends `"since": ""`
        // beside `hours` asked for one window, not two.
        Some(_) if !blank(request.since) || until.is_some() || before.is_some() => {
            return Err(OpError::HoursWithSpan);
        }
        // From then to now is exactly a `since` walk with no end, so it is one.
        Some(hours) => Some(SpanStart {
            ms: hours_before(hours, now_ms())?,
            after: None,
        }),
    };
    let since = start.map(|start| start.ms);
    if (since.is_some() || until.is_some()) && before.is_some() {
        return Err(OpError::InvalidRange);
    }
    if until.is_some() && since.is_none() {
        // An open-ended "everything before this instant" is a `before` walk wearing a time
        // costume, and answering it would need a cursor this server has no way to place a page
        // relative to. Say so instead of returning a span that is not the one asked for.
        return Err(OpError::InvalidRange);
    }
    if let (Some(from), Some(to)) = (since, until) {
        if to <= from {
            return Err(OpError::InvalidRange);
        }
    }

    let limit = state
        .effective_limit(request.limit)
        .min(MAX_PAGE)
        .min(state.config.chat.max_fetch_limit);
    // The over-fetch. One extra message answers "is there more" outright; the alternative is a
    // second round trip or the guess that a full window means more exists.
    let probe = limit + 1;

    // `#649 voice-agent-tools`: a voice agent's newest page, or its page of the last few hours, from
    // the message cache when that holds it. Not a step back (`before`), a bounded span (`until`), or
    // a step that resumes after a message.
    if tool_read()
        && before.is_none()
        && until.is_none()
        && start.is_none_or(|start| start.after.is_none())
    {
        if let Some(page) = cached_page(state, caller, &channel, since, limit).await {
            return Ok(page);
        }
    }

    // `#2851 page-route-cache-answer`: a page caller's newest page and step back answer the way
    // a timeline read answers them (dated, at once, read behind), because the page folds this
    // route's payloads as timeline payloads. Tool reads are untouched above; spans (`since` /
    // `until`) keep proven-or-upstream below for cursor honesty. A TestRead caller never starts
    // an upstream read here (`#2060`), so it keeps today's path.
    if !tool_read() && caller != crate::auth::Scope::TestRead {
        if before.is_none() && until.is_none() && start.is_none() {
            if let Some(page) = page_newest_from_copy(state, caller, &channel, limit).await {
                return Ok(page);
            }
        }
        if let Some(below_id) = before.clone() {
            if start.is_none() && until.is_none() {
                let page = crate::read_reason::ReadReason::Older
                    .scope(page_step_back(state, caller, &channel, &below_id, limit))
                    .await?;
                if let Some(page) = page {
                    return Ok(page);
                }
            }
        }
    }
    // Before the fetch, not after: see `ReadAhead::remember`.
    let fetch_began = std::time::Instant::now();
    // `#208 persistent-cache`. A step that resumes after a message (`Page::next_since`) leaves
    // out the messages of its first millisecond the step before returned, so what it lists
    // whole starts at the millisecond after: a message of that millisecond it did not list is
    // not missing from the channel.
    let page_read = match (start, &before) {
        (Some(SpanStart { ms, after }), _) => crate::cache::observe::PageRead::Since {
            since_ms: if after.is_some() { ms + 1 } else { ms },
            until_ms: until,
        },
        (None, Some(_)) => crate::cache::observe::PageRead::Before,
        (None, None) => crate::cache::observe::PageRead::Newest,
    };
    // Only a walk forward from an instant: the span the cache would answer from its coverage. Not
    // a step that resumes after a message, which asks for less than the span from its instant.
    let resumes = start.is_some_and(|start| start.after.is_some());
    let shadow = since.filter(|_| !resumes).and_then(|since_ms| {
        let ask = Ask::Page {
            since_ms,
            until_ms: until,
            limit: usize::from(limit),
        };
        state
            .message_cache
            .shadow(&channel.id, ask, &Excluded::default(), || {
                crate::recent::live_fed(state, &channel.id)
            })
    });
    let fill = state.message_cache.begin_foreground(caller, &channel.id);
    let (mut messages, forward, unproven, beyond) = match start {
        Some(SpanStart { ms: from, after }) => {
            // One step of a range read, oldest first: remote-ops-audit W10 `#287 bulk-reads`. A
            // provider that reads by time itself reads the span and nothing after it. One that
            // does not answers with the read this route always made (`chat::emulated_range`):
            // `after` the millisecond before `since`, because Discord's `after` is EXCLUSIVE and
            // the `since` edge inclusive. Off by one there silently drops a message that sits
            // exactly on the boundary — the edge the issue asks be tested.
            let mut native =
                state.chat.read_caps(&channel.id).range == crate::chat::Support::Native;
            let asked_native = native;
            let range = crate::chat::TimeRange {
                since_ms: from,
                until_ms: until,
            };
            // Both edges applied to the message's own creation instant, because the boundary
            // cursor is only millisecond-accurate: the extra millisecond it lets through at the
            // bottom is trimmed here, and a message exactly at `until` is deterministically OUT.
            // The range read has trimmed already; this holds every provider to the same edges.
            // A step that resumes after a message (`Page::next_since`) reads that message's
            // millisecond again, and leaves out what the step before returned: every id up to
            // that one, ids ordering as their messages were created. Fix round 1 of
            // remote-ops-audit W10-W14 `#287 bulk-reads`.
            let in_span = |m: &Message| {
                message_ms(m).is_none_or(|ms| ms >= from && until.is_none_or(|to| ms < to))
                    && after.is_none_or(|after| m.id.numeric().is_none_or(|id| id > after))
            };
            // Where the read this route always made starts: after the message the step before
            // returned last, so its over-fetch counts only messages this step has not returned.
            let resume = after.map(|after| after.to_string());
            let mut read = if let (false, Some(resume)) = (native, &resume) {
                crate::chat::emulated_range(
                    state.chat.as_ref(),
                    &channel.id,
                    &crate::chat::ReadScope::Main,
                    range,
                    crate::chat::RangeOrder::OldestFirst,
                    probe,
                    Some(resume),
                )
                .await?
            } else {
                // A provider's own read has no cursor at a message: it reads from `since`, and
                // the message the step before ended on comes back first. One more is asked for
                // it, so the over-fetch still answers "is there more" for this step.
                let ask = if after.is_some() { probe + 1 } else { probe };
                let mut cursor: Option<String> = None;
                let mut steps = 0;
                loop {
                    let mut step = state
                        .chat
                        .fetch_range(
                            &channel.id,
                            &crate::chat::ReadScope::Main,
                            range,
                            crate::chat::RangeOrder::OldestFirst,
                            ask,
                            cursor.as_deref(),
                        )
                        .await?;
                    steps += 1;
                    if step.emulated {
                        // The read this route always made, answered as it always was, even where
                        // the provider said it reads by time and then could not just now. Fix
                        // round 1 of remote-ops-audit W10 `#287 bulk-reads`.
                        native = false;
                    }
                    step.messages.retain(in_span);
                    // A provider's own step may come back empty and still not be the end: a
                    // bridge "may answer fewer, as long as next and exhausted say so", and
                    // Slack's narrowing can prove a long stretch empty without reaching a message
                    // past it. Such a step is followed on the provider's own cursor, within
                    // `MAX_SPAN_STEPS`. Fix round 2 of remote-ops-audit W10 `#287 bulk-reads`.
                    let nothing_yet = native
                        && step.as_of.is_none()
                        && !step.exhausted
                        && step.messages.is_empty();
                    match step.next.clone() {
                        Some(next) if nothing_yet && steps < MAX_SPAN_STEPS => {
                            cursor = Some(next);
                        }
                        _ => break step,
                    }
                }
            };
            // A native step that is not exhausted and still gives this route no message to resume
            // after would answer `has_more: false`, and end the walk on a short step. Fix round 2
            // of remote-ops-audit W10 `#287 bulk-reads`: never on the range read's word; the read
            // this route always made is made instead, as for an older copy below, and answered as
            // that read always was, an empty page with `false` included (fix round 3).
            let stranded = native
                && !read.exhausted
                && read.messages.len() <= usize::from(limit)
                && read.messages.last().and_then(message_ms).is_none();
            // A step the provider fell back to the read this route always made for read from the
            // window's edge, where a step resuming after a message must not: its over-fetch was
            // spent on messages already returned. Fix round 1 of remote-ops-audit W10-W14.
            let from_the_edge = asked_native && read.emulated && resume.is_some();
            if (native && (read.as_of.is_some() || stranded)) || from_the_edge {
                // An answer from a copy the provider could not bring up to date never stands in
                // for the read this route always made: that one is made instead, at the cost of
                // the wasted request. remote-ops-audit section 4.3 `#287 bulk-reads`.
                read = crate::chat::emulated_range(
                    state.chat.as_ref(),
                    &channel.id,
                    &crate::chat::ReadScope::Main,
                    range,
                    crate::chat::RangeOrder::OldestFirst,
                    probe,
                    resume.as_deref(),
                )
                .await?;
                native = false;
            }
            // A native read says whether it reached the span's end. One that did not, and came
            // back no longer than a page, may have stopped short of more: Slack's, narrowing a
            // window too large to read whole, returns the run next to `since` that it could
            // isolate. That is "there may be more", never "there is no more".
            let unproven = native && !read.exhausted;
            let mut fetched = read.messages;
            fetched.retain(in_span);
            // A provider's own read takes the window by creation time, oldest first: when the
            // message it brought past the page is newer than the page's newest, the page holds
            // every message of that millisecond, and the next step can start after it.
            let beyond = fetched
                .get(usize::from(limit))
                .filter(|_| native)
                .and_then(message_ms);
            (fetched, true, unproven, beyond)
        }
        None => {
            let fetched = state
                .chat
                .fetch_page(&channel.id, probe, before.as_ref(), None)
                .await?;
            (fetched, false, false, None)
        }
    };

    let has_more = messages.len() > usize::from(limit)
        || (unproven && messages.last().is_some_and(|m| message_ms(m).is_some()));
    if let Some(shadow) = shadow {
        shadow.compare(Upstream::of(&messages, has_more || unproven));
    }
    if let Some(fill) = fill {
        // A provider's own range read that did not prove it reached the span's end proves
        // nothing whole, whatever it returned: rows only (`#208 persistent-cache`).
        fill.offer_page(page_read, &messages, has_more || unproven);
    }
    if has_more {
        if forward {
            // Walking forward, the extra one is the NEWEST; drop it from that end.
            messages.truncate(usize::from(limit));
        } else {
            let excess = messages.len() - usize::from(limit);
            messages.drain(..excess);
        }
    }
    stamp(state, &mut messages);
    // Marked, not dropped: this route is also what the page draws the channel from, and the page
    // shows a placeholder dimmed rather than pretending it is not there. The agent's `read_page`
    // tool is what leaves them out; see `mcp::protocol::run_page`.
    crate::noise::filter_for(state, &channel.id)
        .await
        .mark(&mut messages);
    // `#191 read-aloud-first-lag`: the page draws the channel from this, and then asks to hear it.
    state
        .read_ahead
        .remember(&channel.id, None, &messages, fetch_began);

    let (next_before, next_since) = if !has_more {
        (None, None)
    } else if forward {
        // Resume after the newest message returned, so the next step covers the rest of the span
        // without repeating this one's last message, or losing one created in its millisecond.
        (
            None,
            messages.last().and_then(|last| resume_point(last, beyond)),
        )
    } else {
        (messages.first().map(|m| m.id.clone()), None)
    };

    Ok(Page {
        channel,
        messages,
        limit,
        has_more,
        next_before,
        next_since,
        as_of: None,
        refresh_failed: None,
        older_pending: false,
    })
}

/// A voice agent's page answered from the message cache's newest Main messages, or `None` when the
/// cache does not hold it and the page is read upstream. `#649 voice-agent-tools`.
///
/// The newest page (`since` absent) is the newest `limit` messages the cache holds, and says there
/// may be older ones: the cache cannot prove where the channel begins. A page from `since` is
/// answered only when the cache's newest stretch reaches back past `since`, so every message of the
/// span from there to now is in it.
async fn cached_page(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelInfo,
    since: Option<i64>,
    limit: u16,
) -> Option<Page> {
    // An empty set, as the window above takes one: the page's cursors are
    // raw and its caller classes the step (`#3468`).
    let copy = cached_view(
        state,
        &channel.id,
        crate::threads::TimelineView::Main,
        usize::from(MAX_PAGE) + 1,
        &Excluded::default(),
    )
    .await?;
    let mut messages = copy.messages;
    let wanted = usize::from(limit);
    let (has_more, next_before, next_since) = match since {
        None => {
            if messages.is_empty() {
                return None;
            }
            let skip = messages.len().saturating_sub(wanted);
            messages.drain(..skip);
            (true, messages.first().map(|m| m.id.clone()), None)
        }
        Some(from) => {
            if !messages
                .first()
                .and_then(message_ms)
                .is_some_and(|ms| ms < from)
            {
                return None;
            }
            let newest = messages.last().and_then(message_ms);
            messages.retain(|m| message_ms(m).is_none_or(|ms| ms >= from));
            if messages.is_empty() {
                return None;
            }
            // Whether the copy may skip a message of the span: then the page never says the span
            // ends here, and the next step reads upstream.
            let holes = match newest {
                Some(newest) => !cache_covers(state, &channel.id, from, newest + 1).await,
                None => true,
            };
            let more = messages.len() > wanted || holes;
            messages.truncate(wanted);
            let next = if more {
                messages.last().and_then(|last| resume_point(last, None))
            } else {
                None
            };
            (more, None, next)
        }
    };
    drop(refresh_behind(state, caller, &channel.id));
    crate::cache_first::note(crate::cache_first::Source::CacheFirst);
    stamp(state, &mut messages);
    crate::noise::filter_for(state, &channel.id)
        .await
        .mark(&mut messages);
    Some(Page {
        channel: channel.clone(),
        messages,
        limit,
        has_more,
        next_before,
        next_since,
        as_of: copy.checked_ms.map(crate::clock::iso_from_ms),
        refresh_failed: None,
        older_pending: false,
    })
}

/// `#2851 page-route-cache-answer`: a page caller's newest Main page answered the way a timeline
/// read answers it — proven or warm held rows at once, dated, with the upstream page read behind
/// them; a cold or gated copy answers a dated empty page at once, naming why, with the read
/// behind it. No copy at all is a dated empty page naming it, its behind page
/// kept and published (`#3204`). `None` only where the sink cannot
/// honestly date an answer: the caller reads upstream, as before.
async fn page_newest_from_copy(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelInfo,
    limit: u16,
) -> Option<Page> {
    let request = crate::threads::TimelineRequest {
        view: crate::threads::TimelineView::Main,
        thread_id: None,
        before: None,
        after: None,
        limit,
    };
    let ask = Ask::Timeline {
        view: crate::threads::TimelineView::Main,
        thread: None,
        limit: usize::from(limit),
    };
    // Unfiltered, as this page read always was: it isn't the raw timeline
    // route, and its own classification happens after it answers.
    if let Some(stale) = state
        .message_cache
        .stale_timeline(&channel.id, &ask, &Excluded::default())
        .await
    {
        let behind_wanted = behind_read_wanted(state, &channel.id, &request, &stale);
        if behind_wanted {
            spawn_behind_page(
                state,
                caller,
                &channel.id,
                limit,
                false,
                stale.messages.clone(),
            );
        }
        // Dated as the timeline dates a warm page (`#2851` F1): the head's checked instant,
        // else the oldest held row's observation — never now, which would claim a freshness
        // the copy does not have.
        let as_of_ms = stale
            .incomplete
            .as_ref()
            .and_then(|incomplete| incomplete.as_of_ms)
            .or(stale.checked_ms)
            .or_else(|| {
                stale
                    .messages
                    .iter()
                    .filter_map(|message| message.observed_ms)
                    .min()
            });
        let refresh_failed = match &stale.incomplete {
            Some(incomplete) => Some(incomplete.why.clone()),
            None if behind_wanted => Some(CACHE_FIRST.to_owned()),
            None => None,
        };
        let has_more = !stale.reaches_start;
        let mut messages = stale.messages;
        let next_before = has_more
            .then(|| messages.first().map(|message| message.id.clone()))
            .flatten();
        stamp(state, &mut messages);
        crate::noise::filter_for(state, &channel.id)
            .await
            .mark(&mut messages);
        crate::cache_first::note(crate::cache_first::Source::Cache);
        return Some(Page {
            channel: channel.clone(),
            messages,
            limit,
            has_more,
            next_before,
            next_since: None,
            as_of: as_of_ms.map(crate::clock::iso_from_ms),
            refresh_failed,
            older_pending: false,
        });
    }
    match state
        .message_cache
        .miss_timeline(&channel.id, &ask, &Excluded::default())
        .await
    {
        Some(crate::cache::sink::MissAnswer::Miss(miss)) => {
            spawn_behind_page(state, caller, &channel.id, limit, false, Vec::new());
            crate::cache_first::note(crate::cache_first::Source::CacheFirst);
            Some(Page {
                channel: channel.clone(),
                messages: Vec::new(),
                limit,
                has_more: true,
                next_before: None,
                next_since: None,
                as_of: Some(crate::clock::iso_from_ms(crate::store::now_ms())),
                refresh_failed: Some(
                    miss.incomplete
                        .map_or_else(|| CACHE_MISS.to_owned(), |doubt| doubt.why),
                ),
                older_pending: false,
            })
        }
        Some(crate::cache::sink::MissAnswer::Gated(gated)) => {
            let no_copy = gated.no_copy();
            if no_copy {
                // What a no-copy behind read landed, kept past one poll
                // (`#3204`); a kept refusal never defeats this dated
                // answer, it is simply spent here.
                let key = RefreshKey::timeline(
                    channel.id.clone(),
                    crate::threads::TimelineView::Main,
                    None,
                    limit,
                );
                if let Some(crate::cache_first::LandedAnswer::Page(landed)) =
                    state.landed.take_miss(&key, None)
                {
                    let mut messages = landed.page.messages;
                    let has_more = landed.page.has_more;
                    let next_before = has_more
                        .then(|| messages.first().map(|message| message.id.clone()))
                        .flatten();
                    stamp(state, &mut messages);
                    crate::noise::filter_for(state, &channel.id)
                        .await
                        .mark(&mut messages);
                    crate::cache_first::note(crate::cache_first::Source::Landed);
                    return Some(Page {
                        channel: channel.clone(),
                        messages,
                        limit,
                        has_more,
                        next_before,
                        next_since: None,
                        as_of: None,
                        refresh_failed: None,
                        older_pending: false,
                    });
                }
            }
            let doomed = gated == crate::cache::sink::GateReason::Unrouted
                && state.providers.client_for(&channel.id).is_none();
            if !doomed {
                spawn_behind_page(state, caller, &channel.id, limit, no_copy, Vec::new());
            }
            crate::cache_first::note(crate::cache_first::Source::CacheFirst);
            Some(Page {
                channel: channel.clone(),
                messages: Vec::new(),
                limit,
                has_more: true,
                next_before: None,
                next_since: None,
                as_of: Some(crate::clock::iso_from_ms(crate::store::now_ms())),
                refresh_failed: Some(gated.words().to_owned()),
                older_pending: false,
            })
        }
        None => None,
    }
}

/// `#2851 page-route-cache-answer`: the upstream newest page read a dated page answer stands in
/// for, behind the answer: one in flight per channel and page size (the Main timeline key, so a
/// timeline refresh and a page refresh of the same rows are one read), scheduled under the
/// timeline's own refresh discipline. Its rows land through the writer, which emits no live
/// events of its own, so `#3207` publishes them here in every case — served ids excluded,
/// then corrections for the served rows, as a timeline behind read does. A plain client's
/// cursor and more-above still wait for its next poll (accepted: a first-row re-read races
/// the writer and the burst), and a published row older than the drawn foot is ordered by
/// that poll too.
fn spawn_behind_page(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelId,
    limit: u16,
    no_copy: bool,
    served: Vec<Message>,
) {
    let limit = usize::from(limit);
    // The claim is the discipline, as for a timeline answer's behind
    // read: one in flight, and a landed read makes the next answer
    // fresh rather than dated.
    let key = RefreshKey::timeline(
        channel.clone(),
        crate::threads::TimelineView::Main,
        None,
        u16::try_from(limit).unwrap_or(u16::MAX),
    );
    let Some(claim) = state.message_cache.claim_refresh(key.clone()) else {
        return;
    };
    let view_key = RefreshKey::view(channel.clone(), crate::threads::TimelineView::Main, None);
    if no_copy && !state.refresh_schedule.try_schedule(&view_key) {
        // The timeline's schedule discipline, with the correction armed
        // for its due instant rather than dropped (`#3204`).
        drop(claim);
        let (state, channel) = (state.clone(), channel.clone());
        let limit = u16::try_from(limit).unwrap_or(u16::MAX);
        drop(tokio::spawn(async move {
            state.refresh_schedule.wait_until_due(&view_key).await;
            spawn_behind_page(&state, caller, &channel, limit, true, served);
        }));
        return;
    }
    let (state, channel) = (state.clone(), channel.clone());
    let fetch_began = std::time::Instant::now();
    drop(tokio::spawn(crate::read_reason::ReadReason::Refresh.scope(
        async move {
            let _claim = claim;
            let fill = state.message_cache.begin_foreground(caller, &channel);
            let read_start = fill.as_ref().map(crate::cache::Fill::read_start);
            let probe = u16::try_from(limit.saturating_add(1)).unwrap_or(u16::MAX);
            match state.chat.fetch_page(&channel, probe, None, None).await {
                Ok(mut fetched) => {
                    let has_more = fetched.len() > limit;
                    if let Some(fill) = fill {
                        fill.offer_page(
                            crate::cache::observe::PageRead::Newest,
                            &fetched,
                            has_more,
                        );
                    }
                    if has_more {
                        fetched.drain(..fetched.len() - limit);
                    }
                    state
                        .read_ahead
                        .remember(&channel, None, &fetched, fetch_began);
                    {
                        if no_copy {
                            state.refresh_schedule.note_outcome(&view_key, true);
                        }
                        let request = crate::threads::TimelineRequest {
                            view: crate::threads::TimelineView::Main,
                            thread_id: None,
                            before: None,
                            after: None,
                            limit: u16::try_from(limit).unwrap_or(u16::MAX),
                        };
                        let page = crate::threads::TimelinePage {
                            next_before: has_more
                                .then(|| fetched.first().map(|message| message.id.0.clone()))
                                .flatten(),
                            messages: fetched,
                            has_more,
                            ..crate::threads::TimelinePage::default()
                        };
                        let publish_page = page.clone();
                        // Kept only with no copy (`#3204`); published always (`#3207`).
                        if no_copy {
                            state.landed.keep_for_miss(
                                key,
                                None,
                                state.landed.generation(),
                                crate::cache_first::LandedAnswer::Page(Box::new(
                                    crate::cache_first::LandedRead {
                                        page,
                                        position: None,
                                        began_ms: crate::store::now_ms(),
                                        fetch_began,
                                    },
                                )),
                                crate::cache_first::OLDER_KEPT,
                            );
                        }
                        publish_behind_page(
                            &state,
                            &channel,
                            &request,
                            &publish_page,
                            &served,
                            crate::store::now_ms(),
                            read_start,
                        )
                        .await;
                        if !served.is_empty() {
                            publish_serve_corrections(&state, &channel, served).await;
                        }
                    }
                }
                Err(error) => {
                    if no_copy {
                        state.refresh_schedule.note_outcome(&view_key, false);
                    }
                    tracing::debug!(%channel, %error, "page refresh behind a dated page failed")
                }
            }
        },
    )));
}

/// `#2851 page-route-cache-answer`: a page caller's step back through the timeline's older
/// machinery: proven from the copy at once, or one walk behind a pending page, or the
/// backed-off retry page. `None` when the step cannot be framed from the copy (the cursor row
/// is not held): the caller reads upstream, as before. The step's own cursor is the Page
/// contract's plain message id, resolved to the machinery's below-cursor through the held row.
async fn page_step_back(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelInfo,
    below_id: &MessageId,
    limit: u16,
) -> Result<Option<Page>, OpError> {
    let chan = state.message_cache.chan_key(&channel.id);
    if chan.is_none() && !state.message_cache.copy_expected() {
        return Ok(None);
    }
    // Unrouted or closed (`#3204`): no held row to frame from, so the
    // plain id is the provider's cursor and the one walk answers
    // pending at the same cursor, never inline.
    // The cursor row from the copy, retrying the writer's transient
    // refusals (a step must not fall through to an upstream page
    // because the writer was mid-batch). Held, the step frames the
    // served-cursor machinery; unheld or blocked, the plain id is
    // the provider's own cursor, and the step walks it the way a
    // timeline step with a backend cursor does — no lookup read is
    // spent resolving what the walk's own page answers.
    let mut held_row = None;
    for _ in 0..5 {
        match chan.as_ref().and_then(|chan| {
            state
                .message_cache
                .cache()
                .map(|cache| cache.message(chan, below_id))
        }) {
            Some(crate::cache::Read::Served(Some(row))) => {
                held_row = Some(row.message);
                break;
            }
            Some(crate::cache::Read::Served(None)) => break,
            Some(crate::cache::Read::Blocked | crate::cache::Read::Off) => break,
            _ => tokio::task::yield_now().await,
        }
    }
    let (request, below) = match &held_row {
        Some(row) => {
            let cursor = crate::timeline_served::encode(
                &channel.id,
                crate::threads::TimelineView::Main,
                None,
                std::slice::from_ref(row),
            )
            .map_err(|_| OpError::CursorMismatch)?;
            let Some(below) = crate::timeline_served::decode(
                &cursor,
                &channel.id,
                crate::threads::TimelineView::Main,
                None,
            )
            .map_err(|_| OpError::CursorMismatch)?
            else {
                return Ok(None);
            };
            (
                crate::threads::TimelineRequest {
                    view: crate::threads::TimelineView::Main,
                    thread_id: None,
                    before: Some(cursor),
                    after: None,
                    limit,
                },
                Some(below),
            )
        }
        None => (
            crate::threads::TimelineRequest {
                view: crate::threads::TimelineView::Main,
                thread_id: None,
                before: Some(below_id.0.clone()),
                after: None,
                limit,
            },
            None,
        ),
    };
    let to_page = |page: crate::threads::TimelinePage| {
        let has_more = page.has_more;
        // A pending or backed-off page carries no rows: its cursor is the step's own, so the
        // retry steps from the same place (`#2851` F4).
        let next_before = has_more.then(|| {
            page.messages
                .first()
                .map_or_else(|| below_id.clone(), |message| message.id.clone())
        });
        Page {
            channel: channel.clone(),
            messages: page.messages,
            limit,
            has_more,
            next_before,
            next_since: None,
            as_of: page.as_of,
            refresh_failed: page.refresh_failed,
            older_pending: page.older_pending,
        }
    };
    if let Some(below) = &below {
        if let Some(page) = older_from_cache(
            state,
            caller,
            channel,
            &request,
            below,
            &Excluded::default(),
        )
        .await?
        {
            return Ok(Some(to_page(page)));
        }
    }
    let held: Option<std::sync::Arc<dyn crate::held_replies::HeldReplies>> =
        Some(std::sync::Arc::clone(&state.message_cache) as _);
    let walk = match &below {
        Some(below) => match state
            .message_cache
            .relist_view(&channel.id, crate::threads::TimelineView::Main)
        {
            Some(view) => OlderWalk::Relist {
                below: below.clone(),
                view,
            },
            None => OlderWalk::Served {
                below: below.clone(),
            },
        },
        None => OlderWalk::Page {
            before: below_id.clone(),
        },
    };
    match older_step(state, caller, &channel.id, &request, walk, held).await? {
        OlderAnswer::Page(read) => {
            let mut page = to_page(read.page);
            stamp(state, &mut page.messages);
            crate::noise::filter_for(state, &channel.id)
                .await
                .mark(&mut page.messages);
            Ok(Some(page))
        }
        OlderAnswer::Relisted => {
            if let Some(below) = &below {
                if let Some(page) = older_from_cache(
                    state,
                    caller,
                    channel,
                    &request,
                    below,
                    &Excluded::default(),
                )
                .await?
                {
                    return Ok(Some(to_page(page)));
                }
            }
            Ok(Some(to_page(older_fallback(&request, false))))
        }
        OlderAnswer::Pending => Ok(Some(to_page(older_fallback(&request, true)))),
        OlderAnswer::BackedOff => Ok(Some(to_page(older_fallback(&request, false)))),
    }
}

/// When a message was created; see [`Message::created_ms`].
fn message_ms(message: &Message) -> Option<i64> {
    message.created_ms()
}

/// The thread openings one walk has fetched, and the bound they share
/// (`#3468`).
///
/// A walk that judges a cap, a `since` boundary or exhaustion can't class
/// a reply whose root it hasn't reached and no copy classes, so it opens
/// that thread first: the copy's held root where there is one, then the
/// thread's own timeline to its start, as a recap's context walk reads
/// it. [`MAX_RECAP_CONTEXT_THREADS`] threads and [`MAX_RECAP_PAGES`]
/// pages each bound the whole walk, classification and context together,
/// so a slot an opening frees isn't spent twice. A thread past the bound,
/// or one whose opening was refused or cut short, stays unplaced, and
/// the caller says so rather than counting it as ordinary work. Only a
/// refusal and the test fence unplace a thread that way, though: a
/// deleted thread answering 404, or access withdrawn mid-walk, fails the
/// whole count or recap rather than standing in it unplaced. Whether a
/// lost thread should answer as missing rows instead is a decision
/// nobody has taken, and it isn't one a bound should take quietly.
#[derive(Default)]
struct ThreadOpenings {
    /// Each opening read, with whether its walk fell short of the start.
    openings: Vec<(String, Vec<Message>, bool)>,
}

impl ThreadOpenings {
    fn attempted(&self, thread_id: &str) -> bool {
        self.openings.iter().any(|(id, _, _)| id == thread_id)
    }

    /// The threads `rows` reply in that nothing places yet, in the order
    /// the rows meet them: no system or transcript row, no root among
    /// `evidence`, and no opening that reached the thread's start.
    fn unplaced(
        &self,
        rows: &[Message],
        evidence: &[Message],
        classification: &crate::classification::Classification,
    ) -> Vec<String> {
        let rooted: std::collections::HashSet<&str> = evidence
            .iter()
            .filter_map(|message| message.thread.as_ref())
            .filter(|thread| thread.is_root)
            .map(|thread| thread.id.as_str())
            .collect();
        // A root a reply names counts where the copy in hand could be
        // that root, threadless ones included, as `observe_held_roots`
        // judges a held root.
        let root_ids: std::collections::HashSet<&str> = evidence
            .iter()
            .filter(|message| message.thread.as_ref().is_none_or(|thread| thread.is_root))
            .map(|message| message.id.as_str())
            .collect();
        let mut unplaced: Vec<String> = Vec::new();
        for message in rows {
            let Some(thread) = &message.thread else {
                continue;
            };
            if thread.is_root
                || classification.has_system_row(&thread.id)
                || classification.is_transcript(&thread.id)
                || rooted.contains(thread.id.as_str())
                || thread
                    .root_message_id
                    .as_ref()
                    .is_some_and(|root| root_ids.contains(root.as_str()))
                || self
                    .openings
                    .iter()
                    .any(|(id, _, truncated)| id == &thread.id && !truncated)
                || unplaced.contains(&thread.id)
            {
                continue;
            }
            unplaced.push(thread.id.clone());
        }
        unplaced
    }

    /// Open every thread `rows` can't place, up to the bound, teaching
    /// `classification` and growing `evidence` with what the openings
    /// bring. Answers the threads still unplaced afterwards.
    #[allow(clippy::too_many_arguments)]
    async fn place(
        &mut self,
        state: &AppState,
        caller: crate::auth::Scope,
        channel: &ChannelId,
        rows: &[Message],
        evidence: &mut Vec<Message>,
        classification: &mut crate::classification::Classification,
        writes: Writes,
    ) -> Result<std::collections::HashSet<String>, OpError> {
        // The copy first: a root it holds whole costs no provider read,
        // and its candidates in the base only class the roots that are
        // infrastructure, not the ordinary ones a walk also needs placed.
        let roots =
            observe_held_roots(state, channel, classification, rows, None, writes, false).await?;
        evidence.extend(roots);
        for thread_id in self.unplaced(rows, evidence, classification) {
            if self.attempted(&thread_id) {
                continue;
            }
            if !self
                .open(
                    state,
                    caller,
                    channel,
                    &thread_id,
                    evidence,
                    classification,
                    writes,
                )
                .await?
            {
                break;
            }
        }
        // Over everything in hand once more: an owner's reply the walk
        // met surfaces a thread only its opening classed.
        surface_owner_replies(state, channel, classification, evidence, writes).await?;
        Ok(self
            .unplaced(rows, evidence, classification)
            .into_iter()
            .collect())
    }

    /// Read one thread to its start through the ordinary timeline, as a
    /// recap's opening walk does. `false` where the bound is spent or
    /// the thread was already tried. A backend that refuses thread
    /// reads, and the test credential's cache-only fence, leave a
    /// truncated opening rather than failing the walk that asked; every
    /// other error propagates, a deleted thread's 404 included, so the
    /// walk that asked gets no answer at all.
    #[allow(clippy::too_many_arguments)]
    async fn open(
        &mut self,
        state: &AppState,
        caller: crate::auth::Scope,
        channel: &ChannelId,
        thread_id: &str,
        evidence: &mut Vec<Message>,
        classification: &mut crate::classification::Classification,
        writes: Writes,
    ) -> Result<bool, OpError> {
        if self.attempted(thread_id) || self.openings.len() >= MAX_RECAP_CONTEXT_THREADS {
            return Ok(false);
        }
        let mut all: Vec<Message> = Vec::new();
        let mut before: Option<String> = None;
        let mut truncated = false;
        let mut finished = false;
        for _ in 0..MAX_RECAP_PAGES {
            let request = crate::threads::TimelineRequest {
                view: crate::threads::TimelineView::Thread,
                thread_id: Some(thread_id.to_owned()),
                before: before.clone(),
                after: None,
                limit: MAX_PAGE,
            };
            let (_, page) = match timeline(state, caller, channel.as_str(), &request).await {
                Ok(done) => done,
                Err(OpError::Chat(error))
                    if matches!(error.cause(), crate::chat::ChatError::Refused(_)) =>
                {
                    all.clear();
                    break;
                }
                Err(OpError::TestReadCacheOnly) => {
                    all.clear();
                    break;
                }
                Err(error) => return Err(error),
            };
            teach_request_page(state, channel, classification, &request, &page, writes).await?;
            evidence.extend_from_slice(&page.messages);
            let has_more = page.has_more;
            all.extend(page.messages);
            if !has_more {
                finished = true;
                break;
            }
            match page.next_before {
                // A cursor that doesn't move is a walk still pending
                // behind this answer, not a page to ask for again.
                Some(next) if before.as_deref() != Some(next.as_str()) => before = Some(next),
                _ => {
                    truncated = true;
                    finished = true;
                    break;
                }
            }
        }
        if !finished {
            truncated = true;
        }
        self.openings.push((thread_id.to_owned(), all, truncated));
        Ok(true)
    }
}

/// A bounded, honest answer to "how many messages are in there?".
///
/// Discord publishes no message count for a guild text channel, so a promised total would be
/// either slow or invented. This walks backwards until the channel runs out or the cap stops it,
/// and says which happened.
#[derive(Clone, Debug)]
pub struct MessageCount {
    /// Channel that was counted.
    pub channel: ChannelInfo,
    /// How many messages were actually seen.
    pub counted: usize,
    /// Whether the cap stopped the walk, or a bound left replies nobody
    /// could class, making `counted` a LOWER BOUND rather than a total.
    /// Replies in a thread that stays unplaced aren't in `counted`, since
    /// infrastructure in it would make the floor a lie. Reply-only rows
    /// nobody could place never pose as a total that way, while a forum
    /// root already in hand without the summary that names it counts as
    /// placed, so that thread still can.
    pub at_least: bool,
    /// The ceiling that applied.
    pub cap: u32,
    /// Oldest message reached, so a caller can carry on from there if it wants to.
    ///
    /// A count since an instant on a provider that reads by time reads only that window
    /// ([`count_range`]), so this and [`MessageCount::newest_seen`] are then the oldest and newest
    /// messages inside it. Raw on every path (`#3468`), as a page's cursors are: either end may be
    /// a placeholder or a hidden system row, because it's where the walk got to rather than a
    /// message the count claimed, and moving it to a visible row would leave a stretch no walk
    /// could get past.
    pub oldest_seen: Option<MessageId>,
    /// Newest message the walk started from, raw as [`MessageCount::oldest_seen`] is.
    pub newest_seen: Option<MessageId>,
    /// Messages the walk passed that the owner's noise rules call read, and so did NOT count.
    /// `#196 auto-read-noise`.
    pub noise: usize,
    /// When the count was made from the message cache's copy (`#649 voice-agent-tools`): when the
    /// cache last listed the channel's newest end, RFC 3339; the count is exact up to then. `None`
    /// for a count read upstream.
    pub as_of: Option<String>,
}

/// Count the messages in a channel, up to a cap, optionally only since an instant. Read scope.
///
/// A message the owner's noise rules call read is not counted — "how many messages since this
/// morning" asked of a channel where a third are `Working…` placeholders should not answer with
/// the placeholders — and [`MessageCount::noise`] says how many were passed over. The cap bounds
/// what the walk can SEE, placeholders included, because it is a ceiling on requests: a channel of
/// nothing but placeholders must not be walked to its first message.
///
/// Hidden system traffic is the exception (`#3468`), on all three counting
/// paths. It isn't counted and it doesn't spend the cap, since a retain
/// after the walk would leave `at_least` standing for a channel the walk
/// actually exhausted and would send a span one weekly root over the cap
/// upstream for nothing. Placeholders go on spending it, because they're
/// messages this reader may see that the owner's rules happen to call read.
/// Requests stay bounded anyway: a native range count has its step bound,
/// the page walk now has one of its own, and the cache path gets that same
/// allowance of enlargements past hidden rows, so only a stretch of
/// infrastructure deep enough to spend them all still goes upstream. A
/// reply whose root the walk hasn't reached is placed from its thread's
/// opening before any of those bounds is judged ([`ThreadOpenings`]), or
/// the cap a hundred weekly replies spent would be the thing that stopped
/// the walk short of the ordinary rows below them. `include_system`
/// counts infrastructure where it stands, and shown rows spend the cap
/// like any others, so no opening can move that judgment. Transcripts
/// count as they always did.
///
/// # Errors
///
/// [`OpError::UnknownChannel`], [`OpError::InvalidRange`] for an unparseable `since`,
/// [`OpError::Chat`], or the store's own error where a configured store can't
/// answer the classification.
pub async fn count(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    since: Option<&str>,
    cap: Option<u32>,
    include_system: bool,
) -> Result<MessageCount, OpError> {
    count_within(state, caller, channel_id, since, None, cap, include_system).await
}

/// How many of `messages` a count counts, and how many of them are
/// placeholders it passed over, under `classification` (`#3468`).
///
/// Taken over everything a walk has seen so far each time, rather than added
/// up per batch, because a later batch can change what an earlier one was:
/// the root below a reply classes that reply, and an owner's reply surfaces
/// a thread the walk had already left out. The noise filter takes the taught
/// view as well, so a shown envelope is a message rather than a placeholder
/// and a placeholder in a thread this walk surfaced counts as one.
///
/// De-duplicated by id, as a recap's cap is. Neither walk's cursor is
/// the caller's to trust: a page or a range step that comes back with
/// rows already read would otherwise inflate the floor, and `at_least`
/// can't rescue a floor that's higher than the truth. The walks' own
/// step bounds still end a cursor that doesn't move, with `at_least`
/// saying the bound is what stopped it.
fn count_rows<'a>(
    messages: impl IntoIterator<Item = &'a Message>,
    classification: &crate::classification::Classification,
    noise_base: &crate::noise::NoiseFilter,
    include_system: bool,
    unplaced: &std::collections::HashSet<String>,
) -> (usize, usize) {
    let noise = noise_with(noise_base.clone(), classification);
    let mut counted = 0;
    let mut placeholders = 0;
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for message in messages {
        if !seen.insert(message.id.as_str()) {
            continue;
        }
        if !include_system && classification.is_system_message(message) {
            continue;
        }
        // A thread nobody could place isn't ordinary work by default:
        // leaving its replies out is what makes the count a floor.
        if message
            .thread
            .as_ref()
            .is_some_and(|thread| unplaced.contains(&thread.id))
        {
            continue;
        }
        if placeholder_under(message, classification, &noise) {
            placeholders += 1;
        } else {
            counted += 1;
        }
    }
    (counted, placeholders)
}

/// [`count`], optionally over the last `hours` on this server's clock instead of since an instant.
/// Read scope. `#190 voice-agent-tools`.
///
/// `caller` is the scope of whoever asked, as for [`messages`]. Every page the walk read is
/// offered once, together, when it ends; so is every range read of a count made of them
/// ([`crate::cache::observe::range_walk`]).
///
/// # Errors
///
/// As [`count`], plus [`OpError::InvalidHours`] for an unusable window and
/// [`OpError::HoursWithSpan`] when both `hours` and `since` are given.
pub async fn count_within(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    since: Option<&str>,
    hours: Option<u64>,
    cap: Option<u32>,
    include_system: bool,
) -> Result<MessageCount, OpError> {
    let channel = allowed(state, channel_id).await?;
    let since = match hours {
        None => instant(since)?,
        Some(_) if !blank(since) => return Err(OpError::HoursWithSpan),
        Some(hours) => Some(hours_before(hours, now_ms())?),
    };
    let cap = state.effective_count_cap(cap);
    let ceiling = usize::try_from(cap).unwrap_or(usize::MAX);

    let filter = crate::noise::filter_for(state, &channel.id).await;
    // One classification for the whole count, whichever path answers it
    // (`#3468`): a range count that declines hands the walk a view its own
    // steps already taught, and without a store a fresh one would forget a
    // title only those steps proved.
    let writes = Writes::for_caller(caller);
    let mut classification = classification_base(state, &channel.id, writes).await?;
    // `#649 voice-agent-tools`: a voice agent's count since an instant, from the message cache when
    // its coverage proves every message from that instant to the newest it holds, and the count
    // fits under the cap. Exact only up to the cache's newest listing, so it is said with an as-of
    // (`MessageCount::as_of`).
    if let (true, Some(from)) = (tool_read(), since) {
        // The cap, plus the row below the span that proves the copy reaches
        // past it, is only the first ask (`#3468`). Hidden rows in that
        // stretch spend none of the cap, so a span holding exactly the cap
        // beside one weekly root needs one more raw row than the span
        // itself, and asking the copy once sent that count to a provider
        // that may be refusing reads while the copy held the whole answer.
        // Each copy teaches the one classification, and the next ask grows
        // by the hidden rows the span has shown so far, which is the same
        // thing the other two paths do when their next step asks only for
        // the visible ceiling that remains.
        //
        // The bound is theirs too: the first ask, then [`MAX_COUNT_STEPS`]
        // enlargements, the allowance a range count gets for steps that
        // bring it nothing it can count and a page walk gets past the
        // batches its cap needs. No enlargement adds more than the cap plus
        // one to the ask, so the rows asked for are bounded besides the
        // asks themselves, and a channel that's infrastructure all the way down
        // falls through to the provider's own bounded walk rather than
        // being read to its first message here.
        let mut want = ceiling.saturating_add(1);
        for _ in 0..=MAX_COUNT_STEPS {
            // An empty set: Main's rows are raw either way, and this count
            // serves none of the copy's thread counts. It does read the
            // copy's doubt below, to decide whether the span is exact, and
            // the empty set makes that doubt raw too — a hidden weekly
            // snippet can floor a span coverage proves whole, which fails
            // conservative rather than open.
            let Some(copy) = cached_view(
                state,
                &channel.id,
                crate::threads::TimelineView::Main,
                want,
                &Excluded::default(),
            )
            .await
            else {
                break;
            };
            // Raw, and it has to be: whether the copy reaches past the span
            // is a fact about the stretch it holds, not about what this
            // reader may see in it (`#3468`). The ask is what grows past
            // hidden rows; the proof itself never moves to a visible row.
            let reaches = copy
                .messages
                .first()
                .and_then(message_ms)
                .is_some_and(|ms| ms < from);
            // The whole copy teaches the view on every ask, the row below
            // the span included where there is one: it's often the root that
            // classes a reply inside the span, and a copy that doesn't
            // reach yet still holds the titles that say which of its rows
            // were hidden ones to grow past. Surfacing rides along, so a
            // thread an owner's reply brings back stops being hidden here
            // rather than in some later read.
            teach_messages(
                state,
                &channel.id,
                &mut classification,
                &copy.messages,
                writes,
            )
            .await?;
            // The roots the copy holds below this ask, from the copy
            // alone (`#3468`): a tool read never waits on the provider,
            // so a reply whose root the copy doesn't hold at all isn't
            // this path's to answer, and the walk below opens it instead.
            let mut evidence = copy.messages.clone();
            let roots = observe_held_roots(
                state,
                &channel.id,
                &mut classification,
                &copy.messages,
                None,
                writes,
                false,
            )
            .await?;
            evidence.extend(roots);
            surface_owner_replies(state, &channel.id, &mut classification, &evidence, writes)
                .await?;
            let newest = copy.messages.last().and_then(message_ms);
            let in_span: Vec<Message> = copy
                .messages
                .iter()
                .filter(|m| message_ms(m).is_none_or(|ms| ms >= from))
                .cloned()
                .collect();
            let unplaced = if include_system {
                std::collections::HashSet::new()
            } else {
                ThreadOpenings::default()
                    .unplaced(&in_span, &evidence, &classification)
                    .into_iter()
                    .collect()
            };
            let (counted, noise) = count_rows(
                in_span.iter(),
                &classification,
                &filter,
                include_system,
                &std::collections::HashSet::new(),
            );
            // A copy at the channel's start holds the span whole where
            // `since` stands before its first message, exactly as one
            // reaching past the span does: nothing older exists to miss.
            if reaches || copy.reaches_start {
                if counted + noise <= ceiling && unplaced.is_empty() {
                    // Exact only when the coverage shows no stretch of the span missing and the
                    // copy itself claims no incompleteness, as activity judges its short copy;
                    // otherwise a lower bound, said as one.
                    let proven = copy.incomplete.is_none()
                        && match newest {
                            Some(newest) => {
                                cache_covers(state, &channel.id, from, newest.saturating_add(1))
                                    .await
                            }
                            None => false,
                        };
                    drop(refresh_behind(state, caller, &channel.id));
                    crate::cache_first::note(crate::cache_first::Source::CacheFirst);
                    return Ok(MessageCount {
                        counted,
                        at_least: !proven,
                        cap,
                        oldest_seen: in_span.first().map(|m| m.id.clone()),
                        newest_seen: in_span.last().map(|m| m.id.clone()),
                        noise,
                        as_of: copy.checked_ms.map(crate::clock::iso_from_ms),
                        channel,
                    });
                }
                break;
            }
            // Nothing older is worth asking for once the span is already
            // over the cap in rows this reader may see, placeholders
            // included — the provider's walk is what says `at_least` there,
            // and shown infrastructure reaches this on the first ask,
            // since it spends the cap where it stands. A copy short of
            // the ask isn't asked again either; it has no older stretch
            // this path may use.
            if counted + noise > ceiling || copy.messages.len() < want {
                break;
            }
            let hidden = in_span.len().saturating_sub(counted + noise);
            let next = ceiling.saturating_add(1).saturating_add(hidden);
            if next <= want {
                break;
            }
            want = next;
        }
    }
    // `#208 persistent-cache`. Begun before anything goes upstream: a count by range reads, and
    // the walk such a count falls back to, are one ask. An empty set, because the shadow compares
    // the copy against what upstream actually returned, and the gate is this count's to apply to
    // both sides or neither.
    let shadow = state.message_cache.shadow(
        &channel.id,
        Ask::Count {
            since_ms: since,
            cap: ceiling,
        },
        &Excluded::default(),
        || crate::recent::live_fed(state, &channel.id),
    );
    let fill = state.message_cache.begin_foreground(caller, &channel.id);
    let keep_walk = fill.is_some() || shadow.is_some();
    // One opening bound for the whole count, as the classification is
    // one (`#3468`). A range count may read several steps and open
    // threads before a later step declines, and a fresh bound for the
    // walk that takes over would spend those requests twice and place
    // threads the bound had already refused.
    let mut openings = ThreadOpenings::default();
    if let Some(from) = since {
        if state.chat.read_caps(&channel.id).range == crate::chat::Support::Native {
            if let Some(ranged) = count_range(
                state,
                caller,
                &channel,
                from,
                cap,
                &filter,
                keep_walk,
                &mut classification,
                &mut openings,
                writes,
                include_system,
            )
            .await?
            {
                if let Some(shadow) = shadow {
                    shadow.compare(Upstream::of(&ranged.read, ranged.count.at_least));
                }
                if let Some(fill) = fill {
                    fill.offer_range_walk(&ranged.read, ranged.exhausted);
                }
                return Ok(ranged.count);
            }
        }
    }

    let stride = crate::discord::http::DISCORD_MAX_LIMIT;
    // The walk needs a bound on requests now that hidden rows don't spend
    // the cap (`#3468`): a channel that's infrastructure all the way down
    // would otherwise be walked to its first message, which is the thing
    // the cap exists to prevent. The judgment here is the batches the cap
    // itself needs, plus the same allowance a native range count gets for
    // steps that bring it nothing it can count. That's generous beside any
    // real channel — a weekly thread is a root and a few envelopes, not
    // sixteen pages of them — and it still ends, with `at_least` saying the
    // bound is what stopped it rather than the channel running out.
    let max_batches = ceiling.div_ceil(usize::from(stride)) + MAX_COUNT_STEPS;
    let mut counted: usize = 0;
    let mut at_least = false;
    let mut oldest_seen: Option<MessageId> = None;
    let mut newest_seen: Option<MessageId> = None;
    let mut before: Option<MessageId> = None;
    let mut noise: usize = 0;
    // Everything the walk read, in range or not. The shadow and the fill want
    // the walk whole, and the recount wants it too: a root below the span
    // classes a reply inside it, and an owner's reply there surfaces the
    // thread, so neither can be thrown away with the batch that brought it.
    let mut walked: Vec<Message> = Vec::new();
    // The walk beside the openings that placed its replies (`#3468`).
    // The shadow and the fill still want `walked` alone, since that's
    // what this count's own pages read.
    let mut evidence: Vec<Message> = Vec::new();
    let mut unplaced = std::collections::HashSet::new();

    for batch_number in 0..max_batches {
        let batch = state
            .chat
            .fetch_page(&channel.id, stride, before.as_ref(), None)
            .await?;
        if batch.is_empty() {
            // Exhaustion is a judgment too, and the batch before this
            // one may have held nothing but replies.
            if !include_system {
                let in_span: Vec<Message> = walked
                    .iter()
                    .filter(|m| since.is_none_or(|from| message_ms(m).is_none_or(|ms| ms >= from)))
                    .cloned()
                    .collect();
                unplaced = openings
                    .place(
                        state,
                        caller,
                        &channel.id,
                        &in_span,
                        &mut evidence,
                        &mut classification,
                        writes,
                    )
                    .await?;
                (counted, noise) = count_rows(
                    in_span.iter(),
                    &classification,
                    &filter,
                    include_system,
                    &unplaced,
                );
            }
            break;
        }
        if newest_seen.is_none() {
            newest_seen = batch.last().map(|m| m.id.clone());
        }
        // Oldest first, so the front of the batch is the far end of the walk.
        let oldest = batch.first().expect("non-empty").clone();
        let exhausted = batch.len() < usize::from(stride);
        let in_batch = match since {
            None => batch.len(),
            Some(from) => batch
                .iter()
                .filter(|m| message_ms(m).is_none_or(|ms| ms >= from))
                .count(),
        };
        walked.extend_from_slice(&batch);
        evidence.extend_from_slice(&batch);
        teach_messages(state, &channel.id, &mut classification, &batch, writes).await?;
        // Surfacing over the whole walk as well, since a walk going backwards
        // meets an owner's reply before the root that classes its thread.
        surface_owner_replies(state, &channel.id, &mut classification, &evidence, writes).await?;
        let in_span: Vec<Message> = walked
            .iter()
            .filter(|m| since.is_none_or(|from| message_ms(m).is_none_or(|ms| ms >= from)))
            .cloned()
            .collect();
        // Unplaced replies still stand in this first count, since it's
        // only what says whether the batch could end the walk.
        (counted, noise) = count_rows(
            in_span.iter(),
            &classification,
            &filter,
            include_system,
            &std::collections::HashSet::new(),
        );
        oldest_seen = Some(oldest.id.clone());

        // Stop as soon as the walk has passed the `since` boundary: everything older is outside
        // the question, and continuing would spend requests to count nothing.
        let passed_since = since.is_some() && in_batch < batch.len();
        let bounded = batch_number + 1 >= max_batches;
        // Where this batch could end the walk, its replies get placed
        // from their openings first (`#3468`). Recounting over a later
        // batch only helps where a later batch arrives, and here the
        // cap, the boundary or exhaustion is what would keep it from
        // arriving. A batch that ends nothing needs no opening yet,
        // since the root below it may be in the next one.
        if !include_system && (passed_since || exhausted || counted + noise >= ceiling || bounded) {
            unplaced = openings
                .place(
                    state,
                    caller,
                    &channel.id,
                    &in_span,
                    &mut evidence,
                    &mut classification,
                    writes,
                )
                .await?;
            (counted, noise) = count_rows(
                in_span.iter(),
                &classification,
                &filter,
                include_system,
                &unplaced,
            );
        }
        if passed_since || exhausted {
            break;
        }
        if counted + noise >= ceiling || bounded {
            at_least = true;
            break;
        }
        before = Some(oldest.id);
    }
    // Replies a bound left unplaced aren't counted above, so what
    // stands is a floor even where the channel ran out.
    at_least |= !unplaced.is_empty();
    if let Some(shadow) = shadow {
        shadow.compare(Upstream::of(&walked, at_least));
    }
    if let Some(fill) = fill {
        fill.offer_walk(&walked);
    }

    Ok(MessageCount {
        channel,
        counted,
        at_least,
        cap,
        oldest_seen,
        newest_seen,
        noise,
        as_of: None,
    })
}

/// Most range reads one [`count_range`] makes before it answers with a lower
/// bound, and the allowance the other two counting paths take from it
/// (`#3468`): batches past the ones a page walk's cap needs, and
/// enlargements of a cache ask past hidden rows.
const MAX_COUNT_STEPS: usize = 16;

/// [`count_within`] since an instant, on a provider that reads by time itself
/// ([`crate::chat::ReadCaps::range`]). remote-ops-audit W10 `#287 bulk-reads`.
///
/// The window from `since_ms` to now is read newest first, one range read after another, until
/// the provider PROVES the window has nothing more ([`crate::chat::RangeRead::exhausted`]) or the
/// cap stops it. Nothing older than `since_ms` is ever read, so a count since this morning costs
/// what this morning holds rather than a walk back past it. `newest_seen` and `oldest_seen` are
/// the newest and oldest messages read inside the window, raw. The count is exact only on that proof:
/// a provider that stops without one leaves `at_least` set, as the cap does.
///
/// Each step teaches the caller's one classification and the count is taken
/// again over everything read so far (`#3468`), so the next step asks for
/// the visible ceiling that remains. A step that could end the count
/// places its replies from their openings first, as the page walk does,
/// since nothing older than `since_ms` will ever arrive to class them.
/// Hidden rows can still spend
/// [`MAX_COUNT_STEPS`] — that bound is on requests, and it's the one thing
/// keeping a window of pure infrastructure from costing without limit — so
/// a count they crowded out stays a lower bound rather than claiming a
/// total it never reached.
///
/// `None` when a step answered from a copy the provider could not bring up to date
/// ([`crate::chat::RangeRead::as_of`]): such a count could miss what was said since, so the caller
/// counts the way it always did instead. `None` too when a step was not the provider's own range
/// read after all ([`crate::chat::RangeRead::emulated`], a bridge that could not serve one): it
/// proves nothing, and the caller counts the way it always did.
///
/// With `keep`, every message the reads returned is kept with the count ([`Ranged::read`]).
#[allow(clippy::too_many_arguments)]
async fn count_range(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelInfo,
    since_ms: i64,
    cap: u32,
    filter: &crate::noise::NoiseFilter,
    keep: bool,
    classification: &mut crate::classification::Classification,
    openings: &mut ThreadOpenings,
    writes: Writes,
    include_system: bool,
) -> Result<Option<Ranged>, OpError> {
    let ceiling = usize::try_from(cap).unwrap_or(usize::MAX);
    let range = crate::chat::TimeRange {
        since_ms,
        until_ms: None,
    };
    let (mut counted, mut noise) = (0_usize, 0_usize);
    let (mut newest_seen, mut oldest_seen): (Option<MessageId>, Option<MessageId>) = (None, None);
    let mut cursor: Option<String> = None;
    let mut at_least = true;
    let mut exhausted = false;
    let mut seen: Vec<Message> = Vec::new();
    let mut evidence: Vec<Message> = Vec::new();
    let mut unplaced = std::collections::HashSet::new();
    for step in 0..MAX_COUNT_STEPS {
        let want = u16::try_from(ceiling.saturating_sub(counted + noise))
            .unwrap_or(u16::MAX)
            .max(1);
        let read = state
            .chat
            .fetch_range(
                &channel.id,
                &crate::chat::ReadScope::Main,
                range,
                crate::chat::RangeOrder::NewestFirst,
                want,
                cursor.as_deref(),
            )
            .await?;
        if read.as_of.is_some() || read.emulated {
            // Not taught: the walk that takes over reads this stretch again
            // for itself, and a copy the provider couldn't bring up to date
            // shouldn't class anything on its way out.
            return Ok(None);
        }
        seen.extend_from_slice(&read.messages);
        evidence.extend_from_slice(&read.messages);
        if newest_seen.is_none() {
            newest_seen = read.messages.last().map(|m| m.id.clone());
        }
        if let Some(oldest) = read.messages.first() {
            oldest_seen = Some(oldest.id.clone());
        }
        teach_messages(state, &channel.id, classification, &read.messages, writes).await?;
        surface_owner_replies(state, &channel.id, classification, &evidence, writes).await?;
        (counted, noise) = count_rows(
            seen.iter(),
            classification,
            filter,
            include_system,
            &std::collections::HashSet::new(),
        );
        if !include_system
            && (read.exhausted
                || read.next.is_none()
                || counted + noise >= ceiling
                || step + 1 >= MAX_COUNT_STEPS)
        {
            unplaced = openings
                .place(
                    state,
                    caller,
                    &channel.id,
                    &seen,
                    &mut evidence,
                    classification,
                    writes,
                )
                .await?;
            (counted, noise) = count_rows(
                seen.iter(),
                classification,
                filter,
                include_system,
                &unplaced,
            );
        }
        if read.exhausted {
            at_least = false;
            exhausted = true;
            break;
        }
        if counted + noise >= ceiling {
            break;
        }
        match read.next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    at_least |= !unplaced.is_empty();
    Ok(Some(Ranged {
        count: MessageCount {
            channel: channel.clone(),
            counted,
            at_least,
            cap,
            oldest_seen,
            newest_seen,
            noise,
            as_of: None,
        },
        read: if keep { seen } else { Vec::new() },
        exhausted,
    }))
}

/// What a [`count_range`] counted, and what it read to count it.
struct Ranged {
    /// The count.
    count: MessageCount,
    /// Every message its range reads returned, the newest read's first, when it was asked to keep
    /// them: what the message cache is shown (`#208 persistent-cache`).
    read: Vec<Message>,
    /// Whether the provider proved its last read reached the count's `since`
    /// ([`crate::chat::RangeRead::exhausted`]).
    exhausted: bool,
}

/// Semantic random access: describe a message, get that message. Read scope.
///
/// Returns the resolution and how many messages were searched, so a caller can honestly say "I
/// only looked at the last twenty". `caller` is the scope of whoever asked, as for [`messages`].
///
/// The window is a fixed recent scan (`#3468`), so hidden system traffic
/// spends part of it; the gate stands after the read and before the
/// placeholder drop and the ranking all the same, which is what keeps a
/// definition envelope from being the best match, an alternative, or part
/// of the searched count. `include_system` makes it an ordinary candidate
/// again, marked on the message it returns. Transcripts stay searchable on
/// the terms they already were.
///
/// # Errors
///
/// [`OpError::EmptyQuery`] for a blank query, plus the errors of [`messages`]
/// and the store's own where a configured store can't answer the
/// classification.
pub async fn resolve(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    query: &str,
    limit: Option<u16>,
    max_alternatives: Option<u16>,
    include_system: bool,
) -> Result<(ChannelInfo, Resolution, usize), OpError> {
    let (info, resolution, searched, _) = resolve_classed(
        state,
        caller,
        channel_id,
        query,
        limit,
        max_alternatives,
        include_system,
    )
    .await?;
    Ok((info, resolution, searched))
}

/// [`resolve`] with the classification that served its window (`#3468`).
///
/// A caller labelling the hits' read state asks this one, since the
/// result subset can't re-derive what the window proved: under the test
/// credential nothing was recorded, so a fresh view over an envelope
/// alone would honour a mark that predates the surfacing beside it.
///
/// # Errors
///
/// As [`resolve`].
#[allow(clippy::too_many_arguments)]
pub async fn resolve_classed(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    query: &str,
    limit: Option<u16>,
    max_alternatives: Option<u16>,
    include_system: bool,
) -> Result<
    (
        ChannelInfo,
        Resolution,
        usize,
        crate::classification::Classification,
    ),
    OpError,
> {
    let info = allowed(state, channel_id).await?;
    if query.trim().is_empty() {
        return Err(OpError::EmptyQuery);
    }
    let limit = state.effective_limit(limit);
    // `#649 voice-agent-tools`: a voice agent's search is made over the message cache's copy at once,
    // with the recent read behind it.
    let cached = if tool_read() {
        cached_window(state, &info.id, limit, &Excluded::default())
            .await
            .filter(|copy| !copy.messages.is_empty())
    } else {
        None
    };
    // This path does NOT go through `messages` above — it fetches directly — so it needs its own
    // stamping call. `run_find` renders a timestamp for the best match and every alternative, and
    // without this those lines would be the only ones still speaking raw UTC.
    let fill = if cached.is_some() {
        None
    } else {
        state.message_cache.begin_foreground(caller, &info.id)
    };
    let mut messages = match (cached, fill) {
        (Some(copy), _) => {
            drop(refresh_behind(state, caller, &info.id));
            crate::cache_first::note(crate::cache_first::Source::CacheFirst);
            copy.messages
        }
        // `#208 persistent-cache`. Read dated when the cache is offered what it saw: a provider
        // answering from a copy it keeps says how old that copy is, and what it holds is offered
        // as of then, so an edit or a deletion pushed since is never undone by it.
        (None, Some(fill)) => {
            let read = state.chat.fetch_recent_dated(&info.id, limit).await?;
            fill.offer_recent_dated(&read);
            read.messages
        }
        (None, None) => state.chat.fetch_recent(&info.id, limit).await?,
    };
    stamp(state, &mut messages);
    // Classed here rather than judged for noise from the store alone
    // (`#3468`): `classify_messages` marks noise from the taught view, so a
    // title-only envelope isn't dropped as a placeholder by accident and a
    // placeholder in a thread this read surfaced doesn't stay a candidate.
    let classification =
        classify_messages(state, &info.id, &mut messages, Writes::for_caller(caller)).await?;
    let excluded = classification.excluded_system(include_system);
    messages.retain(|message| !excluded.excludes_message(message));
    // `#196 auto-read-noise`. A placeholder is never the message somebody is describing, and one
    // that happened to share a word with the description would be a confident wrong answer. A
    // bridge warning plainly can be the message described (`#3401`), so it stays searchable.
    messages.retain(|message| !message.placeholder());
    let max_alternatives = usize::from(max_alternatives.unwrap_or(3)).min(10);
    let resolution = retrieval::resolve(state.ranker.as_ref(), &messages, query, max_alternatives);
    let searched = messages.len();
    Ok((info, resolution, searched, classification))
}

/// Propose a post for confirmation, and post nothing. **Write scope.** `#34
/// voice-chat-write-confirm`: what MCP's `post_reply` does.
///
/// The same fences [`reply`] applies — allowlisted, writable, not empty — are applied NOW, so a
/// proposal the owner is asked to confirm is one that could actually be sent. Whatever proposal
/// was pending is superseded, and says so in the log.
///
/// `prefix` is the start of `text` this server put there — the owner's tag for what the voice
/// agent posts (`#303 voice-post-prefix`, [`crate::post_prefix::apply`]) — or empty. It is recorded
/// on the proposal, so the page can tell the owner's tag from the agent's words.
///
/// # Errors
///
/// [`OpError::UnknownChannel`], [`OpError::ChannelNotWritable`], or [`OpError::Chat`] for an empty
/// message. Nothing is recorded when any of them applies.
pub async fn propose_reply(
    state: &AppState,
    channel_id: &str,
    text: &str,
    prefix: &str,
    reply_to: Option<&str>,
) -> Result<(ChannelInfo, crate::post_gate::Proposal), OpError> {
    let info = allowed(state, channel_id).await?;
    if !info.writable {
        return Err(OpError::ChannelNotWritable);
    }
    if text.trim().is_empty() {
        return Err(OpError::Chat(ChatError::Refused(
            "message content is empty".to_owned(),
        )));
    }
    let (proposal, displaced) = state.post_gate.propose_tagged(
        crate::post_gate::Binding {
            channel_id: info.id.as_str().to_owned(),
            text: text.to_owned(),
            reply_to: reply_to.map(str::to_owned),
        },
        prefix.to_owned(),
    );
    if let Some(crate::post_gate::Displaced { proposal: old, why }) = displaced {
        log_gate_step(
            if why == crate::post_gate::Refusal::Expired {
                "expired"
            } else {
                "superseded"
            },
            &old,
            None,
            None,
        );
    }
    log_gate_step("proposed", &proposal, None, None);
    Ok((info, proposal))
}

/// What a proposing caller is told: MCP's `post_reply` answer, and the `result` of
/// `POST /api/v1/post-proposals`, so a consumer that maps the tool onto the REST route hands its
/// model the same words.
///
/// It says NOT SENT YET first, gives the exact text to read back, and says the confirmation is not
/// the caller's to give. The handle is deliberately absent: a model has no route that could spend
/// it, and there is no reason to put a capability where it can be repeated.
///
/// `#579 voice-send-confirm-timing`: it says plainly that the draft is WAITING on the card, that
/// nothing failed or timed out, and that the voice page reports a lapse. The owner heard "it wasn't
/// sent, the confirmation timed out" while the card he could still tap was on his screen; the
/// voice page's own word on his request was the cause, and this leaves the bare "NOT SENT" and
/// "lapses in 120 seconds" no reading of their own that says the same.
#[must_use]
pub fn proposal_notice(info: &ChannelInfo, proposal: &crate::post_gate::Proposal) -> String {
    let seconds = proposal.expires_in_ms(tokio::time::Instant::now()) / 1000;
    let target = match &proposal.binding.reply_to {
        Some(message) => format!(" as a reply to message {message}"),
        None => String::new(),
    };
    format!(
        "NOT SENT YET. Proposal {serial} is on the confirmation card on the voice page, waiting for \
         the speaker; nothing has failed or timed out.\n\
         Channel: {channel} (id {id}){target}\n\
         Exact text: {text}\n\
         Read-back: {read_back}\n\
         Say that read-back to the speaker word for word, adding nothing before or after it, then \
         wait for the speaker: they confirm it by saying yes or by tapping Send on the card. If \
         they say yes, say only \"One moment.\" The voice page sends it on a yes or a tap on Send, \
         withdraws it on a no or a tap on Don't send, and reports what happened in a message that \
         starts with \"Voice page:\"; do not say it was sent, or that it was not, before that, and \
         never say it failed or timed out. You cannot send it yourself, and nothing you say or call \
         confirms it. Do not call post_reply again to confirm; calling it again replaces this \
         proposal with a new one. If the speaker wants different words, call post_reply with the \
         new text. The card waits {seconds} seconds; if nobody confirms it by then, it lapses, and \
         the voice page tells you so while the call is open.",
        serial = proposal.serial,
        channel = info.display_name(),
        id = info.id,
        text = proposal.binding.text,
        read_back = read_back(info.display_name(), &proposal.binding.text),
    )
}

/// The one sentence a voice agent reads a proposal back with: `To {channel}: {text}. Send it?`.
///
/// `#264 voice-send-approval`. The voice page takes a spoken yes only after exactly this, word for
/// word (its `isExactReadBack`), so the owner has heard what would be posted and where and nothing
/// else. Handing the model the finished sentence is what makes that easy to get right.
#[must_use]
pub fn read_back(channel: &str, text: &str) -> String {
    let text = text.trim();
    let stop = if text.ends_with(['.', '!', '?']) {
        ""
    } else {
        "."
    };
    format!("To {channel}: {text}{stop} Send it?")
}

/// Who confirmed a proposal, as a commit names it. Recorded, not trusted: both are write-scope
/// application callers, and this says which path the owner's confirmation took.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ConfirmedBy {
    /// The owner tapped Send on the voice page.
    Ui,
    /// A separate, final user turn was taken as the speaker's yes — by the voice page's own
    /// judge (`#264 voice-send-approval`), or by a bridge keeping the same rules. Only meaningful
    /// after a read-back that finished normally: a yes following a barge-in, or reaching a model
    /// session that never saw the proposal, is not agreement to text the speaker heard. That rule
    /// is the confirming client's to keep; this server cannot observe it.
    SpeakerTurn,
}

impl ConfirmedBy {
    /// The word a log line carries.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ui => "ui",
            Self::SpeakerTurn => "speaker_turn",
        }
    }
}

/// Why a commit posted nothing, or posted only part.
#[derive(Debug)]
pub enum CommitError {
    /// The gate refused the handle; nothing was sent.
    Refused(crate::post_gate::Refusal),
    /// The gate accepted it and the post itself then failed. The handle is spent either way: a
    /// failure after acceptance may have delivered part, and a retry must be a new proposal.
    Post {
        /// What failed. Boxed, because it is far wider than a refusal.
        error: Box<OpError>,
        /// The proposal's number.
        serial: u64,
        /// The send memory's number for it, when anything may have been posted. `#270
        /// voice-transcript-markers`.
        send_seq: Option<u64>,
    },
}

impl ConfirmedBy {
    /// How the send memory says the owner approved it. `#270 voice-transcript-markers`.
    #[must_use]
    pub fn how(self) -> crate::store::SendHow {
        match self {
            Self::Ui => crate::store::SendHow::Tap,
            Self::SpeakerTurn => crate::store::SendHow::Voice,
        }
    }
}

/// A confirmed proposal, posted.
#[derive(Debug)]
pub struct Committed {
    /// The proposal's number.
    pub serial: u64,
    /// The send memory's number for it, under which the voice page records it. `None` only when
    /// the memory was emptied while it was on its way.
    pub send_seq: Option<u64>,
    /// The first part as the chat service accepted it.
    pub posted: Message,
    /// Every part, in order.
    pub parts: Vec<Message>,
}

/// Spend a proposal and post it, once. **Write scope**, and reachable only from the application
/// route — never from a tool.
///
/// The send goes into the post gate's send memory as the handle is spent, and is filed there with
/// what it posted when it settles (`#270 voice-transcript-markers`), so the voice page can draw it
/// even when this call's answer never reaches it.
///
/// # Errors
///
/// [`CommitError::Refused`] when the handle is unknown, expired, spent, superseded, or restated
/// differently; [`CommitError::Post`] when the post that followed failed.
pub async fn commit_proposal(
    state: &AppState,
    handle: &str,
    restated: &crate::post_gate::Binding,
    confirmed_by: ConfirmedBy,
) -> Result<Committed, CommitError> {
    let channel_name = crate::send_approval::channel_name(state, &restated.channel_id).await;
    let (proposal, ticket) =
        match state
            .post_gate
            .take(handle, restated, confirmed_by.how(), channel_name)
        {
            Ok(taken) => taken,
            Err((why, proposal)) => {
                match proposal {
                    Some(proposal) => {
                        log_gate_step("refused", &proposal, Some(why.code()), Some(confirmed_by));
                    }
                    None => crate::access::post_gate(
                        "refused",
                        None,
                        Some(restated.channel_id.as_str()),
                        Some(restated.text.chars().count()),
                        Some(why.code()),
                        Some(confirmed_by.as_str()),
                    ),
                }
                return Err(CommitError::Refused(why));
            }
        };
    let binding = &proposal.binding;
    let (result, send_seq) =
        reply_settled(state, binding, crate::post_gate::AnyTicket::Commit(ticket)).await;
    match result {
        Ok((channel, posted, parts)) => {
            log_gate_step("committed", &proposal, None, Some(confirmed_by));
            // `#300 reply-marks-read`. Posted whole, so what it answers is read, as the Reply
            // button's send marks it. Not on a partial post or a failure, below.
            if let Some(target) = binding.reply_to.as_deref() {
                crate::reply_read::after_voice_send(state, &channel, target, &posted).await;
            }
            Ok(Committed {
                serial: proposal.serial,
                send_seq,
                posted,
                parts,
            })
        }
        Err(error) => {
            log_gate_step("failed", &proposal, Some(error.code()), Some(confirmed_by));
            Err(CommitError::Post {
                error: Box::new(error),
                serial: proposal.serial,
                send_seq,
            })
        }
    }
}

// --- `#270 voice-transcript-markers`: recording what the voice page did --------------------------

/// The largest number a page may put in a marker or an answer tag. Far above any real count of
/// words, lines or proposals in one process, and small enough that a forged value is refused
/// rather than stored.
pub const MAX_RECORD_NUMBER: u64 = 1_000_000;

/// Why a transcript row was not recorded.
#[derive(Debug)]
pub enum RecordError {
    /// The request is not a row this server records: a field on the wrong speaker, text on a
    /// record row, a marker of an unknown kind or with an unknown field, a number out of range.
    Bad(String),
    /// The send memory does not hold that send: this server restarted, or it settled too long ago.
    SendUnknown,
    /// That send is already in a transcript.
    SendRecorded,
    /// The store refused or failed.
    Store(crate::store::StoreError),
}

impl RecordError {
    /// Stable machine-readable code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Bad(_) => "bad_record",
            Self::SendUnknown => "send_unknown",
            Self::SendRecorded => "send_recorded",
            Self::Store(inner) => inner.code(),
        }
    }
}

impl From<crate::store::StoreError> for RecordError {
    fn from(value: crate::store::StoreError) -> Self {
        Self::Store(value)
    }
}

/// One row the voice page asks to have recorded: the plain append's speaker and text, and what
/// `#270 voice-transcript-markers` adds to it.
#[derive(Debug, Default)]
pub struct RecordAsk {
    /// The send memory's number for a `sent` row. Required there and refused anywhere else.
    pub send: Option<u64>,
    /// On a `you` row only: the proposal this spoken answer sent.
    pub answer: Option<u64>,
    /// On a `marker` row only: the marker, as the page sent it, checked field by field.
    pub marker: Option<serde_json::Value>,
}

/// Record one row in `conversation`. **Write scope.** `#270 voice-transcript-markers`.
///
/// An ordinary turn — `you`, `agent` or `note` with words — is stored as the plain append always
/// stored it, and a `you` row may carry the `answer` tag. A `sent` row is built entirely from the
/// post gate's send memory, never from the page: its text must be empty, and the server files its
/// own copy of what went, once. A `marker` row carries only the marker, checked against the fields
/// this server knows; its text must be empty too.
///
/// # Errors
///
/// [`RecordError::Bad`] for a request that is not such a row, [`RecordError::SendUnknown`] and
/// [`RecordError::SendRecorded`] for a claim the memory cannot honour, and the store's own refusal.
pub async fn record_turn(
    state: &AppState,
    conversation: &crate::store::ConversationId,
    speaker: crate::store::Speaker,
    text: String,
    ask: RecordAsk,
) -> Result<crate::store::Turn, RecordError> {
    use crate::store::{Speaker, Turn, TurnDetail};
    let bad = |why: &str| Err(RecordError::Bad(why.to_owned()));
    let only = |send: bool, answer: bool, marker: bool| {
        (send || ask.send.is_none())
            && (answer || ask.answer.is_none())
            && (marker || ask.marker.is_none())
    };
    match speaker {
        Speaker::You | Speaker::Agent | Speaker::Note => {
            if !only(false, speaker == Speaker::You, false) {
                return bad(
                    "an ordinary turn takes no send or marker, and only a `you` turn an answer",
                );
            }
            let detail = match ask.answer {
                Some(serial) if serial > MAX_RECORD_NUMBER => {
                    return bad("an answer names a proposal this server could have made");
                }
                Some(serial) => Some(TurnDetail::Answer { serial }),
                None => None,
            };
            let mut turn = Turn::record(speaker, text, detail);
            turn.at_ms = state.store.append_turn(conversation, &turn).await?;
            if let Some(TurnDetail::Answer { serial }) = &turn.detail {
                crate::access::transcript_record("answer", Some(*serial), None, None, None);
            }
            Ok(turn)
        }
        Speaker::Sent => {
            if !only(true, false, false) || !text.is_empty() {
                return bad(
                    "a sent row names its send and nothing else; this server writes its text",
                );
            }
            let Some(send_seq) = ask.send else {
                return bad("a sent row names the send it records");
            };
            let send = state
                .post_gate
                .claim_send(send_seq, conversation.as_str())
                .map_err(|refusal| match refusal {
                    crate::post_gate::ClaimRefusal::Unknown => RecordError::SendUnknown,
                    crate::post_gate::ClaimRefusal::Recorded => RecordError::SendRecorded,
                })?;
            let serial = send.record.serial;
            let how = send.record.how;
            let mut turn = Turn::record(
                Speaker::Sent,
                send.text,
                Some(TurnDetail::Sent(Box::new(send.record))),
            );
            // Filed, perhaps, in the conversation the draft was shown in rather than the newest:
            // the store says what time it was filed under (`crate::store::filed_at`).
            match state.store.append_turn(conversation, &turn).await {
                Ok(at_ms) => turn.at_ms = at_ms,
                Err(error) => {
                    // Not in the transcript, so not claimed: a later claim, here or elsewhere, may.
                    state.post_gate.unclaim_send(send_seq);
                    return Err(error.into());
                }
            }
            crate::access::transcript_record("sent", Some(serial), Some(how.as_str()), None, None);
            Ok(turn)
        }
        Speaker::Marker => {
            if !only(false, false, true) || !text.is_empty() {
                return bad("a marker row carries its marker and nothing else");
            }
            let Some(marker) = ask.marker.as_ref() else {
                return bad("a marker row carries a marker");
            };
            let detail = parse_marker(marker).map_err(RecordError::Bad)?;
            let mut turn = Turn::record(Speaker::Marker, String::new(), Some(detail));
            turn.at_ms = state.store.append_turn(conversation, &turn).await?;
            match &turn.detail {
                Some(TurnDetail::ConversationStart(start)) => crate::access::transcript_record(
                    "conversation_start",
                    None,
                    None,
                    Some(start.recap.as_str()),
                    None,
                ),
                Some(TurnDetail::NotSent { why, serial }) => crate::access::transcript_record(
                    "not_sent",
                    Some(*serial),
                    None,
                    None,
                    Some(why.as_str()),
                ),
                _ => {}
            }
            Ok(turn)
        }
    }
}

/// A marker as a page sent it, checked field by field: the kinds and fields this server knows and
/// no others, and every number at most [`MAX_RECORD_NUMBER`].
fn parse_marker(value: &serde_json::Value) -> Result<crate::store::TurnDetail, String> {
    fn only_keys(
        object: &serde_json::Map<String, serde_json::Value>,
        known: &[&str],
    ) -> Result<(), String> {
        match object.keys().find(|key| !known.contains(&key.as_str())) {
            Some(key) => Err(format!("a marker has no field {key:?}")),
            None => Ok(()),
        }
    }
    fn numbers_within(object: &serde_json::Map<String, serde_json::Value>) -> Result<(), String> {
        let too_big = object
            .values()
            .any(|value| value.as_u64().is_some_and(|n| n > MAX_RECORD_NUMBER));
        if too_big {
            return Err(format!(
                "a marker's numbers are at most {MAX_RECORD_NUMBER}"
            ));
        }
        Ok(())
    }
    let object = value
        .as_object()
        .ok_or_else(|| "a marker is an object".to_owned())?;
    match object.get("kind").and_then(serde_json::Value::as_str) {
        Some("conversation_start") => {
            only_keys(object, &["kind", "recap", "previous_end"])?;
            let recap = object
                .get("recap")
                .and_then(serde_json::Value::as_object)
                .ok_or_else(|| "a conversation start says what recap was sent".to_owned())?;
            match recap.get("state").and_then(serde_json::Value::as_str) {
                Some("sent") => {
                    only_keys(recap, &["state", "words", "lines", "dropped", "transport"])?;
                }
                Some("none") => only_keys(recap, &["state", "why", "dropped"])?,
                _ => return Err("a recap's state is \"sent\" or \"none\"".to_owned()),
            }
            numbers_within(recap)?;
        }
        Some("not_sent") => {
            only_keys(object, &["kind", "why", "serial"])?;
            numbers_within(object)?;
        }
        _ => return Err("a marker is a conversation_start or a not_sent".to_owned()),
    }
    serde_json::from_value(value.clone())
        .map_err(|error| format!("not a marker this server knows: {error}"))
}

/// Withdraw a proposal without posting it. **Write scope.**
///
/// # Errors
///
/// The [`crate::post_gate::Refusal`] saying why there was nothing to cancel.
pub fn cancel_proposal(state: &AppState, handle: &str) -> Result<(), crate::post_gate::Refusal> {
    match state.post_gate.cancel(handle) {
        Ok(proposal) => {
            log_gate_step("cancelled", &proposal, None, None);
            Ok(())
        }
        Err(why) => {
            crate::access::post_gate("refused", None, None, None, Some(why.code()), None);
            Err(why)
        }
    }
}

fn log_gate_step(
    event: &str,
    proposal: &crate::post_gate::Proposal,
    reason: Option<&str>,
    confirmed_by: Option<ConfirmedBy>,
) {
    crate::access::post_gate(
        event,
        Some(proposal.serial),
        Some(proposal.binding.channel_id.as_str()),
        Some(proposal.binding.text.chars().count()),
        reason,
        confirmed_by.map(ConfirmedBy::as_str),
    );
}

/// Who a post is for (`#3453 vibe-talk-system-messages`).
///
/// A page reply goes out as the bot account, so no inbound test can recognise the owner in it and
/// the post itself has to know. Every call site says which it is rather than taking a default,
/// because the one that would get a default wrong is glossary calibration's question, which this
/// server asks on its own account and which would otherwise count as the owner joining a thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostOrigin {
    /// The owner, through the reply route.
    Owner,
    /// A voice send a person asked for, a confirmed proposal included: the owner tapped Send on
    /// it, and what matters here is that a person asked.
    Voice,
    /// This server's own infrastructure. It surfaces nothing and starts with no read state.
    System,
}

/// Post a message as the bot. **Write scope**, and the only operation that speaks in the owner's
/// name.
///
/// Two fences, in this order: the channel must be in the allowlist at all, and it must
/// additionally be marked writable. A channel that is merely configured is not postable.
///
/// # Errors
///
/// [`OpError::UnknownChannel`], [`OpError::ChannelNotWritable`], or [`OpError::Chat`] — which
/// also covers the emptiness refusal made before any request is sent.
pub async fn reply(
    state: &AppState,
    channel_id: &str,
    text: &str,
    reply_to: Option<&str>,
) -> Result<(ChannelInfo, Message, Vec<Message>), OpError> {
    reply_scoped(
        state,
        channel_id,
        text,
        reply_to,
        None,
        false,
        false,
        None,
        None,
        PostOrigin::Owner,
    )
    .await
}

/// The most characters one raw post may carry (`#1136 raw-message-bridge`): a raw text is
/// typed into a terminal whole, so it is bounded like a paste, and the chat bridge refuses a
/// longer one the same way.
pub const RAW_POST_MAX_CHARS: usize = 4_000;

/// What a raw post's text gains as its last line, so the channel shows the raw mark beside the
/// words as typed and the bridge can take exactly this one line back off (`#1136
/// raw-message-bridge`).
pub const RAW_MARKER_SUFFIX: &str = "\n[raw]";

/// Post to the channel or to one of its threads, preserving write policy and partial progress.
///
/// A post longer than the channel's provider accepts in one message
/// ([`ChatClient::post_limit`]) is cut into parts that each fit, and one that fits goes whole.
/// `#263 post-split-per-provider`: the parts of a post to the conversation itself go where the
/// provider continues a long message ([`ChatClient::continuation_thread`]) — the first in the
/// conversation and the rest in the thread under it, for Google Chat and Slack — and one after
/// another in the conversation for Discord. A post to a thread stays in that thread, every part.
/// `open_thread_title` opens a thread under that title in a thread-only channel instead
/// (`#2858`): the first part is its first message and the rest continue inside it, under the
/// same key discipline, so a retry opens one thread. After a 207 that names the thread, the
/// remainder is sent to that thread with no title.
///
/// `idempotency_key` names this post across attempts — `#195 send-resilience`. A caller that
/// lost an answer sends the same text again under the same key, and every part goes upstream
/// under the same per-part key it had the first time ([`part_key`]); a provider for which
/// [`ChatClient::supports_idempotent_posts`] holds then posts it at most once. After a 207 the
/// same holds for the unsent text, sent to the thread the 207 names, only where the 207 says
/// `resumable`; see [`unsent_remainder`].
///
/// [`ChatClient::supports_idempotent_posts`]: crate::chat::ChatClient::supports_idempotent_posts
/// [`ChatClient::post_limit`]: crate::chat::ChatClient::post_limit
/// [`ChatClient::continuation_thread`]: crate::chat::ChatClient::continuation_thread
#[allow(clippy::too_many_arguments)]
pub async fn reply_scoped(
    state: &AppState,
    channel_id: &str,
    text: &str,
    reply_to: Option<&str>,
    thread_id: Option<&str>,
    post_to_main: bool,
    raw: bool,
    open_thread_title: Option<&str>,
    idempotency_key: Option<&str>,
    origin: PostOrigin,
) -> Result<(ChannelInfo, Message, Vec<Message>), OpError> {
    let post = Post {
        channel_id,
        text,
        reply_to,
        thread_id,
        post_to_main,
        raw,
        open_thread_title,
        idempotency_key,
        origin,
    };
    post_settled(state, post, None).await.0
}

/// Two-phase send, phase one. `#621 send-double-check`: validate, claim the
/// op key durably in [`crate::post_keys`], then post upstream in a detached
/// task and answer at once. Phase two is read via [`post_outcome`].
#[allow(clippy::too_many_arguments)]
pub async fn reply_accepted(
    state: &AppState,
    channel_id: &str,
    text: &str,
    reply_to: Option<&str>,
    thread_id: Option<&str>,
    post_to_main: bool,
    raw: bool,
    open_thread_title: Option<&str>,
    idempotency_key: &str,
    origin: PostOrigin,
) -> Result<(u64, usize), OpError> {
    let started = std::time::Instant::now();
    let post = Post {
        channel_id,
        text,
        reply_to,
        thread_id,
        post_to_main,
        raw,
        open_thread_title,
        idempotency_key: Some(idempotency_key),
        origin,
    };
    let (destination, origin) = (post.destination(), post.origin);
    let (posting, turn) = match ready_to_post(state, post).await {
        Ok(Ready::Post(posting, turn)) => (*posting, turn),
        Ok(Ready::Known(info, outcome)) => {
            surface_remembered(state, &info.id, origin, &destination, &outcome).await;
            let server_ms = started.elapsed().as_millis() as u64;
            state.post_keys.note_accepted(idempotency_key, server_ms);
            let parts = match outcome.as_ref() {
                crate::post_keys::Outcome::Posted { parts, .. } => parts.len(),
                crate::post_keys::Outcome::Partial(partial) => partial.posted,
            };
            return Ok((server_ms, parts));
        }
        Err(refused) => return Err(refused),
    };
    let parts = posting.parts.len();
    let server_ms = started.elapsed().as_millis() as u64;
    state.post_keys.note_accepted(idempotency_key, server_ms);
    let state2 = state.clone();
    let key2 = idempotency_key.to_owned();
    tokio::spawn(async move {
        let (result, _) = post_parts(state2.clone(), posting, turn, None).await;
        let timing = state2.post_keys.note_settled(&key2);
        let outcome = match &result {
            Ok(_) => "posted",
            Err(OpError::PartiallyPosted { .. }) => "partial",
            Err(_) => "failed",
        };
        tracing::info!(op_key = %key2, server_ms = timing.server_ms.unwrap_or(server_ms), upstream_ms = timing.upstream_ms.unwrap_or(0), outcome, "send_timing");
        let _ = result;
    });
    Ok((server_ms, parts))
}

/// [`reply`] for a send the post gate keeps in its send memory (`#270 voice-transcript-markers`):
/// a confirmed proposal's, or one the voice agent sent at once. `binding` is what to post, and
/// `ticket` the send's place in the memory. Returns the post's answer, and the `send_seq` the send
/// was filed under — `None` when nothing was filed.
///
/// `#283 send-settle-in-task`. The send is settled by the task that posts it ([`post_parts`]),
/// once the provider has answered for the last part tried, and not by the request: a caller that
/// goes away while the post is on its way — the page stops waiting, a client hangs up mid-call —
/// no longer files a post that then lands as not confirmed. Whoever is still waiting, the outcome
/// is filed exactly once. A send refused before it is posted is forgotten, as a send that certainly
/// posted nothing is.
///
/// A confirmed proposal is posted by a task of its own from the start, waiting for its
/// destination's turn included: the owner's yes has spent its handle, which can never be tapped
/// again, so a caller that goes away while it waits must not leave the yes posting nothing and
/// filed nowhere. A direct send given up while it waits is forgotten instead, and the voice agent
/// may send the same words again at once.
///
/// # Errors
///
/// As [`reply`], in the first half of the answer.
pub async fn reply_settled(
    state: &AppState,
    binding: &crate::post_gate::Binding,
    ticket: crate::post_gate::AnyTicket,
) -> (
    Result<(ChannelInfo, Message, Vec<Message>), OpError>,
    Option<u64>,
) {
    let committed = matches!(ticket, crate::post_gate::AnyTicket::Commit(_));
    let settle = Settle {
        ticket,
        binding: binding.clone(),
    };
    if !committed {
        return post_settled(state, binding_post(binding), Some(settle)).await;
    }
    let state = state.clone();
    let binding = binding.clone();
    joined(
        tokio::spawn(
            async move { post_settled(&state, binding_post(&binding), Some(settle)).await },
        )
        .await,
    )
}

/// What a send the post gate keeps is asked to post: its binding's words, where they go.
fn binding_post(binding: &crate::post_gate::Binding) -> Post<'_> {
    Post {
        channel_id: &binding.channel_id,
        text: &binding.text,
        reply_to: binding.reply_to.as_deref(),
        thread_id: None,
        post_to_main: false,
        raw: false,
        open_thread_title: None,
        idempotency_key: None,
        // Both sends this serves — a confirmed proposal and a direct voice
        // send — are a person asking for words to go out (`#3453`).
        origin: PostOrigin::Voice,
    }
}

/// The answer of a task that posts: a panic goes on up; only a runtime shutting down cancels it,
/// and then whatever it had sent may have landed, and the send it held was filed as unconfirmed as
/// it was dropped.
fn joined(answer: Result<PostAnswer, tokio::task::JoinError>) -> PostAnswer {
    match answer {
        Ok(answer) => answer,
        Err(stopped) if stopped.is_panic() => std::panic::resume_unwind(stopped.into_panic()),
        Err(stopped) => (
            Err(OpError::Chat(ChatError::Transport(format!(
                "the post was stopped before the provider answered: {stopped}"
            )))),
            None,
        ),
    }
}

/// What a post came to — its channel, first message and every part, or why not — and the `send_seq`
/// its send was filed under, `None` when nothing was.
type PostAnswer = (
    Result<(ChannelInfo, Message, Vec<Message>), OpError>,
    Option<u64>,
);

/// What [`reply_scoped`] was asked to post, and where.
struct Post<'a> {
    channel_id: &'a str,
    text: &'a str,
    reply_to: Option<&'a str>,
    thread_id: Option<&'a str>,
    /// Land as a new top-level message answering `reply_to` by edge only, never in its thread
    /// (`#1052 post-to-main`). Names the opposite destination from `thread_id`; the two together
    /// are refused in [`ready_to_post`].
    post_to_main: bool,
    /// Mark the post raw (`#1136 raw-message-bridge`): its text gains the `[raw]` line and its
    /// provider metadata the marker the chat bridge types verbatim from.
    raw: bool,
    /// Open a thread under this title and post into it (`#2858`), rather than post where
    /// `thread_id`, `reply_to` or `post_to_main` says; naming any of those as well is
    /// refused in [`ready_to_post`].
    open_thread_title: Option<&'a str>,
    idempotency_key: Option<&'a str>,
    /// Who it's for (`#3453`); see [`PostOrigin`].
    origin: PostOrigin,
}

impl Post<'_> {
    /// Where it's going, owned, for the surfacing a remembered outcome still
    /// owes after `ready_to_post` has taken the post itself.
    fn destination(&self) -> PostDestination {
        PostDestination {
            thread_id: self.thread_id.map(str::to_owned),
            reply_to: self.reply_to.map(|id| MessageId(id.to_owned())),
            post_to_main: self.post_to_main,
            opens_thread: self.open_thread_title.is_some(),
        }
    }
}

/// Where a post was going, as the surfacing hook needs it (`#3453`).
struct PostDestination {
    thread_id: Option<String>,
    reply_to: Option<MessageId>,
    post_to_main: bool,
    opens_thread: bool,
}

/// An open-thread title as it will be used (`#2858`): trimmed once, here, so the send
/// ledger and the provider are given the same words. Empty or holding a control is a
/// caller that has not written a title.
fn opening_title(title: Option<&str>) -> Result<Option<String>, OpError> {
    let Some(title) = title else {
        return Ok(None);
    };
    let title = title.trim();
    if title.is_empty() {
        return Err(OpError::Chat(ChatError::Refused(
            "a thread title is missing: give the new thread a title".to_owned(),
        )));
    }
    if title.chars().any(char::is_control) {
        return Err(OpError::Chat(ChatError::Refused(
            "a thread title holds no control characters".to_owned(),
        )));
    }
    Ok(Some(title.to_owned()))
}

/// A send in the post gate's send memory, and the words it was asked to post, for the task posting
/// it to file what became of it. `#283 send-settle-in-task`.
struct Settle {
    ticket: crate::post_gate::AnyTicket,
    binding: crate::post_gate::Binding,
}

impl Settle {
    /// File what the post did; the `send_seq` it was filed under, `None` when nothing was.
    fn file(
        self,
        state: &AppState,
        result: &Result<(ChannelInfo, Message, Vec<Message>), OpError>,
    ) -> Option<u64> {
        let report = crate::send_approval::send_report(
            state,
            &self.binding,
            result.as_ref().map(|(_, _, parts)| parts.as_slice()),
        );
        self.ticket.finish(report)
    }
}

/// A send not yet handed to the task that posts it. Nothing of it has been sent, so dropped — the
/// post refused, or a direct send's caller gone while it waited for its turn — it is forgotten.
struct Unposted(Option<Settle>);

impl Drop for Unposted {
    fn drop(&mut self) {
        if let Some(settle) = self.0.take() {
            settle.ticket.finish(None);
        }
    }
}

/// The body of [`reply_scoped`] and [`reply_settled`]: `settle`, when given, is filed by the task
/// that posts, and its `send_seq` comes back beside the answer.
async fn post_settled(
    state: &AppState,
    post: Post<'_>,
    settle: Option<Settle>,
) -> (
    Result<(ChannelInfo, Message, Vec<Message>), OpError>,
    Option<u64>,
) {
    let mut unposted = Unposted(settle);
    let (destination, origin) = (post.destination(), post.origin);
    let (posting, turn) = match ready_to_post(state, post).await {
        Ok(Ready::Post(posting, turn)) => (*posting, turn),
        // `#448 send-dedupe`. This very post landed, or landed in part, under its key: its own
        // answer, and nothing posted again. `#3453`: the surfacing still runs, since a surface
        // write that failed the first time would otherwise never be retried under that key.
        Ok(Ready::Known(info, outcome)) => {
            surface_remembered(state, &info.id, origin, &destination, &outcome).await;
            return (remembered_answer(&outcome), None);
        }
        Err(refused) => return (Err(refused), None),
    };
    // Posting is not this request's own. axum drops a handler the moment its caller closes the
    // connection — the page stops waiting after `OUTGOING_TIMEOUT_MS`, signs out, or loses its
    // connection behind a proxy — and with it whatever it holds. Were the turn and the provider
    // call held here, the next post to this destination (the page's retry of this very message,
    // and then the one written after it) would go at once, while the provider was still working
    // on this one, and could land first. So a task of its own owns the turn and the provider
    // calls, and holds the destination until the provider has answered for the last part it tried
    // or the provider client's own request timeout has given up on it; a caller that has gone is
    // simply not told. It owns the send's place in the send memory too, and files what it posted
    // there, so a caller that has gone changes nothing that is recorded (`#283
    // send-settle-in-task`).
    let settle = unposted.0.take();
    joined(tokio::spawn(post_parts(state.clone(), posting, turn, settle)).await)
}

/// What [`ready_to_post`] found: a post to make, with its destination's turn, or the answer of
/// the same post made already under its key (`#448 send-dedupe`).
enum Ready {
    Post(Box<Posting>, crate::post_lanes::Turn),
    /// The channel as the allowlist named it, and what the key already did.
    /// The channel travels because a partial outcome doesn't name one, and
    /// the surfacing a retry owes needs it (`#3453`).
    Known(ChannelInfo, std::sync::Arc<crate::post_keys::Outcome>),
}

/// Everything [`post_settled`] checks before anything is sent — the allowlist, the write policy,
/// the thread and the key, emptiness — and the post cut in parts, with its destination's turn.
async fn ready_to_post(state: &AppState, post: Post<'_>) -> Result<Ready, OpError> {
    let Post {
        channel_id,
        text,
        reply_to,
        thread_id,
        post_to_main,
        raw,
        open_thread_title,
        idempotency_key,
        origin,
    } = post;
    let info = allowed(state, channel_id).await?;
    if !info.writable {
        return Err(OpError::ChannelNotWritable);
    }
    if let Some(thread) = thread_id {
        validate_thread_id(thread)?;
    }
    // `#1052 post-to-main`. Top-level and in-a-thread are opposite destinations for one post;
    // naming both is a caller that has not decided, and posting either would lie about it.
    if post_to_main && thread_id.is_some() {
        return Err(OpError::Chat(ChatError::Refused(
            "post_to_main posts to the channel itself; it cannot also name a thread".to_owned(),
        )));
    }
    // `#2858`. Opening a thread names a destination of its own, opposite every other:
    // a thread already standing, a message answered, the channel itself. The remainder
    // of an opening that landed in part is sent to the thread its 207 names, with no title.
    let open_thread_title = opening_title(open_thread_title)?;
    if open_thread_title.is_some() && (thread_id.is_some() || reply_to.is_some() || post_to_main) {
        return Err(OpError::Chat(ChatError::Refused(
            "open_thread_title opens a new thread; it cannot also name a thread, a message \
             to answer, or post_to_main"
                .to_owned(),
        )));
    }
    if let Some(key) = idempotency_key {
        validate_idempotency_key(key)?;
    }
    let reply_to = reply_to.map(|id| MessageId(id.to_owned()));

    // LONGER THAN THE PROVIDER ACCEPTS IS NOT A REFUSAL. A reply somebody typed on a phone came
    // back as an error and stayed stuck in the box; coding agents posting into the channel already
    // split their own long messages. See `crate::discord::split`. And it is the PROVIDER's limit,
    // not Discord's: cut at Discord's 2000 characters, a long message to Google Chat, which takes
    // sixteen times that, arrived as three. `#263 post-split-per-provider`.
    let limit = state.chat.post_limit(&info.id);
    let defuse = state.chat.defuses_mentions(&info.id);
    // The words as the caller sent them, which its key names. `#448 send-dedupe`.
    let asked = text;
    // `#1136 raw-message-bridge`. A raw text is typed into the bridged agent whole, so it is
    // capped before anything is cut, and what is posted is those words plus the one visible
    // marker line. It must still land as one message: cut in parts, no part would be the text
    // as typed, and the bridge would type fragments.
    let marked;
    let text = if raw {
        let count = text.chars().count();
        if count > RAW_POST_MAX_CHARS {
            return Err(OpError::Chat(ChatError::Refused(format!(
                "raw message is {count} characters, over the {RAW_POST_MAX_CHARS}-character \
                 cap for a raw post; send it as an ordinary message or shorten it"
            ))));
        }
        marked = format!("{text}{RAW_MARKER_SUFFIX}");
        marked.as_str()
    } else {
        text
    };
    let (defused, parts) = cut_post(text, &limit, defuse);
    let text: &str = &defused;
    if parts.is_empty() {
        return Err(OpError::Chat(ChatError::Refused(
            "message content is empty".to_owned(),
        )));
    }
    if raw && parts.len() > 1 {
        return Err(OpError::Chat(ChatError::Refused(
            "raw message does not fit in one message on this provider; send it as an ordinary \
             message or shorten it"
                .to_owned(),
        )));
    }

    let keys = idempotency_key.map(|key| part_keys(key, &parts));
    // `#448 send-dedupe`. The same post under the same key, already made or being made, is not
    // made again, whatever the provider. Claimed before the turn: a repeat that arrives while the
    // first is posting waits for that post's answer rather than for the destination.
    let claim = match idempotency_key {
        Some(key) => {
            let fingerprint = crate::post_keys::Fingerprint::new(
                key,
                info.id.as_str(),
                thread_id,
                reply_to.as_ref().map(|id| id.0.as_str()),
                asked,
            );
            let fingerprint = if post_to_main {
                fingerprint.top_level()
            } else {
                fingerprint
            };
            let fingerprint = if raw { fingerprint.raw() } else { fingerprint };
            let fingerprint = fingerprint.open_thread_title(open_thread_title.as_deref());
            match claim_post(state, fingerprint).await? {
                Ok(pending) => Some(pending),
                Err(outcome) => return Ok(Ready::Known(info, outcome)),
            }
        }
        None => None,
    };
    // `#2858`, after the claim so a settled opening is answered from the ledger whatever
    // is known now: only a channel already known to contain only threads is opened in.
    // The question is answered from memory, so a text channel — and a provider with no
    // such channels — is refused with no provider call at all. The claim dropped here
    // forgets a post that certainly posted nothing.
    if open_thread_title.is_some() && !state.chat.thread_container(&info.id) {
        return Err(OpError::Chat(ChatError::Refused(
            crate::chat::NOT_THREAD_CONTAINER.to_owned(),
        )));
    }
    // `#277 send-order`. This destination's turn, after every post to it that arrived first, held
    // from the first part to the last, so nothing lands between the parts of a long post. Waiting
    // for it is this request's own: a caller that goes away while it waits gives up its place, and
    // nothing of its post has been sent. See `crate::post_lanes`.
    let turn = state.post_lanes.turn(info.id.as_str(), thread_id).await;
    let posting = Posting {
        info,
        text: text.to_owned(),
        parts,
        keys,
        reply_to,
        thread_id: thread_id.map(str::to_owned),
        post_to_main,
        raw,
        open_thread_title,
        limit,
        defuse,
        claim,
        key: idempotency_key.map(str::to_owned),
        origin,
    };
    Ok(Ready::Post(Box::new(posting), turn))
}

/// The claim on `fingerprint`, once nobody else is making it; or the answer it already has.
async fn claim_post(
    state: &AppState,
    fingerprint: crate::post_keys::Fingerprint,
) -> Result<Result<crate::post_keys::Pending, std::sync::Arc<crate::post_keys::Outcome>>, OpError> {
    use crate::post_keys::Claim;
    loop {
        match state.post_keys.claim(fingerprint.clone()) {
            Claim::Mine(pending) => return Ok(Ok(pending)),
            Claim::Known(outcome) => return Ok(Err(outcome)),
            Claim::Reused => return Err(OpError::KeyReused),
            // Coalesced: once the post under this key settles, this one is answered by what the
            // key then names — that post, the rest of it, or a refusal. Forgotten — it certainly
            // posted nothing, or its first part's answer was lost — this caller may make it.
            Claim::Wait(waiting) => {
                waiting.settled().await;
            }
        }
    }
}

/// A remembered post's answer, as [`reply_scoped`] gives it.
fn remembered_answer(
    outcome: &crate::post_keys::Outcome,
) -> Result<(ChannelInfo, Message, Vec<Message>), OpError> {
    match outcome {
        crate::post_keys::Outcome::Posted {
            channel,
            first,
            parts,
        } => Ok((channel.clone(), first.clone(), parts.clone())),
        crate::post_keys::Outcome::Partial(partial) => Err(OpError::PartiallyPosted {
            posted: partial.posted,
            unsent: partial.unsent.clone(),
            cause: partial.cause.clone(),
            retryable: partial.retryable,
            resumable: partial.resumable,
            thread_id: partial.thread_id.clone(),
            uncertain: partial.uncertain,
            refusal: partial.refusal.clone().map(Box::new),
            first: partial.first.clone().map(Box::new),
        }),
    }
}

/// File in the store that `message`, just posted in `channel`, answers `parent`. A failure is logged,
/// never the post's: it landed, and only a restart loses the arrow. `#934
/// voice-page-reply-parent-arrow`.
async fn file_reply_pointer(
    state: &AppState,
    channel: &ChannelId,
    message: &MessageId,
    parent: &MessageId,
) {
    match state
        .store
        .keep_reply_pointer(channel, message, parent, crate::store::now_ms())
        .await
    {
        // No store configured: the pointers are in memory only.
        Ok(()) | Err(crate::store::StoreError::Unavailable(_)) => {}
        Err(error) => {
            tracing::warn!(%error, "a reply pointer was not filed in the store; a restart forgets it");
        }
    }
}

/// File `kept` in the store. A failure is logged, never the post's: it landed, and only a repeat
/// after a restart loses the answer. `#471 replication-c5-post-keys`.
async fn keep_post_key(state: &AppState, kept: &crate::post_keys::Kept) {
    let filed = match serde_json::to_string(kept) {
        Ok(record) => match state
            .store
            .keep_post_key(kept.key(), &record, kept.at_ms)
            .await
        {
            // No store configured: the send log is in memory only, as it always was there.
            Ok(()) | Err(crate::store::StoreError::Unavailable(_)) => Ok(()),
            Err(error) => Err(error.to_string()),
        },
        Err(error) => Err(error.to_string()),
    };
    if let Err(error) = filed {
        tracing::warn!(%error, "a settled post was not filed in the store; a restart forgets it");
    }
}

/// What of `result` to remember under its key: a post that landed, wholly or in part. Not one
/// that posted nothing — refused, or its only part's answer lost — which sending again must try
/// afresh. See [`crate::post_keys`].
fn to_remember(
    result: &Result<(ChannelInfo, Message, Vec<Message>), OpError>,
) -> Option<crate::post_keys::Outcome> {
    match result {
        Ok((channel, first, parts)) => Some(crate::post_keys::Outcome::Posted {
            channel: channel.clone(),
            first: first.clone(),
            parts: parts.clone(),
        }),
        Err(OpError::PartiallyPosted {
            posted,
            unsent,
            cause,
            retryable,
            resumable,
            thread_id,
            uncertain,
            refusal,
            first,
        }) if *posted > 0 || !*uncertain => Some(crate::post_keys::Outcome::Partial(
            crate::post_keys::Partial {
                posted: *posted,
                unsent: unsent.clone(),
                cause: cause.clone(),
                retryable: *retryable,
                resumable: *resumable,
                thread_id: thread_id.clone(),
                uncertain: *uncertain,
                refusal: refusal.as_deref().cloned(),
                first: first.as_deref().cloned(),
            },
        )),
        Err(_) => None,
    }
}

/// What became of the post `idempotency_key` names, posting nothing: its answer, waiting up to
/// `wait` for one in flight. `#448 send-dedupe`: what a caller that lost its answer asks before
/// it decides anything, and what says which part a slow post is on.
///
/// # Errors
///
/// As [`reply_scoped`] for a post that landed in part; [`OpError::ChannelNotAllowed`] and the
/// other refusals of a channel or key that could never have been posted.
#[allow(clippy::too_many_arguments)]
pub async fn post_outcome(
    state: &AppState,
    channel_id: &str,
    text: &str,
    reply_to: Option<&str>,
    thread_id: Option<&str>,
    post_to_main: bool,
    raw: bool,
    open_thread_title: Option<&str>,
    idempotency_key: &str,
    wait: std::time::Duration,
) -> Result<PostOutcome, OpError> {
    let info = allowed(state, channel_id).await?;
    validate_idempotency_key(idempotency_key)?;
    if let Some(thread) = thread_id {
        validate_thread_id(thread)?;
    }
    // Fingerprinted as the post was: on the text as the caller sent it.
    let fingerprint = crate::post_keys::Fingerprint::new(
        idempotency_key,
        info.id.as_str(),
        thread_id,
        reply_to,
        text,
    );
    let fingerprint = if post_to_main {
        fingerprint.top_level()
    } else {
        fingerprint
    };
    let fingerprint = if raw { fingerprint.raw() } else { fingerprint };
    // Trimmed as the post trimmed it, or the same title would name nothing here.
    let open_thread_title = opening_title(open_thread_title)?;
    let fingerprint = fingerprint.open_thread_title(open_thread_title.as_deref());
    // `#2869` leg A: an ask must not outrun a claim still being made. The
    // claims watch is subscribed before the first look, so a claim taken at
    // any point inside the wait wakes this ask to look again; only when the
    // whole budget passes with no claim appearing does the no-record answer
    // stand.
    let deadline = tokio::time::Instant::now() + wait;
    let mut claims = state.post_keys.claims_watch();
    let unknown = |never_received: bool| match state.post_keys.failure(idempotency_key) {
        Some(detail) => PostOutcome::Failed(detail),
        None => PostOutcome::Unknown {
            boot_id: state.post_keys.boot_id().to_owned(),
            never_received,
        },
    };
    loop {
        let waiting = match state.post_keys.lookup(&fingerprint) {
            crate::post_keys::Lookup::Known(outcome) => {
                return Ok(PostOutcome::Settled(Box::new(remembered_answer(&outcome))));
            }
            crate::post_keys::Lookup::Unknown { never_received } => {
                if tokio::time::Instant::now() >= deadline {
                    return Ok(unknown(never_received));
                }
                // Wait for a claim to appear, then look again. A watch that
                // closed cannot happen while the state lives; if it did, the
                // last look's answer stands.
                match tokio::time::timeout_at(deadline, claims.changed()).await {
                    Ok(Ok(())) => continue,
                    _ => return Ok(unknown(never_received)),
                }
            }
            crate::post_keys::Lookup::InFlight(waiting) => waiting,
        };
        match tokio::time::timeout_at(deadline, waiting.settled()).await {
            Ok(Some(outcome)) => {
                return Ok(PostOutcome::Settled(Box::new(remembered_answer(&outcome))));
            }
            // Forgotten as it settled: it posted nothing anyone can confirm.
            // Look again: a failure record may name it, or a successor claim
            // may already stand under the key.
            Ok(None) => continue,
            Err(_) => {
                // Read again: it may have moved on while this waited.
                let (posted, parts) = match state.post_keys.lookup(&fingerprint) {
                    crate::post_keys::Lookup::InFlight(waiting) => waiting.progress(),
                    crate::post_keys::Lookup::Known(outcome) => {
                        return Ok(PostOutcome::Settled(Box::new(remembered_answer(&outcome))));
                    }
                    crate::post_keys::Lookup::Unknown { never_received } => {
                        return Ok(unknown(never_received));
                    }
                };
                return Ok(PostOutcome::Posting { posted, parts });
            }
        }
    }
}

/// What a post came to: its channel, first message and every part, or why not.
pub type PostResult = Result<(ChannelInfo, Message, Vec<Message>), OpError>;

/// What [`post_outcome`] found.
#[derive(Debug)]
pub enum PostOutcome {
    /// The post's own answer, as [`reply_scoped`] gave it.
    Settled(Box<PostResult>),
    /// It failed and was forgotten; this is why. `#621 send-double-check`.
    Failed(String),
    /// Still posting: `posted` parts of `parts` have landed (`parts` is 0 before it is cut).
    Posting {
        /// Parts landed so far.
        posted: usize,
        /// Parts in all.
        parts: usize,
    },
    /// Not remembered: never asked for, certainly not posted, its one part's answer lost, or asked
    /// for before this server restarted. With `never_received` and a `boot_id` matching the
    /// boot the attempt started under, it proves the post never reached this server
    /// (`#2869` leg A); without the marker it proves nothing either way.
    Unknown {
        /// The boot answering: the answering process's identity, always named.
        boot_id: String,
        /// Whether this process never received the post.
        never_received: bool,
    },
}

/// The parts `text` is posted as through a provider whose limit is `limit`, and the text they were
/// cut from: `text` itself, or — where the provider defuses mentions, `defuse` — `text` defused.
///
/// `#445 gchat-mention-defuse`. Defused before the cut, so what that adds counts toward the limit,
/// and each part again after it: a cut through an unbroken run can leave a part that starts with
/// `@word` whose `@` followed a letter in the whole text, which the provider, checking each part
/// on its own, takes for a mention. That second joiner can take such a part one character past the
/// limit, and only then. Defusing is idempotent, so the text a 207 hands back, cut again here, is
/// cut and keyed as it was. Every caller that needs to know how a post was cut — the post itself,
/// a 207's remainder, the send memory's report — cuts it here.
#[must_use]
pub fn cut_post<'a>(
    text: &'a str,
    limit: &crate::chat::PostLimit,
    defuse: bool,
) -> (std::borrow::Cow<'a, str>, Vec<String>) {
    if !defuse {
        return (
            std::borrow::Cow::Borrowed(text),
            crate::discord::split::split_within(text, limit),
        );
    }
    let defused = crate::mention_defuse::defuse(text);
    let parts = crate::discord::split::split_within(&defused, limit)
        .into_iter()
        .map(|part| match crate::mention_defuse::defuse(&part) {
            std::borrow::Cow::Borrowed(_) => part,
            std::borrow::Cow::Owned(again) => again,
        })
        .collect();
    (defused, parts)
}

/// One post, cut in parts and ready to go: everything [`post_parts`] needs, owned, so the task that
/// posts it can outlive the request that asked for it.
struct Posting {
    info: ChannelInfo,
    text: String,
    parts: Vec<String>,
    keys: Option<Vec<String>>,
    reply_to: Option<MessageId>,
    thread_id: Option<String>,
    /// Land top-level, answering `reply_to` by edge only (`#1052 post-to-main`).
    post_to_main: bool,
    /// Mark the post raw (`#1136 raw-message-bridge`); `parts` is then the one marked text.
    raw: bool,
    /// The thread the first part opens, by its trimmed title (`#2858`).
    open_thread_title: Option<String>,
    limit: crate::chat::PostLimit,
    /// Whether the post was defused as it was cut; see [`cut_post`].
    defuse: bool,
    /// Its claim under its key, settled once it has an answer. `#448 send-dedupe`.
    claim: Option<crate::post_keys::Pending>,
    /// The caller's idempotency key, which the live stream names on each part it posted. `#468
    /// send-dedupe`.
    key: Option<String>,
    /// Who it's for (`#3453`). It has to travel this far rather than stopping
    /// at the hook, because a system post also skips own-read settling.
    origin: PostOrigin,
}

/// Post every part of `posting` in order, holding the destination's `turn` until the provider has
/// answered for the last part tried and `settle`, when there is one, has filed what was posted.
/// Run as a task of its own; see [`post_settled`].
async fn post_parts(
    state: AppState,
    mut posting: Posting,
    turn: crate::post_lanes::Turn,
    settle: Option<Settle>,
) -> (
    Result<(ChannelInfo, Message, Vec<Message>), OpError>,
    Option<u64>,
) {
    let key_for_timing = posting.key.clone();
    let claim = posting.claim.take();
    let progress = claim.as_ref().map(crate::post_keys::Pending::progress);
    let result = post_each(&state, posting, progress.as_deref()).await;
    if let Some(key) = &key_for_timing {
        let timing = state.post_keys.note_settled(key);
        if timing.server_ms.is_some() {
            let outcome = match &result {
                Ok(_) => "posted",
                Err(OpError::PartiallyPosted { .. }) => "partial",
                Err(_) => "failed",
            };
            tracing::info!(op_key = %key, server_ms = timing.server_ms.unwrap_or(0), upstream_ms = timing.upstream_ms.unwrap_or(0), outcome, "send_timing");
        }
    }
    if let Some(claim) = claim {
        let remembered = to_remember(&result);
        // `#621 send-double-check`: a forgotten failure still tells the outcome route why.
        if remembered.is_none() {
            if let (Some(key), Err(error)) = (&key_for_timing, &result) {
                state.post_keys.note_failure(key, error.to_string());
            }
        }
        // `#471 replication-c5-post-keys`: what it landed as is filed in the store too, so a
        // repeat after a restart is answered with it rather than posted again.
        // Not after a purge emptied the send log while this post was in flight.
        let kept = remembered
            .clone()
            .filter(|_| claim.fileable())
            .map(|outcome| crate::post_keys::Kept {
                fingerprint: claim.fingerprint().clone(),
                outcome,
                at_ms: crate::store::now_ms(),
            });
        claim.settle(remembered);
        if let Some(kept) = kept {
            keep_post_key(&state, &kept).await;
        }
    }
    let send_seq = settle.and_then(|settle| settle.file(&state, &result));
    drop(turn);
    (result, send_seq)
}

/// Surface the system thread a post that landed joined, when a person asked
/// for the post (`#3453 vibe-talk-system-messages`).
///
/// The caller has already established that at least one part landed, which
/// is the condition rather than whole success: a long reply whose second
/// part failed is exactly the case that would stay hidden, since the partial
/// exit skips own-read settling too. A failure here is logged and never the
/// post's, as `file_reply_pointer` has it — the words are in the channel
/// either way, and a retry under the same key runs this again.
///
/// Naming the destination takes three tries. An explicit thread is
/// authoritative. The first landed part's own thread comes next, and only
/// where that part didn't root it, which is what covers a Slack voice reply:
/// a binding carries no thread, and a long top-level post's continuation
/// thread is one this post started rather than joined. Resolving `reply_to`
/// through the store's root ids and then the cache covers a provider whose
/// answer doesn't name the thread at all.
///
/// Three shapes surface nothing. `post_to_main` answers by edge only and
/// doesn't join the thread, an opening creates a new one, and a first part
/// whose answer was lost proves no message landed — `find_uncertain_part`
/// couldn't find it, and the caller never reaches here with an empty
/// `posted`. That last one is a genuine hole rather than a decision: if the
/// part did land, its inbound copy arrives from the bot account and the
/// the strict inbound test rightly rejects it, so the thread stays hidden with
/// the owner's words inside it until they post again. A title-only thread
/// isn't a hole any more: the resolved classification derives it from the
/// copy's candidates, store or no store.
///
/// `reply_read::after_voice_send` writes Done straight to the store, past
/// `dismiss`, and it leans on the ordering here: it runs only after a whole
/// post, by which point this has made the thread ordinary, so marking the
/// answered envelope Done is ordinary behaviour rather than a leak.
async fn surface_joined_thread(
    state: &AppState,
    channel: &ChannelId,
    origin: PostOrigin,
    destination: &PostDestination,
    first: Option<&Message>,
) {
    if origin == PostOrigin::System || destination.post_to_main || destination.opens_thread {
        return;
    }
    // Resolved whole (`#3470`), so a title-only thread and a store-less
    // server both have a thread here to surface.
    let mut classification = match resolved_classification(state, channel, Writes::Store).await {
        Ok(classification) => classification,
        Err(error) => {
            tracing::warn!(%error, "a landed post could not be classed; its thread was not surfaced");
            return;
        }
    };
    let mut thread = destination.thread_id.clone().or_else(|| {
        first
            .and_then(|message| message.thread.as_ref())
            .filter(|thread| !thread.is_root)
            .map(|thread| thread.id.clone())
    });
    if thread.is_none() {
        if let Some(reply_to) = &destination.reply_to {
            thread = classification.thread_of_root(reply_to.as_str());
            if thread.is_none() {
                thread = state
                    .message_cache
                    .threads_of(channel, std::slice::from_ref(&reply_to.0))
                    .await
                    .remove(reply_to.as_str())
                    .flatten();
            }
        }
    }
    let Some(thread) = thread else {
        return;
    };
    // Note the joined thread whatever it classes as now (`#3470` cold
    // review). A forum thread nobody's summary read has recorded isn't
    // system to this view yet, and the reply goes out as the bot, where
    // no inbound test can ever recognise it; the note is what lets a
    // later read that classes the thread find the owner already in it.
    // `surface_in_memory` only files a thread a view holds as system, so
    // an ordinary thread's note costs nothing.
    state
        .live
        .note_joined(channel, &thread, crate::store::now_ms());
    if !classification.has_system_row(&thread) {
        return;
    }
    match classification
        .surface_thread(&*state.store, &thread, true)
        .await
    {
        Ok(_) => {
            // With a store the row carries it; without one nothing else
            // can, since the copy went out as the bot (`#3470`).
            let at_ms = classification
                .surfaced_row(&thread)
                .and_then(|row| row.surfaced_ms)
                .unwrap_or_else(crate::store::now_ms);
            state.live.note_surfaced(channel, &thread, at_ms);
        }
        Err(error) => {
            tracing::warn!(%error, "a landed post did not surface the system thread it joined");
        }
    }
}

/// The surfacing a remembered outcome still owes (`#3453`). A retry under a
/// key posts nothing, so without this a surface write that failed the first
/// time is never tried again. `posted: 0` owes nothing: no part is known to
/// have landed, whatever the error shape says.
async fn surface_remembered(
    state: &AppState,
    channel: &ChannelId,
    origin: PostOrigin,
    destination: &PostDestination,
    outcome: &crate::post_keys::Outcome,
) {
    let first = match outcome {
        crate::post_keys::Outcome::Posted { first, parts, .. } if !parts.is_empty() => Some(first),
        crate::post_keys::Outcome::Partial(partial) if partial.posted > 0 => partial.first.as_ref(),
        _ => return,
    };
    surface_joined_thread(state, channel, origin, destination, first).await;
}

/// Post every part of `posting` in order: the parts posted, or how far it got.
async fn post_each(
    state: &AppState,
    posting: Posting,
    progress: Option<&crate::post_keys::Progress>,
) -> Result<(ChannelInfo, Message, Vec<Message>), OpError> {
    let Posting {
        info,
        text,
        parts,
        keys,
        reply_to,
        thread_id,
        post_to_main,
        raw,
        open_thread_title,
        limit,
        defuse,
        claim: _,
        key: key_of_post,
        origin,
    } = posting;
    let destination = PostDestination {
        thread_id: thread_id.clone(),
        reply_to: reply_to.clone(),
        post_to_main,
        opens_thread: open_thread_title.is_some(),
    };
    if let Some(progress) = progress {
        progress.begin(parts.len());
    }
    let thread_id = thread_id.as_deref();
    let mut posted: Vec<Message> = Vec::new();
    // Where the parts after the first go, for a post to the conversation itself: the thread under
    // the first part, where the provider continues a long message there. Learned from the first
    // part's own answer, so it is only ever a thread this post started or joined.
    let mut continuation: Option<String> = None;
    for (index, part) in parts.iter().enumerate() {
        // Only the FIRST part answers the message. Discord threads a reply from one message, and
        // pointing every part at the same parent would render as several separate answers to the
        // same thing rather than as one answer that ran long.
        let parent = if index == 0 { reply_to.as_ref() } else { None };
        let key = keys.as_ref().map(|keys| keys[index].as_str());
        let into = thread_id.or(continuation.as_deref());
        // `#208 persistent-cache`. What this server posted is offered to the message cache under
        // the server's own grant, begun before the provider call like any read's.
        let fill = state
            .message_cache
            .begin(
                &crate::cache::FillGrant::server(crate::cache::ServerFill::OwnPost),
                &info.id,
            )
            .map(|fill| (fill, into.map(str::to_owned)));
        // When this part was asked for: a message found upstream for it afterwards must be no older.
        let began_ms = crate::store::now_ms();
        // `#2858`: the first part of an opening is the new thread's first message; every
        // later part has that thread as its `into`, below.
        let opening = (index == 0)
            .then_some(open_thread_title.as_deref())
            .flatten();
        let sent = match (into, opening) {
            (Some(thread), _) => {
                state
                    .chat
                    .post_in_thread_keyed_marked(&info.id, thread, part, parent, key, raw)
                    .await
            }
            (None, Some(title)) => state.chat.open_thread(&info.id, title, part, key).await,
            // `#1052 post-to-main`: only the first part can take this arm with the flag set;
            // the rest of a long post continue in the new root's thread as ever.
            (None, None) if post_to_main => {
                state
                    .chat
                    .post_message_top_level_keyed_marked(&info.id, part, parent, key, raw)
                    .await
            }
            (None, None) => {
                state
                    .chat
                    .post_message_keyed_marked(&info.id, part, parent, key, raw)
                    .await
            }
        };
        // An opening answered without its thread names no destination for the rest, and
        // posting that rest to the channel would be a different post: a shape failure,
        // uncertain because the thread may be standing there.
        let sent = match sent {
            Ok(one)
                if opening.is_some()
                    && !one.thread.as_ref().is_some_and(|thread| thread.is_root) =>
            {
                Err(ChatError::Shape(
                    "opening a thread answered a message that roots no thread".to_owned(),
                ))
            }
            sent => sent,
        };
        // `#465 replication-c6-op-key-marker`, part 2 (owner, 2026-10-23: look upstream before
        // offering Retry). An answer that may have been lost after the provider took the part is
        // checked against the destination before it is reported uncertain: found there, it
        // landed, and the post goes on as if the answer had come back. Never for an
        // opening (`#2858`): a thread-only channel has no message stream to look in, and
        // a root found by its words would not prove this send opened its thread.
        let sent = match sent {
            Err(cause) if opening.is_none() && cause.may_have_delivered() => {
                match find_uncertain_part(state, &info, into, parent, part, key, began_ms).await {
                    Some(found) => Ok(found),
                    None => Err(cause),
                }
            }
            sent => sent,
        };
        match sent {
            Ok(mut one) => {
                // `#934 voice-page-reply-parent-arrow`. The first part answers `parent`: said on it
                // where the provider's answer did not say so (Slack keeps no pointer; our metadata
                // names it only where the transport passes it back), and remembered whatever the
                // answer said, so every later read of it, in the channel or its thread, is drawn as
                // a reply too, metadata or none. Noted in memory at once; filed in the store below,
                // once the post is noted as this server's own, which nothing may observe it before.
                let pointed = parent.inspect(|parent| {
                    one.reply_to.get_or_insert_with(|| (*parent).clone());
                    state.reply_pointers.note(&one.id, parent);
                });
                stamp(state, std::slice::from_mut(&mut one));
                // Its version: the provider took it after this part was asked for. `#473
                // replication-c7-server-versions`.
                one.observed_ms.get_or_insert(began_ms);
                // Remember that WE posted this, before anything can observe it. `#44 live-push`:
                // the poller will see it in a few seconds, and relaying it into the live
                // conversation would make the agent hear its own reply as new information.
                state.live.note_self_posted(&one.id, key_of_post.as_deref());
                if opening.is_some() {
                    // `#2858`: the thread just opened, said outright — a provider that
                    // continues no ordinary long post in a thread still opened this one,
                    // and the rest belongs inside it. Set however many parts there are,
                    // so a failure after this one names the thread.
                    continuation = one.thread.as_ref().map(|thread| thread.id.clone());
                } else if index == 0 && thread_id.is_none() && parts.len() > 1 {
                    continuation = state.chat.continuation_thread(&info.id, &one);
                    if let (Some(thread), None) = (&continuation, &one.thread) {
                        // It roots that thread now, whether or not the provider's answer for a
                        // message that had no replies yet said so; the page draws it as one.
                        one.thread = Some(crate::threads::MessageThread {
                            class: None,
                            system: None,
                            hue: None,
                            display_name: None,
                            summary: None,
                            id: thread.clone(),
                            root_message_id: Some(one.id.clone()),
                            is_root: true,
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
                        });
                    }
                }
                if let Some((fill, into)) = fill {
                    fill.offer_posted(&one, into.as_deref());
                }
                if let Some(parent) = pointed {
                    file_reply_pointer(state, &info.id, &one.id, parent).await;
                }
                posted.push(one);
                if let Some(progress) = progress {
                    progress.landed();
                }
            }
            Err(cause) => {
                // PART OF IT IS ALREADY IN THE CHANNEL and cannot be unsent. Reporting a plain
                // failure here would be a lie the reader acts on: they would send the whole thing
                // again and post the first half twice. So the caller is told exactly how much
                // landed AND handed back the text that did not, which is the only copy of it left
                // once their draft is cleared — and where it belongs, which after the first part
                // of a continued post is that part's thread rather than the conversation.
                let replying = reply_to.is_some() && continuation.is_none();
                let (unsent, resumable) =
                    unsent_remainder(&text, &parts, index, replying, &limit, defuse);
                // `#444 send-refusal-reason`. Why, in the log and to the caller: a provider's
                // refusal said why, and the same text sent again is refused the same way.
                let refusal = crate::send_refusal::SendRefusal::of(&cause, part);
                crate::send_refusal::log_failed_part(
                    &info,
                    into,
                    index,
                    parts.len(),
                    part,
                    &cause,
                    refusal.as_ref(),
                );
                // `#3453`: a part that landed joined the thread, whatever
                // became of the rest. An empty `posted` is a failed or lost
                // first part, which proves nothing; see
                // `surface_joined_thread`.
                if !posted.is_empty() {
                    surface_joined_thread(state, &info.id, origin, &destination, posted.first())
                        .await;
                }
                return Err(OpError::PartiallyPosted {
                    posted: posted.len(),
                    unsent,
                    retryable: cause.is_transient(),
                    resumable,
                    thread_id: into.map(str::to_owned),
                    uncertain: cause.may_have_delivered(),
                    cause: cause.to_string(),
                    refusal: refusal.map(Box::new),
                    first: posted.first().cloned().map(Box::new),
                });
            }
        }
    }
    // `#3453`: surfacing before settling, so the thread is ordinary by the
    // time own-read decides the post and the owner's words start read as
    // they normally would.
    surface_joined_thread(state, &info.id, origin, &destination, posted.first()).await;
    if origin != PostOrigin::System {
        // `#549 own-read-stored`: what this server posted is first seen here,
        // and starts read when his. A system post skips settling entirely,
        // because a weekly root isn't recorded as a system thread until
        // after the post returns, so classification can't protect it yet and
        // the root would start Done and grey itself the day the owner joins.
        // The existing glossary question therefore stops starting read in an
        // ordinary thread, which is the price of one rule rather than two.
        crate::own_read::settle_posted(state, &info.id, &posted).await;
    }
    let first = posted.first().cloned().expect("at least one part posted");
    Ok((info, first, posted))
}

/// How much earlier than the request for it, in milliseconds, a message found upstream for an
/// uncertain part may say it was created and still be taken for it by its words: the provider's
/// clock and this server's, a little apart. Small, because an older message with the same words is
/// an earlier post, not this one. `#465 replication-c6-op-key-marker`.
pub const UNCERTAIN_PART_SKEW_MS: i64 = 2_000;

/// The message an uncertain part became, found by reading its destination. `#465
/// replication-c6-op-key-marker`, part 2.
///
/// One cheap read, while the destination's turn is held: the newest page of the thread the part
/// went into, or of the channel itself for a post to the channel. A reply on a provider that puts
/// it in the answered message's thread (Slack) names no thread here, so it is not looked for.
///
/// Not asked at all where the provider itself recognises a repeat of a key (a registration
/// bridge always, Discord within its window): a keyed post is safe to send again there, and for
/// any post a read could only add a request and a chance of taking another message for it.
///
/// `None` when nothing matches or the read fails, which leaves the part uncertain, as before.
async fn find_uncertain_part(
    state: &AppState,
    info: &ChannelInfo,
    into: Option<&str>,
    parent: Option<&MessageId>,
    part: &str,
    key: Option<&str>,
    began_ms: i64,
) -> Option<Message> {
    let carrier = state.chat.op_key_carrier(&info.id);
    if carrier.dedupes != crate::chat::OpKeyDedupe::Never {
        return None;
    }
    let read = match into {
        Some(thread) => {
            let request = crate::threads::TimelineRequest {
                view: crate::threads::TimelineView::Thread,
                thread_id: Some(thread.to_owned()),
                ..crate::threads::TimelineRequest::default()
            };
            state
                .chat
                .fetch_timeline(&info.id, &request)
                .await
                .ok()?
                .messages
        }
        None if parent.is_some() && state.chat.replies_in_thread() => return None,
        None => state.chat.fetch_page(&info.id, 50, None, None).await.ok()?,
    };
    let found = match_uncertain_part(
        &read,
        part,
        key,
        carrier.readable,
        state.providers.self_author_for(&info.id).as_deref(),
        began_ms,
        |id| state.live.is_self_posted(id),
    );
    tracing::info!(
        channel = %info.id,
        found = found.is_some(),
        by_key = found.as_ref().is_some_and(|m| m.op_key.is_some() && m.op_key.as_deref() == key),
        "looked upstream for a part whose answer was lost"
    );
    found
}

/// [`find_uncertain_part`]'s decision over the messages a read returned.
///
/// - **By its key**: the message carrying it, wherever a read returned it. A key that comes back
///   is the provider's own word that this post is there.
/// - **By its words** otherwise, and only where the provider names this server's own account
///   (`self_author`): the one message by that account, created no earlier than the request
///   ([`UNCERTAIN_PART_SKEW_MS`]), that this server has not already seen land as one of its own
///   posts (`already_ours`, so an earlier send of the same words is never taken for this one),
///   carrying no other key, whose text is the part's, whitespace aside. Not where the provider's
///   reads return every key and this part carried one: there no key means not posted.
#[must_use]
pub fn match_uncertain_part(
    read: &[Message],
    part: &str,
    key: Option<&str>,
    readable: bool,
    self_author: Option<&str>,
    began_ms: i64,
    already_ours: impl Fn(&MessageId) -> bool,
) -> Option<Message> {
    if let Some(key) = key {
        if let Some(found) = read.iter().find(|m| m.op_key.as_deref() == Some(key)) {
            return Some(found.clone());
        }
        if readable {
            return None;
        }
    }
    let me = self_author?;
    let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let wanted = words(part);
    let mut matches = read.iter().filter(|m| {
        m.op_key.is_none()
            && m.author_id.as_str() == me
            && !already_ours(&m.id)
            && message_ms(m).is_some_and(|at| at >= began_ms - UNCERTAIN_PART_SKEW_MS)
            && words(&m.content) == wanted
    });
    match (matches.next(), matches.next()) {
        (Some(only), None) => Some(only.clone()),
        _ => None,
    }
}

/// The longest idempotency key a caller may send. Short enough that a part's key, which adds a
/// fingerprint and a count, stays inside the 128 characters a bridge nonce may have.
pub const IDEMPOTENCY_KEY_MAX_CHARS: usize = 64;

pub(crate) fn validate_idempotency_key(key: &str) -> Result<(), OpError> {
    if key.is_empty()
        || key.len() > IDEMPOTENCY_KEY_MAX_CHARS
        || !key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(ChatError::Refused(format!(
            "idempotency_key must be 1 to {IDEMPOTENCY_KEY_MAX_CHARS} letters, digits, '-' or '_'"
        ))
        .into());
    }
    Ok(())
}

/// The key ONE part of a split post travels upstream with: the caller's key, bound to that part's
/// own text.
///
/// Bound to the TEXT rather than to the part's position, because the position is not stable
/// across attempts. A 207 hands the caller back the unsent remainder, and its retry sends only
/// that — so the part that failed ambiguously, the one whose arrival nobody knows, is part 0 of
/// the retry where it was part 2 of the first attempt. Where splitting the remainder cuts that
/// part where the first attempt did its text is the same, so its key is too, and the provider
/// that may already hold it is asked for the same post rather than a new one. That "where" is
/// checked, not assumed: [`unsent_remainder`]. The same binding means a key reused for different words can
/// never be answered with a post of other words.
///
/// `earlier_twins` counts identical parts before this one in the same request, so a post that
/// repeats a whole part posts it twice, as written, rather than collapsing into one.
///
/// FNV-1a rather than a cryptographic hash: this distinguishes a caller's own parts from one
/// another and needs no secrecy — the key it extends is already the caller's to choose.
#[must_use]
pub fn part_key(key: &str, part: &str, earlier_twins: usize) -> String {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let fingerprint = part.bytes().fold(OFFSET, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(PRIME)
    });
    format!("{key}.{fingerprint:016x}.{earlier_twins}")
}

/// The upstream key of every part of one post, in order: [`part_key`] with each part's count of
/// identical parts before it.
#[must_use]
pub fn part_keys(key: &str, parts: &[String]) -> Vec<String> {
    parts
        .iter()
        .enumerate()
        .map(|(index, part)| {
            let earlier_twins = parts[..index].iter().filter(|other| *other == part).count();
            part_key(key, part, earlier_twins)
        })
        .collect()
}

/// What a 207 hands back once part `index` of `parts` (split from `text`) failed: the text the
/// caller should send if it sends anything again, and whether sending it — with the same key,
/// thread and reply target — provably asks again for the part that failed, as the same request,
/// and for nothing already posted.
///
/// `#195 send-resilience`. The page retries a 207 on its own only when this says so, and tells
/// the reader a retry "cannot post it twice"; both rest on the part that failed — the one that
/// may have landed with its answer lost — going upstream again as the same words under the same
/// key. That is checked here rather than assumed, because the splitter does not promise it:
///
/// - **Nothing posted.** The remainder is the caller's own `text`, byte for byte, not the parts
///   joined back up. Sending it again is the same request, so it splits and is keyed exactly as
///   it was. (Joined parts carry any fence the splitter closed and reopened, and splitting THOSE
///   cuts somewhere else.)
/// - **Some posted.** The joined remainder has to split so that its FIRST part is exactly the
///   part that failed. It need not when a fence straddled a cut: the closing and reopening
///   markers this server added become ordinary text the second time, and the cut moves. The
///   parts after it were never attempted, so where they are cut posts nothing twice.
/// - **No part of the retry may repeat a part already posted.** Twins are counted afresh in
///   each request, so such a part would be keyed as its posted twin and silently collapse into
///   it — and the part that failed, if it is one, would not be keyed as it was.
/// - **A reply.** Only the first part of the first attempt answered the message; the remainder
///   sent again with the reply target makes its first part a different request. Not so for a
///   remainder continuing in the first part's thread (`#263 post-split-per-provider`): that goes
///   to the thread the 207 names, without the reply target, exactly as the part that failed did,
///   so the caller passes `replying` false for it.
///
/// `limit` is the one the post was cut to, and `defuse` whether it was defused as it was cut
/// ([`cut_post`]), so the remainder is cut the same way.
///
/// False here leaves the 207 to the reader, which is what every 207 was before keys existed.
fn unsent_remainder(
    text: &str,
    parts: &[String],
    index: usize,
    replying: bool,
    limit: &crate::chat::PostLimit,
    defuse: bool,
) -> (String, bool) {
    if index == 0 {
        return (text.to_owned(), true);
    }
    let unsent = parts[index..].join("");
    let again = cut_post(&unsent, limit, defuse).1;
    let resumable = !replying
        && again.first() == Some(&parts[index])
        && !again.iter().any(|part| parts[..index].contains(part));
    (unsent, resumable)
}

fn validate_thread_id(thread_id: &str) -> Result<(), OpError> {
    if thread_id.trim().is_empty()
        || thread_id.len() > 1024
        || thread_id.chars().any(char::is_control)
    {
        return Err(ChatError::Refused(
            "thread_id must be a non-empty thread identifier".to_owned(),
        )
        .into());
    }
    Ok(())
}

/// Attach to a channel's live feed. Read scope.
///
/// The reason this is here rather than in the handler is the allowlist. [`allowed`] is private to
/// this module on purpose — the module doc says both front doors go through it — and a stream is
/// the easiest thing on this server to leave accidentally open, so it goes through the same gate
/// as a fetch and gets the same refusal for a channel outside the configuration. Never a 200 with
/// an empty stream: that reads as "this channel is quiet" rather than "there is no such channel".
///
/// `after` is a resume point, taken from the caller's `Last-Event-ID`.
///
/// Not `async`, unlike everything else here: subscribing touches no network and no store, and
/// making it await nothing would be a promise about future cost that this does not have.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] for a channel outside the allowlist.
pub fn watch(
    state: &AppState,
    channel_id: &str,
    after: Option<&MessageId>,
) -> Result<(ChannelInfo, crate::live::Subscription), OpError> {
    let channel = configured(state, channel_id)?;
    let subscription = state.live.subscribe(&channel.id, after);
    Ok((channel, subscription))
}

/// One channel's inbox state, as far as THIS SERVER is concerned.
///
/// See [`crate::store::INBOX_NOTICE`]: nothing here comes from Discord and nothing here goes back
/// to it.
#[derive(Clone, Debug, serde::Serialize)]
pub struct InboxEntry {
    /// The channel, as configured here.
    pub channel: ChannelInfo,
    /// The newest message the owner has been shown, when this server has been told.
    pub last_read: Option<MessageId>,
    /// When the mark was set, in milliseconds since the Unix epoch.
    pub marked_at_ms: Option<i64>,
    /// The channel's read-mark epoch, to send back with the next mark so a forget made meanwhile
    /// is not undone (`#458 replication-c9-lattice-fixes`): 0 until the mark is first forgotten,
    /// and shown after a forget too, when there is no mark.
    pub read_epoch: i64,
}

/// Inbox state for every configured channel, in configuration order. Read scope.
///
/// Every configured channel appears, including the ones with no mark: "never marked" is a state
/// the interface has to be able to show, and an absent row would read as "no such channel". One
/// the owner took off his list does not, because to him it is no longer a channel he reads.
///
/// # Errors
///
/// [`OpError::Store`] when no store is configured, or the read fails.
pub async fn inbox(state: &AppState) -> Result<Vec<InboxEntry>, OpError> {
    let marks = state.store.read_marks().await?;
    let epochs = state.store.read_mark_epochs().await?;
    Ok(state
        .listed_configured_channels()
        .into_iter()
        .map(|channel| {
            let mark = marks.iter().find(|m| m.channel == channel.id);
            let read_epoch = epochs
                .iter()
                .find(|(id, _)| *id == channel.id)
                .map_or(0, |(_, epoch)| *epoch);
            InboxEntry {
                channel,
                last_read: mark.map(|m| m.last_read.clone()),
                marked_at_ms: mark.map(|m| m.marked_at_ms),
                read_epoch,
            }
        })
        .collect())
}

/// Move this server's read mark for one channel forward. Write scope.
///
/// **Write scope, and the reason is not that it touches Discord** — it does not, and cannot. It
/// mutates durable server state that another device will read back, which is a strictly larger
/// capability than any of the reads on this server, and the app already holds the write
/// token.
///
/// Goes through [`allowed`] like every other channel operation, so a snowflake outside the
/// configuration cannot be used to grow the store one row at a time. `if_epoch`, when given, is
/// the epoch of the mark the caller last saw: a forget made since moves the channel past it, and
/// the mark is then not applied (`#458 replication-c9-lattice-fixes`).
///
/// A system `upto` is a no-op that answers the standing mark (`#3453`), rather than a clamp to a
/// predecessor: the cursor shouldn't move past ordinary messages because a page sent a shown
/// envelope's id, and finding the last ordinary one would need a cache scan that guesses at what
/// the reader meant. The page can send that id instead. `thread_id`, the selected thread the
/// route receives, is checked before placement, since a cursor can't be taken back the way a
/// dismissal mark can be dropped on read; only an id with no thread named and no placement still
/// marks, as [`without_system_ids`] says. Upstream clearing is deliberately not this: the provider's
/// cursor is channel-wide, so suppressing that offer would only leave a badge for infrastructure.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] outside the allowlist; [`OpError::Store`] when no store is
/// configured, the id cannot be ordered, or the write fails.
pub async fn mark_read(
    state: &AppState,
    channel_id: &str,
    upto: &MessageId,
    thread_id: Option<&str>,
    if_epoch: Option<i64>,
) -> Result<(ChannelInfo, crate::store::ReadMarkChange), OpError> {
    let channel = allowed(state, channel_id).await?;
    // An id that can't be ordered keeps the store's own refusal, whatever
    // thread it might stand in.
    if upto.numeric().is_some() {
        let classification = resolved_classification(state, &channel.id, Writes::Store).await?;
        // The thread the route already receives decides first (`#3470`
        // cold review). A cursor has no second chance -- `mark_read_at`
        // is monotonic and nothing re-checks `last_read` on the way out,
        // unlike a dismissal mark the timed filter can drop later -- so
        // a shown envelope the copy can't place yet mustn't move it past
        // ordinary work just because placement failed.
        if thread_id.is_some_and(|thread| classification.is_system(thread))
            || classification.is_system_row(thread_id, upto.as_str())
            || without_system_ids(state, &channel.id, &classification, vec![upto.clone()])
                .await
                .is_empty()
        {
            let mark = state.store.read_mark(&channel.id).await?;
            let epoch = match &mark {
                Some(mark) => mark.epoch,
                // A forgotten mark still has an epoch, and the caller needs
                // it for the next mark it sends.
                None => state
                    .store
                    .read_mark_epochs()
                    .await?
                    .into_iter()
                    .find(|(id, _)| *id == channel.id)
                    .map_or(0, |(_, epoch)| epoch),
            };
            return Ok((
                channel,
                crate::store::ReadMarkChange {
                    applied: false,
                    mark,
                    epoch,
                },
            ));
        }
    }
    let change = state
        .store
        .mark_read_at(&channel.id, upto, if_epoch)
        .await?;
    Ok((channel, change))
}

/// Drop this server's read mark for one channel, making its whole window unread again. Write
/// scope.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] outside the allowlist; [`OpError::Store`] when there was no mark,
/// when no store is configured, or when the write fails.
pub async fn forget_read_mark(
    state: &AppState,
    channel_id: &str,
) -> Result<(ChannelInfo, i64), OpError> {
    let channel = allowed(state, channel_id).await?;
    let epoch = state.store.forget_read_mark(&channel.id).await?;
    Ok((channel, epoch))
}

// --- dealt-with marks: which messages the reader has finished with -------------------------------
//
// `#50 todo-view`. A long backlog of assistant messages is a to-do list in practice, and the
// provider has nowhere to write down which of them you have finished with. So this server writes
// it down — see `#61 unread-status` and the module documentation on `crate::store`: the overlay
// is OURS, there is no sync-in and no sync-back. The filtered listing that read it
// (`GET .../todo`) went with the page view in #1473 remove-server-todo-endpoint; what stays is
// the marks themselves and the acts that change them, which the timeline, page and agent reads
// still share. "Dealt with" is DECLARED and never derived — which is also why the question of
// which wins when the two disagree does not arise.

/// The channel's Done marks, or none where no store is configured
/// (`#3470`). An unavailable store isn't an error on a raw read: the
/// classifier is title-only there, and a server with no overlay really
/// does hold no marks, so answering none isn't a guess. A configured
/// store that can't answer still propagates. Writes and the inbox keep
/// refusing by name, since those are the overlay itself.
///
/// # Errors
///
/// The store's own error, when a configured store can't answer.
async fn dismissal_marks_or_none(
    state: &AppState,
    channel: &ChannelId,
) -> Result<Vec<crate::store::Dismissal>, OpError> {
    match state.store.dismissal_marks(channel).await {
        Ok(marks) => Ok(marks),
        Err(crate::store::StoreError::Unavailable(_)) => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

/// Which of `messages` the reader has archived.
///
/// Intersected with the window rather than returned whole: the store holds every dismissal the
/// channel has ever had, and a client only ever needs to grey the rows it is showing. Sending the
/// lot would grow without bound and say nothing the page could use.
///
/// `#50 todo-view`. The ordinary channel view dims these; until this existed it could not,
/// because nothing in the messages payload said which ones they were.
///
/// # Errors
///
/// [`OpError`] when the store cannot be read.
///
/// `#549 own-read-stored`: the owner's own messages this read is the first to meet, `caller`'s,
/// start read ([`crate::own_read::settle`]).
///
/// A system message has no mark here whatever the store holds (`#3453`), and neither does a
/// surfaced thread's message whose mark predates the surfacing, so a legacy one written before
/// its thread was classed drops on its way out rather than greying a shown envelope or coming
/// back when the owner joins. The
/// caller passes the classification it served the messages by where it has one, which keeps one
/// answer consistent across a request; a caller without one — the catchup fetch, an agent tool —
/// gets the messages classed here, so neither has to revisit this in its own slice.
pub async fn dismissed_within(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelId,
    messages: &[Message],
    classification: Option<&crate::classification::Classification>,
) -> Result<Vec<MessageId>, OpError> {
    let owned;
    let classification = match classification {
        Some(classification) => classification,
        None => {
            owned =
                classification_for_messages(state, channel, messages, Writes::for_caller(caller))
                    .await?;
            &owned
        }
    };
    // Classified before settling, and the fresh decisions are filtered
    // by the same view below, so a system id can't re-enter by id.
    //
    // Settled before the store's marks are read, too (`#3506
    // mobile-search-unread-only`). Settling first decides whatever the live
    // hub has queued, and where that queue holds these very messages — a
    // channel the server has just filled in the background, which is how a
    // search meets an old own message no read has met — it records their
    // marks and leaves nothing undecided for `settle` to answer. Marks read
    // first therefore missed them from both sides, and the answer called
    // the owner's own messages waiting. Reading the marks after keeps the
    // fresh decisions exempt from the timing filter below, since `with_own`
    // joins them to whatever that filter left.
    let mut own =
        crate::own_read::settle(state, caller, channel, messages, Some(classification)).await;
    let marks = dismissal_marks_or_none(state, channel).await?;
    own.retain(|id| {
        messages
            .iter()
            .find(|message| &message.id == id)
            .is_none_or(|message| !classification.is_system_message(message))
    });
    // The store's marks are timed first and this read's fresh own-read
    // decisions join afterwards. A fresh decision isn't a legacy mark
    // however the store's row is dated, and a read-scope caller writes no
    // row at all, so the exemption has to be by id rather than by instant.
    let dismissed = with_own(
        counting_mark_ids(marks_that_count(marks, messages, classification)),
        own,
    );
    Ok(dismissed_among(dismissed, messages))
}

/// `marks` without one that doesn't count for a message in `messages`
/// (`#3453`, [`crate::classification::Classification::mark_counts`]): any
/// mark on unsurfaced system traffic, and one written at or before its
/// thread surfaced. Marks naming nothing here stand untouched, instants and
/// all: placing those needs the cache, which only the timeline's reply list
/// pays for.
fn marks_that_count(
    marks: Vec<crate::store::Dismissal>,
    messages: &[Message],
    classification: &crate::classification::Classification,
) -> Vec<crate::store::Dismissal> {
    let placed: std::collections::HashMap<&str, Option<&str>> = messages
        .iter()
        .map(|message| {
            (
                message.id.as_str(),
                message.thread.as_ref().map(|thread| thread.id.as_str()),
            )
        })
        .collect();
    marks_that_count_placed(marks, &placed, classification)
}

/// [`marks_that_count`] for a caller holding bare rows rather than whole
/// messages, so layout doesn't clone a chunk's bodies to filter its marks.
fn marks_that_count_placed(
    marks: Vec<crate::store::Dismissal>,
    placed: &std::collections::HashMap<&str, Option<&str>>,
    classification: &crate::classification::Classification,
) -> Vec<crate::store::Dismissal> {
    if !classification.has_system_rows() {
        return marks;
    }
    marks
        .into_iter()
        .filter(|mark| match placed.get(mark.message.as_str()) {
            Some(thread) => classification.mark_counts(*thread, mark.message.as_str(), mark.at_ms),
            None => true,
        })
        .collect()
}

/// The ids of `marks`, in their order.
fn counting_mark_ids(marks: Vec<crate::store::Dismissal>) -> Vec<MessageId> {
    marks.into_iter().map(|mark| mark.message).collect()
}

/// The store's marks, newest first, with `own` among them: the messages a read's own first sight
/// decided read. `#549 own-read-stored`.
fn with_own(
    mut dismissed: Vec<MessageId>,
    own: std::collections::HashSet<MessageId>,
) -> Vec<MessageId> {
    if own.is_empty() {
        return dismissed;
    }
    let held: std::collections::HashSet<MessageId> = dismissed.iter().cloned().collect();
    dismissed.extend(own.into_iter().filter(|id| !held.contains(id)));
    dismissed.sort_by_key(|id| std::cmp::Reverse(id.numeric()));
    dismissed
}

/// The marks among `dismissed` that name one of `messages`, in `dismissed`'s order.
fn dismissed_among(dismissed: Vec<MessageId>, messages: &[Message]) -> Vec<MessageId> {
    let present: std::collections::HashSet<&str> =
        messages.iter().map(|message| message.id.as_str()).collect();
    dismissed
        .into_iter()
        .filter(|id| present.contains(id.as_str()))
        .collect()
}

/// One thread's layout from this server's own copy (`#2385 vibe-talk-thread-open-layout-first`,
/// [`crate::thread_layout`]): its record's reply count and one entry per reply it holds, newest
/// `limit` in thread order. Nothing here reads the chat service, inline or behind: a copy that
/// holds none of the thread, or may not answer for it, answers no entries.
///
/// A hidden thread answers that same empty layout (`#3453`), so knowing an id doesn't hand
/// anyone its reply ids, authors and sizes, or even confirm it exists. A root below the newest
/// stretch is looked up by id — the record names it even where bridge replies don't — so a long
/// title-only thread hides here too, while a root in a blocked scope or one the copy doesn't
/// hold leaves the thread as the store knows it. Held replies are checked for the owner as
/// well. Nothing here records a class, so a stale root costs one layout answer rather than a
/// sticky row, but a surfacing is noted in this process (`#3470`): the reply that proved it
/// may not stand in the copy on the next read.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] for a channel off the allowlist.
pub async fn thread_layout(
    state: &AppState,
    channel_id: &str,
    thread_id: &str,
    limit: usize,
    show_system: bool,
) -> Result<crate::contract::ThreadLayoutResponse, OpError> {
    let channel = allowed(state, channel_id).await?;
    let limit = limit.clamp(1, crate::thread_layout::MAX_LIMIT);
    let Some((record, rows)) = state
        .message_cache
        .thread_layout_rows(&channel.id, thread_id, limit)
        .await
    else {
        return Ok(crate::thread_layout::empty(channel.id, thread_id));
    };
    // The rows are observed before the store's answer is acted on, so a reply
    // of the owner's standing in them surfaces the thread here as it does on
    // the thread read beside this one. The store isn't written, and the
    // surfacing is noted in memory, as [`Writes::Memory`] says.
    let mut messages: Vec<Message> = rows.iter().map(|row| row.message.clone()).collect();
    let extra = record
        .as_ref()
        .and_then(|record| record.root_id.as_ref())
        .map(|root| (thread_id, root));
    let classification =
        classify_messages_with_held_roots(state, &channel.id, &mut messages, extra, Writes::Memory)
            .await?;
    if classification
        .excluded(show_system)
        .contains_thread(thread_id)
    {
        return Ok(crate::thread_layout::empty(channel.id, thread_id));
    }
    Ok(crate::thread_layout::answer(
        channel.id,
        thread_id,
        record.as_ref(),
        rows,
        limit,
    ))
}

/// One channel view's layout chunk from this server's own copy (`#2426` R5a,
/// [`crate::channel_layout`]): up to `limit` messages of `view` older than `before` (the newest
/// when `None`), newest first, each with its size and flags, and the view's counts. Nothing here
/// reads the chat service, inline or behind, and the store isn't written: the Done marks are read
/// as the store holds them (a timeline read's own-read settling is the timeline's), and the noise
/// rules decide as every read does. A surfacing this read derives is noted in this process,
/// though, so a deleted owner reply can't re-hide the thread (`#3470`). Transcripts are left out of rows and counts, and system
/// threads with their roots are too unless `show_system` (`#1608`, `#3453`). A copy that may not
/// answer for the view answers no entries and a null total.
///
/// The classification is the resolved one (`#3470`): the store's rows,
/// the copy's indexed title candidates and carried transcript classes,
/// and surfacing re-derived from held replies, without writing the store. That's
/// what makes layout and the timeline agree about a title or a trace
/// nobody has recorded, and about a store-less server, where this read
/// holds no rows for a page to teach it anything with.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] for a channel off the allowlist; [`OpError::UnknownMessage`] when
/// `before` names no message of the view (another channel's, a reply Main does not list, a
/// hidden thread's, or one the copy does not hold).
pub async fn channel_layout(
    state: &AppState,
    channel_id: &str,
    view: crate::threads::TimelineView,
    before: Option<String>,
    limit: usize,
    show_system: bool,
) -> Result<crate::contract::ChannelLayoutResponse, OpError> {
    let channel = allowed(state, channel_id).await?;
    let limit = limit.clamp(1, crate::channel_layout::MAX_LIMIT);
    let classification = resolved_classification(state, &channel.id, Writes::Memory).await?;
    let excluded = classification.excluded(show_system);
    let read = match state
        .message_cache
        .channel_layout(&channel.id, view, before, limit, excluded)
        .await
    {
        None => return Ok(crate::channel_layout::empty(channel.id, view)),
        Some(crate::cache::LayoutAnswer::NotInView) => return Err(OpError::UnknownMessage),
        Some(crate::cache::LayoutAnswer::Read(read)) => read,
    };
    // Timed against the rows in hand (`#3453`), so a legacy mark doesn't
    // reach the Done bit once its thread surfaces. The flags already
    // suppress Done while a thread is system; this is the surfaced half.
    let placed: std::collections::HashMap<&str, Option<&str>> = read
        .rows
        .iter()
        .map(|row| {
            (
                row.message.id.as_str(),
                row.message.thread.as_ref().map(|thread| thread.id.as_str()),
            )
        })
        .collect();
    let done: std::collections::HashSet<String> = marks_that_count_placed(
        dismissal_marks_or_none(state, &channel.id).await?,
        &placed,
        &classification,
    )
    .into_iter()
    .map(|mark| mark.message.0)
    .collect();
    let noise = noise_for(state, &channel.id, &classification).await;
    Ok(crate::channel_layout::answer(
        channel.id,
        view,
        &read,
        &crate::channel_layout::Marks {
            done: &done,
            noise: &noise,
            classification: &classification,
        },
    ))
}

/// The most Done marks one [`crate::contract::ReplyDismissals`] carries. `#222 unread-replies`.
///
/// A thousand ids is about twenty kilobytes before compression, on a newest read of Main and not on
/// a step back. Main's newest page is fifty rows; the marks from its oldest row up are what the
/// reader dealt with since then, which is a day or two of reading in a busy channel and well under
/// this. Past it the newest are kept and the list says where it starts, so what it does say is
/// still complete.
pub const MAX_REPLY_DISMISSALS: usize = 1_000;

/// The read state a timeline page carries: `dismissed` for its rows, and, when `replies` is asked
/// for, every mark from the page's oldest row up. ONE read of the store for both: it is the same
/// list, cut two ways. `#222 unread-replies`.
///
/// Legacy system marks drop out of both halves (`#3453`), a surfaced thread's pre-surfacing marks
/// included. The rows in hand place their own, and the reply list needs the cache for the rest,
/// since it's every mark from the oldest row up cut by position alone and a system reply that
/// isn't on the page — hidden rows aren't there to match against either — can't be recognised
/// from the page. Only marks that could appear get placed, and filtering happens before the cap,
/// so infrastructure never spends a place in the thousand or moves where the list says it starts.
/// An id the copy can't place stands, as a dismissal's does.
///
/// # Errors
///
/// [`OpError`] when the store cannot be read.
pub async fn timeline_read_state(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelId,
    messages: &[Message],
    replies: bool,
    classification: &crate::classification::Classification,
) -> Result<(Vec<MessageId>, Option<crate::contract::ReplyDismissals>), OpError> {
    // `#549 own-read-stored`: the owner's own messages this read is the first to meet start read.
    let mut own =
        crate::own_read::settle(state, caller, channel, messages, Some(classification)).await;
    // Fresh decisions get the same filter `dismissed_within` applies, so a
    // system id can't re-enter this answer by id (`#3470` cold review).
    own.retain(|id| {
        messages
            .iter()
            .find(|message| &message.id == id)
            .is_none_or(|message| !classification.is_system_message(message))
    });
    let mut marks = marks_that_count(
        dismissal_marks_or_none(state, channel).await?,
        messages,
        classification,
    );
    if replies && classification.has_system_rows() {
        if let Some(oldest) = messages.iter().filter_map(|m| m.id.numeric()).min() {
            let present: std::collections::HashSet<&str> =
                messages.iter().map(|message| message.id.as_str()).collect();
            let (candidates, rest): (Vec<crate::store::Dismissal>, Vec<crate::store::Dismissal>) =
                marks.into_iter().partition(|mark| {
                    !present.contains(mark.message.as_str())
                        && mark.message.numeric().is_some_and(|at| at >= oldest)
                });
            let ids: Vec<MessageId> = candidates.iter().map(|mark| mark.message.clone()).collect();
            let threads = placed_threads(state, channel, &ids).await;
            let mut kept: Vec<crate::store::Dismissal> = candidates
                .into_iter()
                .filter(|mark| {
                    classification.mark_counts(
                        threads
                            .get(mark.message.as_str())
                            .and_then(Option::as_deref),
                        mark.message.as_str(),
                        mark.at_ms,
                    )
                })
                .collect();
            kept.extend(rest);
            // `reply_dismissals` orders by position itself, and
            // `dismissed_among` keeps whatever order it's given for rows
            // that are all in `rest`, so rejoining can't reorder a page.
            marks = kept;
        }
    }
    // Fresh own-read decisions join after the timed filter, as in
    // [`dismissed_within`].
    let dismissed = with_own(counting_mark_ids(marks), own);
    let from_up = if replies {
        reply_dismissals(&dismissed, messages)
    } else {
        None
    };
    Ok((dismissed_among(dismissed, messages), from_up))
}

/// Every mark at or after the oldest of `messages`, newest first, capped at
/// [`MAX_REPLY_DISMISSALS`]. `#222 unread-replies`.
///
/// `None` when no message has a position — an empty page, or ids that are not numbers, which the
/// store could never have marked anyway. Each mark is ordered by its own position, not by the
/// order the store answered in: the list is complete from `from` up only if nothing above `from`
/// was cut, and that is a statement about positions.
#[must_use]
pub fn reply_dismissals(
    dismissed: &[MessageId],
    messages: &[Message],
) -> Option<crate::contract::ReplyDismissals> {
    let oldest = messages
        .iter()
        .filter_map(|message| message.id.numeric().map(|at| (at, &message.id)))
        .min_by_key(|(at, _)| *at)?;
    let mut above: Vec<(u64, &MessageId)> = dismissed
        .iter()
        .filter_map(|id| id.numeric().map(|at| (at, id)))
        .filter(|(at, _)| *at >= oldest.0)
        .collect();
    above.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    let from = if above.len() > MAX_REPLY_DISMISSALS {
        above.truncate(MAX_REPLY_DISMISSALS);
        // The oldest mark kept: everything above it is kept, so the list is complete from there.
        above
            .last()
            .map_or_else(|| oldest.1.clone(), |(_, id)| (*id).clone())
    } else {
        oldest.1.clone()
    };
    Some(crate::contract::ReplyDismissals {
        from,
        messages: above.into_iter().map(|(_, id)| id.clone()).collect(),
    })
}

// --- the Discuss window: what one catch-up read covers --------------------------------------
//
// `catchup-side-agent`. The fetch half of the endpoint, kept apart from the model call so the
// windowing and the read partition are testable without a backend (or the context builder).

/// What one window request reads: a channel view, or one whole thread in a
/// channel (`#3451 summary-shared-homes`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatchupScope<'a> {
    /// A channel's newest messages in `view`. Only
    /// [`crate::threads::TimelineView::Main`] walks Main alone; anything else
    /// is composed flat, as the fetch has always treated its channel callers.
    Channel {
        /// The configured channel, by id.
        channel_id: &'a str,
        /// Which view of it to read.
        view: crate::threads::TimelineView,
    },
    /// One whole thread, whatever view the caller is showing it from.
    Thread {
        /// The configured channel the thread belongs to, by id.
        channel_id: &'a str,
        /// The thread to cover whole.
        thread_id: &'a str,
    },
}

impl<'a> CatchupScope<'a> {
    /// The scope a Discuss-shaped caller names, where a thread wins over the
    /// view beside it — the rule the old `(view, thread_id)` pair carried
    /// implicitly, now said once.
    #[must_use]
    pub fn view_or_thread(
        channel_id: &'a str,
        view: crate::threads::TimelineView,
        thread_id: Option<&'a str>,
    ) -> Self {
        match thread_id {
            Some(thread_id) => Self::Thread {
                channel_id,
                thread_id,
            },
            None => Self::Channel { channel_id, view },
        }
    }

    fn channel_id(self) -> &'a str {
        match self {
            Self::Channel { channel_id, .. } | Self::Thread { channel_id, .. } => channel_id,
        }
    }
}

/// A half-open period, `[from_ms, until_ms)` in provider time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CatchupPeriod {
    /// The first instant the period covers.
    pub from_ms: i64,
    /// The first instant it doesn't.
    pub until_ms: i64,
}

impl CatchupPeriod {
    fn contains(self, at_ms: i64) -> bool {
        at_ms >= self.from_ms && at_ms < self.until_ms
    }
}

/// One window request (`#3451 summary-shared-homes`): the scope, an optional
/// period, the panel's optional bounds, a message limit and a fill policy.
///
/// Every Discuss, Daily, WTF? and staleness read enters windowing through
/// this, so no caller filters a fetched window down to what it asked for or
/// guesses at the coverage the fetch already knows. A caller chooses policy
/// here; what it does with the window afterwards — a delta against a saved
/// summary, scored retrieval hits, Daily's chunks — stays its own.
///
/// The bounds apply in one order, and it's the order the separate caller
/// filters had: the limit caps the newest visible messages first, the period
/// keeps `[from_ms, until_ms)` and drops a message with no readable time,
/// `since_ms` then keeps what stands at or after it (a timeless message
/// survives that bound, as the panel's retain always had it), and
/// `message_ids` finally keeps exactly the named set. A period therefore
/// never reaches further back than the limit allowed, however much of the
/// capped window fell after `until_ms`.
#[derive(Clone, Copy, Debug)]
pub struct CatchupWindowRequest<'a> {
    /// The channel view or whole thread to read.
    pub scope: CatchupScope<'a>,
    /// The period the window covers, where the caller thinks in periods.
    pub period: Option<CatchupPeriod>,
    /// Only messages at or after this instant: the panel's "last N unread
    /// since HH:MM" bound (`discuss-summarize-button`).
    pub since_ms: Option<i64>,
    /// Only these messages, named exactly (`#1843`): the scope's uncovered
    /// set, which need not be contiguous.
    pub message_ids: Option<&'a [MessageId]>,
    /// How many visible messages a channel window holds at most. A whole
    /// thread ignores it and walks to [`MAX_RECAP_MESSAGES`] instead, which
    /// is why a preview of a long thread isn't cut to the channel window.
    pub limit: usize,
    /// How far a thread read may go past the held copy. Channel scopes never
    /// fill whatever this says: they keep the `#1348 discuss-cache-only` rule
    /// whole, and no provider call enters a display path through here.
    pub fill: CatchupFill,
}

impl<'a> CatchupWindowRequest<'a> {
    /// A cache-only window of `scope`, capped at `limit` visible messages.
    #[must_use]
    pub fn new(scope: CatchupScope<'a>, limit: usize) -> Self {
        Self {
            scope,
            period: None,
            since_ms: None,
            message_ids: None,
            limit,
            fill: CatchupFill::CacheOnly,
        }
    }

    /// A cache-only channel window: `view` of `channel_id`, newest `limit`.
    #[must_use]
    pub fn channel(channel_id: &'a str, view: crate::threads::TimelineView, limit: usize) -> Self {
        Self::new(CatchupScope::Channel { channel_id, view }, limit)
    }

    /// A cache-only whole-thread window. The thread walks to the recap bound
    /// rather than `limit`; the number rides along because callers name their
    /// ordinary window either way.
    #[must_use]
    pub fn thread(channel_id: &'a str, thread_id: &'a str, limit: usize) -> Self {
        Self::new(
            CatchupScope::Thread {
                channel_id,
                thread_id,
            },
            limit,
        )
    }

    /// The scope a Discuss-shaped caller names — a thread where one is named,
    /// else `view` of the channel — capped at `limit` and cache-only.
    #[must_use]
    pub fn view_or_thread(
        channel_id: &'a str,
        view: crate::threads::TimelineView,
        thread_id: Option<&'a str>,
        limit: usize,
    ) -> Self {
        Self::new(
            CatchupScope::view_or_thread(channel_id, view, thread_id),
            limit,
        )
    }

    /// This request with `fill` as its thread fill policy.
    #[must_use]
    pub fn with_fill(mut self, fill: CatchupFill) -> Self {
        self.fill = fill;
        self
    }

    /// This request covering `period`.
    #[must_use]
    pub fn in_period(mut self, period: CatchupPeriod) -> Self {
        self.period = Some(period);
        self
    }

    /// This request under the panel's bounds, either or both absent.
    #[must_use]
    pub fn bounded(mut self, since_ms: Option<i64>, message_ids: Option<&'a [MessageId]>) -> Self {
        self.since_ms = since_ms;
        self.message_ids = message_ids;
        self
    }
}

/// One reason a window may stand short of what was asked for.
///
/// The fetch returns every reason it found rather than one boolean, because
/// the old boolean meant less than its name suggested: reaching the message
/// limit and exhausting [`MAX_RECAP_PAGES`] both left it false, which is
/// exactly why Daily used to recompute truncation from the fetch's leavings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatchupTruncationReason {
    /// The cache walk couldn't prove what stands below what it held — no
    /// creation time on the oldest row, or no provable answer from the file.
    /// Holding nothing at all isn't this, and neither is a walk that reached
    /// its target or a bound of its own.
    CacheWalkUnproven,
    /// A real bound stopped the cache walk (`#3467` cold review):
    /// [`MAX_RECAP_MESSAGES`] raw rows or [`MAX_RECAP_PAGES`] steps back,
    /// with more standing below, or a whole thread's ceiling cut it to
    /// [`MAX_RECAP_MESSAGES`] clean messages. The channel walk earns this
    /// only where the bound arrived before the clean window reached its
    /// target — a window that filled wasn't cut by whatever the walk
    /// didn't read — while a thread Flat opened whole earns it whenever
    /// the bound is what ended it, since replies below it may belong in
    /// the window however full Main made it look. A thread scope is that
    /// second case rather than the first, because it ignores the caller's
    /// limit precisely because it was asked for whole: clean messages past
    /// the ceiling earn it where the final cap cuts them, whichever of the
    /// cache or a completed fill brought them, and exactly the ceiling
    /// earns it where the walk hadn't reached an end that proved it whole.
    /// A thread the copy exhausted at exactly the ceiling doesn't, since
    /// that one really is whole. Before this reason existed, both shapes
    /// answered
    /// `truncated: false` over a window nobody had finished reading.
    CacheWalkBound,
    /// A thread fill was asked for and the window still doesn't reach the
    /// thread's start: a `Step` answering what is held while one page goes
    /// behind it, an empty copy that proves nothing, or an `All` walk whose
    /// last provider page still had more behind it.
    ThreadFillIncomplete,
    /// Filling a thread stopped on a refused or failed read, a back-off, or
    /// nowhere for a page to land. [`CatchupFetch::fetch_blocked`] carries
    /// the same fact for the page's contract.
    ThreadFillBlocked,
    /// A period fetch filled its message limit and its first in-period
    /// message stands after the period's start, under Daily's rule as it has
    /// always stood. That rule doesn't ask whether the fetch reached back
    /// before the period, so a full fetch that comfortably covers the period
    /// still carries this reason unless a message lands exactly on the
    /// boundary. It's preserved rather than fixed here, because changing
    /// what a saved window claims is its own decision.
    PeriodMessageLimit,
    /// The caller kept only its newest chunks under a model-call cap. The
    /// fetch never sets this — chunking is prompt policy — but the reason
    /// composes with the fetch's own through [`CatchupTruncation::add`]
    /// instead of a second boolean the caller ORs in.
    ChunkCap,
}

/// Why a window may be short, as the reasons themselves.
///
/// [`CatchupTruncation::is_truncated`] is the saved window's boolean, derived
/// in the one place that knows what the reasons mean.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CatchupTruncation {
    reasons: Vec<CatchupTruncationReason>,
}

impl CatchupTruncation {
    /// Whether anything cut the window short of what was asked for.
    #[must_use]
    pub fn is_truncated(&self) -> bool {
        !self.reasons.is_empty()
    }

    /// The reasons, in the order they were found.
    #[must_use]
    pub fn reasons(&self) -> &[CatchupTruncationReason] {
        &self.reasons
    }

    /// Whether `reason` is among them.
    #[must_use]
    pub fn contains(&self, reason: CatchupTruncationReason) -> bool {
        self.reasons.contains(&reason)
    }

    /// Add `reason`, once. Daily adds [`CatchupTruncationReason::ChunkCap`]
    /// this way, so its saved window, prompt note and metric all read one
    /// truncation rather than a fetch answer patched with a local flag.
    pub fn add(&mut self, reason: CatchupTruncationReason) {
        if !self.contains(reason) {
            self.reasons.push(reason);
        }
    }
}

/// What a period fetch knows about its period beyond the messages: the cache
/// coverage facts, and the noise that fell inside the period. Both used to be
/// the caller's to re-derive — a separate coverage call, and a filter over
/// every hidden placeholder's time — so both come back with the fetch now.
#[derive(Clone, Debug)]
pub struct CatchupPeriodFacts {
    /// Main coverage facts for the channel. They don't prove quiet: a
    /// scheduler's period ends now, quiet polls write no head check, and
    /// thread replies aren't in Main. `#3458` owns a vouched observation.
    pub coverage: crate::understanding::Coverage,
    /// Hidden placeholders whose provider time falls in the period. Noise
    /// is counted before the message limit cuts the visible window, as
    /// [`CatchupFetch::noise_hidden`] is, so this can name placeholders in
    /// stretches the limit didn't leave messages from.
    pub noise_hidden: usize,
}

/// One Discuss read's window, fetched and partitioned.
#[derive(Clone, Debug)]
pub struct CatchupFetch {
    /// The channel read, as configured here.
    pub channel: ChannelInfo,
    /// The window's messages, oldest first, placeholders and unsurfaced
    /// system traffic excluded, bridge warnings kept, and the request's
    /// period and bounds already applied.
    pub messages: Vec<Message>,
    /// Which of `messages` count as read (dismissed, his own settled read, or a bridge warning).
    pub read: std::collections::HashSet<MessageId>,
    /// Everything that may have cut the window short of what was asked for.
    pub truncation: CatchupTruncation,
    /// Placeholders the owner's rules call read, hidden from `messages` and
    /// counted here over the whole walk, before the limit and any period cut
    /// it. A saved daily window carries this number, not its period's.
    pub noise_hidden: usize,
    /// System messages inside the request's bounds, excluded from
    /// `messages` and counted here (`#3467`). Bounds-aware — the period,
    /// `since_ms` and any named ids all narrow it, under the same rules
    /// that cut the window — and counted before the message limit, unlike
    /// `noise_hidden` above, which counts the whole walk. Daily therefore
    /// never claims a definition exchange from outside its day, and a
    /// capped window still names the infrastructure its limit didn't
    /// leave room to show. The walk's own bound still applies, as it does
    /// to placeholders: traffic the cache walk never reached isn't
    /// counted, because nothing here saw it.
    pub system_hidden: usize,
    /// The classification the window was cleaned by (`#3467`), carried so
    /// a citation the cache resolves outside the window answers to the
    /// same view — fill evidence included — rather than a second
    /// resolution that could disagree with the gate.
    pub classification: crate::classification::Classification,
    /// The period's coverage and noise, where the request named a period.
    pub period: Option<CatchupPeriodFacts>,
    /// Whether filling a thread's missing older pages stopped on a refused or
    /// failed timeline read (`#1761`): the window then covers only what is held,
    /// and `truncation` says older messages exist outside it.
    pub fetch_blocked: bool,
    /// Whether one missing page is being fetched behind this answer
    /// (`#3202 vibe-talk-discuss-preview-cache-only`): the window is what
    /// is held now, and a later preview holds more where that page lands.
    pub fetch_pending: bool,
}

impl CatchupFetch {
    /// Whether the window may stand short of what was asked for: the saved
    /// window's boolean, from [`CatchupFetch::truncation`]'s reasons.
    #[must_use]
    pub fn truncated(&self) -> bool {
        self.truncation.is_truncated()
    }
}

/// How far a Discuss thread read may go past the held copy (`#1761`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatchupFill {
    /// The held copy alone, as `#1348 discuss-cache-only` shipped.
    CacheOnly,
    /// One paced page toward the thread's start, fetched behind the held
    /// answer (`#3202`): the panel polls this so the owner watches the
    /// held count grow, and no preview ever waits on the provider.
    Step,
    /// Paced timeline pages until the thread's start (or a bound refuses).
    All,
}

/// Fetch the window one [`CatchupWindowRequest`] covers
/// (`#3451 summary-shared-homes`): a channel's newest messages in its view
/// ([`crate::threads::TimelineView::Flat`] or
/// [`crate::threads::TimelineView::Main`]), or one whole thread, with the
/// request's period and bounds applied here and every truncation reason
/// returned with the window.
///
/// CACHE ONLY (`#1348 discuss-cache-only`, the owner's hard rule), a thread
/// fill aside: the window comes from this server's message cache alone — the
/// newest held page ([`crate::cache::sink::Sink::stale_timeline`]), then
/// steps back from the file ([`crate::cache::sink::Sink::held_below`]) inside
/// the recap bounds — and no provider call is made or begun behind the
/// answer. What the cache does not hold is not fetched: the walk stops there
/// with [`CatchupTruncationReason::CacheWalkUnproven`] among the reasons (or
/// an empty window when it holds nothing of the view), and the answer says
/// what it covers. Noise is counted and left out, as in [`recap`]; the read
/// set is [`dismissed_within`]'s, the same source of truth as the page.
///
/// System traffic never enters the window (`#3467`), whatever the request
/// names: no field here can ask for it, a thread scope naming a weekly
/// thread and message ids naming its envelope included. One gate beside
/// the placeholder drop, before the message cap, is the whole of it, so
/// the summary, its citations, the answer packet, the warm-up and the
/// metric's denominators all read a window that's already clean rather
/// than each remembering a filter. The gate stands before the walk's cap
/// as well as the final one (`#3467` cold review): the walk cleans each
/// page it reads — placeholders and system traffic alike, and for Flat
/// the threads that page rooted — and keeps stepping back until the
/// clean window reaches its target, the copy runs out, or a real bound
/// stops it with [`CatchupTruncationReason::CacheWalkBound`] saying so.
/// A whole thread's [`MAX_RECAP_MESSAGES`] is a ceiling rather than a
/// target anybody asked for, so it says the same where the ceiling cuts
/// the thread — at the final cap, which a fill that reached the start
/// can't clear the way it clears the walk's reasons, and in the loop
/// where the clean count lands exactly on the ceiling before the copy
/// proved it whole. A thread exhausted at exactly the ceiling claims
/// nothing, because nothing cut it.
/// A read whose first page already fills the window still reads one
/// page, because the walk only ever pays for the pages the clean count
/// left it short. The classification is the resolved
/// one the raw surfaces ask, taught what this walk holds — a thread
/// detail from its held root, the hub's copies and any fill page's
/// summaries, a channel window from the roots the hub alone holds — with
/// partial push texts teaching nothing, as everywhere. A thread the
/// owner has joined is ordinary and stands whole. Transcripts aren't
/// touched: they were never excluded here, which is exactly why system
/// needed its own gate rather than a copied retain, and deciding what a
/// summary owes a trace is its own question.
///
/// A thread fill (`#1761 vibe-talk-discuss-99-message-cap`) applies to a
/// whole thread and nothing else. When the held walk stops short of the
/// thread's start (or holds nothing of it), the missing older pages come
/// through the ordinary paced timeline read — the same rate-budgeted path
/// every page read takes — until the thread's start, the [`MAX_RECAP_PAGES`]
/// bound, or a refused read. `Step` never reads in the request (`#3202`):
/// what is held answers at once, one page is fetched behind it under the
/// view's backward claim, and `fetch_pending` (or `fetch_blocked`, backed off
/// or with nowhere for a page to land) says which. Explicit `All` — a
/// Summarize press — fetches to the start in band, as it always has. A
/// refused or failed page never fails the read: what is held still answers.
/// Channel scopes never fill whatever the request says, so no provider call
/// enters a display path through this function.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] outside the allowlist, or [`OpError::Store`] when the read
/// set cannot be read. A cache that holds nothing is an empty window, never an error.
pub async fn catchup_fetch(
    state: &AppState,
    caller: crate::auth::Scope,
    request: CatchupWindowRequest<'_>,
) -> Result<CatchupFetch, OpError> {
    use crate::threads::TimelineView;
    let channel_id = request.scope.channel_id();
    let channel = allowed(state, channel_id).await?;
    let (view, thread_id) = match request.scope {
        CatchupScope::Channel { view, .. } => (view, None),
        CatchupScope::Thread { thread_id, .. } => (TimelineView::Thread, Some(thread_id)),
    };
    let whole_thread = thread_id.is_some();
    let target = if whole_thread {
        MAX_RECAP_MESSAGES
    } else {
        request.limit.max(1)
    };
    // The cache alone: each scope's newest held page, then steps back from the file.
    // Neither read calls the provider, and neither begins a refresh behind the answer —
    // what the cache lacks (an unrouted channel, a thread nobody has opened) is an empty
    // or short window, never a fetch. The sink's own gates (an open
    // cache, a verified route) decide what stands. Flat is composed as the cache holds it: Main's walk, plus the
    // held replies of every thread rooted in it (the cache has no Flat scope of its own
    // on most shapes).
    //
    // The walk decides whether to step back from the clean window, not
    // the raw rows (`#3467` cold review). It used to take the newest
    // `MAX_PAGE` rows and stop wherever those rows filled the target, so
    // infrastructure and placeholders in that first page had already
    // spent part of the window before classification ran: a limit of 99
    // could answer the same 98 messages as a limit of 98, and the period
    // form dropped ordinary messages the copy held while still saying it
    // wasn't truncated. Now each page is taught to the one classification
    // before the walk asks how much stands — for Flat, the threads that
    // page rooted ride in the same batch, so a root a weekly thread
    // crowded out of the first page brings its replies, however new they
    // are, once a step back reaches it. The walk keeps going until the
    // clean count reaches `target`, the copy is exhausted or stops
    // proving itself, or a bound ends it. Reading the full 2,000 rows
    // under every small read would also be correct, but a window its
    // first page already fills shouldn't pay for twenty pages and every
    // thread rooted in them.
    //
    // The classification is one resolved view for the whole walk, taught
    // a page at a time. Its base is the store plus the copy's snapshot —
    // title candidates, forum names, carried classes and joins — and the
    // teaching is the raw surfaces' own: a thread detail may reach
    // neither its root nor the owner's reply, so its held root, thread
    // record and the hub's copies count, while a channel window asks the
    // hub for the roots only it holds. Surfacing runs with every batch,
    // so a thread the owner joined below this window still stands
    // ordinary. The clean count is taken over everything held so far
    // each time, rather than added up per page, because a later page can
    // class or surface a thread an earlier one already counted.
    let writes = Writes::for_caller(caller);
    let mut classification = classification_base(state, &channel.id, writes).await?;
    let noise_base = crate::noise::filter_for(state, &channel.id).await;
    let flat = !whole_thread && view != TimelineView::Main;
    let mut scope = CatchupWalk::start(
        state,
        &channel.id,
        if whole_thread {
            TimelineView::Thread
        } else {
            TimelineView::Main
        },
        thread_id,
    )
    .await;
    let mut held: Vec<Message> = Vec::new();
    let mut opened: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut truncation = CatchupTruncation::default();
    // The scope's own unproven end, kept apart from the reasons a Flat
    // thread brought: a thread fill answers to the thread it was asked
    // for, and nothing else starts one.
    let mut scope_unproven = false;
    let mut batch = scope.held().to_vec();
    loop {
        let mut fresh = batch;
        if flat {
            let roots: Vec<String> = fresh
                .iter()
                .filter_map(|message| message.thread.as_ref())
                .filter(|thread| thread.is_root && opened.insert(thread.id.clone()))
                .map(|thread| thread.id.clone())
                .collect();
            for root in roots {
                let (replies, end) =
                    catchup_walk_whole(state, &channel.id, TimelineView::Thread, Some(&root)).await;
                // Flat asks for this thread whole, so however it ended
                // short of its start belongs in the answer: replies
                // below a bound or an unproven step may be newer than
                // work Main already put in the window.
                record_walk_end(&mut truncation, end);
                fresh.extend(replies);
            }
        }
        held.extend(fresh.iter().cloned());
        held.sort_by_key(|message| (message.created_ms().unwrap_or(i64::MAX), message.id.clone()));
        held.dedup_by(|next, kept| next.id == kept.id);
        // Teaching a batch alone would let a remembered hub copy win
        // over a copy an earlier page read just now, which is the
        // in-hand rule the raw surfaces keep. A thread detail consults
        // the hub for the whole thread, so it is taught everything held
        // so far; a channel page only asks the hub for roots its replies
        // name, so the roots earlier pages already brought ride beside
        // this batch and nothing else has to.
        let evidence = if whole_thread {
            held.clone()
        } else {
            let in_hand: std::collections::HashSet<&str> =
                fresh.iter().map(|message| message.id.as_str()).collect();
            let roots: std::collections::HashSet<String> = fresh
                .iter()
                .filter_map(|message| {
                    message
                        .thread
                        .as_ref()
                        .and_then(|thread| thread.root_message_id.as_ref())
                })
                .filter(|root| !in_hand.contains(root.as_str()))
                .map(|root| root.as_str().to_owned())
                .collect();
            let mut evidence = fresh;
            evidence.extend(
                held.iter()
                    .filter(|message| roots.contains(message.id.as_str()))
                    .cloned(),
            );
            evidence
        };
        teach_catchup_page(
            state,
            &channel.id,
            &mut classification,
            thread_id,
            &crate::threads::TimelinePage {
                messages: evidence,
                ..crate::threads::TimelinePage::default()
            },
            writes,
        )
        .await?;
        let clean = clean_catchup_count(&held, &classification, &noise_base);
        // A channel that reached its target wasn't cut, since the target
        // is the limit somebody asked for, and clean messages past a whole
        // thread's ceiling belong to the final cap below, which is the one
        // place a fill's excess also arrives. Exactly the ceiling still
        // owes the walk's end, though, because the cap won't see an excess
        // there: an exhausted thread really is whole, and no end at all
        // means the ceiling is what stops the walk (`#3467` delta review).
        // Those are the only two shapes here. The stepper records
        // `Unproven` only on a step that brought nothing, and the loop
        // breaks on that empty step, so a count that lands on the ceiling
        // never carries an unproven end and doesn't preserve a fill
        // either: a thread the copy holds whole but hasn't proved, root
        // included, names the bound at exactly the ceiling, and no fill
        // starts from there. That's what a ceiling on local work means,
        // since a fill doesn't walk past it.
        if clean > target || (clean == target && !whole_thread) {
            break;
        }
        if let Some(end) = scope.end() {
            scope_unproven = end == CatchupWalkEnd::Unproven;
            record_walk_end(&mut truncation, end);
            break;
        }
        if clean == target {
            // No end: the last page said `has_more`, which doesn't prove
            // rows stand below, since the cache says it for an unproven
            // suffix and for a full page with nothing more held. What it
            // does mean is that the copy hasn't proved the thread whole,
            // and the ceiling stopped the walk before it could ask.
            truncation.add(CatchupTruncationReason::CacheWalkBound);
            break;
        }
        if scope.bound_reached() {
            // The bound, not the target, is what stopped this walk, and
            // the period rule below can't say so: it only fires where
            // the cleaned fetch filled its limit.
            truncation.add(CatchupTruncationReason::CacheWalkBound);
            break;
        }
        batch = scope.step(state, &channel.id).await;
        if batch.is_empty() {
            if let Some(end) = scope.end() {
                scope_unproven = end == CatchupWalkEnd::Unproven;
                record_walk_end(&mut truncation, end);
            }
            break;
        }
    }
    // `#1761`: a whole-thread read whose held walk stopped short of the start
    // (or holds nothing) fetches its missing older pages. Only an unproven
    // walk or an empty copy starts one: a bound is the walk's own limit
    // on local work, and a fill that walked the provider past it would
    // make the bound a suggestion. `#3202`: a `Step`
    // fetches none of them here — one page goes behind the held answer
    // ([`spawn_discuss_preview_page`]) — where explicit `All` walks the
    // ordinary timeline read in band to the start.
    let mut fetch_blocked = false;
    let mut fetch_pending = false;
    // What a fill page proved beyond its messages (`#3467`): the summaries
    // a forum thread's held name stands in, what the provider counted
    // from, and which rows nobody proved whole. Dropping them here was
    // how a cold-cache forum thread could fill whole and still read as
    // conversation, since its root's own text isn't the title.
    let mut fill_pages: Vec<crate::threads::TimelinePage> = Vec::new();
    if whole_thread && request.fill == CatchupFill::Step && (scope_unproven || held.is_empty()) {
        // An empty copy proves nothing about the thread, so its window is
        // cut short of what was asked for however the step ends.
        truncation.add(CatchupTruncationReason::ThreadFillIncomplete);
        if let Some(thread_id) = thread_id {
            (fetch_pending, fetch_blocked) =
                spawn_discuss_preview_page(state, caller, &channel.id, thread_id, &held);
        }
        if fetch_blocked {
            truncation.add(CatchupTruncationReason::ThreadFillBlocked);
        }
    } else if whole_thread
        && request.fill == CatchupFill::All
        && (scope_unproven || held.is_empty())
    {
        let mut steps = MAX_RECAP_PAGES;
        while steps > 0 {
            steps -= 1;
            let before = held
                .iter()
                .min_by_key(|message| {
                    (message.created_ms().unwrap_or(i64::MAX), message.id.clone())
                })
                .map(|message| message.id.as_str().to_owned());
            let page_request = crate::threads::TimelineRequest {
                view: TimelineView::Thread,
                thread_id: thread_id.map(str::to_owned),
                before,
                after: None,
                limit: MAX_PAGE,
            };
            match timeline(state, caller, channel_id, &page_request).await {
                Ok((_, mut page)) => {
                    let more = page.has_more;
                    let empty_page = page.messages.is_empty();
                    // A row the copy already held whole isn't partial
                    // because a served copy of it was: the dedup below
                    // keeps the held one, and teaching skips by id.
                    let held_ids: std::collections::HashSet<&str> =
                        held.iter().map(|message| message.id.as_str()).collect();
                    page.partial.retain(|id| !held_ids.contains(id.as_str()));
                    held.extend(page.messages.iter().cloned());
                    fill_pages.push(page);
                    held.sort_by_key(|message| {
                        (message.created_ms().unwrap_or(i64::MAX), message.id.clone())
                    });
                    held.dedup_by(|next, kept| next.id == kept.id);
                    // A page that reaches the start settles every reason the
                    // walk and the fill had, as the old `truncated = more`
                    // did. One with more behind it leaves the fill incomplete
                    // beside whatever stopped the cache walk.
                    if more {
                        truncation.add(CatchupTruncationReason::ThreadFillIncomplete);
                    } else {
                        truncation = CatchupTruncation::default();
                    }
                    if !more || empty_page {
                        break;
                    }
                }
                Err(_) => {
                    fetch_blocked = true;
                    truncation.add(CatchupTruncationReason::ThreadFillBlocked);
                    break;
                }
            }
        }
    }
    // Pages arrive newest first, each oldest-first within itself; one sort puts the whole
    // window oldest-first however the walk was paged, as in `recap`.
    held.sort_by_key(|message| (message.created_ms().unwrap_or(i64::MAX), message.id.clone()));
    held.dedup_by(|next, kept| next.id == kept.id);
    // A fill page can prove what no cache page could (`#3467`), so the
    // whole held window is taught again with its summaries beside the
    // messages, counted threads and partial ids included: a cold
    // cache's forum name stands nowhere else, and the hub copies a
    // thread detail consults have to be judged against everything in
    // hand rather than the fill alone. Where nothing filled, the batches
    // above already taught the classification everything the walk holds.
    if !fill_pages.is_empty() {
        let evidence = crate::threads::TimelinePage {
            messages: held.clone(),
            threads: fill_pages
                .iter()
                .flat_map(|page| page.threads.iter().chain(page.thread.iter()))
                .cloned()
                .collect(),
            counted_threads: fill_pages
                .iter()
                .any(|page| page.counted_threads.is_some())
                .then(|| {
                    fill_pages
                        .iter()
                        .flat_map(|page| page.counted_threads.iter().flatten())
                        .cloned()
                        .collect()
                }),
            partial: fill_pages
                .iter()
                .flat_map(|page| page.partial.iter())
                .cloned()
                .collect(),
            ..crate::threads::TimelinePage::default()
        };
        teach_catchup_page(
            state,
            &channel.id,
            &mut classification,
            thread_id,
            &evidence,
            writes,
        )
        .await?;
    }
    // Held messages arrive unstamped and unmarked, as the cache holds them: stamp and mark
    // them as every served answer's are, before anything downstream prints their fields.
    // The classification stamps first and noise reads the taught view, so
    // a placeholder in a thread this walk surfaced counts as one and a
    // "Working…" inside infrastructure takes no noise kind at all.
    stamp(state, &mut held);
    classification.stamp_messages(&mut held);
    noise_with(noise_base, &classification).mark(&mut held);
    let noise_ms: Vec<i64> = held
        .iter()
        .filter(|m| m.placeholder())
        .filter_map(|m| m.created_ms())
        .collect();
    let noise_hidden = held.iter().filter(|message| message.placeholder()).count();
    // `#3467`: the system gate itself, beside the placeholder drop and
    // before the cap below. Coverage counts first, over the whole walk
    // but inside the request's bounds — the period drops a timeless
    // message, `since_ms` keeps one, and named ids name exactly their
    // set, each as the cuts further down have it — so infrastructure
    // past the limit still gets named and traffic outside the bounds
    // never does. Nothing about the scope is an exception: a thread
    // scope naming the weekly thread and ids naming its envelope both
    // arrive here and both leave.
    let named: Option<std::collections::HashSet<&str>> = request
        .message_ids
        .map(|ids| ids.iter().map(|id| id.0.as_str()).collect());
    let inside_bounds = |message: &Message| {
        request
            .period
            .is_none_or(|wanted| message.created_ms().is_some_and(|at| wanted.contains(at)))
            && request
                .since_ms
                .is_none_or(|since| message.created_ms().is_none_or(|at| at >= since))
            && named
                .as_ref()
                .is_none_or(|named| named.contains(message.id.0.as_str()))
    };
    let system_hidden = held
        .iter()
        .filter(|message| classification.is_system_message(message) && inside_bounds(message))
        .count();
    let mut messages: Vec<Message> = held
        .into_iter()
        .filter(|message| !message.placeholder() && !classification.is_system_message(message))
        .collect();
    if messages.len() > target {
        // The cap names a whole thread's bound (`#3467` delta review),
        // rather than the loop above alone. An explicit `All` fill that
        // reaches the start rightly clears every reason the walk and the
        // fill had, so a thread it filled to more than the ceiling would
        // cap just as silently as the cache's did; here the excess itself
        // is in hand, whichever of them brought it. A channel earns
        // nothing from this, because its target is the limit it was
        // asked for.
        if whole_thread {
            truncation.add(CatchupTruncationReason::CacheWalkBound);
        }
        messages = messages.split_off(messages.len() - target);
    }
    // How full the capped window stood before any period or bound cut it:
    // Daily's truncation rule reads this count, not what survived.
    let fetched_count = messages.len();
    let mut read: std::collections::HashSet<MessageId> =
        dismissed_within(state, caller, &channel.id, &messages, Some(&classification))
            .await?
            .into_iter()
            .collect();
    // `#3401`: the fetch's own read set carries warnings, so Discuss tools and the
    // staleness count agree with the context builder rather than each deciding again.
    read.extend(
        messages
            .iter()
            .filter(|message| message.bridge_warning)
            .map(|message| message.id.clone()),
    );
    // The period and the bounds cut the window after the read set settles,
    // because that's the order they had as caller filters: a write-scope
    // read still decides the owner's own messages across the whole capped
    // window, including the ones the period is about to drop.
    let mut period = None;
    if let Some(wanted) = request.period {
        messages.retain(|message| message.created_ms().is_some_and(|at| wanted.contains(at)));
        // Daily's rule, preserved whole (see
        // [`CatchupTruncationReason::PeriodMessageLimit`]): a channel fetch
        // that filled its limit and whose first in-period message stands
        // after the period's start may have missed the period's beginning,
        // whatever older messages the capped window held. An empty period
        // adds nothing, which is what the quiet path always read, and a
        // thread's limit capped nothing, so no thread earns this reason.
        if !whole_thread
            && fetched_count >= request.limit
            && messages
                .first()
                .and_then(Message::created_ms)
                .is_some_and(|at| at > wanted.from_ms)
        {
            truncation.add(CatchupTruncationReason::PeriodMessageLimit);
        }
        period = Some(CatchupPeriodFacts {
            coverage: period_coverage(state, &channel.id, wanted).await,
            noise_hidden: noise_ms.iter().filter(|at| wanted.contains(**at)).count(),
        });
    }
    if let Some(since_ms) = request.since_ms {
        messages.retain(|message| message.created_ms().is_none_or(|at_ms| at_ms >= since_ms));
    }
    if let Some(ids) = request.message_ids {
        let named: std::collections::HashSet<&str> = ids.iter().map(|id| id.0.as_str()).collect();
        messages.retain(|message| named.contains(message.id.0.as_str()));
    }
    // The read set answers for the window that stands, not for what its
    // period or bounds dropped.
    let standing: std::collections::HashSet<&str> =
        messages.iter().map(|message| message.id.as_str()).collect();
    read.retain(|id| standing.contains(id.as_str()));
    Ok(CatchupFetch {
        channel,
        messages,
        read,
        truncation,
        noise_hidden,
        system_hidden,
        classification,
        period,
        fetch_blocked,
        fetch_pending,
    })
}

/// Main coverage facts for one period fetch, from the cache's own intervals
/// and head. A cache that isn't open, or a channel it can't key, answers the
/// default facts rather than a refusal: the window is still the answer, and
/// the facts say nothing vouched for it.
async fn period_coverage(
    state: &AppState,
    channel: &ChannelId,
    period: CatchupPeriod,
) -> crate::understanding::Coverage {
    let (Some(cache), Some(chan)) = (
        state.message_cache.cache(),
        state.message_cache.chan_key(channel),
    ) else {
        return Default::default();
    };
    tokio::task::spawn_blocking(move || {
        let intervals = match cache.coverage(&chan, &crate::cache::Scope::Main) {
            crate::cache::Read::Served(v) => v,
            _ => Vec::new(),
        };
        let head = match cache.head(&chan, &crate::cache::Scope::Main) {
            crate::cache::Read::Served(v) => v,
            _ => None,
        };
        crate::understanding::Coverage {
            scope: "main".into(),
            main_covers_period: crate::cache::coverage::covers(
                &intervals,
                period.from_ms,
                period.until_ms,
            )
            .is_some(),
            main_head_ms: head.map(|h| h.head_ms),
            main_head_listed_ms: head.map(|h| h.head_listed_ms),
            main_head_settled: head.is_some_and(|h| h.band().is_none()),
        }
    })
    .await
    .unwrap_or_default()
}

/// How one cache scope's walk ended. The stepper itself only ever ends
/// a walk the copy finished or stopped proving; a bound is the caller's
/// to name, since only it knows whether the clean window had already
/// filled when the bound arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CatchupWalkEnd {
    /// Nothing stands below: the scope's start, a step with no more
    /// behind it, or a scope the copy doesn't hold at all.
    Exhausted,
    /// The file couldn't prove what stands below.
    Unproven,
    /// [`MAX_RECAP_MESSAGES`] raw rows or [`MAX_RECAP_PAGES`] steps,
    /// with more standing below.
    Bound,
}

/// Put `end` in `truncation`, where it cut anything.
fn record_walk_end(truncation: &mut CatchupTruncation, end: CatchupWalkEnd) {
    match end {
        CatchupWalkEnd::Exhausted => {}
        CatchupWalkEnd::Unproven => {
            truncation.add(CatchupTruncationReason::CacheWalkUnproven);
        }
        CatchupWalkEnd::Bound => truncation.add(CatchupTruncationReason::CacheWalkBound),
    }
}

/// One scope's cache walk, a page at a time (`#3467` cold review): the
/// newest held page, then steps back from the file for as long as the
/// caller keeps asking. Cache reads only, and raw throughout — an empty
/// exclusion set keeps the rows, their proof and their cursors exactly
/// as the copy holds them, because the system gate stands in
/// [`catchup_fetch`] where coverage can count what it drops, and
/// extraction reads a recorded thread through here.
///
/// The caller owns the decision to continue. [`catchup_fetch`] cleans
/// each page before it asks for another, which is the whole reason the
/// walk is a stepper rather than a count of raw rows.
struct CatchupWalk {
    ask: Ask,
    held: Vec<Message>,
    steps: usize,
    end: Option<CatchupWalkEnd>,
}

impl CatchupWalk {
    /// The walk at the scope's newest held page.
    async fn start(
        state: &AppState,
        channel_id: &ChannelId,
        view: crate::threads::TimelineView,
        thread_id: Option<&str>,
    ) -> Self {
        let ask = Ask::Timeline {
            view,
            thread: thread_id.map(str::to_owned),
            limit: usize::from(MAX_PAGE),
        };
        let Some(stale) = state
            .message_cache
            .stale_timeline(channel_id, &ask, &Excluded::default())
            .await
        else {
            return Self {
                ask,
                held: Vec::new(),
                steps: 0,
                end: Some(CatchupWalkEnd::Exhausted),
            };
        };
        // A first page the file proves reaches the scope's start is the
        // whole scope: no step back is owed, and none being provable
        // below it cuts nothing. An empty scope is finished the same way.
        let end =
            (stale.reaches_start || stale.messages.is_empty()).then_some(CatchupWalkEnd::Exhausted);
        Self {
            ask,
            held: stale.messages,
            steps: 0,
            end,
        }
    }

    /// Everything the walk holds so far, oldest first once it has stepped.
    fn held(&self) -> &[Message] {
        &self.held
    }

    /// How the copy ended the walk, where it has.
    fn end(&self) -> Option<CatchupWalkEnd> {
        self.end
    }

    /// Whether a real bound stands in front of another step:
    /// [`MAX_RECAP_MESSAGES`] raw rows of this scope, or
    /// [`MAX_RECAP_PAGES`] steps back. Both are judged before a step, as
    /// the old loop judged them, so a walk may overshoot the row bound
    /// by the page that crossed it.
    fn bound_reached(&self) -> bool {
        self.held.len() >= MAX_RECAP_MESSAGES || self.steps >= MAX_RECAP_PAGES
    }

    /// One step back from the oldest row held, answering the rows it
    /// brought. An empty answer always comes with an end: the copy ran
    /// out, or it couldn't prove what stands below.
    async fn step(&mut self, state: &AppState, channel_id: &ChannelId) -> Vec<Message> {
        self.steps += 1;
        let Some(oldest) = self
            .held
            .iter()
            .min_by_key(|message| (message.created_ms().unwrap_or(i64::MAX), message.id.clone()))
        else {
            self.end = Some(CatchupWalkEnd::Exhausted);
            return Vec::new();
        };
        let Some(at_ms) = oldest.created_ms() else {
            self.end = Some(CatchupWalkEnd::Unproven);
            return Vec::new();
        };
        let oldest_id = oldest.id.clone();
        let Some(below) = state
            .message_cache
            .held_below(
                channel_id,
                &self.ask,
                (at_ms, oldest_id.as_str()),
                MAX_RECAP_MESSAGES,
                &Excluded::default(),
            )
            .await
        else {
            self.end = Some(CatchupWalkEnd::Unproven);
            return Vec::new();
        };
        if below.messages.is_empty() {
            // An empty step with more behind it held only rows nobody
            // proved whole, so it proves nothing about what stands below.
            self.end = Some(if below.has_more {
                CatchupWalkEnd::Unproven
            } else {
                CatchupWalkEnd::Exhausted
            });
            return Vec::new();
        }
        let has_more = below.has_more;
        let fresh = below.messages;
        self.held.extend(fresh.iter().cloned());
        self.held
            .sort_by_key(|message| (message.created_ms().unwrap_or(i64::MAX), message.id.clone()));
        self.held.dedup_by(|next, kept| next.id == kept.id);
        if !has_more {
            self.end = Some(CatchupWalkEnd::Exhausted);
        }
        fresh
    }
}

/// One scope walked whole, for a thread Flat rooted: every step the copy
/// will prove, until its start, an unproven step or a bound. A caller
/// asking for a thread whole has no target the bound could have arrived
/// after, so a bound here always cut something.
async fn catchup_walk_whole(
    state: &AppState,
    channel_id: &ChannelId,
    view: crate::threads::TimelineView,
    thread_id: Option<&str>,
) -> (Vec<Message>, CatchupWalkEnd) {
    let mut walk = CatchupWalk::start(state, channel_id, view, thread_id).await;
    while walk.end().is_none() && !walk.bound_reached() {
        walk.step(state, channel_id).await;
    }
    let end = walk.end().unwrap_or(CatchupWalkEnd::Bound);
    (walk.held, end)
}

/// One scope's held window to `target` raw rows, for the callers that
/// read a thread unfiltered: extraction's recorded thread, and the
/// preview page's own check that a fill landed. Cache reads only — when
/// the file can't prove what stands below, the walk stops and says so;
/// when it holds nothing of the scope, the window is empty. The end
/// travels whole (`#3455`): a bound isn't an unproven walk, but it is
/// an incomplete one, and a caller that retires work on "no answer"
/// has to tell the two apart from an exhausted scope.
async fn catchup_walk_scope(
    state: &AppState,
    channel_id: &ChannelId,
    view: crate::threads::TimelineView,
    thread_id: Option<&str>,
    target: usize,
) -> (Vec<Message>, CatchupWalkEnd) {
    let mut walk = CatchupWalk::start(state, channel_id, view, thread_id).await;
    while walk.end().is_none() && walk.held.len() < target && !walk.bound_reached() {
        walk.step(state, channel_id).await;
    }
    // No end of the walk's own means the target or a bound stopped it
    // with more possibly standing below, which is a bound either way.
    let end = walk.end().unwrap_or(CatchupWalkEnd::Bound);
    (walk.held, end)
}

/// Teach `classification` one catchup batch or fill, through the raw
/// surfaces' own teaching for the scope in hand.
///
/// # Errors
///
/// The store's own error, when a configured store can't answer.
async fn teach_catchup_page(
    state: &AppState,
    channel: &ChannelId,
    classification: &mut crate::classification::Classification,
    thread_id: Option<&str>,
    page: &crate::threads::TimelinePage,
    writes: Writes,
) -> Result<(), OpError> {
    match thread_id {
        Some(thread_id) => {
            teach_thread_page(state, channel, classification, page, thread_id, writes).await
        }
        None => teach_page(state, channel, classification, page, writes).await,
    }
}

/// How many of `held` would stand in the window under `classification`:
/// neither unsurfaced system traffic nor a placeholder the owner's
/// rules caught. Bridge warnings stand, as they do in the window itself.
///
/// Nothing is stamped to ask. Stamping a system message clears the
/// reading facts on its thread, and a later page — an owner's reply in
/// a fill, say — can surface that thread, at which point the cleared
/// facts would be gone for good. The noise filter takes the
/// classification's answers as parts instead, which is the same judgment
/// the final stamp-and-mark makes: the stamp would put exactly this
/// system answer and this transcript class on the copy, and the filter's
/// own sets cover the rest.
fn clean_catchup_count(
    held: &[Message],
    classification: &crate::classification::Classification,
    noise_base: &crate::noise::NoiseFilter,
) -> usize {
    let noise = noise_with(noise_base.clone(), classification);
    held.iter()
        .filter(|message| {
            let system = classification.is_system_message(message);
            !system
                && noise.kind_parts(&crate::noise::Parts {
                    id: &message.id,
                    author_id: &message.author_id,
                    author_is_bot: message.author_is_bot,
                    thread_id: message.thread.as_ref().map(|thread| thread.id.as_str()),
                    transcript: message
                        .thread
                        .as_ref()
                        .is_some_and(|thread| classification.is_transcript(&thread.id)),
                    system,
                    partial: false,
                    content: &message.content,
                }) != Some(crate::noise::NoiseKind::Placeholder)
        })
        .count()
}

/// The cache-resolved messages behind citations outside a catchup window,
/// without system traffic (`#3467`).
///
/// The fetch's gate cleans the window, but an answer can still name an id
/// the window never carried — from the summary an Update keeps as
/// background, say — and the cache lookup behind
/// `OutsideCites::CacheResolved` passes no thread and asks no class.
/// Resolving such an envelope would put infrastructure back into the
/// packet through the one door the gate doesn't stand in. The lookup
/// therefore answers to the fetch's own classification, taught the
/// messages it found and the roots the copy or hub holds for them, since
/// an outside reply may name a root this walk never met. Transcripts
/// stand, as they do in the window.
///
/// # Errors
///
/// The store's own error, when a configured store can't answer the
/// teaching's surfacing half.
pub(crate) async fn catchup_outside_messages(
    state: &AppState,
    caller: crate::auth::Scope,
    fetched: &CatchupFetch,
    ids: &[String],
) -> Result<std::collections::HashMap<String, Message>, OpError> {
    if ids.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let mut found = state
        .message_cache
        .held_messages(&fetched.channel.id, None, ids)
        .await;
    if found.is_empty() {
        return Ok(found);
    }
    let mut classification = fetched.classification.clone();
    let messages: Vec<Message> = found.values().cloned().collect();
    teach_messages_with_held_roots(
        state,
        &fetched.channel.id,
        &mut classification,
        &messages,
        None,
        Writes::for_caller(caller),
    )
    .await?;
    found.retain(|_, message| !classification.is_system_message(message));
    Ok(found)
}

/// `messages` without the system traffic among them, classed whole
/// (`#3467`): what reply extraction's term search answers to where no
/// recorded thread stands. The resolved base alone isn't enough here,
/// since a hit may be a reply whose root only the copy or the hub holds,
/// so the hits teach the view with their held roots before any of them
/// is judged.
///
/// # Errors
///
/// The store's own error, when a configured store can't answer.
pub(crate) async fn without_system_messages(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelId,
    messages: Vec<Message>,
) -> Result<Vec<Message>, OpError> {
    if messages.is_empty() {
        return Ok(messages);
    }
    let writes = Writes::for_caller(caller);
    let mut classification = classification_base(state, channel, writes).await?;
    teach_messages_with_held_roots(state, channel, &mut classification, &messages, None, writes)
        .await?;
    Ok(messages
        .into_iter()
        .filter(|message| !classification.is_system_message(message))
        .collect())
}

/// The recorded definition thread a glossary question stands in, where it
/// stands in one (`#3467`).
///
/// Recorded means the resolved classification holds a glossary row for
/// the thread — the store's own record, a validated envelope's, or the
/// title the copy proves — on either side of surfacing, since the
/// request loop still needs the week's thread after the owner joins it.
/// The question is placed from every half that can name it: the held
/// copy's own thread, the copy's and hub's placement for its id, and the
/// root a row or join names, because a Discord root can stand threadless
/// beside replies that name both halves and an envelope the cache
/// doesn't hold whole may still sit in the hub. A question nothing can
/// place answers `None`, and extraction keeps its term search: guessing
/// a week from the clock would read a thread nobody recorded this
/// question in, and #3455 owns the week arithmetic when the loop posts.
///
/// # Errors
///
/// The store's own error, when a configured store can't answer.
pub(crate) async fn definition_thread_for_question(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelId,
    question_id: &str,
) -> Result<Option<String>, OpError> {
    let writes = Writes::for_caller(caller);
    let mut classification = classification_base(state, channel, writes).await?;
    let id = MessageId(question_id.to_owned());
    let held = state.message_cache.held_message(channel, &id).await;
    match &held {
        Some(message) => {
            teach_messages_with_held_roots(
                state,
                channel,
                &mut classification,
                std::slice::from_ref(message),
                None,
                writes,
            )
            .await?;
        }
        None => surface_all_held(state, channel, &mut classification, writes).await?,
    }
    let placed = placed_threads(state, channel, std::slice::from_ref(&id)).await;
    let candidates = [
        held.as_ref()
            .and_then(|message| message.thread.as_ref().map(|thread| thread.id.clone())),
        placed.get(question_id).cloned().flatten(),
        classification.thread_of_root(question_id),
    ];
    Ok(candidates.into_iter().flatten().find(|thread| {
        classification
            .system_row(thread)
            .or_else(|| classification.surfaced_row(thread))
            .is_some_and(|row| row.system.kind == crate::system_threads::GLOSSARY_DEFINITIONS)
    }))
}

/// One thread as the copy holds it, whole and unfiltered (`#3467`): what
/// reply extraction reads where a question stands in a recorded
/// definition thread. Cache only, under the catchup walk's own bounds
/// and gates, because the term search it replaces never called a
/// provider either; a cold copy answers empty rather than fetching.
pub(crate) async fn held_thread_messages(
    state: &AppState,
    channel: &ChannelId,
    thread_id: &str,
) -> Vec<Message> {
    held_thread_read(state, channel, thread_id).await.0
}

/// What a cache walk of one thread proved about what stands below its
/// oldest held row (`#3455`).
///
/// Only `Exhausted` lets a caller treat a missing answer as no answer,
/// and even then only below the walk: a thread the copy holds nothing
/// of reads exhausted, and an answer newer than the newest cached row
/// is invisible either way. Retirement therefore also asks whether
/// the read holds the request's own envelope.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThreadProof {
    /// Nothing stands below, or the copy holds none of the thread.
    Exhausted,
    /// The file couldn't prove what stands below.
    Unproven,
    /// A row, page or target bound stopped the walk early.
    Bound,
}

/// [`held_thread_messages`] with what the walk proved, for extraction
/// that retires a term when no answer stands (`#3455`).
pub(crate) async fn held_thread_read(
    state: &AppState,
    channel: &ChannelId,
    thread_id: &str,
) -> (Vec<Message>, ThreadProof) {
    let (mut held, end) = catchup_walk_scope(
        state,
        channel,
        crate::threads::TimelineView::Thread,
        Some(thread_id),
        MAX_RECAP_MESSAGES,
    )
    .await;
    held.sort_by_key(|message| (message.created_ms().unwrap_or(i64::MAX), message.id.clone()));
    held.dedup_by(|next, kept| next.id == kept.id);
    stamp(state, &mut held);
    let proof = match end {
        CatchupWalkEnd::Exhausted => ThreadProof::Exhausted,
        CatchupWalkEnd::Unproven => ThreadProof::Unproven,
        CatchupWalkEnd::Bound => ThreadProof::Bound,
    };
    (held, proof)
}

// --- the recap: a window labelled with what the owner has read --------------------------------
//
// `#717 vt-unread-recap`. Read scope, and it writes no mark: `own_read::settle` only answers *as
// if* for a read-scope caller, although a surfacing it derives is noted in this process (`#3470`).
// Done is per message, never per thread — a root and each reply
// carry independent marks under the parent channel's id, which is exactly the dismissal set
// read here.

/// The most in-window messages one recap carries.
pub const MAX_RECAP_MESSAGES: usize = 2_000;

/// The most timeline pages one recap (or one thread-opening walk) reads.
pub const MAX_RECAP_PAGES: usize = 50;

/// The most pre-window threads whose opening one recap fetches.
pub const MAX_RECAP_CONTEXT_THREADS: usize = 25;

/// One channel's recap over the half-open window `since_ms <= created < until_ms`.
///
/// The flat timeline is walked backwards from now inside the window; the walk, not the span,
/// is bounded ([`MAX_RECAP_PAGES`], [`MAX_RECAP_MESSAGES`], and `truncated` says when the
/// bound cut the window), so `--since` an event months ago still answers. Noise is counted
/// and left out, as in [`digest`]. Each remaining message is tagged from the channel's
/// dismissal set, and a thread whose root predates the window gets its opening fetched: the
/// root plus its first [`crate::recap::CONTEXT_REPLIES`] replies before the window, with the
/// count of the replies still hidden. A store that is not configured annotates no read state —
/// every ordinary message UNREAD, no read mark — rather than refusing, because the window
/// itself is the answer; a title still classes its thread there, as it does everywhere.
///
/// System traffic joins the slice with a flag of its own (`#3468`), since a
/// recap isn't Discuss: somebody reading a whole day of chat may ask to see
/// the weekly exchange in it, marked and carrying no read state, and by
/// default they aren't shown it at all. One classification travels through
/// whichever walk answers, taught every page before its summaries are
/// discarded — a forum thread's name stands in one and nowhere else. The
/// upstream walk therefore reads the thread list before it walks any
/// messages, because an opening that reaches a forum root proves only
/// where its replies stand, the root's text being ordinary; a name learned
/// after the cap stopped the walk would hide rows without freeing the
/// room they spent. [`MAX_RECAP_MESSAGES`] is then judged against the
/// de-duplicated in-window rows this reader may see, placeholders
/// included, so hidden infrastructure can't truncate a window it isn't
/// in. The page bounds stay raw, because they bound requests. A reply
/// whose root the walk hasn't reached gets its thread's opening before
/// that judgment, and the walk keeps going
/// where hidden rows free room; context openings share the same bound,
/// and the window is cut and gated only once they've all taught the
/// view. An opening is often the first read to reach a pre-window weekly
/// root, and without the second gate its in-window replies would stand
/// ordinary beside the root that just proved them infrastructure. The fill
/// behind a pending answer isn't gated at all, since what the copy should
/// hold doesn't depend on who asked.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] outside the allowlist, [`OpError::InvalidRange`] for an empty
/// window, [`OpError::Chat`] when a timeline read fails, or [`OpError::Store`] when a
/// configured store cannot be read.
pub async fn recap(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    since_ms: i64,
    until_ms: i64,
    include_system: bool,
) -> Result<crate::recap::RecapResponse, OpError> {
    use crate::threads::{TimelineRequest, TimelineView};
    let channel = allowed(state, channel_id).await?;
    if until_ms <= since_ms {
        return Err(OpError::InvalidRange);
    }
    let in_window = |message: &Message| {
        message
            .created_ms()
            .is_some_and(|ms| ms >= since_ms && ms < until_ms)
    };
    // `#2280` S3: with a cache open, the held copy answers at once (pending while its
    // window is still owed a fill) and no provider read begins on this request. With
    // no cache open there is no copy to answer from, and the walk below is the read.
    if state.message_cache.cache_open() {
        return recap_from_cache(state, caller, channel, since_ms, until_ms, include_system).await;
    }
    let writes = Writes::for_caller(caller);
    let mut classification = classification_base(state, &channel.id, writes).await?;
    let noise_base = crate::noise::filter_for(state, &channel.id).await;
    // Every row the walk read, in window or not (`#3468`). A walk going
    // backwards meets an owner's reply before the root that classes its
    // thread, and there's no copy here whose held replies could re-derive
    // the surfacing, so the rows themselves have to stay in hand.
    let mut seen: Vec<Message> = Vec::new();
    let mut openings = ThreadOpenings::default();
    // Whether the cap stopped a walk that had already passed the
    // ceiling, with work still behind it. Exactly the ceiling stops
    // nothing on any walk here: the pages still to read may hold only
    // duplicates, hidden rows or rows outside the window, and calling
    // that window truncated undoes the proof that it was whole. A walk
    // ends on the cap once an omission is real, and its page bounds
    // still end one that never gets there.
    let mut cap_stopped = false;
    // The thread list, before any walk judges the cap (`#3468`). The sweep
    // below needs it either way (`#1528`), and reading it here costs no
    // request a successful recap wasn't already making. What it buys is
    // the forum names: a summary is the only place one stands, so a walk
    // that met the name only after the ceiling stopped it had let hidden
    // replies spend the cap and never went back for the ordinary rows
    // below them. An owner's reply met later still surfaces a thread the
    // list just hid, because every page below surfaces over everything
    // seen so far. The list's own doubt is kept apart from the window's
    // until the flat walk settles, since a first-page refusal means
    // something different beside a refused flat view.
    let mut active: Vec<(i64, String)> = Vec::new();
    let mut list_truncated = false;
    let mut list_refused_first = false;
    {
        let mut before: Option<String> = None;
        let mut listed = false;
        for page_number in 0..MAX_RECAP_PAGES {
            let request = TimelineRequest {
                view: TimelineView::Threads,
                thread_id: None,
                before: before.clone(),
                after: None,
                limit: MAX_PAGE,
            };
            let (_, page) = match timeline(state, caller, channel_id, &request).await {
                Ok(done) => done,
                Err(OpError::Chat(error))
                    if matches!(error.cause(), crate::chat::ChatError::Refused(_)) =>
                {
                    // Threads already listed stay listed. A refusal
                    // partway through doesn't make the pages that
                    // answered worthless, and it leaves the rest
                    // unknown, so the answer says so. A first-page
                    // refusal waits: only a backend that also refuses
                    // the flat view has no replies to lose, and that
                    // walk hasn't run yet.
                    if page_number == 0 {
                        list_refused_first = true;
                    } else {
                        list_truncated = true;
                    }
                    listed = true;
                    break;
                }
                Err(error) => return Err(error),
            };
            teach_request_page(
                state,
                &channel.id,
                &mut classification,
                &request,
                &page,
                writes,
            )
            .await?;
            seen.extend_from_slice(&page.messages);
            surface_owner_replies(state, &channel.id, &mut classification, &seen, writes).await?;
            let mut oldest_activity: Option<i64> = None;
            for summary in &page.threads {
                if let Some(ms) = crate::clock::instant_ms(&summary.updated_at) {
                    oldest_activity = Some(oldest_activity.map_or(ms, |held: i64| held.min(ms)));
                    if ms >= since_ms && !active.iter().any(|(_, id)| id == &summary.id) {
                        active.push((ms, summary.id.clone()));
                    }
                }
            }
            if !page.has_more || oldest_activity.is_some_and(|ms| ms < since_ms) {
                listed = true;
                break;
            }
            match page.next_before {
                Some(next) => before = Some(next),
                None => {
                    list_truncated = true;
                    listed = true;
                    break;
                }
            }
        }
        // The list spent its page bound with threads still behind it.
        list_truncated |= !listed;
    }
    // Newest activity first (`#3468`). The timeline contract answers the
    // newest page first and orders it oldest first, so sweeping in page
    // order read the oldest thread of that page first and a cap stop
    // could leave the newest work unread while the final cut kept only
    // the newest of what was read. The sort is stable, so threads last
    // active in the same millisecond keep the order the list gave them.
    active.sort_by_key(|(ms, _)| std::cmp::Reverse(*ms));
    let active: Vec<String> = active.into_iter().map(|(_, id)| id).collect();
    // The flat timeline walked backwards. A backend with no thread timelines refuses it; such
    // a channel has no thread replies to interleave, so its own messages are the whole window
    // and the `/page` range walk answers instead.
    let flat = async {
        let mut held: Vec<Message> = Vec::new();
        let mut before: Option<String> = None;
        let mut truncated = false;
        let mut finished = false;
        for page_number in 0..MAX_RECAP_PAGES {
            let request = TimelineRequest {
                view: TimelineView::Flat,
                thread_id: None,
                before: before.clone(),
                after: None,
                limit: MAX_PAGE,
            };
            let (_, page) = timeline(state, caller, channel_id, &request).await?;
            // Before the summaries are discarded with the page (`#3468`): a
            // forum thread's held name stands in one and nowhere else, so a
            // walk that kept only messages could never class it.
            teach_request_page(
                state,
                &channel.id,
                &mut classification,
                &request,
                &page,
                writes,
            )
            .await?;
            seen.extend_from_slice(&page.messages);
            surface_owner_replies(state, &channel.id, &mut classification, &seen, writes).await?;
            if page.messages.is_empty() {
                // An empty page that still claims more isn't exhaustion
                // (`#3468`): it gives the walk no row to advance past, so
                // following its cursor would only burn the page bound
                // learning the same thing, but the rows it claims may
                // hold in-window work and the answer mustn't look exact.
                truncated |= page.has_more;
                recap_judged_count(
                    state,
                    caller,
                    &channel.id,
                    &held,
                    &mut seen,
                    &mut classification,
                    &mut openings,
                    include_system,
                    writes,
                    true,
                )
                .await?;
                finished = true;
                break;
            }
            let reached_start = page
                .messages
                .iter()
                .filter_map(Message::created_ms)
                .min()
                .is_some_and(|oldest| oldest < since_ms);
            let end = !page.has_more || reached_start;
            held.extend(page.messages.into_iter().filter(in_window));
            let known = recap_judged_count(
                state,
                caller,
                &channel.id,
                &held,
                &mut seen,
                &mut classification,
                &mut openings,
                include_system,
                writes,
                end || page_number + 1 >= MAX_RECAP_PAGES,
            )
            .await?;
            if known > MAX_RECAP_MESSAGES && !end {
                cap_stopped = true;
                finished = true;
                break;
            }
            if end {
                finished = true;
                break;
            }
            match page.next_before {
                Some(next) => before = Some(next),
                None => {
                    truncated = true;
                    finished = true;
                    break;
                }
            }
        }
        // The page bound ended the walk with more behind it: say so, never report a partial
        // window as whole.
        if !finished {
            truncated = true;
        }
        Ok::<_, OpError>((held, truncated))
    };
    let (mut held, mut truncated, flat_refused) = match flat.await {
        Ok((held, truncated)) => (held, truncated, false),
        Err(OpError::Chat(error))
            if matches!(error.cause(), crate::chat::ChatError::Refused(_)) =>
        {
            let mut held: Vec<Message> = Vec::new();
            let mut truncated = false;
            let mut finished = false;
            let mut since_arg = crate::clock::iso_from_ms(since_ms);
            let until_arg = crate::clock::iso_from_ms(until_ms);
            for page_number in 0..MAX_RECAP_PAGES {
                let step = page(
                    state,
                    caller,
                    channel_id,
                    PageRequest {
                        limit: Some(MAX_PAGE),
                        before: None,
                        since: Some(&since_arg),
                        until: Some(&until_arg),
                        hours: None,
                    },
                )
                .await?;
                // A `/page` step carries no summaries, so its messages are
                // what teach the view (`#3468`).
                teach_messages(
                    state,
                    &channel.id,
                    &mut classification,
                    &step.messages,
                    writes,
                )
                .await?;
                seen.extend_from_slice(&step.messages);
                surface_owner_replies(state, &channel.id, &mut classification, &seen, writes)
                    .await?;
                held.extend(step.messages);
                let known = recap_judged_count(
                    state,
                    caller,
                    &channel.id,
                    &held,
                    &mut seen,
                    &mut classification,
                    &mut openings,
                    include_system,
                    writes,
                    !step.has_more || page_number + 1 >= MAX_RECAP_PAGES,
                )
                .await?;
                if known > MAX_RECAP_MESSAGES && step.has_more {
                    cap_stopped = true;
                    finished = true;
                    break;
                }
                if !step.has_more {
                    finished = true;
                    break;
                }
                match step.next_since {
                    Some(next) => since_arg = next,
                    None => {
                        truncated = true;
                        finished = true;
                        break;
                    }
                }
            }
            if !finished {
                truncated = true;
            }
            (held, truncated, true)
        }
        Err(error) => return Err(error),
    };
    // The list's doubt, now that the flat walk has settled (`#3468`).
    // Only a backend that refused both the list's first page and the flat
    // view has no replies to lose, since its own messages are the whole
    // window; a channel whose flat view was refused may still answer its
    // threads, and one whose flat view answered may still lose replies a
    // refused list never named.
    truncated |= list_truncated || (list_refused_first && !flat_refused);
    // `#1528 vibe-talk-recap-drops-thread-replies`: the flat walk only surfaces a thread's
    // replies when its root's own page is visited (and a backend may cap how many threads
    // one flat page reads), so a thread rooted before the window can silently lose its
    // in-window replies. Read each active thread's timeline, newest
    // activity first, merging whatever the flat walk missed. No flat
    // answer skips the sweep: Slack's flat page carries capped replies for
    // the roots on it, and another backend's may carry roots alone. Every
    // bound and refusal here sets `truncated`, the field that already says
    // in-window messages may be missing, since a thread nobody reached
    // is exactly that unknown. A thread the summaries class as system is
    // read all the same (`#3468`), unlike the held copy's sweep: there's
    // no copy here whose held replies could say whether the owner joined
    // it, so skipping it would hide a thread they had.
    //
    // Nothing bounds the sweep's requests as a whole, and that gap is
    // deliberate for now (`#3468` review). Hidden rows and unplaced
    // replies don't spend the cap, so the ceiling can't stop the sweep
    // until placed rows pass it; the real total is the list's pages times
    // a thread's pages, beside the openings, which is arithmetic nobody
    // chose. Choosing one would start truncating windows that currently
    // come back whole, and it wants its own number and fixture, as the
    // counts' `MAX_COUNT_STEPS` got. Each thread end also re-places
    // everything held so far, which is local quadratic work rather than
    // requests, since attempted openings keep the provider out of it.
    {
        use crate::threads::{TimelineRequest as SweepRequest, TimelineView as SweepView};
        'sweep: for (index, thread_id) in active.iter().enumerate() {
            let mut before: Option<String> = None;
            let mut finished = false;
            for page_number in 0..MAX_RECAP_PAGES {
                let request = SweepRequest {
                    view: SweepView::Thread,
                    thread_id: Some(thread_id.clone()),
                    before: before.clone(),
                    after: None,
                    limit: MAX_PAGE,
                };
                let (_, page) = match timeline(state, caller, channel_id, &request).await {
                    Ok(done) => done,
                    Err(OpError::Chat(error))
                        if matches!(error.cause(), crate::chat::ChatError::Refused(_)) =>
                    {
                        truncated = true;
                        finished = true;
                        break;
                    }
                    Err(error) => return Err(error),
                };
                teach_request_page(
                    state,
                    &channel.id,
                    &mut classification,
                    &request,
                    &page,
                    writes,
                )
                .await?;
                seen.extend_from_slice(&page.messages);
                surface_owner_replies(state, &channel.id, &mut classification, &seen, writes)
                    .await?;
                let reached_start = page
                    .messages
                    .iter()
                    .filter_map(Message::created_ms)
                    .min()
                    .is_some_and(|oldest| oldest < since_ms);
                let end = !page.has_more || reached_start;
                held.extend(page.messages.into_iter().filter(in_window));
                let known = recap_judged_count(
                    state,
                    caller,
                    &channel.id,
                    &held,
                    &mut seen,
                    &mut classification,
                    &mut openings,
                    include_system,
                    writes,
                    end || page_number + 1 >= MAX_RECAP_PAGES,
                )
                .await?;
                // Past the ceiling the sweep stops whole, not this
                // thread alone: breaking only the inner walk let every
                // remaining thread add a page of its own. Exactly the
                // ceiling keeps reading, as the flat walk does. The
                // first page of a thread the flat walk already carried
                // holds duplicates alone, and stopping there called a
                // whole window truncated for reaching the bound. Work
                // still behind the stop is what sets `cap_stopped`;
                // where the cut itself omits a row, the cut says so.
                if known > MAX_RECAP_MESSAGES {
                    cap_stopped |= !end || index + 1 < active.len();
                    break 'sweep;
                }
                if end {
                    finished = true;
                    break;
                }
                match page.next_before {
                    Some(next) => before = Some(next),
                    None => {
                        truncated = true;
                        finished = true;
                        break;
                    }
                }
            }
            // This thread spent its page bound before the window's
            // start, on replies after the window or anywhere else.
            truncated |= !finished;
        }
    }
    // The first gate decides only whose opening is worth fetching
    // (`#3468`); the window is gated again once the openings have taught
    // the view, so nothing here is the answer yet.
    let (candidates, _) = recap_gate(state, &held, &classification, &noise_base, include_system);
    // The openings of threads whose root predates the window, beyond
    // the ones classification already read and under their shared bound.
    // A thread whose root stands in the window spends no slot, since no
    // request stands behind it; one past the bound keeps its rows and
    // `assemble_recap` says its opening wasn't read.
    let threads = recap_threads(&candidates);
    for thread_id in &threads {
        let has_root = candidates.iter().any(|message| {
            message
                .thread
                .as_ref()
                .is_some_and(|thread| thread.id == *thread_id && thread.is_root)
        });
        if has_root || openings.attempted(thread_id) {
            continue;
        }
        if !openings
            .open(
                state,
                caller,
                &channel.id,
                thread_id,
                &mut seen,
                &mut classification,
                writes,
            )
            .await?
        {
            break;
        }
    }
    // Over the whole walk once more, openings included (`#3468`): an owner's
    // reply in the window surfaces a thread whose weekly root only its
    // opening reached, and the reverse holds too.
    surface_owner_replies(state, &channel.id, &mut classification, &seen, writes).await?;
    let (held, cut) = recap_cut(&held, &classification, include_system);
    // Replies nobody could place still stand in the window, because a
    // recap isn't a count and showing the chat may be right. The counts
    // beside them may include infrastructure all the same, so the answer
    // doesn't get to look exact: `truncated` carries it, since `pending`
    // means a held copy that's still filling and may grow, which is the
    // wrong direction here. The group's `context_truncated` alone left
    // the top-level counts claiming more than the walk learned. The
    // residual is narrower than that sounds. Reply-only rows nobody could
    // place never pose as a total, and a forum name the list read at the
    // start classes its thread before any cap is judged, while a summary
    // past the list's bound, or behind a refusal partway through it,
    // leaves `truncated` set. Only
    // a channel where no summary was read at all — both views refused, or
    // a provider whose list never names the thread — can still count that
    // thread as ordinary work, since nothing in hand separates its root
    // from an ordinary rooted one.
    let unplaced = !openings.unplaced(&held, &seen, &classification).is_empty();
    let contexts = recap_contexts(
        state,
        std::mem::take(&mut openings.openings),
        &classification,
        &noise_base,
        since_ms,
    );
    recap_finish(
        state,
        caller,
        channel,
        since_ms,
        until_ms,
        &held,
        contexts,
        &classification,
        &noise_base,
        include_system,
        truncated || cap_stopped || cut || unplaced,
        false,
        None,
    )
    .await
}

/// How many de-duplicated rows of `held` [`MAX_RECAP_MESSAGES`] is judged
/// against (`#3468`): the ones this reader may see, placeholders included.
///
/// De-duplicated because the flat walk and a thread sweep bring the same
/// reply twice, and counting it twice truncated a window at half its size
/// wherever the two overlapped. Placeholders stay in, as they stay in a
/// count's cap, because they're rows the walk read that the owner's rules
/// happen to call read; hidden infrastructure doesn't, or a weekly exchange
/// would cut short a window it isn't shown in.
fn recap_cap_count(
    held: &[Message],
    classification: &crate::classification::Classification,
    include_system: bool,
    unplaced: &std::collections::HashSet<String>,
) -> usize {
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    held.iter()
        .filter(|message| seen.insert(message.id.as_str()))
        .filter(|message| include_system || !classification.is_system_message(message))
        .filter(|message| {
            message
                .thread
                .as_ref()
                .is_none_or(|thread| !unplaced.contains(&thread.id))
        })
        .count()
}

/// [`recap_cap_count`] as a walk may judge it at a page that could end
/// the walk (`#3468`): replies nobody can place get their openings
/// first, and ones a bound leaves unplaced don't spend the cap, since
/// what they are is exactly what the walk couldn't learn. They still
/// stand in the final window, whose cut counts them, whose group says
/// the opening wasn't read, and whose answer is truncated rather than
/// exact-looking. A page that ends nothing needs no
/// opening yet, because the next one may bring the root.
#[allow(clippy::too_many_arguments)]
async fn recap_judged_count(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelId,
    held: &[Message],
    seen: &mut Vec<Message>,
    classification: &mut crate::classification::Classification,
    openings: &mut ThreadOpenings,
    include_system: bool,
    writes: Writes,
    ending: bool,
) -> Result<usize, OpError> {
    let total = recap_cap_count(
        held,
        classification,
        include_system,
        &std::collections::HashSet::new(),
    );
    if include_system || !(ending || total >= MAX_RECAP_MESSAGES) {
        return Ok(total);
    }
    let unplaced = openings
        .place(state, caller, channel, held, seen, classification, writes)
        .await?;
    Ok(recap_cap_count(
        held,
        classification,
        include_system,
        &unplaced,
    ))
}

/// One recap window cut to the newest rows [`MAX_RECAP_MESSAGES`] allows,
/// with whether the cut omitted anything (`#3468`).
///
/// Only after every opening has taught the view, or replies an opening
/// hides would keep ordinary rows out of a window with room for them.
/// Hidden rows standing among the newest visible ones stay for the gate,
/// and exactly the ceiling cuts nothing.
fn recap_cut(
    held: &[Message],
    classification: &crate::classification::Classification,
    include_system: bool,
) -> (Vec<Message>, bool) {
    let mut held = held.to_vec();
    held.sort_by_key(|message| (message.created_ms().unwrap_or(i64::MAX), message.id.clone()));
    held.dedup_by(|next, kept| next.id == kept.id);
    if recap_cap_count(
        &held,
        classification,
        include_system,
        &std::collections::HashSet::new(),
    ) <= MAX_RECAP_MESSAGES
    {
        return (held, false);
    }
    let mut remaining = MAX_RECAP_MESSAGES;
    let mut cutoff = 0;
    for (index, message) in held.iter().enumerate().rev() {
        if include_system || !classification.is_system_message(message) {
            remaining -= 1;
            if remaining == 0 {
                cutoff = index;
                break;
            }
        }
    }
    (held.split_off(cutoff), true)
}

/// A recap window gated under `classification` (`#3468`): sorted,
/// de-duplicated, stamped and noise-marked, hidden infrastructure left out
/// and placeholders counted beside what's left.
///
/// The held copy's rows arrive unstamped and unmarked, as the cache holds
/// them, and nothing here used to prepare them — a cached recap printed
/// placeholders its own noise count never saw, with no spoken time or
/// prepared body on any row. Classing the window is what puts the stamp in
/// the one place both walks share, so the copy and the provider now answer
/// the same window the same way. The classification stamps first and noise
/// reads the taught view, for the reason [`classify_messages`] gives.
fn recap_gate(
    state: &AppState,
    held: &[Message],
    classification: &crate::classification::Classification,
    noise_base: &crate::noise::NoiseFilter,
    include_system: bool,
) -> (Vec<Message>, usize) {
    let mut held = held.to_vec();
    held.sort_by_key(|message| (message.created_ms().unwrap_or(i64::MAX), message.id.clone()));
    held.dedup_by(|next, kept| next.id == kept.id);
    stamp(state, &mut held);
    classification.stamp_messages(&mut held);
    noise_with(noise_base.clone(), classification).mark(&mut held);
    let held: Vec<Message> = held
        .into_iter()
        .filter(|message| include_system || message.system.is_none())
        .collect();
    let noise = held.iter().filter(|message| message.placeholder()).count();
    (
        held.into_iter()
            .filter(|message| !message.placeholder())
            .collect(),
        noise,
    )
}

/// The threads `visible` stands in, in the order it first meets them.
fn recap_threads(visible: &[Message]) -> Vec<String> {
    let mut threads: Vec<String> = Vec::new();
    for message in visible {
        if let Some(thread) = &message.thread {
            if !threads.contains(&thread.id) {
                threads.push(thread.id.clone());
            }
        }
    }
    threads
}

/// Thread openings as contexts, stamped and marked from the taught view
/// (`#3468`) before [`thread_context_from`] judges their placeholders: a held
/// opening arrived unmarked, so its placeholders used to stand as the
/// thread's first replies.
fn recap_contexts(
    state: &AppState,
    openings: Vec<(String, Vec<Message>, bool)>,
    classification: &crate::classification::Classification,
    noise_base: &crate::noise::NoiseFilter,
    since_ms: i64,
) -> std::collections::BTreeMap<String, crate::recap::ThreadContext> {
    openings
        .into_iter()
        .map(|(thread_id, mut all, truncated)| {
            stamp(state, &mut all);
            classification.stamp_messages(&mut all);
            noise_with(noise_base.clone(), classification).mark(&mut all);
            (thread_id, thread_context_from(all, since_ms, truncated))
        })
        .collect()
}

/// The end of either recap walk (`#3468`): the window gated again now that
/// the openings have taught the view, its read state read from that same
/// view, and the answer assembled.
///
/// Read state comes from [`dismissed_within`] rather than the store's
/// dismissals raw, which is what this used to read: a mark written before a
/// thread was classed labelled a weekly envelope Done, and one written
/// before the owner joined came back with the thread. The openings ride
/// beside the window in that question, because their rows carry a Done tag
/// of their own and a set taken over the window alone would call every one
/// of them unread.
///
/// # Errors
///
/// The store's own error, where a configured store can't answer.
#[allow(clippy::too_many_arguments)]
async fn recap_finish(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: ChannelInfo,
    since_ms: i64,
    until_ms: i64,
    held: &[Message],
    contexts: std::collections::BTreeMap<String, crate::recap::ThreadContext>,
    classification: &crate::classification::Classification,
    noise_base: &crate::noise::NoiseFilter,
    include_system: bool,
    truncated: bool,
    pending: bool,
    checked_ms: Option<i64>,
) -> Result<crate::recap::RecapResponse, OpError> {
    let (visible, noise) = recap_gate(state, held, classification, noise_base, include_system);
    let threads = recap_threads(&visible);
    let mut asked: Vec<Message> = visible.clone();
    for context in contexts.values() {
        asked.extend(context.root.iter().cloned());
        asked.extend(context.opening.iter().cloned());
    }
    asked.sort_by_key(|message| (message.created_ms().unwrap_or(i64::MAX), message.id.clone()));
    asked.dedup_by(|next, kept| next.id == kept.id);
    let dismissed: std::collections::HashSet<MessageId> =
        dismissed_within(state, caller, &channel.id, &asked, Some(classification))
            .await?
            .into_iter()
            .collect();
    let read_mark = match state.store.read_mark(&channel.id).await {
        Ok(mark) => mark.map(|mark| crate::recap::RecapReadMark {
            last_read: mark.last_read,
            marked_at_ms: mark.marked_at_ms,
        }),
        Err(crate::store::StoreError::Unavailable(_)) => None,
        Err(error) => return Err(error.into()),
    };
    Ok(assemble_recap(
        channel, since_ms, until_ms, visible, dismissed, read_mark, noise, truncated, pending,
        checked_ms, contexts, threads,
    ))
}

/// One thread's opening from a walk of it (held or upstream): its root and first
/// replies before the window, or a truncated context when the walk did not reach
/// the thread's start. Noise is never listed, in an opening as in the window,
/// but a placeholder root still stands as the root (`#3468` review):
/// dropping it before choosing one promoted the first reply in its place,
/// which then carried the thread's start time and title. The group skips
/// listing the placeholder, so what survives is its identity, not its text.
fn thread_context_from(
    mut all: Vec<Message>,
    since_ms: i64,
    walk_truncated: bool,
) -> crate::recap::ThreadContext {
    all.sort_by_key(|message| (message.created_ms().unwrap_or(i64::MAX), message.id.clone()));
    all.dedup_by(|next, kept| next.id == kept.id);
    // Only a walk that reached the thread's start may call its oldest message the root.
    let Some(root) = all.first().cloned().filter(|_| !walk_truncated) else {
        return crate::recap::ThreadContext {
            root: None,
            opening: Vec::new(),
            hidden_before: None,
            truncated: true,
        };
    };
    let before_window: Vec<Message> = all
        .iter()
        .skip(1)
        .filter(|message| !message.placeholder())
        .filter(|message| message.created_ms().is_some_and(|ms| ms < since_ms))
        .cloned()
        .collect();
    let opening: Vec<Message> = before_window
        .iter()
        .take(crate::recap::CONTEXT_REPLIES)
        .cloned()
        .collect();
    let hidden_before = Some(before_window.len().saturating_sub(opening.len()));
    crate::recap::ThreadContext {
        root: Some(root),
        opening,
        hidden_before,
        truncated: walk_truncated,
    }
}

/// One scope's held copy walked back to `since_ms` (or its start): the messages the
/// cache holds of it, when its newest end was last checked, and whether the walk
/// proves it reached `since_ms` (or the scope's start) with nothing missing.
struct HeldScope {
    messages: Vec<Message>,
    checked_ms: Option<i64>,
    complete: bool,
}

/// Walk one held scope back to `since_ms` from the cache alone (`#2280` S3), spending
/// held pages out of `pages_left` (shared across a whole recap, so the answer is
/// bounded local work as the upstream walk is bounded provider work). No provider
/// call begins here, at any scope.
async fn held_scope_window(
    state: &AppState,
    channel: &ChannelId,
    view: crate::threads::TimelineView,
    thread_id: Option<&str>,
    since_ms: i64,
    pages_left: &mut usize,
) -> HeldScope {
    let ask = Ask::Timeline {
        view,
        thread: thread_id.map(str::to_owned),
        limit: usize::from(MAX_PAGE),
    };
    if *pages_left == 0 {
        return HeldScope {
            messages: Vec::new(),
            checked_ms: None,
            complete: false,
        };
    }
    *pages_left -= 1;
    // Recap's scope, whole (`#3468`): the rows are raw and the caller gates
    // them, and a Main or thread scope serves neither the copy's thread
    // counts nor the doubt a Flat synthesis would name. The thread LIST is
    // the exception, and its caller passes the reader's set there, because
    // a list has no cursor and its limit has to follow what it may list.
    let Some(stale) = state
        .message_cache
        .stale_timeline(channel, &ask, &Excluded::default())
        .await
    else {
        return HeldScope {
            messages: Vec::new(),
            checked_ms: None,
            complete: false,
        };
    };
    let checked_ms = stale.checked_ms;
    // The copy's own doubt travels with the scope (`#3468`), as it does
    // for a cache count. A pushed snippet the copy withheld isn't among
    // these rows, so a walk that reaches `since_ms` below it has still
    // missed a message, and the same holds for a gap or a dropped change
    // the doubt names. Reading only where the rows end left such a scope
    // complete, and the recap neither pended nor filled behind itself.
    let mut doubted = stale.incomplete.is_some();
    if stale.reaches_start {
        return HeldScope {
            messages: stale.messages,
            checked_ms,
            complete: !doubted,
        };
    }
    let mut held = stale.messages;
    loop {
        let Some(oldest) = held
            .iter()
            .min_by_key(|message| (message.created_ms().unwrap_or(i64::MAX), message.id.clone()))
        else {
            // A listed but empty scope is whole: nothing older exists in it to miss.
            return HeldScope {
                messages: held,
                checked_ms,
                complete: !doubted,
            };
        };
        let Some(at_ms) = oldest.created_ms() else {
            return HeldScope {
                messages: held,
                checked_ms,
                complete: false,
            };
        };
        if at_ms <= since_ms {
            return HeldScope {
                messages: held,
                checked_ms,
                complete: !doubted,
            };
        }
        if *pages_left == 0 {
            return HeldScope {
                messages: held,
                checked_ms,
                complete: false,
            };
        }
        *pages_left -= 1;
        let oldest_id = oldest.id.clone();
        let Some(below) = state
            .message_cache
            .held_below(
                channel,
                &ask,
                (at_ms, oldest_id.as_str()),
                MAX_RECAP_MESSAGES,
                &Excluded::default(),
            )
            .await
        else {
            return HeldScope {
                messages: held,
                checked_ms,
                complete: false,
            };
        };
        // Every step's own doubt, before any return can lose it (`#3468`):
        // a snippet withheld below the newest page, or rows no claim
        // reaches, leave a hole inside the stretch they stand in however
        // far the walk then goes. A covered suffix isn't that. Its rows
        // are gap-free up to the page they step back from, so keeping them
        // and stepping again from their oldest is how the walk crosses
        // `since_ms` without a hole; where it must go past the gap below
        // them instead, the next step can't prove a stretch spanning that
        // gap and says so in its turn.
        doubted |= below.rows_doubted;
        if below.messages.is_empty() {
            return HeldScope {
                messages: held,
                checked_ms,
                complete: !doubted && below.proven && !below.has_more,
            };
        }
        let has_more = below.has_more;
        held.extend(below.messages);
        held.sort_by_key(|message| (message.created_ms().unwrap_or(i64::MAX), message.id.clone()));
        held.dedup_by(|next, kept| next.id == kept.id);
        if !has_more {
            return HeldScope {
                messages: held,
                checked_ms,
                complete: !doubted && below.proven,
            };
        }
    }
}

/// The older of two checked instants; an unchecked scope makes the whole unchecked.
fn checked_min(held: Option<i64>, scope: Option<i64>) -> Option<i64> {
    match (held, scope) {
        (Some(held), Some(scope)) => Some(held.min(scope)),
        _ => None,
    }
}

/// The checked instant and completeness a held recap may claim once every
/// opening has taught the view, from Main's and the thread list's own
/// evidence beside each thread scope the walk read (`#3468`).
///
/// A thread's evidence is kept rather than applied as its scopes are read,
/// because an opening is often the first read to prove a pre-window weekly
/// root. Applying it on the spot let that opening, and the replies scope
/// read before it, make the answer pending or date it by an old check for
/// a thread the second gate then left out — the fill behind the answer
/// would run, and the reader would be told the copy was still filling, on
/// account of infrastructure nobody showed them. Threads the walk already
/// knew were hidden never got that say, and now one it learned about late
/// doesn't either.
///
/// What stands is judged by the taught classification rather than by the
/// groups. A thread whose in-window rows are placeholders alone makes no
/// group, and its incomplete scope still means the counts may grow, so
/// taking the groups as the list would call that answer settled when it
/// isn't. Shown infrastructure stands where it stands, evidence included.
fn apply_recap_thread_scopes(
    mut checked_ms: Option<i64>,
    mut complete: bool,
    scopes: Vec<(String, Option<i64>, bool)>,
    classification: &crate::classification::Classification,
    include_system: bool,
) -> (Option<i64>, bool) {
    for (thread_id, scope_checked_ms, scope_complete) in scopes {
        if include_system || !classification.is_system(&thread_id) {
            checked_ms = checked_min(checked_ms, scope_checked_ms);
            complete &= scope_complete;
        }
    }
    (checked_ms, complete)
}

/// What the thread list contributed to a held recap's checked instant
/// and completeness when it handed back no summaries, or when the walk
/// had no page left to ask for it (`#3468`).
///
/// `absent` is `None` for that last case alone. Main can spend the
/// shared bound's fiftieth page exactly as it crosses the window's
/// start, and a list nobody asked for proves nothing, so the answer is
/// incomplete while keeping the check Main really earned. Of the
/// absences the sink names, only a proven-empty list leaves completeness
/// standing; a channel that needs no list doesn't move the checked
/// instant either, since its Main was the whole read.
fn apply_recap_list_evidence(
    checked_ms: Option<i64>,
    complete: bool,
    absent: Option<crate::cache::sink::AbsentThreadList>,
) -> (Option<i64>, bool) {
    use crate::cache::sink::AbsentThreadList;
    match absent {
        None => (checked_ms, false),
        Some(AbsentThreadList::NotNeeded) => (checked_ms, complete),
        Some(AbsentThreadList::ProvenEmpty(list_checked_ms)) => {
            (checked_min(checked_ms, list_checked_ms), complete)
        }
        Some(AbsentThreadList::Doubted(list_checked_ms)) => {
            (checked_min(checked_ms, list_checked_ms), false)
        }
    }
}

/// The claim one recap fill of one window runs under: a second request for the same
/// window while it runs starts no second walk. Named here so a test can wait for it.
fn recap_fill_key(channel: &ChannelId, since_ms: i64, until_ms: i64) -> RefreshKey {
    RefreshKey {
        channel: channel.clone(),
        read: format!("recap:{since_ms}:{until_ms}"),
    }
}

/// A recap answered from the held copy at once (`#2280` S3): Main's held walk plus
/// each active thread's, dated by the oldest check among them, `pending` unless
/// every scope proved the window and was checked at or after its end. A caller
/// whose scope holds a fill grant (and only such a caller) schedules the bounded
/// fill behind it; a read-scope caller schedules nothing and is answered exactly
/// the same, to be filled by the server's independent backfill.
async fn recap_from_cache(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: ChannelInfo,
    since_ms: i64,
    until_ms: i64,
    include_system: bool,
) -> Result<crate::recap::RecapResponse, OpError> {
    use crate::threads::TimelineView;
    let in_window = |message: &Message| {
        message
            .created_ms()
            .is_some_and(|ms| ms >= since_ms && ms < until_ms)
    };
    // Resolved whole before the copy is asked anything (`#3468`), surfacing
    // from the held replies included. That's what lets this walk skip a
    // hidden thread where the upstream one may not: the copy has already
    // said whether the owner joined it, so reading its scope would spend
    // the shared page bound on rows the answer leaves out.
    let writes = Writes::for_caller(caller);
    let mut classification = resolved_classification(state, &channel.id, writes).await?;
    let noise_base = crate::noise::filter_for(state, &channel.id).await;
    let mut pages_left = MAX_RECAP_PAGES;
    let main = held_scope_window(
        state,
        &channel.id,
        TimelineView::Main,
        None,
        since_ms,
        &mut pages_left,
    )
    .await;
    let mut checked_ms = main.checked_ms;
    let mut complete = main.complete;
    let mut held = main.messages;
    teach_messages(state, &channel.id, &mut classification, &held, writes).await?;

    // Threads active in the window: named by a held message's thread (its root's last
    // activity may be in-window though the root is older), or by the held thread list.
    // Collected whole first, because the list's summaries may class a thread
    // Main named and the fill behind this answer wants every one of them.
    let mut candidate_ids: Vec<String> = Vec::new();
    let mut note_thread = |id: &str| {
        if !candidate_ids.iter().any(|held| held == id) {
            candidate_ids.push(id.to_owned());
        }
    };
    for message in &held {
        if let Some(thread) = &message.thread {
            let active = in_window(message)
                || thread
                    .last_reply_at
                    .as_deref()
                    .and_then(crate::clock::instant_ms)
                    .is_some_and(|ms| ms >= since_ms);
            if active {
                note_thread(&thread.id.clone());
            }
        }
    }
    let mut summaries: Vec<crate::threads::ThreadSummary> = Vec::new();
    if pages_left == 0 {
        (checked_ms, complete) = apply_recap_list_evidence(checked_ms, complete, None);
    } else {
        pages_left -= 1;
        let ask = Ask::Timeline {
            view: TimelineView::Threads,
            thread: None,
            limit: MAX_RECAP_MESSAGES,
        };
        // The reader's set, here and nowhere else in this walk (`#3468`): a
        // thread list has no cursor, so its limit and its has-more follow
        // what it may list, and a list full of weekly threads shouldn't push
        // ordinary ones out of the window.
        let excluded = classification.excluded_system(include_system);
        let list = state
            .message_cache
            .stale_timeline(&channel.id, &ask, &excluded)
            .await;
        if list.is_none() {
            // The same local read of the same scope, so it charges no
            // second page (`#3468`): an absent list still says whether
            // the channel is threadless or merely unlistable.
            let absent = state
                .message_cache
                .absent_thread_list(&channel.id, &ask, &excluded)
                .await;
            (checked_ms, complete) = apply_recap_list_evidence(checked_ms, complete, Some(absent));
        }
        if let Some(list) = list {
            checked_ms = checked_min(checked_ms, list.checked_ms);
            // The list's doubt and its limit, on the same terms as a
            // scope's: threads the copy couldn't list, or ones past
            // what it was asked for, may hold in-window replies this
            // walk never names.
            complete &= list.incomplete.is_none() && !list.has_more;
            summaries = list.threads;
            // Taught before any thread is chosen, since a forum name in a
            // summary may be the only evidence a thread Main named stands in.
            teach_page(
                state,
                &channel.id,
                &mut classification,
                &crate::threads::TimelinePage {
                    threads: summaries.clone(),
                    ..crate::threads::TimelinePage::default()
                },
                writes,
            )
            .await?;
            for summary in &summaries {
                // At or after the window's start, as the upstream sweep
                // and the fill walk both judge it (`#3468`): a summary
                // names a thread's latest activity, so one updated again
                // after `until_ms` may still hold replies inside the
                // window, and requiring the latest activity to stand
                // there dropped exactly those threads when their roots
                // sat below the Main walk. A root created at or after the
                // window's end is the one summary that can't stand in it,
                // replies included, so it spends none of the shared bound.
                let active =
                    crate::clock::instant_ms(&summary.updated_at).is_some_and(|ms| ms >= since_ms);
                let rooted_before_end = summary
                    .root
                    .as_ref()
                    .and_then(Message::created_ms)
                    .is_none_or(|ms| ms < until_ms);
                if active && rooted_before_end {
                    note_thread(&summary.id.clone());
                }
            }
        }
    }
    // Hidden threads leave before the shared page bound is spent on them
    // (`#3468`), and before their completeness can make this answer pending.
    // The whole list stays in hand for the fill, which isn't gated. What
    // each remaining thread's scopes proved is kept by thread rather than
    // applied here, since an opening below may yet prove one of them
    // infrastructure ([`apply_recap_thread_scopes`]).
    let mut thread_scopes: Vec<(String, Option<i64>, bool)> = Vec::new();
    let fill_threads = candidate_ids.clone();
    let thread_ids: Vec<String> = candidate_ids
        .into_iter()
        .filter(|thread_id| include_system || !classification.is_system(thread_id))
        .collect();
    for thread_id in &thread_ids {
        let replies = held_scope_window(
            state,
            &channel.id,
            TimelineView::Thread,
            Some(thread_id),
            since_ms,
            &mut pages_left,
        )
        .await;
        thread_scopes.push((thread_id.clone(), replies.checked_ms, replies.complete));
        held.extend(replies.messages);
    }
    // Everything the scopes brought, with the list's summaries beside it
    // (`#3468`): a thread's replies may name a root only its summary carries,
    // and the roots in hand have to win over a remembered hub copy. Those
    // roots stay in hand for the unplaced check below, since a thread the
    // list placed shouldn't read as one nobody could place merely because
    // an opening past the bound never got read.
    let summary_roots: Vec<Message> = summaries
        .iter()
        .filter_map(|summary| summary.root.clone())
        .collect();
    teach_page(
        state,
        &channel.id,
        &mut classification,
        &crate::threads::TimelinePage {
            messages: held.clone(),
            threads: summaries,
            ..crate::threads::TimelinePage::default()
        },
        writes,
    )
    .await?;

    let mut window_held: Vec<Message> = held
        .iter()
        .filter(|message| in_window(message))
        .cloned()
        .collect();
    window_held
        .sort_by_key(|message| (message.created_ms().unwrap_or(i64::MAX), message.id.clone()));
    window_held.dedup_by(|next, kept| next.id == kept.id);
    let (candidates, _) = recap_gate(
        state,
        &window_held,
        &classification,
        &noise_base,
        include_system,
    );

    // Thread openings, from each thread's held scope walked to its start.
    let threads = recap_threads(&candidates);
    let mut openings: Vec<(String, Vec<Message>, bool)> = Vec::new();
    for thread_id in &threads {
        if openings.len() >= MAX_RECAP_CONTEXT_THREADS {
            break;
        }
        let has_root = candidates.iter().any(|message| {
            message
                .thread
                .as_ref()
                .is_some_and(|thread| thread.id == *thread_id && thread.is_root)
        });
        if has_root {
            continue;
        }
        let opening = held_scope_window(
            state,
            &channel.id,
            TimelineView::Thread,
            Some(thread_id),
            i64::MIN,
            &mut pages_left,
        )
        .await;
        thread_scopes.push((thread_id.clone(), opening.checked_ms, opening.complete));
        // As a thread detail teaches (`#3468`): the scope may reach neither
        // the root nor the owner's reply, so the held record and the hub's
        // copies count beside the rows themselves.
        teach_thread_page(
            state,
            &channel.id,
            &mut classification,
            &crate::threads::TimelinePage {
                messages: opening.messages.clone(),
                ..crate::threads::TimelinePage::default()
            },
            thread_id,
            writes,
        )
        .await?;
        held.extend_from_slice(&opening.messages);
        openings.push((thread_id.clone(), opening.messages, !opening.complete));
    }
    surface_owner_replies(state, &channel.id, &mut classification, &held, writes).await?;
    // Cut only now (`#3468`), as the upstream walk does: an opening may
    // hide replies or surface a thread, and either one moves which rows
    // the ceiling has room for. Exactly the ceiling cuts nothing, so a
    // complete copy at the bound isn't truncated for reaching it.
    let (window_held, bound_cut) = recap_cut(&window_held, &classification, include_system);
    // The upstream walk's final question, over the cut window the answer
    // carries (`#3468`): replies nobody could place still stand, because
    // a recap isn't a count, but the counts beside them may include
    // infrastructure, placeholders included. `truncated` carries it
    // rather than `pending` where a bound is what left the thread
    // unplaced; an opening the copy couldn't prove already pends through
    // its scope evidence above.
    let unplaced = {
        let mut evidence = held.clone();
        evidence.extend(summary_roots);
        !ThreadOpenings {
            openings: openings.clone(),
        }
        .unplaced(&window_held, &evidence, &classification)
        .is_empty()
    };
    let contexts = recap_contexts(state, openings, &classification, &noise_base, since_ms);
    // Only now, with surfacing settled as well as the openings taught, so
    // a thread an owner's reply brought back keeps its say over pending
    // and one an opening hid loses it (`#3468`).
    (checked_ms, complete) = apply_recap_thread_scopes(
        checked_ms,
        complete,
        thread_scopes,
        &classification,
        include_system,
    );

    let fresh = checked_ms.is_some_and(|checked| checked >= until_ms);
    let pending = !complete || !fresh;
    if pending {
        // Every thread this walk met, hidden ones included, and the fill
        // reads the provider's own list besides: what the copy should hold
        // doesn't depend on who asked for the window (`#3468`).
        spawn_recap_fill(state, caller, &channel, since_ms, until_ms, fill_threads);
    }
    recap_finish(
        state,
        caller,
        channel,
        since_ms,
        until_ms,
        &window_held,
        contexts,
        &classification,
        &noise_base,
        include_system,
        bound_cut || pending || unplaced,
        pending,
        checked_ms,
    )
    .await
}

/// Begin one Discuss preview page behind its held answer (`#3202
/// vibe-talk-discuss-preview-cache-only`), answering `(pending, blocked)`.
/// The recap fill's chained offer is the machinery, never a bare `Before`
/// page: rows without a listing claim are excluded by the held walk, so a
/// landed page would be re-walked for ever. One page at a time under the
/// view's backward claim, with the older walk's backoff and end event:
/// backed off, or nowhere for a page to land (no cache, route or grant,
/// a copy that writes no rows, an oldest row with no instant), is
/// blocked; a claim another read holds is pending, and no second read
/// begins. A provider error, a writer that did not apply the page, and a
/// page after which the held walk holds no more (empty, or rows a shape
/// proves no listing for) all count as failure for the backoff, so an
/// empty or unprovable thread is not re-read on every preview. The page
/// is asked as the in-band step always asked it — before the oldest held
/// row's own id — so a provider that issues only its own cursors refuses
/// it, backs off, and says blocked, exactly the bound `All` already met.
fn spawn_discuss_preview_page(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelId,
    thread_id: &str,
    held: &[Message],
) -> (bool, bool) {
    use crate::threads::TimelineView;
    let oldest = held
        .iter()
        .min_by_key(|message| (message.created_ms().unwrap_or(i64::MAX), message.id.clone()));
    let (before, below_ms) = match oldest {
        Some(oldest) => match oldest.created_ms() {
            Some(at_ms) => (Some(oldest.id.as_str().to_owned()), Some(at_ms)),
            None => return (false, true),
        },
        None => (None, None),
    };
    let key = RefreshKey::timeline_backward(channel.clone(), TimelineView::Thread, Some(thread_id));
    if state.older_walks.backed_off(&key) {
        return (false, true);
    }
    let cursor = before.clone().unwrap_or_default();
    let Some(claim) = state.older_walks.claim_or_wait(&key, &cursor, || {
        state.message_cache.claim_refresh(key.clone())
    }) else {
        return (true, false);
    };
    let request = crate::threads::TimelineRequest {
        view: TimelineView::Thread,
        thread_id: Some(thread_id.to_owned()),
        before,
        after: None,
        limit: MAX_PAGE,
    };
    let Some(fill) = state
        .message_cache
        .begin_foreground(caller, channel)
        .filter(crate::cache::sink::Fill::writes_rows)
    else {
        let waiting = state.older_walks.release(&key, claim);
        publish_older_ends(state, channel, &request, waiting, false);
        return (false, true);
    };
    let held_count = held.len();
    let (state, channel, thread_id) = (state.clone(), channel.clone(), thread_id.to_owned());
    drop(tokio::spawn(
        crate::read_reason::ReadReason::OlderWalk.scope(crate::read_reason::hurry(
            false,
            async move {
                let read = fill_page_with(&state, &channel, &request, Some(fill), below_ms).await;
                let ok = match read {
                    Ok(page) if !page.messages.is_empty() => {
                        // Applied before the end is said, as a re-list is:
                        // a preview the event prompts must hold this page.
                        let applied = match state.message_cache.cache() {
                            Some(cache) => cache.barrier(RELIST_SETTLE).await,
                            None => false,
                        };
                        let walk = catchup_walk_scope(
                            &state,
                            &channel,
                            TimelineView::Thread,
                            Some(&thread_id),
                            MAX_RECAP_MESSAGES,
                        )
                        .await;
                        applied && walk.0.len() > held_count
                    }
                    _ => false,
                };
                state.older_walks.note_outcome(&key, ok);
                let waiting = state.older_walks.release(&key, claim);
                publish_older_ends(
                    &state,
                    &channel,
                    &request,
                    std::iter::once(request.before.clone().unwrap_or_default()).chain(waiting),
                    ok,
                );
            },
        )),
    ));
    (true, false)
}

/// Schedule the one bounded fill walk for a pending recap window, under the server's
/// refresher grant (`#2846 serve-off-upstream-first`): the test credential starts no
/// walk. Single-flight per window under
/// [`recap_fill_key`], paced by the refresh schedule like every behind read.
fn spawn_recap_fill(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelInfo,
    since_ms: i64,
    until_ms: i64,
    threads: Vec<String>,
) {
    if caller == crate::auth::Scope::TestRead {
        return;
    }
    let grant = crate::cache::FillGrant::server(crate::cache::ServerFill::Refresher);
    let key = recap_fill_key(&channel.id, since_ms, until_ms);
    let Some(claim) = state.message_cache.claim_refresh(key.clone()) else {
        return;
    };
    if !state.refresh_schedule.try_schedule(&key) {
        return;
    }
    let state = state.clone();
    let channel = channel.clone();
    drop(tokio::spawn(
        crate::read_reason::ReadReason::Backfill.scope(crate::read_reason::hurry(
            false,
            async move {
                let _claim = claim;
                let filled =
                    recap_fill_walk(&state, caller, &channel, since_ms, until_ms, grant, threads)
                        .await;
                state.refresh_schedule.note_outcome(&key, filled);
            },
        )),
    ));
}

/// One fill page: read upstream under `grant` and offer it. A walk's first page is
/// its newest listing; each later page is offered as older than the page before it
/// (`below_ms`, that page's oldest), the continuity a step back's claims rest on —
/// a bare `Before` offer under a fresh fill would be dropped as unproven.
async fn recap_fill_page(
    state: &AppState,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
    grant: crate::cache::FillGrant,
    below_ms: Option<i64>,
) -> Result<crate::threads::TimelinePage, ChatError> {
    let fill = state.message_cache.begin(&grant, channel);
    fill_page_with(state, channel, request, fill, below_ms).await
}

/// [`recap_fill_page`] under a fill begun by its caller, where the caller
/// had to know a page could land before it promised one (`#3202`).
async fn fill_page_with(
    state: &AppState,
    channel: &ChannelId,
    request: &crate::threads::TimelineRequest,
    fill: Option<crate::cache::sink::Fill>,
    below_ms: Option<i64>,
) -> Result<crate::threads::TimelinePage, ChatError> {
    let page = state.chat.fetch_timeline(channel, request).await?;
    if let Some(fill) = fill {
        match below_ms {
            Some(below_ms) => {
                fill.offer_older(request, &page, below_ms);
            }
            None => {
                fill.offer_timeline(request, crate::cache::observe::TimelineRead::Newest, &page);
            }
        }
    }
    Ok(page)
}

/// The oldest creation instant a page holds, for the next fill page's `below_ms`.
fn page_oldest_ms(page: &crate::threads::TimelinePage) -> Option<i64> {
    page.messages.iter().filter_map(Message::created_ms).min()
}

/// The bounded fill walk behind a pending recap: the Flat window back to `since_ms`
/// (or the `/page` range walk where Flat is refused), the threads list for threads
/// active in it, then each active thread — the first
/// [`MAX_RECAP_CONTEXT_THREADS`] to their starts (their openings), the rest back to
/// `since_ms`. At most [`MAX_RECAP_PAGES`] provider pages in all, each through the
/// provider's own budget as any read; `false` when the budget ran out or a read
/// failed, with what was read already offered.
async fn recap_fill_walk(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelInfo,
    since_ms: i64,
    until_ms: i64,
    grant: crate::cache::FillGrant,
    threads: Vec<String>,
) -> bool {
    use crate::threads::{TimelineRequest, TimelineView};
    let mut pages_left = MAX_RECAP_PAGES;
    let mut active = threads;
    let note_active = |active: &mut Vec<String>, id: &str| {
        if !active.iter().any(|held| held == id) {
            active.push(id.to_owned());
        }
    };

    // The window itself, Main first: its listings prove the coverage the next held
    // answer checks, which a Flat page's never do (its replies live in their threads).
    let mut before: Option<String> = None;
    let mut below_ms: Option<i64> = None;
    let mut flat_done = false;
    let mut flat_refused = false;
    while pages_left > 0 {
        pages_left -= 1;
        let request = TimelineRequest {
            view: TimelineView::Main,
            thread_id: None,
            before: before.clone(),
            after: None,
            limit: MAX_PAGE,
        };
        let page = match recap_fill_page(state, &channel.id, &request, grant, below_ms).await {
            Ok(page) => page,
            Err(error) if matches!(error.cause(), ChatError::Refused(_)) => {
                flat_refused = true;
                break;
            }
            Err(_) => return false,
        };
        if page.messages.is_empty() {
            flat_done = true;
            break;
        }
        below_ms = page_oldest_ms(&page);
        let reached = page
            .messages
            .iter()
            .filter_map(Message::created_ms)
            .min()
            .is_some_and(|oldest| oldest < since_ms);
        if !page.has_more || reached {
            flat_done = true;
            break;
        }
        match page.next_before {
            Some(next) if before.as_deref() != Some(next.as_str()) => before = Some(next),
            _ => break,
        }
    }
    if flat_refused {
        // No thread timelines: the range walk is the whole window, as the upstream
        // recap's fallback walks it. Each step fills under the caller's grant.
        let mut since_arg = crate::clock::iso_from_ms(since_ms);
        let until_arg = crate::clock::iso_from_ms(until_ms);
        while pages_left > 0 {
            pages_left -= 1;
            let step = match page(
                state,
                caller,
                channel.id.as_str(),
                PageRequest {
                    limit: Some(MAX_PAGE),
                    before: None,
                    since: Some(&since_arg),
                    until: Some(&until_arg),
                    hours: None,
                },
            )
            .await
            {
                Ok(step) => step,
                Err(_) => return false,
            };
            if !step.has_more {
                flat_done = true;
                break;
            }
            match step.next_since {
                Some(next) => since_arg = next,
                None => break,
            }
        }
        return flat_done;
    }
    if !flat_done {
        return false;
    }

    // Threads active in the window, from the provider's own list.
    let mut before: Option<String> = None;
    let mut below_ms: Option<i64> = None;
    while pages_left > 0 {
        pages_left -= 1;
        let request = TimelineRequest {
            view: TimelineView::Threads,
            thread_id: None,
            before: before.clone(),
            after: None,
            limit: MAX_PAGE,
        };
        let page = match recap_fill_page(state, &channel.id, &request, grant, below_ms).await {
            Ok(page) => page,
            Err(error) if matches!(error.cause(), ChatError::Refused(_)) => break,
            Err(_) => return false,
        };
        below_ms = page
            .threads
            .iter()
            .filter_map(|summary| crate::clock::instant_ms(&summary.updated_at))
            .min();
        let mut oldest_activity: Option<i64> = None;
        for summary in &page.threads {
            if let Some(ms) = crate::clock::instant_ms(&summary.updated_at) {
                oldest_activity = Some(oldest_activity.map_or(ms, |held: i64| held.min(ms)));
                if ms >= since_ms {
                    note_active(&mut active, &summary.id.clone());
                }
            }
        }
        if !page.has_more || oldest_activity.is_some_and(|ms| ms < since_ms) {
            break;
        }
        match page.next_before {
            Some(next) if before.as_deref() != Some(next.as_str()) => before = Some(next),
            _ => break,
        }
    }

    // Each active thread: openings first, to their starts; the rest to the window.
    for (index, thread_id) in active.iter().enumerate() {
        let to_start = index < MAX_RECAP_CONTEXT_THREADS;
        let mut before: Option<String> = None;
        let mut below_ms: Option<i64> = None;
        let mut thread_done = false;
        while pages_left > 0 {
            pages_left -= 1;
            let request = TimelineRequest {
                view: TimelineView::Thread,
                thread_id: Some(thread_id.clone()),
                before: before.clone(),
                after: None,
                limit: MAX_PAGE,
            };
            let page = match recap_fill_page(state, &channel.id, &request, grant, below_ms).await {
                Ok(page) => page,
                Err(error) if matches!(error.cause(), ChatError::Refused(_)) => {
                    thread_done = true;
                    break;
                }
                Err(_) => return false,
            };
            below_ms = page_oldest_ms(&page);
            if !page.has_more {
                thread_done = true;
                break;
            }
            let reached = page
                .messages
                .iter()
                .filter_map(Message::created_ms)
                .min()
                .is_some_and(|oldest| oldest < since_ms);
            if reached && !to_start {
                thread_done = true;
                break;
            }
            match page.next_before {
                Some(next) if before.as_deref() != Some(next.as_str()) => before = Some(next),
                _ => break,
            }
        }
        if !thread_done {
            return false;
        }
    }
    true
}

/// Assemble one recap answer from its visible window and thread contexts: a
/// visible thread with neither its root nor an opening still says its
/// opening was not read, then counts and groups. Shared by the upstream
/// walk and the held-copy answer (`#2280` S3).
#[allow(clippy::too_many_arguments)]
fn assemble_recap(
    channel: ChannelInfo,
    since_ms: i64,
    until_ms: i64,
    visible: Vec<Message>,
    dismissed: std::collections::HashSet<MessageId>,
    read_mark: Option<crate::recap::RecapReadMark>,
    noise: usize,
    truncated: bool,
    pending: bool,
    checked_ms: Option<i64>,
    mut contexts: std::collections::BTreeMap<String, crate::recap::ThreadContext>,
    threads: Vec<String>,
) -> crate::recap::RecapResponse {
    // Every visible thread, never the ones past a position in this list
    // (`#3468`). Classification and context openings share the
    // [`MAX_RECAP_CONTEXT_THREADS`] bound, and the second gate can move
    // the list under them: an opening that proves a
    // weekly root hides its thread, so the candidate that stood just past
    // the bound comes back as the last visible thread inside it, with no
    // opening and — while this skipped by position — nothing saying so. A
    // thread an owner's reply surfaced without an opening of its own lands
    // in the same place. There's no second round of openings for the slot
    // that frees up, since the bound is on requests and the case is a rare
    // one; what the answer owes the reader is the truncation, and a
    // missing context is exactly the evidence for it. One that was read
    // keeps whatever its own walk proved, truncated or not.
    for thread_id in &threads {
        let has_root = visible.iter().any(|message| {
            message
                .thread
                .as_ref()
                .is_some_and(|thread| thread.id == *thread_id && thread.is_root)
        });
        if !has_root {
            contexts
                .entry(thread_id.clone())
                .or_insert_with(|| crate::recap::ThreadContext {
                    root: None,
                    opening: Vec::new(),
                    hidden_before: None,
                    truncated: true,
                });
        }
    }
    // Three sides, because infrastructure has no read state to be on
    // either of the other two (`#3468`): counting it unread is the claim
    // the flag exists to keep off a window, and counting it Done would say
    // the owner had read something nobody showed them.
    let system = visible
        .iter()
        .filter(|message| message.system.is_some())
        .count();
    let done = visible
        .iter()
        .filter(|message| {
            message.system.is_none() && (dismissed.contains(&message.id) || message.bridge_warning)
        })
        .count();
    let counts = crate::recap::RecapCounts {
        done,
        unread: visible.len() - done - system,
        noise,
        system,
    };
    let groups = crate::recap::group_window(visible, &dismissed, &contexts);
    crate::recap::RecapResponse {
        channel,
        window: crate::recap::RecapWindow { since_ms, until_ms },
        read_mark,
        counts,
        truncated,
        pending,
        checked_ms,
        groups,
        untrusted_content_notice: crate::untrusted::NOTICE.to_owned(),
    }
}

/// What one dismissal or one restoration did.
#[derive(Clone, Debug, serde::Serialize)]
pub struct InboxChange {
    /// The channel, as configured here.
    pub channel: ChannelInfo,
    /// Exactly which messages changed state, oldest first.
    ///
    /// The list, not merely a count, and that is what makes the undo exact: a bulk clear reports
    /// the set it cleared, and putting that set back restores precisely what went — not "the last
    /// N", which is a different set the moment anything else has happened.
    pub messages: Vec<MessageId>,
}

/// The most ids one dismissal or one restoration may name. `#240 reading-bookmark`.
///
/// "Done through here" on a long backlog names every unread message above the row, and at one page
/// (99) a request that was 11 requests and 11 passes of the retention prune for a thousand
/// messages. At a thousand it is one transaction and one prune. Storage is bounded by the
/// retention cap ([`crate::store::Retention::max_dismissals`]) on every write whatever the batch,
/// and a thousand ids is about thirty kilobytes of JSON, far under the body limit.
pub const MAX_DISMISS_BATCH: usize = 1_000;

/// Mark messages as dealt with here. Write scope.
///
/// The configured-channel allowlist is checked without fetching the provider. The ids came from
/// an authenticated page's loaded snapshot and are bounded to [`MAX_DISMISS_BATCH`] per request.
/// This keeps a local archive action local even when the source provider is slow or unavailable.
///
/// A system id isn't marked (`#3453`), since a fold-read batch is exactly how a shown envelope
/// would arrive and a mark written now would grey the thread when it's surfaced later. The cache
/// places a reply and the store's own row places an unanswered root, both of them local; an id
/// neither can place still marks, or local Done would break on a copy that's merely behind; the
/// timed read drops that mark once the copy can place it, surfacing included. A surfaced
/// thread's stale mark is renewed first, since a repeated dismissal wouldn't move its instant
/// and the reader could never dismiss the old envelope at all. What comes back is the ids this
/// kept, so the undo stays exact.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] outside the allowlist, [`OpError::InvalidRange`] for an oversized
/// batch, or [`OpError::Store`].
pub async fn dismiss(
    state: &AppState,
    channel_id: &str,
    wanted: &[MessageId],
) -> Result<InboxChange, OpError> {
    // This is local inbox state. Re-reading the chat provider merely to prove that ids which the
    // authenticated browser just received still exist made a Done tap cost a full provider round
    // trip. Several taps then occupied every adapter worker and turned a local archive into a
    // burst of 20-second 502s. The channel allowlist remains the authority boundary; the batch
    // ceiling bounds storage growth from a malformed authenticated client.
    let channel = allowed(state, channel_id).await?;
    if wanted.len() > MAX_DISMISS_BATCH {
        return Err(OpError::InvalidRange);
    }
    let classification = resolved_classification(state, &channel.id, Writes::Store).await?;
    let kept = without_system_ids(state, &channel.id, &classification, wanted.to_vec()).await;
    renew_stale_ids(state, &channel.id, &classification, &kept).await?;
    state.store.dismiss(&channel.id, &kept).await?;
    Ok(InboxChange {
        channel,
        messages: kept,
    })
}

/// Declare bankruptcy: mark everything in the window at or before `through` as dealt with.
///
/// **The boundary is INCLUDED.** "Everything before this one" is what a person means when they
/// press on a row and give up on the backlog, and the row they pressed is part of what they are
/// giving up on. That is a decision, not an accident, and it is tested at the boundary.
///
/// **`limit` is the window the caller READ with, and it bounds what this can clear.** The same
/// number that was passed with the list the caller read, because "everything before this one"
/// means everything the reader was looking at — and a caller that read a three-message page must
/// not be able to clear a fifty-message backlog by naming the oldest row of the three. Passing
/// `None` means the default window. A `through` outside
/// the narrowed window is [`OpError::UnknownMessage`], which is the right refusal: the caller is
/// naming a boundary it did not display.
///
/// Contrast [`dismiss`], which takes no window: there the window is only a check that the named
/// ids exist, so narrowing it could only refuse an id the caller really did see.
///
/// Answers the exact set it cleared, so the undo is exact — which is what makes a bulk,
/// destructive action safe enough to offer at all. Messages already dealt with are not in it: they
/// did not change, and restoring them would resurrect something the reader cleared earlier and
/// never asked to see again.
///
/// **Nor is a message the owner's noise rules call read** (`#196 auto-read-noise`). The to-do list
/// this clears never showed one, so sweeping it up would clear a message the reader did not see —
/// and, worse, RECORD it: a dismissal outlives the rule, so removing the rule would no longer bring
/// the placeholder back, and an agent that later edits it into the real answer would find the
/// answer already dealt with. A placeholder stays read by being judged on every read, never by
/// being written down. A `through` that names a placeholder is still a valid boundary; only the
/// placeholder itself is left alone.
///
/// System traffic takes the same explicit skip (`#3453`), because it isn't noise and nothing else
/// here would leave it alone. A system boundary stays valid for free, which is why the internal
/// window has to remain unfiltered: exclusion lives in the routes, and a window that left system
/// out couldn't find a shown weekly root to stop at. A transcript the taught view can place takes
/// that skip beside system (`#3470`): settling rightly writes nothing for a known trace, so
/// without the question here the clearing would claim the hidden root and entries instead, put
/// them in the exact undo set, and spend the reader's dismissal bound on work the list never
/// showed — a bot named in `coding_agent_user_ids` included, since own-read not deciding it
/// doesn't leave it out of an unfiltered window.
///
/// # Errors
///
/// As [`dismiss`]. `through` must itself be in the window `limit` describes.
pub async fn declare_bankruptcy(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    through: &MessageId,
    limit: Option<u16>,
) -> Result<InboxChange, OpError> {
    let mut window = messages_for(
        state,
        caller,
        channel_id,
        limit,
        Wants::Window(Consumer::Bankruptcy),
    )
    .await?;
    let boundary = window
        .messages
        .iter()
        .position(|m| &m.id == through)
        .ok_or(OpError::UnknownMessage)?;
    // `#3453`: classed from the window itself, so a title-only weekly root
    // nobody has recorded still leaves its thread alone, and an owner reply
    // standing in the window surfaces its thread before anything clears.
    // Held roots too (`#3470` cold review): a small limit can leave the
    // root above the window while its replies stand inside it.
    let writes = Writes::for_caller(caller);
    let mut classification = classification_base(state, &window.channel.id, writes).await?;
    teach_messages_with_held_roots(
        state,
        &window.channel.id,
        &mut classification,
        &window.messages,
        None,
        writes,
    )
    .await?;
    // Noise again, from the view the window just taught (`#3470` delta
    // review). The window arrived with noise judged from the store alone,
    // before anyone classed it, so a placeholder in a thread this window
    // itself surfaced carried no flag and the clearing below trusted it.
    // Writing that dismissal is exactly what the noise module exists to
    // prevent, since an agent that edits the placeholder into the real
    // answer would find the answer already dealt with. The stamp comes
    // first, for [`classify_messages`]' reason: a stale system stamp
    // would keep the judge from seeing an ordinary thread, while the
    // filter's own system sets keep infrastructure out of noise.
    classification.stamp_messages(&mut window.messages);
    noise_for(state, &window.channel.id, &classification)
        .await
        .mark(&mut window.messages);
    // `#549 own-read-stored`: the owner's own messages this read is the first to meet start read,
    // and are already dealt with; any other of his is cleared like anyone's.
    let own = crate::own_read::settle(
        state,
        caller,
        &window.channel.id,
        &window.messages,
        Some(&classification),
    )
    .await;
    // Timed, so a surfaced thread's legacy mark doesn't read as already
    // dealt with and leave the exchange unread past a bankruptcy (`#3453`).
    let already = marks_that_count(
        state.store.dismissal_marks(&window.channel.id).await?,
        &window.messages,
        &classification,
    );
    let already: std::collections::HashSet<&str> =
        already.iter().map(|mark| mark.message.as_str()).collect();
    // By POSITION in the window, which is already sorted oldest-first, rather than by comparing
    // snowflakes here: the window is the ordering this server has, and a second ordering rule
    // beside it is a second thing to get wrong.
    let clearing: Vec<&Message> = window.messages[..=boundary]
        .iter()
        .filter(|m| {
            !m.noise
                && !own.contains(&m.id)
                && !classification.is_system_message(m)
                && !classification.is_transcript_message(m)
        })
        .filter(|m| !already.contains(m.id.as_str()))
        .collect();
    let targets: Vec<(MessageId, Option<String>)> = clearing
        .iter()
        .map(|m| {
            (
                m.id.clone(),
                m.thread.as_ref().map(|thread| thread.id.clone()),
            )
        })
        .collect();
    renew_stale_dismissals(state, &window.channel.id, &classification, &targets).await?;
    let clearing: Vec<MessageId> = clearing.iter().map(|m| m.id.clone()).collect();
    state.store.dismiss(&window.channel.id, &clearing).await?;
    Ok(InboxChange {
        channel: window.channel,
        messages: clearing,
    })
}

/// Put messages back into the to-do list. Write scope.
///
/// The undo. Not checked against the window, on purpose and unlike [`dismiss`]: this only ever
/// REMOVES rows, so an id that is not there costs nothing, and refusing a set because one of its
/// messages has since scrolled out of the window would make an undo fail exactly when the reader
/// most needs it.
///
/// Bounded to [`MAX_DISMISS_BATCH`] like a dismissal, so the undo of the largest batch one
/// dismissal may carry is one request too.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] outside the allowlist, [`OpError::InvalidRange`] for an oversized
/// batch, or [`OpError::Store`].
pub async fn restore(
    state: &AppState,
    channel_id: &str,
    wanted: &[MessageId],
) -> Result<InboxChange, OpError> {
    let channel = allowed(state, channel_id).await?;
    if wanted.len() > MAX_DISMISS_BATCH {
        return Err(OpError::InvalidRange);
    }
    // `#549 own-read-stored`: a message of his the live hub saw, drawn read on the page at once, may
    // be put back before its first read state reached the store. Decide what is waiting first, and
    // hold off any decision on its way while the put back deletes, so none lands after it.
    crate::own_read::decide_waiting(state).await;
    let _deciding = state.own_read.hold_decisions().await;
    state.store.restore(&channel.id, wanted).await?;
    Ok(InboxChange {
        channel,
        messages: wanted.to_vec(),
    })
}

/// "Apply to existing messages": mark read every message of the owner's this server has seen that
/// is not Done now, in every channel on the list. Write scope, and the OPERATOR's act alone — there
/// is no MCP tool. `#549 own-read-stored`; see [`crate::own_read`].
///
/// "Mark my own messages as read" decides where a message's read state STARTS, at its first sight;
/// this is the one act that reaches the messages already seen — those first seen while the setting
/// was off, and those he put back since. Each change names exactly what it marked, so the page's
/// undo puts back that set ([`restore`]) and nothing else.
///
/// # Errors
///
/// [`OpError::Store`] when no store is configured or it fails.
pub async fn apply_own_read(state: &AppState) -> Result<Vec<InboxChange>, OpError> {
    let listed = channels(state).await;
    let mut changes = Vec::new();
    for (channel, messages) in state.store.own_not_done().await? {
        let Some(info) = listed.iter().find(|info| info.id == channel) else {
            continue;
        };
        // `#3453`: a system message never enters `own_not_done` now that
        // `decide` skips it, and this covers the ones decided before their
        // thread was classed.
        let classification = resolved_classification(state, &channel, Writes::Store).await?;
        let messages = without_system_ids(state, &channel, &classification, messages).await;
        renew_stale_ids(state, &channel, &classification, &messages).await?;
        let marked = state.store.dismiss_own(&channel, &messages).await?;
        if !marked.is_empty() {
            changes.push(InboxChange {
                channel: info.clone(),
                messages: marked,
            });
        }
    }
    Ok(changes)
}

// --- messages read automatically -----------------------------------------------------------------
//
// `#196 auto-read-noise`. The rules and the one override. Neither is reachable from an MCP tool —
// the same reasoning as `#39 channel-alias`, and stronger here: a model that could add a rule could
// hide messages from the person it reports to. See `crate::noise` for the matcher and for why a
// rule is evaluated on every read rather than written down as dismissals.

/// The noise rules in force. Read scope: they are shown in Settings and they decide what every
/// read calls noise, so nothing about them is secret from a caller who can read the channels.
///
/// # Errors
///
/// [`OpError::Store`] when a configured store cannot be read. No store at all is the defaults.
pub async fn noise_rules(state: &AppState) -> Result<Vec<String>, OpError> {
    Ok(crate::noise::current_rules(state).await?)
}

/// Replace the noise rules. Write scope, and the OPERATOR's act alone — there is no MCP tool.
///
/// # Errors
///
/// [`OpError::Store`] for a list the validator refuses, when no store is configured, or when the
/// write fails.
pub async fn set_noise_rules(state: &AppState, rules: &[String]) -> Result<Vec<String>, OpError> {
    Ok(state.store.set_noise_rules(rules).await?)
}

/// Say that these messages are not noise, whatever the rules say. Write scope.
///
/// The rescue for a false positive. Checked against the allowlist and bounded to one page per
/// request, exactly as [`dismiss`] is, and for the same reason not checked against a fresh fetch:
/// the ids came from the page the owner is looking at.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] outside the allowlist, [`OpError::InvalidRange`] for an oversized
/// batch, or [`OpError::Store`].
pub async fn exempt_from_noise(
    state: &AppState,
    channel_id: &str,
    wanted: &[MessageId],
) -> Result<InboxChange, OpError> {
    let channel = allowed(state, channel_id).await?;
    if wanted.len() > usize::from(MAX_PAGE) {
        return Err(OpError::InvalidRange);
    }
    // No exemption for infrastructure (`#3470` cold review): it would keep
    // a placeholder unread after the thread surfaces, when nobody chose
    // that about an ordinary thread.
    let classification = resolved_classification(state, &channel.id, Writes::Store).await?;
    let kept = without_system_ids(state, &channel.id, &classification, wanted.to_vec()).await;
    state.store.exempt_from_noise(&channel.id, &kept).await?;
    Ok(InboxChange {
        channel,
        messages: kept,
    })
}

// --- pinned messages -------------------------------------------------------------------------------
//
// `#206 pin-message`. The owner's own pins: a message he wants to find again, kept by this server so
// it outlives a restart and shows on every device, filtered to from beside the search glass. OURS in
// the sense `#61 unread-status` gave the read marks — nothing is read from the chat service's own
// pinned messages and nothing is written back to them — and, like `#39 channel-alias`, the owner's
// act alone: there is no MCP tool for any of this, so a model can neither pin nor read the list.

/// Every pin in one channel, with the revision the list is at. Read scope: the pins
/// are copies of messages in a channel the caller may already read.
///
/// A pin standing in hidden system traffic stays out with it (`#3453`), by
/// the snapshot's thread id or by being an excluded root, and a root pin whose
/// snapshot is the exact weekly title derives as well. The records themselves
/// stay where they are and the revision doesn't move, since filtering a view
/// isn't a change to the pins. A shown system pin carries the stamp, decided
/// here and never stored, so a page can mark it and keep it out of read
/// actions without holding its thread elsewhere. A reply pinned with no
/// thread id is placed through the copy and then the hub; one neither can
/// place stands rather than guessing.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] outside the allowlist; [`OpError::Store`] when no store is
/// configured or the read fails.
pub async fn pins(
    state: &AppState,
    channel_id: &str,
    show_system: bool,
) -> Result<(ChannelInfo, crate::store::Pins), OpError> {
    let channel = allowed(state, channel_id).await?;
    let mut pins = state.store.pins(&channel.id).await?;
    let classification = resolved_classification(state, &channel.id, Writes::Memory).await?;
    let unplaced: Vec<MessageId> = pins
        .pins
        .iter()
        .filter(|pin| pin.snapshot.thread_id.is_none())
        .map(|pin| pin.snapshot.message_id.clone())
        .collect();
    let placed = placed_threads(state, &channel.id, &unplaced).await;
    pins.pins.retain_mut(|pin| {
        let thread = pin.snapshot.thread_id.as_deref().or_else(|| {
            placed
                .get(pin.snapshot.message_id.as_str())
                .and_then(Option::as_deref)
        });
        pin.system = classification
            .system_stamp_row(thread, pin.snapshot.message_id.as_str())
            .or_else(|| pin_system_stamp(&classification, &channel.id, &pin.snapshot));
        if pin.system.is_some() {
            // The stamp wins over a transcript row here too, including the
            // title-only root no system row stands for yet.
            return show_system;
        }
        // A transcript pin stands (`#3470` cold review): see
        // `excluded_system`. `clear_thread_reading` keeps `pinned`
        // because an explicit record is the owner's choice, and this
        // route dropping it anyway left a pin nobody could unpin.
        true
    });
    Ok((channel, pins))
}

/// The system stamp a pin snapshot earns (`#3453`), or `None`.
///
/// One predicate for hiding and marking alike, so the two can't drift: the
/// store's row by thread or root id, or the exact weekly title, whole and
/// uncut, on a root nobody has recorded yet. A surfaced thread is ordinary,
/// so its title must not hide or mark the pin again.
fn pin_system_stamp(
    classification: &crate::classification::Classification,
    channel: &ChannelId,
    snapshot: &crate::store::PinSnapshot,
) -> Option<crate::system_threads::SystemThread> {
    classification
        .system_stamp_row(snapshot.thread_id.as_deref(), snapshot.message_id.as_str())
        .or_else(|| {
            ((snapshot.thread_root || snapshot.thread_id.is_none())
                && !snapshot.truncated
                && crate::system_threads::definition_week_of_root(&pin_snapshot_message(
                    channel, snapshot,
                ))
                .is_some()
                && !classification
                    .is_surfaced_row(snapshot.thread_id.as_deref(), snapshot.message_id.as_str()))
            .then(|| crate::system_threads::SystemThread {
                kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                source: crate::system_threads::SOURCE_TITLE.to_owned(),
            })
        })
}

/// A pin snapshot as the message it was taken from, as far as the snapshot
/// kept it (`#3470`). Classification reaches a title only through the typed
/// entry points, whose parser is private for a reason, so a snapshot gets
/// judged as a root or a reply by what it recorded rather than by a caller
/// handing its text to a parser. Fields the snapshot didn't keep stand
/// empty; nothing here reads them.
fn pin_snapshot_message(channel: &ChannelId, snapshot: &crate::store::PinSnapshot) -> Message {
    Message {
        system: None,
        thread: snapshot
            .thread_id
            .as_ref()
            .map(|thread| crate::threads::MessageThread {
                class: None,
                system: None,
                hue: None,
                display_name: None,
                summary: None,
                id: thread.clone(),
                root_message_id: snapshot.thread_root.then(|| snapshot.message_id.clone()),
                is_root: snapshot.thread_root,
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
            }),
        id: snapshot.message_id.clone(),
        channel_id: channel.clone(),
        author: snapshot.author.clone(),
        author_id: snapshot.author_id.clone(),
        author_is_bot: snapshot.author_is_bot,
        timestamp: snapshot.timestamp.clone(),
        spoken_time: String::new(),
        edited_timestamp: None,
        reply_to: None,
        content: snapshot.content.clone(),
        spoken_content: String::new(),
        content_html: String::new(),
        noise: false,
        bridge_warning: false,
        labels: Vec::new(),
        plain_labels: Vec::new(),
        manual_labels: Vec::new(),
        reactions: None,
        heading: None,
        mentions: Vec::new(),
        upstream_url: None,
        upstream_app_url: None,
        op_key: None,
        observed_ms: None,
        sent_refs: Vec::new(),
        sent_vestigial: false,
    }
}

/// Pin one message, keeping `snapshot` of it. Write scope.
///
/// Checked against the allowlist and NOT against a fresh fetch, for the reason [`dismiss`] is
/// not: the snapshot came from the page the owner is looking at, and a pin that cost a provider
/// round trip would be slow exactly when the provider is. The allowlist is what keeps the table
/// from growing one channel at a time, and [`crate::store::MAX_PINS_PER_CHANNEL`] what bounds it
/// inside one.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] outside the allowlist; [`OpError::Store`] for a snapshot the store
/// refuses, when no store is configured, or when the write fails.
pub async fn pin(
    state: &AppState,
    channel_id: &str,
    snapshot: &crate::store::PinSnapshot,
) -> Result<(ChannelInfo, crate::store::PinChange), OpError> {
    let channel = allowed(state, channel_id).await?;
    // Classed before the write (`#3453`), so a store failure can't turn a pin
    // that landed into a 500. The answer carries the same serve-time stamp
    // the list does, or the page would fold an unmarked system pin in until
    // its next reload.
    let classification = resolved_classification(state, &channel.id, Writes::Memory).await?;
    let mut change = state.store.pin(&channel.id, snapshot).await?;
    if let Some(pin) = &mut change.pin {
        pin.system = pin_system_stamp(&classification, &channel.id, &pin.snapshot);
    }
    Ok((channel, change))
}

/// Unpin one message. Write scope. Unpinning a message that is not pinned is not an error.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] outside the allowlist; [`OpError::Store`] when no store is
/// configured or the write fails.
pub async fn unpin(
    state: &AppState,
    channel_id: &str,
    message: &MessageId,
) -> Result<(ChannelInfo, crate::store::PinChange), OpError> {
    let channel = allowed(state, channel_id).await?;
    let change = state.store.unpin(&channel.id, message).await?;
    Ok((channel, change))
}

/// This server's copies of some messages' texts (`#2279`), for the typed labels beside the
/// menu's. Never an upstream read: a label is this server's own, and an owner tap must not spend
/// the provider's budget. A message the cache does not hold whole is left out.
async fn held_texts(
    state: &AppState,
    channel: &ChannelId,
    messages: &[MessageId],
) -> std::collections::HashMap<MessageId, String> {
    let sink = Arc::clone(&state.message_cache);
    let channel_key = channel.clone();
    let wanted = messages.to_vec();
    tokio::task::spawn_blocking(move || {
        let mut out = std::collections::HashMap::new();
        let (Some(cache), Some(chan)) = (sink.cache(), sink.chan_key(&channel_key)) else {
            return out;
        };
        for id in wanted {
            if let Some(found) = cache.message(&chan, &id).served().flatten() {
                if !found.content_partial {
                    out.insert(id, found.message.content);
                }
            }
        }
        out
    })
    .await
    .unwrap_or_default()
}

/// The menu labels' revision, server-wide (`#2279`), from memory; `None` without a store.
#[must_use]
pub fn labels_revision(state: &AppState) -> Option<i64> {
    state
        .manual_labels
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .stored_revision()
}

/// Every message of one channel with a menu label, as served now (`#2279`). Read scope at the
/// route. Complete for the channel; each entry derived from this server's copy of the text when
/// it holds one. A message in hidden system traffic leaves with it (`#3470`), looked up by id in
/// the resolved classification before any text is derived, while a transcript's label stands:
/// a label is a choice the owner made about one message rather than a view of the channel, and
/// these routes carry no flag that could ask for a transcript back ([`excluded_system`]). The
/// revision doesn't move either way, since filtering a view isn't a change to the labels.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] outside the allowlist.
pub async fn channel_message_labels(
    state: &AppState,
    channel_id: &str,
    show_system: bool,
) -> Result<(ChannelInfo, Vec<crate::contract::LiveLabelsEvent>, i64), OpError> {
    let channel = allowed(state, channel_id).await?;
    let (held, revision) = {
        let index = state
            .manual_labels
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (index.channel(channel.id.as_str()), index.revision())
    };
    let classification = resolved_classification(state, &channel.id, Writes::Memory).await?;
    let excluded = excluded_system(&classification, show_system);
    let mut ids: Vec<MessageId> = held.keys().map(|id| MessageId(id.clone())).collect();
    if !excluded.is_empty() {
        let placed = placed_threads(state, &channel.id, &ids).await;
        ids.retain(|id| {
            !excluded.covers(
                placed.get(id.as_str()).and_then(Option::as_deref),
                id.as_str(),
            )
        });
    }
    let keep: std::collections::HashSet<String> =
        ids.iter().map(|id| id.as_str().to_owned()).collect();
    let held: std::collections::BTreeMap<String, Vec<String>> = held
        .into_iter()
        .filter(|(id, _)| keep.contains(id))
        .collect();
    let texts = held_texts(state, &channel.id, &ids).await;
    let groups = state
        .label_groups
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let mut messages: Vec<crate::contract::LiveLabelsEvent> = held
        .into_iter()
        .map(|(id, names)| {
            let id = MessageId(id);
            let text = texts.get(&id);
            let merged = crate::labels::merge(&groups, text.map_or("", String::as_str), &names);
            crate::contract::LiveLabelsEvent {
                channel_id: channel.id.clone(),
                message_id: id,
                labels: merged.labels,
                plain_labels: merged.plain,
                manual_labels: merged.manual,
                derived: text.is_some(),
                revision,
            }
        })
        .collect();
    messages.sort_by(|a, b| a.message_id.as_str().cmp(b.message_id.as_str()));
    Ok((channel, messages, revision))
}

/// What a message-label add or remove did (`#2279 vibe-talk-post-facto-labels`).
#[derive(Clone, Debug)]
pub struct MessageLabelOutcome {
    /// The message's labels after the call, as the live event carries them.
    pub event: crate::contract::LiveLabelsEvent,
    /// The name as normalized and stored.
    pub name: crate::labels::LabelName,
    /// Whether the call changed what is stored.
    pub changed: bool,
    /// For a remove: the label stays because the message text carries it.
    pub text_derived: bool,
}

/// Add (`present`) or remove one label of one message from its menu (`#2279
/// vibe-talk-post-facto-labels`). Write scope at the route. Idempotent.
///
/// Server-local: the label is kept in this server's store and merged into every serve of the
/// message ([`stamp`]); nothing is sent to the chat provider. The answer and the `labels` live
/// event carry the message's labels as re-derived from this server's copy of its text, when it
/// holds one (no upstream read is made for it). One log line, with no label name and no text.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] outside the allowlist; [`OpError::Store`] for a name the
/// normalizer refuses ([`crate::store::StoreError::BadId`], its reason the message), past the
/// bounds ([`crate::store::StoreError::TooLarge`]), with no store, or when the write fails.
pub async fn set_message_label(
    state: &AppState,
    channel_id: &str,
    message: &MessageId,
    raw_name: &str,
    present: bool,
) -> Result<(ChannelInfo, MessageLabelOutcome), OpError> {
    let started = std::time::Instant::now();
    let channel = allowed(state, channel_id).await?;
    let name =
        crate::labels::LabelName::parse(raw_name).map_err(crate::store::StoreError::BadId)?;
    let stored = name.stored();
    let change = state
        .store
        .set_message_label(&channel.id, message, &stored, present)
        .await?;
    state
        .manual_labels
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .set(
            channel.id.as_str(),
            message.as_str(),
            change.names.clone(),
            change.revision,
        );
    let held = held_texts(state, &channel.id, std::slice::from_ref(message))
        .await
        .remove(message);
    let groups = state
        .label_groups
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let derived = held.is_some();
    let merged = crate::labels::merge(&groups, held.as_deref().unwrap_or(""), &change.names);
    let text_derived = !present
        && match &name {
            crate::labels::LabelName::Hashtag(slug) => held.as_deref().is_some_and(|text| {
                let shown = groups.apply(&crate::labels::extract_hashtags(text));
                groups
                    .apply(std::slice::from_ref(slug))
                    .iter()
                    .all(|one| shown.contains(one))
            }),
            crate::labels::LabelName::Plain(_) => false,
        };
    let event = crate::contract::LiveLabelsEvent {
        channel_id: channel.id.clone(),
        message_id: message.clone(),
        labels: merged.labels,
        plain_labels: merged.plain,
        manual_labels: merged.manual,
        derived,
        revision: change.revision,
    };
    if change.changed {
        state.live.publish_labels(event.clone());
    }
    tracing::info!(
        consumer = "labels",
        channel = %channel.id,
        message = %message,
        act = if present { "add" } else { "remove" },
        kind = name.kind(),
        changed = change.changed,
        derived,
        ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "message label"
    );
    Ok((
        channel,
        MessageLabelOutcome {
            event,
            name,
            changed: change.changed,
            text_derived,
        },
    ))
}

/// One channel's explicit thread-pin records. Read scope. `#1550 thread-list-pins`.
///
/// SEPARATE from message pins ([`pins`]): thread pins keep no snapshot, and a
/// bang-bound thread's default pin is the page's to derive from its root; this
/// list is only what the owner chose, including an unpin of a default.
pub async fn thread_pins(
    state: &AppState,
    channel_id: &str,
) -> Result<(ChannelInfo, crate::store::ThreadPins), OpError> {
    let channel = allowed(state, channel_id).await?;
    let pins = state.store.thread_pins(&channel.id).await?;
    Ok((channel, pins))
}

/// Set one thread's explicit pin state. Write scope. Idempotent: unpinning a
/// bang-bound thread records `pinned: false`, so it stays unpinned.
pub async fn set_thread_pin(
    state: &AppState,
    channel_id: &str,
    thread_id: &str,
    pinned: bool,
) -> Result<(ChannelInfo, crate::store::ThreadPinChange), OpError> {
    let channel = allowed(state, channel_id).await?;
    let change = state
        .store
        .set_thread_pin(&channel.id, thread_id, pinned)
        .await?;
    Ok((channel, change))
}

/// One keyset page of a channel's effectively pinned threads, as summaries on a
/// threads page, with its paging. `#2919 thread-picker-pinned-paging`.
pub struct PinnedThreadsPage {
    /// The page's summaries, oldest activity first, ready for the serve-time
    /// pipeline the timeline route applies (classes, hues, rendering, names,
    /// facts).
    pub page: crate::threads::TimelinePage,
    /// The thread-pin revision the records were read at.
    pub revision: i64,
    /// How many effectively pinned threads the answer's set holds.
    pub total: u64,
    /// Present when the list may be incomplete: one short sentence for the reader.
    pub notice: Option<String>,
    /// The classification the page was excluded by (`#3453`), carried back so the
    /// route's facts use the same view of the world rather than loading a second
    /// one that could disagree with the paging.
    pub classification: crate::classification::Classification,
}

/// The pinned threads of one channel, answered from this server's own records and
/// copy. Read scope. `#2919 thread-picker-pinned-paging`.
///
/// Cache-only: this reads the store's pin records and the message cache, and it
/// never calls the chat service — not on the answer's path and not behind it, and
/// no refresh is scheduled by it. Effective pins are the explicit records plus
/// bang-bound defaults resolved against held roots, minus recorded unpins.
/// Transcripts are excluded (their home is Transcripts), and system threads are
/// too unless `show_system` (`#3453`) — before paging in both cases, which is
/// what keeps `total` honest here where a timeline page can only be short. A
/// shown system thread still gets no bang default, though a pin the owner
/// recorded for it stands. When the copy cannot be read (no verified route, no
/// cache), the explicit pins answer bare by their pin times and the notice says
/// the list may be short.
///
/// The classification is the resolved one (`#3470`), as layout's is, so
/// a title-only thread doesn't stand here while the timeline hides it.
pub async fn pinned_threads(
    state: &AppState,
    channel_id: &str,
    limit: usize,
    before: Option<(i64, String)>,
    show_system: bool,
) -> Result<(ChannelInfo, PinnedThreadsPage), OpError> {
    let channel = allowed(state, channel_id).await?;
    let pins = state.store.thread_pins(&channel.id).await?;
    let explicit: Vec<(String, bool, i64)> = pins
        .records
        .iter()
        .map(|record| (record.thread_id.clone(), record.pinned, record.updated_ms))
        .collect();
    let classification = resolved_classification(state, &channel.id, Writes::Memory).await?;
    let excluded = classification.excluded(show_system);
    let from_copy = state
        .message_cache
        .pinned_threads(
            &channel.id,
            explicit.clone(),
            excluded.clone(),
            classification.excluded(false),
            limit,
            before.clone(),
        )
        .await;
    let (rows, total, has_more, next_before, notice) = match from_copy {
        Some(page) => {
            let notice = (!page.complete)
                .then(|| "Some pinned threads may be missing from this server's copy.".to_owned());
            (
                page.rows,
                page.total,
                page.has_more,
                page.next_before,
                notice,
            )
        }
        None => {
            // The store half stands alone: explicit pins bare by their pin times.
            let mut bare: Vec<crate::cache::PinnedThreadRow> = explicit
                .iter()
                .filter(|(id, pinned, _)| *pinned && !excluded.contains_thread(id))
                .map(|(id, _, updated_ms)| crate::cache::PinnedThreadRow {
                    thread_id: id.clone(),
                    record: None,
                    root: None,
                    activity_ms: *updated_ms,
                    pin_ms: *updated_ms,
                })
                .collect();
            bare.sort_by(|a, b| {
                b.activity_ms
                    .cmp(&a.activity_ms)
                    .then_with(|| b.thread_id.cmp(&a.thread_id))
            });
            let total = u64::try_from(bare.len()).unwrap_or(u64::MAX);
            let rest: Vec<crate::cache::PinnedThreadRow> = match &before {
                Some((ms, id)) => bare
                    .into_iter()
                    .filter(|row| {
                        row.activity_ms < *ms
                            || (row.activity_ms == *ms && row.thread_id.as_str() < id.as_str())
                    })
                    .collect(),
                None => bare,
            };
            let has_more = rest.len() > limit;
            let page: Vec<crate::cache::PinnedThreadRow> = rest.into_iter().take(limit).collect();
            let next_before = if has_more {
                page.last()
                    .map(|row| format!("{}:{}", row.activity_ms, row.thread_id))
            } else {
                None
            };
            (
                page,
                total,
                has_more,
                next_before,
                Some(
                    "Pinned threads are listed from pin records only; this server's copy \
                     could not be read."
                        .to_owned(),
                ),
            )
        }
    };
    let mut threads: Vec<crate::threads::ThreadSummary> = rows
        .into_iter()
        .map(|row| {
            let (title, reply_count, reply_count_exact, root) = match (row.root, &row.record) {
                (Some(root), record) => {
                    let mut message = root.message;
                    message.observed_ms = Some(root.observed_ms);
                    let counted = message
                        .thread
                        .as_ref()
                        .and_then(|thread| thread.reply_count);
                    (
                        crate::threads::root_title(&message),
                        record
                            .as_ref()
                            .and_then(|record| record.reply_count)
                            .or(counted),
                        record.as_ref().is_some_and(|record| {
                            record.reply_count.is_some() && record.reply_count_exact
                        }),
                        Some(message),
                    )
                }
                (None, Some(record)) => (
                    "Thread".to_owned(),
                    record.reply_count,
                    record.reply_count.is_some() && record.reply_count_exact,
                    None,
                ),
                (None, None) => ("Thread".to_owned(), None, false, None),
            };
            crate::threads::ThreadSummary {
                class: None,
                system: None,
                id: row.thread_id,
                title,
                reply_count,
                reply_count_exact,
                updated_at: crate::clock::iso_from_ms(row.activity_ms),
                root,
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
    threads.reverse();
    Ok((
        channel,
        PinnedThreadsPage {
            page: crate::threads::TimelinePage {
                threads,
                has_threads: total > 0,
                has_more,
                next_before,
                ..crate::threads::TimelinePage::default()
            },
            revision: pins.revision,
            total,
            notice,
            classification,
        },
    ))
}

/// What a typed reference names, as the page jumps to it. `#2927 goto-message`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedRef {
    /// The chat service's key (`slack`, `discord`, `gchat`), as a drawn link's
    /// mark names it.
    pub service: String,
    /// `message` or `thread`: which jump the page takes.
    pub kind: &'static str,
    /// The message's id here; `None` for a thread reference.
    pub message: Option<String>,
    /// The thread's root id; `None` for a message on the channel's timeline.
    pub thread: Option<String>,
}

/// What the resolve read was asked: one of a number, a thread slug, a pasted
/// chat link. `#2927 goto-message`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefQuery {
    /// A short-reference number of the given kind (`message` or `thread`).
    Number {
        /// `message` or `thread`.
        kind: &'static str,
        /// The number typed.
        n: u64,
    },
    /// A thread's filed slug.
    Slug(String),
    /// A chat message link, read by [`crate::message_links::recognize`].
    Link(String),
}

/// Resolve a typed reference in `channel_id`. Read scope. `#2927 goto-message`.
///
/// Numbers and slugs resolve STRICTLY in the named channel
/// ([`crate::short_refs::ShortRefs::message_in`]): the renderer's
/// unique-across-channels fallback is for prose already written, and a number
/// typed here must never borrow another channel's numbering. A pasted link
/// names its own channel and resolves there when this server reads it. Every
/// refusal is [`OpError::UnresolvedRef`] in plain words for the modal. The
/// answer comes from this server's own tables and copy; no chat-service call.
pub async fn resolve_short_ref(
    state: &AppState,
    channel_id: &str,
    query: &RefQuery,
) -> Result<(ChannelInfo, ResolvedRef), OpError> {
    let channel = allowed(state, channel_id).await?;
    match query {
        RefQuery::Number { kind, n } => {
            let refs = crate::short_refs::short_refs();
            let resolved = if *kind == "thread" {
                refs.thread_in(&channel.id.0, *n)
            } else {
                refs.message_in(&channel.id.0, *n)
            };
            let Some(resolved) = resolved else {
                return Err(OpError::UnresolvedRef(if *kind == "thread" {
                    format!("No thread {n} in this channel.")
                } else {
                    format!("No message {n} in this channel.")
                }));
            };
            let service = crate::short_refs::service_of(&channel.id.0).key();
            Ok((
                channel,
                ResolvedRef {
                    // The bridge's service, as the renderer marks the numbers
                    // (`render::short_ref_link`).
                    service: service.to_owned(),
                    kind,
                    message: resolved.message,
                    thread: resolved.thread,
                },
            ))
        }
        RefQuery::Slug(slug) => {
            let threads = state.thread_names.threads_with_slug(&channel.id, slug);
            match threads.as_slice() {
                [thread] => {
                    // `#3471`: thread names are this server's own on every service,
                    // so a slug ref carries its channel's provider, not Slack's.
                    let service = state.link_provider_key(&channel);
                    Ok((
                        channel,
                        ResolvedRef {
                            service,
                            kind: "thread",
                            message: None,
                            thread: Some(thread.clone()),
                        },
                    ))
                }
                [] => Err(OpError::UnresolvedRef(format!(
                    "No thread in this channel is called {slug}."
                ))),
                _ => Err(OpError::UnresolvedRef(format!(
                    "More than one thread in this channel is called {slug}; use its number."
                ))),
            }
        }
        RefQuery::Link(address) => {
            // `#3510`: a pasted Discord thread link places under its parent
            // the same way a drawn one does, rather than naming a channel
            // this server does not read.
            let Some(target) = crate::message_links::recognize(address)
                .map(|t| crate::short_refs::linked(t).target)
            else {
                return Err(OpError::UnresolvedRef(
                    "That link is not a message link this server recognises.".to_owned(),
                ));
            };
            let Ok(named) = allowed(state, &target.channel).await else {
                return Err(OpError::UnresolvedRef(
                    "That link names a channel this server does not read.".to_owned(),
                ));
            };
            if target.message.is_none() && target.thread.is_none() {
                return Err(OpError::UnresolvedRef(
                    "That link names a channel, not a message.".to_owned(),
                ));
            }
            Ok((
                named,
                ResolvedRef {
                    service: target.service.key().to_owned(),
                    kind: if target.message.is_some() {
                        "message"
                    } else {
                        "thread"
                    },
                    message: target.message,
                    thread: target.thread,
                },
            ))
        }
    }
}

/// Every hashtag label in the loaded history, counted, with the groups
/// (`#1825`). Read scope. Counts aggregate the server's held copy across every
/// channel it answers for; grouped spellings fold into their display.
///
/// System traffic counts toward nothing here (`#3467`), and no flag
/// reaches the counts: the menu-label list follows the page's toggle
/// because it's a view of one channel, while a tally that changed with
/// a display setting would describe no history in particular. Each
/// channel resolves the same classification its raw surfaces ask —
/// store rows, the copy's title candidates and forum names, surfacing
/// from held replies — and the scan excludes in SQL before its budget,
/// so a definition thread can't spend the rows an ordinary label
/// needed. Transcripts keep counting, as their menu labels keep
/// standing: a label is the owner's choice about a message, and only
/// infrastructure leaves. A store that can't answer refuses the whole
/// tally rather than counting infrastructure exactly when something's
/// wrong; a channel whose copy can't be scanned still just contributes
/// nothing, as it always has.
pub async fn labels(state: &AppState, caller: crate::auth::Scope) -> Result<Labels, OpError> {
    let groups = state.store.label_groups().await?;
    let index = crate::labels::GroupIndex::new(
        groups
            .groups
            .iter()
            .map(|group| (group.display.clone(), group.spellings.clone()))
            .collect(),
    );
    let group_id_of: std::collections::HashMap<String, i64> = groups
        .groups
        .iter()
        .map(|group| (group.display.clone(), group.id))
        .collect();
    let channels = channels(state).await;
    // One resolved classification per channel, before any scan spends
    // its budget. In memory for this caller, as `document_view` writes:
    // a tally records nothing, though a surfacing it derives is still
    // noted in this process — unless the caller is the test credential,
    // whose reads leave nothing behind at all (`#3467` cold review).
    let mut excluded_by_channel = Vec::with_capacity(channels.len());
    for channel in &channels {
        let classification =
            resolved_classification(state, &channel.id, Writes::in_memory_for(caller)).await?;
        excluded_by_channel.push(excluded_system(&classification, false));
    }
    let sink = Arc::clone(&state.message_cache);
    let scans = channels
        .iter()
        .zip(excluded_by_channel)
        .map(|(channel, excluded)| {
            let sink = Arc::clone(&sink);
            let id = channel.id.clone();
            // `#2279`: the channel's menu labels count with the typed ones.
            let manual = state
                .manual_labels
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .channel(id.as_str());
            async move {
                tokio::task::spawn_blocking(move || sink.label_counts(&id, &manual, &excluded))
                    .await
                    .unwrap_or(Err(crate::cache::search::SearchRefusal::NoCache))
            }
        });
    let mut totals: std::collections::BTreeMap<String, usize> = Default::default();
    let mut plain_totals: std::collections::BTreeMap<String, usize> = Default::default();
    for scanned in futures_util::future::join_all(scans).await {
        let Ok(counts) = scanned else { continue };
        for (spelling, count) in counts.hashtags {
            *totals.entry(spelling).or_insert(0) += count;
        }
        for (name, count) in counts.plain {
            *plain_totals.entry(name).or_insert(0) += count;
        }
    }
    // Fold grouped spellings into their display; keep the raw names the page's
    // checklist needs by ALSO listing each spelling under its own name with its
    // group id (Settings checks spellings, not displays, when combining).
    let mut labels: Vec<crate::contract::LabelCount> = totals
        .iter()
        .map(|(spelling, count)| {
            let display = index
                .apply(std::slice::from_ref(spelling))
                .into_iter()
                .next()
                .unwrap_or_else(|| spelling.clone());
            crate::contract::LabelCount {
                name: spelling.clone(),
                count: *count,
                group_id: group_id_of.get(&display).copied(),
            }
        })
        .collect();
    labels.sort_by(|a, b| a.name.cmp(&b.name));
    let plain = plain_totals
        .into_iter()
        .map(|(name, count)| crate::contract::LabelCount {
            name,
            count,
            group_id: None,
        })
        .collect();
    Ok(Labels {
        labels,
        plain,
        groups,
    })
}

/// The document fold as a reader may see it (`#3467`): one snapshot's
/// entries with their system mentions left out, and the cursor that
/// snapshot describes.
pub(crate) struct DocumentView {
    /// Entries that stand, in the fold's order by their last surviving
    /// mention, newest last. A document nothing mentions stands as it
    /// did; one only infrastructure linked doesn't.
    pub entries: Vec<crate::documents::Entry>,
    /// The fold revision the snapshot was captured at, taken under the
    /// same lock as its entries. A sync describes this revision and no
    /// later one, however long classifying it took.
    pub revision: u64,
    /// What classification did to this snapshot, as a digest a sync
    /// cursor can carry beside the revision (see
    /// [`document_classification_digest`]).
    pub classification_digest: String,
    /// Keys the view dropped: documents only infrastructure linked.
    pub hidden: Vec<String>,
}

/// What classification did to each classed entry, by key: whether it
/// still stands, and the `(channel, message)` mentions the view stripped.
type DocumentClassification = std::collections::BTreeMap<String, (bool, Vec<(String, String)>)>;

/// A digest of what classification did to one document snapshot
/// (`#3467` cold review): for every entry holding a mention in a thread
/// with a system row, on either side of surfacing, its key, whether it
/// still stands, and the mentions the view stripped.
///
/// A fold revision alone can't carry this. Reconciling only the keys
/// classed now handles a title arriving and the owner joining, but a
/// thread renamed away from the weekly title leaves the classed set
/// altogether, so its document came back in the list while a sync from
/// the hidden revision never mentioned it. The digest moves in that
/// case and in every other one where the filter's outcome did: a title
/// arrives, the owner joins and the stripped mentions empty, a shared
/// document loses its last ordinary mention and stops standing even
/// though the stripped set didn't change. Ordinary fold work leaves it
/// where it was, because no unclassed entry is in it and a classed
/// entry's ordinary mentions aren't either — a new ordinary document,
/// or another ordinary mention of a shared one, still syncs as one
/// changed key rather than a whole resync.
///
/// Entries are digested in key order with every field length-prefixed,
/// so no two different outcomes can spell the same input by moving a
/// boundary.
fn document_classification_digest(classed: &DocumentClassification) -> String {
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    context.update(b"vibe-talk document classification v1\n");
    let field = |context: &mut ring::digest::Context, bytes: &[u8]| {
        context.update(&u64::try_from(bytes.len()).unwrap_or(u64::MAX).to_be_bytes());
        context.update(bytes);
    };
    for (key, (visible, stripped)) in classed {
        field(&mut context, key.as_bytes());
        context.update(&[u8::from(*visible)]);
        context.update(
            &u64::try_from(stripped.len())
                .unwrap_or(u64::MAX)
                .to_be_bytes(),
        );
        for (channel, message) in stripped {
            field(&mut context, channel.as_bytes());
            field(&mut context, message.as_bytes());
        }
    }
    context
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The document fold without system mentions (`#3467`), for the list, the
/// search and the recent-fetch batch alike.
///
/// The filter stands at read time, never in the fold. The fold hears
/// every message the cache sees, title and record included or not, and
/// a link refused there could never come back when the owner joins the
/// thread; an explicit fetch by key also still needs the entry. Reading
/// is where the classification is known whole, so reading is where a
/// mention answers to it.
///
/// The unit is the mention, not the document. A definition answer's
/// sources are exactly the links that mustn't surface as reading the
/// owner never did, while the same document linked in ordinary
/// conversation is ordinary — it stands with the system mentions
/// stripped from its count, times, order and label, and a channel scope
/// whose only mention was infrastructure doesn't claim it. Transcripts
/// keep their mentions, as they keep everything else a derived surface
/// hasn't decided about a trace.
///
/// Each mentioned channel resolves the classification its raw surfaces
/// ask, and a mention's placement comes from the copy and hub beside
/// what the fold recorded: the fold's thread is absent for every root
/// and stale for a row whose halves arrived apart, while a cold cache
/// answers from the store's rows and the fold's own ids. Nothing here
/// records a row — a document list is a copy read — and a store that
/// can't answer refuses the view rather than listing infrastructure.
///
/// The fold is captured as one snapshot before any of those awaited
/// reads, so the revision and change log the view carries describe the
/// entries it classified rather than whatever folded in meanwhile.
///
/// # Errors
///
/// The store's own error, when a configured store can't answer.
pub(crate) async fn document_view(
    state: &AppState,
    caller: crate::auth::Scope,
) -> Result<DocumentView, OpError> {
    Ok(document_view_since(state, caller, None).await?.0)
}

/// [`document_view`] with what its snapshot says changed since a
/// revision, where a sync asked. The changes come from the snapshot
/// itself, before classification starts.
async fn document_view_since(
    state: &AppState,
    caller: crate::auth::Scope,
    since: Option<u64>,
) -> Result<(DocumentView, Option<crate::documents::SnapshotChanges>), OpError> {
    let snapshot = state.documents.index.snapshot();
    let changes = since.map(|since| snapshot.changes_since(since));
    let revision = snapshot.revision;
    let entries = snapshot.entries;
    let mut by_channel: std::collections::BTreeMap<String, Vec<MessageId>> =
        std::collections::BTreeMap::new();
    for entry in &entries {
        for mention in &entry.mentions {
            by_channel
                .entry(mention.channel_id.clone())
                .or_default()
                .push(MessageId(mention.message_id.clone()));
        }
    }
    let mut views = std::collections::HashMap::new();
    for (channel, mut ids) in by_channel {
        ids.sort();
        ids.dedup();
        let channel_id = ChannelId(channel.clone());
        let classification =
            resolved_classification(state, &channel_id, Writes::in_memory_for(caller)).await?;
        let placed = placed_threads(state, &channel_id, &ids).await;
        views.insert(channel, (classification, placed));
    }
    // What classification did, per classed entry. This is the digest's
    // whole input, so a surfaced thread's entry stands here with nothing
    // stripped: leaving it out would make the owner joining read exactly
    // like the thread never having been classed.
    let mut classed = DocumentClassification::new();
    let mut hidden = Vec::new();
    let mut visible = Vec::with_capacity(entries.len());
    for mut entry in entries {
        let mentioned = !entry.mentions.is_empty();
        let mut is_classed = false;
        let mut stripped = Vec::new();
        entry.mentions.retain(|mention| {
            let Some((classification, placed)) = views.get(&mention.channel_id) else {
                return true;
            };
            // The fold's thread and the copy's placement both get a say,
            // because each can know a half the other doesn't; a mention
            // either one puts in unsurfaced infrastructure leaves.
            let threads = [
                mention.thread_id.as_deref(),
                placed
                    .get(&mention.message_id)
                    .and_then(|thread| thread.as_deref()),
            ];
            if threads.iter().any(|thread| {
                classification.is_system_row(*thread, &mention.message_id)
                    || classification.is_surfaced_row(*thread, &mention.message_id)
            }) {
                is_classed = true;
            }
            let system = threads
                .iter()
                .any(|thread| classification.is_system_row(*thread, &mention.message_id));
            if system {
                stripped.push((mention.channel_id.clone(), mention.message_id.clone()));
            }
            !system
        });
        let stands = !mentioned || !entry.mentions.is_empty();
        if is_classed {
            stripped.sort();
            stripped.dedup();
            classed.insert(entry.key.clone(), (stands, stripped));
        }
        if !stands {
            hidden.push(entry.key.clone());
            continue;
        }
        // The label is the first surviving mention's: a label only an
        // envelope wrote mustn't name the row an ordinary link earned.
        entry.label = entry
            .mentions
            .iter()
            .find_map(|mention| mention.label.clone());
        visible.push(entry);
    }
    // The fold sorted by every mention; a stripped entry sorts by what
    // survived, under the list's own tie-break.
    visible.sort_by(|a, b| {
        a.last_mentioned_ms()
            .unwrap_or(i64::MIN)
            .cmp(&b.last_mentioned_ms().unwrap_or(i64::MIN))
            .then_with(|| a.key.cmp(&b.key))
    });
    Ok((
        DocumentView {
            entries: visible,
            revision,
            classification_digest: document_classification_digest(&classed),
            hidden,
        },
        changes,
    ))
}

/// One document sync, describing the snapshot it captured.
pub(crate) struct DocumentSync {
    /// The snapshot's fold revision, for the client's next cursor.
    pub revision: u64,
    /// The snapshot's classification digest, beside the revision.
    pub classification_digest: String,
    /// Entries to put in the local copy, in the view's order.
    pub changed: Vec<crate::documents::Entry>,
    /// Keys to take out of it.
    pub deleted: Vec<String>,
    /// Whether the change log no longer reaches the client's revision.
    pub truncated: bool,
    /// Documents a reader may see in this snapshot.
    pub total: usize,
}

/// Sync a local document copy from `since` and the classification digest
/// it was captured under (`#3467` cold review).
///
/// A matching digest means the filter did the same thing to every entry
/// it touched at both ends, which is what makes the fold's own change
/// log enough: a key the log doesn't name has the same entry and the
/// same stripped mentions it had, so only the log's keys move. Anything
/// else — a digest that doesn't match, or a client carrying none, as
/// every cursor from before this field does — resyncs whole, because
/// the server can't know which of yesterday's classed keys the client
/// is missing or keeping. The whole answer is self-contained rather
/// than a request to list again: every visible entry rides as a change,
/// and the deletions are the keys this snapshot hides beside the ones
/// the log says left the fold, which between them cover everything a
/// copy at `since` could still be holding. A log that no longer reaches
/// `since` says `truncated` as it always did.
///
/// Fetched state rides in the rows the route builds after this returns,
/// and a fetch that lands in that gap can show in a row under a revision
/// from before it. That direction is safe: the touch bumps the fold, so
/// the next sync sends the key again rather than the cursor passing it.
///
/// # Errors
///
/// The store's own error, when a configured store can't answer.
pub(crate) async fn document_sync(
    state: &AppState,
    caller: crate::auth::Scope,
    since: u64,
    digest: Option<&str>,
) -> Result<DocumentSync, OpError> {
    let (view, changes) = document_view_since(state, caller, Some(since)).await?;
    let changes = changes.expect("a sync asked its snapshot what changed");
    let total = view.entries.len();
    let (changed, mut deleted) = if digest == Some(view.classification_digest.as_str()) {
        let changed_keys: std::collections::HashSet<&str> =
            changes.changed_keys.iter().map(String::as_str).collect();
        // A changed key the view hides is a deletion whatever the log
        // said. The digest should already have moved for it, since it
        // stopped standing, and naming it here keeps a local copy from
        // depending on that argument.
        let mut deleted = changes.deleted;
        deleted.extend(
            view.hidden
                .iter()
                .filter(|key| changed_keys.contains(key.as_str()))
                .cloned(),
        );
        let changed = view
            .entries
            .into_iter()
            .filter(|entry| changed_keys.contains(entry.key.as_str()))
            .collect();
        (changed, deleted)
    } else {
        let mut deleted = changes.deleted;
        deleted.extend(view.hidden);
        (view.entries, deleted)
    };
    deleted.sort();
    deleted.dedup();
    Ok(DocumentSync {
        revision: view.revision,
        classification_digest: view.classification_digest,
        changed,
        deleted,
        truncated: changes.truncated,
        total,
    })
}

/// Search the fetched documents a reader may see (`#3467`). The
/// glossary's evidence search resolves the same view itself, since it
/// may search two spellings of one term, so a definition answer's
/// source can't teach the next definition through the copy it caused to
/// be fetched.
///
/// # Errors
///
/// The store's own error, when a configured store can't answer.
pub(crate) async fn search_documents_visible(
    state: &AppState,
    caller: crate::auth::Scope,
    query: &crate::search_query::Query,
    limit: usize,
    channel: Option<&str>,
) -> Result<crate::documents::DocSearch, OpError> {
    let view = document_view(state, caller).await?;
    Ok(state
        .documents
        .search_documents(query, limit, channel, &view.entries))
}

/// Every label in the loaded history, counted, with the groups ([`labels`]).
#[derive(Debug)]
pub struct Labels {
    /// Hashtag labels (typed or added from a menu), by slug, grouped spellings listed too.
    pub labels: Vec<crate::contract::LabelCount>,
    /// Plain labels added from a menu (`#2279`), by name.
    pub plain: Vec<crate::contract::LabelCount>,
    /// Every label group.
    pub groups: crate::store::LabelGroups,
}

/// Create a label group and refresh derivation (`#1825`). Write scope at the route.
pub async fn create_label_group(
    state: &AppState,
    display: &str,
    spellings: &[String],
) -> Result<crate::store::LabelGroups, OpError> {
    let groups = state.store.create_label_group(display, spellings).await?;
    let _ = state.refresh_label_groups().await;
    Ok(groups)
}

/// Edit a label group and refresh derivation (`#1825`).
pub async fn update_label_group(
    state: &AppState,
    id: i64,
    display: &str,
    spellings: &[String],
) -> Result<crate::store::LabelGroups, OpError> {
    let groups = state
        .store
        .update_label_group(id, display, spellings)
        .await?;
    let _ = state.refresh_label_groups().await;
    Ok(groups)
}

/// Dissolve a label group and refresh derivation (`#1825`).
pub async fn dissolve_label_group(
    state: &AppState,
    id: i64,
) -> Result<crate::store::LabelGroups, OpError> {
    let groups = state.store.dissolve_label_group(id).await?;
    let _ = state.refresh_label_groups().await;
    Ok(groups)
}

/// The revision a channel's pins are at, for a read to carry, or `None` when it cannot be said.
///
/// SOFT, unlike every other store read on the read path: a timeline read is how the owner reads
/// his channel, and failing it because the pins' counter could not be read would take the channel
/// away to protect a marker. `None` tells the page to keep the pins it has — a store with nothing
/// configured has none to show, and a failing one is logged here and reported by the next write.
pub async fn pins_revision(state: &AppState, channel: &ChannelId) -> Option<i64> {
    match state.store.pins_revision(channel).await {
        Ok(revision) => Some(revision),
        Err(crate::store::StoreError::Unavailable(_)) => None,
        Err(error) => {
            tracing::warn!(%error, "could not read the pin revision for a channel read");
            None
        }
    }
}

// --- the reading bookmark --------------------------------------------------------------------
//
// `#240 reading-bookmark`. One place per channel the owner keeps while working down a backlog: a
// line drawn above one message. Kept here so it follows him between his phone and his desk, and,
// like `#206 pin-message`, the owner's act alone: no MCP tool reads or moves it. Setting it marks
// nothing read; the page moves it on its own only after a Done the owner made on the message under
// it, and then conditionally (`if_revision`), so a move made on the other device is never undone.

/// One channel's bookmark. Read scope.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] outside the allowlist; [`OpError::Store`] when no store is
/// configured or the read fails.
pub async fn bookmark(
    state: &AppState,
    channel_id: &str,
) -> Result<(ChannelInfo, crate::store::Bookmark), OpError> {
    let channel = allowed(state, channel_id).await?;
    let bookmark = state.store.bookmark(&channel.id).await?;
    Ok((channel, bookmark))
}

/// Put one channel's bookmark at `anchor`, or clear it with `None`; with `if_revision`, only when
/// that is the revision stored. Write scope.
///
/// Checked against the allowlist and NOT against a fresh fetch, for the reason [`pin`] is not: the
/// anchor came from the page the owner is looking at. A refused conditional write is not an error
/// here; [`crate::store::BookmarkChange::applied`] says so and the caller answers 409.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] outside the allowlist; [`OpError::Store`] for an anchor the store
/// refuses, when no store is configured, or when the write fails.
pub async fn set_bookmark(
    state: &AppState,
    channel_id: &str,
    anchor: Option<&crate::store::BookmarkAnchor>,
    if_revision: Option<i64>,
) -> Result<(ChannelInfo, crate::store::BookmarkChange), OpError> {
    let channel = allowed(state, channel_id).await?;
    let change = state
        .store
        .set_bookmark(&channel.id, anchor, if_revision)
        .await?;
    Ok((channel, change))
}

/// A channel's bookmark for a read to carry, or `None` when it cannot be said.
///
/// SOFT, for [`pins_revision`]'s reason: a channel read must not fail because a marker could not be
/// read. `None` tells the page to keep the bookmark it has, which is why the payload's field is
/// absent rather than `null` then: `null` would say there is none.
pub async fn bookmark_state(
    state: &AppState,
    channel: &ChannelId,
) -> Option<crate::store::Bookmark> {
    match state.store.bookmark(channel).await {
        Ok(bookmark) => Some(bookmark),
        Err(crate::store::StoreError::Unavailable(_)) => None,
        Err(error) => {
            tracing::warn!(%error, "could not read the bookmark for a channel read");
            None
        }
    }
}

// --- thread hues -------------------------------------------------------------------------------
//
// `#427 server-thread-hues`. The colour of each thread is decided here, once, as threads are met
// (see [`crate::thread_hues`]), kept in the store, and stamped onto what the page is served —
// every message's thread record and every thread summary — by the two `attach_*` functions below.
// Their callers are the routes only the page reads (the timeline, the history walk, the message
// list and lookup), ingestion, and the live stream on its way out; a path toward a model never
// asks, because a hue says nothing to it.

/// The threads a batch of messages and summaries speaks of, each once, with its root's instant
/// where the batch itself shows it: a root message's own time, else the root id's snowflake time
/// where the id is one. Root times gather over the whole batch first, so a reply whose root is
/// also in the batch is placed by it even when the reply is read first.
pub(crate) fn hue_refs_of<'m>(
    messages: impl IntoIterator<Item = &'m Message>,
    summaries: &[crate::threads::ThreadSummary],
    heading: Option<&crate::threads::ThreadSummary>,
) -> Vec<crate::thread_hues::HueRef> {
    let mut roots: std::collections::BTreeMap<String, Option<i64>> =
        std::collections::BTreeMap::new();
    let mut note = |id: &str, at: Option<i64>| {
        let held = roots.entry(id.to_owned()).or_insert(at);
        if held.is_none() {
            *held = at;
        }
    };
    for summary in summaries.iter().chain(heading) {
        note(
            &summary.id,
            summary.root.as_ref().and_then(Message::created_ms),
        );
        if let Some(root) = &summary.root {
            if let Some(thread) = &root.thread {
                note(&thread.id, root.created_ms());
            }
        }
    }
    for message in messages {
        let Some(thread) = &message.thread else {
            continue;
        };
        let at = if thread.is_root {
            message.created_ms()
        } else {
            thread
                .root_message_id
                .as_ref()
                .and_then(MessageId::created_at_ms)
        };
        note(&thread.id, at);
    }
    roots
        .into_iter()
        .map(|(thread_id, root_at_ms)| crate::thread_hues::HueRef {
            thread_id,
            root_at_ms,
        })
        .collect()
}

/// The hues for `refs`' channel as they stand after colouring what `caller` may colour.
///
/// Write scope assigns ([`crate::store::StateStore::ensure_thread_hues`]); read scope only reads
/// what is assigned, because no read-scope credential ever writes anything durable — an
/// uncoloured thread is then served without a hue and the page falls back for it, as it does
/// against an older server. SOFT, for [`pins_revision`]'s reason: a channel read must not fail
/// because its colours could not be read or filed, so a store error leaves every hue absent and
/// is logged, never answered as the read's error.
///
/// The common read colours nothing new, and it stays a read: what is stored is looked at first,
/// and the assigning write runs only when a thread in `refs` has no colour yet or its root time
/// is still to be filled in. Live events go out one at a time through here, and a write per
/// message to say "unchanged" would be the stream's whole cost.
pub(crate) async fn hues_for(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelId,
    refs: &[crate::thread_hues::HueRef],
) -> std::collections::BTreeMap<String, u16> {
    if refs.is_empty() {
        return std::collections::BTreeMap::new();
    }
    let held = match state.store.thread_hues(channel).await {
        Ok(rows) => rows,
        Err(crate::store::StoreError::Unavailable(_)) => {
            return std::collections::BTreeMap::new();
        }
        Err(error) => {
            tracing::warn!(%error, "could not read the threads' colours for a channel read");
            return std::collections::BTreeMap::new();
        }
    };
    let settled = refs.iter().all(|wanted| {
        held.iter().any(|row| {
            row.thread_id == wanted.thread_id
                && (wanted.root_at_ms.is_none() || row.root_at_ms.is_some())
        })
    });
    if settled || caller < crate::auth::Scope::Write {
        return held
            .into_iter()
            .map(|row| (row.thread_id, row.hue))
            .collect();
    }
    match state.store.ensure_thread_hues(channel, refs).await {
        Ok(rows) => rows
            .into_iter()
            .map(|row| (row.thread_id, row.hue))
            .collect(),
        Err(crate::store::StoreError::Unavailable(_)) => std::collections::BTreeMap::new(),
        Err(error) => {
            tracing::warn!(%error, "could not colour the threads for a channel read");
            held.into_iter()
                .map(|row| (row.thread_id, row.hue))
                .collect()
        }
    }
}

/// Stamp each message's thread colour from `hues`, overwriting whatever a provider or a bridge
/// put there: the colour is this server's to give (`#427 server-thread-hues`), as the spoken
/// forms are. A thread the map does not name is served with no hue, never with somebody else's.
pub(crate) fn stamp_hues(messages: &mut [Message], hues: &std::collections::BTreeMap<String, u16>) {
    for message in messages {
        if let Some(thread) = &mut message.thread {
            thread.hue = hues.get(&thread.id).copied();
        }
    }
}

/// Colour a timeline page's messages, thread cards and thread heading for the page. See the
/// section note above. Called by the timeline route, the one reader of a whole page.
pub async fn attach_page_hues(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelId,
    page: &mut crate::threads::TimelinePage,
) {
    let refs = hue_refs_of(&page.messages, &page.threads, page.thread.as_ref());
    let hues = hues_for(state, caller, channel, &refs).await;
    stamp_hues(&mut page.messages, &hues);
    for summary in page.threads.iter_mut().chain(page.thread.iter_mut()) {
        summary.hue = hues.get(&summary.id).copied();
        if let Some(root) = &mut summary.root {
            stamp_hues(std::slice::from_mut(root), &hues);
        }
    }
}

/// At most this many authors a thread summary names (`#1986 vibe-talk-one-page-complete-rows`);
/// the rest are a count in `participants_more`.
pub const MAX_THREAD_PARTICIPANTS: usize = 8;

/// What [`attach_thread_facts`] learned beside the page itself, for the response envelope.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadPageFacts {
    /// The channel's thread-pin revision, when the store could say.
    pub thread_pins_revision: Option<i64>,
    /// The channel summary, when the cache could say.
    pub channel_summary: Option<crate::contract::ChannelSummary>,
    /// The newest root pin per agent pinned on the page (`#2812`), so the page can strike
    /// held cards this answer does not re-serve.
    pub newest_pins: Vec<crate::threads::NewestPin>,
}

/// One root pin as the binding join sees it (`#2812`): from a root in the answer or from
/// the bounded cache scan, in one ordering (milliseconds, then numeric id, then id).
struct PagePin {
    thread_id: String,
    agent: String,
    root_message_id: crate::model::MessageId,
    ms: i64,
    numeric: i64,
}

impl PagePin {
    /// The pin order: later supersedes earlier for one agent.
    fn order(&self) -> (i64, i64, &str) {
        (self.ms, self.numeric, self.root_message_id.as_str())
    }
}

/// The pin a held root carries (`#2812`): human-authored (`author_is_bot` false), `!@NAME`
/// first word. `None` for a bot root, a non-root, no pin word, or a root in `excluded` — the
/// always-excluded set (`#3453`), since an exact weekly title can't start `!@` but a Discord
/// root under one can, and so can a root edited after this server recorded it.
fn pin_of_root(
    message: &crate::model::Message,
    excluded: &crate::classification::Excluded,
) -> Option<PagePin> {
    let thread = message.thread.as_ref().filter(|thread| thread.is_root)?;
    if excluded.covers(Some(&thread.id), message.id.as_str()) {
        return None;
    }
    if message.author_is_bot {
        return None;
    }
    let agent = crate::threads::bang_agent_of(&message.content)?;
    Some(PagePin {
        thread_id: thread.id.clone(),
        agent: agent.to_owned(),
        root_message_id: message.id.clone(),
        ms: message_ms(message).unwrap_or(i64::MIN),
        numeric: message
            .id
            .numeric()
            .and_then(|n| i64::try_from(n).ok())
            .unwrap_or(0),
    })
}

/// The binding one thread's pin proves against `newest` (the newest pin per agent):
/// pinned when this pin is the newest, superseded when a newer pin for the agent stands,
/// none without a pin (`#2812`).
fn binding_of_pin(
    pin: Option<&PagePin>,
    newest: &std::collections::HashMap<String, PagePin>,
) -> Option<crate::threads::ThreadBindingState> {
    let pin = pin?;
    let newest = newest.get(&pin.agent)?;
    if newest.thread_id == pin.thread_id {
        Some(crate::threads::ThreadBindingState {
            agent: pin.agent.clone(),
            state: crate::threads::BindingState::Pinned,
            ended_reason: None,
            superseded_by: None,
            source: crate::threads::BindingSource::Root,
        })
    } else {
        Some(crate::threads::ThreadBindingState {
            agent: pin.agent.clone(),
            state: crate::threads::BindingState::Superseded,
            ended_reason: None,
            superseded_by: Some(newest.thread_id.clone()),
            source: crate::threads::BindingSource::Root,
        })
    }
}

/// Fill every thread summary on `page` with the facts this server can count at serve time
/// (`#1986 vibe-talk-one-page-complete-rows`): unread and Done counts, the latest held reply,
/// its participants, its effective pin and its root's Done state, plus the channel summary.
///
/// ONE indexed cache read for the page's thread ids (`message_by_thread`), one Done list and
/// one thread-pin list from the store, and the channel's noise filter — O(page), never
/// O(channel), and no provider read. Everything it cannot say stays absent: no cache, a thread
/// it holds no replies for, a store that fails. Absent is UNKNOWN, never zero, and a failure
/// here never fails the page. Slice 1 counts from held copies; maintained counters are slice 2.
///
/// The caller passes the classification it served the page by rather than this reloading one
/// (`#3453`): a test read records nothing, so a reload would miss a title-only thread the route
/// had just derived and the totals would count it. A system thread keeps its row facts — reply
/// count, latest reply, participants — and loses everything about reading, whichever way
/// `show_system` stands; the flag only decides whether the channel's row counts include it.
pub async fn attach_thread_facts(
    state: &AppState,
    channel: &ChannelId,
    page: &mut crate::threads::TimelinePage,
    classification: &crate::classification::Classification,
    show_system: bool,
) -> ThreadPageFacts {
    // Bindings never act on infrastructure, shown or not.
    let no_bang = classification.excluded(false);
    let mut ids: Vec<String> = page
        .threads
        .iter()
        .map(|summary| summary.id.clone())
        .collect();
    if let Some(single) = &page.thread {
        if !ids.contains(&single.id) {
            ids.push(single.id.clone());
        }
    }
    // Slice 2 (`#1986`): the roots on the messages page itself carry the same facts, so their
    // ids are counted in the same one read.
    for message in &page.messages {
        if let Some(thread) = &message.thread {
            if thread.is_root && !ids.contains(&thread.id) {
                ids.push(thread.id.clone());
            }
        }
    }
    let facts = if ids.is_empty() {
        None
    } else {
        state.message_cache.thread_facts(channel, &ids).await
    };
    let by_id: std::collections::HashMap<String, crate::cache::ThreadFact> = facts
        .unwrap_or_default()
        .into_iter()
        .map(|fact| (fact.thread_id.clone(), fact))
        .collect();
    // Timed against everything this pass counts (`#3453`): the held replies
    // name their thread, a summary's root takes the summary's id, and the
    // page's own messages carry theirs. Without this a timeline-only fix
    // would look done while the card still counted a surfaced thread's
    // exchange as read.
    let mut placed: std::collections::HashMap<&str, Option<&str>> =
        std::collections::HashMap::new();
    for fact in by_id.values() {
        for reply in &fact.replies {
            placed.insert(reply.id.as_str(), Some(fact.thread_id.as_str()));
        }
    }
    for summary in page.threads.iter().chain(page.thread.iter()) {
        if let Some(root) = &summary.root {
            placed.insert(root.id.as_str(), Some(summary.id.as_str()));
        }
    }
    for message in &page.messages {
        placed
            .entry(message.id.as_str())
            .or_insert_with(|| message.thread.as_ref().map(|thread| thread.id.as_str()));
    }
    let dismissed: Option<std::collections::HashSet<String>> =
        dismissal_marks_or_none(state, channel)
            .await
            .ok()
            .map(|marks| {
                marks_that_count_placed(marks, &placed, classification)
                    .into_iter()
                    .map(|mark| mark.message.0)
                    .collect()
            });
    let pins = state.store.thread_pins(channel).await.ok();
    let noise = noise_for(state, channel, classification).await;
    // `#2812`: the binding join. Pins from roots in this answer; when the page carries any,
    // ONE bounded cache scan for newer pins of the same agents (rows examined capped in the
    // reader, newest first) — no read at all otherwise, and no provider read ever. A
    // superseder past the cap leaves its card muted pinned: stale, never falsely live.
    let mut pin_by_thread: std::collections::HashMap<String, PagePin> =
        std::collections::HashMap::new();
    for summary in page.threads.iter().chain(page.thread.iter()) {
        if let Some(pin) = summary
            .root
            .as_ref()
            .and_then(|root| pin_of_root(root, &no_bang))
        {
            pin_by_thread.insert(pin.thread_id.clone(), pin);
        }
    }
    for message in &page.messages {
        if let Some(pin) = pin_of_root(message, &no_bang) {
            pin_by_thread.entry(pin.thread_id.clone()).or_insert(pin);
        }
    }
    let mut newest: std::collections::HashMap<String, PagePin> = std::collections::HashMap::new();
    if !pin_by_thread.is_empty() {
        let agents: std::collections::HashSet<String> = pin_by_thread
            .values()
            .map(|pin| pin.agent.clone())
            .collect();
        let oldest_ms = pin_by_thread
            .values()
            .map(|pin| pin.ms)
            .min()
            .unwrap_or(i64::MIN);
        if let Some(held) = state
            .message_cache
            .bang_pins(channel, oldest_ms, agents, no_bang.clone())
            .await
        {
            for pin in held {
                pin_by_thread
                    .entry(pin.thread_id.clone())
                    .or_insert(PagePin {
                        thread_id: pin.thread_id,
                        agent: pin.agent,
                        root_message_id: pin.root_message_id,
                        ms: pin.created_ms,
                        numeric: pin.numeric_id,
                    });
            }
        }
        for pin in pin_by_thread.values() {
            match newest.get(&pin.agent) {
                Some(held) if held.order() >= pin.order() => {}
                _ => {
                    newest.insert(
                        pin.agent.clone(),
                        PagePin {
                            thread_id: pin.thread_id.clone(),
                            agent: pin.agent.clone(),
                            root_message_id: pin.root_message_id.clone(),
                            ms: pin.ms,
                            numeric: pin.numeric,
                        },
                    );
                }
            }
        }
    }
    let newest_pins: Vec<crate::threads::NewestPin> = {
        let mut pins: Vec<crate::threads::NewestPin> = newest
            .values()
            .map(|pin| crate::threads::NewestPin {
                agent: pin.agent.clone(),
                thread_id: pin.thread_id.clone(),
                root_message_id: pin.root_message_id.clone(),
                root_micros: pin.ms.saturating_mul(1000),
            })
            .collect();
        pins.sort_by(|a, b| a.agent.cmp(&b.agent));
        pins
    };
    for summary in page.threads.iter_mut().chain(page.thread.iter_mut()) {
        summary.binding = binding_of_pin(pin_by_thread.get(&summary.id), &newest);
        if let Some(root) = summary.root.as_mut() {
            if let Some(thread) = root.thread.as_mut() {
                thread.binding = Some(summary.binding.clone());
            }
        } else if let Some(pin) = pin_by_thread.get(&summary.id) {
            // A rootless summary whose pin the bounded scan found still binds by thread id.
            summary.binding = binding_of_pin(Some(pin), &newest);
        }
    }
    for summary in page.threads.iter_mut().chain(page.thread.iter_mut()) {
        let system = classification.is_system(&summary.id);
        if let Some(marks) = &dismissed {
            // No Done state at all, including a legacy mark written before the
            // thread was classed.
            summary.root_done = (!system)
                .then(|| {
                    summary
                        .root
                        .as_ref()
                        .map(|root| marks.contains(root.id.as_str()))
                })
                .flatten();
        } else if system {
            summary.root_done = None;
        }
        if let Some(records) = &pins {
            summary.pinned = Some(effective_pin(
                summary.root.as_ref().map(|root| root.content.as_str()),
                &summary.id,
                records,
                &no_bang,
            ));
        }
        match by_id.get(&summary.id) {
            Some(fact) if !fact.replies.is_empty() => {
                apply_thread_fact(summary, fact, dismissed.as_ref(), &noise, system);
            }
            _ if summary.reply_count == Some(0) && !system => {
                summary.unread_count = Some(0);
                summary.unread_exact = summary.reply_count_exact;
                summary.replies_done = Some(0);
            }
            _ if system => {
                summary.unread_count = None;
                summary.unread_exact = false;
                summary.replies_done = None;
            }
            _ => {}
        }
    }
    // Slice 2: stamp every root on the messages page with its thread's facts, counted in the
    // same read above, so its row is complete from this answer alone.
    for message in page.messages.iter_mut() {
        let Some((id, reply_count, reply_count_exact)) = message
            .thread
            .as_ref()
            .filter(|thread| thread.is_root)
            .map(|thread| {
                (
                    thread.id.clone(),
                    thread.reply_count,
                    thread.reply_count_exact,
                )
            })
        else {
            continue;
        };
        let system = classification.is_system(&id);
        let root_done = (!system)
            .then(|| {
                dismissed
                    .as_ref()
                    .map(|marks| marks.contains(message.id.as_str()))
            })
            .flatten();
        let pinned = pins
            .as_ref()
            .map(|records| effective_pin(Some(message.content.as_str()), &id, records, &no_bang));
        let fact = by_id.get(&id).filter(|fact| !fact.replies.is_empty());
        let thread = message.thread.as_mut().expect("root thread just read");
        thread.root_done = root_done;
        thread.pinned = pinned;
        thread.binding = Some(binding_of_pin(pin_by_thread.get(&id), &newest));
        match fact {
            Some(fact) => stamp_root_facts(thread, fact, dismissed.as_ref(), &noise, system),
            None if reply_count == Some(0) && !system => {
                thread.unread_count = Some(0);
                thread.unread_exact = reply_count_exact;
                thread.replies_done = Some(0);
            }
            None if system => {
                thread.unread_count = None;
                thread.unread_exact = false;
                thread.replies_done = None;
            }
            None => {}
        }
    }
    let totals = state
        .message_cache
        .thread_totals(channel, classification.excluded(show_system))
        .await;
    ThreadPageFacts {
        newest_pins,
        thread_pins_revision: pins.map(|records| records.revision),
        channel_summary: totals.map(|(thread_count, latest_ms)| {
            // System stays out of the sum AND out of the exactness test: leaving
            // its `unread_count: None` in would make every channel summary
            // inexact the moment somebody showed system messages. The emptiness
            // test reads this filtered list too, so a page of nothing but system
            // threads doesn't claim an exact zero.
            let carried: Vec<&crate::threads::ThreadSummary> = page
                .threads
                .iter()
                .chain(page.thread.iter())
                .filter(|summary| !classification.is_system(&summary.id))
                .collect();
            crate::contract::ChannelSummary {
                thread_count,
                unread_reply_count: carried
                    .iter()
                    .filter_map(|summary| summary.unread_count)
                    .sum(),
                unread_exact: !carried.is_empty()
                    && carried
                        .iter()
                        .all(|summary| summary.unread_count.is_some() && summary.unread_exact),
                latest_activity_at: latest_ms.map(crate::clock::iso_from_ms),
            }
        }),
    }
}

/// A thread's effective pin: its explicit record where one stands, else its bang-bound
/// default from its root's text (`#1550 thread-list-pins`), resolved server-side (`#1986`).
/// A thread in `no_bang` gets no default (`#3453`), while a pin the owner recorded for it
/// is still honoured.
fn effective_pin(
    root_content: Option<&str>,
    thread_id: &str,
    pins: &crate::store::ThreadPins,
    no_bang: &crate::classification::Excluded,
) -> bool {
    pins.records
        .iter()
        .find(|record| record.thread_id == thread_id)
        .map_or_else(
            || {
                !no_bang.contains_thread(thread_id)
                    && root_content
                        .is_some_and(|content| crate::threads::bang_agent_of(content).is_some())
            },
            |record| record.pinned,
        )
}

/// Stamp one root's thread record with its thread's counted facts: [`apply_thread_fact`] for
/// the record a messages page carries (`#1986`, slice 2). Counted through a summary so the
/// two surfaces can never count differently.
fn stamp_root_facts(
    thread: &mut crate::threads::MessageThread,
    fact: &crate::cache::ThreadFact,
    dismissed: Option<&std::collections::HashSet<String>>,
    noise: &crate::noise::NoiseFilter,
    system: bool,
) {
    let mut probe = crate::threads::ThreadSummary {
        class: thread.class.clone(),
        // The probe carries the root's system stamp too (`#3453`), or its
        // facts would count under different rules than its summary's.
        system: thread.system.clone(),
        id: thread.id.clone(),
        root: None,
        title: String::new(),
        reply_count: thread.reply_count,
        reply_count_exact: thread.reply_count_exact,
        updated_at: String::new(),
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
    };
    apply_thread_fact(&mut probe, fact, dismissed, noise, system);
    thread.unread_count = probe.unread_count;
    thread.unread_exact = probe.unread_exact;
    thread.last_reply_at = probe.last_reply_at;
    thread.last_reply_author = probe.last_reply_author;
    thread.last_reply_author_id = probe.last_reply_author_id;
    thread.last_reply_excerpt = probe.last_reply_excerpt;
    thread.participants = probe.participants;
    thread.participants_more = probe.participants_more;
    thread.replies_done = probe.replies_done;
}

/// Count one held thread into its summary: see [`attach_thread_facts`]. `dismissed` is the
/// reader's Done ids for the channel, or `None` when the store could not say (Done counts then
/// stay absent while the rest is still counted).
fn apply_thread_fact(
    summary: &mut crate::threads::ThreadSummary,
    fact: &crate::cache::ThreadFact,
    dismissed: Option<&std::collections::HashSet<String>>,
    noise: &crate::noise::NoiseFilter,
    system: bool,
) {
    let held = u64::try_from(fact.replies.len()).unwrap_or(u64::MAX);
    if system {
        // Row facts below still count; reading doesn't, legacy marks included.
        summary.unread_count = None;
        summary.unread_exact = false;
        summary.replies_done = None;
    } else if let Some(marks) = dismissed {
        summary.replies_done = Some(
            fact.replies
                .iter()
                .filter(|reply| marks.contains(reply.id.as_str()))
                .count() as u64,
        );
        summary.unread_count = Some(
            fact.replies
                .iter()
                .filter(|reply| {
                    !marks.contains(reply.id.as_str())
                        && !reply.content.trim().is_empty()
                        && !noise.is_noise_parts(&crate::noise::Parts {
                            id: &reply.id,
                            author_id: &reply.author_id,
                            author_is_bot: reply.author_is_bot,
                            thread_id: Some(&fact.thread_id),
                            transcript: summary.class.is_some(),
                            system: summary.system.is_some(),
                            partial: reply.content_partial,
                            content: &reply.content,
                        })
                })
                .count() as u64,
        );
        summary.unread_exact =
            summary.reply_count_exact && summary.reply_count.is_some_and(|count| held >= count);
    }
    if let Some(last) = fact.replies.last() {
        summary.last_reply_at = Some(crate::clock::iso_from_ms(last.created_ms));
        summary.last_reply_author = Some(last.author.clone());
        summary.last_reply_author_id = Some(last.author_id.clone());
        summary.last_reply_excerpt = last
            .content
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(crate::threads::title_from_line);
    }
    let mut counts: Vec<(String, String, u64)> = Vec::new();
    for reply in &fact.replies {
        let key = (reply.author_id.as_str().to_owned(), reply.author.clone());
        match counts
            .iter_mut()
            .find(|(id, author, _)| (id.clone(), author.clone()) == key)
        {
            Some((_, _, count)) => *count += 1,
            None => counts.push((key.0, key.1, 1)),
        }
    }
    counts.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.1.cmp(&b.1)));
    let distinct = counts.len();
    summary.participants = counts
        .into_iter()
        .take(MAX_THREAD_PARTICIPANTS)
        .map(
            |(author_id, author, reply_count)| crate::threads::ThreadParticipant {
                author,
                author_id: crate::model::UserId(author_id),
                reply_count,
            },
        )
        .collect();
    summary.participants_more =
        u32::try_from(distinct.saturating_sub(MAX_THREAD_PARTICIPANTS)).unwrap_or(u32::MAX);
}

/// Colour a batch of messages for the page: the history walk, the message list and lookup, one
/// ingested or live message. See [`attach_page_hues`].
pub async fn attach_message_hues(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: &ChannelId,
    messages: &mut [Message],
) {
    let refs = hue_refs_of(&*messages, &[], None);
    let hues = hues_for(state, caller, channel, &refs).await;
    stamp_hues(messages, &hues);
}

/// Take a browser's remembered colours for one channel's uncoloured threads, returning the
/// channel, how many were taken, and the channel's hues as they then stand. Write scope (the
/// route's extractor, as everywhere). `#427 server-thread-hues`: the migration that lets the
/// colours the owner already sees (`#396 thread-color-memory`) survive the move here — first
/// writer wins, so a thread this server coloured first keeps its colour and says so in the hues
/// handed back.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] outside the allowlist; [`OpError::Store`] when no store is
/// configured, an id or hue is refused, or the write fails.
pub async fn seed_thread_hues(
    state: &AppState,
    channel_id: &str,
    seeds: &[(crate::thread_hues::HueRef, u16)],
) -> Result<(ChannelInfo, u64, Vec<crate::thread_hues::AssignedHue>), OpError> {
    let channel = allowed(state, channel_id).await?;
    let taken = state.store.seed_thread_hues(&channel.id, seeds).await?;
    let hues = state.store.thread_hues(&channel.id).await?;
    Ok((channel, taken, hues))
}

/// What happened when a summary was asked for.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case", tag = "state", content = "summary")]
pub enum SummaryOutcome {
    /// The message was short enough to read as it is; nothing was generated and nothing was
    /// cached. Distinguished from a summary on purpose: a page must be able to show the original
    /// rather than a shortened copy of something that was already short.
    BelowThreshold,
    /// Served from the store, under the current policy.
    Cached(String),
    /// Generated now, and filed.
    Generated(String),
}

impl SummaryOutcome {
    /// The summary text, when there is one.
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::BelowThreshold => None,
            Self::Cached(text) | Self::Generated(text) => Some(text),
        }
    }
}

/// One summary, and what it cost to obtain.
///
/// A struct rather than a tuple because the third member is the whole point of it existing: the
/// open question about a hosted conversational agent is how long a round trip to one takes
/// compared with a full-size model, and a deployment that cannot answer that from its own logs and
/// its own API has to run a separate experiment to find out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summarised {
    /// The channel it came from.
    pub channel: ChannelInfo,
    /// Whether it was below the threshold, served from the cache, or generated now.
    pub outcome: SummaryOutcome,
    /// Wall-clock milliseconds spent inside the summariser.
    ///
    /// `None` when none was called — a message below the threshold, or a cache hit. That is the
    /// distinction worth keeping: a zero here would say "the vendor answered instantly", which is
    /// a very different claim from "no vendor was asked".
    pub generated_in_ms: Option<u64>,
}

/// One message, summarised — from the cache when the policy and the text are unchanged. Read
/// scope to ASK; write scope to leave anything behind.
///
/// The ORDER here is load-bearing. The allowlist first, then what the page itself read in the
/// last thirty seconds, then the threshold, then the store, and only then the chat provider and
/// the summariser:
///
/// * **The threshold is checked BEFORE the cache and before the summariser**, so a short message
///   costs neither a lookup nor a call.
/// * **A hit costs no chat call when the row was just read.** `#208 persistent-cache`, milestone
///   `summary-keep`. The page asks for a summary of a row it has just drawn, so the text is in
///   [`crate::read_ahead`] already; a stored summary of exactly that text is answered from there,
///   with no upstream read. That memory is the thirty-second one speech preparation uses, cleared
///   by pushed edits and deletes, delta deletions and the purge, so a summary is never made from
///   text older than the page was shown and a pushed delete is honoured at once. On a provider
///   whose feed carries no deletes, a message deleted upstream in those thirty seconds can still
///   have its stored summary served, which is the window speech preparation already accepts.
/// * **Requests that miss together share one fetch.** Otherwise the channel window is read through
///   the same per-channel turn speech preparation takes
///   ([`crate::read_ahead::ReadAhead::window_turn`]), so twenty rows asked for at once cost one
///   window read, not twenty.
///
/// `caller` is the scope the credential actually carries, and it decides what is WRITTEN. A
/// read-scope token may SPEND the cache and may never FILL it: it is never filed, never keeps an
/// entry alive, and is served a stored answer cut shorter than the cap now in force rather than
/// asking for a longer one it could not keep. The read token is the one pasted into a hosted voice
/// agent, and a durable write reachable from the least-trusted credential is precisely what the
/// two-token split exists to prevent — see [`crate::http`] for the rule stated once. A write-scope
/// hit more than a day old is kept alive ([`crate::store::StateStore::touch_summary`]), so the age
/// limit counts from the last use.
///
/// What is stored is the answer uncut up to a generous ceiling; what is handed out is cut at the
/// cap in force ([`crate::summarize::cut_for_serving`]).
///
/// The summariser is a model being fed channel text, so the request is built through
/// [`crate::summarize::SummaryRequest::new`], which frames it with [`crate::untrusted`] — the
/// fence is part of constructing the request rather than something this function could forget. A
/// summary is not exempt from the boundary for being short.
///
/// # Errors
///
/// [`OpError::UnknownChannel`] outside the allowlist; [`OpError::UnknownMessage`] when the
/// message is not in the fetched window; [`OpError::Chat`] when the fetch fails;
/// [`OpError::Summarizer`] when the summariser refuses. A store that is unavailable is NOT an
/// error here — see below.
pub async fn summarize_message(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    message_id: &str,
    also: &[String],
    limit: Option<u16>,
) -> Result<Summarised, OpError> {
    summarize_message_scoped(state, caller, channel_id, message_id, also, limit, None).await
}

/// Summarize messages from a selected thread without mixing in other threads' context.
///
/// See [`summarize_message`] for the order of work and what each scope may write.
pub async fn summarize_message_scoped(
    state: &AppState,
    caller: crate::auth::Scope,
    channel_id: &str,
    message_id: &str,
    also: &[String],
    limit: Option<u16>,
    thread_id: Option<&str>,
) -> Result<Summarised, OpError> {
    // Before anything is recalled or fetched: a shared window fetch that finished after this
    // instant is fresh enough to answer this request.
    let began = std::time::Instant::now();
    state.summary_counters.request();
    if thread_id.is_some() && also.len() >= usize::from(MAX_PAGE) {
        return Err(ChatError::Refused("too many messages in one summary".to_owned()).into());
    }
    let channel = allowed(state, channel_id).await?;
    if let Some(thread_id) = thread_id {
        validate_thread_id(thread_id)?;
    }

    // FROM MEMORY. Every message the row is made of, as the page was just handed it.
    let mut ids = Vec::with_capacity(1 + also.len());
    ids.push(message_id.to_owned());
    ids.extend(also.iter().cloned());
    let mut recalled = state.read_ahead.recall(&channel.id, thread_id, &ids);
    if let Some(target) = combined_row(message_id, also, |id| recalled.remove(id)) {
        if below_threshold(state, &target) {
            return Ok(below_threshold_answer(channel));
        }
        let key = summary_key(state, &channel, &target);
        match stored_summary(state, caller, &key).await {
            Stored::Serve { text, below_cap } => {
                state.summary_counters.hit(true, below_cap);
                return Ok(cached_answer(channel, text));
            }
            Stored::Miss { below_cap } => {
                // A thread summary takes no context, and neither does a deployment configured for
                // none: the text in hand is everything the summariser would be shown.
                if thread_id.is_some() || state.config.summaries.context_messages == 0 {
                    return generate_summary(state, caller, channel, &target, &[], key, below_cap)
                        .await;
                }
            }
        }
    }

    // UPSTREAM: the existing path, with the channel window shared between requests.
    let window = if let Some(thread_id) = thread_id {
        let fetching = std::time::Instant::now();
        let messages = if looks_up_by_ids(state, &channel.id) {
            // remote-ops-audit W11 `#287 bulk-reads`: every part of the row in one lookup. A part
            // the provider proved absent is a message this server cannot see. The summary's own
            // message is shadowed for the summary; the ones joined to it are not counted again.
            let wanted = MessageId(message_id.to_owned());
            let shadow = state.message_cache.shadow(
                &channel.id,
                Ask::Message {
                    consumer: Consumer::Summary,
                    id: wanted.clone(),
                },
                &Excluded::default(),
                || crate::recent::live_fed(state, &channel.id),
            );
            lookup_messages(
                state,
                caller,
                &channel,
                Some(thread_id),
                &ids,
                limit,
                shadow.map(|shadow| (wanted, shadow)),
                false,
            )
            .await?
            .messages
            .into_iter()
            .collect::<Option<Vec<Message>>>()
            .ok_or(OpError::UnknownMessage)?
        } else {
            let mut messages = Vec::with_capacity(ids.len());
            for id in &ids {
                // The summary's own message is shadowed for the summary; the ones joined to it are
                // not counted again.
                let consumer = (id == message_id).then_some(Consumer::Summary);
                let (_, message) = message_by_id_scoped_for(
                    state,
                    caller,
                    channel_id,
                    id,
                    limit,
                    Some(thread_id),
                    consumer,
                )
                .await?;
                messages.push(message);
            }
            messages
        };
        state.summary_counters.fetched(messages.len());
        // As speech preparation does: the next request for these rows recalls them.
        state
            .read_ahead
            .remember(&channel.id, Some(thread_id), &messages, fetching);
        Window {
            channel,
            messages,
            limit: state.effective_limit(limit),
            as_of: None,
            pending: false,
        }
    } else {
        shared_window(state, caller, channel, limit, began, message_id).await?
    };
    let position = window
        .messages
        .iter()
        .position(|m| m.id.as_str() == message_id)
        .ok_or(OpError::UnknownMessage)?;

    // WHAT THE READER IS LOOKING AT, WHICH MAY BE SEVERAL MESSAGES.
    //
    // A post over Discord's length limit arrives as a message and a short trailing remainder, and
    // the page draws those as one row. Summarising only the first would describe the part that
    // stops mid-sentence and ignore the end of it — and the tail on its own is the least
    // summarisable text in the channel, being the back half of a sentence whose front half is
    // somewhere else. So the group is joined FIRST and summarised as the one piece of writing it
    // was before Discord cut it up.
    //
    // The identity stays the first message's throughout: that is what the row is keyed by, what a
    // reply threads from, and what the cache is filed under. Only the CONTENT is combined — and
    // because the cache key hashes that content, a row that later groups differently is a
    // different key rather than a stale hit.
    let target = combined_row(message_id, also, |id| {
        window
            .messages
            .iter()
            .find(|m| m.id.as_str() == id)
            .cloned()
    })
    .ok_or(OpError::UnknownMessage)?;

    if below_threshold(state, &target) {
        return Ok(below_threshold_answer(window.channel));
    }

    let key = summary_key(state, &window.channel, &target);
    // A store that is absent or broken degrades to "generate every time", loudly in the log and
    // silently to the caller. The alternative — refusing to summarise because the CACHE is not
    // configured — would make an optional durability feature a hard dependency of a read.
    let below_cap = match stored_summary(state, caller, &key).await {
        Stored::Serve { text, below_cap } => {
            state.summary_counters.hit(false, below_cap);
            return Ok(cached_answer(window.channel, text));
        }
        Stored::Miss { below_cap } => below_cap,
    };

    // `#3453`: the target is an explicit ask and its neighbours aren't, so
    // system traffic leaves the context a model is shown while the target
    // itself stands — including where the target is the envelope. Filtering
    // after the position is found in the raw window is what keeps the speech
    // memory whole; `ReadAhead::remember` says why it has to stay that way.
    // The whole window is classed, not just the slice, since a weekly root
    // can stand above the context while its answer stands inside it. A store
    // that can't answer refuses the summary rather than sending an envelope
    // to a model, where a broken summary cache above merely regenerates.
    let classification = classification_for_messages(
        state,
        &window.channel.id,
        &window.messages,
        Writes::for_caller(caller),
    )
    .await?;
    let start = position.saturating_sub(state.config.summaries.context_messages);
    let context: Vec<Message> = window.messages[start..position]
        .iter()
        .filter(|message| !classification.is_system_message(message))
        .cloned()
        .collect();
    generate_summary(
        state,
        caller,
        window.channel.clone(),
        &target,
        &context,
        key,
        below_cap,
    )
    .await
}

/// The row a summary is about: the message `message_id`, with the `also` messages' text joined on
/// after it, one per line, in the order given. `None` when any of them cannot be found.
fn combined_row(
    message_id: &str,
    also: &[String],
    mut find: impl FnMut(&str) -> Option<Message>,
) -> Option<Message> {
    let mut combined = find(message_id)?;
    if !also.is_empty() {
        let mut parts = vec![combined.content.clone()];
        for id in also {
            parts.push(find(id)?.content);
        }
        combined.content = parts.join("\n");
    }
    Some(combined)
}

fn below_threshold(state: &AppState, target: &Message) -> bool {
    target.content.chars().count() < state.config.summaries.threshold_chars
}

fn below_threshold_answer(channel: ChannelInfo) -> Summarised {
    Summarised {
        channel,
        outcome: SummaryOutcome::BelowThreshold,
        generated_in_ms: None,
    }
}

fn cached_answer(channel: ChannelInfo, text: String) -> Summarised {
    Summarised {
        channel,
        outcome: SummaryOutcome::Cached(text),
        generated_in_ms: None,
    }
}

fn summary_key(
    state: &AppState,
    channel: &ChannelInfo,
    target: &Message,
) -> crate::store::SummaryKey {
    crate::store::SummaryKey {
        channel: channel.id.clone(),
        message: target.id.clone(),
        content_hash: crate::summarize::content_hash(&target.content),
        version: state.summary_version.to_string(),
    }
}

/// Delete a channel's cached summaries and thread sentences, keeping its thread names, and answer
/// how many went: the count is all that is logged. `#208 persistent-cache`.
///
/// The sentences this server remembers go too, so a channel shown again in the same process is not
/// shown from memory what was just deleted from the store, and the threads waiting to be named
/// there are dropped. Called when the owner takes a channel off the list, and when the message
/// cache erases a channel that is no longer listed under any provider ([`crate::cache::orphans`]).
pub async fn forget_channel_summaries(
    store: &dyn crate::store::StateStore,
    thread_names: &crate::summarize::threads::ThreadNames,
    channel: &ChannelId,
) -> u64 {
    // Nothing more is read there to name a thread either (remote-ops-audit W5).
    thread_names.forget_channel_queue(channel);
    thread_names.forget_channel_sentences(channel);
    // `#3510 discord-short-links`: its received short references go too,
    // or a directory scan keeps a removed channel's numbers alive while
    // the route refuses it fresh ones.
    crate::short_refs::forget_received(channel.as_str());
    match store.forget_channel_summaries(channel).await {
        Ok(deleted) => deleted,
        Err(crate::store::StoreError::Unavailable(_)) => 0,
        Err(error) => {
            tracing::warn!(%error, "a channel taken off the list kept its cached summaries");
            0
        }
    }
}

/// What the store has for one key, from this caller's point of view.
enum Stored {
    /// Serve this, already cut for serving. `below_cap` when the stored answer was cut shorter
    /// than the cap now in force (only ever served to a read-scope caller).
    Serve { text: String, below_cap: bool },
    /// Ask the summariser. `below_cap` when there IS an entry, cut shorter than the cap now in
    /// force, and this write-scope caller is to replace it.
    Miss { below_cap: bool },
}

/// Look `key` up for `caller`. Keeps a write-scope hit alive; writes nothing for a read-scope one.
async fn stored_summary(
    state: &AppState,
    caller: crate::auth::Scope,
    key: &crate::store::SummaryKey,
) -> Stored {
    let requested = state.config.summaries.target_chars;
    let may_write = caller >= crate::auth::Scope::Write;
    match state.store.cached_summary(key).await {
        Ok(Some(hit)) => {
            let below_cap = crate::summarize::cut_below_cap(hit.cut_at, requested);
            if below_cap && may_write {
                return Stored::Miss { below_cap: true };
            }
            if may_write
                && hit.made_at_ms < crate::store::now_ms() - crate::store::SUMMARY_TOUCH_AFTER_MS
            {
                if let Err(error) = state.store.touch_summary(key).await {
                    tracing::warn!(%error, "a cached summary could not be kept alive");
                }
            }
            Stored::Serve {
                text: crate::summarize::cut_for_serving(&hit.text, requested),
                below_cap,
            }
        }
        Ok(None) | Err(crate::store::StoreError::Unavailable(_)) => {
            Stored::Miss { below_cap: false }
        }
        Err(error) => {
            tracing::warn!(%error, "summary cache unreadable; generating uncached");
            Stored::Miss { below_cap: false }
        }
    }
}

/// The channel window for a summary, read once for every request of the channel that misses at
/// the same time: through the same turn speech preparation takes. `#208 persistent-cache`.
///
/// A request that waited behind a fetch which finished after it began, and was at least as wide as
/// its own, rebuilds that window from memory instead of reading it again. If any message of it has
/// been forgotten since — an edit or a delete was pushed — it reads the window itself, shadowed for
/// the summary of `message_id` ([`crate::cache::shadow`]).
async fn shared_window(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: ChannelInfo,
    limit: Option<u16>,
    began: std::time::Instant,
    message_id: &str,
) -> Result<Window, OpError> {
    let width = window_limit(state, limit);
    let mut turn = state.read_ahead.window_turn(&channel.id).await;
    if let Some(read) = turn
        .as_ref()
        .filter(|read| read.finished >= began && read.limit >= width)
    {
        if let Some(messages) = state.read_ahead.recall_window(&channel.id, read) {
            state.summary_counters.joined();
            return Ok(Window {
                channel,
                messages,
                limit: read.limit,
                as_of: read.as_of.clone(),
                pending: false,
            });
        }
    }
    // `messages` remembers the window for everyone else as well. `remote-ops-audit`: counted as a
    // summary's context, whoever asked for the summary.
    let wants = Wants::Message(Consumer::Summary, MessageId(message_id.to_owned()));
    let window = crate::read_reason::ReadReason::SummaryWindow
        .scope(messages_for(
            state,
            caller,
            channel.id.as_str(),
            limit,
            wants,
        ))
        .await?;
    state.summary_counters.fetched(1);
    *turn = Some(crate::read_ahead::WindowRead::of(&window));
    Ok(window)
}

/// Ask the summariser, file the answer for a write-scope caller, and hand it out cut for serving.
async fn generate_summary(
    state: &AppState,
    caller: crate::auth::Scope,
    channel: ChannelInfo,
    target: &Message,
    context: &[Message],
    key: crate::store::SummaryKey,
    below_cap: bool,
) -> Result<Summarised, OpError> {
    state.summary_counters.miss();
    let requested = state.config.summaries.target_chars;
    let request = crate::summarize::SummaryRequest::new(target, context, requested);
    // Timed HERE rather than inside the summariser, so the number is the WHOLE cost of answering
    // — the vendor round trip plus everything this server does around it — rather than the part
    // the vendor happens to report. That is the number a reader waiting for a row is living
    // through, and it is what the page quotes back as a median.
    let began = std::time::Instant::now();
    let generated = state.summarizer.summarize(&request).await;
    let generated_in_ms = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
    // Logged on the failure path too. A summariser that takes thirty seconds to time out is a
    // performance fact about the deployment, and it is the one a person is most likely to want.
    tracing::info!(
        backend = state.summarizer.backend(),
        elapsed_ms = generated_in_ms,
        ok = generated.is_ok(),
        "asked the summariser for one message"
    );
    let generated = generated?;
    state.summary_counters.generated(below_cap);
    if caller >= crate::auth::Scope::Write {
        if let Err(error) = state
            .store
            .cache_summary(&key, &generated.text, generated.cut_at)
            .await
        {
            tracing::warn!(%error, "summary could not be cached; it will be generated again");
        }
    } else {
        tracing::debug!(
            "a read-scope caller asked for a summary; it was generated and NOT filed, because a \
             read token may spend the cache and never fill it"
        );
    }
    Ok(Summarised {
        channel,
        outcome: SummaryOutcome::Generated(crate::summarize::cut_for_serving(
            &generated.text,
            requested,
        )),
        generated_in_ms: Some(generated_in_ms),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::Scope;
    use crate::store::StateStore as _;
    use crate::testing::{self, READ_CHANNEL, WRITE_CHANNEL};

    fn summary(id: &str, updated_at: &str, replies: u64) -> crate::threads::ThreadSummary {
        crate::threads::ThreadSummary {
            class: None,
            system: None,
            id: id.to_owned(),
            root: None,
            title: id.to_owned(),
            reply_count: Some(replies),
            reply_count_exact: true,
            updated_at: updated_at.to_owned(),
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
    }

    #[test]
    fn thread_facts_count_a_thread_longer_than_a_page() {
        // `#1986 vibe-talk-one-page-complete-rows`: 120 held replies (more than a 50 page, more
        // than the 99 ceiling) count in full: 10 Done, 1 noise, 1 empty, so 108 unread; exact
        // because the provider count is exact and every reply is held. 10 authors cap at 8.
        let mut summary = summary("t", "2026-10-01T00:00:00Z", 120);
        let replies: Vec<crate::cache::ThreadFactReply> = (1..=120_i64)
            .map(|i| crate::cache::ThreadFactReply {
                id: crate::model::MessageId(format!("r{i}")),
                author: format!("author-{}", i % 10),
                author_id: crate::model::UserId(format!("U-{}", i % 10)),
                author_is_bot: false,
                content_partial: false,
                created_ms: 1_790_812_800_000 + i * 1000,
                content: if i == 120 {
                    "latest words here".to_owned()
                } else if i == 119 {
                    String::new()
                } else {
                    format!("reply {i}")
                },
            })
            .collect();
        let fact = crate::cache::ThreadFact {
            thread_id: "t".to_owned(),
            replies,
        };
        let dismissed: std::collections::HashSet<String> =
            (1..=10).map(|i| format!("r{i}")).collect();
        let noise = crate::noise::NoiseFilter::new(&["reply 50"], &[]);
        apply_thread_fact(&mut summary, &fact, Some(&dismissed), &noise, false);
        assert_eq!(summary.replies_done, Some(10));
        assert_eq!(
            summary.unread_count,
            Some(108),
            "120 - 10 Done - 1 noise - 1 empty"
        );
        assert!(summary.unread_exact);
        assert_eq!(
            summary.last_reply_excerpt.as_deref(),
            Some("latest words here")
        );
        assert_eq!(summary.last_reply_author.as_deref(), Some("author-0"));
        assert_eq!(summary.participants.len(), MAX_THREAD_PARTICIPANTS);
        assert_eq!(summary.participants_more, 2);
        assert_eq!(summary.participants[0].reply_count, 12);
    }

    #[test]
    fn root_facts_stamp_the_same_counts_onto_a_root_record() {
        // `#1986` slice 2: a root on the messages page carries what its summary carries.
        let mut thread = crate::threads::MessageThread {
            class: None,
            system: None,
            id: "t".to_owned(),
            root_message_id: None,
            is_root: true,
            broadcast: false,
            reply_count: Some(2),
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
        };
        let fact = crate::cache::ThreadFact {
            thread_id: "t".to_owned(),
            replies: vec![
                crate::cache::ThreadFactReply {
                    id: crate::model::MessageId("r1".to_owned()),
                    author: "ada".to_owned(),
                    author_id: crate::model::UserId("U-ada".to_owned()),
                    author_is_bot: false,
                    content_partial: false,
                    created_ms: 1_790_812_800_000,
                    content: "first".to_owned(),
                },
                crate::cache::ThreadFactReply {
                    id: crate::model::MessageId("r2".to_owned()),
                    author: "grace".to_owned(),
                    author_id: crate::model::UserId("U-grace".to_owned()),
                    author_is_bot: false,
                    content_partial: false,
                    created_ms: 1_790_812_900_000,
                    content: "latest reply words".to_owned(),
                },
            ],
        };
        let dismissed: std::collections::HashSet<String> = ["r1".to_owned()].into_iter().collect();
        stamp_root_facts(
            &mut thread,
            &fact,
            Some(&dismissed),
            &crate::noise::NoiseFilter::nothing(),
            false,
        );
        assert_eq!(thread.unread_count, Some(1));
        assert!(thread.unread_exact);
        assert_eq!(thread.replies_done, Some(1));
        assert_eq!(thread.last_reply_author.as_deref(), Some("grace"));
        assert_eq!(
            thread.last_reply_excerpt.as_deref(),
            Some("latest reply words")
        );
        assert_eq!(thread.participants.len(), 2);
    }

    #[test]
    fn a_bridge_warning_among_held_replies_is_not_unread_and_a_reply_under_one_is() {
        // `#3401 bridge-warnings-auto-read`: this is the one counting path that used to drop the
        // author, so it gets its own case. The card judges a held reply on the evidence the
        // thread itself uses, which is why the same warning quoted by a person still counts.
        let warning = "[agentctl chat bridge] WARNING: _coordinator wrote a reply to your \
                       message (reply ID 001) 7 min ago, but the bridge did not capture it, \
                       so it was not posted. coordinator has been asked to send it again._";
        let reply = |id: &str, author: &str, bot: bool, at: i64, content: &str| {
            crate::cache::ThreadFactReply {
                id: crate::model::MessageId(id.to_owned()),
                author: author.to_owned(),
                author_id: crate::model::UserId(format!("U-{author}")),
                author_is_bot: bot,
                content_partial: false,
                created_ms: at,
                content: content.to_owned(),
            }
        };
        let mut summary = summary("t", "2026-10-01T00:00:00Z", 3);
        let fact = crate::cache::ThreadFact {
            thread_id: "t".to_owned(),
            replies: vec![
                reply("r1", "bridge", true, 1_790_812_800_000, warning),
                reply("r2", "ada", false, 1_790_812_900_000, warning),
                reply(
                    "r3",
                    "bridge",
                    true,
                    1_790_813_000_000,
                    "[coordinator] [agentctl chat bridge] WARNING: missed when printed, \
                     posted from the transcript 3 min later\nthe gate is green",
                ),
            ],
        };
        let noise = crate::noise::NoiseFilter::new::<&str>(&[], &[])
            .with_bridge_authors(&["U-bridge"], false);
        apply_thread_fact(
            &mut summary,
            &fact,
            Some(&std::collections::HashSet::new()),
            &noise,
            false,
        );
        assert_eq!(
            summary.unread_count,
            Some(2),
            "the quotation and the real reply count; the bridge's warning doesn't"
        );
        assert!(summary.unread_exact);
    }

    #[test]
    fn a_warning_root_stays_its_threads_root_in_a_recap() {
        // `#3401`: dropping noise first presented the first reply as the root of a held-alarm
        // thread. A placeholder root isn't listed either, although it still names and
        // dates its thread; a warning is the thread's opening.
        let held = |id: &str, at: i64, content: &str, warning: bool| {
            let mut message = crate::cache::fixtures::message(id, "bridge", content, at);
            message.noise = warning;
            message.bridge_warning = warning;
            message
        };
        let context = thread_context_from(
            vec![
                held(
                    "1",
                    1_798_000_000_000,
                    "[agentctl chat bridge] WARNING: held",
                    true,
                ),
                held("2", 1_798_000_060_000, "the first reply", false),
            ],
            i64::MAX,
            false,
        );
        assert_eq!(context.root.expect("root").id.as_str(), "1");
        assert_eq!(context.opening.len(), 1);
        // The counts use the same predicate as the DONE tag, or a warning-only window renders
        // DONE 0 over a DONE line.
        let recap = assemble_recap(
            crate::model::ChannelInfo {
                id: crate::model::ChannelId("111".to_owned()),
                label: "team".to_owned(),
                writable: true,
                alias: None,
                added: false,
                provider: None,
                write_source: None,
            },
            0,
            i64::MAX,
            vec![held(
                "1",
                1_798_000_000_000,
                "[agentctl chat bridge] WARNING: held",
                true,
            )],
            std::collections::HashSet::new(),
            None,
            0,
            false,
            false,
            None,
            std::collections::BTreeMap::new(),
            Vec::new(),
        );
        assert_eq!(
            (recap.counts.done, recap.counts.unread, recap.counts.noise),
            (1, 0, 0)
        );
    }

    #[tokio::test]
    async fn a_thread_an_opening_hides_doesnt_make_the_held_recap_pending() {
        // `#3468`: the held walk reads a thread's replies before its
        // opening proves the weekly root, so both scopes have to lose their
        // say together. The weekly evidence here is the worst of each kind
        // — an incomplete replies scope checked long ago and an opening
        // never checked at all — beside an ordinary thread that proved its
        // window, or a helper that dropped every scope would pass too.
        let mut classification =
            crate::classification::Classification::empty(&ChannelId("C1".to_owned()));
        let mut root = crate::cache::fixtures::reply(
            "weekly-root",
            "weekly",
            &crate::system_threads::glossary_definition_title("2026-12-21"),
            1_798_000_000_000,
        );
        if let Some(thread) = &mut root.thread {
            thread.is_root = true;
            thread.root_message_id = Some(MessageId("weekly-root".to_owned()));
        }
        classification
            .observe_messages(&crate::store::disabled::DisabledStore, &[root], false)
            .await
            .expect("the opening classes its thread");
        assert!(classification.is_system("weekly"));

        let scopes = vec![
            ("weekly".to_owned(), Some(100), false),
            ("weekly".to_owned(), None, false),
            ("ordinary".to_owned(), Some(900), true),
        ];
        assert_eq!(
            apply_recap_thread_scopes(Some(1_000), true, scopes.clone(), &classification, false,),
            (Some(900), true),
            "infrastructure the second gate left out dated the answer or made it pending"
        );
        // Shown, the same thread stands where it stands, evidence included.
        assert_eq!(
            apply_recap_thread_scopes(Some(1_000), true, scopes, &classification, true),
            (None, false)
        );
        // And a visible thread's incomplete scope still counts, group or no
        // group: one holding placeholders alone isn't in the groups, and
        // its counts may still grow behind the answer.
        assert_eq!(
            apply_recap_thread_scopes(
                Some(1_000),
                true,
                vec![("quiet".to_owned(), Some(800), false)],
                &classification,
                false,
            ),
            (Some(800), false)
        );
    }

    #[test]
    fn a_thread_list_the_walk_never_read_doesnt_leave_a_held_recap_exact() {
        // `#3468`: Main can spend the shared bound's fiftieth page exactly
        // as it crosses the window's start, and the list then goes unread
        // behind a complete Main. That absence, and each one the sink
        // names, answers differently here, or a helper that called every
        // list doubted would leave threadless channels pending for good.
        use crate::cache::sink::AbsentThreadList;
        assert_eq!(
            apply_recap_list_evidence(Some(1_000), true, None),
            (Some(1_000), false),
            "no page left for the list, though Main's check stands"
        );
        assert_eq!(
            apply_recap_list_evidence(Some(1_000), true, Some(AbsentThreadList::NotNeeded)),
            (Some(1_000), true),
            "a narrowed thread's Main was the whole read"
        );
        assert_eq!(
            apply_recap_list_evidence(
                Some(1_000),
                true,
                Some(AbsentThreadList::ProvenEmpty(Some(900)))
            ),
            (Some(900), true),
            "proven empty, dated by the older check"
        );
        assert_eq!(
            apply_recap_list_evidence(
                Some(1_000),
                true,
                Some(AbsentThreadList::Doubted(Some(900)))
            ),
            (Some(900), false),
            "records the list can't carry may hold in-window replies"
        );
        assert_eq!(
            apply_recap_list_evidence(Some(1_000), true, Some(AbsentThreadList::Doubted(None))),
            (None, false),
            "a gate proves neither the threads nor a check"
        );
    }

    #[test]
    fn thread_facts_are_a_floor_when_not_every_reply_is_held() {
        // Held 2 of an exact 5: the count is real but not whole, so it is not exact.
        let mut summary = summary("t", "2026-10-01T00:00:00Z", 5);
        let fact = crate::cache::ThreadFact {
            thread_id: "t".to_owned(),
            replies: vec![crate::cache::ThreadFactReply {
                id: crate::model::MessageId("r1".to_owned()),
                author: "ada".to_owned(),
                author_id: crate::model::UserId("U-ada".to_owned()),
                author_is_bot: false,
                content_partial: false,
                created_ms: 1_790_812_800_000,
                content: "hi".to_owned(),
            }],
        };
        apply_thread_fact(
            &mut summary,
            &fact,
            Some(&std::collections::HashSet::new()),
            &crate::noise::NoiseFilter::nothing(),
            false,
        );
        assert_eq!(summary.unread_count, Some(1));
        assert!(!summary.unread_exact);
    }

    #[test]
    fn a_system_thread_keeps_its_row_facts_and_loses_its_reading() {
        // `#3453`: shown or not, infrastructure carries no unread count and no
        // Done count — a legacy mark included — while its latest reply and its
        // participants still describe the row.
        let mut summary = summary("weekly", "2026-10-01T00:00:00Z", 2);
        summary.unread_count = Some(2);
        summary.unread_exact = true;
        summary.replies_done = Some(1);
        let reply = |id: &str, author: &str, at: i64| crate::cache::ThreadFactReply {
            id: crate::model::MessageId(id.to_owned()),
            author: author.to_owned(),
            author_id: crate::model::UserId(format!("U-{author}")),
            author_is_bot: false,
            content_partial: false,
            created_ms: at,
            content: format!("words from {author}"),
        };
        let fact = crate::cache::ThreadFact {
            thread_id: "weekly".to_owned(),
            replies: vec![
                reply("r1", "ada", 1_790_812_800_000),
                reply("r2", "grace", 1_790_812_900_000),
            ],
        };
        let dismissed: std::collections::HashSet<String> = ["r1".to_owned()].into();
        apply_thread_fact(
            &mut summary,
            &fact,
            Some(&dismissed),
            &crate::noise::NoiseFilter::nothing(),
            true,
        );
        assert_eq!(summary.unread_count, None);
        assert!(!summary.unread_exact);
        assert_eq!(summary.replies_done, None);
        assert_eq!(summary.last_reply_author.as_deref(), Some("grace"));
        assert_eq!(summary.participants.len(), 2);
        // No bang default either, while the owner's own pin record stands.
        let no_bang = crate::classification::Excluded {
            thread_ids: ["weekly".to_owned()].into(),
            root_message_ids: Default::default(),
        };
        let none = crate::store::ThreadPins {
            records: Vec::new(),
            revision: 0,
        };
        assert!(!effective_pin(
            Some("!@agent look"),
            "weekly",
            &none,
            &no_bang
        ));
        assert!(effective_pin(
            Some("!@agent look"),
            "ordinary",
            &none,
            &no_bang
        ));
    }

    #[test]
    fn a_step_back_with_no_rows_yet_says_more_above_at_the_same_cursor_and_whether_any_are_coming()
    {
        // `#1886` addendum-1 and `#2264`: the copy's fallback for a step back is empty, more
        // above, the same cursor, marked; `older_pending` only while the view's walk runs.
        let request = crate::threads::TimelineRequest {
            view: crate::threads::TimelineView::Flat,
            thread_id: None,
            before: Some("cursor-1".to_owned()),
            after: None,
            limit: 10,
        };
        for pending in [true, false] {
            let page = older_fallback(&request, pending);
            assert!(page.messages.is_empty());
            assert!(page.has_more);
            assert_eq!(page.next_before.as_deref(), Some("cursor-1"));
            assert_eq!(page.refresh_failed.as_deref(), Some(CACHE_FIRST));
            assert_eq!(page.older_pending, pending);
        }
        let wire = serde_json::to_value(older_fallback(&request, false)).expect("serialises");
        assert!(
            wire.get("older_pending").is_none(),
            "absent means false: {wire}"
        );
    }

    #[test]
    fn a_stale_reason_rides_the_wire_in_snake_case_and_is_absent_when_unsaid() {
        // `#2582 freshness-pill-blames-provider`: the page reads `stale_reason`; an older
        // server (or this one with nothing to say) sends nothing, never a blame.
        let mut page = crate::threads::TimelinePage::default();
        let wire = serde_json::to_value(&page).expect("serialises");
        assert!(
            wire.get("stale_reason").is_none(),
            "unsaid was sent: {wire}"
        );
        for (reason, word) in [
            (crate::threads::StaleReason::Refreshing, "refreshing"),
            (
                crate::threads::StaleReason::ProviderTimeout,
                "provider_timeout",
            ),
            (
                crate::threads::StaleReason::ProviderRateLimited,
                "provider_rate_limited",
            ),
            (
                crate::threads::StaleReason::ProviderRefused,
                "provider_refused",
            ),
            (crate::threads::StaleReason::NotScheduled, "not_scheduled"),
        ] {
            page.stale_reason = Some(reason);
            let wire = serde_json::to_value(&page).expect("serialises");
            assert_eq!(wire["stale_reason"], word);
        }
    }

    #[test]
    fn a_thread_list_from_the_cache_keeps_upstream_s_and_adds_only_what_moved_since() {
        // `#614 timeline-read-failures`.
        let read_at = crate::clock::instant_ms("2026-10-28T07:00:00Z").expect("a time");
        let upstream = vec![
            summary("old", "2026-10-28T05:00:00Z", 4),
            summary("moved", "2026-10-28T06:00:00Z", 2),
        ];
        let held = vec![
            // A reply since the upstream read: the cache's copy, its count at least upstream's.
            summary("moved", "2026-10-28T07:10:00Z", 1),
            // Upstream listed this one with later activity than the cache knows: upstream's.
            summary("old", "2026-10-28T04:00:00Z", 9),
            // New since the read: added.
            summary("new", "2026-10-28T07:05:00Z", 1),
            // Not listed upstream and quiet since: upstream had the chance to list it (its
            // replies were deleted, or it fell out of the scan), so it is not put back.
            summary("gone", "2026-10-28T06:30:00Z", 3),
        ];
        let merged = merge_thread_lists(upstream, held, read_at);
        let listed: Vec<(&str, Option<u64>)> = merged
            .iter()
            .map(|thread| (thread.id.as_str(), thread.reply_count))
            .collect();
        assert_eq!(
            listed,
            [("old", Some(4)), ("new", Some(1)), ("moved", Some(2))]
        );
    }

    #[test]
    fn the_read_back_is_one_sentence_ending_with_the_question() {
        // `#264 voice-send-approval`: the voice page holds a spoken read-back to exactly this.
        assert_eq!(
            read_back("lead team", "on it, rebasing now"),
            "To lead team: on it, rebasing now. Send it?"
        );
        // A text that already ends a sentence is not given a second full stop.
        assert_eq!(
            read_back("lead team", " landed it! "),
            "To lead team: landed it! Send it?"
        );
        assert_eq!(read_back("ops", "done?"), "To ops: done? Send it?");
    }

    #[tokio::test]
    async fn a_channel_outside_the_allowlist_is_refused_for_reads() {
        let (state, _fake) = testing::state();
        let error = messages(&state, Scope::Read, "9999999999", None)
            .await
            .expect_err("an unconfigured channel must not be readable");
        assert!(matches!(error, OpError::UnknownChannel), "{error:?}");
    }

    #[tokio::test]
    async fn a_channel_outside_the_allowlist_is_refused_for_writes_and_never_reaches_discord() {
        let (state, fake) = testing::state();
        let error = reply(&state, "9999999999", "hello", None)
            .await
            .expect_err("an unconfigured channel must not be postable");
        assert!(matches!(error, OpError::UnknownChannel), "{error:?}");
        assert!(
            fake.posted().is_empty(),
            "a refused post must not reach Discord at all: {:?}",
            fake.posted()
        );
    }

    #[tokio::test]
    async fn a_read_only_channel_is_refused_for_writes_and_never_reaches_discord() {
        let (state, fake) = testing::state();
        let error = reply(&state, READ_CHANNEL, "hello", None)
            .await
            .expect_err("a read-only channel must not be postable");
        assert!(matches!(error, OpError::ChannelNotWritable), "{error:?}");
        assert!(fake.posted().is_empty(), "{:?}", fake.posted());
    }

    #[tokio::test]
    async fn a_writable_channel_actually_posts_what_was_asked_for() {
        let (state, fake) = testing::state();
        let (info, posted, _parts) = reply(&state, WRITE_CHANNEL, "shipped it", None)
            .await
            .expect("the writable channel accepts a post");
        assert_eq!(info.id.as_str(), WRITE_CHANNEL);
        assert_eq!(posted.content, "shipped it");
        let recorded = fake.posted();
        assert_eq!(recorded.len(), 1, "{recorded:?}");
        assert_eq!(recorded[0].channel.as_str(), WRITE_CHANNEL);
        assert_eq!(recorded[0].content, "shipped it");
    }

    /// `#934 voice-page-reply-parent-arrow`. A provider that keeps no reply pointer (Slack) is given
    /// this server's own: the posted reply says what it answers, every read of it does, an arrival on
    /// the live path does, and a restart keeps it. A provider's own pointer is never overwritten.
    #[tokio::test]
    async fn a_reply_to_a_provider_without_reply_pointers_keeps_its_parent_through_reads_and_a_restart(
    ) {
        let (state, fake, store) = testing::state_with_store();
        fake.keep_no_reply_pointers();
        let channel = crate::model::ChannelId(WRITE_CHANNEL.to_owned());
        let parent = fake.seed(&channel, "ada", "the question");
        let (_info, posted, _parts) =
            reply(&state, WRITE_CHANNEL, "the answer", Some(parent.as_str()))
                .await
                .expect("the reply posts");
        assert_eq!(
            posted.reply_to.as_ref(),
            Some(&parent),
            "the posted reply does not say what it answers"
        );
        assert_eq!(
            fake.posted()[0].reply_to.as_ref(),
            Some(&parent),
            "fixture: the reply was not posted as one"
        );
        // Every later read: the provider hands it back as a loose message.
        let window = messages(&state, Scope::Read, WRITE_CHANNEL, None)
            .await
            .expect("the channel reads");
        let read = window
            .messages
            .iter()
            .find(|message| message.id == posted.id)
            .expect("the reply is read back");
        assert_eq!(
            read.reply_to.as_ref(),
            Some(&parent),
            "a read of the reply lost what it answers"
        );
        let loose = window
            .messages
            .iter()
            .find(|message| message.id == parent)
            .expect("the question is read back");
        assert_eq!(
            loose.reply_to, None,
            "a message that answers nothing was given a parent"
        );
        // The live path: the same message arriving with no pointer.
        let mut arrived = read.clone();
        arrived.reply_to = None;
        prepare_arrival(&state, Scope::Read, &channel, &mut arrived).await;
        assert_eq!(
            arrived.reply_to.as_ref(),
            Some(&parent),
            "an arrival of the reply lost what it answers"
        );
        // A provider's own pointer stands.
        let mut native = read.clone();
        native.reply_to = Some(crate::model::MessageId("777".to_owned()));
        stamp(&state, std::slice::from_mut(&mut native));
        assert_eq!(
            native
                .reply_to
                .as_ref()
                .map(crate::model::MessageId::as_str),
            Some("777")
        );
        // A restart: a new server on the same store.
        let (restarted, _fake) = testing::state_with(store);
        assert_eq!(
            restarted
                .restore_reply_pointers()
                .await
                .expect("the store reads"),
            1
        );
        let mut again = read.clone();
        again.reply_to = None;
        stamp(&restarted, std::slice::from_mut(&mut again));
        assert_eq!(
            again.reply_to.as_ref(),
            Some(&parent),
            "a restart forgot what the reply answers"
        );
    }

    #[tokio::test]
    async fn an_arrival_cant_assert_a_system_class() {
        // `#3453`: adapter ingest and the Slack tail both come through
        // here, so neither can hide a thread by claiming this server
        // recorded it.
        let (state, _fake) = testing::state();
        let channel = crate::model::ChannelId(READ_CHANNEL.to_owned());
        let mut arrived = crate::cache::fixtures::reply("2", "t1", "hello", 5);
        arrived.thread.as_mut().expect("thread").system =
            Some(crate::system_threads::SystemThread {
                kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                source: crate::system_threads::SOURCE_OWN_RECORD.to_owned(),
            });
        prepare_arrival(&state, Scope::Read, &channel, &mut arrived).await;
        assert_eq!(arrived.thread.expect("thread").system, None);
    }

    /// One message of the weekly thread, whose root is `100`.
    fn weekly(id: &str, content: &str, is_root: bool) -> Message {
        let mut message = crate::cache::fixtures::message(id, "agent", content, 1_790_812_800_000);
        message.channel_id = crate::model::ChannelId(WRITE_CHANNEL.to_owned());
        message.thread = Some(crate::threads::MessageThread {
            class: None,
            system: None,
            hue: None,
            display_name: None,
            summary: None,
            id: "weekly".to_owned(),
            root_message_id: Some(crate::model::MessageId("100".to_owned())),
            is_root,
            broadcast: false,
            reply_count: Some(2),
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
        message
    }

    fn trace_classed(mut message: Message) -> Message {
        message.thread.as_mut().expect("a thread").class = Some(crate::transcripts::ThreadClass {
            agent: "liaison".to_owned(),
            team: None,
            day: "2026-12-21".to_owned(),
            source: crate::transcripts::ClassSource::Metadata,
        });
        message
    }

    #[tokio::test]
    async fn a_behind_page_classes_a_trace_reply_from_a_root_only_the_hub_holds() {
        // `#3470`: the root was published a moment ago and its cache offer
        // is still queued, so the copy and the store know nothing. The
        // behind page never asked the hub, and the funnel dropped the
        // answer with everything healthy. Both shapes matter here, since a
        // thread detail may carry a bridge reply naming no root at all.
        let (state, _fake, _store) = testing::state_with_store();
        let channel = crate::model::ChannelId(WRITE_CHANNEL.to_owned());
        let title = crate::system_threads::glossary_definition_title("2026-12-21");
        state.live.publish(&channel, weekly("100", &title, true));

        let page = crate::threads::TimelinePage {
            messages: vec![trace_classed(weekly("102", "the definition answer", false))],
            ..crate::threads::TimelinePage::default()
        };
        publish_behind_page(
            &state,
            &channel,
            &crate::threads::TimelineRequest {
                view: crate::threads::TimelineView::Flat,
                ..crate::threads::TimelineRequest::default()
            },
            &page,
            &[],
            1_000,
            None,
        )
        .await;

        // A thread detail whose reply names no root, in a second channel
        // state of its own so the first answer's recording can't help it.
        let (detail_state, _fake, _store) = testing::state_with_store();
        detail_state
            .live
            .publish(&channel, weekly("100", &title, true));
        let mut rootless = trace_classed(weekly("103", "a bridge answer", false));
        rootless.thread.as_mut().expect("a thread").root_message_id = None;
        let page = crate::threads::TimelinePage {
            messages: vec![rootless],
            ..crate::threads::TimelinePage::default()
        };
        publish_behind_page(
            &detail_state,
            &channel,
            &crate::threads::TimelineRequest {
                view: crate::threads::TimelineView::Thread,
                thread_id: Some("weekly".to_owned()),
                ..crate::threads::TimelineRequest::default()
            },
            &page,
            &[],
            1_000,
            None,
        )
        .await;

        for (state, want) in [
            (&state, "the definition answer"),
            (&detail_state, "a bridge answer"),
        ] {
            let tail = state.live.subscribe(&channel, None).replay;
            let answer = tail
                .iter()
                .find(|live| live.message.content == want)
                .unwrap_or_else(|| panic!("{want} never reached the tail: {tail:?}"));
            let thread = answer.message.thread.as_ref().expect("a thread");
            assert!(
                thread.system.is_some() && thread.class.is_none(),
                "the hub's root didn't class {want}: {thread:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_behind_page_publishes_in_its_own_order_with_a_late_root_ahead_of_its_reply() {
        // `#3470`: a subscriber needs a root before its own replies, since
        // egress classes a frame from the roots the store, the copy or the
        // hub holds and the page counts a fresh reply on a root it holds.
        // It doesn't need every root in the page first, which is what an
        // earlier fold did — that put a newer plain message ahead of older
        // replies it had nothing to do with. Here the page itself carries
        // the weekly reply ahead of its root, the shape the exception
        // exists for, with plain messages on both sides of it.
        let (state, _fake, _store) = testing::state_with_store();
        let channel = crate::model::ChannelId(WRITE_CHANNEL.to_owned());
        let title = crate::system_threads::glossary_definition_title("2026-12-21");
        let plain = |id: &str, content: &str| {
            let mut message =
                crate::cache::fixtures::message(id, "someone", content, 1_790_812_800_000);
            message.channel_id = channel.clone();
            message
        };
        let page = crate::threads::TimelinePage {
            messages: vec![
                plain("101", "plain before"),
                trace_classed(weekly("102", "the definition answer", false)),
                plain("103", "plain after"),
                weekly("100", &title, true),
                weekly("104", "a second answer", false),
            ],
            ..crate::threads::TimelinePage::default()
        };
        publish_behind_page(
            &state,
            &channel,
            &crate::threads::TimelineRequest {
                view: crate::threads::TimelineView::Flat,
                ..crate::threads::TimelineRequest::default()
            },
            &page,
            &[],
            1_000,
            None,
        )
        .await;
        let tail = state.live.subscribe(&channel, None).replay;
        assert_eq!(
            tail.iter()
                .map(|live| live.message.content.as_str())
                .collect::<Vec<_>>(),
            [
                "plain before",
                title.as_str(),
                "the definition answer",
                "plain after",
                "a second answer"
            ],
            "the root didn't move to its reply alone: {tail:?}"
        );
        let answer = &tail[2].message;
        let thread = answer.thread.as_ref().expect("a thread");
        assert!(
            thread.system.is_some() && thread.class.is_none(),
            "the answer went out unmarked: {thread:?}"
        );

        // A bridge root can arrive threadless beside replies that name it,
        // and it takes the same place ahead of them.
        let (state, _fake, _store) = testing::state_with_store();
        let page = crate::threads::TimelinePage {
            messages: vec![
                weekly("102", "a bridge reply", false),
                plain("103", "plain after"),
                plain("100", "a bridge root"),
            ],
            ..crate::threads::TimelinePage::default()
        };
        publish_behind_page(
            &state,
            &channel,
            &crate::threads::TimelineRequest {
                view: crate::threads::TimelineView::Flat,
                ..crate::threads::TimelineRequest::default()
            },
            &page,
            &[],
            1_000,
            None,
        )
        .await;
        let tail = state.live.subscribe(&channel, None).replay;
        assert_eq!(
            tail.iter()
                .map(|live| live.message.content.as_str())
                .collect::<Vec<_>>(),
            ["a bridge root", "a bridge reply", "plain after"],
            "{tail:?}"
        );
    }

    #[tokio::test]
    async fn a_serve_correction_classes_from_a_root_only_the_hub_holds() {
        // `#3470`: corrections resolved the channel whole and never looked
        // at their own copies, so a root published a moment ago couldn't
        // class an edited answer and the funnel dropped the correction.
        // The root reaches the hub before the cache opens here, which is a
        // queued cache offer taken to its limit; the cache holds the edited
        // answer alone, with its stamp scrubbed on the way in.
        let dir = testing::TempDir::new("corrections-hub-root");
        let (state, _fake, _store) = testing::state_with_store();
        let channel = crate::model::ChannelId(WRITE_CHANNEL.to_owned());
        let title = crate::system_threads::glossary_definition_title("2026-12-21");
        state.live.publish(&channel, weekly("100", &title, true));
        let state = testing::with_message_cache(
            state,
            dir.path(),
            testing::ManualClock::at(1_790_900_000_000),
        )
        .await;
        let mut edited = trace_classed(weekly("102", "the answer, edited", false));
        edited.thread.as_mut().expect("a thread").system =
            Some(crate::system_threads::SystemThread {
                kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                source: crate::system_threads::SOURCE_TITLE.to_owned(),
            });
        state.live.publish_reply(&channel, edited);

        publish_serve_corrections(&state, &channel, vec![weekly("102", "the answer", false)]).await;
        let tail = state.live.subscribe(&channel, None).replay;
        let correction = tail
            .iter()
            .find(|live| live.kind == crate::live::LiveKind::Update)
            .unwrap_or_else(|| panic!("no correction reached the tail: {tail:?}"));
        assert_eq!(correction.message.content, "the answer, edited");
        let thread = correction.message.thread.as_ref().expect("a thread");
        assert!(
            thread.system.is_some() && thread.class.is_none(),
            "the hub's root didn't class the correction: {thread:?}"
        );
    }

    #[tokio::test]
    async fn an_empty_query_is_refused_before_anything_is_fetched() {
        let (state, _fake) = testing::state();
        let error = resolve(&state, Scope::Read, READ_CHANNEL, "   ", None, None, false)
            .await
            .expect_err("a blank query has nothing to resolve");
        assert!(matches!(error, OpError::EmptyQuery), "{error:?}");
    }

    #[tokio::test]
    async fn an_unknown_message_id_is_a_miss_not_a_substitute() {
        let (state, fake) = testing::state();
        let channel = crate::model::ChannelId(READ_CHANNEL.to_owned());
        fake.seed(&channel, "agent", "first");
        fake.seed(&channel, "agent", "second");
        let error = message_by_id(&state, Scope::Read, READ_CHANNEL, "404040404040", None)
            .await
            .expect_err("an id outside the window must miss");
        assert!(matches!(error, OpError::UnknownMessage), "{error:?}");
    }

    #[tokio::test]
    async fn a_short_fetch_is_the_whole_channel_and_a_full_one_is_not() {
        // The fixture's default_fetch_limit is 20 (see `testing::config_toml`).
        let (state, fake) = testing::state();
        let channel = crate::model::ChannelId(READ_CHANNEL.to_owned());
        for i in 0..5 {
            fake.seed(&channel, "agent", &format!("line {i}"));
        }
        let window = messages(&state, Scope::Read, READ_CHANNEL, None)
            .await
            .expect("reads");
        assert!(
            window.is_whole_channel(),
            "a fetch that came back short is Discord saying there is nothing older"
        );

        for i in 0..40 {
            fake.seed(&channel, "agent", &format!("more {i}"));
        }
        let window = messages(&state, Scope::Read, READ_CHANNEL, None)
            .await
            .expect("reads");
        assert_eq!(window.messages.len(), 20);
        assert!(
            !window.is_whole_channel(),
            "a window that filled says nothing about how much more there is"
        );
    }

    #[tokio::test]
    async fn a_configured_limit_above_discords_ceiling_does_not_fake_a_whole_channel() {
        // The clamp trap. Nothing in configuration validation stops `max_fetch_limit = 200`, but
        // Discord tops out at 100 — so a 100-message answer to a "200" request is a FULL window,
        // not a small channel, and comparing against 200 would report the wrong thing.
        let toml = testing::config_toml()
            .replace("default_fetch_limit = 20", "default_fetch_limit = 200")
            .replace("max_fetch_limit = 50", "max_fetch_limit = 200");
        let (state, fake, _elevenlabs) = testing::state_from_toml(&toml);
        let channel = crate::model::ChannelId(READ_CHANNEL.to_owned());
        for i in 0..120 {
            fake.seed(&channel, "agent", &format!("line {i}"));
        }
        let window = messages(&state, Scope::Read, READ_CHANNEL, None)
            .await
            .expect("reads");
        assert_eq!(
            window.limit,
            crate::discord::http::DISCORD_MAX_LIMIT,
            "the window must record the size Discord was actually asked for"
        );
        assert_eq!(window.messages.len(), 100);
        assert!(
            !window.is_whole_channel(),
            "a full 100-message window must never be reported as the whole channel"
        );
    }

    #[tokio::test]
    async fn a_page_knows_whether_more_remain_without_a_second_round_trip() {
        let (state, fake) = testing::state();
        let channel = crate::model::ChannelId(READ_CHANNEL.to_owned());
        for i in 0..25 {
            fake.seed(&channel, "agent", &format!("m{i}"));
        }
        let before = fake.fetch_count();
        let step = page(
            &state,
            Scope::Read,
            READ_CHANNEL,
            PageRequest {
                limit: Some(10),
                ..PageRequest::default()
            },
        )
        .await
        .expect("reads");
        assert_eq!(
            step.returned(),
            10,
            "the extra probe message must be dropped"
        );
        assert!(step.has_more);
        assert_eq!(
            step.next_before.as_ref().map(MessageId::as_str),
            Some(step.messages[0].id.as_str()),
            "the cursor to step back from is the OLDEST message this page returned"
        );
        assert_eq!(
            fake.fetch_count() - before,
            1,
            "over-fetching by one is the point: answering \"is there more\" must not cost a \
             second request"
        );
        assert_eq!(
            step.messages.last().expect("non-empty").content,
            "m24",
            "an uncursored page starts at the newest message"
        );
    }

    #[tokio::test]
    async fn the_last_page_says_there_is_nothing_beyond_it() {
        let (state, fake) = testing::state();
        let channel = crate::model::ChannelId(READ_CHANNEL.to_owned());
        for i in 0..4 {
            fake.seed(&channel, "agent", &format!("m{i}"));
        }
        let step = page(
            &state,
            Scope::Read,
            READ_CHANNEL,
            PageRequest {
                limit: Some(10),
                ..PageRequest::default()
            },
        )
        .await
        .expect("reads");
        assert_eq!(step.returned(), 4);
        assert!(
            !step.has_more,
            "a control: an implementation that always claimed more would pass the other test"
        );
        assert!(step.next_before.is_none());
    }

    #[tokio::test]
    async fn stepping_twice_covers_a_disjoint_span_with_nothing_skipped_at_the_boundary() {
        let (state, fake) = testing::state();
        let channel = crate::model::ChannelId(READ_CHANNEL.to_owned());
        for i in 0..25 {
            fake.seed(&channel, "agent", &format!("m{i}"));
        }
        let first = page(
            &state,
            Scope::Read,
            READ_CHANNEL,
            PageRequest {
                limit: Some(10),
                ..PageRequest::default()
            },
        )
        .await
        .expect("reads");
        let cursor = first.next_before.clone().expect("more remain");
        let second = page(
            &state,
            Scope::Read,
            READ_CHANNEL,
            PageRequest {
                limit: Some(10),
                before: Some(cursor.as_str()),
                ..PageRequest::default()
            },
        )
        .await
        .expect("reads");

        let ids = |p: &Page| p.messages.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        let (a, b) = (ids(&first), ids(&second));
        assert!(
            a.iter().all(|id| !b.contains(id)),
            "the two steps overlap: {a:?} / {b:?}"
        );
        let mut union: Vec<_> = b.iter().chain(a.iter()).cloned().collect();
        assert_eq!(union.len(), 20);
        let expected: Vec<_> = (5..25).map(|i| format!("m{i}")).collect();
        let got: Vec<_> = second
            .messages
            .iter()
            .chain(first.messages.iter())
            .map(|m| m.content.clone())
            .collect();
        assert_eq!(
            got, expected,
            "the two steps together must be exactly the newest twenty, in order, with nothing \
             skipped or repeated at the boundary"
        );
        union.dedup();
        assert_eq!(union.len(), 20);
    }

    #[tokio::test]
    async fn a_time_range_is_exact_at_both_edges() {
        let (state, fake) = testing::state();
        let channel = crate::model::ChannelId(READ_CHANNEL.to_owned());
        let base = 1_787_000_000_000_i64;
        for (offset, label) in [
            (-1_000, "before the window"),
            (0, "exactly at the start"),
            (5_000, "inside"),
            (10_000, "exactly at the end"),
            (15_000, "after the window"),
        ] {
            fake.seed_at(&channel, "agent", label, base + offset);
        }
        let since = crate::clock::iso_from_ms(base);
        let until = crate::clock::iso_from_ms(base + 10_000);
        let step = page(
            &state,
            Scope::Read,
            READ_CHANNEL,
            PageRequest {
                limit: Some(10),
                since: Some(&since),
                until: Some(&until),
                ..PageRequest::default()
            },
        )
        .await
        .expect("reads");
        assert_eq!(
            step.messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>(),
            vec!["exactly at the start", "inside"],
            "the start edge is INCLUSIVE and the end edge is EXCLUSIVE, both exactly"
        );
        assert!(!step.has_more);
    }

    #[tokio::test]
    async fn a_range_walk_hands_back_where_to_resume() {
        let (state, fake) = testing::state();
        let channel = crate::model::ChannelId(READ_CHANNEL.to_owned());
        let base = 1_787_000_000_000_i64;
        for i in 0..6 {
            fake.seed_at(&channel, "agent", &format!("m{i}"), base + i * 1_000);
        }
        let since = crate::clock::iso_from_ms(base);
        let first = page(
            &state,
            Scope::Read,
            READ_CHANNEL,
            PageRequest {
                limit: Some(2),
                since: Some(&since),
                ..PageRequest::default()
            },
        )
        .await
        .expect("reads");
        assert_eq!(
            first
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>(),
            vec!["m0", "m1"],
            "a range walks FORWARD from its start, oldest first"
        );
        assert!(first.has_more);
        let resume = first.next_since.clone().expect("a place to resume");
        let second = page(
            &state,
            Scope::Read,
            READ_CHANNEL,
            PageRequest {
                limit: Some(2),
                since: Some(&resume),
                ..PageRequest::default()
            },
        )
        .await
        .expect("reads");
        assert_eq!(
            second
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>(),
            vec!["m2", "m3"],
            "resuming must continue rather than repeat the last message of the previous step"
        );
    }

    #[tokio::test]
    async fn a_page_refuses_arguments_it_cannot_honour_instead_of_picking_one() {
        let (state, _fake) = testing::state();
        let cases: [(PageRequest<'_>, &str); 6] = [
            (
                PageRequest {
                    before: Some("not-a-snowflake"),
                    ..PageRequest::default()
                },
                "invalid_cursor",
            ),
            (
                PageRequest {
                    since: Some("yesterday afternoon"),
                    ..PageRequest::default()
                },
                "invalid_range",
            ),
            // A resume point no step could have handed back: a message created in another
            // millisecond, or no message at all.
            (
                PageRequest {
                    since: Some("2026-08-19T00:00:00Z~1000000000000000001"),
                    ..PageRequest::default()
                },
                "invalid_range",
            ),
            (
                PageRequest {
                    since: Some("2026-08-19T00:00:00Z~not-a-snowflake"),
                    ..PageRequest::default()
                },
                "invalid_range",
            ),
            (
                PageRequest {
                    before: Some("1000000000000000001"),
                    since: Some("2026-08-19T00:00:00Z"),
                    ..PageRequest::default()
                },
                "invalid_range",
            ),
            (
                PageRequest {
                    since: Some("2026-08-19T10:00:00Z"),
                    until: Some("2026-08-19T09:00:00Z"),
                    ..PageRequest::default()
                },
                "invalid_range",
            ),
        ];
        for (request, code) in cases {
            let error = page(&state, Scope::Read, READ_CHANNEL, request)
                .await
                .expect_err("must refuse");
            assert_eq!(error.code(), code, "{request:?} -> {error}");
        }
    }

    #[tokio::test]
    async fn the_count_is_not_the_page_size() {
        // The reported bug, reproduced. The fixture's max_fetch_limit is 50 and Discord's own
        // page ceiling is 100; a channel of 150 must answer 150, never either of those.
        let (state, fake) = testing::state();
        let channel = crate::model::ChannelId(READ_CHANNEL.to_owned());
        for i in 0..150 {
            fake.seed(&channel, "agent", &format!("m{i}"));
        }
        let tally = count(&state, Scope::Read, READ_CHANNEL, None, None, false)
            .await
            .expect("counts");
        assert_eq!(tally.counted, 150);
        assert!(
            !tally.at_least,
            "the walk reached the end, so this is a total and must not be hedged"
        );
        assert_ne!(tally.counted, 50);
        assert_ne!(tally.counted, 100);
    }

    #[tokio::test]
    async fn a_count_stopped_by_the_ceiling_says_it_is_a_lower_bound() {
        let (state, fake) = testing::state();
        let channel = crate::model::ChannelId(READ_CHANNEL.to_owned());
        for i in 0..350 {
            fake.seed(&channel, "agent", &format!("m{i}"));
        }
        let tally = count(&state, Scope::Read, READ_CHANNEL, None, Some(120), false)
            .await
            .expect("counts");
        assert!(
            tally.at_least,
            "a walk the cap stopped must not be reported as a total"
        );
        assert!(tally.counted >= 120, "{}", tally.counted);
        assert_eq!(tally.cap, 120);
        assert!(tally.oldest_seen.is_some() && tally.newest_seen.is_some());
    }

    #[tokio::test]
    async fn a_count_since_an_instant_counts_only_what_falls_after_it() {
        let (state, fake) = testing::state();
        let channel = crate::model::ChannelId(READ_CHANNEL.to_owned());
        let base = 1_787_000_000_000_i64;
        for i in 0..10 {
            fake.seed_at(&channel, "agent", &format!("m{i}"), base + i * 1_000);
        }
        let since = crate::clock::iso_from_ms(base + 6_000);
        let tally = count(&state, Scope::Read, READ_CHANNEL, Some(&since), None, false)
            .await
            .expect("counts");
        assert_eq!(
            tally.counted, 4,
            "m6 through m9, with the boundary itself counted as inside"
        );
        assert!(!tally.at_least);
    }

    // --- `#39 channel-alias` -------------------------------------------------------------------

    #[tokio::test]
    async fn the_operators_name_reaches_every_channel_this_server_hands_back() {
        // The overlay, on both of the two paths a channel leaves this module by: the LISTING, and
        // the per-channel gate every read goes through. A fix applied to only one of the two is
        // how the picker and the digest header end up disagreeing about what the channel is
        // called.
        let (state, fake, store) = testing::state_with_store();
        store
            .set_channel_alias(
                &crate::model::ChannelId(READ_CHANNEL.to_owned()),
                "the build channel",
            )
            .await
            .expect("the operator names it");

        let listed = channels(&state).await;
        let renamed = listed
            .iter()
            .find(|c| c.id.as_str() == READ_CHANNEL)
            .expect("the read channel is configured");
        assert_eq!(renamed.alias.as_deref(), Some("the build channel"));
        assert_eq!(
            renamed.label, "build noise",
            "the configured label survives"
        );
        assert_eq!(renamed.display_name(), "the build channel");

        let untouched = listed
            .iter()
            .find(|c| c.id.as_str() == WRITE_CHANNEL)
            .expect("the write channel is configured");
        assert_eq!(untouched.alias, None, "one alias must not rename the rest");
        assert_eq!(untouched.display_name(), "lead team");

        fake.seed(
            &crate::model::ChannelId(READ_CHANNEL.to_owned()),
            "agent",
            "the arm64 job failed",
        );
        let window = messages(&state, Scope::Read, READ_CHANNEL, None)
            .await
            .expect("reads");
        assert_eq!(
            window.channel.display_name(),
            "the build channel",
            "a read must come back wearing the name the operator gave it"
        );
    }

    #[tokio::test]
    async fn a_channel_is_found_by_id_label_or_alias_but_never_outside_the_allowlist() {
        let (state, _fake, _store) = testing::state_with_store();
        let read = Some(crate::model::ChannelId(READ_CHANNEL.to_owned()));
        assert_eq!(channel_named(&state, READ_CHANNEL).await, read);
        assert_eq!(channel_named(&state, "build noise").await, read);
        assert_eq!(channel_named(&state, "  Build NOISE ").await, read);
        assert_eq!(channel_named(&state, "the build channel").await, None);
        set_channel_alias(&state, READ_CHANNEL, "The Build Channel")
            .await
            .expect("set");
        assert_eq!(channel_named(&state, "the build channel").await, read);
        assert_eq!(
            channel_named(&state, "build noise").await,
            read,
            "the configured label still names the channel once it has an alias"
        );
        for stranger in ["9999999999", "", "   ", "build", "noise"] {
            assert_eq!(channel_named(&state, stranger).await, None, "{stranger:?}");
        }
    }

    #[tokio::test]
    async fn a_channel_is_found_with_or_without_its_hash() {
        // `#371 channel-search-hash`: a model hearing `#team-builds` may say `team-builds`, and
        // one reading `build noise` may write `#build noise`.
        let (state, _fake, _store) = testing::state_with_store();
        let read = Some(crate::model::ChannelId(READ_CHANNEL.to_owned()));
        assert_eq!(channel_named(&state, "#Build Noise").await, read);
        set_channel_alias(&state, READ_CHANNEL, "#team-builds")
            .await
            .expect("set");
        for said in ["team-builds", "#team-builds", " # TEAM-BUILDS "] {
            assert_eq!(channel_named(&state, said).await, read, "{said:?}");
        }
        for stranger in ["#", "# ", "#team"] {
            assert_eq!(channel_named(&state, stranger).await, None, "{stranger:?}");
        }
    }

    #[tokio::test]
    async fn a_name_two_channels_answer_to_names_neither() {
        let (state, _fake, _store) = testing::state_with_store();
        set_channel_alias(&state, WRITE_CHANNEL, "Build Noise")
            .await
            .expect("set");
        assert_eq!(channel_named(&state, "build noise").await, None);
        assert_eq!(
            channel_named(&state, WRITE_CHANNEL).await,
            Some(crate::model::ChannelId(WRITE_CHANNEL.to_owned())),
            "an exact id is never ambiguous"
        );
    }

    #[tokio::test]
    async fn clearing_the_alias_puts_the_configured_label_back_everywhere() {
        let (state, _fake, store) = testing::state_with_store();
        let channel = crate::model::ChannelId(READ_CHANNEL.to_owned());
        set_channel_alias(&state, READ_CHANNEL, "the build channel")
            .await
            .expect("set");
        let cleared = clear_channel_alias(&state, READ_CHANNEL)
            .await
            .expect("clear");
        assert_eq!(cleared.alias, None);
        assert_eq!(cleared.display_name(), "build noise");
        assert!(
            store.channel_aliases().await.expect("read").is_empty(),
            "clearing must remove the row, not merely stop showing it"
        );
        assert_eq!(
            channels(&state)
                .await
                .iter()
                .find(|c| c.id == channel)
                .expect("configured")
                .display_name(),
            "build noise"
        );
    }

    #[tokio::test]
    async fn setting_an_alias_is_confined_to_the_allowlist_and_writes_nothing_when_refused() {
        // Otherwise an unconfigured snowflake grows this table one row at a time, and each row
        // names a channel this server will never show.
        let (state, _fake, store) = testing::state_with_store();
        let error = set_channel_alias(&state, "9999999999", "somewhere else")
            .await
            .expect_err("an unconfigured channel must not be nameable");
        assert!(matches!(error, OpError::UnknownChannel), "{error:?}");
        assert!(
            store.channel_aliases().await.expect("read").is_empty(),
            "a refused rename must not have written anything"
        );
        let error = clear_channel_alias(&state, "9999999999")
            .await
            .expect_err("nor clearable");
        assert!(matches!(error, OpError::UnknownChannel), "{error:?}");
    }

    #[tokio::test]
    async fn a_blank_alias_is_refused_rather_than_silently_clearing_the_name() {
        let (state, _fake, store) = testing::state_with_store();
        set_channel_alias(&state, READ_CHANNEL, "the build channel")
            .await
            .expect("set");
        let error = set_channel_alias(&state, READ_CHANNEL, "   ")
            .await
            .expect_err("a blank name must be refused");
        assert_eq!(error.code(), "bad_id", "{error}");
        assert_eq!(
            store
                .channel_aliases()
                .await
                .expect("read")
                .first()
                .map(|a| a.alias.clone()),
            Some("the build channel".to_owned()),
            "a refused rename must leave the name that was already there"
        );
    }

    #[tokio::test]
    async fn a_channel_with_no_alias_cannot_be_cleared_and_is_told_so() {
        let (state, _fake, _store) = testing::state_with_store();
        let error = clear_channel_alias(&state, READ_CHANNEL)
            .await
            .expect_err("there was nothing to clear");
        assert_eq!(error.code(), "not_found", "{error}");
    }

    #[tokio::test]
    async fn with_no_store_configured_a_channel_still_reads_under_its_configured_label() {
        // The ordinary deployment that never set `storage.path`. An alias is a DECORATION: a
        // store that refuses every call must cost the operator his aliases and nothing else —
        // certainly not the ability to read a channel at all.
        let (state, fake) =
            testing::state_with(std::sync::Arc::new(crate::store::disabled::DisabledStore));
        fake.seed(
            &crate::model::ChannelId(READ_CHANNEL.to_owned()),
            "agent",
            "the arm64 job failed",
        );
        let listed = channels(&state).await;
        assert_eq!(listed.len(), 2, "the configured channels are still listed");
        assert!(listed.iter().all(|c| c.alias.is_none()));
        let window = messages(&state, Scope::Read, READ_CHANNEL, None)
            .await
            .expect("a channel must stay readable with no store at all");
        assert_eq!(window.channel.display_name(), "build noise");
    }

    #[tokio::test]
    async fn a_store_that_fails_degrades_to_the_configured_label_instead_of_failing_the_read() {
        let (state, _fake, store) = testing::state_with_store();
        set_channel_alias(&state, READ_CHANNEL, "the build channel")
            .await
            .expect("set");
        let named = |list: &[ChannelInfo]| {
            list.iter()
                .find(|c| c.id.as_str() == READ_CHANNEL)
                .expect("configured")
                .display_name()
                .to_owned()
        };
        // The control, so the degraded answer below is not the only answer this can give.
        assert_eq!(named(&channels(&state).await), "the build channel");

        store.fail_next("the disk is full");
        assert_eq!(
            named(&channels(&state).await),
            "build noise",
            "a backend failure must degrade to the configured label, not take the listing down"
        );
    }

    #[test]
    fn every_refusal_has_a_stable_code() {
        assert_eq!(OpError::UnknownChannel.code(), "unknown_channel");
        assert_eq!(OpError::UnknownMessage.code(), "unknown_message");
        assert_eq!(OpError::EmptyQuery.code(), "empty_query");
        assert_eq!(OpError::ChannelNotWritable.code(), "channel_not_writable");
        assert_eq!(OpError::InvalidCursor.code(), "invalid_cursor");
        assert_eq!(OpError::InvalidRange.code(), "invalid_range");
        assert_eq!(OpError::CursorMismatch.code(), "cursor_mismatch");
        assert_eq!(
            OpError::Chat(ChatError::CursorExpired("gone".to_owned()).with_provider("Bridge"))
                .code(),
            "cursor_expired"
        );
        assert_eq!(
            OpError::Chat(ChatError::Refused("too long".to_owned())).code(),
            "refused"
        );
        assert_eq!(
            OpError::Chat(ChatError::Transport("down".to_owned())).code(),
            "chat_error"
        );
        assert_eq!(
            OpError::Chat(
                ChatError::Refused("unsupported".to_owned()).with_provider("Google Chat")
            )
            .code(),
            "refused"
        );
        assert_eq!(
            OpError::Chat(ChatError::Transport("down".to_owned()).with_provider("Google Chat"))
                .code(),
            "chat_error"
        );
    }

    /// `#195 send-resilience`. What a 207's `resumable` stands for, over messages of every shape
    /// and every part one could fail at: sending the unsent text again asks for the part that
    /// failed under its own words and key, and keys nothing as a part already posted, which a
    /// provider honouring keys would silently drop.
    /// `#445 gchat-mention-defuse`. Every part goes defused, even one a cut through an unbroken
    /// run left starting with an `@word` whose `@` followed a letter in the whole text; the words
    /// are the text's own; and a remainder cut again is the parts it was cut into.
    #[test]
    fn a_defused_post_is_defused_in_every_part_wherever_it_is_cut() {
        use crate::mention_defuse::{first_notifying, WORD_JOINER};
        let limit = crate::chat::PostLimit::chars(500);
        let mut cut_before_at = false;
        for run in 480..520 {
            let text = format!("{}@word and @more <users/1>", "a".repeat(run));
            let (defused, parts) = cut_post(&text, &limit, true);
            assert!(parts.len() > 1, "{run}: the fixture did not split");
            for part in &parts {
                assert_eq!(first_notifying(part), None, "{run}: {part:?}");
            }
            cut_before_at |= parts[1].starts_with('@');
            assert_eq!(parts.concat().replace(WORD_JOINER, ""), text, "{run}");
            assert_eq!(
                cut_post(&defused, &limit, true).1,
                parts,
                "{run}: cut again differently"
            );
            let (unsent, _) = unsent_remainder(&defused, &parts, 0, false, &limit, true);
            assert_eq!(cut_post(&unsent, &limit, true).1, parts, "{run}");
        }
        assert!(cut_before_at, "no run was cut just before its @");
        // Not asked to defuse, the text is cut as written.
        let (kept, parts) = cut_post("@word", &limit, false);
        assert_eq!((kept.as_ref(), parts), ("@word", vec!["@word".to_owned()]));
    }

    #[test]
    fn a_resumable_remainder_asks_for_the_failed_part_as_the_same_request() {
        use crate::chat::{PostEscaping, PostLimit};
        use crate::discord::split::split_within;

        let prose = |n: usize| -> String {
            (0..n)
                .map(|i| format!("sentence {i} of the answer."))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let code = |lines: usize| format!("```rust\n{}```", "let answer = 42;\n".repeat(lines));
        let block = "a line of the same log output\n".repeat(66);
        let texts = [
            ("prose", prose(700)),
            (
                "fence then prose",
                format!("```sh\nls -l\n```\n\n{}", prose(500)),
            ),
            (
                "prose then fence",
                format!("{}\n\n{}", prose(300), code(200)),
            ),
            ("one long fence", code(600)),
            (
                "fence between prose",
                format!("{}\n\n{}\n\n{}", prose(150), code(150), prose(150)),
            ),
            ("repeated parts", format!("{block}\n{block}\n{block}")),
        ];
        // Discord's limit, and — `#263 post-split-per-provider` — the other shapes a provider's
        // limit takes: bytes, and characters counted after escaping.
        let discord = PostLimit::chars(crate::discord::http::DISCORD_MAX_CONTENT_LEN);
        let limits = [
            discord,
            PostLimit::bytes(3_000),
            PostLimit::chars(2_500).escaped(PostEscaping::HtmlEntities),
        ];
        let mut refused = Vec::new();
        for (limit, (name, text)) in limits
            .iter()
            .flat_map(|limit| texts.iter().map(move |text| (limit, text)))
        {
            let parts = split_within(text, limit);
            assert!(parts.len() > 2, "{name}: the fixture did not split");
            let keys = part_keys("outgoing-key", &parts);
            for index in 0..parts.len() {
                let (unsent, resumable) =
                    unsent_remainder(text, &parts, index, false, limit, false);
                if index == 0 {
                    assert_eq!(
                        &unsent, text,
                        "{name}: nothing posted, yet the text changed"
                    );
                    assert!(resumable, "{name}: the same request was called unsafe");
                }
                if !resumable {
                    if *limit == discord {
                        refused.push((*name, index));
                    }
                    continue;
                }
                let retry = split_within(&unsent, limit);
                let again = part_keys("outgoing-key", &retry);
                assert_eq!(
                    retry[0], parts[index],
                    "{name}: retrying from part {index} cuts the failed part differently"
                );
                assert_eq!(
                    again[0], keys[index],
                    "{name}: retrying from part {index} asks for the failed part under another key"
                );
                assert!(
                    !again.iter().any(|key| keys[..index].contains(key)),
                    "{name}: retrying from part {index} would collapse into a posted part"
                );
            }
        }
        // The cases the reviewer of `#194` found: prose behind a fence that already posted is
        // resumed; a part opened and closed inside a split fence, and a part repeated among those
        // posted, are not.
        assert!(
            !refused
                .iter()
                .any(|(name, _)| *name == "prose" || *name == "fence then prose"),
            "a remainder that splits the same way was left to the reader: {refused:?}"
        );
        assert!(refused.contains(&("one long fence", 1)), "{refused:?}");
        assert!(refused.contains(&("repeated parts", 1)), "{refused:?}");
        // A reply's remainder would go again with the reply target on its first part.
        let text = prose(700);
        let parts = split_within(&text, &discord);
        assert!(!unsent_remainder(&text, &parts, 1, true, &discord, false).1);
        assert!(unsent_remainder(&text, &parts, 0, true, &discord, false).1);
    }

    // --- `#190 voice-agent-tools` ----------------------------------------------------------------

    /// A fixed clock for the activity tests: 2026-10-07T07:52:00Z, the morning of the report.
    const NOW: i64 = 1_791_359_520_000;
    const MINUTE: i64 = 60_000;

    fn at(fake: &crate::discord::fake::FakeDiscord, channel: &str, text: &str, ago_ms: i64) {
        fake.seed_at(
            &crate::model::ChannelId(channel.to_owned()),
            "agent",
            text,
            NOW - ago_ms,
        );
    }

    fn request(hours: Option<u64>) -> ActivityRequest<'static> {
        ActivityRequest {
            hours,
            per_channel_limit: None,
            now_ms: NOW,
            unread_only: false,
            include_system: false,
            channels: &[],
            channel: None,
        }
    }

    fn part<'a>(activity: &'a Activity, channel: &str) -> &'a WindowActivity {
        activity
            .channels
            .iter()
            .find(|c| c.channel.id.as_str() == channel)
            .unwrap_or_else(|| panic!("{channel} was not read"))
            .read
            .as_ref()
            .unwrap_or_else(|e| panic!("{channel} failed: {e}"))
    }

    fn summaries(read: &WindowActivity) -> Vec<&str> {
        read.entries.iter().map(|e| e.summary.as_str()).collect()
    }

    #[tokio::test]
    async fn activity_reads_every_channel_once_and_names_the_newest_message() {
        let (state, fake) = testing::state();
        at(&fake, READ_CHANNEL, "yesterday's news", 30 * HOUR_MS);
        at(&fake, READ_CHANNEL, "three hours ago", 3 * HOUR_MS);
        at(&fake, WRITE_CHANNEL, "an hour ago", HOUR_MS);
        at(&fake, WRITE_CHANNEL, "twenty minutes ago", 20 * MINUTE);
        let before = fake.fetch_count();

        let activity = activity(&state, Scope::Read, request(None))
            .await
            .expect("reads");

        assert_eq!(
            fake.fetch_count() - before,
            2,
            "one fetch per channel, and no list or clock round before them"
        );
        assert_eq!(activity.hours, DEFAULT_ACTIVITY_HOURS);
        assert_eq!(activity.since_ms, NOW - 24 * HOUR_MS);
        let read = part(&activity, READ_CHANNEL);
        assert_eq!(summaries(read), ["three hours ago"]);
        assert_eq!(read.counted, 1);
        assert!(read.complete, "the read reached past the window's start");
        let write = part(&activity, WRITE_CHANNEL);
        assert_eq!(
            summaries(write),
            ["an hour ago", "twenty minutes ago"],
            "oldest first, newest last, like every digest"
        );
        let (channel, newest) = activity.newest().expect("there is a newest message");
        assert_eq!(channel.id.as_str(), WRITE_CHANNEL);
        assert_eq!(newest.entry.summary, "twenty minutes ago");
        assert_eq!(newest.at_ms, NOW - 20 * MINUTE);
        assert!(activity.covers(newest.at_ms));
    }

    #[tokio::test]
    async fn the_window_leaves_older_messages_out_and_a_quiet_day_still_names_the_newest() {
        let (state, fake) = testing::state();
        at(&fake, READ_CHANNEL, "two days ago", 50 * HOUR_MS);

        let day = activity(&state, Scope::Read, request(None))
            .await
            .expect("reads");
        let read = part(&day, READ_CHANNEL);
        assert_eq!(read.counted, 0);
        assert!(read.entries.is_empty(), "{:?}", summaries(read));
        assert!(read.complete);
        assert!(
            !read.reached_in_window,
            "a message older than the window isn't a message inside it"
        );
        let empty = part(&day, WRITE_CHANNEL);
        assert_eq!((empty.counted, empty.noise), (0, 0));
        assert!(!empty.reached_in_window);
        assert!(empty.newest.is_none());
        let (channel, newest) = day.newest().expect("the old message is still the newest");
        assert_eq!(channel.id.as_str(), READ_CHANNEL);
        assert!(
            !day.covers(newest.at_ms),
            "it is outside the window, and must be reported as older"
        );

        let three_days = activity(&state, Scope::Read, request(Some(72)))
            .await
            .expect("reads");
        assert_eq!(summaries(part(&three_days, READ_CHANNEL)), ["two days ago"]);
    }

    #[tokio::test]
    async fn activity_leaves_placeholders_out_and_says_how_many() {
        let (state, fake) = testing::state();
        at(&fake, READ_CHANNEL, "the real answer", 2 * HOUR_MS);
        at(&fake, READ_CHANNEL, "Working…", HOUR_MS);

        let activity = activity(&state, Scope::Read, request(None))
            .await
            .expect("reads");
        let read = part(&activity, READ_CHANNEL);
        assert_eq!(summaries(read), ["the real answer"]);
        assert_eq!((read.counted, read.noise), (1, 1));
        let (_, newest) = activity.newest().expect("newest");
        assert_eq!(
            newest.entry.summary, "the real answer",
            "a placeholder is never the newest message worth naming"
        );
    }

    #[tokio::test]
    async fn unread_activity_names_only_a_newest_line_it_actually_shows() {
        // `#3468`: the newest rows are a bridge warning and a Done
        // message, in that order. The unread filter leaves both out, so
        // the head has to name the unread work below them rather than
        // promise a line under the channel that isn't there. Unfiltered,
        // the warning really is the newest thing said, which is what
        // keeps this from passing because warnings never count.
        let (state, fake, store) = testing::state_with_store();
        let channel = crate::model::ChannelId(READ_CHANNEL.to_owned());
        at(&fake, READ_CHANNEL, "unread work", 3 * HOUR_MS);
        let done = fake.seed_at(&channel, "agent", "already done", NOW - 2 * HOUR_MS);
        fake.seed_at(
            &channel,
            "bridge-bot",
            "[agentctl chat bridge] WARNING: _could not open a thread here (missing \
             permission); posted in the channel_",
            NOW - HOUR_MS,
        );
        store.dismiss(&channel, &[done]).await.expect("dismiss");

        let unread = activity(
            &state,
            Scope::Read,
            ActivityRequest {
                unread_only: true,
                ..request(None)
            },
        )
        .await
        .expect("reads");
        let read = part(&unread, READ_CHANNEL);
        assert_eq!(summaries(read), ["unread work"]);
        assert_eq!(
            read.newest
                .as_ref()
                .map(|newest| newest.entry.summary.as_str()),
            Some("unread work"),
            "the newest unread line is one the channel shows"
        );

        let all = activity(&state, Scope::Read, request(None))
            .await
            .expect("reads");
        let read = part(&all, READ_CHANNEL);
        assert_eq!(read.counted, 3);
        assert!(
            read.newest
                .as_ref()
                .is_some_and(|newest| newest.entry.summary.contains("WARNING")),
            "unfiltered, the warning is the newest thing said: {:?}",
            summaries(read)
        );
    }

    #[tokio::test]
    async fn activity_says_at_least_when_its_read_stops_inside_the_window() {
        let (state, fake) = testing::state();
        // Thirty messages inside the window, against a default fetch of twenty.
        for i in 0..30 {
            at(&fake, READ_CHANNEL, &format!("m{i}"), (60 - i) * MINUTE);
        }
        let activity = activity(&state, Scope::Read, request(None))
            .await
            .expect("reads");
        let read = part(&activity, READ_CHANNEL);
        assert!(
            !read.complete,
            "the fetch never reached the start of the window, so its count is a lower bound"
        );
        assert_eq!(read.counted, 20);
        assert_eq!(
            summaries(read),
            ["m20", "m21", "m22", "m23", "m24", "m25", "m26", "m27", "m28", "m29"],
            "the newest ten, oldest first"
        );
    }

    #[tokio::test]
    async fn activity_clamps_its_window_and_line_count_and_records_what_was_asked() {
        let (state, fake) = testing::state();
        for i in 0..40 {
            at(&fake, READ_CHANNEL, &format!("m{i}"), (i + 1) * MINUTE);
        }
        for (asked, hours, recorded) in [
            (Some(0), 1, Some(0)),
            (Some(1_000), MAX_WINDOW_HOURS, Some(1_000)),
            (Some(24), 24, None),
            (None, DEFAULT_ACTIVITY_HOURS, None),
        ] {
            let read = activity(&state, Scope::Read, request(asked))
                .await
                .expect("reads");
            assert_eq!(
                (read.hours, read.asked_hours),
                (hours, recorded),
                "{asked:?}"
            );
        }
        for (asked, lines) in [
            (Some(0), 1),
            (Some(500), MAX_ACTIVITY_LINES),
            (None, DEFAULT_ACTIVITY_LINES),
        ] {
            let read = activity(
                &state,
                Scope::Read,
                ActivityRequest {
                    per_channel_limit: asked,
                    ..request(None)
                },
            )
            .await
            .expect("reads");
            assert_eq!(read.per_channel_limit, lines, "{asked:?}");
            assert_eq!(
                part(&read, READ_CHANNEL).entries.len(),
                usize::from(lines).min(40),
                "{asked:?}"
            );
        }
    }

    #[tokio::test]
    async fn one_channel_failing_leaves_the_others_answered_and_all_failing_is_an_error() {
        let toml = testing::config_toml().replace(
            "[elevenlabs]",
            "[[channels]]\nid = \"3333333333\"\nlabel = \"gone\"\nwritable = false\n\n[elevenlabs]",
        );
        let (state, fake, _elevenlabs) = testing::state_from_toml(&toml);
        at(&fake, READ_CHANNEL, "still here", HOUR_MS);
        let activity = activity(&state, Scope::Read, request(None))
            .await
            .expect("two of three read");
        assert_eq!(activity.channels.len(), 3);
        let gone = activity
            .channels
            .iter()
            .find(|c| c.channel.id.as_str() == "3333333333")
            .expect("listed");
        assert!(gone.read.is_err(), "the unreadable channel says so");
        assert_eq!(summaries(part(&activity, READ_CHANNEL)), ["still here"]);

        // A server that holds nothing to fall back on. One that does answers from it, and says
        // so: see `tests/voice_catchup.rs`. `#210 voice-catchup-speed`.
        let (state, fake, _elevenlabs) = testing::state_from_toml(&toml);
        fake.revoke_token();
        let error = super::activity(&state, Scope::Read, request(None))
            .await
            .expect_err("an answer made only of failures is a failure");
        assert_eq!(error.code(), "chat_error", "{error}");
    }

    #[tokio::test]
    async fn activity_over_an_empty_list_is_an_answer_not_an_error() {
        let (state, _fake) = testing::state();
        if let Ok(mut hidden) = state.hidden_channels.write() {
            hidden.insert(crate::model::ChannelId(READ_CHANNEL.to_owned()));
            hidden.insert(crate::model::ChannelId(WRITE_CHANNEL.to_owned()));
        }
        let activity = activity(&state, Scope::Read, request(None))
            .await
            .expect("nothing to read");
        assert!(activity.channels.is_empty());
        assert!(activity.newest().is_none());
    }

    #[tokio::test]
    async fn a_relative_window_reads_from_that_many_hours_ago_to_now() {
        let (state, fake) = testing::state();
        let channel = crate::model::ChannelId(READ_CHANNEL.to_owned());
        let now = now_ms();
        fake.seed_at(&channel, "agent", "yesterday morning", now - 30 * HOUR_MS);
        fake.seed_at(&channel, "agent", "two hours ago", now - 2 * HOUR_MS);
        let step = page(
            &state,
            Scope::Read,
            READ_CHANNEL,
            PageRequest {
                hours: Some(24),
                ..PageRequest::default()
            },
        )
        .await
        .expect("reads");
        assert_eq!(
            step.messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>(),
            ["two hours ago"]
        );
        let tally = count_within(
            &state,
            Scope::Read,
            READ_CHANNEL,
            None,
            Some(24),
            None,
            false,
        )
        .await
        .expect("counts");
        assert_eq!((tally.counted, tally.at_least), (1, false));
        let tally = count_within(
            &state,
            Scope::Read,
            READ_CHANNEL,
            Some("  "),
            Some(48),
            None,
            false,
        )
        .await
        .expect("a blank since is absent, not a second window");
        assert_eq!(tally.counted, 2);
    }

    #[tokio::test]
    async fn a_relative_window_stands_alone_and_inside_its_range() {
        let (state, _fake) = testing::state();
        let cases: [(PageRequest<'_>, &str); 6] = [
            (
                PageRequest {
                    hours: Some(24),
                    since: Some("2026-08-19T00:00:00Z"),
                    ..PageRequest::default()
                },
                "invalid_range",
            ),
            (
                PageRequest {
                    hours: Some(24),
                    before: Some("1000000000000000001"),
                    ..PageRequest::default()
                },
                "invalid_range",
            ),
            (
                PageRequest {
                    hours: Some(24),
                    until: Some("2026-08-19T00:00:00Z"),
                    ..PageRequest::default()
                },
                "invalid_range",
            ),
            (
                PageRequest {
                    hours: Some(0),
                    ..PageRequest::default()
                },
                "invalid_hours",
            ),
            (
                PageRequest {
                    hours: Some(MAX_WINDOW_HOURS + 1),
                    ..PageRequest::default()
                },
                "invalid_hours",
            ),
            (
                PageRequest {
                    hours: Some(u64::MAX),
                    ..PageRequest::default()
                },
                "invalid_hours",
            ),
        ];
        for (request, code) in cases {
            let error = page(&state, Scope::Read, READ_CHANNEL, request)
                .await
                .expect_err("must refuse");
            assert_eq!(error.code(), code, "{request:?} -> {error}");
        }
        let error = count_within(
            &state,
            Scope::Read,
            READ_CHANNEL,
            Some("2026-08-19T00:00:00Z"),
            Some(24),
            None,
            false,
        )
        .await
        .expect_err("two windows at once");
        assert_eq!(error.code(), "invalid_range");
        assert!(
            error.to_string().contains("give hours on its own"),
            "{error}"
        );
        let error = count_within(
            &state,
            Scope::Read,
            READ_CHANNEL,
            None,
            Some(169),
            None,
            false,
        )
        .await
        .expect_err("past a week");
        assert_eq!(
            error.to_string(),
            "hours must be a whole number from 1 to 168"
        );
    }

    /// A message with only an id, which is all [`reply_dismissals`] reads of one.
    fn positioned(id: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "id": id, "channel_id": WRITE_CHANNEL, "author": "agent", "author_id": "1",
            "author_is_bot": true, "timestamp": "2026-10-08T07:00:00Z", "content": "",
        }))
        .expect("a message")
    }

    fn ids(raw: &[&str]) -> Vec<MessageId> {
        raw.iter().map(|id| MessageId((*id).to_owned())).collect()
    }

    #[test]
    fn reply_dismissals_are_every_mark_from_the_pages_oldest_row_up_by_position_newest_first() {
        // `#222 unread-replies`. "9" is below "10" as a number and above it as a string: the cut is
        // by number, as the store orders marks.
        let page = [positioned("100"), positioned("10"), positioned("300")];
        let marks = ids(&["9", "1000", "10", "250", "5"]);
        let got = reply_dismissals(&marks, &page).expect("a page with positions");
        assert_eq!(
            got.from,
            MessageId("10".to_owned()),
            "complete from the oldest row"
        );
        assert_eq!(got.messages, ids(&["1000", "250", "10"]));
    }

    #[test]
    fn reply_dismissals_past_the_cap_keep_the_newest_and_say_where_they_start() {
        let page = [positioned("1")];
        let marks: Vec<MessageId> = (1..=MAX_REPLY_DISMISSALS as u64 + 5)
            .map(|n| MessageId(n.to_string()))
            .collect();
        let got = reply_dismissals(&marks, &page).expect("a page with positions");
        assert_eq!(got.messages.len(), MAX_REPLY_DISMISSALS);
        assert_eq!(
            got.messages[0],
            MessageId((MAX_REPLY_DISMISSALS as u64 + 5).to_string())
        );
        // From 6 up every mark is kept; 1 to 5 were cut, so the list no longer speaks for them.
        assert_eq!(got.from, MessageId("6".to_owned()));
        assert_eq!(got.messages.last(), Some(&got.from));
    }

    #[test]
    fn reply_dismissals_say_nothing_for_a_page_without_positions() {
        assert_eq!(reply_dismissals(&ids(&["5"]), &[]), None, "an empty page");
        assert_eq!(
            reply_dismissals(&ids(&["5"]), &[positioned("spaces/A/messages/x")]),
            None,
            "ids that are not numbers"
        );
        let none = reply_dismissals(&[], &[positioned("7")]).expect("a page with positions");
        assert!(
            none.messages.is_empty(),
            "nothing marked is an empty list, not an absent one"
        );
    }
}
