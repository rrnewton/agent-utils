//! The checked-in wire contract matches the Rust types that produce it.
//!
//! `contract/vibe-talk.schema.json` is generated from `src/contract.rs`, and the browser's
//! declarations and validators are generated from that schema. These tests fail when either the
//! schema or the sample payloads beside it are stale, so a change to a wire type cannot land
//! without the reviewable diff it implies. Running these tests with
//! `VIBE_TALK_UPDATE_CONTRACT=1` rewrites both, and `node contract/generate.mjs` then
//! regenerates the browser files; there's no Make target for either step.
//!
//! The samples are serialized by the real types, so `tests/js/contract.test.mjs` can prove the
//! generated validators accept exactly what this server sends — every union variant, and every
//! optional field both present and omitted.

use std::path::PathBuf;

use serde_json::{json, Value};
use vibe_talk::contract::{
    ApiErrorBody, BookmarkResponse, CatchupFollowupRequest, CatchupFollowupResponse,
    CatchupFooterLink, CatchupPreview, CatchupRecordResponse, CatchupRequest, CatchupResponse,
    CatchupStamp, CatchupUnreadRef, CatchupUpdateRequest, CatchupWindow, ClientConfigResponse,
    ClientSettings, CommittedPostResponse, ComposerDraft, ComposerDrafts,
    DeleteComposerDraftRequest, DocumentFetchError, DraftMention, DraftScope, LabelCount,
    LabelGroupRequest, LabelGroupsResponse, LabelsResponse, LiveDeleteEvent, LiveDelivery,
    LiveDocumentEvent, LiveLabelsEvent, LiveMessageEvent, LiveOlderEvent, LiveResetEvent,
    LiveSummariesHealthEvent, LiveThreadsEvent, MentionPeopleResponse, MentionPerson,
    MessageCacheHistory, MessageCacheRequest, MessageCacheStatus, MessageLabelChangeResponse,
    MessageLabelRequest, MessageLabelsResponse, MessagesResponse, NoiseRules, PendingPost,
    PendingPostResponse, PinChangeResponse, PinnedThreadsResponse, PinsResponse, ProposalSettled,
    ProviderDescription, RenderedBodiesRequest, RenderedBodiesResponse, RenderedBody,
    ReplayUnavailable, ReplyDismissals, SearchResponse, SearchScope, ShortRefResponse,
    ThreadLayoutEntry, ThreadLayoutFlags, ThreadLayoutResponse, ThreadPinChangeResponse,
    ThreadPinsResponse, TimelineAround, TimelineResponse, TokenScope, TranscriptRole,
    TranscriptThreadInfo, TranscriptsResponse, UpstreamClearAttemptView, UpstreamClearNowOutcome,
    UpstreamClearNowResponse, UpstreamClearState, VibeTalkV1ClientFrame, VibeTalkV1ServerFrame,
    VoicePostPrefix, VoicePromptSettings, VoiceSend, VoiceSettings,
};
use vibe_talk::contract::{ChannelHistoryState, HistoryModeChoice, HistoryModeRequest};
use vibe_talk::contract::{
    GlossaryDependencyView, GlossaryGroundingResponse, GlossaryGroundingView,
    GlossaryLookupRequest, GlossaryLookupResponse, GlossaryMeaningView, GlossaryProposalView,
    GlossarySourceView, GlossaryTermView, GlossaryTermsResponse, GlossaryUnderstandingResponse,
    GlossaryUnderstandingRunView, GlossaryUnderstandingTermView, GlossaryUseView,
};
use vibe_talk::contract::{PromptDelivery, PromptTransport, SessionPrompt};
use vibe_talk::contract::{PutComposerDraftRequest, PutComposerDraftResponse};
use vibe_talk::conversation::{VoiceDescription, VoiceSession};
use vibe_talk::model::{ChannelId, ChannelInfo, Heading, Message, MessageId, Reaction, UserId};
use vibe_talk::post_gate::ProposalFate;
use vibe_talk::speech::{Description, Playback};
use vibe_talk::store::{
    Bookmark, BookmarkAnchor, BookmarkPlace, Pin, PinSnapshot, SendHow, SendOrigin, SendOutcome,
    SentRecord, UpstreamClearMode, UpstreamClearResult,
};
use vibe_talk::threads::{MessageThread, ThreadSummary, TimelineDelta, TimelinePage, TimelineView};

fn contract_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("contract")
}

/// Compare `text` with the checked-in file, or rewrite the file when asked to.
fn check_or_update(name: &str, text: &str) {
    let path = contract_dir().join(name);
    if std::env::var_os("VIBE_TALK_UPDATE_CONTRACT").is_some_and(|v| v == "1") {
        std::fs::write(&path, text).expect("write the regenerated contract file");
        return;
    }
    let checked_in = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        checked_in == text,
        "{} is stale: the Rust wire types changed without regenerating the contract. Run \
         `make -C vibe-talk contract` and commit the result.",
        path.display()
    );
}

fn channel() -> ChannelInfo {
    ChannelInfo {
        id: ChannelId("100".into()),
        label: "general".into(),
        writable: true,
        alias: None,
        added: false,
        provider: Some("discord".into()),
        write_source: None,
    }
}

fn message(id: &str) -> Message {
    Message {
        system: None,
        thread: None,
        id: MessageId(id.into()),
        channel_id: ChannelId("100".into()),
        author: "someone".into(),
        author_id: UserId("7".into()),
        author_is_bot: false,
        timestamp: "2026-09-25T12:00:00+00:00".into(),
        spoken_time: String::new(),
        edited_timestamp: None,
        reply_to: None,
        content: "hello".into(),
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

fn threaded_message(id: &str) -> Message {
    Message {
        thread: Some(MessageThread {
            class: None,
            system: None,
            hue: None,
            display_name: None,
            summary: None,
            id: "t1".into(),
            root_message_id: Some(MessageId("200".into())),
            is_root: false,
            broadcast: false,
            reply_count: Some(3),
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
        }),
        spoken_time: "noon".into(),
        // `#320 slack-edited-mark`: edited here, not on the plain sample, so the generated
        // validators are proven against both.
        edited_timestamp: Some("2026-09-25T12:04:30.000100Z".into()),
        reply_to: Some(MessageId("200".into())),
        spoken_content: "hello, spoken".into(),
        // `#196 auto-read-noise`: present on one sample and absent on the other, so the
        // generated validators are proven against both.
        noise: true,
        bridge_warning: false,
        labels: Vec::new(),
        plain_labels: Vec::new(),
        manual_labels: Vec::new(),
        // `#217 markdown-blocks`, the same way.
        content_html: "<p><em>hello</em></p>\n".into(),
        // `#219 emoji-reactions`: a standard emoji and a custom one here, none on the plain
        // sample, and an empty list on a third, because absent and empty are different answers.
        reactions: Some(vec![
            Reaction {
                emoji: "👀".into(),
                custom: false,
                custom_id: None,
                count: 1,
                // `#312 slack-reactions`: the owner's own reaction, as Slack reports one.
                owner_reacted: true,
            },
            Reaction {
                emoji: "party-parrot".into(),
                custom: true,
                custom_id: Some("112233".into()),
                count: 2,
                owner_reacted: false,
            },
        ]),
        // `#242 rich-headers`: every piece here, none on the plain sample, and a tag alone on the
        // threaded pin.
        content: "[build-bot] Status, 15:05Z. hello".into(),
        heading: Some(Heading {
            tag: Some("build-bot".into()),
            time: Some("15:05Z".into()),
            title: Some("Status".into()),
            cut: 28,
        }),
        // `#408 copy-upstream-link`: present here, absent on the plain sample.
        upstream_url: Some("https://chat.google.com/room/AAAa1/BBBb2/CCCc3".into()),
        ..message(id)
    }
}

fn thread_summary(root: Option<Message>) -> ThreadSummary {
    ThreadSummary {
        class: None,
        system: None,
        hue: None,
        id: "t1".into(),
        root,
        title: "a thread".into(),
        reply_count: None,
        reply_count_exact: false,
        updated_at: "2026-09-25T12:00:00+00:00".into(),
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
    }
}

/// `#3453`: a system root of this server's own. Dedicated samples rather
/// than a stamp on `threaded`, which timeline, search and live samples all
/// reuse and would all turn into system rows.
fn system_stamp() -> vibe_talk::system_threads::SystemThread {
    vibe_talk::system_threads::SystemThread {
        kind: vibe_talk::system_threads::GLOSSARY_DEFINITIONS.into(),
        source: vibe_talk::system_threads::SOURCE_OWN_RECORD.into(),
    }
}

fn system_message() -> Message {
    let mut held = threaded_message("304");
    held.content = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    held.content_html = String::new();
    held.heading = None;
    held.edited_timestamp = None;
    held.reply_to = None;
    held.noise = false;
    // `#3468`: the stamp stands on the message beside the thread's copy, so
    // a shown row reads as system on its own.
    held.system = Some(system_stamp());
    if let Some(thread) = &mut held.thread {
        thread.system = Some(system_stamp());
        thread.is_root = true;
        thread.root_message_id = Some(MessageId("304".into()));
        // Computed, none: the stamp clears a binding as `null`, because an
        // absent key would leave the page holding the one it already had.
        thread.binding = Some(None);
    }
    held
}

/// `#3468`: an unanswered weekly root with no thread record at all. This is
/// the shape `Message.system` exists for, so the samples carry it beside
/// the threaded root rather than leaving the validators proven only where
/// a thread could have carried the stamp instead.
fn system_threadless_root() -> Message {
    let mut held = message("305");
    held.content = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    held.system = Some(system_stamp());
    held
}

/// `#3453`: a shown system pin, on its own sample for the same reason. The
/// threaded pin beside it is a truncated `(ops2) hello`, and making that
/// the only threaded pin and a system root at once would prove less.
fn system_pin() -> Pin {
    let mut held = pin("304", true);
    held.snapshot.content = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    held.snapshot.truncated = false;
    held.snapshot.thread_id = Some("t1".into());
    held.snapshot.thread_root = true;
    held.system = Some(system_stamp());
    held
}

fn system_summary() -> ThreadSummary {
    let mut summary = thread_summary(Some(system_message()));
    summary.title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    summary.system = Some(system_stamp());
    summary
}

fn client_config(
    scope: TokenScope,
    live_delivery: LiveDelivery,
    full: bool,
) -> ClientConfigResponse {
    ClientConfigResponse {
        // `#343 pwa-app-name`. Present in the full sample, absent in the other, as from an older
        // server.
        app_name: full.then(|| "vibe-talk at work".into()),
        // `#2869` leg A. Present in the full sample, absent in the other, as from an older
        // server.
        boot_id: full.then(|| "0123456789abcdef0123456789abcdef".into()),
        chat_provider_name: "Chat".into(),
        channels: vec![
            channel(),
            ChannelInfo {
                alias: Some("ops".into()),
                added: true,
                writable: false,
                ..channel()
            },
            ChannelInfo {
                id: ChannelId("C0123ABCDE".into()),
                label: "team".into(),
                provider: Some("slack".into()),
                ..channel()
            },
        ],
        // `#199 removable-config-channels`. Present only in the full sample, as the server sends
        // it only to a write-scope caller with something hidden.
        hidden_channels: if full {
            vec![ChannelInfo {
                id: ChannelId("3333333333".into()),
                label: "home base".into(),
                ..channel()
            }]
        } else {
            Vec::new()
        },
        conversational_voice: VoiceDescription {
            name: "voice".into(),
            settings_url: full.then(|| "https://voice.example/settings".into()),
            instance_id: full.then(|| "instance".into()),
        },
        read_aloud: Description {
            backend: "browser",
            label: "This device".into(),
            playback: if full {
                Playback::Audio
            } else {
                Playback::Browser
            },
            local_only: !full,
            pacing: Some(vibe_talk::speech::DEVICE_PACING),
            chain: Vec::new(),
        },
        device_voice_pacing: vibe_talk::speech::DEVICE_PACING,
        version: "0.0.0",
        build_sha: Some("0123456789"),
        build_date: Some("2026-12-13"),
        uptime_seconds: Some(3661),
        replay_enabled: full,
        // `#270 voice-transcript-markers`. The plain sample is a websocket deployment with replay
        // turned on whose bridge has not said it takes a recap (`#331 resume-on-websocket`).
        replay_unavailable: (!full).then_some(ReplayUnavailable::BridgeUnconfirmed),
        // `#512 voice-recap-private-stack`. Both present in the full sample, both absent in the
        // other, as from an older server.
        replay_via_profile: full,
        speech_hold: full.then_some(vibe_talk::contract::SpeechHold {
            level_dbfs: -42,
            cap_ms: 20_000,
        }),
        transcript_records_supported: full,
        self_author_id: full.then(|| "9".into()),
        owner_author_id: full.then(|| "7".into()),
        // `#536 mark-own-messages-read`. Present in the full sample, absent in the other.
        owner_author_ids: if full {
            vec!["7".into(), "U0OLD".into()]
        } else {
            Vec::new()
        },
        // `#323 slack-system-bots`: both present in the full sample, both absent in the other.
        coding_agent_ids: if full {
            vec!["1000000000000000001".into()]
        } else {
            Vec::new()
        },
        coding_agents_named_only: full,
        live_poll_seconds: 5,
        live_delivery,
        push_delivery: full.then_some(vibe_talk::contract::PushDelivery {
            tail_configured: true,
            tail_running: true,
            last_stream_record_ms: Some(1_700_000_000_000),
            last_bridge_record_ms: None,
            poll_seconds: 120,
            tail_pid: Some(1234),
            tail_cursor: Some(98765),
            tail_restarts: 2,
            tail_last_error: Some("the stream ended unexpectedly".to_owned()),
            tail_conversations: 11,
        }),
        channel_registration_supported: full,
        channel_discovery_supported: full,
        upstream_read_mark_supported: full,
        upstream_clear_supported: full,
        threading_supported: full,
        replies_in_thread: full,
        broadcast_supported: full,
        idempotent_posts_supported: full,
        speech_prep_enabled: full,
        test_read_only: false,
        // `#2007 vibe-talk-speech-short-links`. A fake internal host in the full
        // sample, absent in the other, as from an unconfigured deployment.
        internal_link_hosts: if full {
            vec!["intranet.example".into()]
        } else {
            Vec::new()
        },
        providers: vec![
            ProviderDescription {
                key: "discord".into(),
                name: "Discord".into(),
                channel_registration_supported: false,
                channel_discovery_supported: false,
                upstream_read_mark_supported: false,
                upstream_clear_supported: full,
                threading_supported: full,
                replies_in_thread: false,
                broadcast_supported: false,
                idempotent_posts_supported: full,
                live_delivery,
                live_poll_seconds: 5,
                self_author_id: full.then(|| "9".into()),
                owner_author_id: full.then(|| "7".into()),
                coding_agent_ids: if full {
                    vec!["1000000000000000001".into()]
                } else {
                    Vec::new()
                },
                coding_agents_named_only: full,
            },
            ProviderDescription {
                key: "slack".into(),
                name: "Slack".into(),
                channel_registration_supported: full,
                channel_discovery_supported: full,
                upstream_read_mark_supported: false,
                upstream_clear_supported: false,
                threading_supported: true,
                replies_in_thread: true,
                broadcast_supported: true,
                idempotent_posts_supported: false,
                live_delivery: LiveDelivery::Poll,
                live_poll_seconds: 30,
                self_author_id: full.then(|| "U0SELF0001".into()),
                owner_author_id: None,
                // A Slack provider guesses no coding agent, named or not.
                coding_agent_ids: Vec::new(),
                coding_agents_named_only: true,
            },
        ],
        summaries_unavailable: (!full).then(|| "elevenlabs.api_key is not configured".into()),
        summarizer_warning: None,
        posting_identity: full.then(|| vibe_talk::contract::PostingIdentity {
            username: "fixture-bot".into(),
            account_id: "U000FIXTURE".into(),
            standing: "other".into(),
        }),
        thread_names_supported: full,
        discuss_available: full,
        glossary_available: full,
        token_scope: scope,
        noise_rules: full.then(|| NoiseRules {
            rules: vec!["Working…".into(), "Thinking*".into()],
            matching: "a message counts as read when its whole text is one of these",
        }),
        voice_settings: full.then_some(VoiceSettings {
            ask_before_send: true,
            changeable: true,
        }),
        voice_prompt: full.then(|| voice_prompt(true, PromptDelivery::Page)),
        voice_post_prefix: full.then(|| post_prefix(None, true)),
        // `#208 persistent-cache`. Present only in the full sample, as the server sends it only to
        // a write-scope caller of a server with a `[message_cache]` table.
        message_cache: full.then(|| message_cache_status(true)),
        // `#457 settings-server-side`. Sent only when true, like its neighbours.
        client_settings_supported: full,
        // `#3453`. Present in the full sample, absent in the other, as from a
        // server that would ignore the flag.
        system_messages_supported: full,
    }
}

/// The tag on the voice agent's posts: the shipped default, the owner's own, or his empty one.
/// `#303 voice-post-prefix`.
fn post_prefix(saved: Option<&str>, changeable: bool) -> VoicePostPrefix {
    const DEFAULT: &str = "(Voice-agent relayed, from user) ";
    VoicePostPrefix {
        prefix: saved.unwrap_or(DEFAULT).into(),
        default_prefix: DEFAULT.into(),
        custom: saved.is_some(),
        max_chars: 100,
        changeable,
    }
}

/// The message cache's status, open and holding something, or locked shut
/// with an erase pending. `#208 persistent-cache`, `#2846`.
fn message_cache_status(open: bool) -> MessageCacheStatus {
    MessageCacheStatus {
        available: open,
        reason: (!open).then_some("locked"),
        ephemeral: false,
        erase_pending: !open,
        bytes: if open { 1_048_576 } else { 0 },
        messages: if open { 1_200 } else { 0 },
        channels: if open { 3 } else { 0 },
        oldest_covered: open.then(|| "2026-10-01T00:00:00Z".into()),
        max_days: 14,
        max_megabytes: 256,
        // `#595 cache-full-history`: a full walk under way, one channel already whole.
        history: open.then(|| MessageCacheHistory {
            mode: "full",
            channels: 3,
            complete: 1,
            stuck: 1,
            reached: Some("2025-03-02T10:00:00Z".into()),
            paused: None,
        }),
    }
}

/// The owner's words for the voice agent, with an edited base or the shipped one.
/// `#272 voice-agent-instructions`.
fn voice_prompt(edited: bool, delivery: PromptDelivery) -> VoicePromptSettings {
    VoicePromptSettings {
        instructions: if edited { "Call me Sam." } else { "" }.into(),
        system_prompt: if edited {
            "You read me the chat."
        } else {
            "You are a voice assistant."
        }
        .into(),
        system_prompt_edited: edited,
        edited_from_version: edited.then_some(8),
        prompt_version: 9,
        max_instructions_chars: 4_000,
        max_system_prompt_chars: 20_000,
        changeable: edited,
        delivery,
    }
}

fn timeline(view: TimelineView, page: TimelinePage) -> TimelineResponse {
    TimelineResponse {
        channel: channel(),
        view,
        limit: 50,
        returned: page.messages.len() + page.threads.len(),
        page,
        dismissed: vec![MessageId("150".into())],
        reply_dismissals: None,
        pins_revision: None,
        thread_pins_revision: None,
        labels_revision: None,
        render_stamp: None,
        channel_summary: None,
        newest_pins: Vec::new(),
        bookmark: None,
        // `#529 page-build-stale-notice`.
        page_build: Some("0123456789abcdef0123456789abcdef"),
        around: None,
        classification_pending: false,
        untrusted_content_notice: "third-party text",
    }
}

/// A bookmark above a message in a thread, below one that is not, or none at all.
/// `#240 reading-bookmark`.
fn bookmark(place: Option<BookmarkPlace>) -> Bookmark {
    Bookmark {
        revision: if place.is_some() {
            1_790_000_000_002
        } else {
            0
        },
        anchor: place.map(|place| BookmarkAnchor {
            message_id: MessageId("301".into()),
            place,
            timestamp: "2026-09-25T12:00:00+00:00".into(),
            thread_id: (place == BookmarkPlace::Above).then(|| "t1".into()),
        }),
    }
}

/// A pin, with a thread or without. `#206 pin-message`.
fn pin(id: &str, threaded: bool) -> Pin {
    Pin {
        snapshot: PinSnapshot {
            message_id: MessageId(id.into()),
            author: "someone".into(),
            author_id: UserId("7".into()),
            author_is_bot: threaded,
            content: if threaded { "(ops2) hello" } else { "hello" }.into(),
            truncated: threaded,
            timestamp: "2026-09-25T12:00:00+00:00".into(),
            thread_id: threaded.then(|| "t1".into()),
            thread_root: threaded,
        },
        pinned_at_ms: 1_790_000_000_000,
        // `#217 markdown-blocks`: present on the threaded sample and absent on the other.
        content_html: if threaded {
            "<p><strong>hello</strong></p>\n".into()
        } else {
            String::new()
        },
        heading: threaded.then(|| Heading {
            tag: Some("ops2".into()),
            time: None,
            title: None,
            cut: 7,
        }),
        // `#408 copy-upstream-link`: present on the threaded sample and absent on the other.
        upstream_url: threaded
            .then(|| "https://acme.slack.com/archives/C0123ABCD/p1700000000000100".into()),
        // `#481 slack-app-deep-link`: beside it on the same sample, the app address.
        upstream_app_url: threaded.then(|| {
            "slack://channel?team=T0123ABCD&id=C0123ABCD&message=1700000000.000100".into()
        }),
        // `#3453`: absent on both ordinary samples; `system_pin` carries it.
        system: None,
    }
}

/// One send as the post gate's send memory files it. `#270 voice-transcript-markers`.
fn sent_record(outcome: SendOutcome, how: SendHow) -> SentRecord {
    SentRecord {
        serial: 5,
        send_seq: 3,
        channel_id: "111".into(),
        channel_name: "lead team".into(),
        reply_to: None,
        reply_to_author: None,
        reply_to_excerpt: None,
        thread_id: None,
        thread_name: None,
        message_id: Some("900".into()),
        parts_posted: 1,
        parts_total: 1,
        uncertain_part: None,
        unsent_chars: 0,
        outcome,
        how,
        origin: SendOrigin::Commit,
        text_truncated: false,
        text_chars: 9,
        begun_at_ms: 1_699_999_999_000,
        sent_at_ms: 1_699_999_999_400,
    }
}

fn to<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).expect("a sample serializes")
}

/// `#3462`: one verdict carrying a dependency of each kind, so the
/// generated validators meet every shape the popover reads.
fn glossary_grounding() -> GlossaryGroundingView {
    GlossaryGroundingView {
        status: "dangling".into(),
        reason: Some("missing_dependency".into()),
        dependencies: vec![
            GlossaryDependencyView {
                term: "beta sweep".into(),
                status: "grounded".into(),
                reason: None,
                origin: Some("dynamic".into()),
                definition: Some("the nightly cleanup of old files".into()),
                source: Some(GlossarySourceView {
                    kind: "message".into(),
                    href: "?c=100&v=main&m=discord:100:300".into(),
                    label: "message, Tue 09:51".into(),
                }),
                depth: 1,
            },
            GlossaryDependencyView {
                term: "wave three".into(),
                status: "dangling".into(),
                reason: Some("no_definition".into()),
                origin: None,
                definition: None,
                source: None,
                depth: 1,
            },
            GlossaryDependencyView {
                term: "gate".into(),
                status: "unattempted".into(),
                reason: Some("closure_bound".into()),
                origin: Some("reviewed".into()),
                definition: Some("the validation gate a change passes".into()),
                source: None,
                depth: 2,
            },
        ],
        unattempted: 2,
        at_ms: None,
    }
}

fn samples() -> Value {
    let plain = message("300");
    let threaded = threaded_message("301");
    json!({
        "ApiErrorBody": [
            to(&ApiErrorBody { error: "bad_request", detail: "why".into(), boot_id: None, never_received: false }),
            // `#2869` leg A: the no-record answer's proof fields, present together.
            to(&ApiErrorBody { error: "post_unknown", detail: "no record".into(), boot_id: Some("0123456789abcdef0123456789abcdef".into()), never_received: true }),
        ],
        "ClientConfigResponse": [
            to(&client_config(TokenScope::Write, LiveDelivery::Push, true)),
            to(&client_config(TokenScope::Read, LiveDelivery::Poll, false)),
            to(&client_config(TokenScope::Read, LiveDelivery::Off, false)),
        ],
        "VoiceSession": [
            to(&VoiceSession {
                websocket_url: "wss://voice.example/session".into(),
                protocol: "vibe-talk-v1",
                provider: "Voice".into(),
                valid_for_seconds: Some(60),
                input_sample_rate: 16_000,
                output_sample_rate: 24_000,
                agent_prompt: None,
                conversation_id: Some("call-mintedbysession00001".into()),
            }),
            to(&VoiceSession {
                websocket_url: "wss://voice.example/session".into(),
                protocol: "vibe-talk-v1",
                provider: "Voice".into(),
                valid_for_seconds: None,
                input_sample_rate: 16_000,
                output_sample_rate: 24_000,
                agent_prompt: None,
                conversation_id: None,
            }),
            // `#272 voice-agent-instructions`: a hosted agent handed the owner's words each of the
            // three ways, with what its configuration said present and absent.
            to(&VoiceSession {
                websocket_url: "wss://voice.example/session".into(),
                protocol: "elevenlabs",
                provider: "ElevenLabs".into(),
                valid_for_seconds: Some(900),
                input_sample_rate: 16_000,
                output_sample_rate: 16_000,
                agent_prompt: Some(SessionPrompt {
                    transport: PromptTransport::PromptOverride,
                    text: "You read me the chat.".into(),
                    system_prompt_applied: true,
                    instructions_applied: true,
                    override_allowed: Some(true),
                }),
                conversation_id: None,
            }),
            to(&VoiceSession {
                websocket_url: "wss://voice.example/session".into(),
                protocol: "elevenlabs",
                provider: "ElevenLabs".into(),
                valid_for_seconds: Some(900),
                input_sample_rate: 16_000,
                output_sample_rate: 16_000,
                agent_prompt: Some(SessionPrompt {
                    transport: PromptTransport::ContextualUpdate,
                    text: "Call me Sam.".into(),
                    system_prompt_applied: false,
                    instructions_applied: true,
                    override_allowed: None,
                }),
                conversation_id: None,
            }),
            to(&VoiceSession {
                websocket_url: "wss://voice.example/session".into(),
                protocol: "elevenlabs",
                provider: "ElevenLabs".into(),
                valid_for_seconds: Some(900),
                input_sample_rate: 16_000,
                output_sample_rate: 16_000,
                agent_prompt: Some(SessionPrompt {
                    transport: PromptTransport::NotSent,
                    text: String::new(),
                    system_prompt_applied: false,
                    instructions_applied: false,
                    override_allowed: Some(false),
                }),
                conversation_id: None,
            }),
        ],
        "PendingPostResponse": [
            to(&PendingPostResponse {
                proposal: Some(PendingPost {
                    serial: 3,
                    instance: "cnVuLW9uZQ".into(),
                    handle: "AAAAAAAAAAAAAAAAAAAAAA".into(),
                    channel_id: ChannelId("111".into()),
                    channel_name: "lead team".into(),
                    // `#303 voice-post-prefix`: the owner's tag on the agent's words, and which
                    // part of the text it is.
                    text: "(Voice-agent relayed, from user) on my way".into(),
                    prefix: "(Voice-agent relayed, from user) ".into(),
                    reply_to: Some(MessageId("300".into())),
                    reply_to_author: Some("Alex".into()),
                    reply_to_excerpt: Some("is the build green yet…".into()),
                    thread_name: Some("release".into()),
                    expires_in_ms: 120_000,
                }),
                instance: "cnVuLW9uZQ".into(),
                sends: Vec::new(),
                sends_through: Some(0),
                settled: Vec::new(),
                now_ms: Some(1_700_000_000_000),
            }),
            to(&PendingPostResponse {
                proposal: Some(PendingPost {
                    serial: 4,
                    instance: "cnVuLW9uZQ".into(),
                    handle: "BBBBBBBBBBBBBBBBBBBBBB".into(),
                    channel_id: ChannelId("111".into()),
                    channel_name: "lead team".into(),
                    text: "on my way".into(),
                    prefix: String::new(),
                    reply_to: None,
                    reply_to_author: None,
                    reply_to_excerpt: None,
                    thread_name: None,
                    expires_in_ms: 1,
                }),
                instance: "cnVuLW9uZQ".into(),
                sends: Vec::new(),
                sends_through: Some(2),
                settled: vec![ProposalSettled {
                    serial: 3,
                    fate: ProposalFate::Superseded,
                }],
                now_ms: Some(1_700_000_000_000),
            }),
            to(&PendingPostResponse {
                proposal: None,
                instance: "cnVuLXR3bw".into(),
                sends: vec![
                    VoiceSend {
                        text: "on my way".into(),
                        detail: sent_record(SendOutcome::Sent, SendHow::Tap),
                        instance: "cnVuLXR3bw".into(),
                    },
                    VoiceSend {
                        text: "the first part".into(),
                        detail: SentRecord {
                            serial: 6,
                            send_seq: 4,
                            reply_to: Some("300".into()),
                            reply_to_author: Some("Alex".into()),
                            reply_to_excerpt: Some("is the build green yet…".into()),
                            thread_id: Some("t1".into()),
                            thread_name: Some("release".into()),
                            parts_posted: 1,
                            parts_total: 3,
                            uncertain_part: Some(2),
                            unsent_chars: 1_900,
                            text_truncated: true,
                            ..sent_record(SendOutcome::Partial, SendHow::Voice)
                        },
                        instance: "cnVuLXR3bw".into(),
                    },
                    VoiceSend {
                        text: "rebase onto main".into(),
                        detail: SentRecord {
                            serial: 7,
                            send_seq: 5,
                            message_id: None,
                            parts_posted: 0,
                            origin: SendOrigin::Rest,
                            ..sent_record(SendOutcome::Unconfirmed, SendHow::Direct)
                        },
                        instance: "cnVuLXR3bw".into(),
                    },
                ],
                sends_through: Some(5),
                settled: [
                    ProposalFate::Committed,
                    ProposalFate::Cancelled,
                    ProposalFate::Expired,
                    ProposalFate::Superseded,
                    ProposalFate::Refused,
                ]
                .into_iter()
                .zip(1..)
                .map(|(fate, serial)| ProposalSettled { serial, fate })
                .collect(),
                now_ms: Some(1_700_000_000_000),
            }),
            // An older server's answer, from before `#270 voice-transcript-markers`: the proposal and
            // nothing else. A page left open across a rollback to it must still read the proposal.
            json!({
                "proposal": {
                    "serial": 2,
                    "handle": "CCCCCCCCCCCCCCCCCCCCCC",
                    "channel_id": "111",
                    "channel_name": "lead team",
                    "text": "on my way",
                    "reply_to": null,
                    "expires_in_ms": 5000
                }
            }),
        ],
        "CommittedPostResponse": [
            to(&CommittedPostResponse {
                serial: 3,
                send_seq: Some(3),
                posted: plain.clone(),
                parts: vec![plain.clone()],
            }),
            to(&CommittedPostResponse {
                serial: 3,
                send_seq: None,
                posted: plain.clone(),
                parts: vec![plain.clone()],
            }),
        ],
        "TimelineResponse": [
            to(&timeline(TimelineView::Main, TimelinePage {
                messages: vec![plain.clone(), threaded.clone()],
                has_threads: true,
                has_more: true,
                next_before: Some("cursor".into()),
                notice: Some("scope note".into()),
                ..TimelinePage::default()
            })),
            to(&timeline(TimelineView::Threads, TimelinePage {
                threads: vec![thread_summary(Some(plain.clone())), thread_summary(None)],
                ..TimelinePage::default()
            })),
            to(&timeline(TimelineView::Thread, TimelinePage {
                messages: vec![threaded.clone()],
                thread: Some(thread_summary(Some(plain.clone()))),
                ..TimelinePage::default()
            })),
            to(&timeline(TimelineView::Flat, TimelinePage::default())),
            // `#2264 vibe-talk-all-view-older-load-stuck`: a step back answered while this
            // server's one walk of the view runs: empty, more above, the same cursor, pending.
            to(&timeline(TimelineView::Flat, TimelinePage {
                has_more: true,
                next_before: Some("vt-served.cursor".into()),
                refresh_failed: Some("cache-first".into()),
                older_pending: true,
                ..TimelinePage::default()
            })),
            // `#3203 vibe-talk-transcript-pending-open`: a dated transcript
            // day whose class is not known yet — pending, and nothing of
            // the page but its dated fields.
            to(&TimelineResponse {
                classification_pending: true,
                dismissed: Vec::new(),
                ..timeline(TimelineView::Thread, TimelinePage {
                    refresh_failed: Some("cache-first".into()),
                    as_of: Some("2026-10-04T07:00:00Z".into()),
                    observed_ms: Some(1_790_000_000_000),
                    ..TimelinePage::default()
                })
            }),
            // `#2426 vibe-talk-sparse-loading-program`: an answer around one message, from the
            // copy alone: the stretch it holds, more below with this server's cursor, and nothing
            // newer known.
            to(&TimelineResponse {
                around: Some(TimelineAround {
                    target: MessageId("150".into()),
                    held: true,
                    below: 10,
                    above: 10,
                    more_below: true,
                    more_above: false,
                    replies_left_out: Vec::new(),
                }),
                ..timeline(TimelineView::Main, TimelinePage {
                    messages: vec![plain.clone()],
                    has_more: true,
                    next_before: Some("vt-served.cursor".into()),
                    observed_ms: Some(1_790_000_000_000),
                    ..TimelinePage::default()
                })
            }),
            // And in Slack's All, naming a thread whose replies the copy cannot prove whole.
            to(&TimelineResponse {
                around: Some(TimelineAround {
                    target: MessageId("300".into()),
                    held: true,
                    below: 10,
                    above: 10,
                    more_below: true,
                    more_above: true,
                    replies_left_out: vec!["t1".into()],
                }),
                ..timeline(TimelineView::Flat, TimelinePage {
                    messages: vec![plain.clone()],
                    has_threads: true,
                    has_more: true,
                    next_before: Some("vt-served.cursor".into()),
                    ..TimelinePage::default()
                })
            }),
            // `#203 incremental-refresh`: a newest page that can be continued forward, a complete
            // delta with one upsert and one deletion, and an incomplete one that says there is
            // more and that the backend could not bring it up to date just now.
            // `#206 pin-message`: this one carries the pins' revision, as every read from a
            // server with a store does; the others leave it out, as a store-less server does.
            // `#240 reading-bookmark`: and the bookmark, as every read from a server with a store
            // does: here one is set, on the next none is, and the rest leave the field out.
            to(&TimelineResponse {
                pins_revision: Some(1_790_000_000_000),
                // `#2279`: the menu labels' revision, as every read from a server with a store.
                labels_revision: Some(1_790_000_000_002),
                // `#3510`: the render stamp, as every timeline read carries it; the
                // transcript sample leaves it out.
                render_stamp: Some("0123456789abcdef:0000000000000001:0000000000000002".into()),
                bookmark: Some(bookmark(Some(BookmarkPlace::Above))),
                ..timeline(TimelineView::Main, TimelinePage {
                    messages: vec![plain.clone()],
                    next_after: Some("forward".into()),
                    ..TimelinePage::default()
                })
            }),
            // `#222 unread-replies`: Main's delta in a channel with threads says which of its
            // threads' replies are Done, from its oldest row up.
            to(&TimelineResponse {
                bookmark: Some(bookmark(None)),
                reply_dismissals: Some(ReplyDismissals {
                    from: MessageId("150".into()),
                    messages: vec![MessageId("299".into()), MessageId("150".into())],
                }),
                ..timeline(TimelineView::Main, TimelinePage {
                    messages: vec![threaded.clone()],
                    has_threads: true,
                    next_after: Some("forward-2".into()),
                    delta: Some(TimelineDelta {
                        more: false,
                        complete: true,
                        deleted: vec![MessageId("299".into())],
                        removed_threads: Vec::new(),
                    }),
                    ..TimelinePage::default()
                })
            }),
            to(&timeline(TimelineView::Threads, TimelinePage {
                threads: vec![thread_summary(None)],
                next_after: Some("forward-3".into()),
                delta: Some(TimelineDelta {
                    more: true,
                    complete: false,
                    deleted: Vec::new(),
                    removed_threads: vec!["gone-thread".into()],
                }),
                as_of: Some("2026-10-04T07:00:00Z".into()),
                ..TimelinePage::default()
            })),
        ],
        "LiveMessageEvent": [
            to(&LiveMessageEvent {
                message: &plain,
                replayed: false,
                from_tail: false,
                self_posted: false,
                client_key: None,
                untrusted_content_notice: "third-party text",
            }),
            to(&LiveMessageEvent {
                message: &threaded,
                replayed: true,
                from_tail: true,
                self_posted: true,
                client_key: Some("outgoing-key_468"),
                untrusted_content_notice: "third-party text",
            }),
        ],
        "LiveDeleteEvent": [to(&LiveDeleteEvent {
            channel_id: ChannelId("100".into()),
            message_id: MessageId("300".into()),
            replayed: true,
            from_tail: false,
            observed_ms: Some(1_790_000_000_000),
        })],
        "LiveResetEvent": [to(&LiveResetEvent { missed: 12, detail: "re-read" })],
        // `#2264 vibe-talk-all-view-older-load-stuck`: a walk that landed, in All, and one
        // that failed, in a thread.
        "LiveOlderEvent": [
            to(&LiveOlderEvent {
                channel_id: vibe_talk::model::ChannelId("100".into()),
                view: vibe_talk::threads::TimelineView::Flat,
                thread_id: None,
                before: "vt-served.cursor".into(),
                ok: true,
            }),
            to(&LiveOlderEvent {
                channel_id: vibe_talk::model::ChannelId("100".into()),
                view: vibe_talk::threads::TimelineView::Thread,
                thread_id: Some("1700000000.000100".into()),
                before: "cursor".into(),
                ok: false,
            }),
        ],
        // `#2279 vibe-talk-post-facto-labels`: a change derived from the held text with every
        // field filled, and one for a message the server holds no copy of.
        "LiveLabelsEvent": [
            to(&LiveLabelsEvent {
                channel_id: vibe_talk::model::ChannelId("100".into()),
                message_id: vibe_talk::model::MessageId("1700000000.000200".into()),
                labels: vec!["kvm".into(), "perf".into()],
                plain_labels: vec!["merge queue".into()],
                manual_labels: vec!["#perf".into(), "merge queue".into()],
                derived: true,
                revision: 1_790_000_000_000,
            }),
            to(&LiveLabelsEvent {
                channel_id: vibe_talk::model::ChannelId("100".into()),
                message_id: vibe_talk::model::MessageId("1700000000.000300".into()),
                labels: Vec::new(),
                plain_labels: Vec::new(),
                manual_labels: Vec::new(),
                derived: false,
                revision: 1_790_000_000_001,
            }),
        ],
        // `#2722 vibe-talk-summaries-health-live-push`: a degraded standing with its
        // headline, and a recovery with none.
        "LiveSummariesHealthEvent": [
            to(&LiveSummariesHealthEvent {
                overall: "degraded".into(),
                headline: Some("summaries degraded for message: primary failed: boom".into()),
            }),
            to(&LiveSummariesHealthEvent {
                overall: "ok".into(),
                headline: None,
            }),
        ],
        // `#2919 thread-picker-pinned-paging`: a full page with its continuation and
        // notice, and an empty answer.
        "PinnedThreadsResponse": [
            to(&PinnedThreadsResponse {
                channel: channel(),
                threads: vec![ThreadSummary {
                    pinned: Some(true),
                    ..thread_summary(Some(plain.clone()))
                }],
                has_more: true,
                next_before: Some("1790000000000:t1".into()),
                total: 9,
                revision: 1_790_000_000_000,
                notice: Some("Some pinned threads may be missing from this server's copy.".into()),
            }),
            to(&PinnedThreadsResponse {
                channel: channel(),
                threads: Vec::new(),
                has_more: false,
                next_before: None,
                total: 0,
                revision: 0,
                notice: None,
            }),
        ],
        // `#2927 goto-message`: a message in its thread, a thread alone, and a
        // message on the timeline (each optional field present and omitted).
        "ShortRefResponse": [
            to(&ShortRefResponse {
                channel: channel(),
                service: "slack".into(),
                kind: "message".into(),
                message: Some("1700000000.000200".into()),
                thread: Some("1700000000.000100".into()),
            }),
            to(&ShortRefResponse {
                channel: channel(),
                service: "slack".into(),
                kind: "thread".into(),
                message: None,
                thread: Some("1700000000.000100".into()),
            }),
            to(&ShortRefResponse {
                channel: channel(),
                service: "discord".into(),
                kind: "message".into(),
                message: Some("900100000000000001".into()),
                thread: None,
            }),
        ],
        // `#2848 cache-miss-at-once`: the landed list with its way back, and an empty one.
        "LiveThreadsEvent": [
            to(&LiveThreadsEvent {
                channel_id: vibe_talk::model::ChannelId("100".into()),
                threads: vec![thread_summary(Some(plain.clone()))],
                next_before: Some("vt-served.cursor".into()),
                has_more: true,
                observed_ms: 1_790_000_000_000,
            }),
            to(&LiveThreadsEvent {
                channel_id: vibe_talk::model::ChannelId("100".into()),
                threads: Vec::new(),
                next_before: None,
                has_more: false,
                observed_ms: 1_790_000_000_000,
            }),
        ],
        // `#2852 documents-held-first-paint`: a stored outcome, a failed
        // flight, and a stored-nothing flight (the document left the index).
        "LiveDocumentEvent": [
            to(&LiveDocumentEvent {
                key: "github:octo/widgets@main:docs/report.md".into(),
                stored: true,
                version: Some("v2".into()),
                fetched_ms: Some(1_790_000_000_000),
                fetch_error: None,
            }),
            to(&LiveDocumentEvent {
                key: "github:octo/widgets@main:docs/report.md".into(),
                stored: false,
                version: None,
                fetched_ms: None,
                fetch_error: Some(DocumentFetchError {
                    detail: "GitHub did not answer within 15 s, so vibe-talk stopped waiting; try again later".into(),
                    at_ms: 1_790_000_000_000,
                }),
            }),
            to(&LiveDocumentEvent {
                key: "github:octo/widgets@main:docs/report.md".into(),
                stored: false,
                version: None,
                fetched_ms: None,
                fetch_error: None,
            }),
        ],
        "DocumentFetchError": [to(&DocumentFetchError {
            detail: "fetch failed: not found".into(),
            at_ms: 1_790_000_000_000,
        })],
        "MessageLabelsResponse": [
            to(&MessageLabelsResponse {
                channel_id: vibe_talk::model::ChannelId("100".into()),
                messages: vec![LiveLabelsEvent {
                    channel_id: vibe_talk::model::ChannelId("100".into()),
                    message_id: vibe_talk::model::MessageId("1700000000.000200".into()),
                    labels: vec!["kvm".into()],
                    plain_labels: vec!["merge queue".into()],
                    manual_labels: vec!["#kvm".into(), "merge queue".into()],
                    derived: true,
                    revision: 1_790_000_000_000,
                }],
                revision: 1_790_000_000_000,
            }),
            to(&MessageLabelsResponse {
                channel_id: vibe_talk::model::ChannelId("100".into()),
                messages: Vec::new(),
                revision: 0,
            }),
        ],
        "RenderedBodiesRequest": [
            to(&RenderedBodiesRequest {
                message_ids: vec![MessageId("150".into()), MessageId("151".into())],
            }),
            to(&RenderedBodiesRequest { message_ids: Vec::new() }),
        ],
        "RenderedBodiesResponse": [
            // One row the copy holds, heading and all, and one drawn plain
            // with none: a row the copy lacks is absent altogether.
            to(&RenderedBodiesResponse {
                channel_id: ChannelId("100".into()),
                render_stamp: "0123456789abcdef:0000000000000001:0000000000000002".into(),
                bodies: vec![
                    RenderedBody {
                        message_id: MessageId("150".into()),
                        content: "see ✉️942".into(),
                        content_html: "<p>see <a href=\"https://discord.com/channels/1/2/3\">✉️942</a></p>\n".into(),
                        heading: Some(Heading {
                            tag: Some("deploy".into()),
                            time: Some("12:00".into()),
                            title: Some("the answer".into()),
                            cut: 7,
                        }),
                    },
                    RenderedBody {
                        message_id: MessageId("151".into()),
                        content: "plain words".into(),
                        content_html: String::new(),
                        heading: None,
                    },
                ],
            }),
            to(&RenderedBodiesResponse {
                channel_id: ChannelId("100".into()),
                render_stamp: "0123456789abcdef:0000000000000001:0000000000000002".into(),
                bodies: Vec::new(),
            }),
        ],
        "ThreadLayoutResponse": [
            to(&ThreadLayoutResponse {
                channel_id: ChannelId("100".into()),
                thread_id: "1700000000.000100".into(),
                total: Some(3),
                total_exact: true,
                entries: vec![
                    ThreadLayoutEntry {
                        id: MessageId("1700000000.000200".into()),
                        created_ms: 1_700_000_000_200,
                        author_id: UserId("7".into()),
                        length_utf16: 12,
                        lines: 1,
                        flags: ThreadLayoutFlags {
                            attachments: false,
                            long: false,
                        },
                        estimated: true,
                    },
                    ThreadLayoutEntry {
                        id: MessageId("1700000000.000300".into()),
                        created_ms: 1_700_000_000_300,
                        author_id: UserId("8".into()),
                        length_utf16: 640,
                        lines: 9,
                        flags: ThreadLayoutFlags {
                            attachments: true,
                            long: true,
                        },
                        estimated: true,
                    },
                ],
                more_before: true,
            }),
            to(&ThreadLayoutResponse {
                channel_id: ChannelId("100".into()),
                thread_id: "1700000000.000100".into(),
                total: None,
                total_exact: false,
                entries: Vec::new(),
                more_before: false,
            }),
        ],
        "ChannelLayoutResponse": [
            to(&vibe_talk::contract::ChannelLayoutResponse {
                channel_id: ChannelId("100".into()),
                view: vibe_talk::threads::TimelineView::Flat,
                total: Some(5_000),
                total_exact: true,
                newer: 2_000,
                more_before: true,
                reaches_start: false,
                as_of: Some(vibe_talk::contract::ChannelLayoutAsOf {
                    newest_id: MessageId("1700000500.000100".into()),
                    observed_ms: 1_790_000_000_000,
                }),
                authors: vec![UserId("7".into()), UserId("8".into())],
                entries: vibe_talk::contract::ChannelLayoutEntries {
                    ids: vec![
                        MessageId("1700000300.000100".into()),
                        MessageId("1700000200.000100".into()),
                        MessageId("1700000100.000100".into()),
                    ],
                    created_ms: vec![1_700_000_300_000, -100_000, -100_000],
                    length_utf16: vec![12, 640, 0],
                    lines: vec![1, 9, 1],
                    author: vec![0, 1, 0],
                    // Bit 9 is a shown system row (`#3453`, reserved before
                    // anything sets it), so the sample carries one.
                    flags: vec![0, 0b0_0000_0011, 0b11_1000_0000],
                },
            }),
            to(&vibe_talk::contract::ChannelLayoutResponse {
                channel_id: ChannelId("100".into()),
                view: vibe_talk::threads::TimelineView::Main,
                total: None,
                total_exact: false,
                newer: 0,
                more_before: false,
                reaches_start: false,
                as_of: None,
                authors: Vec::new(),
                entries: vibe_talk::contract::ChannelLayoutEntries::default(),
            }),
        ],
        "MessageLabelRequest": [
            to(&MessageLabelRequest { name: "#kvm".into() }),
            to(&MessageLabelRequest { name: "merge queue".into() }),
        ],
        "MessageLabelChangeResponse": [
            to(&MessageLabelChangeResponse {
                event: LiveLabelsEvent {
                    channel_id: vibe_talk::model::ChannelId("100".into()),
                    message_id: vibe_talk::model::MessageId("1700000000.000200".into()),
                    labels: vec!["kvm".into()],
                    plain_labels: Vec::new(),
                    manual_labels: Vec::new(),
                    derived: true,
                    revision: 1_790_000_000_000,
                },
                name: "#kvm".into(),
                changed: false,
                text_derived: true,
                labels_notice: "labels are this server's own",
            }),
            to(&MessageLabelChangeResponse {
                event: LiveLabelsEvent {
                    channel_id: vibe_talk::model::ChannelId("100".into()),
                    message_id: vibe_talk::model::MessageId("1700000000.000200".into()),
                    labels: Vec::new(),
                    plain_labels: vec!["merge queue".into()],
                    manual_labels: vec!["merge queue".into()],
                    derived: true,
                    revision: 1_790_000_000_001,
                },
                name: "merge queue".into(),
                changed: true,
                text_derived: false,
                labels_notice: "labels are this server's own",
            }),
        ],
        "VibeTalkV1ServerFrame": [
            to(&VibeTalkV1ServerFrame::SessionStarted {
                greeting: None,
                session_id: None,
                capabilities: Vec::new(),
            }),
            to(&VibeTalkV1ServerFrame::SessionStarted {
                greeting: Some(true),
                session_id: Some("s1".into()),
                // `#331 resume-on-websocket`: the bridge's half of the hello.
                capabilities: vec!["replay".into()],
            }),
            to(&VibeTalkV1ServerFrame::ReplayAck { accepted: true, reason: None }),
            to(&VibeTalkV1ServerFrame::ReplayAck {
                accepted: false,
                reason: Some("too long for this model".into()),
            }),
            to(&VibeTalkV1ServerFrame::Transcript {
                role: TranscriptRole::User,
                text: "hi".into(),
                turn: None,
                is_final: None,
            }),
            to(&VibeTalkV1ServerFrame::Transcript {
                role: TranscriptRole::Assistant,
                text: "hello".into(),
                turn: Some(1),
                is_final: Some(false),
            }),
            to(&VibeTalkV1ServerFrame::TurnComplete { turn: None, interrupted: None }),
            to(&VibeTalkV1ServerFrame::TurnComplete { turn: Some(1), interrupted: Some(true) }),
            to(&VibeTalkV1ServerFrame::Error { message: None, detail: None }),
            to(&VibeTalkV1ServerFrame::Error {
                message: Some("failed".into()),
                detail: Some("why".into()),
            }),
        ],
        "Message": [
            to(&plain),
            to(&threaded),
            to(&Message {
                reactions: Some(Vec::new()),
                heading: None,
                ..message("302")
            }),
            // `#2279 vibe-talk-post-facto-labels`: typed and menu-added labels, plain ones too.
            to(&Message {
                labels: vec!["kvm".into(), "perf".into()],
                plain_labels: vec!["merge queue".into()],
                manual_labels: vec!["#perf".into(), "merge queue".into()],
                ..message("303")
            }),
            // `#3453`: a system root, beside the ordinary rows above, and
            // `#3468`'s threadless one, whose only stamp is its own.
            to(&system_message()),
            to(&system_threadless_root()),
        ],
        "ThreadSummary": [
            to(&thread_summary(Some(plain.clone()))),
            to(&thread_summary(None)),
            to(&system_summary()),
        ],
        "ThreadPinsResponse": [
            to(&ThreadPinsResponse {
                channel: channel(),
                records: vec![
                    vibe_talk::store::ThreadPinRecord { thread_id: "300".into(), pinned: true, updated_ms: 1_790_000_000_000 },
                    vibe_talk::store::ThreadPinRecord { thread_id: "301".into(), pinned: false, updated_ms: 1_790_000_100_000 },
                ],
                revision: 1_790_000_000_000,
            }),
            to(&ThreadPinsResponse {
                channel: channel(),
                records: Vec::new(),
                revision: 0,
            }),
        ],
        "ThreadPinChangeResponse": [
            to(&ThreadPinChangeResponse {
                channel: channel(),
                thread_id: "300".into(),
                pinned: true,
                changed: true,
                revision: 1_790_000_000_000,
            }),
            to(&ThreadPinChangeResponse {
                channel: channel(),
                thread_id: "300".into(),
                pinned: false,
                changed: false,
                revision: 1_790_000_000_000,
            }),
        ],
        // `#1825 vibe-talk-hashtag-labels`: labels with a group beside plain ones, an
        // empty browse, and a group create/edit, so every optional field is seen.
        "LabelsResponse": [
            to(&LabelsResponse {
                labels: vec![
                    LabelCount { name: "benchmarking".into(), count: 12, group_id: Some(1) },
                    LabelCount { name: "kvm".into(), count: 3, group_id: None },
                ],
                // `#2279`: a plain label added from a message menu.
                plain: vec![LabelCount { name: "merge queue".into(), count: 1, group_id: None }],
                groups: vec![vibe_talk::store::LabelGroup {
                    id: 1,
                    display: "benchmarking".into(),
                    spellings: vec!["benchmark".into(), "benchmarking".into()],
                    created_ms: 1_790_000_000_000,
                    updated_ms: 1_790_000_000_000,
                }],
                groups_revision: 1_790_000_000_000,
                labels_notice: "labels are this server's own",
            }),
            to(&LabelsResponse {
                labels: Vec::new(),
                plain: Vec::new(),
                groups: Vec::new(),
                groups_revision: 0,
                labels_notice: "labels are this server's own",
            }),
        ],
        "LabelGroupsResponse": [
            to(&LabelGroupsResponse {
                groups: vec![vibe_talk::store::LabelGroup {
                    id: 1,
                    display: "benchmarking".into(),
                    spellings: vec!["benchmark".into(), "benchmarking".into()],
                    created_ms: 1_790_000_000_000,
                    updated_ms: 1_790_000_000_000,
                }],
                revision: 1_790_000_000_000,
                labels_notice: "labels are this server's own",
            }),
        ],
        "LabelGroupRequest": [
            to(&LabelGroupRequest {
                display: "benchmarking".into(),
                spellings: vec!["benchmark".into(), "benchmarking".into()],
            }),
        ],
        "PinsResponse": [
            to(&PinsResponse {
                channel: channel(),
                pins: vec![pin("300", false), pin("301", true), system_pin()],
                revision: 1_790_000_000_000,
                limit: 100,
                pins_notice: "pins are this server's own",
                untrusted_content_notice: "third-party text",
            }),
            to(&PinsResponse {
                channel: channel(),
                pins: Vec::new(),
                revision: 0,
                limit: 100,
                pins_notice: "pins are this server's own",
                untrusted_content_notice: "third-party text",
            }),
        ],
        "PinChangeResponse": [
            to(&PinChangeResponse {
                channel: channel(),
                message_id: MessageId("301".into()),
                pinned: true,
                changed: true,
                pin: Some(pin("301", true)),
                unpinned: vec![MessageId("200".into())],
                revision: 1_790_000_000_001,
                pins_notice: "pins are this server's own",
            }),
            to(&PinChangeResponse {
                channel: channel(),
                message_id: MessageId("301".into()),
                pinned: false,
                changed: false,
                pin: None,
                unpinned: Vec::new(),
                revision: 1_790_000_000_001,
                pins_notice: "pins are this server's own",
            }),
        ],
        // `#232 upstream-mark-read`: a channel never set, one that pushed and is failing now, and
        // one its provider refused, so every optional field is seen present and absent.
        "UpstreamClearState": [
            to(&UpstreamClearState {
                channel: channel(),
                provider_name: "Google Chat".into(),
                supported: true,
                mode: UpstreamClearMode::Off,
                enabled_at_ms: None,
                pushed: None,
                previous_cursor: None,
                last: None,
                failures: 0,
                pending: false,
                retry_at_ms: None,
                unavailable: None,
            }),
            to(&UpstreamClearState {
                channel: channel(),
                provider_name: "Google Chat".into(),
                supported: true,
                mode: UpstreamClearMode::On,
                enabled_at_ms: Some(1_790_000_000_000),
                pushed: Some(UpstreamClearAttemptView {
                    at_ms: 1_790_000_010_000,
                    message_id: MessageId("300".into()),
                    message_at_ms: 1_790_000_005_000,
                    result: UpstreamClearResult::Advanced,
                    target: Some("2026-09-25T12:00:00Z".into()),
                    previous: Some("2026-09-25T11:00:00Z".into()),
                    error: None,
                }),
                previous_cursor: Some("2026-09-25T11:00:00Z".into()),
                last: Some(UpstreamClearAttemptView {
                    at_ms: 1_790_000_060_000,
                    message_id: MessageId("301".into()),
                    message_at_ms: 1_790_000_050_000,
                    result: UpstreamClearResult::Failed,
                    target: None,
                    previous: None,
                    error: Some("Google Chat returned HTTP 502: mark-read failed".into()),
                }),
                failures: 1,
                pending: true,
                retry_at_ms: Some(1_790_000_090_000),
                unavailable: None,
            }),
            to(&UpstreamClearState {
                channel: channel(),
                provider_name: "Google Chat".into(),
                supported: true,
                mode: UpstreamClearMode::DryRun,
                enabled_at_ms: Some(1_790_000_000_000),
                pushed: None,
                previous_cursor: None,
                last: Some(UpstreamClearAttemptView {
                    at_ms: 1_790_000_010_000,
                    message_id: MessageId("300".into()),
                    message_at_ms: 1_790_000_005_000,
                    result: UpstreamClearResult::Unavailable,
                    target: None,
                    previous: None,
                    error: Some("one thread of a larger space".into()),
                }),
                failures: 0,
                pending: false,
                retry_at_ms: None,
                unavailable: Some("one thread of a larger space".into()),
            }),
        ],
        // `#240 reading-bookmark`: set above a message in a thread, set below one that is not,
        // and cleared, so `anchor` is seen as an object, with and without `thread_id`, and null.
        "BookmarkResponse": [
            to(&BookmarkResponse {
                channel: channel(),
                bookmark: bookmark(Some(BookmarkPlace::Above)),
                changed: true,
                bookmark_notice: "the bookmark is this server's own",
            }),
            to(&BookmarkResponse {
                channel: channel(),
                bookmark: bookmark(Some(BookmarkPlace::Below)),
                changed: false,
                bookmark_notice: "the bookmark is this server's own",
            }),
            to(&BookmarkResponse {
                channel: channel(),
                bookmark: bookmark(None),
                changed: true,
                bookmark_notice: "the bookmark is this server's own",
            }),
        ],
        // `#253 upstream-clear-polish`: a press that pushed, one with nothing newer to push, and
        // one whose push failed.
        "UpstreamClearNowResponse": [
            to(&UpstreamClearNowResponse {
                outcome: UpstreamClearNowOutcome::Pushed,
                message_id: Some(MessageId("300".into())),
                message_at_ms: Some(1_790_000_005_000),
                attempt: Some(UpstreamClearAttemptView {
                    at_ms: 1_790_000_010_000,
                    message_id: MessageId("300".into()),
                    message_at_ms: 1_790_000_005_000,
                    result: UpstreamClearResult::Advanced,
                    target: Some("2026-09-25T12:00:00Z".into()),
                    previous: Some("2026-09-25T11:00:00Z".into()),
                    error: None,
                }),
                state: UpstreamClearState {
                    channel: channel(),
                    provider_name: "Google Chat".into(),
                    supported: true,
                    mode: UpstreamClearMode::On,
                    enabled_at_ms: Some(1_790_000_000_000),
                    pushed: Some(UpstreamClearAttemptView {
                        at_ms: 1_790_000_010_000,
                        message_id: MessageId("300".into()),
                        message_at_ms: 1_790_000_005_000,
                        result: UpstreamClearResult::Advanced,
                        target: Some("2026-09-25T12:00:00Z".into()),
                        previous: Some("2026-09-25T11:00:00Z".into()),
                        error: None,
                    }),
                    previous_cursor: Some("2026-09-25T11:00:00Z".into()),
                    last: Some(UpstreamClearAttemptView {
                        at_ms: 1_790_000_010_000,
                        message_id: MessageId("300".into()),
                        message_at_ms: 1_790_000_005_000,
                        result: UpstreamClearResult::Advanced,
                        target: Some("2026-09-25T12:00:00Z".into()),
                        previous: Some("2026-09-25T11:00:00Z".into()),
                        error: None,
                    }),
                    failures: 0,
                    pending: false,
                    retry_at_ms: None,
                    unavailable: None,
                },
            }),
            to(&UpstreamClearNowResponse {
                outcome: UpstreamClearNowOutcome::Covered,
                message_id: Some(MessageId("300".into())),
                message_at_ms: Some(1_790_000_005_000),
                attempt: None,
                state: UpstreamClearState {
                    channel: channel(),
                    provider_name: "Google Chat".into(),
                    supported: true,
                    mode: UpstreamClearMode::DryRun,
                    enabled_at_ms: Some(1_790_000_000_000),
                    pushed: None,
                    previous_cursor: None,
                    last: None,
                    failures: 0,
                    pending: false,
                    retry_at_ms: None,
                    unavailable: None,
                },
            }),
            to(&UpstreamClearNowResponse {
                outcome: UpstreamClearNowOutcome::Failed,
                message_id: Some(MessageId("300".into())),
                message_at_ms: Some(1_790_000_005_000),
                attempt: Some(UpstreamClearAttemptView {
                    at_ms: 1_790_000_010_000,
                    message_id: MessageId("300".into()),
                    message_at_ms: 1_790_000_005_000,
                    result: UpstreamClearResult::Failed,
                    target: None,
                    previous: None,
                    error: Some("Google Chat returned HTTP 502: mark-read failed".into()),
                }),
                state: UpstreamClearState {
                    channel: channel(),
                    provider_name: "Google Chat".into(),
                    supported: true,
                    mode: UpstreamClearMode::On,
                    enabled_at_ms: Some(1_790_000_000_000),
                    pushed: None,
                    previous_cursor: None,
                    last: Some(UpstreamClearAttemptView {
                        at_ms: 1_790_000_010_000,
                        message_id: MessageId("300".into()),
                        message_at_ms: 1_790_000_005_000,
                        result: UpstreamClearResult::Failed,
                        target: None,
                        previous: None,
                        error: Some("Google Chat returned HTTP 502: mark-read failed".into()),
                    }),
                    failures: 1,
                    pending: true,
                    retry_at_ms: Some(1_790_000_040_000),
                    unavailable: None,
                },
            }),
        ],
        // `#264 voice-send-approval`: asking and saved, sending at once, and a server that keeps
        // no settings and so always asks.
        // `#457 settings-server-side`: held, forgotten (null), and none at all.
        "ClientSettings": [
            to(&ClientSettings { settings: vec![
                vibe_talk::client_settings::SyncedSetting {
                    key: "vibe-talk.voice.mark-own-read".into(),
                    value: Some("0".into()),
                    updated_ms: 1_700_000_000_000,
                },
                vibe_talk::client_settings::SyncedSetting {
                    key: "vibe-talk.voice.combine".into(),
                    value: None,
                    updated_ms: 1_700_000_001_000,
                },
            ]}),
            to(&ClientSettings { settings: vec![] }),
        ],
        // `#1840 vibe-talk-draft-sync-across-devices`: one held draft, and none.
        // `#2859`: the held draft carries its mention picks; the empty answer omits them.
        "ComposerDrafts": [
            to(&ComposerDrafts { drafts: vec![ComposerDraft {
                channel_id: "1111111111".into(),
                thread_id: "".into(),
                scope: DraftScope::Main,
                text: "a long half-written message".into(),
                mentions: vec![DraftMention { id: "U111".into(), name: "Ada Lovelace".into() }],
                device_id: "device-a".into(),
                device_label: "phone".into(),
                updated_ms: 1_700_000_000_000,
                version: 1,
            }] }),
            to(&ComposerDrafts { drafts: vec![] }),
        ],
        "PutComposerDraftRequest": [
            to(&PutComposerDraftRequest {
                thread_id: None,
                scope: DraftScope::Main,
                text: "a long half-written message".into(),
                mentions: vec![DraftMention { id: "U111".into(), name: "Ada Lovelace".into() }],
                device_id: "device-a".into(),
                device_label: "phone".into(),
                base_version: None,
            }),
            to(&PutComposerDraftRequest {
                thread_id: Some("1700.0001".into()),
                scope: DraftScope::Discuss,
                text: "a follow-up in progress".into(),
                mentions: vec![],
                device_id: "device-b".into(),
                device_label: "laptop".into(),
                base_version: Some(2),
            }),
        ],
        "PutComposerDraftResponse": [
            to(&PutComposerDraftResponse {
                draft: Some(ComposerDraft {
                    channel_id: "1111111111".into(),
                    thread_id: "".into(),
                    scope: DraftScope::Main,
                    text: "a long half-written message".into(),
                    mentions: vec![],
                    device_id: "device-a".into(),
                    device_label: "phone".into(),
                    updated_ms: 1_700_000_000_000,
                    version: 1,
                }),
                replaced: None,
            }),
            to(&PutComposerDraftResponse { draft: None, replaced: None }),
        ],
        "DeleteComposerDraftRequest": [
            to(&DeleteComposerDraftRequest { thread_id: None, scope: DraftScope::Main }),
        ],
        "VoiceSettings": [
            to(&VoiceSettings { ask_before_send: true, changeable: true }),
            to(&VoiceSettings { ask_before_send: false, changeable: true }),
            to(&VoiceSettings { ask_before_send: true, changeable: false }),
        ],
        // `#272 voice-agent-instructions`: an owner's edited copy for a hosted agent, and the
        // shipped prompt on a bridge with no store.
        "VoicePromptSettings": [
            to(&voice_prompt(true, PromptDelivery::Page)),
            to(&voice_prompt(false, PromptDelivery::Profile)),
        ],
        // `#303 voice-post-prefix`: the shipped tag, the owner's own, his empty one that turns the
        // tag off, and a server that keeps no settings.
        "VoicePostPrefix": [
            to(&post_prefix(None, true)),
            to(&post_prefix(Some("[voice] "), true)),
            to(&post_prefix(Some(""), true)),
            to(&post_prefix(None, false)),
        ],
        // `#208 persistent-cache`: a current window, and one a provider served from a copy it
        // could not bring up to date, so `as_of` is seen omitted and present.
        "MessagesResponse": [
            to(&MessagesResponse {
                channel: channel(),
                messages: vec![plain.clone(), threaded.clone()],
                complete: false,
                dismissed: vec![MessageId("300".into())],
                as_of: None,
                untrusted_content_notice: "third-party text",
            }),
            to(&MessagesResponse {
                channel: channel(),
                messages: vec![plain.clone()],
                complete: true,
                dismissed: Vec::new(),
                as_of: Some("2026-10-12T09:00:00Z".into()),
                untrusted_content_notice: "third-party text",
            }),
        ],
        // `#208 persistent-cache`: an open cache with coverage, and one switched off, so `reason`
        // and `oldest_covered` are each seen present and omitted.
        "MessageCacheStatus": [
            to(&message_cache_status(true)),
            to(&message_cache_status(false)),
            to(&MessageCacheStatus {
                ephemeral: true,
                erase_pending: false,
                reason: Some("ephemeral_trouble"),
                ..message_cache_status(true)
            }),
        ],
        "MessageCacheRequest": [
            to(&MessageCacheRequest { enabled: false }),
            to(&MessageCacheRequest { enabled: true }),
        ],
        // `#602 history-settings-and-limits`: a channel following a recent server with nothing
        // walked, and one of its own full mode, prioritized, part way back, its provider holding
        // off after a rate limit, so every optional field is seen present and absent.
        "ChannelHistoryState": [
            to(&ChannelHistoryState {
                channel_id: "C0000MAIN1".into(),
                server_mode: "recent",
                mode_override: None,
                mode: "recent",
                settable: true,
                messages: 0,
                oldest_ms: None,
                newest_ms: None,
                walking: false,
                reached_ms: None,
                complete: false,
                complete_ms: None,
                cycle_pages: 0,
                pages_per_hour: None,
                days_per_hour: None,
                eta_s: None,
                queue_position: None,
                held_until_ms: None,
                held_reason: None,
                requests_per_minute: None,
                requests_last_minute: None,
                now_ms: 1_790_000_000_000,
            }),
            to(&ChannelHistoryState {
                channel_id: "C0000MAIN1".into(),
                server_mode: "recent",
                mode_override: Some(vibe_talk::store::HistoryMode::Full),
                mode: "full",
                settable: true,
                messages: 12_400,
                oldest_ms: Some(1_760_000_000_000),
                newest_ms: Some(1_789_999_000_000),
                walking: true,
                reached_ms: Some(1_760_000_000_000),
                complete: false,
                complete_ms: Some(1_780_000_000_000),
                cycle_pages: 140,
                pages_per_hour: Some(240.5),
                days_per_hour: Some(18.2),
                eta_s: Some(5_400),
                queue_position: Some(0),
                held_until_ms: Some(1_790_000_030_000),
                held_reason: Some(vibe_talk::history_control::HoldReason::RateLimited),
                requests_per_minute: Some(20),
                requests_last_minute: Some(7),
                now_ms: 1_790_000_000_000,
            }),
        ],
        "HistoryModeRequest": [
            to(&HistoryModeRequest { mode: HistoryModeChoice::Recent }),
            to(&HistoryModeRequest { mode: HistoryModeChoice::Full }),
            to(&HistoryModeRequest { mode: HistoryModeChoice::Default }),
        ],
        // `#605 server-side-search`: a search that stopped on its budget, with a hit, beside a
        // channel the read token did not search; and one that searched a whole channel, finding
        // nothing. So every optional field is seen present and omitted.
        // `#1608 agent-transcripts-timeline`: the index, with a team beside one without.
        "TranscriptsResponse": [
            to(&TranscriptsResponse {
                transcripts: vec![
                    TranscriptThreadInfo {
                        channel: channel(),
                        thread_id: "1700.0001".into(),
                        agent: "coordx".into(),
                        team: Some("team-a".into()),
                        day: "2026-11-15".into(),
                        source: "metadata",
                    },
                    TranscriptThreadInfo {
                        channel: channel(),
                        thread_id: "1701.0001".into(),
                        agent: "lane-b".into(),
                        team: None,
                        day: "2026-11-14".into(),
                        source: "title",
                    },
                ],
                untrusted_content_notice: "third-party text",
            }),
            to(&TranscriptsResponse {
                transcripts: Vec::new(),
                untrusted_content_notice: "third-party text",
            }),
        ],
        "MentionPeopleResponse": [
            to(&MentionPeopleResponse {
                available: true,
                people: vec![
                    MentionPerson { id: "222".into(), name: "Bo".into(), bot: true, last_active_ms: 1_790_000_000_000 },
                    MentionPerson { id: "333".into(), name: "Cy Silent".into(), bot: false, last_active_ms: 1_789_000_000_000 },
                ],
            }),
            to(&MentionPeopleResponse { available: false, people: Vec::new() }),
        ],
        "SearchResponse": [
            to(&SearchResponse {
                hits: vec![Message {
                    observed_ms: Some(1_790_000_000_000),
                    ..threaded.clone()
                }],
                scopes: vec![
                    SearchScope {
                        state: "searched",
                        examined: 20_000,
                        searched_back_to_ms: Some(1_758_801_600_000),
                        held_from_ms: Some(1_755_000_000_000),
                        as_of_ms: Some(1_790_000_000_000),
                        top_level_only: true,
                        expanding: true,
                        stuck_reason: Some("no_progress"),
                        partial: 1,
                        resume_below_ms: Some(1_758_801_600_000),
                        stale_serve: true,
                        dismissed: Some(vec![MessageId("1000".into())]),
                        ..SearchScope::empty(channel())
                    },
                    SearchScope {
                        reason: Some("read_scope"),
                        ..SearchScope::empty(channel())
                    },
                ],
                transcript_hits: vec![threaded.clone()],
                resume_below_ms: Some(1_758_801_600_000),
                upstream: "none",
                untrusted_content_notice: "third-party text",
            }),
            to(&SearchResponse {
                hits: Vec::new(),
                transcript_hits: Vec::new(),
                scopes: vec![SearchScope {
                    state: "searched",
                    examined: 412,
                    searched_back_to_ms: Some(1_700_000_000_000),
                    held_from_ms: Some(1_700_000_000_000),
                    top_level_only: true,
                    whole: true,
                    capped: 1,
                    withheld: 1,
                    dismissed: Some(Vec::new()),
                    ..SearchScope::empty(channel())
                }],
                resume_below_ms: None,
                upstream: "none",
                untrusted_content_notice: "third-party text",
            }),
        ],
        // `catchup-side-agent`: a thread read and a bare channel read; an answer covering
        // unread messages beside one covering an empty window, so every optional field is
        // seen present and omitted.
        "CatchupRequest": [
            to(&CatchupRequest {
                thread_id: Some("thread-1".into()),
                view: Some("main".into()),
                since_ms: Some(1_700_000_000_000),
                message_ids: Some(vec![MessageId("1000".into())]),
            }),
            to(&CatchupRequest::default()),
        ],
        "CatchupResponse": [
            to(&CatchupResponse {
                channel: channel(),
                thread_id: Some("thread-1".into()),
                view: "thread".into(),
                window: CatchupWindow {
                    count: 12,
                    unread_count: 2,
                    read_count: 10,
                    from_id: Some(MessageId("1000".into())),
                    through_id: Some(MessageId("1011".into())),
                    truncated: true,
                    noise_hidden: 1,
                    system_hidden: 0,
                    fetch_blocked: false,
                },
                unread_ids: vec![MessageId("1010".into()), MessageId("1011".into())],
                markable_ids: vec![MessageId("1010".into())],
                footer_links: vec![CatchupFooterLink {
                    id: MessageId("1010".into()),
                    label: "09:51 · Ada".into(),
                    thread_id: Some("thread-1".into()),
                }],
                cited_ids: vec![MessageId("1010".into())],
                fresh_ids: vec![MessageId("1010".into())],
                text: "one point worth knowing".into(),
                text_html: "<p>one point worth knowing</p>".into(),
                unknown_terms: vec!["step 3A".into(), "wave Q".into()],
                // `#3457`: the configuration's spelling, with the
                // dialect beside it. A Vertex answer isn't Anthropic.
                backend: "messages_api".into(),
                dialect: Some("vertex".into()),
                model: "some-model".into(),
                stamp: CatchupStamp {
                    context_ms: 120,
                    model_ms: 3900,
                    first_token_ms: Some(300),
                    total_ms: 4050,
                    input_tokens: Some(10_000),
                    output_tokens: Some(200),
                    input_chars: 51_234,
                    output_chars: 812,
                    unknown_term_count: 2,
                },
            }),
            to(&CatchupResponse {
                channel: channel(),
                thread_id: None,
                view: "flat".into(),
                window: CatchupWindow {
                    count: 0,
                    unread_count: 0,
                    read_count: 0,
                    from_id: None,
                    through_id: None,
                    truncated: false,
                    noise_hidden: 0,
                    system_hidden: 0,
                    fetch_blocked: false,
                },
                unread_ids: Vec::new(),
                markable_ids: Vec::new(),
                footer_links: Vec::new(),
                cited_ids: Vec::new(),
                fresh_ids: Vec::new(),
                text: String::new(),
                text_html: String::new(),
                unknown_terms: Vec::new(),
                // A window that held nothing called no model, so no
                // provider stands beside the server's own words.
                backend: String::new(),
                dialect: None,
                model: String::new(),
                stamp: CatchupStamp {
                    context_ms: 3,
                    model_ms: 10,
                    first_token_ms: None,
                    total_ms: 13,
                    input_tokens: None,
                    output_tokens: None,
                    input_chars: 40,
                    output_chars: 0,
                    unknown_term_count: 0,
                },
            }),
        ],
        "CatchupPreview": [
            to(&CatchupPreview {
                channel: channel(),
                thread_id: None,
                view: "flat".into(),
                window: CatchupWindow {
                    count: 12,
                    unread_count: 2,
                    read_count: 10,
                    from_id: Some(MessageId("1000".into())),
                    through_id: Some(MessageId("1011".into())),
                    truncated: false,
                    noise_hidden: 1,
                    // `#3453`: infrastructure inside the bounds, counted
                    // rather than silently dropped. Zero elsewhere, so the
                    // validators see it present and omitted.
                    system_hidden: 3,
                    fetch_blocked: false,
                },
                unread: vec![
                    CatchupUnreadRef {
                        id: MessageId("1010".into()),
                        at_ms: Some(1_700_000_000_000),
                        label: "09:51 · Ada".into(),
                    },
                    CatchupUnreadRef {
                        id: MessageId("1011".into()),
                        at_ms: None,
                        label: "09:52 · Ben".into(),
                    },
                ],
                fetch_pending: false,
            }),
            // `#3202`: a truncated thread held at once, one page behind it.
            to(&CatchupPreview {
                channel: channel(),
                thread_id: Some("t1".into()),
                view: "thread".into(),
                window: CatchupWindow {
                    count: 99,
                    unread_count: 2,
                    read_count: 97,
                    from_id: Some(MessageId("1000".into())),
                    through_id: Some(MessageId("1098".into())),
                    truncated: true,
                    noise_hidden: 0,
                    system_hidden: 0,
                    fetch_blocked: false,
                },
                unread: vec![CatchupUnreadRef {
                    id: MessageId("1098".into()),
                    at_ms: Some(1_700_000_000_000),
                    label: "09:52 · Ben".into(),
                }],
                fetch_pending: true,
            }),
        ],
        "CatchupRecordResponse": [
            to(&CatchupRecordResponse {
                exists: true,
                thread_id: None,
                current_summary: Some(vibe_talk::contract::DiscussSummary {
                    view: "flat".into(),
                    since_ms: Some(1_700_000_000_000),
                    window: CatchupWindow {
                        count: 12,
                        unread_count: 2,
                        read_count: 10,
                        from_id: Some(MessageId("1000".into())),
                        through_id: Some(MessageId("1011".into())),
                        truncated: false,
                        noise_hidden: 1,
                        system_hidden: 0,
                    fetch_blocked: false,
                    },
                    covered_ids: vec![MessageId("1010".into())],
                    cited_ids: vec![MessageId("1010".into())],
                    cited_addresses: Some(vec!["?c=chan&v=all&m=discord:chan:1010".into()]),
                    fresh_ids: vec![MessageId("1010".into())],
                    markable_ids: vec![MessageId("1010".into())],
                    footer_links: vec![CatchupFooterLink {
                        id: MessageId("1010".into()),
                        label: "09:51 · Ada".into(),
                        thread_id: None,
                    }],
                    text: "one point".into(),
                    text_html: "<p>one point</p>".into(),
                    unknown_terms: vec!["small-elk".into()],
                    backend: "messages_api".into(),
                    dialect: Some("vertex".into()),
                    model: "some-model".into(),
                    stamp: CatchupStamp {
                        context_ms: 3,
                        model_ms: 10,
                        first_token_ms: None,
                        total_ms: 13,
                        input_tokens: None,
                        output_tokens: None,
                        input_chars: 40,
                        output_chars: 10,
                        unknown_term_count: 1,
                    },
                    created_ms: 1_700_000_000_000,
                }),
                timeline: vec![
                    vibe_talk::contract::DiscussEntry::Turn {
                        turn: vibe_talk::contract::DiscussTurn {
                            speaker: "you".into(),
                            text: "and the deploy?".into(),
                            text_html: String::new(),
                            at_ms: 1_700_000_100_000,
                        },
                    },
                    vibe_talk::contract::DiscussEntry::Summary {
                        summary: Box::new(vibe_talk::contract::DiscussSummary {
                            view: "flat".into(),
                            text: "an earlier point".into(),
                            created_ms: 1_699_999_000_000,
                            ..Default::default()
                        }),
                    },
                ],
                staleness: Some(vibe_talk::contract::CatchupStaleness {
                    new_unread: 3,
                    marked_read: 1,
                }),
            }),
            to(&CatchupRecordResponse {
                exists: false,
                thread_id: Some("thread-1".into()),
                current_summary: None,
                timeline: Vec::new(),
                staleness: None,
            }),
        ],
        "CatchupFollowupRequest": [
            to(&CatchupFollowupRequest {
                thread_id: Some("thread-1".into()),
                text: "and the deploy?".into(),
            }),
            to(&CatchupFollowupRequest::default()),
        ],
        "CatchupUpdateRequest": [
            to(&CatchupUpdateRequest {
                thread_id: Some("thread-1".into()),
                view: Some("main".into()),
            }),
            to(&CatchupUpdateRequest::default()),
        ],
        "CatchupFollowupResponse": [
            to(&CatchupFollowupResponse {
                you: vibe_talk::contract::DiscussTurn {
                    speaker: "you".into(),
                    text: "and the deploy?".into(),
                    text_html: String::new(),
                    at_ms: 1_700_000_100_000,
                },
                agent: vibe_talk::contract::DiscussTurn {
                    speaker: "agent".into(),
                    text: "it shipped".into(),
                    text_html: "<p>it shipped</p>".into(),
                    at_ms: 1_700_000_100_000,
                },
                stamp: CatchupStamp {
                    context_ms: 3,
                    model_ms: 10,
                    first_token_ms: None,
                    total_ms: 13,
                    input_tokens: None,
                    output_tokens: None,
                    input_chars: 40,
                    output_chars: 10,
                    unknown_term_count: 0,
                },
            }),
        ],
        // `#3462 wtf-grounding-page`: the glossary's bodies, roots at last.
        "GlossaryLookupRequest": [
            to(&GlossaryLookupRequest {
                selected: "alpha lane".into(),
                message_id: Some("300".into()),
                context: Some("the alpha lane ran cleanly".into()),
            }),
            to(&GlossaryLookupRequest { selected: "alpha lane".into(), ..GlossaryLookupRequest::default() }),
        ],
        "GlossaryLookupResponse": [
            to(&GlossaryLookupResponse {
                state: "found".into(),
                term: "alpha lane".into(),
                definition: Some("the crew that runs the beta sweep".into()),
                source: Some(GlossarySourceView {
                    kind: "document".into(),
                    href: "paste:synthetic-runbook".into(),
                    label: "document: Synthetic runbook".into(),
                }),
                cached: false,
                saved: true,
                reason: None,
                grounding: Some(glossary_grounding()),
            }),
            to(&GlossaryLookupResponse {
                state: "not_found".into(),
                term: "wave three".into(),
                definition: None,
                source: None,
                cached: false,
                saved: false,
                reason: Some("Searched recent messages.".into()),
                grounding: None,
            }),
            // A budget that ran out isn't a miss.
            to(&GlossaryLookupResponse {
                state: "unattempted".into(),
                term: "wave three".into(),
                definition: None,
                source: None,
                cached: false,
                saved: false,
                reason: Some("the resolution's model budget ran out before this term".into()),
                grounding: None,
            }),
        ],
        "GlossaryTermsResponse": [
            to(&GlossaryTermsResponse {
                terms: vec![GlossaryTermView {
                    term: "alpha lane".into(),
                    definition: "the crew that runs the beta sweep".into(),
                    source: Some(GlossarySourceView {
                        kind: "link".into(),
                        href: "https://example.test/alpha#L12".into(),
                        label: "alpha.rs".into(),
                    }),
                    origin: "dynamic".into(),
                    case_sensitive: false,
                    meanings: vec![
                        GlossaryMeaningView {
                            definition: "the nightly crew".into(),
                            source: None,
                            origin: "dynamic".into(),
                            from_ms: Some(1_767_744_000_000),
                            from_date: None,
                            start_known: false,
                            until_ms: Some(1_773_532_800_000),
                            until_date: Some("2026-03-15".into()),
                            until_known: true,
                            dependencies: Vec::new(),
                            uses: 2,
                        },
                        GlossaryMeaningView {
                            definition: "the crew that runs the beta sweep".into(),
                            source: None,
                            origin: "dynamic".into(),
                            from_ms: Some(1_773_532_800_000),
                            from_date: Some("2026-03-15".into()),
                            start_known: true,
                            until_ms: None,
                            until_date: None,
                            until_known: false,
                            dependencies: vec!["wave three".into()],
                            uses: 1,
                        },
                    ],
                    proposals: vec![GlossaryProposalView {
                        definition: None,
                        source: None,
                        signals: vec!["stale_press".into()],
                        requires_person: false,
                    }],
                    first_seen: Some(GlossaryUseView {
                        at_ms: 1_767_312_000_000,
                        source: GlossarySourceView {
                            kind: "message".into(),
                            href: "?c=100&v=main&m=discord:100:300".into(),
                            label: "message 300".into(),
                        },
                    }),
                    latest_seen: None,
                    grounding: glossary_grounding(),
                }],
            }),
            to(&GlossaryTermsResponse { terms: Vec::new() }),
        ],
        "GlossaryGroundingResponse": [
            to(&GlossaryGroundingResponse {
                term: "alpha lane".into(),
                grounding: GlossaryGroundingView { at_ms: Some(1_770_000_000_000), ..glossary_grounding() },
            }),
            to(&GlossaryGroundingResponse {
                term: "gate".into(),
                grounding: GlossaryGroundingView {
                    status: "grounded".into(),
                    reason: None,
                    dependencies: Vec::new(),
                    unattempted: 0,
                    at_ms: None,
                },
            }),
        ],
        "GlossaryUnderstandingResponse": [
            to(&GlossaryUnderstandingResponse {
                days: 7,
                runs: vec![GlossaryUnderstandingRunView {
                    day: "2026-12-29".into(),
                    period_start_ms: 1_798_477_200_000,
                    period_end_ms: 1_798_563_600_000,
                    outcome: "summarised".into(),
                    truncated: true,
                    measurement: "reported".into(),
                    unknowns_source: "merge".into(),
                    extractor: vibe_talk::understanding::EXTRACTOR.into(),
                    attribution: "summary gemini_api/model-b · chunks messages_api (vertex)/model-a".into(),
                    shown_messages: 400,
                    unknown_terms: 2,
                    candidates: 9,
                    terms: vec![
                        GlossaryUnderstandingTermView {
                            term: "wave three".into(),
                            occurrences: 4,
                            unknown: true,
                            origin: None,
                            status: "dangling".into(),
                            reason: Some("no_definition".into()),
                            in_warmup: Some(false),
                        },
                        GlossaryUnderstandingTermView {
                            term: "quiesce".into(),
                            occurrences: 1,
                            unknown: true,
                            origin: Some("reviewed".into()),
                            status: "reported_unknown_defined".into(),
                            reason: None,
                            in_warmup: None,
                        },
                    ],
                    terms_omitted: 3,
                }],
                torn_lines: 1,
            }),
            to(&GlossaryUnderstandingResponse { days: 7, runs: Vec::new(), torn_lines: 0 }),
        ],
        "VibeTalkV1ClientFrame": [
            to(&VibeTalkV1ClientFrame::AudioStart),
            to(&VibeTalkV1ClientFrame::AudioEnd),
            to(&VibeTalkV1ClientFrame::Prompt { text: "hi".into() }),
            to(&VibeTalkV1ClientFrame::Interrupt),
            to(&VibeTalkV1ClientFrame::Quit),
            to(&VibeTalkV1ClientFrame::Replay {
                text: "You are resuming an earlier voice conversation.".into(),
                lines: 2,
                dropped: 0,
                words: 9,
            }),
        ],
    })
}

fn root_names(schema: &Value) -> Vec<String> {
    schema["anyOf"]
        .as_array()
        .expect("the document lists its roots")
        .iter()
        .map(|root| {
            root["$ref"]
                .as_str()
                .and_then(|r| r.strip_prefix("#/$defs/"))
                .expect("every root is a named definition")
                .to_owned()
        })
        .collect()
}

#[test]
fn the_checked_in_schema_matches_the_rust_types() {
    check_or_update("vibe-talk.schema.json", &vibe_talk::contract::schema_text());
}

#[test]
fn the_checked_in_samples_match_what_the_rust_types_serialize() {
    let mut text = serde_json::to_string_pretty(&samples()).expect("samples serialize");
    text.push('\n');
    check_or_update("samples.json", &text);
}

#[test]
fn every_root_has_samples_and_every_sample_names_a_root() {
    let roots = root_names(&vibe_talk::contract::schema_document());
    let samples = samples();
    let sampled: Vec<&String> = samples.as_object().expect("an object").keys().collect();
    let mut expected: Vec<&String> = roots.iter().collect();
    expected.sort();
    assert_eq!(
        sampled, expected,
        "roots and samples must correspond one to one"
    );
}

#[test]
fn the_document_is_deterministic() {
    assert_eq!(
        vibe_talk::contract::schema_text(),
        vibe_talk::contract::schema_text()
    );
}

#[test]
fn server_frames_round_trip_and_an_unknown_optional_field_is_ignored() {
    let frame: VibeTalkV1ServerFrame = serde_json::from_value(json!({
        "type": "turn_complete",
        "turn": 3,
        "interrupted": false,
        "future_field": "ignored"
    }))
    .expect("a known frame with an extra field decodes");
    assert_eq!(
        frame,
        VibeTalkV1ServerFrame::TurnComplete {
            turn: Some(3),
            interrupted: Some(false)
        }
    );
    assert_eq!(
        serde_json::to_value(VibeTalkV1ClientFrame::Prompt { text: "x".into() }).unwrap(),
        json!({ "type": "prompt", "text": "x" })
    );
}

/// The generated browser validators accept every sample above and refuse broken ones. Like the
/// page suites, this FAILS when Node is missing rather than skipping: it needs no packages for the
/// checked-in `web/contract.js`, and the pinned esbuild to build its ES module twin
/// `web/src/contract/` (`#624 voice-page-modularity`).
#[test]
fn the_browser_validators_accept_the_samples_and_refuse_broken_values() {
    const SUITE: &str = "tests/js/contract.test.mjs";
    let output = std::process::Command::new("node")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        // The assertions below parse TAP; Node's default reporter varies by version.
        .arg("--test-reporter=tap")
        .arg(SUITE)
        .output()
        .unwrap_or_else(|error| panic!("could not run node, which {SUITE} needs: {error}"));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{SUITE} failed:\n{text}");
    assert!(
        text.contains("# fail 0"),
        "{SUITE} reported failures:\n{text}"
    );
    assert!(
        !text.contains("# pass 0\n"),
        "{SUITE} collected no tests:\n{text}"
    );
}
