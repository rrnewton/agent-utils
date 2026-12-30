//! The public wire contract: the JSON this server, its browser page, and `vibe-talk-v1` peers
//! exchange.
//!
//! Rust is the authority. Every type here derives `serde` for the bytes that really cross the wire
//! and [`JsonSchema`] for a description of those same bytes, and [`schema_document`] collects the
//! contract's roots into one JSON Schema document. That document is checked in at
//! `contract/vibe-talk.schema.json`; the browser's TypeScript declarations and its runtime
//! validators are generated from it (`make -C vibe-talk contract`), and `tests/contract.rs` fails
//! when the checked-in copy no longer matches these types. So a renamed field, a field made
//! optional, or a new union variant is a reviewable diff in three generated files rather than a
//! property the page silently stops finding.
//!
//! The schema describes what a SENDER emits (`schemars`' serialize contract): a field serde always
//! writes is required, and one it skips when empty is optional. Unknown properties are permitted
//! throughout, so adding a field stays backward compatible; removing one, making one optional,
//! or changing a tag is a protocol change. So is a new value of an enum such as [`TokenScope`],
//! [`LiveDelivery`], or [`TranscriptRole`]: a page loaded before it refuses every answer or frame
//! that carries it. That matters most for [`TranscriptRole`], which peers outside this repository
//! send. A new `vibe-talk-v1` frame TYPE is the exception, because a page ignores a type it does
//! not know.
//!
//! Some contract types live beside the code that builds them — [`crate::model::Message`],
//! [`crate::threads::ThreadSummary`], [`crate::conversation::VoiceSession`] — and are part of the
//! contract because a root here reaches them. The HTTP bodies the page decodes, the live stream's
//! event payloads, and the `vibe-talk-v1` frames are defined here, where the whole public surface
//! can be read in one place.

use schemars::generate::SchemaSettings;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::model::{ChannelId, ChannelInfo, Message, MessageId};

/// Whether a count is zero, for `skip_serializing_if` on counts absent when none.
fn u64_is_zero(value: &u64) -> bool {
    *value == 0
}

/// The same for a `usize` count.
fn usize_is_zero(value: &usize) -> bool {
    *value == 0
}

/// A JSON error body.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ApiErrorBody {
    /// Stable machine-readable code.
    pub error: &'static str,
    /// Human-readable detail. Never contains a secret.
    pub detail: String,
    /// The answering process's boot identity, on a `post_unknown` answer
    /// (`#2869` leg A): always named there, absent from every other error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<String>,
    /// On a `post_unknown` answer: this process never received the post
    /// (`#2869` leg A). Present only when true; absent proves nothing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub never_received: bool,
}

/// The account this server posts as, as the provider reported it (`#2723`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PostingIdentity {
    /// The account's name, as the provider shows it to people.
    pub username: String,
    /// The account's provider-stable id.
    pub account_id: String,
    /// How the account stands to the owner: `owner`, `expected` (a bot by
    /// design) or `other` (the warning case). A deployment with no owner
    /// account configured sends none of this field at all.
    pub standing: String,
}

/// What the web app needs to know at startup.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ClientConfigResponse {
    /// What this deployment calls its installed app, `[server] app_name`. `#343 pwa-app-name`.
    ///
    /// The page's title, its sign-in heading and its install manifest carry it already, written by
    /// the server; it is here so the page can use it once signed in. Always sent by this server;
    /// absent from an older one, whose app was always `vibe-talk`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    /// The answering process's boot identity (`#2869` leg A): the page records
    /// it at a send attempt's start, so a later no-record outcome answer can
    /// prove the post never reached this process. Always sent by this
    /// server; absent from an older one, whose no-record answers prove
    /// nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<String>,
    /// Source chat service's human-readable name, supplied by the selected backend.
    pub chat_provider_name: String,
    /// Configured channels.
    pub channels: Vec<ChannelInfo>,
    /// Channels from the configuration file the owner took off his list, in configuration order.
    /// `#199 removable-config-channels`.
    ///
    /// Settings lists them so each can be shown again; `channels` above already leaves them out.
    /// Sent only to a write-scope caller, because showing one again takes that scope and a
    /// read-scope credential has no use for the names of channels the owner put away. Absent when
    /// none are hidden, and from an older server, which could not hide one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_channels: Vec<ChannelInfo>,
    /// Selected conversational voice provider, named by its implementation.
    pub conversational_voice: crate::conversation::VoiceDescription,
    /// Selected read-aloud backend and the playback interface the browser should use.
    pub read_aloud: crate::speech::Description,
    /// The paces the device's own voice is read at, whichever backend `read_aloud` names: the reader
    /// may choose the device voice beside it.
    pub device_voice_pacing: crate::speech::Pacing,
    /// Server version, so a stale cached page is visible.
    pub version: &'static str,
    /// `#3212`: short commit sha this binary was built from, absent when the build could not know.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_sha: Option<&'static str>,
    /// That commit's date, ISO day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_date: Option<&'static str>,
    /// Seconds this server instance had been up when it answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime_seconds: Option<u64>,
    /// Whether a new call will be handed the earlier transcript: the operator allowed it AND the
    /// voice backend can carry it — the hosted backend always can, and a `vibe-talk-v1` bridge only
    /// once it has said it accepts the `replay` frame (`#331 resume-on-websocket`; see
    /// `replay::offered`).
    ///
    /// The page needs it BEFORE it has anything to replay: the Settings screen has to describe
    /// what resuming will do, and the control's own note has to say what the next call will be —
    /// both of which are questions asked while there is no conversation to fetch.
    pub replay_enabled: bool,
    /// Why replay is off although the operator turned it on, when that is the reason. `#270
    /// voice-transcript-markers`, `#331 resume-on-websocket`.
    ///
    /// Only for a `vibe-talk-v1` bridge, which takes a recap only when it says so: `bridge_declined`
    /// when it answered this server's hello without listing `replay`, `bridge_unconfirmed` when it
    /// has not answered one. The page then draws Resuming's switch disabled, with this reason
    /// beside it, and marks each new conversation "recap unsupported" rather than saying nothing,
    /// which would read as "nothing to recap". Absent otherwise: with replay on and the hosted
    /// backend, and with replay off, which `replay_enabled: false` says alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_unavailable: Option<ReplayUnavailable>,
    /// Whether a new call's recap goes in the voice-agent profile the `vibe-talk-v1` bridge fetches
    /// as its session opens, rather than in a `replay` frame. `#512 voice-recap-private-stack`.
    ///
    /// True only with `replay_enabled`, on a bridge the operator says fetches the profile
    /// (`replay.bridge_fetches_profile`) and that has not said it takes the frame. The page then
    /// arms the recap with `POST /api/v1/voice-recap` just before it opens the call's socket, or a
    /// reconnect's, and draws it as taken only once the server says a fetch served it. Absent
    /// otherwise, and from an older server.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replay_via_profile: bool,
    /// When the voice page takes the owner to be speaking although no transcript says so, and how
    /// long that may hold the page's own messages. `#512 voice-recap-private-stack`. Absent from an
    /// older server, whose page holds nothing for the microphone's level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speech_hold: Option<SpeechHold>,
    /// Whether this server records the voice page's transcript records: a `sent` row for each
    /// message the voice agent posted, markers for a conversation's start and a draft not sent,
    /// and the tag on a spoken yes, read back with `records=1`, and the send memory read with
    /// `sent_after`. `#270 voice-transcript-markers`. Absent, from an older server, means none of
    /// those may be sent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub transcript_records_supported: bool,
    /// The Discord account this bridge posts as, when it can be known.
    ///
    /// NOT a secret: a bot's user id is visible on every message it has ever sent. It is here so
    /// the channel view can tell the owner's own words -- posted on his behalf by this bridge --
    /// from everybody else's, on the FIRST render rather than only after he has replied from the
    /// app. `None` when the token is not in the shape ids can be read from; the page then falls
    /// back to learning it the old way.
    pub self_author_id: Option<String>,
    /// The READER's own Discord account, when the operator has said what it is.
    ///
    /// Distinct from `self_author_id`, which is the BRIDGE's account and is read out of the bot
    /// token. This one cannot be derived from anything the server holds — a bot's account has no
    /// relationship to the human reading the channel — so it is absent unless configured. The page
    /// draws both as the owner's own words, because they are: one typed into Discord, one dictated
    /// through this bridge.
    pub owner_author_id: Option<String>,
    /// Every account the configuration names as the owner's: `[owner] user_ids`, then each
    /// provider's `owner_user_id`. `#536 mark-own-messages-read`.
    ///
    /// The page draws each as his, as it draws `owner_author_id`, so his messages from an account
    /// only `[owner] user_ids` names are his here as they are to the server — drawn as his, and read
    /// while "Mark my own messages as read" is on. Sent only when there are some.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owner_author_ids: Vec<String>,
    /// The accounts the configuration names as the coding agents, `coding_agent_user_ids`.
    /// `#323 slack-system-bots`.
    ///
    /// The page draws each as the coding agent. Sent only when there are some; with several
    /// providers, each provider's own are in its [`ProviderDescription`] instead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coding_agent_ids: Vec<String>,
    /// Whether only an account named in `coding_agent_ids`, or chosen by the reader in Settings,
    /// is drawn as the coding agent, rather than the one bot in a channel besides this server.
    /// `#323 slack-system-bots`.
    ///
    /// True when the configuration names any coding agent, and for a Slack provider, whose
    /// channels carry system bots (a workspace's welcome bot, integrations) that would otherwise be
    /// drawn as the coding agent, nameless and in its colours. Sent only when true: absent, from
    /// this server or an older one, means the page may guess.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub coding_agents_named_only: bool,
    /// Seconds between live ingestion ticks, or `0` when live ingestion is OFF.
    ///
    /// The page needs this to tell the truth about its own channel view. With ingestion off the
    /// SSE stream attaches and delivers nothing, which is indistinguishable from a quiet channel;
    /// a page that showed a "live" indicator on that basis would be claiming a freshness it does
    /// not have. Not a secret: it is a property of this deployment, and the caller already holds
    /// a token.
    pub live_poll_seconds: u64,
    /// How changes reach the SSE hub.
    pub live_delivery: LiveDelivery,
    /// `#3226`: push delivery as it stands, both halves. The page shows a red
    /// banner whenever it isn't whole, because polling minutes late isn't a
    /// state to run in quietly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_delivery: Option<PushDelivery>,
    /// Whether the selected provider accepts channel links or references and manages registration.
    pub channel_registration_supported: bool,
    /// Whether the selected provider can list its channels for browsing. `#19 channel-browser`.
    pub channel_discovery_supported: bool,
    /// Whether the selected provider exposes a write-through read cursor.
    pub upstream_read_mark_supported: bool,
    /// Whether the selected provider can clear its own unread state as this server ingests
    /// messages, for a channel the owner turns that on for. `#232 upstream-mark-read`.
    ///
    /// Settings offers the per-channel control only when this is true. Sent only when true:
    /// absent, from this server or an older one, means false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub upstream_clear_supported: bool,
    /// Whether the backend supports channel, thread-list, and flattened timelines.
    pub threading_supported: bool,
    /// Whether a reply to a main-channel message is posted in that message's thread, starting one
    /// when it has none, because the provider has no reply pointer of its own (Slack).
    ///
    /// `#252 thread-button-state`. Such a reply already starts the message's thread, so the reply
    /// screen offers no separate "start a new thread" choice when this is true. Sent only when
    /// true: absent, from this server or an older one, means false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replies_in_thread: bool,
    /// Whether the selected provider has the thread-plus-broadcast concept: a thread reply can
    /// also be sent to the channel, marked as such by the provider (`#1165
    /// reply-count-broadcast-only`). Sent only when true: absent, from this server or an older
    /// one, means false, and the page treats an unmarked main-channel reply as main-only only
    /// where today's counts already do (its own Post-to-main sends).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub broadcast_supported: bool,
    /// Whether a post sent again under the same `idempotency_key` is posted at most once.
    ///
    /// `#195 send-resilience`. The page retries a send whose answer it lost — a timeout, a 502 —
    /// on its own only when this is true, because only then can the retry not post the message
    /// twice. Sent only when true: absent, from this server or an older one, means false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub idempotent_posts_supported: bool,
    /// Whether this server rewrites message bodies for speech before anything says them.
    ///
    /// Here for the same reason as `replay_enabled`: Settings has to be able to describe what this
    /// deployment does, and the page cannot infer this one from any message it holds. An empty
    /// `spoken_content` means "the rewrite changed nothing" just as often as it means "the pass is
    /// off" — deliberately, see [`crate::model::Message::spoken_content`] — so a page guessing from
    /// the data would tell the operator the feature was off every time the channel was plain prose.
    /// They are flipping this switch to compare two runs; guessing is exactly what they cannot do.
    pub speech_prep_enabled: bool,
    /// The caller holds the read-only test credential (`#2060
    /// vibe-talk-realistic-testing` Part B): the server refuses its
    /// writes, its server-side speech, and any read the cache cannot
    /// answer, so a page can say so instead of discovering it per
    /// request. Sent only when true: absent means an ordinary caller.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub test_read_only: bool,
    /// The deployment's internal link hosts (`[speakable] internal_link_hosts`,
    /// `#2007 vibe-talk-speech-short-links`), so a device voice on the page
    /// shortens the same links the server's speech pass does: a link on one is
    /// spoken as the kind and id its path names, or as an internal link. Sent
    /// only when configured — absent, and from an older server, no host is
    /// internal to the page and every address takes the generic host rule. No
    /// host is named in code; the list is the deployment's own configuration.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub internal_link_hosts: Vec<String>,
    /// Each configured chat provider and what it can do, in configuration order.
    ///
    /// Every channel names its provider by key ([`ChannelInfo::provider`]). The deployment-wide
    /// flags above say whether ANY provider can do something; a page showing one channel uses
    /// that channel's provider entry here instead, so a channel read through a provider without
    /// threads is never offered a thread view because some other provider has one.
    ///
    /// Sent only when there are several providers. With one, and from an older server, it is
    /// absent and the deployment-wide flags are that provider's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<ProviderDescription>,
    /// Why message summaries cannot work on this deployment at all, when the server knows.
    ///
    /// Present means the page disables the summaries control and says this instead of letting
    /// every long row fail one request at a time. Absent means summaries may work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summaries_unavailable: Option<String>,
    /// Loud summariser-health headline naming the model in use and why, when summaries are
    /// degraded. `#1564`. Absent when healthy; the page shows it as one persistent banner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summarizer_warning: Option<String>,
    /// The account this server posts as, when the provider has reported it
    /// (`#2723`): the username for the page's banner and Settings line, and
    /// whether it is one of the owner's own accounts. Absent until the provider
    /// reports its account, and from an older server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub posting_identity: Option<PostingIdentity>,
    /// Whether this server names threads and sums them up. `#528 thread-card-markdown-and-cap`.
    ///
    /// The page reads it as "a summary is coming": a thread whose first message is too long for
    /// its card is named from its first reply (`#522 thread-card-max-lines`), so with this the
    /// page draws such a thread in the summary's layout at once — its first message inward, whole,
    /// as the card's first child — and only the card's words change when the summary lands.
    /// Without it the page splits the first message, as it always did. Absent, from an older
    /// server, from one that cannot name threads or whose summariser cannot work, and to a
    /// read-scope caller (whose reads queue no naming), means false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub thread_names_supported: bool,
    /// Whether Discuss (the catch-up side agent) can answer on this deployment.
    /// `catchup-side-agent`.
    ///
    /// True exactly when a direct LLM summariser is configured (`[summaries.llm]`), which is
    /// when the server built a side agent. The page draws its Discuss button disabled
    /// without it — a deployment whose summaries come through its ElevenLabs agent is fully
    /// configured for summaries, and its button must not present as broken; the endpoint
    /// itself answers such a deployment `discuss_not_available_on_this_backend`. Absent,
    /// from an older server, means false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub discuss_available: bool,
    /// Whether WTF glossary lookup can run on this deployment.
    /// `#2156 vibe-talk-wtf-glossary-lookup`.
    ///
    /// True exactly when Discuss can run (a side agent exists): the lookup is
    /// on whenever a side-agent backend exists, with no separate switch. The
    /// page hides its WTF? button without it. Absent, from an older server,
    /// means false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub glossary_available: bool,
    /// The scope of the token that asked.
    ///
    /// The caller's own scope, so it discloses nothing it did not already hold. The page needs it
    /// to avoid asking for what this token cannot have: stored conversations are write-only (see
    /// the conversation routes), and a read-scope page that probed them anyway got a 403 and a
    /// console error on every load. `#38 read-token-conversation-probe`.
    pub token_scope: TokenScope,
    /// The rules that decide which messages are read automatically. `#196 auto-read-noise`.
    ///
    /// Here rather than behind a route of its own because the page needs them at startup, for the
    /// Settings editor, and every device and the voice agent share one list. Absent from an older
    /// server — the page then hides the editor — and also when this one cannot read its store, so
    /// a broken store makes the editor disappear rather than show a list that is not in force.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noise_rules: Option<NoiseRules>,
    /// "Ask me before the voice agent sends", as Settings shows it. `#264 voice-send-approval`.
    ///
    /// Here so the checkbox is drawn at sign-in, as the noise rules are. Readable at read scope —
    /// it says how the voice agent behaves, which a reader of the channels may know — and changed
    /// only by a write-scope `PUT /api/v1/voice-settings`. Absent from an older server, which
    /// always asked; the page then hides the checkbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_settings: Option<VoiceSettings>,
    /// The owner's own words for the voice agent, as Settings shows them. `#272
    /// voice-agent-instructions`.
    ///
    /// Here so the Instructions editor is drawn at sign-in, as the send setting is. Readable at
    /// read scope — the assembled prompt is served there too, to a bridge holding the read token —
    /// and changed only by a write-scope `PUT /api/v1/voice-prompt`. Absent from an older server;
    /// the page then hides the editor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_prompt: Option<VoicePromptSettings>,
    /// The tag this server puts before every message the voice agent posts, as Settings shows it.
    /// `#303 voice-post-prefix`.
    ///
    /// Here so the Sending section's field is drawn at sign-in, as the send setting is. Readable at
    /// read scope — it is in every post the agent makes, which any reader of the channel sees —
    /// and changed only by a write-scope `PUT` or `DELETE /api/v1/voice-post-prefix`. Absent from
    /// an older server, which tags nothing; the page then hides the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_post_prefix: Option<VoicePostPrefix>,
    /// The message cache, as Settings' "Saved messages on this server" shows it. `#208
    /// persistent-cache`.
    ///
    /// Always present to the scope that can switch it (the cache is always on), and sent only
    /// to a write-scope caller, the one scope that can switch it: numbers, dates and codes, never
    /// a path. Absent from an older server; the page then hides the group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_cache: Option<MessageCacheStatus>,
    /// Whether this server keeps the owner's synced settings at `/api/v1/client-settings`.
    /// `#457 settings-server-side`.
    ///
    /// The page asks for them only when this is true, as it asks for nothing a token or a
    /// server cannot give (`#38`): an older server is never probed for a route it has not
    /// got. Sent only when true: absent means false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub client_settings_supported: bool,
    /// Whether this server understands system messages: the classification it
    /// stamps, and the flag that asks for them. `#3453
    /// vibe-talk-system-messages`.
    ///
    /// Without it a newer page against an older server would send a flag the
    /// server ignores, and the toggle would silently do nothing — which
    /// reads as "there's no infrastructure" rather than as a version gap.
    /// Server-wide rather than per provider, because understanding the flag
    /// is this server's property. `#3468` turned it on, and no earlier
    /// slice could: the doors arrived across several slices, and a server
    /// claiming it understands system messages while search or a tool still
    /// returned them unasked would have been worse than either state alone.
    /// By here the raw surfaces, Discuss, Daily and documents, search, the
    /// agent tools, the CLI and recap all honour the flag or exclude what
    /// isn't the caller's to undo, so the claim means something whole. It's
    /// true whether or not a store is configured, since the title-only
    /// classifier honours the flag either way and re-derives surfacing from
    /// the held replies; what's absent is an older server, never a
    /// deployment that lacks a store. The flag itself
    /// is `include_system` on every surface, spelled per surface in
    /// [`crate::system_threads`]. Absent means false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub system_messages_supported: bool,
}

/// The tag this server puts before every message the voice agent posts. `#303 voice-post-prefix`.
///
/// The body of `GET`, `PUT` and `DELETE /api/v1/voice-post-prefix`, and `voice_post_prefix` in
/// client-config. The tag counts toward the provider's post-size limit and goes on the first part
/// of a post that has to be cut; posts typed on the page never carry it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct VoicePostPrefix {
    /// The tag in force: the owner's saved one when `custom`, otherwise `default_prefix`. Empty
    /// means the voice agent's posts carry no tag. Put before the words exactly as it is, so a
    /// trailing space is what separates the two.
    pub prefix: String,
    /// The tag this server ships, which a reset brings back.
    pub default_prefix: String,
    /// Whether `prefix` is the owner's own saved choice — possibly empty, which turns the tag off —
    /// rather than the default because he has saved none.
    pub custom: bool,
    /// The longest tag a save may carry, in characters.
    pub max_chars: u32,
    /// Whether this server can keep a change. False with no store configured, and when the store
    /// cannot be read — the server then tags with the default.
    pub changeable: bool,
}

/// How the voice page holds its own messages while the owner is speaking. `#512
/// voice-recap-private-stack`.
///
/// A relayed chat message, or the page's word on a send card, is said by closing the microphone's
/// segment with `audio_end`; closed under the owner's speech, the speech service took the message
/// and never answered it, and the call was lost. The page judged speech only from transcripts,
/// which that service may drop. So it also reads the microphone's level, and holds while it is at
/// or above `level_dbfs`, or while his transcript grew in the last moments — never longer than
/// `cap_ms`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpeechHold {
    /// The capture buffer's RMS, in dBFS, at or above which the owner is taken to be speaking:
    /// `conversation.speech_hold_dbfs`.
    pub level_dbfs: i32,
    /// The longest one message is held for his speech, in milliseconds; `0`, never held:
    /// `conversation.speech_hold_cap_seconds`.
    pub cap_ms: u32,
}

/// Why replay is off although the operator turned it on. `#270 voice-transcript-markers`, `#331
/// resume-on-websocket`.
///
/// Both are about a `vibe-talk-v1` bridge, the one backend that takes a recap only when it says it
/// does; see [`crate::voice_bridge`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReplayUnavailable {
    /// The bridge answered this server's hello, and `replay` was not among the frames it said it
    /// accepts.
    BridgeDeclined,
    /// The bridge has not answered a hello: this server has not asked yet, is asking, has no
    /// address it can reach the bridge at, or the bridge did not answer.
    BridgeUnconfirmed,
}

/// The owner's own words for the voice agent, as Settings shows them. `#272
/// voice-agent-instructions`.
///
/// The body of `GET` and `PUT /api/v1/voice-prompt`, and `voice_prompt` in client-config. Both
/// texts join only the scope-neutral part of the prompt: what the agent can do — read, send, or
/// ask first — is added by the server from the caller's token and the send setting, after them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct VoicePromptSettings {
    /// Additional instructions, added to every call. Empty for none.
    pub instructions: String,
    /// The base prompt in force: the owner's edited copy when `system_prompt_edited`, otherwise
    /// the shipped one, so the editor always opens on what the agent is actually given.
    pub system_prompt: String,
    /// Whether `system_prompt` is the owner's edited copy.
    pub system_prompt_edited: bool,
    /// The prompt version shipped when he last saved his copy; present exactly when he has one.
    /// Behind `prompt_version` means the shipped prompt has changed since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_from_version: Option<u32>,
    /// The version of the prompt this server ships.
    pub prompt_version: u32,
    /// The longest `instructions` a save may carry, in characters.
    pub max_instructions_chars: u32,
    /// The longest `system_prompt` a save may carry, in characters.
    pub max_system_prompt_chars: u32,
    /// Whether this server can keep a change. False with no store configured, and when the store
    /// cannot be read — the agent then gets the shipped prompt.
    pub changeable: bool,
    /// How these words reach this deployment's voice agent.
    pub delivery: PromptDelivery,
}

/// How the owner's words reach the voice agent. `#272 voice-agent-instructions`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PromptDelivery {
    /// A deployment-managed bridge fetches the assembled prompt from `GET /api/v1/voice-agent` as
    /// each call opens, so both texts reach its next call.
    Profile,
    /// The page hands them to a hosted agent as each call opens: the whole assembled prompt when
    /// the agent allows its prompt to be replaced, otherwise the instructions alone, as a note at
    /// the start. The voice session says which ([`SessionPrompt`]).
    Page,
}

/// What the page hands a hosted agent as a call opens, so the call carries the owner's words.
/// `#272 voice-agent-instructions`.
///
/// On every voice session whose provider is one the page configures, whatever the owner has saved.
/// An agent that allows its prompt to be replaced is handed the assembled prompt on every call, so
/// its send rules follow the Sending switch; one that does not is told `not_sent` when nothing of
/// the owner's can reach it, so the page learns that the agent keeps the prompt in its provider's
/// console. Absent for a provider that reads the profile instead (a deployment-managed bridge), and
/// from an older server; the page then sends exactly what it always sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct SessionPrompt {
    /// How to hand `text` over.
    pub transport: PromptTransport,
    /// What to send: the whole assembled prompt for `prompt_override` — the shipped one when the
    /// owner saved nothing — the heading and the instructions for `contextual_update`; absent for
    /// `not_sent`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// Whether the owner's edited base prompt is in what is sent.
    pub system_prompt_applied: bool,
    /// Whether the owner's additional instructions are in what is sent.
    pub instructions_applied: bool,
    /// What the agent's configuration said about replacing its prompt; absent when it could not
    /// be read or did not say, which is treated as not allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_allowed: Option<bool>,
}

/// How the page hands the owner's words to a hosted agent. `#272 voice-agent-instructions`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PromptTransport {
    /// As the system prompt itself, in the initiation frame's
    /// `conversation_config_override.agent.prompt.prompt`. Only when the agent allows it: an
    /// override it does not allow is believed to end the conversation.
    PromptOverride,
    /// As a `contextual_update` sent right after the initiation frame. The agent keeps its own
    /// prompt; only the instructions reach it.
    ContextualUpdate,
    /// Nothing: the agent does not allow its prompt to be replaced (or its configuration did not
    /// say, or could not be read), and the owner has no instructions saved — he saved nothing, or
    /// edited only the base prompt. The initiation frame is exactly what it always was, and the
    /// agent keeps the prompt in its provider's console.
    NotSent,
}

/// Whether the voice agent must ask before it sends. `#264 voice-send-approval`.
///
/// The body of `GET` and `PUT /api/v1/voice-settings`, and `voice_settings` in client-config.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct VoiceSettings {
    /// The value in force: true means `post_reply` proposes and the owner confirms, by a tap or by
    /// a plain yes the voice page hears; false means `post_reply` posts at once. The owner's saved
    /// choice, or the configured default until he makes one.
    pub ask_before_send: bool,
    /// Whether this server can keep a change. False with no store configured, and when the store
    /// cannot be read — the server then asks, whatever the configured default says.
    pub changeable: bool,
}

/// The owner's synced client settings: every setting outside Settings' Screen and keys
/// section, held on this server for all his devices. `#457 settings-server-side`.
///
/// The body of `GET` and `PUT /api/v1/client-settings`, and of the `settings` event on
/// the live streams, where it carries only the entries that changed. A key the owner
/// has never set on any device is absent, which is the shipped default's turn; an entry
/// whose `value` is null says the key was forgotten. `updated_ms` is this server's
/// clock when it took the value — per-key last-writer-wins compares it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClientSettings {
    /// The settings held, or the ones that changed, by key.
    pub settings: Vec<crate::client_settings::SyncedSetting>,
}

/// The message cache, as Settings shows it: whether a copy is open, why it is degraded or
/// absent, and how much it holds. Saving is always on (`#2846 delete-the-mode`).
/// `#208 persistent-cache`.
///
/// The body `PUT` and `DELETE /api/v1/message-cache` answer with, and `message_cache` in
/// client-config. Numbers, dates and codes only: no path, no channel, nothing of a message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct MessageCacheStatus {
    /// Whether a cache is open, so what write-token and server reads see is being saved.
    pub available: bool,
    /// Why no cache is open, or why an open one is degraded, as a code: `locked`,
    /// `sqlite_unsupported`, `switch_unreadable`, `switch_unwritable`, `foreign_file`,
    /// `filesystem`, `sqlite`, `not_open`, or `ephemeral_trouble` (the file side failed
    /// and an in-memory copy is serving). A string rather than a closed set, so a code
    /// added later does not make an older page refuse client-config; a page reads one it
    /// does not know as "not open". Absent while a file cache is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    /// Whether the open cache is kept in memory only: forgotten when the server
    /// restarts. Absent (false) for a file cache and from an older server.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ephemeral: bool,
    /// Whether an erase was asked for and not yet fully carried out. Absent
    /// (false) when none is pending.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub erase_pending: bool,
    /// Bytes the file occupies, its working files included; 0 while none is open.
    pub bytes: u64,
    /// Messages it holds.
    pub messages: u64,
    /// Channels it holds anything of.
    pub channels: u64,
    /// The earliest message time from which some part of a channel is proven to be held whole,
    /// as an RFC 3339 instant in UTC. Absent while nothing is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_covered: Option<String>,
    /// The server's age limit, in days: nothing older is kept. 65535 means none: with
    /// `history.mode` `full` and no age limit configured, every day is kept.
    pub max_days: u16,
    /// The server's size limit, in megabytes, the working files included.
    pub max_megabytes: u32,
    /// How far back the server gathers each channel's history, and how much of it is whole.
    /// Absent while no file is open, and from an older server. `#595 cache-full-history`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<MessageCacheHistory>,
}

/// `history` in [`MessageCacheStatus`]: the backfill's mode, and which channels the server holds
/// whole back to their beginnings. `#595 cache-full-history`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct MessageCacheHistory {
    /// `recent` (the last days of each channel, kept read), `full` (every channel's whole history,
    /// gathered at a steady pace and read again every few days) or `off`.
    pub mode: &'static str,
    /// Channels the server holds anything of, and of those, how many it holds every message of
    /// back to the channel's beginning ("complete history"). Counts only, as everywhere in this
    /// status: no channel is named.
    pub channels: u64,
    /// See `channels`.
    pub complete: u64,
    /// Of those channels, how many have a full-history walk that counts as stuck:
    /// ended with gaps still open, complete too long ago to count, or under way
    /// without proving a page for longer than a walk may go unproven. Counts
    /// only, as `channels` says: no channel is named. Absent when none is stuck,
    /// and from an older server; either way it reads as none.
    #[serde(default, skip_serializing_if = "u64_is_zero")]
    pub stuck: u64,
    /// The oldest message a full walk still under way has reached, RFC 3339 UTC. Absent when none
    /// is under way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reached: Option<String>,
    /// `storage` while the full walk waits for room under `max_megabytes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<&'static str>,
}

/// `GET /api/v1/channels/{id}/search` and `GET /api/v1/search`: what the server's own copy of
/// each channel holds that matches a query, and how far back that search reached. `#605
/// server-side-search`; see [`crate::server_search`].
#[derive(Debug, Serialize, JsonSchema)]
pub struct SearchResponse {
    /// Matching messages, newest first, across every channel searched: those created from
    /// `resume_below_ms` (or the oldest held) up to the search's start, up to the limit asked
    /// for on a whole millisecond. Rendered as a timeline page's messages are, each carrying
    /// the observation that put it in the server's copy. This server's own system messages
    /// aren't here unless the caller asked with `include_system=true` (`#3468`), in which case
    /// they stand where they stand, marked on the message itself as
    /// [`Message::system`] beside any copy its thread carries — an unanswered
    /// weekly root often has no thread record, and a shown root nobody can
    /// tell from ordinary work isn't marked in any sense that matters — and
    /// take slots like anything else asked for; hidden,
    /// they leave in the SQL before the budget and the limit. Transcript hits are NOT here
    /// either way: they ride in `transcript_hits`, apart from the raw feed (`#1608
    /// agent-transcripts-timeline`), and a thread with a system row isn't a transcript however
    /// a copy of one of its replies classes it.
    pub hits: Vec<Message>,
    /// Matching transcript messages, newest first, kept apart from `hits`:
    /// search hides them by default and the page reveals them only behind
    /// the Agent Transcripts bucket chip (`#1608`, owner 145/146). The
    /// bucket takes the limit again of its own (`#3468`), on its own whole
    /// millisecond and inside the stretch `resume_below_ms` vouches for, so
    /// a trace can't spend an ordinary hit's slot. Its cap doesn't move
    /// where the search resumes, though: older transcript matches inside a
    /// vouched stretch aren't carried, and a continuation below that
    /// stretch doesn't revisit them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transcript_hits: Vec<Message>,
    /// One per channel asked about, saying whether it was searched and how far back.
    pub scopes: Vec<SearchScope>,
    /// Where the next answer continues, as `below`: every message the server holds of every
    /// channel searched that the system exclusion left standing, created from here up, was
    /// tested, so a continuation skips no ordinary hit and repeats none. The transcript
    /// bucket's own cap is the named exception on `transcript_hits`. Absent when every
    /// channel's search reached the oldest message held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_below_ms: Option<i64>,
    /// How the chat services' own search was used: `none`. Searching upstream is deferred; only
    /// the server's own copy is searched.
    pub upstream: &'static str,
    /// Standing reminder that the content is third-party text.
    pub untrusted_content_notice: &'static str,
}

/// One person in a [`MentionPeopleResponse`] (`#2870`).
#[derive(Debug, Serialize, JsonSchema)]
pub struct MentionPerson {
    /// The account a mention names.
    pub id: String,
    /// Its display name at its most recent activity. UNTRUSTED: chosen by the person it names.
    pub name: String,
    /// The provider flagged it a bot where it spoke.
    pub bot: bool,
    /// When it last spoke or was mentioned, provider milliseconds.
    pub last_active_ms: i64,
}

/// `GET /api/v1/channels/{id}/mention-people` (`#2870
/// vibe-talk-mention-people-read`): everyone who authored a cached message in
/// the channel, plus everyone a cached mention names, most recently active
/// first, at most 500, reader-owned accounts out. Cache alone, no provider
/// call; `available` is false (and the list empty) where the copy may not be
/// aggregated, so the page keeps its held authors.
#[derive(Debug, Serialize, JsonSchema)]
pub struct MentionPeopleResponse {
    /// Whether the cache could answer under its gates.
    pub available: bool,
    /// The people, most recently active first.
    pub people: Vec<MentionPerson>,
}

/// One label in `GET /api/v1/labels` (`#1825 vibe-talk-hashtag-labels`).
#[derive(Debug, Serialize, JsonSchema)]
pub struct LabelCount {
    /// The name filters and chips use: a group's display, or a plain spelling.
    pub name: String,
    /// How many held messages carry it. COUNTS COVER THE LOADED HISTORY ONLY
    /// (the server's message cache), never all-time; the page says so.
    pub count: usize,
    /// The group this name displays for, when it is grouped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<i64>,
}

/// `GET /api/v1/labels` (`#1825`): every hashtag label in the loaded history,
/// counted, with the label groups. Read scope.
#[derive(Debug, Serialize, JsonSchema)]
pub struct LabelsResponse {
    /// Every label, grouped spellings folded into their display, by name.
    pub labels: Vec<LabelCount>,
    /// Every plain label (a name without `#`, added from a message menu, `#2279`), by name.
    /// Absent or empty for none; an older server never sends it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plain: Vec<LabelCount>,
    /// Every label group, as stored.
    pub groups: Vec<crate::store::LabelGroup>,
    /// The revision the groups are at; a page compares it to notice edits.
    pub groups_revision: i64,
    /// The standing statement that these labels are this server's own.
    pub labels_notice: &'static str,
}

/// A label-group create or edit (`POST`/`PUT /api/v1/label-groups`, `#1825`).
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct LabelGroupRequest {
    /// The group's display name: one of its spellings.
    pub display: String,
    /// Every spelling in the group, the display included.
    pub spellings: Vec<String>,
}

/// What a label-group create, edit or dissolve did (`#1825`).
#[derive(Debug, Serialize, JsonSchema)]
pub struct LabelGroupsResponse {
    /// Every group after the call.
    pub groups: Vec<crate::store::LabelGroup>,
    /// The revision the groups are at after the call.
    pub revision: i64,
    /// The standing statement that these groups are this server's own.
    pub labels_notice: &'static str,
}

/// One channel's part of a [`SearchResponse`]. Times are milliseconds since the Unix epoch on the
/// provider's clock, as messages' are; `as_of_ms` is the server's.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SearchScope {
    /// The channel.
    pub channel: ChannelInfo,
    /// `searched`, or `not_searched`, when `reason` says why.
    pub state: &'static str,
    /// Why the server's copy was not searched: `no_cache`, `serve_off` (the operator has not let
    /// the server answer from its copy), `not_kept`, `unverified` (the provider's account is not
    /// checked yet), `suspended`, or `in_doubt` (access to the channel is in doubt, or an erase of
    /// it is waiting). Older answers could also carry `read_scope`; since `#1338
    /// vibe-talk-search-cli` both tokens search, so it is no longer sent.
    /// A string rather than a closed set, so a reason added later does not make an older page
    /// refuse the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    /// Messages tested. Hidden system traffic isn't among them (`#3468`):
    /// it leaves in the SQL before the budget, on the scan and the index
    /// alike.
    pub examined: u64,
    /// How far back every message the server holds of the view that the
    /// system exclusion left standing was both held and tested: the
    /// oldest creation time from which that is true, up to the search's start. Absent where the
    /// server's coverage vouches for nothing, or the search stopped above it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub searched_back_to_ms: Option<i64>,
    /// From here up the server's coverage vouches it holds every message of the view (of
    /// top-level messages only when `top_level_only`), as of `as_of_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_from_ms: Option<i64>,
    /// When the oldest read that vouching rests on began, server time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of_ms: Option<i64>,
    /// Whether `held_from_ms` speaks for top-level messages only: in a channel with threads, no
    /// claim says every reply of every thread is held.
    pub top_level_only: bool,
    /// Whether the server holds the channel's whole history: its walk of the channel reached the
    /// beginning recently, every read on the way proving its stretch, and its coverage is not cut
    /// at an age limit. `#595 cache-full-history`.
    pub whole: bool,
    /// Whether the server's walk of the channel's history is under way, so `held_from_ms` is
    /// still moving back.
    pub expanding: bool,
    /// Why that walk counts as stuck, when it does: `no_progress` (under way, but
    /// no page proved for longer than a walk may go unproven), `gaps_open` (ended
    /// with gaps still open), or `complete_stale` (its completion is too old to
    /// count). A string rather than a closed set, as `reason` is. Absent when the
    /// walk does not count as stuck, and from an older server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stuck_reason: Option<&'static str>,
    /// Rows in the stretch searched whose index text was cut at its cap,
    /// where the exclusion left them standing: a term only past it is not
    /// found, and a hidden system row there isn't a hit the answer may
    /// have missed (`#3468`).
    pub capped: u64,
    /// Messages tested that are held only as a live event brought them.
    /// A match on such text is never handed out, since it may be a snippet,
    /// and counts in `withheld` without taking a slot.
    pub partial: u64,
    /// Matching rows left out of both partitions because a serve wouldn't
    /// hand them out: a reply whose thread is in doubt, or a text only a
    /// live event brought. Neither takes a slot (`#3468`), beyond a thread
    /// that falls into doubt while the read itself runs.
    pub withheld: u64,
    /// Matching hits handed out in either partition though not seen since the channel's latest dropped update:
    /// each may be stale, the drop may have been its edit or deletion (`#1533
    /// vibe-talk-record-completeness`). Handed out flagged, never hidden: the drop names no
    /// row, and hiding every older row makes the record incomplete. Defaulted so an answer
    /// from a server without it still validates.
    #[serde(default)]
    pub stale: u64,
    /// When the channel's latest update was dropped, provider time: the "may be stale since"
    /// time for `stale`. Absent when no update was dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped_ms: Option<i64>,
    /// Where this channel's search stopped on its budget, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_below_ms: Option<i64>,
    /// Searched from the saved copy while the provider's account was
    /// still being re-proved after a restart, under the timeline's
    /// fingerprint stale-serve predicate (`#3204`): the copy may be
    /// behind, and `whole` is never claimed with it. Absent when false
    /// and from an older server.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale_serve: bool,
    /// Which of this channel's hits in either partition the reader has
    /// dismissed (`#3506 mobile-search-unread-only`), cut to the
    /// hits as a timeline cuts its marks to its page. The page's own set
    /// only covers its window, so without this an old read hit would stand
    /// under Unread only as if nobody had dealt with it. Own messages are
    /// answered as a read-scope read answers them — decided in the answer,
    /// never recorded — because searching the copy isn't a read of the
    /// channel. Absent where the channel wasn't searched, and from an
    /// older server; either way the page can't prove a far hit unread, so
    /// it doesn't stand under the toggle. An empty list is a searched
    /// channel whose hits are all still waiting, which is why this isn't
    /// skipped when it's empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed: Option<Vec<MessageId>>,
}

impl SearchScope {
    /// A scope that searched nothing, for `channel`.
    #[must_use]
    pub fn empty(channel: ChannelInfo) -> Self {
        Self {
            channel,
            state: "not_searched",
            reason: None,
            examined: 0,
            searched_back_to_ms: None,
            held_from_ms: None,
            as_of_ms: None,
            top_level_only: false,
            whole: false,
            expanding: false,
            stuck_reason: None,
            capped: 0,
            partial: 0,
            withheld: 0,
            stale: 0,
            dropped_ms: None,
            resume_below_ms: None,
            stale_serve: false,
            dismissed: None,
        }
    }
}

/// `PUT /api/v1/message-cache`: the owner's word on the saved messages. `#208 persistent-cache`,
/// `#2846 delete-the-mode`.
///
/// Saving is always on, so this is no switch: false ERASES the copy and answers the fresh
/// status; true asks the server to re-attempt what is troubled (open the file, finish a
/// waiting erase) and answers the status it left. An unknown field is ignored, as everywhere
/// in the contract: a page may send one a later server reads without an older one refusing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessageCacheRequest {
    /// False erases the saved messages. True re-attempts the troubled side and erases nothing.
    pub enabled: bool,
}

/// One channel's history in the message cache, and the owner's say over it: `GET`, `PUT
/// /api/v1/channels/{id}/history`, and `POST` or `DELETE .../history/prioritize`. `#602
/// history-settings-and-limits`.
///
/// What Settings › Channels shows under History, and what search's "Search further back" reads
/// while it waits. Times are milliseconds since the Unix epoch on the server's clock; `now_ms`
/// is that clock as of the answer, so a page can say "in 3 minutes" without trusting its own.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct ChannelHistoryState {
    /// The channel it is about.
    pub channel_id: String,
    /// `[message_cache] backfill`: `recent`, `full` or `off`.
    pub server_mode: &'static str,
    /// The owner's own choice for this channel, `recent` or `full`; absent while it follows the
    /// server's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_override: Option<crate::store::HistoryMode>,
    /// How far back the backfill reads it now: `off` whatever the channel says when the server's
    /// backfill is off, otherwise its own choice, otherwise the server's.
    pub mode: &'static str,
    /// Whether this server can keep a choice of the channel's own (it has a durable store).
    pub settable: bool,
    /// Messages the cache holds of it.
    pub messages: u64,
    /// The oldest and newest message held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_ms: Option<i64>,
    /// See `oldest_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest_ms: Option<i64>,
    /// Whether a walk into older history is under way, and the oldest message it has reached.
    pub walking: bool,
    /// See `walking`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reached_ms: Option<i64>,
    /// Whether the cache holds every message back to the channel's beginning: a walk reached it,
    /// and the latest to reach it began less than a week ago.
    pub complete: bool,
    /// When the latest walk to reach the beginning ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub complete_ms: Option<i64>,
    /// Pages the walk under way has read.
    pub cycle_pages: i64,
    /// Its pace so far, in pages an hour, and in days of history an hour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages_per_hour: Option<f64>,
    /// See `pages_per_hour`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days_per_hour: Option<f64>,
    /// Seconds until the walk under way reaches the beginning, from the latest walk's length and
    /// this one's pace; absent before any walk has reached it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta_s: Option<u64>,
    /// Its place among the channels asked to be read next, 0 at the front; absent when not asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_position: Option<u32>,
    /// Until when the backfill's reads of its provider hold off, and why: `rate_limited`,
    /// `upstream_error`, `provider_signal` or `storage`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_until_ms: Option<i64>,
    /// See `held_until_ms`. `storage` has no end time: it lasts while the file is above the share
    /// of `max_megabytes` at which the walk into older history waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_reason: Option<crate::history_control::HoldReason>,
    /// `[[providers]] backfill_requests_per_minute` of its provider, and its backfill reads in the
    /// last minute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests_per_minute: Option<u32>,
    /// See `requests_per_minute`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests_last_minute: Option<u32>,
    /// The server's clock as of this answer.
    pub now_ms: i64,
}

/// `PUT /api/v1/channels/{id}/history`: the channel's own history mode. `#602
/// history-settings-and-limits`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryModeRequest {
    /// `recent`, `full`, or `default` to follow the server's `[message_cache] backfill` again.
    pub mode: HistoryModeChoice,
}

/// See [`HistoryModeRequest`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HistoryModeChoice {
    /// Keep the recent stretch read and re-read.
    Recent,
    /// Also walk back to the channel's beginning.
    Full,
    /// Follow the server's setting.
    Default,
}

/// The owner's noise rules, as the Settings editor shows them. `#196 auto-read-noise`.
///
/// Also the body `PUT /api/v1/noise-rules` answers with, so the editor redraws from what the
/// server STORED — trimmed and de-duplicated — rather than from what was typed.
#[derive(Debug, Serialize, JsonSchema)]
pub struct NoiseRules {
    /// The rules in force, in the owner's order and his own spelling. Until he saves a list this
    /// is the shipped default.
    pub rules: Vec<String>,
    /// One sentence saying how a rule matches, written beside the matcher and quoted by the page
    /// where the rules are edited, so the description cannot drift from what the server does.
    pub matching: &'static str,
}

/// `GET /api/v1/channels/{id}/messages`: a channel's most recent messages, the window the classic
/// page draws.
///
/// `#208 persistent-cache` made it a contract root, appended below, when it gained `as_of`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct MessagesResponse {
    /// Channel that was read.
    pub channel: ChannelInfo,
    /// Messages, oldest first.
    pub messages: Vec<Message>,
    /// Whether the fetch came back short, so `messages.len()` counts the CHANNEL rather than the
    /// window this server asked for.
    ///
    /// A client may show a message count only when this is true. Discord gives no message count
    /// for a guild text channel, so a full window means "at least this many" and nothing more.
    pub complete: bool,
    /// Which of `messages` the reader has ARCHIVED, so the view can dim them.
    ///
    /// The ordinary channel view shows archived rows greyed rather than hidden -- hiding is what
    /// the To do filter is for -- and it can only do that if the payload says which they are.
    pub dismissed: Vec<MessageId>,
    /// The instant, RFC 3339, up to which the provider knows `messages` is complete, when it
    /// served a copy it could not bring up to date just now: a bridge reading its Flat view says
    /// so. Absent means now, and from an older server. The same field as
    /// [`crate::threads::TimelinePage::as_of`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    /// Standing reminder that the content is third-party text.
    pub untrusted_content_notice: &'static str,
}

/// One classed transcript thread in the Transcripts index
/// (`#1608 agent-transcripts-timeline`, design section 2).
#[derive(Debug, Serialize, JsonSchema)]
pub struct TranscriptThreadInfo {
    /// The channel the trace thread sits in.
    pub channel: ChannelInfo,
    /// The day-thread's id in that channel.
    pub thread_id: String,
    /// The agent whose main session this traces.
    pub agent: String,
    /// The agent-teams team, when the bridge knew it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// The ET day, `YYYY-MM-DD`.
    pub day: String,
    /// How the class was decided: `metadata`, `title`, or `owner`.
    pub source: &'static str,
}

/// `GET /api/v1/transcripts`: every classed transcript thread, newest day
/// first, then agent. No upstream read (design section 5): each channel
/// resolves from its store rows and the copy's own evidence, in memory,
/// so the index doesn't depend on what you opened first (`#3470`).
#[derive(Debug, Serialize, JsonSchema)]
pub struct TranscriptsResponse {
    /// The classed transcript threads.
    pub transcripts: Vec<TranscriptThreadInfo>,
    /// Standing reminder that the content is third-party text.
    pub untrusted_content_notice: &'static str,
}

/// What this server knows of one channel's threads as a whole, carried on a timeline answer so
/// a channel row needs no counting of its own (`#1986 vibe-talk-one-page-complete-rows`). Absent
/// from an older server, and when this server's cache cannot say.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ChannelSummary {
    /// Threads this server's cache holds for the channel, in total (not this page's count).
    pub thread_count: u64,
    /// Unread replies summed over the thread summaries THIS answer carries, counted as
    /// [`crate::threads::ThreadSummary::unread_count`] is. A page-scoped sum, not a
    /// channel-wide total: threads below the page are not in it.
    pub unread_reply_count: u64,
    /// Whether every carried thread's unread count is exact, so the sum is.
    pub unread_exact: bool,
    /// Latest thread activity this server's cache holds for the channel, RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_activity_at: Option<String>,
}

/// A provider-neutral timeline plus this application's channel and read-state metadata.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TimelineResponse {
    /// Configured parent channel, including its local alias and write policy.
    pub channel: ChannelInfo,
    /// View represented by this page.
    pub view: crate::threads::TimelineView,
    /// Page size actually requested.
    pub limit: u16,
    /// Entries on this page, never a channel-wide total.
    pub returned: usize,
    /// Thread and message data, ordered by the backend.
    #[serde(flatten)]
    pub page: crate::threads::TimelinePage,
    /// Messages on this page that the reader has archived locally.
    pub dismissed: Vec<MessageId>,
    /// `#222 unread-replies`. On the newest page of Main, or a delta of it, in a channel with
    /// threads: every message marked Done from a position on, the replies in Main's threads
    /// included. Absent everywhere else.
    ///
    /// `dismissed` names only the rows on the page, and Main shows a thread's root but none of its
    /// replies, so without this a page in Main could not learn that a reply it holds from All was
    /// marked Done, or put back, on another device. See [`ReplyDismissals`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_dismissals: Option<ReplyDismissals>,
    /// The revision this channel's pins are at. `#206 pin-message`.
    ///
    /// On every read, newest page and delta alike, so a refresh that already happens is what tells
    /// a page another device pinned or unpinned something; the page reads `/pins` again only when
    /// this differs from the revision of the list it holds. Absent when the store cannot say — no
    /// storage configured, or a failing one — and from an older server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pins_revision: Option<i64>,
    /// The revision this channel's THREAD pins are at (`#1986
    /// vibe-talk-one-page-complete-rows`): `pins_revision` for thread rows, so a page learns
    /// another device changed a thread pin from a read it already makes, and each
    /// [`crate::threads::ThreadSummary::pinned`] is read against it. Absent when the store
    /// cannot say, and from an older server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_pins_revision: Option<i64>,
    /// The revision the labels added from message menus are at, server-wide (`#2279
    /// vibe-talk-post-facto-labels`). On every read, newest page and delta alike, as
    /// `pins_revision` is and for its reason: a page that missed a `labels` live event (asleep,
    /// offline, a dropped stream) learns from a read it makes anyway that labels changed, and reads
    /// the channel's list (`GET /api/v1/channels/{channel}/message-labels`) to bring every copy it
    /// holds current. Absent when no store is configured, and from an older server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels_revision: Option<i64>,
    /// The stamp of everything that places or names a chat link, captured
    /// after this request learned what it could and before it drew a body
    /// (`#3510 discord-short-links`). On every read, newest page and delta
    /// alike, as `labels_revision` is and for its reason: a delta carries
    /// message changes rather than render changes, so a snapshot landing
    /// or a thread key learned elsewhere would otherwise leave rows the
    /// page already holds — saved ones, and rows older than any page a
    /// read carries again — drawn under knowledge the server has moved
    /// past. When the stamp differs from the one its rows were drawn
    /// under, the page redraws the held rows a link could change through
    /// `POST /api/v1/channels/{channel}/rendered-bodies`. Opaque: a page
    /// compares it and never reads it. Absent from a transcript day, whose
    /// rows join no channel store, and from an older server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render_stamp: Option<String>,
    /// What this server knows of the channel's threads as a whole. Absent when its cache
    /// cannot say, and from an older server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_summary: Option<ChannelSummary>,
    /// The newest root pin per agent pinned on this page (`#2812`): a page strikes held
    /// root-pinned cards older than these, so a superseded card strikes in the answer that
    /// brings the new root. Absent when the page pins nothing, and from an older server.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub newest_pins: Vec<crate::threads::NewestPin>,
    /// This channel's bookmark and its revision. `#240 reading-bookmark`.
    ///
    /// On every read, newest page and delta alike, as `pins_revision` is, and for its reason: a
    /// refresh that already happens is how a page learns the owner moved the bookmark on his other
    /// device. ONE small row, so it rides inline rather than as a revision and a second read.
    /// Absent when the store cannot say, and the page keeps what it has; `anchor: null` inside it
    /// is the different answer that no bookmark is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bookmark: Option<crate::store::Bookmark>,
    /// The content hash of the page script this server serves, the `v=` of `/voice.js?v=<hash>` in
    /// its shell. `#529 page-build-stale-notice`.
    ///
    /// On every read, newest page and delta alike, so a page left open across a deploy learns at its
    /// next refresh that it is running an older script than the server now serves, and offers a
    /// reload — never reloading by itself. Absent from an older server, which a page treats as
    /// saying nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_build: Option<&'static str>,
    /// Present exactly on an answer to `around`: what this server's copy holds of that message and
    /// its neighbours. `#2426 vibe-talk-sparse-loading-program`. See [`TimelineAround`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub around: Option<TimelineAround>,
    /// On a transcript day only (`#3203 vibe-talk-transcript-pending-open`):
    /// the copy answered dated and the thread's class is not known yet, so
    /// the page carries no rows, summaries or cursors at all — only its
    /// dated fields — and a bounded re-read may bring the day, or the real
    /// not-a-transcript answer, once a provider page lands. Absent when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub classification_pending: bool,
    /// Channel content remains untrusted data in every view.
    pub untrusted_content_notice: &'static str,
}

/// What a timeline read `around` one message answered (`#2426 vibe-talk-sparse-loading-program`,
/// slice A): the message and its neighbours in the view's order, from this server's own copy only.
///
/// The page's `messages` are then ONE stretch the copy proves has no hole: every message of the
/// view between the oldest and the newest returned is among them, oldest first, the target
/// included when `held`. A neighbour the copy cannot prove is next to the stretch is left out, and
/// that side says there may be more. The page's `next_before` (present when `more_below` is and
/// the target is held) steps back below the oldest message returned as from any page; a step up
/// is another `around` read at the newest message returned, with `below=0`.
///
/// Slack's All, whose order the copy keeps none of, is answered as its pages from the copy are put
/// together: Main's proven stretch around the target (around its root, for a reply), and with each
/// root in it the newest replies of its thread, at most twenty, when the copy proves them every
/// reply in their stretch; `below` and `above` count Main's messages, and a reply rides with its
/// root whatever its date, so it may be dated after the newest top-level message returned. A thread
/// it cannot prove is named in `replies_left_out`, its replies left out; a reply asked about in
/// such a thread is answered alone. Discord's All is the target alone, with more both ways.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct TimelineAround {
    /// The message asked about.
    pub target: MessageId,
    /// Whether this server's copy holds the target, whole, as a message of this view. When false
    /// the page carries no messages: the copy is never filled from the chat service for this
    /// request, before the answer or behind it.
    pub held: bool,
    /// How many messages older than the target were asked for, after the server's page cap.
    pub below: u16,
    /// How many messages newer than the target were asked for, after the server's page cap.
    pub above: u16,
    /// Whether messages older than the oldest returned may exist: false only when the copy proves
    /// it holds the view from its very start.
    pub more_below: bool,
    /// Whether messages newer than the newest returned may exist, as far as this server knows:
    /// false only when the stretch reaches the newest message the latest read of the view's newest
    /// end listed. A message written since is the live stream's to bring.
    pub more_above: bool,
    /// Slack's All only: the threads rooted among the returned messages whose replies this
    /// server's copy cannot prove whole, by thread id, oldest root first. Their replies are left
    /// out of the answer, as an All page leaves out a thread it could not read: the page reads
    /// such a thread itself before showing its replies as complete. Absent when there are none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replies_left_out: Vec<String>,
}

/// Every message marked Done at or after one position in a channel. `#222 unread-replies`.
///
/// COMPLETE FROM `from` UP, which is the whole of its use: a message at or after `from` that is
/// not in `messages` is not Done, so a reply put back on another device leaves the list as surely
/// as one marked Done joins it. Below `from` it says nothing. A position is a message id read as a
/// number, which every provider here orders by time, so a reply is never before its thread's root
/// and every reply to a root at or after `from` is covered.
///
/// `from` is the page's oldest row, raised to the oldest mark kept when more than
/// [`crate::ops::MAX_REPLY_DISMISSALS`] marks lie above it: the newest are kept, because unread
/// replies are the recent ones. Ids and no text, as `dismissed` is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ReplyDismissals {
    /// The position the list is complete from: a message id, compared as a number.
    pub from: MessageId,
    /// Every message at or after `from` that is marked Done, newest first.
    pub messages: Vec<MessageId>,
}

/// Whether this server clears one channel's unread state at its chat provider, and what it last
/// did: `GET` and `PUT /api/v1/channels/{id}/upstream-clear`. `#232 upstream-mark-read`.
///
/// Everything here is the server's own record. The provider's cursor is never read back except
/// as the answer to a push, so `pushed` and `last` say what this server did, not what the owner
/// has since read in the provider's own client.
#[derive(Debug, Serialize, JsonSchema)]
pub struct UpstreamClearState {
    /// The channel it is about.
    pub channel: ChannelInfo,
    /// The name of the channel's chat provider, for the words on the control.
    pub provider_name: String,
    /// Whether the channel's provider can do this at all. When false the mode is always off.
    pub supported: bool,
    /// What the owner chose. Off unless set.
    pub mode: crate::store::UpstreamClearMode,
    /// When it was turned on or to a dry run, in milliseconds since the Unix epoch, while it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled_at_ms: Option<i64>,
    /// The newest push the provider's cursor is known to cover because of this server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pushed: Option<UpstreamClearAttemptView>,
    /// The provider's cursor before this server first moved it, for a manual undo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_cursor: Option<String>,
    /// The most recent attempt of any kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<UpstreamClearAttemptView>,
    /// Failed attempts in a row.
    pub failures: u32,
    /// Whether a message is waiting to be pushed.
    pub pending: bool,
    /// When the next retry is due, in milliseconds since the Unix epoch, after a failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at_ms: Option<i64>,
    /// Why the provider cannot do this for this channel, once it has said so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
}

/// What Settings' "Mark read now" came to: `POST /api/v1/channels/{id}/upstream-clear/now`.
/// `#253 upstream-clear-polish`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct UpstreamClearNowResponse {
    /// What happened to the press.
    pub outcome: UpstreamClearNowOutcome,
    /// The channel's newest message, the one the press asked to push. Absent with `no_message`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<MessageId>,
    /// That message's own instant, in milliseconds since the Unix epoch, when it can be read. An
    /// attempt recorded later whose `message_at_ms` is at or after it answers the press, which is
    /// how a page told `waiting` recognises the answer when it reads the state again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_at_ms: Option<i64>,
    /// The recorded push that answered the press, with `pushed`, `failed` and `skipped`, and with
    /// `unavailable` when the push itself was refused: the pressed message's own, or a newer
    /// message's, which covers it. What the press came to is said from this, never from
    /// `state.last`, which a later push may already have replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<UpstreamClearAttemptView>,
    /// The channel's state after it, as `GET .../upstream-clear` would answer now.
    pub state: UpstreamClearState,
}

/// What happened to a press of "Mark read now". `#253 upstream-clear-polish`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpstreamClearNowOutcome {
    /// The press's push was made and the provider took it: `attempt` says whether its marker
    /// moved, was already there, or, in a dry run, what a real push would have done.
    Pushed,
    /// The press's push was made and failed; `attempt.error` says why. It is retried by itself, at
    /// `state.retry_at_ms`.
    Failed,
    /// The bridge no longer holds the message the push named, so nothing was marked; the next
    /// message that arrives is pushed.
    Skipped,
    /// An earlier push, or an earlier dry run, already covers the newest message. Nothing was sent.
    Covered,
    /// The channel has no message that can be marked.
    NoMessage,
    /// The channel is waiting out a failure, from before the press or of an older push that was
    /// already on its way, and the newest message goes when the retry is due, at
    /// `state.retry_at_ms`. Nothing was sent for the press.
    RetryWaiting,
    /// The push is queued or on its way, and had not been recorded when the server stopped
    /// waiting, at most 45 seconds after the press. The server keeps going without the page.
    Waiting,
    /// The channel's setting changed while the press waited (turned off, set to the other mode,
    /// or every setting erased), or the channel stopped being one this server can clear, so the
    /// push was not made as asked. `state` says what holds now.
    Changed,
    /// The provider refused this channel; `state.unavailable` says why.
    Unavailable,
}

impl UpstreamClearNowOutcome {
    /// The wire name, for log lines.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pushed => "pushed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Covered => "covered",
            Self::NoMessage => "no_message",
            Self::RetryWaiting => "retry_waiting",
            Self::Waiting => "waiting",
            Self::Changed => "changed",
            Self::Unavailable => "unavailable",
        }
    }
}

/// One push, as Settings shows it. `#232 upstream-mark-read`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct UpstreamClearAttemptView {
    /// When it was made, in milliseconds since the Unix epoch.
    pub at_ms: i64,
    /// The newest ingested message it was for.
    pub message_id: MessageId,
    /// That message's instant, in milliseconds since the Unix epoch.
    pub message_at_ms: i64,
    /// What it came to.
    pub result: crate::store::UpstreamClearResult,
    /// Where the provider's cursor was moved to, or would have been, as the provider wrote it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The provider's cursor before it, as the provider wrote it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
    /// Why it failed, in words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl From<&crate::store::UpstreamClearAttempt> for UpstreamClearAttemptView {
    fn from(attempt: &crate::store::UpstreamClearAttempt) -> Self {
        Self {
            at_ms: attempt.at_ms,
            message_id: attempt.message.clone(),
            message_at_ms: attempt.message_ms,
            result: attempt.result,
            target: attempt.target.clone(),
            previous: attempt.previous.clone(),
            error: attempt.error.clone(),
        }
    }
}

/// One channel's pins: `GET /api/v1/channels/{id}/pins`. `#206 pin-message`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PinsResponse {
    /// The channel, as configured here.
    pub channel: ChannelInfo,
    /// Every pin, in the order their messages were sent, oldest first, each with the snapshot that
    /// lets the page draw it when its message is not loaded.
    pub pins: Vec<crate::store::Pin>,
    /// The revision this list is at; see [`TimelineResponse::pins_revision`].
    pub revision: i64,
    /// How many pins a channel keeps before the oldest is unpinned to make room.
    pub limit: usize,
    /// The standing statement that these pins are this server's own.
    pub pins_notice: &'static str,
    /// A snapshot is channel content, and untrusted, like every other.
    pub untrusted_content_notice: &'static str,
}

/// What one pin or unpin did: `PUT` and `DELETE /api/v1/channels/{id}/pins/{message_id}`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PinChangeResponse {
    /// The channel, as configured here.
    pub channel: ChannelInfo,
    /// The message the call named.
    pub message_id: MessageId,
    /// Whether it is pinned now.
    pub pinned: bool,
    /// Whether the call changed anything; false when it repeated what was already so.
    pub changed: bool,
    /// The pin exactly as stored — its text cut to the bound — or absent after an unpin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<crate::store::Pin>,
    /// Pins the bound dropped to make room for this one, oldest first. Empty except at the bound,
    /// and the page says so when it is not.
    pub unpinned: Vec<MessageId>,
    /// The channel's pin revision after the call, so the page that made it need not read the list
    /// again to stay current.
    pub revision: i64,
    /// The standing statement that these pins are this server's own.
    pub pins_notice: &'static str,
}

/// One channel's thread pins: `GET /api/v1/channels/{id}/thread-pins`. `#1550 thread-list-pins`.
///
/// THREAD pins, separate from message pins ([`PinsResponse`]): only the
/// owner's explicit choices. A bang-bound thread is pinned by default with no
/// record; a record with `pinned: false` is its unpin, and it stays unpinned.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ThreadPinsResponse {
    /// The channel, as configured here.
    pub channel: ChannelInfo,
    /// Every explicit record, by thread id.
    pub records: Vec<crate::store::ThreadPinRecord>,
    /// The revision this list is at.
    pub revision: i64,
}

/// What one thread pin or unpin did: `PUT`/`DELETE /api/v1/channels/{id}/thread-pins/{thread_id}`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ThreadPinChangeResponse {
    /// The channel, as configured here.
    pub channel: ChannelInfo,
    /// The thread the call named.
    pub thread_id: String,
    /// Whether it is pinned now (its explicit state; a bang-bound thread
    /// unpinned here stays unpinned by this record).
    pub pinned: bool,
    /// Whether the call changed anything.
    pub changed: bool,
    /// The channel's thread-pin revision after the call.
    pub revision: i64,
}

/// One keyset page of a channel's pinned threads:
/// `GET /api/v1/channels/{id}/pinned-threads`. `#2919 thread-picker-pinned-paging`.
///
/// Answered from this server's own records and copy only, never by a read of the
/// chat service: effective pins are the explicit records plus bang-bound defaults
/// resolved against held roots, minus recorded unpins. Every pinned thread is
/// listed at the best level the copy supports — with its root, rootless, or bare
/// by its pin time — so a pinned thread gone quiet is always findable. Transcript-classed
/// threads are excluded; their home is Transcripts.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PinnedThreadsResponse {
    /// The channel, as configured here.
    pub channel: ChannelInfo,
    /// The page's summaries, oldest activity first within the page, as the
    /// threads view orders its pages. Each carries the serve-time facts a
    /// timeline threads page carries.
    pub threads: Vec<crate::threads::ThreadSummary>,
    /// Whether an older page exists.
    pub has_more: bool,
    /// The continuation for the older page, present exactly when one exists.
    /// Opaque: pass it back as `before` unchanged.
    pub next_before: Option<String>,
    /// How many effectively pinned threads the answer's set holds.
    pub total: u64,
    /// The channel's thread-pin revision this answer is at.
    pub revision: i64,
    /// Present when the list may be incomplete: one short sentence for the reader.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// What a typed reference names: `GET /api/v1/channels/{id}/short-refs/resolve`.
/// `#2927 goto-message`.
///
/// The "Go to message" modal's one read: a short-reference number, a thread
/// slug, or a pasted chat link resolved to the message or thread it names, in
/// this server's ids, so the page can take the same jump a tapped short
/// reference takes. Numbers resolve strictly in the channel named; a pasted
/// link names its own channel, which the answer carries. A reference that
/// resolves to nothing is refused with plain words for the modal, never a
/// guess.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ShortRefResponse {
    /// The channel the reference names, as configured here.
    pub channel: ChannelInfo,
    /// The chat service's key (`slack`, `discord`, `gchat`), as a drawn
    /// link's mark names it.
    pub service: String,
    /// `message` or `thread`: which jump the page takes.
    pub kind: String,
    /// The message's id here; absent for a thread reference.
    pub message: Option<String>,
    /// The thread's root id; absent for a message on the channel's timeline.
    pub thread: Option<String>,
}

/// One thread's layout, before its bodies: `GET
/// /api/v1/channels/{id}/threads/{thread_id}/layout`. `#2385 vibe-talk-thread-open-layout-first`.
///
/// Answered from this server's own copy only, never by a read of the chat service: the page asks
/// for it as it draws boxes for the replies it lacks, just before it reads the thread itself, and
/// prices each box from its own entry. Every size here is an estimate from the stored body, never
/// a measured height. An answer with no entries (the copy holds none of the thread's replies, or
/// may not answer for them) leaves the page's boxes priced as they were.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ThreadLayoutResponse {
    /// The channel, as the request named it.
    pub channel_id: ChannelId,
    /// The thread the request named.
    pub thread_id: String,
    /// How many replies the copy's record of the thread counts, when it has a record that says;
    /// may be more than `entries` holds (replies this server has not read yet).
    pub total: Option<u64>,
    /// Whether `total` is the provider's exact count.
    pub total_exact: bool,
    /// The thread's newest replies the copy holds, at most the request's `limit`, in thread order
    /// (oldest first). The root is not among them.
    pub entries: Vec<ThreadLayoutEntry>,
    /// Whether the copy holds replies older than the first entry, left out by the `limit`.
    pub more_before: bool,
}

/// One reply in a [`ThreadLayoutResponse`]: who wrote it, when, and how big its body is.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ThreadLayoutEntry {
    /// The reply's message id.
    pub id: MessageId,
    /// Provider creation time, milliseconds since the Unix epoch.
    pub created_ms: i64,
    /// The author's provider user id.
    pub author_id: crate::model::UserId,
    /// The stored body's length in UTF-16 code units: what JavaScript's `String.length` says of
    /// the message's `content`, the measure the page folds a long body by.
    pub length_utf16: u64,
    /// The stored body's lines: its line breaks plus one.
    pub lines: u64,
    /// What the body is, beyond its size.
    pub flags: ThreadLayoutFlags,
    /// Always true: the size is estimated from the stored body, not a drawn row's height.
    pub estimated: bool,
}

/// What a [`ThreadLayoutEntry`]'s body is, beyond its size.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ThreadLayoutFlags {
    /// The body lists a shared file or an embed (a line starting with the file mark), which the
    /// page draws as a line of its own.
    pub attachments: bool,
    /// The body is longer than the page's fold threshold, so the page draws it folded.
    pub long: bool,
}

/// One channel view's layout before its bodies: `GET /api/v1/channels/{id}/layout`. `#2426
/// vibe-talk-sparse-loading-program`, slice R5a. A chunk of the view's messages, newest first, each
/// with its size and what it is, and where the chunk stands in the whole view, so the page can stand
/// a box of the right height for a message it has never held and read around its id.
///
/// Read from this server's own copy alone (no read of the chat service begins for it). `total`
/// null means the copy may not answer for the view at all (serving off, the account unchecked):
/// the page must not read it as an empty view. See [`crate::channel_layout`].
#[derive(Debug, Serialize, JsonSchema)]
pub struct ChannelLayoutResponse {
    /// The channel, as the request named it.
    pub channel_id: ChannelId,
    /// The view laid out: `main` or `flat`.
    pub view: crate::threads::TimelineView,
    /// How many messages of the view the copy holds; null when it may not answer for the view.
    pub total: Option<u64>,
    /// Whether `total` is every message the view has: the copy's claims cover the view from its
    /// start to its newest message without a hole (and, for Slack's All, every thread's replies
    /// are held). False: older messages, or replies, may exist that the copy has not read.
    pub total_exact: bool,
    /// How many messages of the view are newer than the chunk's first entry: 0 for the newest
    /// chunk. An entry's place from the newest is `newer` plus its index.
    pub newer: u64,
    /// Whether the copy holds messages of the view older than the chunk's last entry.
    pub more_before: bool,
    /// Whether nothing of the view is older than the chunk's last entry: the copy holds no more
    /// and its claims cover the view from its start.
    pub reaches_start: bool,
    /// The copy's newest message of the view as it was read: what the page's live stream carries
    /// on from. Null for an empty view or a refused one.
    pub as_of: Option<ChannelLayoutAsOf>,
    /// The authors the chunk names, each once; `entries.author` indexes into it.
    pub authors: Vec<crate::model::UserId>,
    /// The chunk's messages, newest first, as parallel arrays.
    pub entries: ChannelLayoutEntries,
}

/// The newest message of a view when a [`ChannelLayoutResponse`] was read.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ChannelLayoutAsOf {
    /// Its message id.
    pub newest_id: MessageId,
    /// When this server last saw it, local milliseconds since the Unix epoch.
    pub observed_ms: i64,
}

/// A [`ChannelLayoutResponse`] chunk's messages, newest first, as parallel arrays of one length:
/// index `i` of every array describes the same message.
#[derive(Debug, Default, Serialize, JsonSchema)]
pub struct ChannelLayoutEntries {
    /// Message ids.
    pub ids: Vec<MessageId>,
    /// Creation times, provider milliseconds since the Unix epoch: the first absolute, each after
    /// it the difference from the one before (zero or negative, newest first).
    pub created_ms: Vec<i64>,
    /// The stored body's length in UTF-16 code units (JavaScript's `String.length`).
    pub length_utf16: Vec<u64>,
    /// The stored body's lines: its line breaks plus one.
    pub lines: Vec<u64>,
    /// The author, as an index into the response's `authors`.
    pub author: Vec<u32>,
    /// What each message is, one 16-bit word of flags. Bit 0 long (past the page's fold
    /// threshold), 1 attachments (a file line), 2 root (heads a thread with replies), 3 done
    /// (archived by the reader), 4 partial (only a pushed snippet is held: the length is a lower
    /// bound), 5 bot, 6 noise (this server's noise rules, as every read decides it), 7 blank (the
    /// text is blank by the page's own rule), 8 reacted (a reaction with a count above zero), 9
    /// system (the message stands in one of this server's own infrastructure threads, `#3453`).
    /// Bit 9 was reserved before anyone set it, because a bit added later would
    /// have made an older page refuse the whole layout answer; `#3470` sets it on a shown
    /// system row, and that row carries neither
    /// done nor noise, since system traffic has no read state. Bits 10 to 15 are reserved and
    /// always 0, so no word exceeds 1023.
    #[schemars(inner(range(max = 1023)))]
    pub flags: Vec<u16>,
}

/// One channel's bookmark, read or written: `GET`, `PUT` and `DELETE /api/v1/channels/{id}/bookmark`.
/// `#240 reading-bookmark`.
///
/// A conditional write that lost to a move made elsewhere answers 409 with this same body and an
/// [`ApiErrorBody`]'s two fields beside it, so the page takes where the bookmark is now from the
/// refusal itself.
#[derive(Debug, Serialize, JsonSchema)]
pub struct BookmarkResponse {
    /// The channel, as configured here.
    pub channel: ChannelInfo,
    /// The bookmark as stored after the call.
    pub bookmark: crate::store::Bookmark,
    /// Whether the call changed what is stored: false for a read, a repeat, and a refusal.
    pub changed: bool,
    /// The standing statement that the bookmark is this server's own and marks nothing read.
    pub bookmark_notice: &'static str,
}

/// A post waiting for the owner's confirmation. `#34 voice-chat-write-confirm`.
///
/// Everything the confirmation has to show — the exact text, where it goes, what it answers — and
/// the handle that commits exactly this. The handle is a capability: it is handed only to a
/// write-scope caller of the proposal routes, never to a model, and a commit must restate the
/// channel, text, and reply target it was issued for.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PendingPost {
    /// Correlates this proposal's steps in the access log. Increases with every proposal.
    ///
    /// Within one server process only: a restarted server numbers its proposals from one again.
    /// `instance` says which process numbered this one.
    pub serial: u64,
    /// Which run of this server numbered `serial`: a token minted when the process started, the same
    /// on every answer until it stops. `#270 voice-transcript-markers`. A page that stays open
    /// across a restart sees the serials it has drawn come round again, and tells them apart by this.
    /// Absent from an older server.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instance: String,
    /// The single-use confirmation handle.
    pub handle: String,
    /// The channel it would be posted to.
    pub channel_id: ChannelId,
    /// That channel's name as the owner knows it, alias included.
    pub channel_name: String,
    /// The exact text that would be posted.
    pub text: String,
    /// The start of `text` that this server put there: the owner's tag for what the voice agent
    /// posts (`#303 voice-post-prefix`). `text` begins with exactly this. Absent when nothing was
    /// added — tagging is off — and from an older server. It is his own words, not the agent's, so
    /// a client judging whether the agent's words can be confirmed by voice judges the rest.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prefix: String,
    /// The message it would reply to, when any.
    pub reply_to: Option<MessageId>,
    /// Who wrote the message it would reply to, when this server holds that message. `#269
    /// approval-card-inline`: the card says "replying to Alex", never an id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_author: Option<String>,
    /// The first few words of the message it would reply to, flattened, when this server holds
    /// it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_excerpt: Option<String>,
    /// The name of the thread the message it would reply to is in, when that is a thread this
    /// server has named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_name: Option<String>,
    /// Milliseconds until the handle expires.
    pub expires_in_ms: u64,
}

/// The post waiting for confirmation, or `null` when none is.
///
/// `#270 voice-transcript-markers` adds the post gate's send memory: every message the voice agent
/// posted in the last [`crate::post_gate::SEND_MEMORY_TTL`], however it was approved, published
/// once it settled. A page reads it with `sent_after`, the newest `send_seq` it has seen; without
/// that it gets no sends and waits as it always did.
///
/// The fields this adds are optional in the contract, though this server always sends them, so a
/// page left open across a rollback to an older server still reads the proposal it is shown: a
/// field the contract required would make the page refuse every answer from that server.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PendingPostResponse {
    /// The pending proposal. At most one exists: a new proposal supersedes the old.
    pub proposal: Option<PendingPost>,
    /// Which run of this server answered: see [`PendingPost::instance`]. Its `send_seq` numbers
    /// only go forward within one run; a different run numbers its own, from its clock.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instance: String,
    /// The sends that settled after `sent_after`, oldest first. Absent when there are none, and
    /// whenever the request carried no `sent_after`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sends: Vec<VoiceSend>,
    /// The newest `send_seq` this server has handed out: the page's next `sent_after`. Always sent
    /// by this server; absent only from an older one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sends_through: Option<u64>,
    /// What became of the proposals this server still remembers, oldest first. Absent when none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settled: Vec<ProposalSettled>,
    /// The server's clock, in milliseconds since the Unix epoch, for placing a send's
    /// `begun_at_ms` in a call. Always sent by this server; absent only from an older one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now_ms: Option<i64>,
}

/// One message the voice agent posted, as the send memory publishes it. `#270
/// voice-transcript-markers`.
///
/// The same text and detail a `sent` transcript row records, so a page draws a live card and a
/// restored one with the same code.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct VoiceSend {
    /// The text that went, capped as a transcript row is.
    pub text: String,
    /// Where it went, how it was approved, and what is known to have been posted.
    pub detail: crate::store::SentRecord,
    /// Which run of this server numbered `detail.serial`: see [`PendingPost::instance`]. Not
    /// stored with a transcript row, which names its send by `send_seq` alone.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instance: String,
}

impl VoiceSend {
    /// The send memory's record of one send, as the run `instance` publishes it.
    #[must_use]
    pub fn published(send: crate::post_gate::VoiceSendRecord, instance: &str) -> Self {
        Self {
            text: send.text,
            detail: send.record,
            instance: instance.to_owned(),
        }
    }
}

/// What became of one proposal. `#270 voice-transcript-markers`.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
pub struct ProposalSettled {
    /// The proposal's number.
    pub serial: u64,
    /// What became of it.
    pub fate: crate::post_gate::ProposalFate,
}

/// A confirmed proposal, posted.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CommittedPostResponse {
    /// Which proposal this was.
    pub serial: u64,
    /// The send memory's number for this send, under which the voice page records it. `#270
    /// voice-transcript-markers`. Absent only when the memory was emptied while it was on its way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_seq: Option<u64>,
    /// The FIRST message as the chat service accepted it.
    pub posted: Message,
    /// Every part, in order. One element for a message that fitted.
    pub parts: Vec<Message>,
}

/// The scope of the credential that made a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TokenScope {
    /// May read channel history and summaries.
    Read,
    /// May also post, and may use the write-only conversation routes.
    Write,
}

impl From<crate::auth::Scope> for TokenScope {
    fn from(scope: crate::auth::Scope) -> Self {
        match scope {
            crate::auth::Scope::Read | crate::auth::Scope::TestRead => Self::Read,
            crate::auth::Scope::Write => Self::Write,
        }
    }
}

/// One configured chat provider, as the page needs to know it.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ProviderDescription {
    /// The key channels name this provider by.
    pub key: String,
    /// Human-readable name of the source chat service.
    pub name: String,
    /// Whether this provider accepts pasted links and references when adding a channel.
    pub channel_registration_supported: bool,
    /// Whether this provider can list its channels for browsing.
    pub channel_discovery_supported: bool,
    /// Whether this provider exposes a write-through read cursor.
    pub upstream_read_mark_supported: bool,
    /// Whether this provider can clear its own unread state as this server ingests messages.
    /// `#232 upstream-mark-read`. Sent only when true.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub upstream_clear_supported: bool,
    /// Whether this provider supports channel, thread-list, and flattened timelines.
    pub threading_supported: bool,
    /// Whether a reply to a main-channel message is posted in that message's thread, starting one
    /// when it has none, because this provider has no reply pointer of its own (Slack).
    /// `#252 thread-button-state`. Sent only when true.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replies_in_thread: bool,
    /// Whether this provider has the thread-plus-broadcast concept (`#1165
    /// reply-count-broadcast-only`). Sent only when true.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub broadcast_supported: bool,
    /// Whether this provider posts a message sent again under the same key at most once. Sent
    /// only when true.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub idempotent_posts_supported: bool,
    /// How changes in this provider's channels reach the live stream.
    pub live_delivery: LiveDelivery,
    /// Seconds between this provider's live polls, or `0` when it is not polled.
    pub live_poll_seconds: u64,
    /// The account this server posts as at this provider, when known.
    pub self_author_id: Option<String>,
    /// The owner's own account at this provider, when configured.
    pub owner_author_id: Option<String>,
    /// The accounts the configuration names as this provider's coding agents. `#323
    /// slack-system-bots`. Sent only when there are some.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coding_agent_ids: Vec<String>,
    /// Whether only those, or an account the reader chose in Settings, are drawn as the coding
    /// agent in this provider's channels: see [`ClientConfigResponse::coding_agents_named_only`].
    /// Sent only when true.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub coding_agents_named_only: bool,
}

/// `#3226`: whether push delivery is whole, and what each half is doing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct PushDelivery {
    /// Whether a tail command is configured at all.
    pub tail_configured: bool,
    /// Whether the tail child is running now.
    pub tail_running: bool,
    /// When the stream last delivered a record, if it has since the start.
    pub last_stream_record_ms: Option<i64>,
    /// When a chat bridge's sink last delivered, if one has since the start.
    pub last_bridge_record_ms: Option<i64>,
    /// Seconds between polls, which is how stale a message may be degraded.
    pub poll_seconds: u64,
    /// `#3236`: the tail child's pid while one runs.
    pub tail_pid: Option<u32>,
    /// Its saved stream position.
    pub tail_cursor: Option<u64>,
    /// How many times supervision restarted it, across restarts.
    pub tail_restarts: u64,
    /// Why its last stream ended, in bounded words.
    pub tail_last_error: Option<String>,
    /// Conversations it tails.
    pub tail_conversations: usize,
}

/// How channel changes reach the live stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LiveDelivery {
    /// Live ingestion is off; the stream attaches and delivers nothing.
    Off,
    /// The server polls the chat provider on an interval.
    Poll,
    /// A provider-neutral adapter pushes changes to the ingest route.
    Push,
}

/// The data of a live stream `message` or `message_update` event.
#[derive(Debug, Serialize, JsonSchema)]
pub struct LiveMessageEvent<'a> {
    /// The message as it now stands. UNTRUSTED: written by whoever is in the channel.
    pub message: &'a Message,
    /// Whether it was classified as history — a replay or a catch-up — rather than news. The page
    /// may render such a message but must not announce it to a live conversation.
    pub replayed: bool,
    /// Whether it was published before this stream attached and is re-sent from the replay tail.
    /// Any channel read begun after the stream's response arrived has already seen it. An
    /// adapter's catch-up arriving after the attach is `replayed` but not from the tail: it may be
    /// newer than every read the page has made.
    pub from_tail: bool,
    /// Whether THIS SERVER posted it; the page must not relay these into a live conversation.
    pub self_posted: bool,
    /// The idempotency key of the request this server posted it for, when it had one: the page
    /// that sent it settles its outbox entry by it when the post's own answer was lost. `#468
    /// send-dedupe`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_key: Option<&'a str>,
    /// Standing reminder that the content is third-party text.
    pub untrusted_content_notice: &'static str,
}

/// The data of a live stream `message_delete` event: only the ids, never the removed text.
#[derive(Debug, Serialize, JsonSchema)]
pub struct LiveDeleteEvent {
    /// Channel the message was removed from.
    pub channel_id: ChannelId,
    /// The message that was removed.
    pub message_id: MessageId,
    /// Whether it was classified as history rather than news.
    pub replayed: bool,
    /// Whether it was published before this stream attached; see [`LiveMessageEvent::from_tail`].
    pub from_tail: bool,
    /// When this server observed the removal, on its clock, in Unix milliseconds: a page read that
    /// began before it never brings the message back. `#473 replication-c7-server-versions`, the
    /// replication model's rule 3.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_ms: Option<i64>,
}

/// The data of a live stream `reset` event: the subscriber fell behind the replay tail.
#[derive(Debug, Serialize, JsonSchema)]
pub struct LiveResetEvent {
    /// Events this subscriber missed, or `0` when the count is unknown.
    pub missed: u64,
    /// What the subscriber should do instead of resuming.
    pub detail: &'static str,
}

/// The data of a live stream `older` event: this server's one walk of a view's older history,
/// begun for a step back it could not answer from its own copy, has ended. `#2264
/// vibe-talk-all-view-older-load-stuck`: a page whose step back was answered `older_pending`
/// takes the same step again when `ok` (the rows are now this server's to answer with), and says
/// the fetch failed, offering a retry, when not. It carries no message and no text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct LiveOlderEvent {
    /// Channel whose history was walked.
    pub channel_id: ChannelId,
    /// View the step back was for.
    pub view: crate::threads::TimelineView,
    /// The thread, for a step back in a thread.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// The `before` cursor of the step the walk was begun for.
    pub before: String,
    /// Whether the walk brought what it read; false when it failed or gave up.
    pub ok: bool,
}

/// The data of a live stream `threads` event: an upstream thread-list read begun behind a
/// dated answer landed, and these are its summaries. `#2848 cache-miss-at-once`: a list
/// read the copy could not answer (or could answer only without a way back) is answered
/// at once saying older threads are being read, and this event carries what the behind
/// read brought — summaries and the way back — so the page folds them into its list with
/// no further request. Carried with no `id`, as a settings or older event has none, so it
/// never moves a resume cursor; a page that missed it learns the same list from its next
/// list read, which the copy then answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LiveThreadsEvent {
    /// Channel whose thread list was read.
    pub channel_id: ChannelId,
    /// The summaries the read brought, oldest activity first.
    pub threads: Vec<crate::threads::ThreadSummary>,
    /// The list's way back to older threads, when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_before: Option<String>,
    /// Whether older threads exist past `next_before`.
    pub has_more: bool,
    /// When the read that brought these began, local milliseconds: what the summaries
    /// are as of.
    pub observed_ms: i64,
}

/// A document fetch's recorded failure, said in place over the held copy
/// (`#2852 documents-held-first-paint`): the readable sentence and when
/// the flight failed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DocumentFetchError {
    /// The readable failure sentence (the timeout sentence included).
    pub detail: String,
    /// When the flight failed, in Unix milliseconds.
    pub at_ms: i64,
}

/// The data of a live stream `document` event: a document fetch flight
/// ended (`#2852 documents-held-first-paint`). Published only after the
/// outcome is readable (store, record, flag clear, then this event), so
/// a page told of it finds the outcome on its next read. Carried with
/// no `id`, as a settings or older event has none, so it never moves a
/// resume cursor; a page that missed it learns the same state from its
/// next document read. It carries no content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LiveDocumentEvent {
    /// The document whose flight ended.
    pub key: String,
    /// Whether the flight stored a copy. False with no `fetch_error`
    /// when the document left the index mid-flight: nothing stored,
    /// nothing to serve.
    pub stored: bool,
    /// The stored copy's version, when stored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// When the stored copy was fetched, in Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetched_ms: Option<i64>,
    /// The flight's recorded failure, when it failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetch_error: Option<DocumentFetchError>,
}

/// One message's labels changed from a message menu (`#2279 vibe-talk-post-facto-labels`), on
/// this or another device. Carried on the live streams as SSE event `labels`, with no `id` (as a
/// settings or older event has none), so it never moves a resume cursor. The state is whole,
/// not a delta: a page sets the message's three label fields to these, ignoring an event whose
/// `revision` is older than one it already applied. A page that missed the event learns the same
/// labels from its next read of the message, since every read merges them at serve time.
///
/// The event carries a message id and no system class, and that's deliberate (`#3453`): a stamp
/// here would be a second place the classification could disagree with itself, for an event
/// about labels. `#3470`'s live egress filter looks the id up in the channel's resolved
/// classification itself, and a subscription that didn't ask for system traffic simply never
/// receives the event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LiveLabelsEvent {
    /// The channel the message is in.
    pub channel_id: ChannelId,
    /// The message, by its own id (a thread reply's own id).
    pub message_id: crate::model::MessageId,
    /// [`crate::model::Message::labels`] as served now.
    pub labels: Vec<String>,
    /// [`crate::model::Message::plain_labels`] as served now.
    pub plain_labels: Vec<String>,
    /// [`crate::model::Message::manual_labels`] as served now.
    pub manual_labels: Vec<String>,
    /// Whether `labels` was derived from this server's copy of the message text. False when
    /// the server holds no copy: `labels` then names only the menu-added hashtag labels, and a
    /// page keeps the typed ones it already shows beside them.
    pub derived: bool,
    /// The labels' revision after the change.
    pub revision: i64,
}

/// The data of a live stream `summaries_health` event (`#2722
/// vibe-talk-summaries-health-live-push`): the summariser health standing as
/// `healthz` and the client-config answer report it, whole rather than a delta.
/// Carried on the live streams as SSE event `summaries_health`, with no `id` (as a
/// settings or labels event has none), so it never moves a resume cursor. A page
/// applies it exactly as it applies a client-config answer's warning: `overall`
/// not `ok` shows the banner with `headline`, and `ok` clears it at once, without
/// a re-read or a sign-in. Every stream also carries the current standing at
/// attach, whatever it is, so a page that was away learns it on reattach.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LiveSummariesHealthEvent {
    /// `ok` or `degraded`, as `healthz` reports the summariser.
    pub overall: String,
    /// One line naming the active cause, when degraded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headline: Option<String>,
}

/// `GET /api/v1/channels/{channel_id}/message-labels` (`#2279`): every message of the channel
/// that carries a label added from its menu, each with its labels as served now. The list is
/// COMPLETE for the channel: a page bringing its copies current after a missed event applies each
/// entry, and strips the menu labels from any held message the list does not name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessageLabelsResponse {
    /// The channel.
    pub channel_id: ChannelId,
    /// Every message with a menu label, each as a `labels` event would carry it.
    pub messages: Vec<LiveLabelsEvent>,
    /// The labels' revision this list is at.
    pub revision: i64,
}

/// `POST /api/v1/channels/{channel_id}/rendered-bodies` (`#3510
/// discord-short-links`): the held rows a page wants redrawn, by id alone.
/// Ids and never words, as speech preparation asks, because only this
/// server's own copy may say what a message says. At most 128 ids in one
/// ask; a page holding more candidates asks in chunks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RenderedBodiesRequest {
    /// The messages to redraw. A repeat is answered once.
    pub message_ids: Vec<MessageId>,
}

/// One held row redrawn under what the server knows now (`#3510`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RenderedBody {
    /// The message.
    pub message_id: MessageId,
    /// The words this server's copy holds, which are the words that were
    /// drawn. The page lays the body over a row only when the row still
    /// says exactly this, so an edit either side hasn't seen can't put
    /// one message's HTML over another's text. UNTRUSTED, as `content`
    /// is everywhere.
    pub content: String,
    /// The rendered body, empty when the page should draw plain
    /// paragraphs, exactly as a timeline row carries it.
    pub content_html: String,
    /// The heading read from those words, or null. Always present, so a
    /// redraw can take a heading away as well as give one.
    pub heading: Option<crate::model::Heading>,
}

/// Held rows redrawn from this server's own copy alone (`#3510
/// discord-short-links`), with no upstream call, as an `around` read and
/// the pinned threads are answered. A row the copy doesn't hold is simply
/// absent: the copy is never filled for this request, and the page keeps
/// the row it has without saving its stale HTML as current.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RenderedBodiesResponse {
    /// The channel.
    pub channel_id: ChannelId,
    /// The stamp these bodies were drawn under, captured before any of
    /// them was drawn. A page takes the new stamp only when it agrees
    /// with the one that sent it here, because knowledge that moved again
    /// mid-catch-up means some rows may already be behind.
    pub render_stamp: String,
    /// The rows the copy holds, in the order they were asked for.
    pub bodies: Vec<RenderedBody>,
}

/// `PUT` or `DELETE /api/v1/channels/{channel_id}/message-labels/{message_id}` (`#2279`): the
/// label to add or remove, as the owner typed it (`#kvm`, `merge queue`). The server normalizes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessageLabelRequest {
    /// The label's name. A leading `#` makes it a hashtag label.
    pub name: String,
}

/// The answer to a message-label add or remove (`#2279`): the message's labels after it, the same
/// state the `labels` live event carries to every other page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessageLabelChangeResponse {
    /// The labels now, as the live event carries them.
    pub event: LiveLabelsEvent,
    /// The name as normalized and stored (`#kvm`, `merge queue`).
    pub name: String,
    /// Whether the call changed what is stored.
    pub changed: bool,
    /// For a remove: the label stays because the message text carries it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub text_derived: bool,
    /// The standing statement that labels are this server's own.
    pub labels_notice: &'static str,
}

/// Who spoke a `vibe-talk-v1` transcript line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptRole {
    /// The person on the call.
    User,
    /// The voice agent.
    Assistant,
}

/// A JSON control frame a `vibe-talk-v1` server sends. Audio travels separately, as binary frames
/// of 24 kHz, 16-bit little-endian mono PCM.
///
/// A client ignores a `type` it does not know, so a new frame type is backward compatible; a
/// changed field of a known type is not.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum VibeTalkV1ServerFrame {
    /// The session is ready. Always the first frame.
    SessionStarted {
        /// Whether the agent speaks first. When true, a voice client withholds microphone frames
        /// until the first `turn_complete`. Absent means false.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        greeting: Option<bool>,
        /// Provider session identifier, for connection details only.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        /// The optional client frames this server accepts, by `type`: the bridge's half of the
        /// hello. `#331 resume-on-websocket`.
        ///
        /// `replay` is the only one so far. A client sends an optional frame only to a session
        /// that listed it, because a server that predates one answers it with `error`, which ends
        /// the session. Absent or empty means none; a word a client does not know is ignored.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        capabilities: Vec<String>,
    },
    /// The answer to a `replay` frame: exactly one per `replay`, and not a turn, so no
    /// `turn_complete` follows it. `#331 resume-on-websocket`.
    ReplayAck {
        /// True when the record was handed to the agent as context for what it says next; false
        /// when this session will not use it.
        accepted: bool,
        /// Why it was not accepted, in words, when it was not.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Recognised or generated speech text.
    Transcript {
        /// Who said it.
        role: TranscriptRole,
        /// The words, or the current hypothesis of them.
        text: String,
        /// The turn this text belongs to. A frame without one cannot be matched and is treated as
        /// its own turn.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<u64>,
        /// False for a streaming hypothesis the provider may still correct. Absent means true, so
        /// a provider that only sends finished text needs no change.
        #[serde(default, rename = "final", skip_serializing_if = "Option::is_none")]
        is_final: Option<bool>,
    },
    /// Every accepted prompt, and every closed audio segment, ends with exactly one of these.
    TurnComplete {
        /// The turn that ended.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<u64>,
        /// True when an `interrupt` cut the turn short.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interrupted: Option<bool>,
    },
    /// The provider failed. No `turn_complete` follows, so a client treats this as the end of the
    /// session.
    Error {
        /// What went wrong, in words.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        /// Additional detail, when the provider has any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
}

/// A JSON control frame a `vibe-talk-v1` client sends. Microphone audio travels separately, as
/// binary PCM at the session's input rate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum VibeTalkV1ClientFrame {
    /// Microphone frames follow.
    AudioStart,
    /// The open microphone segment is over; the server answers with `turn_complete`.
    AudioEnd,
    /// One typed turn.
    Prompt {
        /// What the person typed.
        text: String,
    },
    /// Stop the running turn. The server answers with exactly one interrupted `turn_complete`, or
    /// ignores this when nothing is running.
    Interrupt,
    /// End the session.
    Quit,
    /// The written record of an earlier conversation, for the agent to carry on from. `#331
    /// resume-on-websocket`, `#46 conversation-replay`.
    ///
    /// Sent at most once per session, only to a session whose `session_started` listed `replay`
    /// in `capabilities`, and as the client's first frame after it, before `audio_start` or any
    /// `prompt`. The server answers with exactly one `replay_ack`. It is context, not a turn: the
    /// agent is not to answer it or read it back, and nothing about it opens or ends a turn.
    Replay {
        /// The whole payload, exactly as `GET /api/v1/conversations/{id}/replay` renders it and
        /// the hosted backend is sent it: a preamble saying what follows, then the record, fenced
        /// as untrusted text. Within the server's `replay.max_chars` and `replay.max_turns`.
        text: String,
        /// How many lines of the earlier conversation the record holds.
        lines: u32,
        /// How many older lines the budget left out; non-zero means the record is partial, and
        /// `text` says so too.
        dropped: u32,
        /// How many words the lines hold, counting only what was said or sent.
        words: u32,
    },
}

/// The body of `POST /api/v1/channels/{channel_id}/catchup`: one Discuss read.
/// `catchup-side-agent`.
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct CatchupRequest {
    /// The thread to cover, whole; absent or null covers the channel itself.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Which channel view a channel read covers: `"flat"` (the default) or `"main"`.
    /// Ignored for a thread read. The window's size is server configuration, never the
    /// caller's choice.
    #[serde(default)]
    pub view: Option<String>,
    /// Only messages at or after this instant (Unix milliseconds) are covered: the
    /// panel's "last N unread since HH:MM" bound. Absent covers the whole window.
    #[serde(default)]
    pub since_ms: Option<i64>,
    /// `#1843 vibe-talk-discuss-uncovered-messages-line`: only these messages are
    /// covered — the scope's uncovered set, named exactly, which need not be
    /// contiguous. Absent covers the bound's window as `since_ms` shapes it.
    #[serde(default)]
    pub message_ids: Option<Vec<MessageId>>,
}

/// The body of `POST /api/v1/channels/{channel_id}/glossary/lookup`.
/// `#2156 vibe-talk-wtf-glossary-lookup`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct GlossaryLookupRequest {
    /// The words the reader selected (at most 200 characters, 8 words).
    pub selected: String,
    /// The message the selection stands in, when known.
    #[serde(default)]
    pub message_id: Option<String>,
    /// The containing line as rendered, bounded by the server.
    #[serde(default)]
    pub context: Option<String>,
}

/// The source link of one glossary entry, for the popover.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GlossarySourceView {
    /// `message`, `document`, or `link` for an outside definition site.
    pub kind: String,
    /// In-app href, document key or `https` address, as `kind` says.
    pub href: String,
    /// Human label, e.g. `message, Tue 09:51`.
    pub label: String,
}

/// One observed use of a term, as the page shows it.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct GlossaryUseView {
    /// When the message was written, in Unix milliseconds.
    pub at_ms: i64,
    /// The message, linked in-app.
    pub source: GlossarySourceView,
}

/// One dated meaning of a term (`#3456 dated-glossary-definitions`).
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct GlossaryMeaningView {
    /// One-line definition.
    pub definition: String,
    /// The definition site, when one can still be named.
    pub source: Option<GlossarySourceView>,
    /// `reviewed` or `dynamic`.
    pub origin: String,
    /// Where the interval starts, in Unix milliseconds. Absent for a
    /// reviewed entry, which stands at every date.
    pub from_ms: Option<i64>,
    /// The date an answer named, `YYYY-MM-DD`, where the interval
    /// starts there. Shown as written.
    pub from_date: Option<String>,
    /// Whether `from_ms` is a definition date rather than the instant
    /// recording started.
    pub start_known: bool,
    /// Where the next meaning takes over, where one does.
    pub until_ms: Option<i64>,
    /// The next meaning's named date, where its interval starts there.
    pub until_date: Option<String>,
    /// Whether `until_ms` is the next meaning's definition date rather
    /// than the instant a clamped replacement was recorded, so the
    /// page doesn't call a recording a redefinition.
    // Required on purpose, although the page defends its absence: this
    // schema describes what a sender emits, this server always emits
    // it, and making it optional would be a protocol change to describe
    // an older server the page reads with plain `api` rather than
    // through these validators. The cost is that a validator built from
    // this schema refuses that older server's meanings.
    pub until_known: bool,
    /// Terms this meaning's own text depends on.
    pub dependencies: Vec<String>,
    /// Observed uses inside this interval. Endpoints per Daily run,
    /// so this counts observations, never every message.
    pub uses: usize,
}

/// A proposed redefinition nobody has decided.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct GlossaryProposalView {
    /// The proposed meaning, where a signal carried one.
    pub definition: Option<String>,
    /// The site it rests on.
    pub source: Option<GlossarySourceView>,
    /// Why it was proposed, strongest first.
    pub signals: Vec<String>,
    /// Whether a person has to decide it.
    pub requires_person: bool,
}

/// One dependency the server checked for a definition
/// (`#3462 wtf-grounding-page`).
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct GlossaryDependencyView {
    /// The term the definition leans on, as written.
    pub term: String,
    /// `grounded`, `dangling` or `unattempted`. A checked term can
    /// still read unattempted where the bound left its own
    /// dependencies unchecked.
    pub status: String,
    /// Why it dangles or wasn't finished: `no_definition`, `cycle`,
    /// `missing_dependency`, `inaccessible_source` or
    /// `closure_bound`. Absent where it holds.
    pub reason: Option<String>,
    /// `reviewed` or `dynamic`, where a definition stands.
    pub origin: Option<String>,
    /// Its one-line definition, where one stands, so the row opens
    /// in place without another request.
    pub definition: Option<String>,
    /// Its source, where the definition names one. The row's status
    /// says whether the server could still link it; a message the
    /// disposable cache dropped may still open upstream, so the
    /// address isn't thrown away with the verdict.
    pub source: Option<GlossarySourceView>,
    /// One for a term the definition itself names, and so on.
    pub depth: usize,
}

/// Whether a definition's dependencies hold, checked by the server
/// over a bounded closure (`#3462 wtf-grounding-page`).
///
/// The page can't rebuild this: a term nobody defined isn't in the
/// term list at all, and which meaning of a dependency stood depends
/// on the instant being asked about. `grounded` means no registered
/// or answer-named term is left in the closure, which still
/// undercounts pidgin nobody has registered yet.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct GlossaryGroundingView {
    /// `grounded`, `dangling` or `unattempted`. A proven dangling
    /// dependency decides the verdict even where the bound left
    /// other work unchecked, because checking more couldn't close
    /// that one; only an otherwise-clean closure reads unattempted.
    pub status: String,
    /// Why it dangles or wasn't finished, in the dependency rows'
    /// vocabulary. Absent where it holds.
    pub reason: Option<String>,
    /// Dependencies checked, direct ones first and each once, at
    /// most the server's bound of them.
    pub dependencies: Vec<GlossaryDependencyView>,
    /// Distinct dependencies the walk reached the name of and the
    /// bound left unchecked. Their own dependencies weren't read,
    /// so this is the known remainder rather than everything more
    /// checking would have found.
    pub unattempted: usize,
    /// The instant the meanings were selected at, in Unix
    /// milliseconds, where a dated check asked for one. Absent for
    /// the standing glossary. Source links are checked now either
    /// way, since the cache can't say what it held then.
    pub at_ms: Option<i64>,
}

/// One known glossary term as served to the page.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct GlossaryTermView {
    /// The term as displayed.
    pub term: String,
    /// The standing one-line definition.
    pub definition: String,
    /// The standing meaning's source, when it has one.
    pub source: Option<GlossarySourceView>,
    /// `reviewed` (committed or per-channel file) or `dynamic` (WTF-learned).
    pub origin: String,
    /// Only the exact case links in message text.
    pub case_sensitive: bool,
    /// Every dated meaning, oldest first, the standing one last. A
    /// reviewed term carries exactly one, undated, because reviewed
    /// wins at every date.
    pub meanings: Vec<GlossaryMeaningView>,
    /// Proposed redefinitions awaiting a decision. A proposal is
    /// never a meaning, so it stands beside them rather than in them.
    pub proposals: Vec<GlossaryProposalView>,
    /// The first use this server observed in this channel.
    pub first_seen: Option<GlossaryUseView>,
    /// The latest use this server observed in this channel.
    pub latest_seen: Option<GlossaryUseView>,
    /// Whether the standing meaning's dependencies hold (`#3462`).
    /// A term whose source moved, or whose definition leans on a
    /// term nobody defined, still serves — the reader may want its
    /// history, or to delete it — but it doesn't serve as known:
    /// this is what the link in a message, the popover and the
    /// glossary panel read before saying anything about it. An
    /// earlier meaning's verdict isn't in here, because which
    /// meaning of a dependency stood changes inside an interval;
    /// the grounding route answers for one instant.
    pub grounding: GlossaryGroundingView,
}

/// The answer of one WTF lookup.
#[derive(Debug, Serialize, JsonSchema)]
pub struct GlossaryLookupResponse {
    /// `found`, `not_found`, `evidence` for a retrieval probe, or
    /// `unattempted` where the model budget ran out first. The last
    /// one isn't a miss: it says nothing about whether a definition
    /// stands (`#3462`; it used to travel as `not_found`).
    pub state: String,
    /// The chosen logical term (may be shorter than the selection).
    pub term: String,
    /// The one-line definition, when found.
    pub definition: Option<String>,
    /// The best source link, when found.
    pub source: Option<GlossarySourceView>,
    /// True when an existing entry answered with no model call.
    pub cached: bool,
    /// True when this press persisted a new dynamic entry.
    pub saved: bool,
    /// Why nothing was found, when `state` is `not_found`.
    pub reason: Option<String>,
    /// Whether the found definition's dependencies hold (`#3462`).
    /// The press checks a bounded closure over the glossary as it
    /// stands, the definition it just filed included, and spends no
    /// model call on a dependency: the selected term comes back as
    /// soon as it's sourced, with what its words lean on said beside
    /// it rather than a one-step result reading as understood.
    /// Absent where nothing was found.
    pub grounding: Option<GlossaryGroundingView>,
}

/// The answer of `GET /api/v1/channels/{channel_id}/glossary/grounding`:
/// whether one term's dependencies held at one instant (`#3462`).
#[derive(Debug, Serialize, JsonSchema)]
pub struct GlossaryGroundingResponse {
    /// The term as displayed.
    pub term: String,
    /// The bounded closure, with the instant its meanings were
    /// selected at.
    pub grounding: GlossaryGroundingView,
}

/// One term a Daily run couldn't call understood (`#3457
/// understanding-metric-report`), as the authenticated drill-down
/// names it. The daily page's export carries none of this: a rate
/// says there's a problem, and these names are for the person who
/// has to fix it, behind the page's own credential.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct GlossaryUnderstandingTermView {
    /// The term as the run met it.
    pub term: String,
    /// Occurrences in the bodies the model was shown.
    pub occurrences: usize,
    /// Whether the model itself reported it unknown.
    pub unknown: bool,
    /// `reviewed` or `learned`, where a definition stands.
    pub origin: Option<String>,
    /// The metric's exact status: `reported_unknown_defined`,
    /// `dangling`, `capped`, `ineligible` or
    /// `unmeasured_no_unknown_heading`.
    pub status: String,
    /// Why it dangles, where it does.
    pub reason: Option<String>,
    /// Whether the warm-up the model saw carried it. Absent from a
    /// record an older build wrote, which didn't say.
    pub in_warmup: Option<bool>,
}

/// One Daily run in the drill-down.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct GlossaryUnderstandingRunView {
    /// ET day the period ended on, `YYYY-MM-DD`.
    pub day: String,
    /// Period start, Unix milliseconds.
    pub period_start_ms: i64,
    /// Period end, Unix milliseconds.
    pub period_end_ms: i64,
    /// `summarised`, `empty`, `quiet_unproven` or `other`.
    pub outcome: String,
    /// A fetch or chunk bound cut the period.
    pub truncated: bool,
    /// `reported`, `capped`, `unreported` or `not_applicable`.
    pub measurement: String,
    /// `summary` or `merge`, where a summary stood.
    pub unknowns_source: String,
    /// Extractor the run was counted under.
    pub extractor: String,
    /// Who answered the run's model calls, by role where they
    /// differed (`#3457`). A record that predates attribution reads
    /// as unattributed beside its configured model, because nobody
    /// can reconstruct the winner from it.
    pub attribution: String,
    /// Bodies the model was shown.
    pub shown_messages: usize,
    /// Unknown terms the run kept, meaningful only where it reported.
    pub unknown_terms: usize,
    /// Candidates the run judged, grounded ones included.
    pub candidates: usize,
    /// Terms that need attention, bounded. Grounded terms aren't
    /// here; the glossary list beside this section carries them.
    pub terms: Vec<GlossaryUnderstandingTermView>,
    /// Attention terms past the bound, counted rather than dropped
    /// in silence.
    pub terms_omitted: usize,
}

/// The answer of `GET
/// /api/v1/channels/{channel_id}/glossary/understanding`: what this
/// channel's recent Daily runs couldn't understand, newest first
/// (`#3457`). Write scope, like the Discuss record itself, because
/// these are the channel's own unknown words rather than definitions
/// already served at read scope.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct GlossaryUnderstandingResponse {
    /// ET days the window covers.
    pub days: u32,
    /// Runs in the window, newest first. Empty is no Daily run, not
    /// a week everything was understood.
    pub runs: Vec<GlossaryUnderstandingRunView>,
    /// Record lines that didn't parse.
    pub torn_lines: usize,
}

/// The answer of `GET /api/v1/glossary/terms`: every term the page links.
#[derive(Debug, Serialize, JsonSchema)]
pub struct GlossaryTermsResponse {
    /// Known terms, reviewed first, then dynamic, each once by identity.
    pub terms: Vec<GlossaryTermView>,
}

/// One unread message in a Discuss preview, for the panel's N/since choice.
/// `discuss-summarize-button`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CatchupUnreadRef {
    /// The message.
    pub id: MessageId,
    /// When it was created, in Unix milliseconds, when that can be read.
    pub at_ms: Option<i64>,
    /// `"HH:MM · author"`, as the message itself carries it.
    pub label: String,
}

/// The shape of one Discuss scope before any model is asked: what a Summarize press
/// would cover. `discuss-summarize-button`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CatchupPreview {
    /// The channel read, as configured here.
    pub channel: ChannelInfo,
    /// The thread covered, or null for a channel read.
    pub thread_id: Option<String>,
    /// The view covered: `"flat"` or `"main"` for a channel read, `"thread"` for one.
    pub view: String,
    /// What the cached window holds.
    pub window: CatchupWindow,
    /// Every unread message in the window, oldest first: the set N and HH:MM choose over.
    pub unread: Vec<CatchupUnreadRef>,
    /// Whether one missing thread page is being fetched behind this held
    /// answer (`#3202 vibe-talk-discuss-preview-cache-only`): a bounded,
    /// backed-off re-preview may hold more. Preview-only — no model answer
    /// is pending. Absent when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fetch_pending: bool,
}

/// What one Discuss read covered. `catchup-side-agent`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct CatchupWindow {
    /// Messages in the window the model was shown.
    pub count: usize,
    /// How many of them were unread.
    pub unread_count: usize,
    /// How many of them were read.
    pub read_count: usize,
    /// The window's oldest message, when it has one.
    pub from_id: Option<MessageId>,
    /// The window's newest message, when it has one.
    pub through_id: Option<MessageId>,
    /// Whether a walk bound cut the window short of what was asked for.
    pub truncated: bool,
    /// Messages the owner's noise rules call read, hidden from the window and counted here.
    pub noise_hidden: usize,
    /// System messages inside the window's bounds, excluded and counted
    /// here (`#3453`). Discuss leaves infrastructure out even when the page
    /// is showing it, so the window says how much it left out rather than
    /// looking like a quieter channel than it was. Bounds-aware and counted
    /// before any message limit, unlike `noise_hidden`, which counts the
    /// whole walk (`#3467` fills it; a delta-only window carries none,
    /// as it carries no noise count). Absent when none, and from a saved
    /// record an older server wrote.
    #[serde(default, skip_serializing_if = "usize_is_zero")]
    pub system_hidden: usize,
    /// Whether filling a thread's missing older pages stopped on a refused or
    /// failed read (`#1761`): the window covers only what is held, and
    /// `truncated` says older messages exist outside it. Absent when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fetch_blocked: bool,
}

/// One unread message a Discuss answer covers, for the panel's footer list.
/// `catchup-side-agent`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct CatchupFooterLink {
    /// The message.
    pub id: MessageId,
    /// `"HH:MM · author"`, as the message itself carries it.
    pub label: String,
    /// The thread the message belongs to, when it belongs to one.
    pub thread_id: Option<String>,
}

/// How one Discuss read spent its time, and on how much text. `catchup-side-agent`.
///
/// Token counts and a first-token time are null unless a backend really reports them; they
/// are never estimated.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct CatchupStamp {
    /// Fetching the window and building the context, in milliseconds.
    pub context_ms: u64,
    /// The one model call, in milliseconds.
    pub model_ms: u64,
    /// Time to the first token, when the backend streams and reports it.
    pub first_token_ms: Option<u64>,
    /// The whole request, in milliseconds.
    pub total_ms: u64,
    /// Input tokens, when the backend reports them.
    pub input_tokens: Option<u64>,
    /// Output tokens, when the backend reports them.
    pub output_tokens: Option<u64>,
    /// Characters shown to the model: system prompt and context together.
    pub input_chars: usize,
    /// Characters in the answer.
    pub output_chars: usize,
    /// Terms the answer's debugging section said it did not understand, counted by
    /// the server; the terms themselves are the response's `unknown_terms`.
    pub unknown_term_count: usize,
}

/// One Discuss answer: the model text, and exactly what it covers. `catchup-side-agent`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CatchupResponse {
    /// The channel read, as configured here.
    pub channel: ChannelInfo,
    /// The thread covered, or null for a channel read.
    pub thread_id: Option<String>,
    /// The view covered: `"flat"` or `"main"` for a channel read.
    pub view: String,
    /// What the read covered.
    pub window: CatchupWindow,
    /// Exactly the unread ids the model was shown, oldest first.
    pub unread_ids: Vec<MessageId>,
    /// The subset of `unread_ids` a dismissal can name, for the footer's mark-read act.
    pub markable_ids: Vec<MessageId>,
    /// One link per unread message covered, oldest first.
    pub footer_links: Vec<CatchupFooterLink>,
    /// The messages the answer actually cited, in first-citation order: a validated
    /// subset of `unread_ids`, computed by the server from the answer's citations.
    /// The panel's "Other messages processed" footer lists `footer_links` outside
    /// this set; absent from an older server, which cited nothing it could name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cited_ids: Vec<MessageId>,
    /// The latest incremental Update's cited ids (`#1388` landing 2), drawn
    /// green by the page until read or the next Update; absent otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fresh_ids: Vec<MessageId>,
    /// The model's answer, shaped by the server: citations checked against the ids
    /// it was shown and replaced inline by `(HH:MM)` deep links, bare issue numbers
    /// linked. Model text only: the footer is structured, above.
    pub text: String,
    /// `text` rendered to sanitized HTML the way a message body is, for a panel
    /// that draws markup; empty when drawing `text` plain is the same thing.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text_html: String,
    /// The terms the answer's debugging section said it did not understand, parsed
    /// and counted by the server (`stamp.unknown_term_count`); the panel draws
    /// them collapsed. Absent from an older server, and when there are none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknown_terms: Vec<String>,
    /// Which backend wrote the standing text, said out loud so a page can never imply a model it
    /// did not get. Empty where the server wrote the words itself and called no model (`#3457`).
    pub backend: String,
    /// The wire dialect that call spoke, where its backend has one: `anthropic` or `vertex` on
    /// `messages_api` (`#3457`). Absent elsewhere, and absent from an answer an older server
    /// gave, whose dialect nobody recorded — a page mustn't call that one Anthropic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialect: Option<String>,
    /// The model that answered, empty where its backend named none.
    pub model: String,
    /// How the read spent its time.
    pub stamp: CatchupStamp,
}

/// One saved Discuss summary: the top of a record (`discuss-transcript-persist`).
/// Kept whole so a reopen draws exactly what was answered, with no model call.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct DiscussSummary {
    /// The view covered: `"flat"`, `"main"` or `"thread"`.
    pub view: String,
    /// The read's bound, when the panel chose one (Unix milliseconds).
    pub since_ms: Option<i64>,
    /// What the read covered.
    pub window: CatchupWindow,
    /// Every processed unread id, oldest first (the summary's covered set).
    pub covered_ids: Vec<MessageId>,
    /// The cited subset of `covered_ids`, first-citation order.
    pub cited_ids: Vec<MessageId>,
    /// Exact citation addresses the server shaped into `text`. Update trusts
    /// these recorded addresses when it re-renders merged sections; it never
    /// parses addresses back out of model prose. Absent in legacy records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cited_addresses: Option<Vec<String>>,
    /// The latest incremental Update's cited ids (`#1388` landing 2): the page
    /// draws their bullets/sections green until read or the next Update.
    /// Absent in records saved before the field existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fresh_ids: Vec<MessageId>,
    /// The subset of `covered_ids` a dismissal can name.
    pub markable_ids: Vec<MessageId>,
    /// One link per covered message, oldest first.
    pub footer_links: Vec<CatchupFooterLink>,
    /// The answer's shaped text.
    pub text: String,
    /// The answer's sanitized render; empty when plain is the same.
    pub text_html: String,
    /// Terms the answer said it did not understand.
    pub unknown_terms: Vec<String>,
    /// Which backend wrote the standing text.
    pub backend: String,
    /// The wire dialect that call spoke, where its backend has one (`#3457`). Absent in records
    /// saved before the field existed, whose `messages_api` therefore names no provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialect: Option<String>,
    /// The model that answered, empty where its backend named none.
    pub model: String,
    /// How the read spent its time.
    pub stamp: CatchupStamp,
    /// When the summary was made, in Unix milliseconds.
    pub created_ms: i64,
}

/// One follow-up turn in a Discuss timeline (`discuss-transcript-persist`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct DiscussTurn {
    /// Who spoke: `"you"` or `"agent"`.
    pub speaker: String,
    /// The turn's text.
    pub text: String,
    /// The turn's sanitized render; empty when plain is the same.
    pub text_html: String,
    /// When it was said, in Unix milliseconds.
    pub at_ms: i64,
}

/// One entry under a record's current summary: a follow-up turn, or a superseded
/// summary kept collapsed. `discuss-transcript-persist`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DiscussEntry {
    /// A summary a newer one replaced.
    Summary {
        /// The superseded summary, whole.
        summary: Box<DiscussSummary>,
    },
    /// One follow-up turn.
    Turn {
        /// The turn.
        turn: DiscussTurn,
    },
}

/// A channel/thread's whole Discuss record (`discuss-transcript-persist`): the
/// most recent summary on top, the discussion timeline under it.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct DiscussRecord {
    /// The most recent summary, when one has been made.
    pub current_summary: Option<DiscussSummary>,
    /// Follow-up turns and superseded summaries, oldest first.
    pub timeline: Vec<DiscussEntry>,
}

/// How a saved summary has gone stale (`discuss-summary-staleness-update`, banner
/// only): computed from its covered ids against the cache's current read state.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct CatchupStaleness {
    /// Unread now that the summary did not cover.
    pub new_unread: usize,
    /// Covered messages read since the summary was made.
    pub marked_read: usize,
}

/// What `GET …/catchup/record` answers: whether a record exists, and it when so.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CatchupRecordResponse {
    /// Whether this scope has a saved record.
    pub exists: bool,
    /// The thread covered, or null for a channel record.
    pub thread_id: Option<String>,
    /// The current summary, when one has been made.
    pub current_summary: Option<DiscussSummary>,
    /// The timeline under it, oldest first.
    pub timeline: Vec<DiscussEntry>,
    /// The summary's staleness, when one is saved (banner only; no model spent).
    pub staleness: Option<CatchupStaleness>,
}

/// The body of `POST /api/v1/channels/{id}/catchup/update`: one incremental
/// Update (`#1388` landing 2) over only the messages new since the saved
/// summary. Names the scope, as the read's body does.
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct CatchupUpdateRequest {
    /// The thread whose record this updates; absent updates the channel's.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Which channel view the scope covers: `"flat"` (the default) or `"main"`.
    #[serde(default)]
    pub view: Option<String>,
}

/// The body of `POST /api/v1/channels/{id}/catchup/messages`: one follow-up question.
/// `discuss-followup-composer`.
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct CatchupFollowupRequest {
    /// The thread whose record this continues; absent continues the channel's.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// The question, as typed.
    pub text: String,
}

/// What a follow-up answers: the two turns it appended. `discuss-followup-composer`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CatchupFollowupResponse {
    /// The owner's turn, as saved.
    pub you: DiscussTurn,
    /// The agent's turn, as saved.
    pub agent: DiscussTurn,
    /// How the call spent its time.
    pub stamp: CatchupStamp,
}

/// Which composer a synced draft belongs to. `#1840 vibe-talk-draft-sync-across-devices`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DraftScope {
    /// The channel/thread message box.
    #[default]
    Main,
    /// The Discuss follow-up box for the same channel/thread.
    Discuss,
}

impl DraftScope {
    /// The stored name of this scope.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Discuss => "discuss",
        }
    }

    /// The scope stored under `name`, when it is one.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "main" => Some(Self::Main),
            "discuss" => Some(Self::Discuss),
            _ => None,
        }
    }
}

/// One person a draft's writer picked to mention (`#2859
/// vibe-talk-composer-at-autocomplete`): the account a mention of them names, and their name as
/// the box shows it. The pick rides with the draft so the device that continues it still sends
/// the mention its writer chose.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DraftMention {
    /// The mentioned account's id, exactly as it appears inside `<@…>` when the draft is sent.
    pub id: String,
    /// Its display name as the box shows it, one line of plain text. UNTRUSTED: chosen by the person it names.
    pub name: String,
}

/// One synced composer draft: the owner's unsent words for one channel/thread
/// scope, last written by one device. `#1840 vibe-talk-draft-sync-across-devices`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ComposerDraft {
    /// The channel the draft belongs to.
    pub channel_id: String,
    /// The thread the draft belongs to; empty for the channel itself.
    pub thread_id: String,
    /// Which composer the draft belongs to.
    pub scope: DraftScope,
    /// The unsent words, exactly as typed.
    pub text: String,
    /// The people the writer picked to mention, in the order they were picked. EMPTY for none,
    /// and absent from an older server means the same.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentions: Vec<DraftMention>,
    /// The device that last wrote the draft.
    pub device_id: String,
    /// The writing device's coarse label, for the continue offer.
    pub device_label: String,
    /// When the server took this write, on the server's clock.
    pub updated_ms: i64,
    /// How many accepted writes this scope has taken; grows every write.
    pub version: i64,
}

/// What `GET /api/v1/channels/{id}/drafts` answers. `#1840`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ComposerDrafts {
    /// Every live draft in the channel, oldest first.
    pub drafts: Vec<ComposerDraft>,
}

/// The body of `PUT /api/v1/channels/{id}/drafts`. `#1840`.
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct PutComposerDraftRequest {
    /// The thread the draft belongs to; absent is the channel itself.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Which composer the draft belongs to.
    pub scope: DraftScope,
    /// The unsent words; empty clears the draft.
    pub text: String,
    /// The people the writer picked to mention (`#2859`); absent is none.
    #[serde(default)]
    pub mentions: Vec<DraftMention>,
    /// The writing device's stable id.
    pub device_id: String,
    /// The writing device's coarse label.
    pub device_label: String,
    /// The version the writer last saw, when it saw one.
    #[serde(default)]
    pub base_version: Option<i64>,
}

/// What `PUT /api/v1/channels/{id}/drafts` answers. `#1840`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PutComposerDraftResponse {
    /// The draft as now stored; absent when the write cleared it.
    pub draft: Option<ComposerDraft>,
    /// The draft this write replaced, when it held different words.
    pub replaced: Option<ComposerDraft>,
}

/// The body of `DELETE /api/v1/channels/{id}/drafts`. `#1840`.
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct DeleteComposerDraftRequest {
    /// The thread the draft belongs to; absent is the channel itself.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Which composer the draft belongs to.
    pub scope: DraftScope,
}

/// Every root of the contract: each value that crosses a boundary on its own, by the name the
/// generated code gives it.
///
/// The order is the document's order, so keep it stable; a type reachable only through another
/// root still appears under `$defs` without being listed here.
fn roots(generator: &mut schemars::SchemaGenerator) -> Vec<schemars::Schema> {
    vec![
        generator.subschema_for::<ApiErrorBody>(),
        generator.subschema_for::<ClientConfigResponse>(),
        generator.subschema_for::<crate::conversation::VoiceSession>(),
        generator.subschema_for::<TimelineResponse>(),
        generator.subschema_for::<PendingPostResponse>(),
        generator.subschema_for::<CommittedPostResponse>(),
        generator.subschema_for::<LiveMessageEvent<'static>>(),
        generator.subschema_for::<LiveDeleteEvent>(),
        generator.subschema_for::<LiveResetEvent>(),
        generator.subschema_for::<VibeTalkV1ServerFrame>(),
        generator.subschema_for::<VibeTalkV1ClientFrame>(),
        // Not bodies on their own, but rows the page keeps in device storage and reads back
        // across a reload, so they need their own validators.
        generator.subschema_for::<Message>(),
        generator.subschema_for::<crate::threads::ThreadSummary>(),
        // `#206 pin-message`. Appended, so the roots before them keep their places.
        generator.subschema_for::<PinsResponse>(),
        generator.subschema_for::<ThreadPinsResponse>(),
        generator.subschema_for::<ThreadPinChangeResponse>(),
        generator.subschema_for::<PinChangeResponse>(),
        // `#232 upstream-mark-read`. Appended, for the same reason.
        generator.subschema_for::<UpstreamClearState>(),
        // `#240 reading-bookmark`. Appended, for the same reason.
        generator.subschema_for::<BookmarkResponse>(),
        // `#253 upstream-clear-polish`. Appended, for the same reason.
        generator.subschema_for::<UpstreamClearNowResponse>(),
        // `#264 voice-send-approval`. Appended, for the same reason.
        generator.subschema_for::<VoiceSettings>(),
        // `#208 persistent-cache`. Appended, for the same reason.
        generator.subschema_for::<MessagesResponse>(),
        // `#272 voice-agent-instructions`. Appended, for the same reason.
        generator.subschema_for::<VoicePromptSettings>(),
        // `#303 voice-post-prefix`. Appended, for the same reason.
        generator.subschema_for::<VoicePostPrefix>(),
        // `#208 persistent-cache`: the owner's switch and what it answers. Appended, for the same
        // reason.
        generator.subschema_for::<MessageCacheStatus>(),
        generator.subschema_for::<MessageCacheRequest>(),
        // `#457 settings-server-side`. Appended, for the same reason.
        generator.subschema_for::<ClientSettings>(),
        // `#602 history-settings-and-limits`. Appended, for the same reason.
        generator.subschema_for::<ChannelHistoryState>(),
        generator.subschema_for::<HistoryModeRequest>(),
        // `#605 server-side-search`. Appended, for the same reason.
        generator.subschema_for::<SearchResponse>(),
        // `catchup-side-agent`. Appended, for the same reason.
        generator.subschema_for::<CatchupRequest>(),
        generator.subschema_for::<CatchupResponse>(),
        generator.subschema_for::<CatchupPreview>(),
        generator.subschema_for::<CatchupRecordResponse>(),
        generator.subschema_for::<CatchupFollowupRequest>(),
        generator.subschema_for::<CatchupFollowupResponse>(),
        // `#1388` landing 2. Appended, for the same reason.
        generator.subschema_for::<CatchupUpdateRequest>(),
        // `#1608 agent-transcripts-timeline`. Appended, for the same reason.
        generator.subschema_for::<TranscriptsResponse>(),
        // `#1825 vibe-talk-hashtag-labels`. Appended, for the same reason.
        generator.subschema_for::<LabelsResponse>(),
        generator.subschema_for::<LabelGroupsResponse>(),
        generator.subschema_for::<LabelGroupRequest>(),
        // `#1840 vibe-talk-draft-sync-across-devices`. Appended, for the same reason.
        generator.subschema_for::<ComposerDrafts>(),
        generator.subschema_for::<PutComposerDraftRequest>(),
        generator.subschema_for::<PutComposerDraftResponse>(),
        generator.subschema_for::<DeleteComposerDraftRequest>(),
        // `#2264 vibe-talk-all-view-older-load-stuck`. Appended, for the same reason.
        generator.subschema_for::<LiveOlderEvent>(),
        // `#2279 vibe-talk-post-facto-labels`. Appended, for the same reason.
        generator.subschema_for::<LiveLabelsEvent>(),
        generator.subschema_for::<MessageLabelRequest>(),
        generator.subschema_for::<MessageLabelChangeResponse>(),
        generator.subschema_for::<MessageLabelsResponse>(),
        // `#2385 vibe-talk-thread-open-layout-first`. Appended, for the same reason.
        generator.subschema_for::<ThreadLayoutResponse>(),
        // `#2426` R5a. Appended, for the same reason.
        generator.subschema_for::<ChannelLayoutResponse>(),
        // `#2722 vibe-talk-summaries-health-live-push`. Appended, for the same reason.
        generator.subschema_for::<LiveSummariesHealthEvent>(),
        // `#2919 thread-picker-pinned-paging`. Appended, for the same reason.
        generator.subschema_for::<PinnedThreadsResponse>(),
        // `#2927 goto-message`. Appended, for the same reason.
        generator.subschema_for::<ShortRefResponse>(),
        // `#2848 cache-miss-at-once`. Appended, for the same reason.
        generator.subschema_for::<LiveThreadsEvent>(),
        // `#2870 vibe-talk-mention-people-read`. Appended, for the same reason.
        generator.subschema_for::<MentionPeopleResponse>(),
        // `#2852 documents-held-first-paint`. Appended, for the same reason.
        generator.subschema_for::<LiveDocumentEvent>(),
        generator.subschema_for::<DocumentFetchError>(),
        // `#3510 discord-short-links`. Appended, for the same reason.
        generator.subschema_for::<RenderedBodiesRequest>(),
        generator.subschema_for::<RenderedBodiesResponse>(),
        // `#3462 wtf-grounding-page`. The glossary's bodies were never
        // roots, so the schema said nothing about what the page reads
        // here and a field could move without a reviewable diff.
        generator.subschema_for::<GlossaryLookupRequest>(),
        generator.subschema_for::<GlossaryLookupResponse>(),
        generator.subschema_for::<GlossaryTermsResponse>(),
        generator.subschema_for::<GlossaryGroundingResponse>(),
        // `#3457 understanding-metric-report`: the authenticated
        // drill-down behind the daily page's aggregate.
        generator.subschema_for::<GlossaryUnderstandingResponse>(),
    ]
}

/// The whole contract as one JSON Schema (draft 2020-12) document.
///
/// Its `anyOf` lists the roots — the values that cross a boundary on their own — and `$defs`
/// holds every named type any of them reaches. Deterministic: `serde_json` keeps object keys
/// sorted, and nothing here depends on iteration order.
#[must_use]
pub fn schema_document() -> serde_json::Value {
    let mut generator = SchemaSettings::draft2020_12()
        .for_serialize()
        .into_generator();
    let any_of = roots(&mut generator);
    let definitions = generator.take_definitions(true);
    serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://github.com/rrnewton/agent-utils/vibe-talk/contract/vibe-talk.schema.json",
        "title": "vibe-talk wire contract",
        "description": "Generated from vibe-talk/src/contract.rs by `make -C vibe-talk contract`. Do not edit.",
        "anyOf": any_of,
        "$defs": definitions,
    })
}

/// [`schema_document`] exactly as it is checked in: pretty-printed, with a trailing newline.
#[must_use]
pub fn schema_text() -> String {
    let mut text =
        serde_json::to_string_pretty(&schema_document()).expect("a JSON value always serializes");
    text.push('\n');
    text
}
