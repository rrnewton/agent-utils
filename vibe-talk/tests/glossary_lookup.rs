//! `POST /api/v1/channels/{id}/glossary/lookup` and `GET /api/v1/glossary/terms`:
//! one WTF press. `#2156 vibe-talk-wtf-glossary-lookup`.
//!
//! Through the real router with only the model stubbed (the FakeSummarizer):
//! evidence comes from the real message cache, the chat fake's read count
//! stays frozen (cache-only), a found term persists as a dynamic entry and
//! then answers from the cache with no second model call.

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::{json, Value};
use tower::ServiceExt as _;
use vibe_talk::auth::Scope;
use vibe_talk::chat::{ChatClient, ChatError, ChatIdentity};
use vibe_talk::model::{ChannelId, Message, MessageId, UserId};
use vibe_talk::testing::{self, READ_TOKEN, WRITE_CHANNEL, WRITE_TOKEN};
use vibe_talk::threads::{TimelinePage, TimelineRequest, TimelineView};

fn base_ms() -> i64 {
    vibe_talk::clock::instant_ms("2026-09-20T00:00:00Z").expect("base instant")
}

fn message(seq: i64, content: &str) -> Message {
    let ms = base_ms() + seq * 1_000;
    let numeric = MessageId::at_time_ms(ms).numeric().expect("snowflake");
    Message {
        system: None,
        edited_timestamp: None,
        id: MessageId(numeric.to_string()),
        channel_id: ChannelId(WRITE_CHANNEL.to_owned()),
        author: format!("author-{seq}"),
        author_id: UserId("7".to_owned()),
        author_is_bot: false,
        timestamp: vibe_talk::clock::iso_from_ms(ms),
        spoken_time: String::new(),
        reply_to: None,
        content: content.to_owned(),
        spoken_content: String::new(),
        content_html: String::new(),
        noise: false,
        bridge_warning: false,
        labels: Vec::new(),
        plain_labels: Vec::new(),
        manual_labels: Vec::new(),
        thread: None,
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

#[derive(Default)]
struct Backend {
    messages: Mutex<Vec<Message>>,
    timeline_reads: Mutex<usize>,
}

impl Backend {
    fn reads(&self) -> usize {
        *self.timeline_reads.lock().expect("reads")
    }
}

#[async_trait::async_trait]
impl ChatClient for Backend {
    fn provider_name(&self) -> &str {
        "Glossary Test"
    }
    fn supports_threading(&self) -> bool {
        true
    }
    async fn identity(&self) -> Result<ChatIdentity, ChatError> {
        Ok(ChatIdentity {
            id: "7".to_owned(),
            username: "Reader".to_owned(),
            workspace: None,
        })
    }
    async fn fetch_page(
        &self,
        _channel: &ChannelId,
        _limit: u16,
        _before: Option<&MessageId>,
        _after: Option<&MessageId>,
    ) -> Result<Vec<Message>, ChatError> {
        Ok(vec![])
    }
    async fn fetch_timeline(
        &self,
        channel: &ChannelId,
        request: &TimelineRequest,
    ) -> Result<TimelinePage, ChatError> {
        *self.timeline_reads.lock().expect("reads") += 1;
        // Channel-aware (`#3463`): another channel's messages only
        // reach a read of that channel, which is what lets a fixture
        // prove retrieval saw context the glossary didn't file.
        let all: Vec<Message> = self
            .messages
            .lock()
            .expect("messages")
            .iter()
            .filter(|held| held.channel_id == *channel)
            .cloned()
            .collect();
        let limit = usize::from(request.limit.max(1));
        let end = match &request.before {
            Some(cursor) => all
                .iter()
                .position(|held| held.id.as_str() == cursor)
                .unwrap_or(all.len()),
            None => all.len(),
        };
        let start = end.saturating_sub(limit);
        let page = all[start..end].to_vec();
        Ok(TimelinePage {
            messages: page.clone(),
            has_threads: true,
            has_more: start > 0,
            next_before: (start > 0)
                .then(|| page.first().map(|held| held.id.as_str().to_owned()))
                .flatten(),
            ..TimelinePage::default()
        })
    }
    async fn post_message(
        &self,
        _channel: &ChannelId,
        _content: &str,
        _reply: Option<&MessageId>,
    ) -> Result<Message, ChatError> {
        Err(ChatError::Refused("read-only fixture".to_owned()))
    }
}

fn backend_with(messages: Vec<Message>) -> Arc<Backend> {
    let backend = Arc::new(Backend::default());
    *backend.messages.lock().expect("messages") = messages;
    backend
}

async fn cached_state(
    backend: Arc<Backend>,
    with_backend: bool,
) -> (
    vibe_talk::state::AppState,
    Arc<vibe_talk::summarize::fake::FakeSummarizer>,
    testing::TempDir,
) {
    cached_state_with(backend, with_backend, "").await
}

/// [`cached_state`] with extra configuration appended (e.g. a `[summaries]` table).
async fn cached_state_with(
    backend: Arc<Backend>,
    with_backend: bool,
    extra: &str,
) -> (
    vibe_talk::state::AppState,
    Arc<vibe_talk::summarize::fake::FakeSummarizer>,
    testing::TempDir,
) {
    let dir = testing::TempDir::new("glossary-lookup");
    let store_path = dir.path().join("store.db");
    let text = format!(
        "{}\n[storage]\npath = \"{}\"\n{extra}",
        testing::config_toml(),
        store_path.display()
    );
    let (mut state, _discord, _store, summarizer) = testing::state_with_summarizer(&text);
    state.replace_chat(backend);
    let clock = testing::ManualClock::at(base_ms() + 3_600_000);
    let mut state = testing::with_message_cache(state, dir.path(), clock).await;
    if with_backend {
        state.catchup_summarizer = Some(summarizer.clone());
        state.catchup_model = Some(Arc::from("fake-model"));
    }
    (state, summarizer, dir)
}

async fn fill(state: &vibe_talk::state::AppState) {
    fill_channel(state, WRITE_CHANNEL).await;
}

/// Fill one channel whole, paging back as the Daily tests do. One
/// page of 99 was enough until a saturation fixture needed an older
/// local definition behind more than 300 newer messages (`#3463`),
/// and a fill that quietly stopped at the first page would have left
/// that definition out of the cache rather than out of the recent
/// window, which is a different test altogether.
async fn fill_channel(state: &vibe_talk::state::AppState, channel: &str) {
    let mut before: Option<String> = None;
    loop {
        let request = TimelineRequest {
            view: TimelineView::Flat,
            thread_id: None,
            before: before.clone(),
            after: None,
            limit: 99,
        };
        let (_, page) = vibe_talk::ops::timeline(state, Scope::Write, channel, &request)
            .await
            .expect("fill read");
        if !page.has_more {
            break;
        }
        before = page.next_before;
        assert!(before.is_some(), "a page with more names its way back");
    }
    let cache = state.message_cache.cache().expect("installed");
    assert!(cache.quiesce_blocking(std::time::Duration::from_secs(20)));
}

async fn post(
    app: &axum::Router,
    path: &str,
    token: Option<&str>,
    body: &Value,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method("POST").uri(path);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let request = request
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn get(app: &axum::Router, path: &str, token: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("GET")
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn lookup_path() -> String {
    format!("/api/v1/channels/{WRITE_CHANNEL}/glossary/lookup")
}

#[tokio::test]
async fn a_lookup_finds_persists_and_then_answers_from_cache() {
    let defining = message(
        1,
        "Family A is the widget test family covering the checkout flow",
    );
    let use_site = message(2, "the Family A test fix landed this morning");
    let source_id = defining.id.as_str().to_owned();
    let backend = backend_with(vec![defining, use_site]);
    let (state, summarizer, _dir) = cached_state(backend.clone(), true).await;
    fill(&state).await;
    summarizer.answer_with(&format!(
        "{{\"term\":\"Family A\",\"definition\":\"the widget test family covering the checkout flow\",\"source_kind\":\"message\",\"source_id\":\"{source_id}\"}}"
    ));
    let app = vibe_talk::http::router(state);
    let reads = backend.reads();
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "the Family A test fix", "context": "the Family A test fix landed"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("found"), "{body}");
    assert_eq!(body["term"], json!("Family A"), "{body}");
    assert_eq!(body["cached"], json!(false), "{body}");
    assert_eq!(body["saved"], json!(true), "{body}");
    assert_eq!(body["source"]["kind"], json!("message"), "{body}");
    assert_eq!(backend.reads(), reads, "lookup must not call upstream");
    assert_eq!(summarizer.prompt_calls().len(), 1);
    // The term is now served for linking, as a dynamic entry.
    let (status, body) = get(
        &app,
        &format!("/api/v1/glossary/terms?channel={WRITE_CHANNEL}"),
        READ_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let terms = body["terms"].as_array().expect("terms");
    assert!(
        terms
            .iter()
            .any(|t| t["term"] == json!("Family A") && t["origin"] == json!("dynamic")),
        "{body}"
    );
    // A second press answers from the entry with no new model call.
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "Family A"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["cached"], json!(true), "{body}");
    assert_eq!(summarizer.prompt_calls().len(), 1, "no second model call");
}

#[tokio::test]
async fn a_term_with_no_evidence_is_a_clear_not_found() {
    let backend = backend_with(vec![message(1, "unrelated status note")]);
    let (state, summarizer, _dir) = cached_state(backend.clone(), true).await;
    fill(&state).await;
    let app = vibe_talk::http::router(state);
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "Zanzibar Protocol"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("not_found"), "{body}");
    assert!(
        body["reason"].as_str().is_some_and(|r| !r.is_empty()),
        "{body}"
    );
    assert_eq!(
        summarizer.prompt_calls().len(),
        0,
        "no evidence, no model call"
    );
}

#[tokio::test]
async fn without_a_side_agent_the_lookup_refuses_by_name() {
    let backend = backend_with(vec![message(1, "Family A is the widget family")]);
    let (state, _summarizer, _dir) = cached_state(backend, false).await;
    fill(&state).await;
    let app = vibe_talk::http::router(state);
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "Family A"}),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(
        body["error"],
        json!("glossary_not_available_on_this_backend"),
        "{body}"
    );
}

#[tokio::test]
async fn a_read_token_cannot_spend_a_lookup() {
    let backend = backend_with(vec![message(1, "Family A is the widget family")]);
    let (state, _summarizer, _dir) = cached_state(backend, true).await;
    let app = vibe_talk::http::router(state);
    let (status, _body) = post(
        &app,
        &lookup_path(),
        Some(READ_TOKEN),
        &json!({"selected": "Family A"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// Synthetic shape of #2189 (no live data): the definition uses the spaced
/// form in the selection's own thread; the selection uses the hyphenated
/// form and names shared link-target tokens; newer generic "stack" noise
/// would otherwise fill the candidate cap.
fn threaded_message(seq: i64, thread_id: &str, is_root: bool, content: &str) -> Message {
    let mut held = message(seq, content);
    held.thread = Some(vibe_talk::threads::MessageThread {
        class: None,
        system: None,
        hue: None,
        display_name: None,
        summary: None,
        id: thread_id.to_owned(),
        root_message_id: None,
        is_root,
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
    held
}

#[tokio::test]
async fn a_hyphenated_selection_finds_the_spaced_definition_in_its_thread() {
    let thread = "thread-wtf-fixture";
    let defining = threaded_message(
        1,
        thread,
        true,
        "Memory safety in guest-memory access, which makes record and replay trustworthy: Alpha fix (TKT-101), Beta fix (TKT-102), Gamma fix (TKT-103)",
    );
    let use_site = threaded_message(
        2,
        thread,
        false,
        "Memory-safety stack: the bottom three (TKT-101, TKT-102, TKT-103) wait for review",
    );
    let defining_id = defining.id.as_str().to_owned();
    let use_site_id = use_site.id.as_str().to_owned();
    let mut msgs = vec![defining, use_site];
    for i in 3..15 {
        msgs.push(message(i, &format!("unrelated stack cleanup note {i}")));
    }
    let backend = backend_with(msgs);
    let (state, summarizer, _dir) = cached_state(backend.clone(), true).await;
    fill(&state).await;
    summarizer.answer_with(&format!(
        "{{\"term\":\"Memory safety\",\"definition\":\"guest-memory access safety that makes record and replay trustworthy\",\"source_kind\":\"message\",\"source_id\":\"{defining_id}\"}}"
    ));
    let app = vibe_talk::http::router(state);
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "Memory-safety stack", "message_id": use_site_id, "context": "Memory-safety stack: the bottom three (TKT-101, TKT-102, TKT-103) wait for review"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("found"), "{body}");
    let calls = summarizer.prompt_calls();
    assert_eq!(calls.len(), 1, "one model step");
    assert!(
        calls[0].1.contains("guest-memory access"),
        "definition must reach the model: {}",
        calls[0].1
    );
}

#[tokio::test]
async fn a_learned_entry_stays_out_of_the_discuss_warmup() {
    // Owner-decision guard (#2189, narrowed by #3233): with no daily
    // channels named, WTF-learned definitions stay popover-only. The daily
    // fixture covers the enabled path, where later summaries should know them.
    const { assert!(!vibe_talk::glossary_dynamic::DYNAMIC_IN_WARMUP) };
    let defining = message(
        1,
        "Memory safety in guest-memory access, which makes record and replay trustworthy: Alpha fix, Beta fix, Gamma fix",
    );
    let use_site = message(2, "the Memory safety test fix landed this morning");
    let source_id = defining.id.as_str().to_owned();
    let backend = backend_with(vec![defining, use_site]);
    let (state, summarizer, _dir) = cached_state(backend.clone(), true).await;
    fill(&state).await;
    summarizer.answer_with(&format!(
        "{{\"term\":\"Memory safety\",\"definition\":\"guest-memory access safety that makes record and replay trustworthy\",\"source_kind\":\"message\",\"source_id\":\"{source_id}\"}}"
    ));
    let app = vibe_talk::http::router(state);
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "Memory safety"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("found"), "{body}");
    let before = summarizer.prompt_calls().len();
    summarizer.answer_with("a short summary");
    let path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup");
    let (status, _body) = post(&app, &path, Some(WRITE_TOKEN), &json!({})).await;
    assert_eq!(status, StatusCode::OK, "{_body}");
    let calls = summarizer.prompt_calls();
    assert!(calls.len() > before, "Discuss must have run: {calls:?}");
    for (_, prompt) in &calls[before..] {
        assert!(
            !prompt.contains("access safety that makes"),
            "learned definition leaked into Discuss: {prompt}"
        );
        assert!(
            !prompt.contains("learned from readers"),
            "dynamic warm-up block leaked into Discuss: {prompt}"
        );
    }
}

#[tokio::test]
async fn link_keys_are_real_targets_only_and_a_miss_says_so_plainly() {
    // Author-handle noise ("claude-integ8" from a header line) must never
    // become a link key; a real id (TKT-101) must. The miss names the
    // human search forms and notes there was nothing to follow.
    let backend = backend_with(vec![message(
        1,
        "TKT-101 is the tracking ticket for the rollout",
    )]);
    let (state, summarizer, _dir) = cached_state(backend.clone(), true).await;
    fill(&state).await;
    summarizer.answer_with("{\"term\": null}");
    let app = vibe_talk::http::router(state);
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "Zanzibar Protocol", "context": "claude-integ8 posted about TKT-101 and the Zanzibar Protocol"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("not_found"), "{body}");
    let reason = body["reason"].as_str().expect("reason");
    assert!(reason.contains("\"Zanzibar Protocol\""), "{reason}");
    assert!(!reason.contains("claude-integ8"), "{reason}");
    assert!(!reason.contains("Zanzibarprotocol"), "{reason}");
    assert!(reason.contains("followed the links"), "{reason}");
    assert!(!reason.contains("keywords ("), "{reason}");
    // The TKT-101 key was actually searched: its message reached the model.
    let calls = summarizer.prompt_calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].1.contains("tracking ticket"), "{}", calls[0].1);
}

#[tokio::test]
async fn a_long_selection_finds_its_head_phrase_in_the_channels_earlier_status() {
    // `#2232 vibe-talk-wtf-lookup-log-and-replay`: the first logged miss. A
    // six-word selection "Row 7, the <qualifier> gate test" in a top-level
    // status post (no thread, no links). "Row 7" is defined by an earlier
    // top-level status in the same channel that never repeats the
    // qualifier; a "Row 70" line is a decoy that a substring search would
    // also match. The head noun phrase must be searched, in the channel's
    // own recent history, on word boundaries.
    let defining = message(
        1,
        "Status table. Row 7: widget build on the baseline image, owned by team blue",
    );
    let decoy = message(2, "Row 70: packaging check for the sample installer");
    let noise_a = message(3, "the nightly gate is slow again; rerunning the test");
    let noise_b = message(4, "test plan for the gate rewrite is in review");
    let use_site = message(
        5,
        "Status: Row 7, the alpha-12-v3 gate test is green after the retry",
    );
    let source_id = defining.id.as_str().to_owned();
    let decoy_id = decoy.id.as_str().to_owned();
    let use_site_id = use_site.id.as_str().to_owned();
    let backend = backend_with(vec![defining, decoy, noise_a, noise_b, use_site]);
    let (state, summarizer, dir) = cached_state(backend.clone(), true).await;
    fill(&state).await;
    summarizer.answer_with(&format!(
        "{{\"term\":\"Row 7\",\"definition\":\"the widget build on the baseline image\",\"source_kind\":\"message\",\"source_id\":\"{source_id}\"}}"
    ));
    let app = vibe_talk::http::router(state);
    let reads = backend.reads();
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({
            "selected": "Row 7, the alpha-12-v3 gate test",
            "message_id": use_site_id,
            "context": "Status: Row 7, the alpha-12-v3 gate test is green after the retry",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(backend.reads(), reads, "lookup must not call upstream");
    let calls = summarizer.prompt_calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let prompt = &calls[0].1;
    assert!(
        prompt.contains(&format!("id={source_id}")),
        "the defining status must reach the evidence: {prompt}"
    );
    assert!(
        !prompt.contains(&format!("id={decoy_id}")),
        "the Row 70 decoy must not: {prompt}"
    );
    assert_eq!(body["state"], json!("found"), "{body}");
    assert_eq!(body["term"], json!("Row 7"), "{body}");
    assert_eq!(body["source"]["kind"], json!("message"), "{body}");
    // The log shows why: the head was split off and found in the channel's
    // own recent history, inside the query budget.
    let records = vibe_talk::glossary_lookup_log::read_records(dir.path());
    assert_eq!(records.len(), 1, "{records:?}");
    let record = &records[0];
    assert_eq!(record.outcome, "found");
    assert_eq!(record.head, "Row 7");
    assert_eq!(record.qualifier.as_deref(), Some("alpha-12-v3 gate test"));
    assert_eq!(record.candidates[0].id, source_id, "{record:?}");
    assert_eq!(record.candidates[0].bucket, "channel_recent", "{record:?}");
    assert!(record.candidates[0].head_match);
    assert!(
        !record.candidates.iter().any(|c| c.id == decoy_id),
        "{record:?}"
    );
    assert!(record.queries.len() <= vibe_talk::glossary_query::QUERY_BUDGET);
    assert_eq!(
        record.source.as_ref().map(|s| s.channel.as_str()),
        Some(WRITE_CHANNEL)
    );
    assert_eq!(record.message_id.as_deref(), Some(use_site_id.as_str()));
    // `#3457`: the log says who asked, because Daily files its
    // unattended lookups here too and the daily page mustn't read
    // them as the reader pressing WTF?.
    assert_eq!(record.caller.as_deref(), Some("reader"));
}

fn lookup_log_mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path)
        .expect("exists")
        .permissions()
        .mode()
        & 0o777
}

#[tokio::test]
async fn every_lookup_outcome_is_logged_privately_and_the_switch_turns_it_off() {
    // `#2232`: a miss and a refused request each leave one record, in a 0700
    // directory of 0600 day files under the state directory.
    let backend = backend_with(vec![message(1, "nothing relevant here")]);
    let (state, _summarizer, dir) = cached_state(backend.clone(), true).await;
    fill(&state).await;
    let app = vibe_talk::http::router(state);
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "Quokka Ledger", "context": "the Quokka Ledger moved"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("not_found"), "{body}");
    let (status, _) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "  "}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let log_dir = vibe_talk::glossary_lookup_log::log_dir(dir.path());
    assert_eq!(lookup_log_mode(&log_dir), 0o700);
    let files = vibe_talk::glossary_lookup_log::day_files(&log_dir);
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(lookup_log_mode(&files[0]), 0o600);
    let records = vibe_talk::glossary_lookup_log::read_records(dir.path());
    assert_eq!(records.len(), 2, "{records:?}");
    assert_eq!(records[0].outcome, "miss_no_evidence");
    assert_eq!(records[0].selected, "Quokka Ledger");
    assert_eq!(records[0].engine, vibe_talk::glossary_lookup_log::ENGINE);
    assert!(!records[0].queries.is_empty());
    assert_eq!(records[1].outcome, "error");
    assert_eq!(records[1].error.as_deref(), Some("bad_request"));
    let text = std::fs::read_to_string(&files[0]).expect("log");
    assert!(!text.contains(WRITE_TOKEN), "no token in the log");

    // Switched off: no log directory at all.
    let backend = backend_with(vec![message(1, "nothing relevant here")]);
    let (state, _summarizer, dir) =
        cached_state_with(backend, true, "[summaries]\nwtf_lookup_log = false\n").await;
    fill(&state).await;
    let app = vibe_talk::http::router(state);
    let (status, _) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "Quokka Ledger"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!vibe_talk::glossary_lookup_log::log_dir(dir.path()).exists());
}

#[tokio::test]
async fn a_long_selection_with_no_evidence_stays_inside_the_query_budget() {
    // `#2232`: an eight-word selection that matches nothing runs at most the
    // query budget of planned searches — each over this channel and the
    // rest apart, counted once — and the not-found sentence names
    // only searches that ran. `#2599`: with no time budget in force, so the query
    // budget is the only stop it can reach, however loaded the host (rule 346);
    // the time budget has its own case below.
    let backend = backend_with(vec![message(1, "nothing relevant here")]);
    let (mut state, summarizer, dir) = cached_state(backend, true).await;
    state.glossary_time_budget_ms = u64::MAX;
    fill(&state).await;
    let app = vibe_talk::http::router(state);
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "Zorblat seven, the quuxing frobnitz manifold sweep check"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("not_found"), "{body}");
    assert!(
        summarizer.prompt_calls().is_empty(),
        "no evidence, no model call"
    );
    let records = vibe_talk::glossary_lookup_log::read_records(dir.path());
    let record = &records[0];
    assert_eq!(record.head, "Zorblat seven");
    assert_eq!(
        record.queries.len(),
        vibe_talk::glossary_query::QUERY_BUDGET,
        "{record:?}"
    );
    assert_eq!(record.stopped.as_deref(), Some("query_budget"));
    assert_eq!(record.queries[0].q, "Zorblat seven");
    let reason = body["reason"].as_str().expect("reason");
    assert!(reason.contains("\"Zorblat seven\""), "{reason}");
    assert!(reason.contains("shorter forms"), "{reason}");
    assert!(
        reason.contains("recent messages for \"Zorblat seven\""),
        "{reason}"
    );
    assert!(
        !reason.contains("\"sweep\""),
        "an unrun search is never named: {reason}"
    );
}

#[tokio::test]
async fn a_spent_time_budget_stops_the_searches_and_says_so() {
    // `#2599`: the time budget is the other stop. Spent before the first search
    // (a budget of 0 ms), the lookup runs no search at all and says why; counted,
    // not timed, so a loaded host cannot change the answer (rule 346).
    let backend = backend_with(vec![message(1, "nothing relevant here")]);
    let (mut state, summarizer, dir) = cached_state(backend, true).await;
    state.glossary_time_budget_ms = 0;
    fill(&state).await;
    let app = vibe_talk::http::router(state);
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "Zorblat seven, the quuxing frobnitz manifold sweep check"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("not_found"), "{body}");
    assert!(
        summarizer.prompt_calls().is_empty(),
        "no evidence, no model call"
    );
    let records = vibe_talk::glossary_lookup_log::read_records(dir.path());
    let record = &records[0];
    assert!(
        record.queries.is_empty(),
        "no search runs past a spent budget: {record:?}"
    );
    assert_eq!(record.stopped.as_deref(), Some("time_budget"), "{record:?}");
}

#[tokio::test]
async fn a_probe_needs_the_switch_skips_learned_entries_and_never_saves() {
    let defining = message(1, "Row 4: the nightly widget soak, owned by team green");
    let use_site = message(2, "Row 4, the soak, is red again");
    let source_id = defining.id.as_str().to_owned();
    let use_site_id = use_site.id.as_str().to_owned();
    let answer = format!(
        "{{\"term\":\"Row 4\",\"definition\":\"the nightly widget soak\",\"source_kind\":\"message\",\"source_id\":\"{source_id}\"}}"
    );
    let selection = json!({"selected": "Row 4, the soak", "message_id": use_site_id});
    let probe_path = |mode: &str| format!("{}?probe={mode}", lookup_path());

    // Without the switch a probe is refused by name, and nothing is spent.
    let backend = backend_with(vec![defining.clone(), use_site.clone()]);
    let (state, summarizer, _dir) = cached_state(backend, true).await;
    fill(&state).await;
    let app = vibe_talk::http::router(state);
    let (status, body) = post(
        &app,
        &probe_path("retrieval"),
        Some(WRITE_TOKEN),
        &selection,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.to_string().contains("probe_disabled"), "{body}");
    let (status, _) = post(&app, &probe_path("bogus"), Some(WRITE_TOKEN), &selection).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(summarizer.prompt_calls().is_empty());

    // With the switch: a retrieval probe makes no model call and reports
    // what it did; a full probe calls the model but saves nothing; both skip
    // a learned entry for the same words.
    let backend = backend_with(vec![defining, use_site]);
    let (state, summarizer, dir) =
        cached_state_with(backend, true, "[summaries]\nwtf_probe = true\n").await;
    fill(&state).await;
    summarizer.answer_with(&answer);
    let app = vibe_talk::http::router(state);
    let (status, body) = post(&app, &lookup_path(), Some(WRITE_TOKEN), &selection).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["saved"], json!(true), "a reader press saves: {body}");
    assert!(body.get("diagnostics").is_none(), "{body}");
    assert_eq!(summarizer.prompt_calls().len(), 1);
    let (status, body) = post(
        &app,
        &probe_path("retrieval"),
        Some(WRITE_TOKEN),
        &selection,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("evidence"), "{body}");
    assert_eq!(body["term"], json!("Row 4"), "{body}");
    assert_eq!(body["diagnostics"]["outcome"], json!("evidence"), "{body}");
    assert_eq!(body["diagnostics"]["probe"], json!("retrieval"), "{body}");
    assert_eq!(
        body["diagnostics"]["candidates"][0]["bucket"],
        json!("channel_recent"),
        "{body}"
    );
    assert_eq!(
        summarizer.prompt_calls().len(),
        1,
        "a retrieval probe calls no model"
    );
    let (status, body) = post(&app, &probe_path("full"), Some(WRITE_TOKEN), &selection).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("found"), "{body}");
    assert_eq!(
        body["cached"],
        json!(false),
        "the learned entry was skipped: {body}"
    );
    assert_eq!(body["saved"], json!(false), "a probe never saves: {body}");
    assert_eq!(summarizer.prompt_calls().len(), 2);
    let rows = std::fs::read_to_string(vibe_talk::glossary_history::events_path(dir.path()))
        .expect("events file");
    assert_eq!(
        rows.lines().count(),
        1,
        "only the reader press saved: {rows}"
    );
    let records = vibe_talk::glossary_lookup_log::read_records(dir.path());
    let outcomes: Vec<&str> = records.iter().map(|r| r.outcome.as_str()).collect();
    assert_eq!(outcomes, vec!["found", "evidence", "found"]);
}

#[tokio::test]
async fn the_replay_command_runs_logged_misses_against_a_local_server() {
    // `#2232`: the real CLI path over a real loopback socket. The log holds
    // one old miss; replaying it against the fixed engine hits.
    let defining = message(1, "Row 7: widget build on the baseline image");
    let use_site = message(2, "Status: Row 7, the alpha-12-v3 gate test is green");
    let use_site_id = use_site.id.as_str().to_owned();
    let backend = backend_with(vec![defining, use_site]);
    let (state, _summarizer, dir) =
        cached_state_with(backend, true, "[summaries]\nwtf_probe = true\n").await;
    fill(&state).await;
    let app = vibe_talk::http::router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let work = testing::TempDir::new("wtf-replay");
    let old_log = work.path().join("old-state");
    let miss = vibe_talk::glossary_lookup_log::LookupRecord {
        v: 1,
        ts: "2026-09-20T10:00:00Z".to_owned(),
        engine: "wtf-engine-1".to_owned(),
        channel: WRITE_CHANNEL.to_owned(),
        message_id: Some(use_site_id),
        selected: "Row 7, the alpha-12-v3 gate test".to_owned(),
        outcome: "miss_no_evidence".to_owned(),
        ..Default::default()
    };
    vibe_talk::glossary_lookup_log::append(
        &vibe_talk::glossary_lookup_log::log_dir(&old_log),
        &miss,
        "2026-09-20T10:00:00Z".parse().expect("ts"),
        vibe_talk::glossary_lookup_log::DAY_CAP_BYTES,
        100_000,
    )
    .expect("seed log");
    let token_file = work.path().join("token");
    std::fs::write(&token_file, format!("{WRITE_TOKEN}\n")).expect("token");
    let out = work.path().join("after.json");
    let server = format!("http://127.0.0.1:{port}");
    let args = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    // A denied port is refused before any request.
    let refused = vibe_talk::wtf_replay::run_cli(args(&[
        "run",
        "--server",
        &server,
        "--token-file",
        token_file.to_str().unwrap(),
        "--log",
        old_log.to_str().unwrap(),
        "--deny-port",
        &port.to_string(),
    ]))
    .await;
    assert!(refused.is_err());
    let printed = vibe_talk::wtf_replay::run_cli(args(&[
        "run",
        "--server",
        &server,
        "--token-file",
        token_file.to_str().unwrap(),
        "--log",
        old_log.to_str().unwrap(),
        "--pace-ms",
        "0",
        "--out",
        out.to_str().unwrap(),
    ]))
    .await
    .expect("replay runs");
    assert!(printed.contains("HIT"), "{printed}");
    assert!(printed.contains("1/1 hits"), "{printed}");
    assert!(!printed.contains(WRITE_TOKEN), "the token is never printed");
    let report: vibe_talk::wtf_replay::RunReport =
        serde_json::from_str(&std::fs::read_to_string(&out).expect("report")).expect("parse");
    assert_eq!(report.results[0].outcome.as_deref(), Some("evidence"));
    assert_eq!(
        report.engine.as_deref(),
        Some(vibe_talk::glossary_lookup_log::ENGINE)
    );
    // The server logged the probe as a probe, so a later replay skips it.
    let records = vibe_talk::glossary_lookup_log::read_records(dir.path());
    assert_eq!(
        records.last().and_then(|r| r.probe.as_deref()),
        Some("retrieval")
    );
    let compared = vibe_talk::wtf_replay::run_cli(args(&[
        "compare",
        out.to_str().unwrap(),
        out.to_str().unwrap(),
    ]))
    .await
    .expect("compare");
    assert!(compared.contains("gained (0)"), "{compared}");
}

/// `#2233 vibe-talk-glossary-popup`: the full-screen glossary's exact request, `GET
/// /api/v1/glossary/terms?channel=…` with the page's token — the page always sends the
/// channel it selected — through the real router: the reviewed
/// entries of the warm-up glossary and the learned ones in the deployment's store, each once, with
/// the fields the popup draws (term, definition, source, origin). A learned definition comes back
/// exactly as stored, markup and all: the popup draws it as text, and nothing on the way renders it.
/// Every term here is synthetic.
#[tokio::test]
async fn the_glossary_popup_reads_every_term_with_its_origin() {
    let defining = message(
        1,
        "Zephyr cache is <img src=x onerror=1> a made-up cache for runner results",
    );
    let source_id = defining.id.as_str().to_owned();
    let backend = backend_with(vec![
        defining,
        message(2, "the Zephyr cache warmed up again"),
    ]);
    let dir = testing::TempDir::new("glossary-popup");
    let reviewed = dir.path().join("glossary.md");
    std::fs::write(
        &reviewed,
        "# Synthetic glossary\n\n- **alpha quorum**: three made-up votes out of five\n- **Runner**: a synthetic build worker\n",
    )
    .expect("reviewed glossary");
    let store_path = dir.path().join("store.db");
    let text = format!(
        "{}\n[storage]\npath = \"{}\"\n[summaries]\ncatchup_warmup_files = [\"{}\"]\n",
        testing::config_toml(),
        store_path.display(),
        reviewed.display()
    );
    let (mut state, _discord, _store, summarizer) = testing::state_with_summarizer(&text);
    state.replace_chat(backend.clone());
    let clock = testing::ManualClock::at(base_ms() + 3_600_000);
    let mut state = testing::with_message_cache(state, dir.path(), clock).await;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    fill(&state).await;
    summarizer.answer_with(&format!(
        "{{\"term\":\"Zephyr cache\",\"definition\":\"<img src=x onerror=1> a made-up cache for runner results\",\"source_kind\":\"message\",\"source_id\":\"{source_id}\"}}"
    ));
    let app = vibe_talk::http::router(state);
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "Zephyr cache"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("found"), "{body}");
    let reads = backend.reads();
    // The popup's own request: a read token, as a read-only page holds.
    let (status, body) = get(
        &app,
        &format!("/api/v1/glossary/terms?channel={WRITE_CHANNEL}"),
        READ_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        backend.reads(),
        reads,
        "the term list must not call upstream"
    );
    let terms = body["terms"].as_array().expect("terms");
    let named = |term: &str| {
        terms
            .iter()
            .find(|t| t["term"] == json!(term))
            .unwrap_or_else(|| panic!("no {term} in {body}"))
            .clone()
    };
    let quorum = named("alpha quorum");
    assert_eq!(quorum["origin"], json!("reviewed"), "{body}");
    assert_eq!(
        quorum["definition"],
        json!("three made-up votes out of five"),
        "{body}"
    );
    assert_eq!(quorum["source"], Value::Null, "{body}");
    assert_eq!(named("Runner")["origin"], json!("reviewed"), "{body}");
    let learned = named("Zephyr cache");
    assert_eq!(learned["origin"], json!("dynamic"), "{body}");
    assert_eq!(
        learned["definition"],
        json!("<img src=x onerror=1> a made-up cache for runner results"),
        "a learned definition must come back as stored, for the popup to draw as text: {body}"
    );
    assert_eq!(learned["source"]["kind"], json!("message"), "{body}");
    let href = learned["source"]["href"].as_str().expect("href");
    assert!(
        href.starts_with('?') && href.contains("&m="),
        "a message source is the in-app address the popup links: {href}"
    );
    // Each term once.
    let mut seen: Vec<String> = terms
        .iter()
        .map(|t| t["term"].as_str().unwrap_or_default().to_lowercase())
        .collect();
    let all = seen.len();
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), all, "a term is served twice: {body}");
}

#[tokio::test]
async fn candidate_usage_guard_extract_and_delete() {
    let usage = "the frobnicator exploded again during the nightly deploy run yesterday";
    let reply = message(
        9,
        "frobnicator is a tool that rewrites deployment manifests",
    );
    let backend = backend_with(vec![message(1, usage), reply]);
    let (state, summarizer, _dir) = cached_state(backend, true).await;
    fill(&state).await;
    let app = vibe_talk::http::router(state);
    let base = format!("/api/v1/channels/{WRITE_CHANNEL}/glossary");
    let (_, body) = post(
        &app,
        &format!("{base}/candidate"),
        Some(WRITE_TOKEN),
        &json!({"selected":"the robnicator","context":usage}),
    )
    .await;
    assert_eq!(body["term"], json!("frobnicator"), "{body}");
    summarizer.answer_with("frobnicator");
    let (_, body) = post(
        &app,
        &format!("{base}/candidate"),
        Some(WRITE_TOKEN),
        &json!({"selected":usage,"context":usage}),
    )
    .await;
    assert_eq!(body["term"], json!("frobnicator"), "{body}");
    // Model echoes usage: refused, nothing saved.
    summarizer.answer_with(&format!("{{\"term\":\"frobnicator\",\"definition\":{:?},\"source_kind\":\"message\",\"source_id\":\"x\"}}", usage));
    let (_, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected":"frobnicator","context":usage}),
    )
    .await;
    assert_ne!(body["state"], json!("found"), "{body}");
    // Agent reply extraction saves; no-definition stays unresolved; delete tombstones.
    summarizer.answer_with(
        "{\"defined\":true,\"definition\":\"a tool that rewrites deployment manifests\"}",
    );
    let (_, body) = post(
        &app,
        &format!("{base}/extract"),
        Some(WRITE_TOKEN),
        &json!({"selected":"frobnicator","term":"frobnicator","asked_ms":base_ms()+2000}),
    )
    .await;
    assert_eq!(body["state"], json!("found"), "{body}");
    summarizer.answer_with("{\"defined\":false,\"definition\":null}");
    let (_, body) = post(
        &app,
        &format!("{base}/extract"),
        Some(WRITE_TOKEN),
        &json!({"selected":"frobnicator","term":"frobnicator","asked_ms":base_ms()+2000}),
    )
    .await;
    assert_eq!(body["state"], json!("unresolved"), "{body}");
    let (_, body) = post(
        &app,
        &format!("{base}/delete"),
        Some(WRITE_TOKEN),
        &json!({"selected":"frobnicator","term":"frobnicator"}),
    )
    .await;
    assert_eq!(body["deleted"], json!(true));
    let (_, body) = get(
        &app,
        &format!("/api/v1/glossary/terms?channel={WRITE_CHANNEL}"),
        READ_TOKEN,
    )
    .await;
    assert!(
        !body["terms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["term"] == json!("frobnicator")),
        "{body}"
    );
}

fn learned_row(
    term: &str,
    definition: &str,
    channel: Option<&str>,
) -> vibe_talk::glossary_dynamic::DynamicEntry {
    vibe_talk::glossary_dynamic::DynamicEntry {
        v: 1,
        term: term.to_owned(),
        norm: vibe_talk::glossary_dynamic::normalize(term),
        definition: definition.to_owned(),
        source: Some(vibe_talk::glossary_dynamic::GlossarySource::Message {
            channel: channel.unwrap_or(WRITE_CHANNEL).to_owned(),
            message: "999999999".to_owned(),
            href: "?m=999999999".to_owned(),
            label: "message".to_owned(),
        }),
        model: "test".to_owned(),
        created: "2026-09-20T00:00:00Z".to_owned(),
        deleted: false,
        case_sensitive: false,
        channel: channel.map(str::to_owned),
        dependencies: Vec::new(),
        defined_on: None,
        verified_on: None,
    }
}

fn file_row(dir: &std::path::Path, row: &vibe_talk::glossary_dynamic::DynamicEntry) {
    vibe_talk::glossary_dynamic::append_row(
        &vibe_talk::glossary_dynamic::glossary_path(dir),
        row,
        vibe_talk::glossary_dynamic::DEFAULT_MAX_BYTES,
    )
    .expect("file the learned row");
}

/// `#3465`: the page always sends the channel it selected, empty before it
/// has one. Without a real one the route serves no learned rows at all,
/// where it used to serve every channel's together; spaces and an unknown
/// id aren't empty, so they need the check rather than the filter alone.
#[tokio::test]
async fn terms_without_a_channel_serve_no_learned_rows() {
    let backend = backend_with(vec![message(1, "nothing relevant here")]);
    let (state, _summarizer, dir) = cached_state(backend, true).await;
    file_row(
        dir.path(),
        &learned_row("moonbase", "this channel's job", Some(WRITE_CHANNEL)),
    );
    file_row(
        dir.path(),
        &learned_row(
            "zephyr",
            "another channel's job",
            Some(testing::READ_CHANNEL),
        ),
    );
    file_row(
        dir.path(),
        &learned_row("legacy slug", "an unchannelled job", None),
    );
    let app = vibe_talk::http::router(state);
    // The legacy row beside them is what makes this bite: an unknown id
    // used to take it through `for_channel`, because a legacy row matches
    // any channel string nobody checked.
    let mut defaults = None;
    for path in [
        "/api/v1/glossary/terms",
        "/api/v1/glossary/terms?channel=",
        "/api/v1/glossary/terms?channel=%20%20",
        "/api/v1/glossary/terms?channel=nope",
    ] {
        let (status, body) = get(&app, path, READ_TOKEN).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            body["terms"]
                .as_array()
                .expect("terms")
                .iter()
                .all(|t| t["origin"] != json!("dynamic")),
            "{path} served learned rows: {body}"
        );
        match &defaults {
            // An unknown id gets the reviewed defaults, not whatever an
            // empty channel label happened to select.
            Some(held) => assert_eq!(&body, held, "{path} didn't serve the defaults"),
            None => defaults = Some(body),
        }
    }
    let (_, body) = get(
        &app,
        &format!("/api/v1/glossary/terms?channel={WRITE_CHANNEL}"),
        READ_TOKEN,
    )
    .await;
    let terms: Vec<&str> = body["terms"]
        .as_array()
        .expect("terms")
        .iter()
        .filter_map(|t| t["term"].as_str())
        .collect();
    assert!(terms.contains(&"moonbase"), "{body}");
    assert!(
        terms.contains(&"legacy slug"),
        "legacy linking stays: {body}"
    );
    assert!(!terms.contains(&"zephyr"), "{body}");
}

/// `#3452`: usage the model dresses up is a miss carrying the messages it
/// found, never a learned row. The old lookup asked only that the cited
/// source be among the hits.
#[tokio::test]
async fn usage_only_evidence_is_a_miss_carrying_its_sources() {
    let usage = message(
        1,
        "the frobnicator exploded again during the nightly deploy run",
    );
    let usage_id = usage.id.as_str().to_owned();
    let backend = backend_with(vec![usage, message(2, "frobnicator: still broken today")]);
    let (state, summarizer, dir) = cached_state(backend, true).await;
    fill(&state).await;
    summarizer.answer_with(&format!(
        "{{\"term\":\"frobnicator\",\"definition\":\"a tool that rewrites deployment manifests\",\"source_kind\":\"message\",\"source_id\":\"{usage_id}\"}}"
    ));
    let resolution = vibe_talk::glossary_resolver::resolve(
        &state,
        WRITE_CHANNEL,
        &[vibe_talk::glossary_resolver::Seed {
            selected: "frobnicator".to_owned(),
            context: "the frobnicator exploded again".to_owned(),
            message_id: None,
        }],
        vibe_talk::glossary_resolver::Budget::lookup(&state),
        vibe_talk::glossary_resolver::Policy::wtf(None),
    )
    .await;
    assert_eq!(
        resolution.seeds[0].state,
        vibe_talk::glossary_resolver::SeedState::NotFound
    );
    assert_eq!(resolution.traces[0].outcome, "miss_usage_only");
    let node = &resolution.nodes["frobnicator"];
    assert_eq!(
        node.status,
        vibe_talk::glossary_resolver::Status::Dangling(
            vibe_talk::glossary_resolver::Dangling::UsageOnly
        )
    );
    assert!(
        node.evidence.iter().any(|held| held.id == usage_id),
        "the miss carries the messages a definition request can point at: {node:?}"
    );
    assert!(
        vibe_talk::glossary_dynamic::load_entries(dir.path()).is_empty(),
        "nothing was filed"
    );
}

/// `#3452`: a budget that runs out mid-chain leaves the dependency
/// unattempted, and its parent with it. Unattempted never reads unknown.
#[tokio::test]
async fn a_budget_stopping_mid_chain_leaves_work_unattempted() {
    let alpha = message(
        1,
        "Alpha lane is the crew that runs the beta sweep every night",
    );
    let beta = message(2, "Beta sweep is the nightly cleanup of old cache files");
    let (alpha_id, beta_id) = (alpha.id.as_str().to_owned(), beta.id.as_str().to_owned());
    let backend = backend_with(vec![alpha, beta]);
    let (state, summarizer, _dir) = cached_state(backend, true).await;
    fill(&state).await;
    summarizer.answer_prompts_with(vec![
        format!(
            "{{\"term\":\"alpha lane\",\"definition\":\"the crew that runs the beta sweep\",\"source_kind\":\"message\",\"source_id\":\"{alpha_id}\"}}"
        ),
        format!(
            "{{\"term\":\"beta sweep\",\"definition\":\"the nightly cleanup of old cache files\",\"source_kind\":\"message\",\"source_id\":\"{beta_id}\"}}"
        ),
    ]);
    let seeds = vec![
        vibe_talk::glossary_resolver::Seed {
            selected: "alpha lane".to_owned(),
            ..Default::default()
        },
        vibe_talk::glossary_resolver::Seed {
            selected: "beta sweep".to_owned(),
            ..Default::default()
        },
    ];
    let mut budget = vibe_talk::glossary_resolver::Budget::lookup(&state).for_terms(2);
    budget.model_calls = 1;
    let resolution = vibe_talk::glossary_resolver::resolve(
        &state,
        WRITE_CHANNEL,
        &seeds,
        budget,
        vibe_talk::glossary_resolver::Policy::daily(),
    )
    .await;
    assert_eq!(resolution.spend.model_calls, 1);
    assert_eq!(
        resolution.seeds[1].state,
        vibe_talk::glossary_resolver::SeedState::Unattempted
    );
    assert!(!resolution.nodes["beta sweep"].attempted);
    assert_eq!(
        resolution.nodes["alpha lane"].status,
        vibe_talk::glossary_resolver::Status::Unattempted(
            vibe_talk::glossary_resolver::Unattempted::ModelBudget
        ),
        "a defined parent whose dependency never got a turn isn't dangling"
    );
    assert!(resolution
        .edges
        .contains(&vibe_talk::glossary_resolver::Edge {
            from: "alpha lane".to_owned(),
            to: "beta sweep".to_owned(),
        }));
}

/// `#3452`: the same seed through a press and through Daily agrees on
/// meaning, even though Daily's batch budget is bigger and its retrieval
/// reads with the read scope.
#[tokio::test]
async fn a_press_and_daily_agree_on_meaning() {
    let mut answers = Vec::new();
    for daily in [false, true] {
        let defining = message(
            1,
            "Quiesce means waiting until the cache writer has filed everything",
        );
        let source_id = defining.id.as_str().to_owned();
        let backend = backend_with(vec![
            defining,
            message(2, "the lane used quiesce before the check"),
        ]);
        let (state, summarizer, _dir) = cached_state(backend, true).await;
        fill(&state).await;
        summarizer.answer_with(&format!(
            "{{\"term\":\"quiesce\",\"definition\":\"waiting until the cache writer has filed everything\",\"source_kind\":\"message\",\"source_id\":\"{source_id}\"}}"
        ));
        let (budget, policy) = if daily {
            (
                vibe_talk::glossary_resolver::Budget::lookup(&state).for_terms(3),
                vibe_talk::glossary_resolver::Policy::daily(),
            )
        } else {
            (
                vibe_talk::glossary_resolver::Budget::lookup(&state),
                vibe_talk::glossary_resolver::Policy::wtf(None),
            )
        };
        let resolution = vibe_talk::glossary_resolver::resolve(
            &state,
            WRITE_CHANNEL,
            &[vibe_talk::glossary_resolver::Seed {
                selected: "quiesce".to_owned(),
                context: "the lane used quiesce before the check".to_owned(),
                message_id: None,
            }],
            budget,
            policy,
        )
        .await;
        answers.push((
            resolution.seeds[0].term.clone(),
            resolution.seeds[0].definition.clone(),
            resolution.seeds[0]
                .evidence
                .iter()
                .map(|e| e.id.clone())
                .collect::<Vec<_>>(),
            resolution.nodes["quiesce"].status,
        ));
    }
    assert_eq!(answers[0], answers[1]);
    assert_eq!(answers[0].3, vibe_talk::glossary_resolver::Status::Grounded);
}

/// `#3452`: a learned row whose source moved doesn't answer from cache.
/// Retrieval replaces it where a source still defines the term.
#[tokio::test]
async fn a_moved_source_doesnt_answer_from_cache() {
    let defining = message(
        1,
        "Moonbase is the nightly job that sweeps regenerable caches",
    );
    let source_id = defining.id.as_str().to_owned();
    let backend = backend_with(vec![defining]);
    let (state, summarizer, dir) = cached_state(backend, true).await;
    fill(&state).await;
    file_row(
        dir.path(),
        &learned_row("moonbase", "a dangling old gloss", Some(WRITE_CHANNEL)),
    );
    // The metric's snapshot keeps the row as a candidate, unsourced.
    let held = vibe_talk::glossary_resolver::snapshot(&state, WRITE_CHANNEL).await;
    assert_eq!(held.definitions().len(), 1);
    assert!(!held.definitions()[0].sourced);
    summarizer.answer_with(&format!(
        "{{\"term\":\"moonbase\",\"definition\":\"the nightly job that sweeps regenerable caches\",\"source_kind\":\"message\",\"source_id\":\"{source_id}\"}}"
    ));
    let app = vibe_talk::http::router(state);
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "moonbase"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("found"), "{body}");
    assert_eq!(
        body["cached"],
        json!(false),
        "the moved row didn't answer: {body}"
    );
    assert_eq!(
        body["definition"],
        json!("the nightly job that sweeps regenerable caches")
    );
}

/// `#3452`: a coding agent's later mention doesn't become a definition
/// because the model said `defined:true`.
#[tokio::test]
async fn reply_extraction_refuses_usage_the_model_calls_defined() {
    let backend = backend_with(vec![
        message(1, "the frobnicator exploded again"),
        message(9, "frobnicator: still broken, rerunning the deploy tonight"),
    ]);
    let (state, summarizer, dir) = cached_state(backend, true).await;
    fill(&state).await;
    summarizer.answer_with(
        "{\"defined\":true,\"definition\":\"a tool that rewrites deployment manifests\"}",
    );
    let app = vibe_talk::http::router(state);
    let (_, body) = post(
        &app,
        &format!("/api/v1/channels/{WRITE_CHANNEL}/glossary/extract"),
        Some(WRITE_TOKEN),
        &json!({"selected":"frobnicator","term":"frobnicator","asked_ms":base_ms()+2000}),
    )
    .await;
    assert_eq!(body["state"], json!("unresolved"), "{body}");
    assert!(vibe_talk::glossary_dynamic::load_entries(dir.path()).is_empty());
}

/// `#3452`: the bullet list the pending question asks for, through the
/// real extraction route. This is where a miss costs most, because the
/// agent already answered and a refused reply rides the question to its
/// expiry; a hyphenated modifier and a verb term were both refused here
/// while a negation in the same reply would have filed.
#[tokio::test]
async fn reply_extraction_learns_the_bullet_list_it_asked_for() {
    let reply = message(
        9,
        "Here you go:\n- zephyr: in-memory cache for runners\n- frob: to rebuild runner caches\n- moonbase: not the runner cache, despite the name",
    );
    let backend = backend_with(vec![message(1, "zephyr and frob and moonbase"), reply]);
    let (state, summarizer, dir) = cached_state(backend, true).await;
    fill(&state).await;
    let app = vibe_talk::http::router(state);
    for (term, definition, wanted) in [
        ("zephyr", "in-memory cache for runners", "found"),
        ("frob", "to rebuild runner caches", "found"),
        ("moonbase", "the runner cache", "unresolved"),
    ] {
        summarizer.answer_with(&format!(
            "{{\"defined\":true,\"definition\":{definition:?}}}"
        ));
        let (_, body) = post(
            &app,
            &format!("/api/v1/channels/{WRITE_CHANNEL}/glossary/extract"),
            Some(WRITE_TOKEN),
            &json!({"selected":term,"term":term,"asked_ms":base_ms()+2000}),
        )
        .await;
        assert_eq!(body["state"], json!(wanted), "{term}: {body}");
    }
    let learned: Vec<String> = vibe_talk::glossary_dynamic::load_entries(dir.path())
        .into_iter()
        .map(|row| row.norm)
        .collect();
    assert_eq!(learned, ["zephyr", "frob"], "only the answers landed");
}

/// `#3461`: a moved source stops feeding the warm-up, through the real
/// Discuss handler on a channel the daily cycle has opened to learned
/// entries. The metric already called the row ungrounded, so a warm-up
/// that kept teaching it was the server disagreeing with itself.
#[tokio::test]
async fn a_moved_source_doesnt_enter_the_discuss_warmup() {
    let defining = message(1, "Zephyr is the in-memory cache for runners");
    let source_id = defining.id.as_str().to_owned();
    let backend = backend_with(vec![
        defining,
        message(2, "moonbase and zephyr both ran cleanly this morning"),
    ]);
    let (state, summarizer, dir) = cached_state_with(
        backend,
        true,
        "[summaries]\ndaily_channels = [\"lead team\"]\n",
    )
    .await;
    fill(&state).await;
    file_row(
        dir.path(),
        &learned_row("moonbase", "a dangling old gloss", Some(WRITE_CHANNEL)),
    );
    let mut sourced = learned_row(
        "zephyr",
        "the in-memory cache for runners",
        Some(WRITE_CHANNEL),
    );
    if let Some(vibe_talk::glossary_dynamic::GlossarySource::Message { message, .. }) =
        &mut sourced.source
    {
        *message = source_id;
    }
    file_row(dir.path(), &sourced);

    summarizer.answer_with("a short summary");
    let app = vibe_talk::http::router(state);
    let (status, body) = post(
        &app,
        &format!("/api/v1/channels/{WRITE_CHANNEL}/catchup"),
        Some(WRITE_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let calls = summarizer.prompt_calls();
    let prompt = &calls.last().expect("Discuss ran").1;
    assert!(
        prompt.contains("learned-glossary (unreviewed)"),
        "the daily channel admits learned entries: {prompt}"
    );
    assert!(
        prompt.contains("- zephyr — the in-memory cache for runners"),
        "the sourced row still arrives: {prompt}"
    );
    assert!(
        !prompt.contains("dangling old gloss"),
        "the moved row taught the model anyway: {prompt}"
    );
}

/// `#3456 dated-glossary-definitions`, through the real router: the
/// terms route carries both meanings of a redefined term with first
/// seen, a reviewed term carries one undated meaning with the coding
/// agent's different answer beside it as a proposal, and a lookup
/// whose selection holds the reviewed name in the middle is answered
/// by the reviewed gloss rather than the learned one under it.
#[tokio::test]
async fn dated_meanings_and_reviewed_proposals_reach_the_page() {
    use vibe_talk::glossary_dynamic::{glossary_path, row_line, GlossarySource};
    use vibe_talk::glossary_history::{
        append_definition, append_event, instant_ms, record_uses, HistoryEvent, ProposalEvent,
        TermUse,
    };
    let backend = backend_with(vec![message(1, "moonbase and the gate both ran")]);
    let dir = testing::TempDir::new("glossary-dated");
    let reviewed = dir.path().join("glossary.md");
    std::fs::write(
        &reviewed,
        "# Synthetic glossary\n\n- **gate**: the validation gate a change passes\n",
    )
    .expect("reviewed glossary");
    let text = format!(
        "{}\n[storage]\npath = \"{}\"\n[summaries]\ncatchup_warmup_files = [\"{}\"]\n",
        testing::config_toml(),
        dir.path().join("store.db").display(),
        reviewed.display()
    );
    let (mut state, _discord, _store, summarizer) = testing::state_with_summarizer(&text);
    state.replace_chat(backend);
    let clock = testing::ManualClock::at(base_ms() + 3_600_000);
    let mut state = testing::with_message_cache(state, dir.path(), clock).await;
    state.catchup_summarizer = Some(summarizer);
    state.catchup_model = Some(Arc::from("fake-model"));
    fill(&state).await;

    let path = glossary_path(dir.path());
    let mut first = learned_row("moonbase", "the nightly sweep", Some(WRITE_CHANNEL));
    first.created = "2026-01-12T00:00:00Z".to_owned();
    let first_event = append_definition(&path, &first, instant_ms("2026-01-10T12:00:00Z"), None)
        .expect("first meaning");
    let mut second = learned_row(
        "moonbase",
        "the crew that runs the sweep",
        Some(WRITE_CHANNEL),
    );
    second.created = "2026-03-20T00:00:00Z".to_owned();
    second.defined_on = Some("2026-03-15".to_owned());
    append_definition(
        &path,
        &second,
        instant_ms("2026-03-18T12:00:00Z"),
        Some(first_event.id),
    )
    .expect("redefinition");
    // A legacy learned gloss under the reviewed term, in the file an
    // older build wrote rows to, plus the agent's different answer as
    // a scoped proposal a person decides. That shape used to reach
    // this route as two histories for one norm, and the route removed
    // only the first, so the page linked the legacy gloss beside the
    // reviewed one; a scoped learned meaning wouldn't have shown it.
    let mut learned_gate = learned_row("gate", "the old runner queue", None);
    learned_gate.created = "2026-01-01T00:00:00Z".to_owned();
    std::fs::write(&path, format!("{}\n", row_line(&learned_gate))).expect("legacy gate");
    let mut answer = learned_row(
        "gate",
        "the queue in front of the runner",
        Some(WRITE_CHANNEL),
    );
    answer.created = "2026-03-01T00:00:00Z".to_owned();
    let history = vibe_talk::glossary_history::load_history(dir.path());
    let proposal = ProposalEvent::coding_agent(
        &answer,
        instant_ms("2026-02-20T12:00:00Z"),
        history.standing_id(Some(WRITE_CHANNEL), "gate"),
        true,
    );
    append_event(&path, &HistoryEvent::Proposal(proposal)).expect("proposal");
    let use_source = |id: &str| GlossarySource::Message {
        channel: WRITE_CHANNEL.to_owned(),
        message: id.to_owned(),
        href: format!("?c={WRITE_CHANNEL}&v=all&m=discord:{WRITE_CHANNEL}:{id}"),
        label: format!("message {id}"),
    };
    record_uses(
        dir.path(),
        &[
            TermUse::new(
                "moonbase",
                WRITE_CHANNEL,
                instant_ms("2026-01-05T12:00:00Z").unwrap(),
                use_source("5"),
                "2026-04-01T00:00:00Z".to_owned(),
            ),
            TermUse::new(
                "moonbase",
                WRITE_CHANNEL,
                instant_ms("2026-03-25T12:00:00Z").unwrap(),
                use_source("40"),
                "2026-04-01T00:00:00Z".to_owned(),
            ),
        ],
    )
    .expect("uses");

    let app = vibe_talk::http::router(state);
    // The reviewed name in the middle of a selection: prefixes alone
    // used to leave this to the learned gloss.
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "the gate test", "context": "the gate test ran cleanly"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["term"], json!("gate"), "{body}");
    assert_eq!(
        body["definition"],
        json!("the validation gate a change passes"),
        "a learned gloss shadowed reviewed in a lookup: {body}"
    );

    let (status, body) = get(
        &app,
        &format!("/api/v1/glossary/terms?channel={WRITE_CHANNEL}"),
        READ_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let terms = body["terms"].as_array().expect("terms");
    let named = |term: &str| {
        terms
            .iter()
            .find(|t| t["term"] == json!(term))
            .unwrap_or_else(|| panic!("no {term} in {body}"))
            .clone()
    };
    let moonbase = named("moonbase");
    assert_eq!(
        moonbase["definition"],
        json!("the crew that runs the sweep")
    );
    assert_eq!(
        moonbase["meanings"].as_array().map(Vec::len),
        Some(2),
        "{body}"
    );
    assert_eq!(
        moonbase["meanings"][0]["definition"],
        json!("the nightly sweep")
    );
    assert_eq!(moonbase["meanings"][0]["until_date"], json!("2026-03-15"));
    assert_eq!(moonbase["meanings"][1]["from_date"], json!("2026-03-15"));
    assert_eq!(moonbase["meanings"][1]["start_known"], json!(true));
    assert_eq!(moonbase["meanings"][0]["until_known"], json!(true));
    assert_eq!(
        moonbase["first_seen"]["at_ms"],
        json!(instant_ms("2026-01-05T12:00:00Z").unwrap())
    );
    assert_eq!(
        moonbase["latest_seen"]["at_ms"],
        json!(instant_ms("2026-03-25T12:00:00Z").unwrap())
    );
    let gate = named("gate");
    assert_eq!(gate["origin"], json!("reviewed"));
    assert_eq!(
        gate["meanings"].as_array().map(Vec::len),
        Some(1),
        "a prior learned meaning showed under reviewed: {body}"
    );
    assert_eq!(gate["meanings"][0]["from_ms"], Value::Null);
    assert_eq!(
        gate["proposals"].as_array().map(Vec::len),
        Some(1),
        "{body}"
    );
    assert_eq!(
        gate["proposals"][0]["definition"],
        json!("the queue in front of the runner")
    );
    assert_eq!(gate["proposals"][0]["requires_person"], json!(true));
    assert_eq!(
        terms.iter().filter(|t| t["term"] == json!("gate")).count(),
        1,
        "the learned gate linked beside the reviewed one: {body}"
    );
}

/// A learned row whose source still links, by shape: an `https` site the
/// server never fetches (`#3455`). `learned_row`'s message isn't in the
/// cache, which is exactly what a moved source is.
fn sourced_row(
    term: &str,
    definition: &str,
    channel: Option<&str>,
) -> vibe_talk::glossary_dynamic::DynamicEntry {
    let mut row = learned_row(term, definition, channel);
    row.source = Some(vibe_talk::glossary_dynamic::GlossarySource::Link {
        href: format!("https://example.test/{}", term.replace(' ', "-")),
        label: format!("{term} site"),
    });
    row
}

/// `#3462 wtf-grounding-page`, through the real router: a press, the
/// term list and the dated check all read one bounded closure, and the
/// date changes the answer where a dependency wasn't defined yet.
///
/// The term list is the half the `#3452` review named. A row whose
/// source moved used to serve here unchecked while the metric called
/// it ungrounded and the warm-up refused it, so the page linked it
/// plain; now it serves with its verdict beside it.
///
/// The dated cases are words-only on purpose, a learned term and a
/// reviewed one alike. This fixture first gave moonbase an explicit
/// edge to the zephyr cache, which no reviewed or model-learned
/// definition ever carries, and that edge was the only reason the
/// January check found a dependency the dated snapshot didn't hold:
/// without it the words vanished from the closure and the popover said
/// grounded. Discovery reads the all-time register now, and these
/// assertions are what would catch it going back.
#[tokio::test]
async fn grounding_reaches_the_press_the_term_list_and_the_dated_check() {
    use vibe_talk::glossary_dynamic::glossary_path;
    use vibe_talk::glossary_history::{append_definition, instant_ms};
    let backend = backend_with(vec![message(1, "alpha lane and moonbase both ran")]);
    let dir = testing::TempDir::new("glossary-grounding");
    let reviewed = dir.path().join("glossary.md");
    std::fs::write(
        &reviewed,
        "# Synthetic glossary\n\n- **gate**: the validation run a change passes\n- **harbor light**: the lamp the zephyr cache switches on\n",
    )
    .expect("reviewed glossary");
    let text = format!(
        "{}\n[storage]\npath = \"{}\"\n[summaries]\ncatchup_warmup_files = [\"{}\"]\n",
        testing::config_toml(),
        dir.path().join("store.db").display(),
        reviewed.display()
    );
    let (mut state, _discord, _store, summarizer) = testing::state_with_summarizer(&text);
    state.replace_chat(backend);
    let clock = testing::ManualClock::at(base_ms() + 3_600_000);
    let mut state = testing::with_message_cache(state, dir.path(), clock).await;
    state.catchup_summarizer = Some(summarizer);
    state.catchup_model = Some(Arc::from("fake-model"));
    fill(&state).await;

    let path = glossary_path(dir.path());
    let file = |row: &vibe_talk::glossary_dynamic::DynamicEntry, site: &str| {
        append_definition(&path, row, instant_ms(site), None).expect("dated definition")
    };
    // One dependency of each standing kind, plus a legacy term the page
    // links and the resolver's exact-channel snapshot doesn't hold.
    let mut alpha = sourced_row(
        "alpha lane",
        "the crew that runs the beta sweep through the gate from the harbor",
        Some(WRITE_CHANNEL),
    );
    alpha.dependencies = vec!["wave three".to_owned()];
    alpha.created = "2026-03-20T00:00:00Z".to_owned();
    file(&alpha, "2026-03-18T12:00:00Z");
    let mut beta = sourced_row(
        "beta sweep",
        "the nightly cleanup of old files",
        Some(WRITE_CHANNEL),
    );
    beta.created = "2026-03-01T00:00:00Z".to_owned();
    file(&beta, "2026-03-01T12:00:00Z");
    let mut harbor = sourced_row("harbor", "the queue a lane waits in", None);
    harbor.created = "2026-03-01T00:00:00Z".to_owned();
    file(&harbor, "2026-03-01T12:00:00Z");
    // The moved source, and a term redefined after its dependency
    // arrived: dangling in January, grounded in February, and a
    // different meaning altogether by March.
    let mut splice = learned_row("splice", "the assembly output", Some(WRITE_CHANNEL));
    splice.created = "2026-03-01T00:00:00Z".to_owned();
    file(&splice, "2026-03-01T12:00:00Z");
    let mut moonbase = sourced_row(
        "moonbase",
        "the nightly sweep the zephyr cache feeds",
        Some(WRITE_CHANNEL),
    );
    // No explicit edge: the words are the whole statement, as they are
    // for every definition a model or a person filed here.
    moonbase.created = "2026-01-12T00:00:00Z".to_owned();
    let first = file(&moonbase, "2026-01-10T12:00:00Z");
    let mut zephyr = sourced_row(
        "zephyr cache",
        "a cache for runner results",
        Some(WRITE_CHANNEL),
    );
    zephyr.created = "2026-02-02T00:00:00Z".to_owned();
    file(&zephyr, "2026-02-01T12:00:00Z");
    let mut crew = sourced_row(
        "moonbase",
        "the crew that runs the nightly sweep",
        Some(WRITE_CHANNEL),
    );
    crew.created = "2026-03-20T00:00:00Z".to_owned();
    crew.defined_on = Some("2026-03-15".to_owned());
    append_definition(
        &path,
        &crew,
        instant_ms("2026-03-18T12:00:00Z"),
        Some(first.id),
    )
    .expect("redefinition");

    let app = vibe_talk::http::router(state);
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "alpha lane", "context": "the alpha lane ran cleanly"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("found"), "{body}");
    assert_eq!(body["cached"], json!(true), "no model call: {body}");
    let grounding = &body["grounding"];
    assert_eq!(grounding["status"], json!("dangling"), "{body}");
    assert_eq!(grounding["reason"], json!("missing_dependency"), "{body}");
    assert_eq!(grounding["unattempted"], json!(0), "{body}");
    let deps = grounding["dependencies"].as_array().expect("dependencies");
    let named = |term: &str| {
        deps.iter()
            .find(|one| one["term"] == json!(term))
            .unwrap_or_else(|| panic!("no {term} in {body}"))
            .clone()
    };
    assert_eq!(named("beta sweep")["status"], json!("grounded"));
    assert_eq!(named("beta sweep")["origin"], json!("dynamic"));
    assert_eq!(
        named("beta sweep")["definition"],
        json!("the nightly cleanup of old files"),
        "the row opens in place: {body}"
    );
    assert_eq!(named("beta sweep")["source"]["kind"], json!("link"));
    assert_eq!(named("gate")["origin"], json!("reviewed"));
    assert_eq!(named("gate")["status"], json!("grounded"));
    assert_eq!(
        named("harbor")["status"],
        json!("grounded"),
        "a legacy term the page links isn't missing here: {body}"
    );
    // The term nobody defined isn't in the term list, which is why the
    // server has to be the one to name it.
    assert_eq!(named("wave three")["status"], json!("dangling"));
    assert_eq!(named("wave three")["reason"], json!("no_definition"));
    assert_eq!(named("wave three")["origin"], Value::Null);

    let (status, body) = get(
        &app,
        &format!("/api/v1/glossary/terms?channel={WRITE_CHANNEL}"),
        READ_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let terms = body["terms"].as_array().expect("terms");
    let term = |name: &str| {
        terms
            .iter()
            .find(|one| one["term"] == json!(name))
            .unwrap_or_else(|| panic!("no {name} in {body}"))
            .clone()
    };
    assert_eq!(term("alpha lane")["grounding"]["status"], json!("dangling"));
    assert_eq!(
        term("splice")["grounding"]["status"],
        json!("dangling"),
        "a moved source doesn't serve as known: {body}"
    );
    assert_eq!(
        term("splice")["grounding"]["reason"],
        json!("inaccessible_source")
    );
    assert!(
        term("splice")["source"].is_object(),
        "the address stays, since the message may open upstream: {body}"
    );
    assert_eq!(term("gate")["grounding"]["status"], json!("grounded"));
    assert_eq!(
        term("moonbase")["grounding"]["status"],
        json!("grounded"),
        "the standing meaning leans on nothing: {body}"
    );
    assert_eq!(
        term("harbor light")["grounding"]["status"],
        json!("grounded"),
        "a reviewed term whose dependency has arrived: {body}"
    );
    assert_eq!(
        term("harbor light")["grounding"]["dependencies"][0]["term"],
        json!("zephyr cache"),
        "the reviewed words found their dependency: {body}"
    );
    assert!(
        terms.iter().all(|one| one["term"] != json!("wave three")),
        "{body}"
    );

    // The dated check. Read scope, because a tap spends nothing.
    let check = |term: &str, at: &str| {
        let app = app.clone();
        let uri = format!(
            "/api/v1/channels/{WRITE_CHANNEL}/glossary/grounding?term={}&at_ms={}",
            term.replace(' ', "%20"),
            instant_ms(at).unwrap()
        );
        async move { get(&app, &uri, READ_TOKEN).await }
    };
    let (status, january) = check("moonbase", "2026-01-20T12:00:00Z").await;
    assert_eq!(status, StatusCode::OK, "{january}");
    assert_eq!(
        january["grounding"]["status"],
        json!("dangling"),
        "the zephyr cache wasn't defined yet: {january}"
    );
    // The row itself, since a count or a status alone could pass on an
    // edge the words never made.
    let january_deps = january["grounding"]["dependencies"]
        .as_array()
        .expect("dependencies");
    assert_eq!(january_deps.len(), 1, "{january}");
    assert_eq!(january_deps[0]["term"], json!("zephyr cache"), "{january}");
    assert_eq!(january_deps[0]["status"], json!("dangling"));
    assert_eq!(january_deps[0]["reason"], json!("no_definition"));
    assert_eq!(january_deps[0]["origin"], Value::Null, "{january}");
    assert_eq!(january_deps[0]["definition"], Value::Null, "{january}");
    assert_eq!(january_deps[0]["depth"], json!(1), "{january}");
    assert_eq!(january["grounding"]["unattempted"], json!(0));
    assert_eq!(
        january["grounding"]["at_ms"],
        json!(instant_ms("2026-01-20T12:00:00Z").unwrap())
    );
    let (_, february) = check("moonbase", "2026-02-15T12:00:00Z").await;
    assert_eq!(
        february["grounding"]["status"],
        json!("grounded"),
        "the same meaning, once its dependency arrived: {february}"
    );
    assert_eq!(
        february["grounding"]["dependencies"][0]["term"],
        json!("zephyr cache")
    );
    // A message older than the term gets the earliest meaning in the
    // popover, so the check runs where that meaning began and says so.
    let (_, before) = check("moonbase", "2026-01-01T12:00:00Z").await;
    assert_eq!(
        before["grounding"]["at_ms"],
        json!(instant_ms("2026-01-10T12:00:00Z").unwrap()),
        "{before}"
    );
    assert_eq!(before["grounding"]["status"], json!("dangling"));
    assert_eq!(
        before["grounding"]["dependencies"][0]["term"],
        json!("zephyr cache"),
        "a dependency arriving after the clamped instant still dangles: {before}"
    );
    // A reviewed term stands at every date and its dependencies still
    // move under it. Reviewed entries can't carry explicit edges at
    // all, so this is the case no fixture edge could ever have covered.
    let (status, january) = check("harbor light", "2026-01-20T12:00:00Z").await;
    assert_eq!(status, StatusCode::OK, "{january}");
    assert_eq!(
        january["grounding"]["status"],
        json!("dangling"),
        "a reviewed definition naming a later term read as grounded: {january}"
    );
    assert_eq!(january["grounding"]["reason"], json!("missing_dependency"));
    let deps = january["grounding"]["dependencies"]
        .as_array()
        .expect("dependencies");
    assert_eq!(deps.len(), 1, "{january}");
    assert_eq!(deps[0]["term"], json!("zephyr cache"), "{january}");
    assert_eq!(deps[0]["reason"], json!("no_definition"));
    assert_eq!(deps[0]["origin"], Value::Null);
    assert_eq!(deps[0]["depth"], json!(1));
    assert_eq!(
        january["grounding"]["at_ms"],
        json!(instant_ms("2026-01-20T12:00:00Z").unwrap()),
        "a reviewed term keeps the instant it was asked about: {january}"
    );
    let (_, february) = check("harbor light", "2026-02-15T12:00:00Z").await;
    assert_eq!(
        february["grounding"]["status"],
        json!("grounded"),
        "the same reviewed words, once the cache arrived: {february}"
    );
    assert_eq!(
        february["grounding"]["dependencies"][0]["origin"],
        json!("dynamic")
    );
    // No such term is a 404, not a dangling definition, and no term at
    // all is the caller's mistake.
    let (status, _) = check("wave three", "2026-02-15T12:00:00Z").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = get(
        &app,
        &format!("/api/v1/channels/{WRITE_CHANNEL}/glossary/grounding"),
        READ_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// `#3462`: a definition the store doesn't carry yet joins the
/// register as well as the definitions, so an existing term that
/// mentions it in words still closes the circle back to it. A probe
/// files nothing and an append can fail, and in both cases the press
/// checks the definition the reader is about to see; registering only
/// what the store held would read the cycle it just made as grounded.
#[tokio::test]
async fn a_fresh_root_keeps_the_circle_an_existing_terms_words_make_with_it() {
    let backend = backend_with(vec![message(1, "the orbit lane ran")]);
    let (state, _summarizer, dir) = cached_state(backend, true).await;
    file_row(
        dir.path(),
        &sourced_row(
            "orbit lane",
            "the lane the fresh lane schedules each night",
            Some(WRITE_CHANNEL),
        ),
    );
    let root = vibe_talk::glossary_resolver::Definition {
        term: "fresh lane".to_owned(),
        definition: "the crew that runs the orbit lane".to_owned(),
        origin: vibe_talk::glossary_resolver::Origin::Learned,
        sourced: true,
        case_sensitive: false,
        source: None,
        dependencies: Vec::new(),
    };
    let grounding = vibe_talk::glossary_grounding::for_definition(&state, WRITE_CHANNEL, root)
        .await
        .expect("the check finishes");
    assert_eq!(grounding.status, "dangling", "{grounding:?}");
    assert_eq!(grounding.reason.as_deref(), Some("cycle"), "{grounding:?}");
    assert_eq!(grounding.dependencies.len(), 1, "{grounding:?}");
    assert_eq!(grounding.dependencies[0].term, "orbit lane");
    assert_eq!(grounding.dependencies[0].reason.as_deref(), Some("cycle"));
    assert_eq!(grounding.dependencies[0].depth, 1);
}

/// `#3462`: a closure wider than the bound comes back unattempted with
/// the remainder counted, never grounded on the part that was checked.
#[tokio::test]
async fn a_closure_past_the_bound_reads_unattempted_through_the_router() {
    let backend = backend_with(vec![message(1, "the alpha lane ran")]);
    let (state, _summarizer, dir) = cached_state(backend, true).await;
    fill(&state).await;
    let names: Vec<String> = (1..=14).map(|at| format!("sweep{at:02}")).collect();
    for name in &names {
        file_row(
            dir.path(),
            &sourced_row(name, "a nightly cleanup of old files", Some(WRITE_CHANNEL)),
        );
    }
    let mut alpha = sourced_row(
        "alpha lane",
        "the crew that runs every sweep",
        Some(WRITE_CHANNEL),
    );
    alpha.dependencies = names;
    file_row(dir.path(), &alpha);

    let app = vibe_talk::http::router(state);
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "alpha lane"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let grounding = &body["grounding"];
    assert_eq!(grounding["status"], json!("unattempted"), "{body}");
    assert_eq!(grounding["reason"], json!("closure_bound"), "{body}");
    assert_eq!(
        grounding["dependencies"].as_array().map(Vec::len),
        Some(vibe_talk::glossary_grounding::MAX_CHECKED_DEPENDENCIES),
        "{body}"
    );
    assert_eq!(grounding["unattempted"], json!(2), "{body}");
    assert!(
        grounding["dependencies"]
            .as_array()
            .expect("dependencies")
            .iter()
            .all(|one| one["status"] == json!("grounded")),
        "what was checked holds; the verdict is about the rest: {body}"
    );
    // The term list says the same thing, so the link and the popover
    // can't disagree about a term nobody finished checking.
    let (_, body) = get(
        &app,
        &format!("/api/v1/glossary/terms?channel={WRITE_CHANNEL}"),
        READ_TOKEN,
    )
    .await;
    let alpha = body["terms"]
        .as_array()
        .expect("terms")
        .iter()
        .find(|one| one["term"] == json!("alpha lane"))
        .expect("alpha lane")
        .clone();
    assert_eq!(alpha["grounding"]["status"], json!("unattempted"), "{body}");
    assert_eq!(alpha["grounding"]["unattempted"], json!(2));
}

/// `#3462`: a words-only definition naming a deleted term dangles,
/// through the term list and the dated check alike. Replay clears a
/// deletion's meanings at every date, so the histories that survived
/// were all the register read and the term vanished from the closure
/// exactly as a dependency defined later used to — including on dates
/// before somebody deleted it, which is the store's undated deletion
/// rather than a verdict this check invents.
///
/// The other two names in the same words are the bounds. A term another
/// channel defined and deleted isn't this channel's to register, and a
/// proposal alone was never a definition, so neither may dangle it.
#[tokio::test]
async fn a_deleted_dependency_dangles_through_the_words() {
    use vibe_talk::glossary_dynamic::glossary_path;
    use vibe_talk::glossary_history::{
        append_definition, append_event, instant_ms, HistoryEvent, ProposalEvent,
    };
    let backend = backend_with(vec![message(1, "the alpha lane ran")]);
    let (state, _summarizer, dir) = cached_state(backend, true).await;
    fill(&state).await;
    let path = glossary_path(dir.path());
    let file = |row: &vibe_talk::glossary_dynamic::DynamicEntry, site: &str| {
        append_definition(&path, row, instant_ms(site), None).expect("dated definition")
    };
    let delete = |term: &str, channel: &str, at: &str| {
        let mut row = learned_row(term, "", Some(channel));
        row.deleted = true;
        row.source = None;
        row.created = at.to_owned();
        file_row(dir.path(), &row);
    };
    let mut zephyr = sourced_row(
        "zephyr cache",
        "a cache for runner results",
        Some(WRITE_CHANNEL),
    );
    zephyr.created = "2026-01-02T00:00:00Z".to_owned();
    file(&zephyr, "2026-01-02T12:00:00Z");
    let mut orbit = sourced_row(
        "orbit lane",
        "another channel's lane",
        Some(testing::READ_CHANNEL),
    );
    orbit.created = "2026-01-03T00:00:00Z".to_owned();
    file(&orbit, "2026-01-03T12:00:00Z");
    let mut gamma = sourced_row("gamma job", "maybe a cleanup", Some(WRITE_CHANNEL));
    gamma.created = "2026-01-04T00:00:00Z".to_owned();
    append_event(
        &path,
        &HistoryEvent::Proposal(ProposalEvent::coding_agent(&gamma, None, None, false)),
    )
    .expect("proposal alone");
    let mut alpha = sourced_row(
        "alpha lane",
        "the crew that runs the zephyr cache past the orbit lane and the gamma job",
        Some(WRITE_CHANNEL),
    );
    // No explicit edge, as every model-learned definition stands.
    alpha.created = "2026-01-12T00:00:00Z".to_owned();
    file(&alpha, "2026-01-10T12:00:00Z");
    delete("zephyr cache", WRITE_CHANNEL, "2026-02-01T00:00:00Z");
    delete("orbit lane", testing::READ_CHANNEL, "2026-02-01T00:00:00Z");

    let app = vibe_talk::http::router(state);
    // Before the deletion as well as after it: the meanings are gone at
    // every date, so a January message can't be answered from them.
    for at in ["2026-01-20T12:00:00Z", "2026-03-01T12:00:00Z"] {
        let (status, body) = get(
            &app,
            &format!(
                "/api/v1/channels/{WRITE_CHANNEL}/glossary/grounding?term=alpha%20lane&at_ms={}",
                instant_ms(at).unwrap()
            ),
            READ_TOKEN,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["grounding"]["status"],
            json!("dangling"),
            "a definition naming a deleted term read grounded at {at}: {body}"
        );
        assert_eq!(body["grounding"]["reason"], json!("missing_dependency"));
        let deps = body["grounding"]["dependencies"]
            .as_array()
            .expect("dependencies");
        assert_eq!(
            deps.len(),
            1,
            "another channel's term or a proposal registered here: {body}"
        );
        assert_eq!(deps[0]["term"], json!("zephyr cache"), "{body}");
        assert_eq!(deps[0]["reason"], json!("no_definition"));
        assert_eq!(deps[0]["origin"], Value::Null, "{body}");
        assert_eq!(deps[0]["depth"], json!(1), "{body}");
    }
    // The term list says the same thing, and the deleted term itself
    // still isn't a row a reader links.
    let (status, body) = get(
        &app,
        &format!("/api/v1/glossary/terms?channel={WRITE_CHANNEL}"),
        READ_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let terms = body["terms"].as_array().expect("terms");
    assert!(
        terms.iter().all(|one| one["term"] != json!("zephyr cache")),
        "{body}"
    );
    let alpha = terms
        .iter()
        .find(|one| one["term"] == json!("alpha lane"))
        .expect("alpha lane");
    assert_eq!(alpha["grounding"]["status"], json!("dangling"), "{body}");
    assert_eq!(
        alpha["grounding"]["dependencies"][0]["term"],
        json!("zephyr cache"),
        "{body}"
    );
}

/// A message in the other configured channel.
fn other_channel(seq: i64, content: &str) -> Message {
    let mut held = message(seq, content);
    held.channel_id = ChannelId(testing::READ_CHANNEL.to_owned());
    held
}

/// The JSON a model answers with when it chooses one message.
fn choosing(term: &str, definition: &str, source_id: &str) -> String {
    format!(
        "{{\"term\":\"{term}\",\"definition\":\"{definition}\",\
         \"source_kind\":\"message\",\"source_id\":\"{source_id}\"}}"
    )
}

/// The review's probe as a fixture (`#3463`): this channel defines
/// moonbase and so does another one, with the local definition ranked
/// first, plus a local usage a retry could wrongly cite. Returns the
/// state with no retrieval time budget in force — counted searches
/// decide these tests, never a clock — beside the local, foreign and
/// usage ids.
async fn local_and_foreign(
    extra: &str,
) -> (
    vibe_talk::state::AppState,
    Arc<vibe_talk::summarize::fake::FakeSummarizer>,
    testing::TempDir,
    String,
    String,
    String,
) {
    let foreign = other_channel(
        1,
        "Moonbase means the nightly job that sweeps caches for the other team. \
         OTHERCHANNELMARKER",
    );
    let local = message(
        2,
        "Moonbase means the local cache sweep this channel runs each night",
    );
    let usage = message(3, "moonbase ran late again and the gate waited on it");
    let ids = (
        local.id.as_str().to_owned(),
        foreign.id.as_str().to_owned(),
        usage.id.as_str().to_owned(),
    );
    let backend = backend_with(vec![foreign, local, usage]);
    let (mut state, summarizer, dir) = cached_state_with(backend, true, extra).await;
    state.glossary_time_budget_ms = u64::MAX;
    fill_channel(&state, testing::READ_CHANNEL).await;
    fill(&state).await;
    (state, summarizer, dir, ids.0, ids.1, ids.2)
}

fn foreign_answer(foreign_id: &str) -> String {
    choosing(
        "moonbase",
        "the nightly job that sweeps caches for the other team",
        foreign_id,
    )
}

fn local_answer(local_id: &str) -> String {
    choosing(
        "moonbase",
        "the local cache sweep this channel runs each night",
        local_id,
    )
}

/// `#3463`: another channel's definition is context the model may
/// read, ranked behind this channel's own evidence, and code turns it
/// away at the filing gate even where the model chooses it anyway.
/// The old lookup filed that meaning as a local row, which is exactly
/// the bug: global evidence, one channel's glossary. This is also
/// the retry's control, because no eligible source carries a gloss
/// here, so a second call could only decline again.
#[tokio::test]
async fn another_channels_definition_doesnt_land_in_this_glossary() {
    let mut foreign = message(
        1,
        "Moonbase is the nightly job that sweeps caches for the other team",
    );
    foreign.channel_id = ChannelId(testing::READ_CHANNEL.to_owned());
    let foreign_id = foreign.id.as_str().to_owned();
    let local = message(2, "moonbase ran late again and the gate waited on it");
    let backend = backend_with(vec![foreign, local]);
    let (state, summarizer, dir) =
        cached_state_with(backend.clone(), true, "[summaries]\nwtf_probe = true\n").await;
    fill_channel(&state, testing::READ_CHANNEL).await;
    fill(&state).await;
    summarizer.answer_with(&format!(
        "{{\"term\":\"moonbase\",\"definition\":\"the nightly job that sweeps caches for the other team\",\"source_kind\":\"message\",\"source_id\":\"{foreign_id}\"}}"
    ));
    let app = vibe_talk::http::router(state);
    // A retrieval probe doesn't call foreign context strong evidence,
    // since no lookup could file a definition from it.
    let (status, body) = post(
        &app,
        &format!("{}?probe=retrieval", lookup_path()),
        Some(WRITE_TOKEN),
        &json!({"selected": "moonbase"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("not_found"), "{body}");
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "moonbase", "context": "moonbase ran late again"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("not_found"), "{body}");
    assert!(
        body["reason"].as_str().is_some_and(|reason| {
            reason.contains("I didn't find a definition in this channel")
                && reason.contains("another channel defines it")
                && !reason.contains("Nothing in this channel defines")
        }),
        "bounded retrieval can't claim the channel holds nothing: {body}"
    );
    assert!(
        vibe_talk::glossary_dynamic::load_entries(dir.path()).is_empty(),
        "another channel's meaning landed in this glossary"
    );
    let records = vibe_talk::glossary_lookup_log::read_records(dir.path());
    assert_eq!(records[1].outcome, "miss_cross_channel_definition");
    assert_eq!(records[1].engine, "wtf-engine-7");
    assert_eq!(records[1].v, 5);
    assert!(!records[1].scope_retry, "{records:?}");
    // The prompt ranked and marked the evidence, rather than leaving
    // the model to guess which channel a message came from. Exactly
    // one call stood behind it: the retrieval probe called no model,
    // and local usage beside a foreign definition buys no retry.
    let calls = summarizer.prompt_calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let (system, prompt) = &calls[0];
    assert!(system.contains("context only"), "{system}");
    let local_at = prompt.find("scope=this_channel").expect("local evidence");
    let foreign_at = prompt
        .find("scope=another_channel")
        .expect("foreign context still reached the model");
    assert!(
        local_at < foreign_at,
        "local evidence should stand first: {prompt}"
    );
}

/// `#3463` review fix: the case the scope gate exists for. Both
/// channels define moonbase, this channel's definition stands first,
/// and the model chooses the foreign one anyway, so the old code
/// answered `not_found` and told the reader nothing here defined it.
/// The seed now gets one bounded second attempt over eligible sources
/// alone, through the real router for both an operator's full probe
/// and a press, while a retrieval probe still calls no model.
#[tokio::test]
async fn a_model_that_chooses_context_is_asked_once_more_locally() {
    let (state, summarizer, dir, local_id, foreign_id, _usage_id) =
        local_and_foreign("[summaries]\nwtf_probe = true\n").await;
    let app = vibe_talk::http::router(state);
    let selection = json!({"selected": "moonbase", "context": "moonbase ran late again"});

    let (status, body) = post(
        &app,
        &format!("{}?probe=retrieval", lookup_path()),
        Some(WRITE_TOKEN),
        &selection,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("evidence"), "{body}");
    assert!(
        summarizer.prompt_calls().is_empty(),
        "a retrieval probe calls no model"
    );

    // A full probe measures the real lookup, retry included, and
    // still files nothing.
    summarizer.answer_prompts_with(vec![foreign_answer(&foreign_id), local_answer(&local_id)]);
    // Quota runs out between the attempts, twice over (`#3457`).
    summarizer.script_prompt_winners(
        [
            ("messages_api", "model-a"),
            ("gemini_api", "model-b"),
            ("messages_api", "model-a"),
            ("gemini_api", "model-b"),
        ]
        .into_iter()
        .map(|(backend, model)| vibe_talk::summarize::CallWinner {
            backend: backend.to_owned(),
            // Vertex, not Anthropic: the slug alone used to say
            // neither and the panel guessed wrong (#3457).
            dialect: (backend == "messages_api").then(|| "vertex".to_owned()),
            model: Some(model.to_owned()),
        })
        .collect(),
    );
    let (status, body) = post(
        &app,
        &format!("{}?probe=full", lookup_path()),
        Some(WRITE_TOKEN),
        &selection,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("found"), "{body}");
    assert_eq!(body["saved"], json!(false), "a probe never saves: {body}");
    assert_eq!(body["diagnostics"]["scope_retry"], json!(true), "{body}");
    assert_eq!(summarizer.prompt_calls().len(), 2);
    assert!(vibe_talk::glossary_dynamic::load_entries(dir.path()).is_empty());

    summarizer.answer_prompts_with(vec![foreign_answer(&foreign_id), local_answer(&local_id)]);
    let (status, body) = post(&app, &lookup_path(), Some(WRITE_TOKEN), &selection).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("found"), "{body}");
    assert_eq!(body["saved"], json!(true), "{body}");
    assert_eq!(
        body["definition"],
        json!("the local cache sweep this channel runs each night"),
        "{body}"
    );
    let learned = vibe_talk::glossary_dynamic::load_entries(dir.path());
    assert_eq!(learned.len(), 1, "{learned:?}");
    assert_eq!(learned[0].term, "moonbase");
    assert_eq!(learned[0].channel.as_deref(), Some(WRITE_CHANNEL));
    assert!(
        matches!(
            &learned[0].source,
            Some(vibe_talk::glossary_dynamic::GlossarySource::Message { channel, message, .. })
                if channel == WRITE_CHANNEL && message == &local_id
        ),
        "the row rests on this channel's message: {learned:?}"
    );

    // Two calls per lookup, and no foreign scope, id or excerpt in
    // either second prompt.
    let calls = summarizer.prompt_calls();
    assert_eq!(calls.len(), 4, "{calls:?}");
    for (first, second) in [(&calls[0].1, &calls[1].1), (&calls[2].1, &calls[3].1)] {
        assert!(first.contains("OTHERCHANNELMARKER"), "{first}");
        let local_at = first.find("scope=this_channel").expect("local evidence");
        let foreign_at = first
            .find("scope=another_channel")
            .expect("foreign context");
        assert!(local_at < foreign_at, "local evidence stood first: {first}");
        assert!(second.contains(&format!("id={local_id}")), "{second}");
        assert!(second.contains("scope=this_channel"), "{second}");
        for absent in [
            "scope=another_channel",
            "scope=document_not_mentioned_here",
            "OTHERCHANNELMARKER",
            foreign_id.as_str(),
            "for the other team",
        ] {
            assert!(
                !second.contains(absent),
                "{absent} reached the retry: {second}"
            );
        }
    }
    let records = vibe_talk::glossary_lookup_log::read_records(dir.path());
    assert_eq!(records.len(), 3, "{records:?}");
    assert!(!records[0].scope_retry, "the retrieval probe: {records:?}");
    for record in &records[1..] {
        assert_eq!(record.outcome, "found", "{record:?}");
        assert!(record.scope_retry, "{record:?}");
        assert_eq!(record.engine, "wtf-engine-7");
        assert_eq!(record.v, 5);
        assert_eq!(
            record.source.as_ref().map(|s| s.id.as_str()),
            Some(local_id.as_str()),
            "{record:?}"
        );
        // The outcome rests on the retry, and the first attempt's
        // provider survives beside it rather than being overwritten.
        assert_eq!(record.backend.as_deref(), Some("gemini_api"));
        assert_eq!(record.model.as_deref(), Some("model-b"));
        assert_eq!(
            record.first_attempt.as_ref().map(|held| held.label()),
            Some("messages_api (vertex)/model-a".to_owned())
        );
    }
    assert_eq!(
        learned[0].model, "model-b",
        "the row's author answered the retry"
    );
}

/// What a retry's answer may claim (`#3463`). Only an explicit
/// decline is a judgement that the eligible evidence defines nothing,
/// so only it earns the cross-channel miss. Garbage, a term outside
/// the seed, an unlinked source and usage dressed up are lookup
/// errors, because code knows a defining shape stood in front of the
/// model and none of those answers says this channel holds nothing.
#[tokio::test]
async fn only_a_declining_retry_earns_the_cross_channel_miss() {
    use vibe_talk::glossary_resolver::SeedState;

    for case in ["declined", "garbage", "outside", "unlinked", "usage"] {
        let (state, summarizer, dir, local_id, foreign_id, usage_id) = local_and_foreign("").await;
        let second = match case {
            "declined" => "{\"term\": null}".to_owned(),
            "garbage" => "the moonbase thing, probably the sweep".to_owned(),
            "outside" => choosing(
                "zephyr",
                "the local cache sweep this channel runs each night",
                &local_id,
            ),
            "unlinked" => choosing(
                "moonbase",
                "the local cache sweep this channel runs each night",
                "999999999999",
            ),
            _ => choosing(
                "moonbase",
                "the local cache sweep this channel runs each night",
                &usage_id,
            ),
        };
        summarizer.answer_prompts_with(vec![foreign_answer(&foreign_id), second]);
        let resolution = vibe_talk::glossary_resolver::resolve(
            &state,
            WRITE_CHANNEL,
            &[vibe_talk::glossary_resolver::Seed {
                selected: "moonbase".to_owned(),
                context: "moonbase ran late again".to_owned(),
                message_id: None,
            }],
            vibe_talk::glossary_resolver::Budget::lookup(&state),
            vibe_talk::glossary_resolver::Policy::wtf(None),
        )
        .await;
        assert_eq!(summarizer.prompt_calls().len(), 2, "{case}");
        assert_eq!(resolution.spend.model_calls, 2, "{case}: the true total");
        assert_eq!(resolution.spend.scope_retries, 1, "{case}");
        assert!(resolution.traces[0].scope_retry, "{case}");
        assert!(
            vibe_talk::glossary_dynamic::load_entries(dir.path()).is_empty(),
            "{case}: nothing was filed"
        );
        if case == "declined" {
            assert_eq!(resolution.seeds[0].state, SeedState::NotFound, "{case}");
            assert_eq!(
                resolution.traces[0].outcome, "miss_cross_channel_definition",
                "{case}"
            );
            let reason = resolution.seeds[0].reason.as_deref().expect("reason");
            assert!(
                reason.contains("I didn't find a definition in this channel")
                    && reason.contains("another channel defines it"),
                "{reason}"
            );
            assert_eq!(
                resolution.traces[0].term.as_deref(),
                Some("moonbase"),
                "the miss names what the gate turned away"
            );
        } else {
            assert_eq!(resolution.seeds[0].state, SeedState::Error, "{case}");
            assert!(resolution.seeds[0].error.is_some(), "{case}");
            assert!(
                resolution.traces[0].outcome.is_empty(),
                "{case}: an errored seed keeps an empty outcome for its caller"
            );
            assert_eq!(
                resolution.traces[0].error.as_deref(),
                Some(match case {
                    "garbage" => "scope_retry_garbage",
                    "outside" => "scope_retry_term_not_in_seed",
                    "unlinked" => "scope_retry_unlinked_source",
                    _ => "scope_retry_usage_only",
                }),
                "{case}"
            );
            assert_eq!(
                resolution.nodes["moonbase"].status,
                vibe_talk::glossary_resolver::Status::Dangling(
                    vibe_talk::glossary_resolver::Dangling::LookupError
                ),
                "{case}"
            );
            assert!(
                !resolution.seeds[0].evidence.is_empty(),
                "{case}: a lookup error still carries messages to point at"
            );
        }
    }
}

/// `#3463` delta review: a press's log line keeps which way its scope
/// retry failed. The resolver recorded `scope_retry_garbage` and the
/// route then overwrote it with the API's own code wherever the
/// outcome stood empty, so the line said a retry ran and nothing
/// about what it did. The shipped tests called the resolver directly,
/// which is why they stayed green; this one goes through the router.
#[tokio::test]
async fn a_press_keeps_the_code_its_scope_retry_failed_with() {
    let (state, summarizer, dir, _local_id, foreign_id, _usage_id) = local_and_foreign("").await;
    summarizer.answer_prompts_with(vec![
        foreign_answer(&foreign_id),
        "the moonbase thing, probably the sweep".to_owned(),
    ]);
    let app = vibe_talk::http::router(state);
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "moonbase", "context": "moonbase ran late again"}),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let records = vibe_talk::glossary_lookup_log::read_records(dir.path());
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].outcome, "error");
    assert!(records[0].scope_retry, "{records:?}");
    assert_eq!(records[0].error.as_deref(), Some("scope_retry_garbage"));
}

/// `#3457` review: a scope retry that fails on every backend files
/// an error with no winner, through the real router and on both
/// error arms. The retry branch copied the first winner aside
/// without clearing the trace, and both arms return that trace as
/// it stands, so a press whose first call chose a foreign
/// definition on one provider and whose retry then failed
/// everywhere stood in that provider's WTF? row. The shipped retry
/// test scripted only a success, which overwrites the fields
/// anyway.
#[tokio::test]
async fn a_retry_that_fails_everywhere_files_no_winner() {
    use vibe_talk::summarize::SummaryError;

    for (name, failure) in [
        (
            "every backend unreachable",
            SummaryError::Transport("every backend is down".to_owned()),
        ),
        (
            "nothing configured to answer",
            SummaryError::NotConfigured("summaries.llm"),
        ),
    ] {
        let (state, summarizer, dir, _local_id, foreign_id, _usage_id) =
            local_and_foreign("").await;
        summarizer.answer_prompts_with(vec![foreign_answer(&foreign_id)]);
        summarizer.script_prompt_winners(vec![vibe_talk::summarize::CallWinner {
            backend: "messages_api".to_owned(),
            dialect: Some("vertex".to_owned()),
            model: Some("model-a".to_owned()),
        }]);
        summarizer.script_prompt_errors(vec![None, Some(failure)]);
        let app = vibe_talk::http::router(state);
        let (status, body) = post(
            &app,
            &lookup_path(),
            Some(WRITE_TOKEN),
            &json!({"selected": "moonbase", "context": "moonbase ran late again"}),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{name}: {body}");
        assert_eq!(summarizer.prompt_calls().len(), 2, "{name}: the retry ran");
        let records = vibe_talk::glossary_lookup_log::read_records(dir.path());
        assert_eq!(records.len(), 1, "{name}: {records:?}");
        let record = &records[0];
        assert_eq!(record.outcome, "error", "{name}");
        assert!(record.scope_retry, "{name}: {record:?}");
        assert_eq!(record.engine, "wtf-engine-7", "{name}");
        assert_eq!(record.v, 5, "{name}");
        assert_eq!(
            (
                record.backend.as_deref(),
                record.dialect.as_deref(),
                record.model.as_deref()
            ),
            (None, None, None),
            "{name}: an outcome that rests on a failure has no winner: {record:?}"
        );
        assert_eq!(
            record.first_attempt.as_ref().map(|held| held.label()),
            Some("messages_api (vertex)/model-a".to_owned()),
            "{name}: the call that did answer survives beside it"
        );
        assert!(
            vibe_talk::glossary_dynamic::load_entries(dir.path()).is_empty(),
            "{name}: nothing was filed"
        );
    }
}

/// `#3463`: a retry can't starve a later seed. Daily gives a batch
/// one first attempt per term, and a retry charged to that shared
/// pool would let the first term's disobedient model spend the second
/// term's call, leaving it unattempted however plainly this channel
/// defined it. The spend still reports every call that happened.
#[tokio::test]
async fn a_scope_retry_cant_spend_a_later_seeds_call() {
    let foreign = other_channel(
        1,
        "Moonbase means the nightly job that sweeps caches for the other team. \
         OTHERCHANNELMARKER",
    );
    let local = message(
        2,
        "Moonbase means the local cache sweep this channel runs each night",
    );
    let zephyr = message(3, "Zephyr means the lane that rebuilds the cache writer");
    let (local_id, foreign_id, zephyr_id) = (
        local.id.as_str().to_owned(),
        foreign.id.as_str().to_owned(),
        zephyr.id.as_str().to_owned(),
    );
    let backend = backend_with(vec![foreign, local, zephyr]);
    let (mut state, summarizer, dir) = cached_state(backend, true).await;
    state.glossary_time_budget_ms = u64::MAX;
    fill_channel(&state, testing::READ_CHANNEL).await;
    fill(&state).await;
    summarizer.answer_prompts_with(vec![
        foreign_answer(&foreign_id),
        local_answer(&local_id),
        choosing(
            "zephyr",
            "the lane that rebuilds the cache writer",
            &zephyr_id,
        ),
    ]);
    let seeds = vec![
        vibe_talk::glossary_resolver::Seed {
            selected: "moonbase".to_owned(),
            ..Default::default()
        },
        vibe_talk::glossary_resolver::Seed {
            selected: "zephyr".to_owned(),
            ..Default::default()
        },
    ];
    // Two first attempts for two terms, exactly as Daily sends it.
    let budget = vibe_talk::glossary_resolver::Budget::lookup(&state).for_terms(2);
    assert_eq!(budget.model_calls, 2);
    let resolution = vibe_talk::glossary_resolver::resolve(
        &state,
        WRITE_CHANNEL,
        &seeds,
        budget,
        vibe_talk::glossary_resolver::Policy::daily(),
    )
    .await;
    assert_eq!(
        resolution.seeds[0].state,
        vibe_talk::glossary_resolver::SeedState::Found
    );
    assert_eq!(
        resolution.seeds[1].state,
        vibe_talk::glossary_resolver::SeedState::Found,
        "the later seed kept its own call: {:?}",
        resolution.traces
    );
    assert_eq!(
        resolution.spend.model_calls, 3,
        "the true total, retry included"
    );
    assert_eq!(resolution.spend.scope_retries, 1);
    assert!(resolution.traces[0].scope_retry);
    assert!(!resolution.traces[1].scope_retry);
    assert_eq!(summarizer.prompt_calls().len(), 3);
    let learned: Vec<String> = vibe_talk::glossary_dynamic::load_entries(dir.path())
        .into_iter()
        .map(|row| row.term)
        .collect();
    assert_eq!(learned, ["moonbase", "zephyr"]);
}

/// `#3463` review fix, link saturation: ranking used to happen after
/// a merged search had already cut to six hits across channels, so
/// seven newer foreign messages carrying the same ticket kept this
/// channel's older defining message out of the answer entirely. Four
/// newer local cues fill the recent bucket and stop global searching,
/// which leaves the link token as the only route to the definition.
#[tokio::test]
async fn foreign_link_hits_cant_spend_this_channels_limit() {
    let defining = message(
        1,
        "Moonbase means the local cache sweep this channel runs each night. TKT-3463",
    );
    let defining_id = defining.id.as_str().to_owned();
    let mut messages = vec![defining];
    // Four newer local messages with a definitional cue. They take
    // the recent bucket's four slots on score and time, and three
    // strong hits are enough to stop the global searches.
    for seq in 2..=5 {
        messages.push(message(
            seq,
            &format!("moonbase: the sweep is late again on run {seq}"),
        ));
    }
    for seq in 10..=16 {
        messages.push(other_channel(
            seq,
            &format!("TKT-3463 moved again for the other team, note {seq}"),
        ));
    }
    // The backend pages in the order it holds, so keep time order.
    messages.sort_by_key(|held| held.created_ms().unwrap_or(0));
    let backend = backend_with(messages);
    let (mut state, summarizer, dir) = cached_state(backend, true).await;
    state.glossary_time_budget_ms = u64::MAX;
    fill_channel(&state, testing::READ_CHANNEL).await;
    fill(&state).await;
    summarizer.answer_with(&local_answer(&defining_id));
    let app = vibe_talk::http::router(state);
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "moonbase", "context": "moonbase is late, see TKT-3463"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let calls = summarizer.prompt_calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(
        calls[0].1.contains(&format!("id={defining_id}")),
        "the defining message reached the prompt: {}",
        calls[0].1
    );
    assert_eq!(body["state"], json!("found"), "{body}");
    assert_eq!(body["saved"], json!(true), "{body}");
    let records = vibe_talk::glossary_lookup_log::read_records(dir.path());
    let record = &records[0];
    assert!(
        record
            .candidates
            .iter()
            .any(|held| held.id == defining_id && held.bucket == "link"),
        "the link bucket carried it, not the recent window: {record:?}"
    );
    // One planned search against the budget, six hits per scope, and
    // the logged count sums this channel's one with the rest's six.
    assert_eq!(record.queries.len(), 1, "{record:?}");
    assert_eq!(record.queries[0].kind, "link");
    assert_eq!(record.queries[0].hits, 7, "{record:?}");
}

/// `#3463` review fix, global saturation. This channel's definition
/// sits behind more than 300 newer messages, so the thread and the
/// recent window can't hand it over, and thirteen newer foreign
/// messages name the term. A merged twelve-hit search lost the local
/// definition before ranking ran, and its merge also discarded
/// everything older than the newest point a foreign channel stopped
/// on. The fillers name no term and carry no cue on purpose: three
/// strong local hits would have stopped global searching entirely,
/// which is a different bound and not this test's.
#[tokio::test]
async fn a_busy_foreign_channel_cant_bury_an_older_local_definition() {
    let defining = message(
        1,
        "Moonbase means the local cache sweep this channel runs each night",
    );
    let defining_id = defining.id.as_str().to_owned();
    let mut messages = vec![defining];
    for seq in 2..=320 {
        messages.push(message(
            seq,
            &format!("routine build note {seq}, the cache behaved and nothing changed"),
        ));
    }
    for seq in 400..=412 {
        messages.push(other_channel(
            seq,
            &format!("moonbase came up again for the other team, note {seq}"),
        ));
    }
    messages.sort_by_key(|held| held.created_ms().unwrap_or(0));
    let backend = backend_with(messages);
    let (mut state, summarizer, dir) =
        cached_state_with(backend, true, "[summaries]\nwtf_probe = true\n").await;
    state.glossary_time_budget_ms = u64::MAX;
    fill_channel(&state, testing::READ_CHANNEL).await;
    fill(&state).await;
    summarizer.answer_with(&local_answer(&defining_id));
    let app = vibe_talk::http::router(state);

    // The retrieval probe calls the saturated local evidence strong,
    // since a probe saying so is part of the claim.
    let (status, body) = post(
        &app,
        &format!("{}?probe=retrieval", lookup_path()),
        Some(WRITE_TOKEN),
        &json!({"selected": "moonbase"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("evidence"), "{body}");
    assert!(
        summarizer.prompt_calls().is_empty(),
        "a retrieval probe calls no model"
    );

    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "moonbase"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let calls = summarizer.prompt_calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(
        calls[0].1.contains(&format!("id={defining_id}")),
        "the defining message reached the prompt: {}",
        calls[0].1
    );
    assert_eq!(body["state"], json!("found"), "{body}");
    assert_eq!(body["saved"], json!(true), "{body}");
    let records = vibe_talk::glossary_lookup_log::read_records(dir.path());
    let record = &records[1];
    assert_eq!(record.buckets.channel_recent_scanned, 300, "{record:?}");
    assert!(
        record
            .candidates
            .iter()
            .any(|held| held.id == defining_id && held.bucket == "global"),
        "global searching carried it, not the recent window: {record:?}"
    );
    // One planned query, twelve hits per scope: this channel's one
    // beside the rest's twelve, summed in the log and counted once
    // against the budget.
    assert_eq!(record.queries.len(), 1, "{record:?}");
    assert_eq!(record.queries[0].hits, 13, "{record:?}");
}

/// A document this channel mentioned may define a term for it, and a
/// fetched document nobody here mentioned may not (`#3463`). The
/// mention is what makes a document the channel's, so the two lookups
/// differ in that one fact.
#[tokio::test]
async fn only_a_document_this_channel_mentioned_may_define() {
    use vibe_talk::documents::{Entry, FetchError, FetchedRaw, Fetcher, Index, Service};

    struct FakeDocs;
    #[async_trait::async_trait]
    impl Fetcher for FakeDocs {
        async fn fetch(&self, entry: &Entry) -> Result<FetchedRaw, FetchError> {
            let content = if entry.key.contains("local") {
                "# Local plan\n\nZephyr means the lane that rebuilds the cache writer.\n"
            } else {
                "# Other plan\n\nMoonbase means the nightly job that sweeps caches.\n"
            };
            Ok(FetchedRaw {
                content: content.to_owned(),
                version: Some("v1".to_owned()),
                moved_to: None,
            })
        }
        async fn current_version(&self, _entry: &Entry) -> Result<Option<String>, FetchError> {
            Ok(Some("v1".to_owned()))
        }
    }

    const LOCAL_KEY: &str = "github:octo/widgets@main:docs/local.md";
    const OTHER_KEY: &str = "github:octo/widgets@main:docs/other.md";
    let backend = backend_with(vec![
        message(1, "moonbase ran late and zephyr waited on it"),
        message(2, "zephyr is stacked behind the cache work"),
    ]);
    let (mut state, summarizer, dir) = cached_state(backend.clone(), true).await;
    fill(&state).await;
    let index = Arc::new(Index::new(Vec::new()));
    index.apply_message(
        WRITE_CHANNEL,
        "1000000000000000001",
        Some(1_000),
        "agent",
        None,
        "https://github.com/octo/widgets/blob/main/docs/local.md",
    );
    index.apply_message(
        testing::READ_CHANNEL,
        "1000000000000000002",
        Some(2_000),
        "agent",
        None,
        "https://github.com/octo/widgets/blob/main/docs/other.md",
    );
    state.documents = Arc::new(Service::new(index, Arc::new(FakeDocs), 100, 1 << 20));
    state
        .documents
        .fetch_one(LOCAL_KEY)
        .await
        .expect("local doc");
    state
        .documents
        .fetch_one(OTHER_KEY)
        .await
        .expect("other doc");
    let app = vibe_talk::http::router(state);

    summarizer.answer_with(&format!(
        "{{\"term\":\"moonbase\",\"definition\":\"the nightly job that sweeps caches\",\"source_kind\":\"document\",\"source_id\":\"{OTHER_KEY}\"}}"
    ));
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "moonbase"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("not_found"), "{body}");
    assert!(
        body["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("hasn't mentioned")),
        "{body}"
    );

    summarizer.answer_with(&format!(
        "{{\"term\":\"zephyr\",\"definition\":\"the lane that rebuilds the cache writer\",\"source_kind\":\"document\",\"source_id\":\"{LOCAL_KEY}\"}}"
    ));
    let (status, body) = post(
        &app,
        &lookup_path(),
        Some(WRITE_TOKEN),
        &json!({"selected": "zephyr"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("found"), "{body}");
    assert_eq!(body["saved"], json!(true), "{body}");
    let learned: Vec<String> = vibe_talk::glossary_dynamic::load_entries(dir.path())
        .into_iter()
        .map(|row| row.term)
        .collect();
    assert_eq!(learned, ["zephyr"], "only the mentioned document filed");
    let calls = summarizer.prompt_calls();
    assert!(
        calls[0].1.contains("scope=document_not_mentioned_here"),
        "{}",
        calls[0].1
    );
    assert!(
        calls[1].1.contains("scope=document_mentioned_here"),
        "{}",
        calls[1].1
    );
}

/// `#3456`: Delete says so where the store refuses it. An append
/// refuses outright where the migration pass ahead of it can't
/// normalize the store, so answering `{"deleted": true}` whatever
/// happened turned every Delete on such a store into a silent no-op
/// that claimed it worked, and the page closed the popover on that
/// claim.
#[tokio::test]
async fn a_delete_the_store_refuses_answers_an_error_not_deleted() {
    let backend = backend_with(vec![message(1, "moonbase ran")]);
    let (state, _summarizer, dir) = cached_state(backend, false).await;
    let path = vibe_talk::glossary_dynamic::glossary_path(dir.path());
    vibe_talk::glossary_history::append_definition(
        &path,
        &learned_row("moonbase", "the nightly sweep", Some(WRITE_CHANNEL)),
        None,
        None,
    )
    .expect("a standing meaning");
    let app = vibe_talk::http::router(state);
    let delete = format!("/api/v1/channels/{WRITE_CHANNEL}/glossary/delete");
    let body = json!({"selected": "moonbase", "term": "moonbase"});

    // A store the migration pass can't read: the events file is a
    // directory, which fails the pass the same way an unreadable state
    // directory does, without depending on the test user's permissions.
    let events = vibe_talk::glossary_history::events_path(dir.path());
    let held = std::fs::read(&events).expect("the events");
    std::fs::remove_file(&events).expect("move the events aside");
    std::fs::create_dir(&events).expect("an unreadable events file");
    let (status, answer) = post(&app, &delete, Some(WRITE_TOKEN), &body).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{answer}");
    assert_ne!(answer["deleted"], json!(true), "{answer}");
    assert!(
        answer.to_string().contains("glossary_delete_failed"),
        "{answer}"
    );

    // The same Delete on the restored store works, and the term is gone
    // from the route the page refreshes.
    std::fs::remove_dir(&events).expect("clear the blockage");
    std::fs::write(&events, held).expect("restore the events");
    let (status, answer) = post(&app, &delete, Some(WRITE_TOKEN), &body).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["deleted"], json!(true), "{answer}");
    let (status, terms) = get(
        &app,
        &format!("/api/v1/glossary/terms?channel={WRITE_CHANNEL}"),
        READ_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{terms}");
    assert!(
        !terms["terms"]
            .as_array()
            .expect("terms")
            .iter()
            .any(|term| term["term"] == json!("moonbase")),
        "{terms}"
    );
}
