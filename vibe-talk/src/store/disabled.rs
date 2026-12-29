//! The store a server runs with when no storage is configured: one that refuses.
//!
//! There are three things a server could do when `storage.path` is unset, and two of them are
//! wrong. It could keep state in memory, which looks like it works and loses everything on the
//! next restart — the worst outcome, because the loss is invisible until it matters. It could
//! pick a path itself, which puts the owner's speech somewhere he did not choose, quite possibly
//! inside a container image that is rebuilt weekly. Or it can refuse, loudly and specifically,
//! naming the setting to add.
//!
//! It refuses. That is the same posture [`crate::elevenlabs::credentials`] takes toward a missing
//! API key, for the same reason: an unconfigured feature must be distinguishable from a broken
//! one.

use async_trait::async_trait;

use super::{
    Bookmark, BookmarkAnchor, BookmarkChange, CachedSummary, ChannelAlias, ConversationId,
    ConversationSummary, Dismissal, PinChange, PinSnapshot, Pins, ReadMark, StateStore, StoreError,
    SummaryKey, ThreadPinChange, ThreadPins, ToolJournalEntry, TranscriptCursor, TranscriptPage,
    Turn, UpstreamClearAttempt, UpstreamClearMode, UpstreamClearSetting,
};
use super::{HistoryMode, HistoryModeSetting, LabelGroups};
use crate::model::{ChannelId, MessageId};
use crate::voice_agent::OwnerPrompt;

/// The setting whose absence installs [`DisabledStore`].
pub const SETTING: &str = "storage.path";

/// A store that holds nothing and says so.
#[derive(Clone, Copy, Debug, Default)]
pub struct DisabledStore;

fn refuse<T>() -> Result<T, StoreError> {
    Err(StoreError::Unavailable(SETTING))
}

#[async_trait]
impl StateStore for DisabledStore {
    fn describe(&self) -> String {
        format!("no durable state ({SETTING} is not configured)")
    }

    async fn check_writable(&self) -> Result<String, StoreError> {
        refuse()
    }

    async fn append_turn(&self, _: &ConversationId, _: &Turn) -> Result<i64, StoreError> {
        refuse()
    }

    async fn conversations(&self) -> Result<Vec<ConversationSummary>, StoreError> {
        refuse()
    }

    async fn turns(&self, _: &ConversationId) -> Result<Vec<Turn>, StoreError> {
        refuse()
    }

    async fn transcript(
        &self,
        _: u16,
        _: Option<&TranscriptCursor>,
        _: bool,
    ) -> Result<TranscriptPage, StoreError> {
        // A refusal rather than an empty page, which is the whole posture of this module: "you
        // have said nothing yet" and "this server keeps no record of what you say" are different
        // facts, and a screen that cannot tell them apart will quietly claim the first.
        refuse()
    }

    async fn forget_conversation(&self, _: &ConversationId) -> Result<(), StoreError> {
        refuse()
    }

    async fn forget_all_conversations(&self) -> Result<u64, StoreError> {
        refuse()
    }

    async fn append_tool_journal(
        &self,
        _: &ConversationId,
        _: &ToolJournalEntry,
    ) -> Result<(), StoreError> {
        refuse()
    }

    async fn tool_journal(&self, _: &ConversationId) -> Result<Vec<ToolJournalEntry>, StoreError> {
        refuse()
    }

    async fn read_mark(&self, _: &ChannelId) -> Result<Option<ReadMark>, StoreError> {
        refuse()
    }

    async fn read_marks(&self) -> Result<Vec<ReadMark>, StoreError> {
        refuse()
    }

    async fn mark_read_at(
        &self,
        _: &ChannelId,
        _: &MessageId,
        _: Option<i64>,
    ) -> Result<super::ReadMarkChange, StoreError> {
        refuse()
    }

    async fn forget_read_mark(&self, _: &ChannelId) -> Result<i64, StoreError> {
        refuse()
    }

    async fn read_mark_epochs(&self) -> Result<Vec<(ChannelId, i64)>, StoreError> {
        refuse()
    }

    async fn keep_post_key(&self, _: &str, _: &str, _: i64) -> Result<(), StoreError> {
        refuse()
    }

    async fn kept_post_keys(&self, _: i64) -> Result<Vec<(String, i64)>, StoreError> {
        refuse()
    }

    async fn keep_reply_pointer(
        &self,
        _: &ChannelId,
        _: &MessageId,
        _: &MessageId,
        _: i64,
    ) -> Result<(), StoreError> {
        refuse()
    }

    async fn reply_pointers(&self) -> Result<Vec<(MessageId, MessageId)>, StoreError> {
        refuse()
    }

    async fn channel_aliases(&self) -> Result<Vec<ChannelAlias>, StoreError> {
        refuse()
    }

    async fn added_channels(&self) -> Result<Vec<crate::store::AddedChannel>, StoreError> {
        refuse()
    }

    async fn add_channel(
        &self,
        _: &ChannelId,
        _: &str,
        _: bool,
        _: Option<&str>,
        _: i64,
    ) -> Result<(), StoreError> {
        refuse()
    }

    async fn remove_added_channel(&self, _: &ChannelId) -> Result<(), StoreError> {
        refuse()
    }

    async fn hidden_channels(&self) -> Result<Vec<ChannelId>, StoreError> {
        refuse()
    }

    async fn hide_channel(&self, _: &ChannelId, _: i64) -> Result<(), StoreError> {
        refuse()
    }

    async fn unhide_channel(&self, _: &ChannelId) -> Result<(), StoreError> {
        refuse()
    }

    async fn set_channel_alias(&self, _: &ChannelId, _: &str) -> Result<ChannelAlias, StoreError> {
        refuse()
    }

    async fn clear_channel_alias(&self, _: &ChannelId) -> Result<(), StoreError> {
        refuse()
    }

    async fn dismissal_marks(&self, _: &ChannelId) -> Result<Vec<Dismissal>, StoreError> {
        refuse()
    }

    async fn dismiss(&self, _: &ChannelId, _: &[MessageId]) -> Result<u64, StoreError> {
        refuse()
    }

    async fn restore(&self, _: &ChannelId, _: &[MessageId]) -> Result<u64, StoreError> {
        refuse()
    }

    async fn own_decided(
        &self,
        _: &ChannelId,
        _: &[MessageId],
    ) -> Result<Vec<MessageId>, StoreError> {
        refuse()
    }

    async fn decide_own(
        &self,
        _: &ChannelId,
        _: &[MessageId],
        _: bool,
    ) -> Result<Vec<MessageId>, StoreError> {
        refuse()
    }

    async fn own_not_done(&self) -> Result<Vec<(ChannelId, Vec<MessageId>)>, StoreError> {
        refuse()
    }

    async fn dismiss_own(
        &self,
        _: &ChannelId,
        _: &[MessageId],
    ) -> Result<Vec<MessageId>, StoreError> {
        refuse()
    }

    async fn noise_rules(&self) -> Result<Option<Vec<String>>, StoreError> {
        // A refusal, not `Ok(None)`. The caller that wants the defaults when nothing is stored
        // (`noise::current_rules`) asks for them by name; answering "never saved" here would let
        // a settings screen believe it could save.
        refuse()
    }

    async fn set_noise_rules(&self, _: &[String]) -> Result<Vec<String>, StoreError> {
        refuse()
    }

    async fn ask_before_send(&self) -> Result<Option<bool>, StoreError> {
        // A refusal, not `Ok(None)`, for the noise rules' reason: Settings must not believe it
        // could save a choice. `send_approval::current` applies the configured default by name.
        refuse()
    }

    async fn set_ask_before_send(&self, _: bool) -> Result<bool, StoreError> {
        refuse()
    }

    async fn client_settings(
        &self,
    ) -> Result<Vec<crate::client_settings::SyncedSetting>, StoreError> {
        // A refusal, not an empty document: an empty answer would tell the page the
        // server holds nothing and invite it to seed into a store that cannot keep it.
        refuse()
    }

    async fn apply_client_settings(
        &self,
        _: &[(String, Option<String>)],
        _: &[(String, String)],
    ) -> Result<
        (
            Vec<crate::client_settings::SyncedSetting>,
            Vec<crate::client_settings::SyncedSetting>,
        ),
        StoreError,
    > {
        refuse()
    }

    async fn owner_prompt(&self) -> Result<Option<OwnerPrompt>, StoreError> {
        // A refusal, not `Ok(None)`, for the noise rules' reason: Settings must not believe it
        // could save. `voice_prompt::current` applies the shipped prompt by name.
        refuse()
    }

    async fn set_owner_prompt(&self, _: &OwnerPrompt) -> Result<OwnerPrompt, StoreError> {
        refuse()
    }

    async fn discuss_record(
        &self,
        _: &ChannelId,
        _: &str,
    ) -> Result<Option<crate::contract::DiscussRecord>, StoreError> {
        refuse()
    }

    async fn put_discuss_record(
        &self,
        _: &ChannelId,
        _: &str,
        _: &crate::contract::DiscussRecord,
    ) -> Result<(), StoreError> {
        refuse()
    }

    async fn composer_drafts(
        &self,
        _: &ChannelId,
    ) -> Result<Vec<crate::contract::ComposerDraft>, StoreError> {
        refuse()
    }

    async fn put_composer_draft(
        &self,
        _: &ChannelId,
        _: &str,
        _: crate::contract::DraftScope,
        _: &str,
        _: &[crate::contract::DraftMention],
        _: &str,
        _: &str,
    ) -> Result<
        (
            Option<crate::contract::ComposerDraft>,
            Option<crate::contract::ComposerDraft>,
        ),
        StoreError,
    > {
        refuse()
    }

    async fn delete_composer_draft(
        &self,
        _: &ChannelId,
        _: &str,
        _: crate::contract::DraftScope,
    ) -> Result<(), StoreError> {
        refuse()
    }

    async fn clear_channel_drafts(&self, _: &ChannelId) -> Result<(), StoreError> {
        refuse()
    }

    async fn post_prefix(&self) -> Result<Option<String>, StoreError> {
        // A refusal, not `Ok(None)`, for the noise rules' reason: Settings must not believe it
        // could save. `post_prefix::current` applies the shipped tag by name.
        refuse()
    }

    async fn set_post_prefix(&self, _: Option<&str>) -> Result<Option<String>, StoreError> {
        refuse()
    }

    async fn noise_exemptions(&self, _: &ChannelId) -> Result<Vec<MessageId>, StoreError> {
        refuse()
    }

    async fn exempt_from_noise(&self, _: &ChannelId, _: &[MessageId]) -> Result<u64, StoreError> {
        refuse()
    }

    async fn pins(&self, _: &ChannelId) -> Result<Pins, StoreError> {
        // A refusal, not an empty list: "nothing is pinned" and "this server cannot keep a pin"
        // are different facts, and a page told the first would offer a Pin that cannot work.
        refuse()
    }

    async fn pins_revision(&self, _: &ChannelId) -> Result<i64, StoreError> {
        refuse()
    }

    async fn pin(&self, _: &ChannelId, _: &PinSnapshot) -> Result<PinChange, StoreError> {
        refuse()
    }

    async fn unpin(&self, _: &ChannelId, _: &MessageId) -> Result<PinChange, StoreError> {
        refuse()
    }

    async fn thread_class(
        &self,
        _: &ChannelId,
        _: &str,
    ) -> Result<Option<crate::transcripts::ThreadClass>, StoreError> {
        refuse()
    }

    async fn set_thread_class(
        &self,
        _: &ChannelId,
        _: &str,
        _: &crate::transcripts::ThreadClass,
    ) -> Result<(), StoreError> {
        refuse()
    }

    async fn transcript_threads(&self) -> Result<Vec<super::TranscriptThreadRow>, StoreError> {
        refuse()
    }

    async fn transcript_thread_ids(&self, _: &ChannelId) -> Result<Vec<String>, StoreError> {
        refuse()
    }

    async fn channel_transcript_threads(
        &self,
        _: &ChannelId,
    ) -> Result<Vec<super::TranscriptThreadRow>, StoreError> {
        refuse()
    }

    async fn record_system_thread(
        &self,
        _: &ChannelId,
        _: &super::SystemThreadRecord,
    ) -> Result<super::SystemThreadRow, StoreError> {
        // The refusal is the feature's own rule (`#3453`): with nowhere to
        // record a classable thread, the request loop posts nothing.
        refuse()
    }

    async fn system_thread(
        &self,
        _: &ChannelId,
        _: &str,
    ) -> Result<Option<super::SystemThreadRow>, StoreError> {
        refuse()
    }

    async fn system_threads(
        &self,
        _: &ChannelId,
    ) -> Result<Vec<super::SystemThreadRow>, StoreError> {
        refuse()
    }

    async fn definition_thread(
        &self,
        _: &ChannelId,
        _: &str,
    ) -> Result<Option<super::SystemThreadRow>, StoreError> {
        refuse()
    }

    async fn surface_system_thread(
        &self,
        _: &ChannelId,
        _: &str,
    ) -> Result<Option<super::SystemThreadRow>, StoreError> {
        refuse()
    }

    async fn thread_pins(&self, _: &ChannelId) -> Result<ThreadPins, StoreError> {
        refuse()
    }

    async fn thread_pins_revision(&self, _: &ChannelId) -> Result<i64, StoreError> {
        refuse()
    }

    async fn set_thread_pin(
        &self,
        _: &ChannelId,
        _: &str,
        _: bool,
    ) -> Result<ThreadPinChange, StoreError> {
        refuse()
    }

    async fn label_groups(&self) -> Result<LabelGroups, StoreError> {
        refuse()
    }

    async fn create_label_group(&self, _: &str, _: &[String]) -> Result<LabelGroups, StoreError> {
        refuse()
    }

    async fn update_label_group(
        &self,
        _: i64,
        _: &str,
        _: &[String],
    ) -> Result<LabelGroups, StoreError> {
        refuse()
    }

    async fn dissolve_label_group(&self, _: i64) -> Result<LabelGroups, StoreError> {
        refuse()
    }

    async fn message_labels(&self) -> Result<super::MessageLabels, StoreError> {
        refuse()
    }

    async fn set_message_label(
        &self,
        _: &ChannelId,
        _: &MessageId,
        _: &str,
        _: bool,
    ) -> Result<super::MessageLabelChange, StoreError> {
        refuse()
    }

    async fn bookmark(&self, _: &ChannelId) -> Result<Bookmark, StoreError> {
        // A refusal, not "no bookmark", for the pins' reason: a page told there is none would offer
        // to set one that cannot be kept. `#240 reading-bookmark`.
        refuse()
    }

    async fn set_bookmark(
        &self,
        _: &ChannelId,
        _: Option<&BookmarkAnchor>,
        _: Option<i64>,
    ) -> Result<BookmarkChange, StoreError> {
        refuse()
    }

    async fn cached_summary(&self, _: &SummaryKey) -> Result<Option<CachedSummary>, StoreError> {
        refuse()
    }

    async fn summaries_with_prefix(
        &self,
        _: &str,
        _: &str,
        _: u32,
    ) -> Result<Vec<(SummaryKey, CachedSummary)>, StoreError> {
        refuse()
    }

    async fn cache_summary(
        &self,
        _: &SummaryKey,
        _: &str,
        _: Option<u32>,
    ) -> Result<(), StoreError> {
        refuse()
    }

    async fn touch_summary(&self, _: &SummaryKey) -> Result<bool, StoreError> {
        refuse()
    }

    async fn rekey_summaries(&self, _: &str, _: &str, _: u32) -> Result<u64, StoreError> {
        refuse()
    }

    async fn forget_channel_summaries(&self, _: &ChannelId) -> Result<u64, StoreError> {
        refuse()
    }

    async fn forget_summaries_for(
        &self,
        _: &str,
        _: &ChannelId,
        _: &MessageId,
        _: Option<u64>,
    ) -> Result<u64, StoreError> {
        refuse()
    }

    async fn forget_summaries_except(&self, _: &str) -> Result<u64, StoreError> {
        refuse()
    }

    async fn upstream_clear_settings(&self) -> Result<Vec<UpstreamClearSetting>, StoreError> {
        // A refusal, not an empty list: Settings must not offer a switch this server cannot keep,
        // and the server cannot act on a setting it would forget at the next restart.
        refuse()
    }

    async fn set_upstream_clear_mode(
        &self,
        _: &ChannelId,
        _: UpstreamClearMode,
        _: i64,
    ) -> Result<UpstreamClearSetting, StoreError> {
        refuse()
    }

    async fn record_upstream_clear(
        &self,
        _: &ChannelId,
        _: &UpstreamClearAttempt,
    ) -> Result<(), StoreError> {
        refuse()
    }

    async fn history_modes(&self) -> Result<Vec<HistoryModeSetting>, StoreError> {
        // A refusal, as for upstream-clear: a choice this server would forget at the next
        // restart is not offered.
        refuse()
    }

    async fn set_history_mode(
        &self,
        _: &ChannelId,
        _: Option<HistoryMode>,
        _: i64,
    ) -> Result<(), StoreError> {
        refuse()
    }

    async fn thread_hues(
        &self,
        _: &ChannelId,
    ) -> Result<Vec<crate::thread_hues::AssignedHue>, StoreError> {
        refuse()
    }

    async fn ensure_thread_hues(
        &self,
        _: &ChannelId,
        _: &[crate::thread_hues::HueRef],
    ) -> Result<Vec<crate::thread_hues::AssignedHue>, StoreError> {
        refuse()
    }

    async fn seed_thread_hues(
        &self,
        _: &ChannelId,
        _: &[(crate::thread_hues::HueRef, u16)],
    ) -> Result<u64, StoreError> {
        refuse()
    }

    async fn purge_everything(&self) -> Result<(), StoreError> {
        refuse()
    }
}

#[cfg(test)]
mod tests {
    use super::super::Speaker;
    use super::*;

    #[tokio::test]
    async fn every_operation_refuses_and_names_the_setting_to_add() {
        let store = DisabledStore;
        let id = ConversationId::parse("conv").expect("valid");
        let channel = ChannelId("1111111111".to_owned());
        let message = MessageId("1000000000000000200".to_owned());

        let errors: Vec<StoreError> = vec![
            store
                .append_turn(&id, &Turn::now(Speaker::You, "hi"))
                .await
                .expect_err("append"),
            store.conversations().await.expect_err("list"),
            store.turns(&id).await.expect_err("turns"),
            store
                .transcript(10, None, true)
                .await
                .expect_err("transcript"),
            store.forget_conversation(&id).await.expect_err("forget"),
            store
                .forget_all_conversations()
                .await
                .expect_err("forget all"),
            store.read_mark(&channel).await.expect_err("mark"),
            store.read_marks().await.expect_err("marks"),
            store
                .mark_read(&channel, &message)
                .await
                .expect_err("mark read"),
            store.forget_read_mark(&channel).await.expect_err("unmark"),
            store.channel_aliases().await.expect_err("aliases"),
            store
                .set_channel_alias(&channel, "the build channel")
                .await
                .expect_err("set alias"),
            store
                .clear_channel_alias(&channel)
                .await
                .expect_err("clear alias"),
            store.dismissals(&channel).await.expect_err("dismissals"),
            store
                .dismiss(&channel, std::slice::from_ref(&message))
                .await
                .expect_err("dismiss"),
            store
                .restore(&channel, std::slice::from_ref(&message))
                .await
                .expect_err("restore"),
            store.noise_rules().await.expect_err("noise rules"),
            store
                .set_noise_rules(&["Working…".to_owned()])
                .await
                .expect_err("set noise rules"),
            store
                .noise_exemptions(&channel)
                .await
                .expect_err("noise exemptions"),
            store
                .exempt_from_noise(&channel, std::slice::from_ref(&message))
                .await
                .expect_err("exempt from noise"),
            store.pins(&channel).await.expect_err("pins"),
            store
                .pins_revision(&channel)
                .await
                .expect_err("pins revision"),
            store
                .pin(
                    &channel,
                    &super::super::PinSnapshot {
                        message_id: message.clone(),
                        author: "someone".to_owned(),
                        author_id: crate::model::UserId("7".to_owned()),
                        author_is_bot: false,
                        content: "hello".to_owned(),
                        truncated: false,
                        timestamp: "2026-10-04T12:00:00Z".to_owned(),
                        thread_id: None,
                        thread_root: false,
                    },
                )
                .await
                .expect_err("pin"),
            store.unpin(&channel, &message).await.expect_err("unpin"),
            store.bookmark(&channel).await.expect_err("bookmark"),
            store
                .set_bookmark(
                    &channel,
                    Some(&super::super::BookmarkAnchor {
                        message_id: message.clone(),
                        place: super::super::BookmarkPlace::Above,
                        timestamp: "2026-10-04T12:00:00Z".to_owned(),
                        thread_id: None,
                    }),
                    None,
                )
                .await
                .expect_err("set bookmark"),
            store
                .set_bookmark(&channel, None, Some(0))
                .await
                .expect_err("clear bookmark"),
            store
                .upstream_clear_settings()
                .await
                .expect_err("upstream clear settings"),
            store
                .set_upstream_clear_mode(&channel, UpstreamClearMode::On, 1)
                .await
                .expect_err("set upstream clear mode"),
            store
                .record_upstream_clear(
                    &channel,
                    &UpstreamClearAttempt {
                        at_ms: 1,
                        message: message.clone(),
                        message_ms: 1,
                        result: super::super::UpstreamClearResult::Advanced,
                        target: None,
                        previous: None,
                        error: None,
                    },
                )
                .await
                .expect_err("record upstream clear"),
            // `#3453`: no classable thread, so the request loop posts nothing.
            store
                .record_system_thread(
                    &channel,
                    &super::super::SystemThreadRecord {
                        thread_id: "t1".to_owned(),
                        system: crate::system_threads::SystemThread {
                            kind: crate::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                            source: crate::system_threads::SOURCE_OWN_RECORD.to_owned(),
                        },
                        week: Some("2026-12-21".to_owned()),
                        root_message_id: Some(message.clone()),
                    },
                )
                .await
                .expect_err("record system thread"),
            store
                .system_thread(&channel, "t1")
                .await
                .expect_err("system thread"),
            store
                .system_threads(&channel)
                .await
                .expect_err("system threads"),
            store
                .definition_thread(&channel, "2026-12-21")
                .await
                .expect_err("definition thread"),
            store
                .surface_system_thread(&channel, "t1")
                .await
                .expect_err("surface system thread"),
            store.purge_everything().await.expect_err("purge"),
        ];
        for error in errors {
            assert_eq!(error.code(), "storage_not_configured", "{error}");
            assert!(
                error.to_string().contains(SETTING),
                "the operator must be told which setting to add: {error}"
            );
        }
    }
}
