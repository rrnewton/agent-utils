//! `#233 llm-summarizer` and `#182 thread-display-names`, through the HTTP routes.
//!
//! The Messages API is a LOCAL mock started by each test; nothing here reaches a model provider.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Request, StatusCode, Uri};
use http_body_util::BodyExt as _;
use serde_json::{json, Value};
use tower::ServiceExt as _;
use vibe_talk::chat::{ChatClient, ChatError, ChatIdentity};
use vibe_talk::model::{ChannelId, Message, MessageId, UserId};
use vibe_talk::state::AppState;
use vibe_talk::store::fake::FakeStore;
use vibe_talk::store::{StateStore as _, SummaryKey};
use vibe_talk::summarize::fake::FakeSummarizer;
use vibe_talk::summarize::threads::{
    name_key, sentence_key, FiledName, FiledSentence, ThreadDeps, ThreadNames,
};
use vibe_talk::testing::{self, READ_TOKEN, WRITE_CHANNEL, WRITE_TOKEN};
use vibe_talk::threads::{
    MessageThread, ThreadSummary, TimelinePage, TimelineRequest, TimelineView,
};

// --- a local Messages API -----------------------------------------------------------------------

#[derive(Clone, Default)]
struct ModelMock {
    seen: Arc<Mutex<Vec<(String, HeaderMap, Value)>>>,
}

async fn answer(
    State(mock): State<ModelMock>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> String {
    mock.seen.lock().unwrap().push((
        uri.to_string(),
        headers,
        serde_json::from_slice(&body).unwrap_or(Value::Null),
    ));
    json!({
        "content": [{"type": "text", "text": "The cache key now folds in the feature set, and the reviewer is asked about disk use."}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 300, "output_tokens": 20}
    })
    .to_string()
}

async fn model_mock() -> (ModelMock, String) {
    let mock = ModelMock::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback port");
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new()
        .fallback(answer)
        .with_state(mock.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serves") });
    (mock, base)
}

async fn call(app: &axum::Router, path: &str, token: &str) -> (StatusCode, Value) {
    send(app, "GET", path, token).await
}

async fn send(app: &axum::Router, method: &str, path: &str, token: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn a_configured_llm_section_is_the_summariser_the_summary_route_uses() {
    let (mock, base) = model_mock().await;
    let dir = testing::TempDir::new("llm-route");
    let key = dir.path().join("model-key");
    std::fs::write(&key, "sk-route-test-key\n").unwrap();
    let text = format!(
        "{}\n[summaries.llm]\ndialect = \"anthropic\"\nbase_url = \"{base}\"\napi_key_file = \"{}\"\n",
        testing::config_toml_without_elevenlabs(),
        key.display()
    );
    let config = vibe_talk::config::Config::from_toml_and_env(&text, &Default::default())
        .expect("valid configuration");
    // Built the way `main` builds it, so this is the selection the binary makes.
    let summarizer = vibe_talk::summarize::summarizer_for(
        &config.elevenlabs,
        &config.summaries,
        Arc::new(vibe_talk::elevenlabs::fake::FakeElevenLabs::new()),
    );
    assert_eq!(
        summarizer.backend(),
        vibe_talk::summarize::messages_api::BACKEND
    );
    assert_eq!(
        summarizer.unavailable_reason(),
        None,
        "no ElevenLabs credentials, and that is fine: they are not what summarises"
    );
    let (state, discord, _store) = testing::state_with_backend(&text, summarizer);
    assert!(
        state.summary_version.starts_with("v2-messages-api-"),
        "{}",
        state.summary_version
    );
    let id = discord
        .seed(
            &ChannelId(WRITE_CHANNEL.to_owned()),
            "codex-eng",
            &"The cache key used to be the source path plus the compiler version. ".repeat(10),
        )
        .0;
    vibe_talk::testing::summaries_on(&state).await;
    let app = vibe_talk::http::router(state);

    let (status, body) = call(
        &app,
        &format!("/api/v1/channels/{WRITE_CHANNEL}/messages/{id}/summary"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "generated", "{body}");
    assert!(
        body["summary"]
            .as_str()
            .unwrap_or_default()
            .starts_with("The cache key now folds"),
        "{body}"
    );
    assert!(
        body["backend"].as_str().unwrap().contains("no tools"),
        "{body}"
    );

    let seen = mock.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "one summary, one call");
    let (path, headers, sent) = &seen[0];
    assert_eq!(path, "/v1/messages");
    assert_eq!(headers["x-api-key"], "sk-route-test-key");
    assert!(
        sent.get("tools").is_none() && sent.get("tool_choice").is_none(),
        "{sent}"
    );

    // The second ask is a cache hit: the model is not asked again.
    let (_, again) = call(
        &app,
        &format!("/api/v1/channels/{WRITE_CHANNEL}/messages/{id}/summary"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(again["state"], "cached", "{again}");
    assert_eq!(mock.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_host_overlay_moving_to_vertex_sends_none_of_the_shared_files_key() {
    // The two-host case end to end: the SHARED file says anthropic with a real key file, and this
    // host's overlay moves to a Vertex gateway (here, the local mock) with its own token. Nothing
    // of the shared section may reach the gateway, the Anthropic key above all.
    let (mock, base) = model_mock().await;
    let dir = testing::TempDir::new("llm-overlay-vertex");
    let shared_key = dir.path().join("anthropic-key");
    std::fs::write(&shared_key, "sk-shared-anthropic-key\n").unwrap();
    let token = dir.path().join("vertex-token");
    std::fs::write(&token, "vertex-bearer-token\n").unwrap();
    let shared = dir.path().join("shared.toml");
    std::fs::write(
        &shared,
        format!(
            "{}\n[summaries.llm]\ndialect = \"anthropic\"\napi_key_file = \"{}\"\n",
            testing::config_toml_without_elevenlabs(),
            shared_key.display()
        ),
    )
    .unwrap();
    let overlay = dir.path().join("this-host.toml");
    std::fs::write(
        &overlay,
        format!(
            "[summaries.llm]\ndialect = \"vertex\"\nbase_url = \"{base}\"\nproject = \"my-project\"\n\
             region = \"global\"\nbearer_token_file = \"{}\"\n",
            token.display()
        ),
    )
    .unwrap();
    let config =
        vibe_talk::config::Config::load_layered(Some(&shared), std::slice::from_ref(&overlay))
            .expect("valid layered configuration");
    let llm = config.summaries.llm.clone().expect("the overlay's section");
    assert_eq!(llm.api_key_file, None, "the shared key file was inherited");
    let summarizer = vibe_talk::summarize::summarizer_for(
        &config.elevenlabs,
        &config.summaries,
        Arc::new(vibe_talk::elevenlabs::fake::FakeElevenLabs::new()),
    );
    let target = message("1", &"A long message about the runner pool. ".repeat(20));
    summarizer
        .summarize(&vibe_talk::summarize::SummaryRequest::new(
            &target,
            &[],
            160,
        ))
        .await
        .expect("the gateway answers");

    let seen = mock.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    let (path, headers, _) = &seen[0];
    assert!(
        path.ends_with("/projects/my-project/locations/global/publishers/anthropic/models/claude-haiku-4-5:rawPredict"),
        "{path}"
    );
    assert!(
        headers.get("x-api-key").is_none(),
        "the shared file's Anthropic key went to the vertex gateway: {headers:?}"
    );
    assert_eq!(headers["authorization"], "Bearer vertex-bearer-token");
    for value in headers.values() {
        assert!(
            !value.to_str().unwrap_or_default().contains("sk-shared"),
            "{headers:?}"
        );
    }
}

// --- thread names -------------------------------------------------------------------------------

/// A provider with two threads whose reply counts a test can move. Each starts at two replies:
/// three messages, the fewest a thread is named at (`#484 summary-card-threshold`).
struct Threads {
    replies: Mutex<[u64; 2]>,
    thread_reads: Mutex<Vec<String>>,
    /// When set, every thread's `updated_at`.
    updated: Mutex<Option<String>>,
    /// When set, a thread's root says this rather than its one short line (`#522`).
    roots: Mutex<[Option<String>; 2]>,
}

impl Default for Threads {
    fn default() -> Self {
        Self {
            replies: Mutex::new([2, 2]),
            thread_reads: Mutex::default(),
            updated: Mutex::default(),
            roots: Mutex::default(),
        }
    }
}

const THREADS: [&str; 2] = ["spaces/A/threads/runner", "spaces/A/threads/cache"];

fn message(id: &str, content: &str) -> Message {
    Message {
        system: None,
        edited_timestamp: None,
        thread: None,
        id: MessageId(id.to_owned()),
        channel_id: ChannelId(WRITE_CHANNEL.to_owned()),
        author: "claude-integ".to_owned(),
        author_id: UserId("7".to_owned()),
        author_is_bot: false,
        timestamp: "2026-10-11T08:00:00Z".to_owned(),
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

impl Threads {
    fn summary(&self, n: usize) -> ThreadSummary {
        ThreadSummary {
            class: None,
            system: None,
            hue: None,
            id: THREADS[n].to_owned(),
            root: Some(message(
                &format!("root-{n}"),
                &self.roots.lock().unwrap()[n]
                    .clone()
                    .unwrap_or_else(|| format!("thread {n} starts here")),
            )),
            title: format!("thread {n} starts here"),
            reply_count: Some(self.replies.lock().unwrap()[n]),
            reply_count_exact: true,
            updated_at: self
                .updated
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| format!("2026-10-11T08:0{n}:00Z")),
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

    /// Thread `n`'s root as Main carries it: its own record says it heads the thread.
    fn main_root(&self, n: usize) -> Message {
        let summary = self.summary(n);
        let mut root = summary.root.expect("a root");
        root.thread = Some(MessageThread {
            class: None,
            system: None,
            id: summary.id,
            root_message_id: Some(root.id.clone()),
            is_root: true,
            broadcast: false,
            reply_count: summary.reply_count,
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
        });
        root
    }

    fn grow(&self, n: usize, to: u64) {
        self.replies.lock().unwrap()[n] = to;
    }

    fn root_says(&self, n: usize, text: &str) {
        self.roots.lock().unwrap()[n] = Some(text.to_owned());
    }
}

#[async_trait::async_trait]
impl ChatClient for Threads {
    fn provider_name(&self) -> &str {
        "Google Chat"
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
        _channel: &ChannelId,
        request: &TimelineRequest,
    ) -> Result<TimelinePage, ChatError> {
        match request.view {
            TimelineView::Threads => Ok(TimelinePage {
                threads: vec![self.summary(0), self.summary(1)],
                has_threads: true,
                ..TimelinePage::default()
            }),
            TimelineView::Thread => {
                let id = request.thread_id.clone().unwrap_or_default();
                self.thread_reads.lock().unwrap().push(id.clone());
                let n = THREADS
                    .iter()
                    .position(|t| *t == id)
                    .expect("a known thread");
                let summary = self.summary(n);
                let mut messages = vec![summary.root.clone().unwrap()];
                for reply in 0..summary.reply_count.unwrap_or(0) {
                    messages.push(message(
                        &format!("reply-{n}-{reply}"),
                        &format!("reply {reply}"),
                    ));
                }
                Ok(TimelinePage {
                    messages,
                    thread: Some(summary),
                    has_threads: true,
                    ..TimelinePage::default()
                })
            }
            TimelineView::Main => Ok(TimelinePage {
                messages: vec![self.main_root(0), self.main_root(1)],
                has_threads: true,
                ..TimelinePage::default()
            }),
            _ => Ok(TimelinePage::default()),
        }
    }
    async fn post_message(
        &self,
        _channel: &ChannelId,
        _content: &str,
        _reply: Option<&MessageId>,
    ) -> Result<Message, ChatError> {
        Err(ChatError::Refused("read only".to_owned()))
    }
}

struct Harness {
    app: axum::Router,
    state: AppState,
    threads: Arc<Threads>,
    summarizer: Arc<FakeSummarizer>,
    names: Arc<ThreadNames>,
    store: Arc<FakeStore>,
}

/// Thread names with no per-channel spacing between naming reads.
///
/// These tests are about WHAT a thread is named and where it is kept, on the real clock, and both
/// of their threads are in one channel: at the default budget (remote-ops-audit W5) the second
/// would wait thirty seconds. How often a channel is read is tested in `tests/naming_budget.rs`,
/// on a paused clock.
fn unpaced() -> ThreadNames {
    ThreadNames::with_interval(Duration::ZERO)
}

fn harness() -> Harness {
    let summarizer = Arc::new(FakeSummarizer::naming_threads());
    let (mut state, _discord, store) =
        testing::state_with_backend(&testing::config_toml(), summarizer.clone());
    state.thread_names = Arc::new(unpaced());
    let threads = Arc::new(Threads::default());
    state.replace_chat(threads.clone());
    Harness {
        app: vibe_talk::http::router(state.clone()),
        names: Arc::clone(&state.thread_names),
        state,
        threads,
        summarizer,
        store,
    }
}

fn channel() -> ChannelId {
    ChannelId("2222222222".to_owned())
}

/// The thread list as the provider answers it, before any name is attached.
async fn thread_page(threads: &Threads) -> (TimelineRequest, TimelinePage) {
    let request = TimelineRequest {
        view: TimelineView::Threads,
        thread_id: None,
        before: None,
        after: None,
        limit: 50,
    };
    let page = threads
        .fetch_timeline(&channel(), &request)
        .await
        .expect("a page");
    (request, page)
}

/// Each thread's id and display name, from an annotated page.
fn page_names(page: &TimelinePage) -> Vec<(String, Option<String>)> {
    page.threads
        .iter()
        .map(|thread| (thread.id.clone(), thread.display_name.clone()))
        .collect()
}

const THREAD_LIST: &str = "/api/v1/channels/2222222222/timeline?view=threads";

async fn until_named(names: &ThreadNames, count: usize) {
    for _ in 0..500 {
        if names.named() >= count && names.pending() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "{count} namings never completed: {} done, {} pending",
        names.named(),
        names.pending()
    );
}

fn names_of(body: &Value) -> Vec<(String, Option<String>, Option<String>)> {
    body["threads"]
        .as_array()
        .expect("threads")
        .iter()
        .map(|thread| {
            (
                thread["id"].as_str().unwrap().to_owned(),
                thread["display_name"].as_str().map(str::to_owned),
                thread["summary"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_thread_list_read_by_the_owner_names_its_threads_in_the_background() {
    let h = harness();
    let (status, first) = call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    // Never on the read path: the first answer is not held up by the model.
    for (_, name, _) in names_of(&first) {
        assert_eq!(name, None, "the first read waited for a name: {first}");
    }
    until_named(&h.names, 2).await;

    let (_, second) = call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    let named = names_of(&second);
    let mut slugs: Vec<_> = named
        .iter()
        .map(|(_, name, _)| name.clone().expect("named"))
        .collect();
    slugs.sort();
    assert_eq!(slugs, ["thread-1", "thread-2"]);
    assert!(
        named.iter().all(|(_, _, sentence)| sentence.is_some()),
        "{second}"
    );
    assert_eq!(
        h.summarizer.thread_prompts().len(),
        2,
        "one call per thread"
    );
    // Each prompt is the thread's own text, fenced.
    for prompt in h.summarizer.thread_prompts() {
        assert!(prompt.contains(vibe_talk::untrusted::FENCE), "{prompt}");
        assert!(prompt.contains("starts here"), "{prompt}");
    }

    // ...and both halves are filed: the name under the version no policy change removes, the
    // sentence under the summary policy version.
    let name = h
        .state
        .store
        .cached_summary(&name_key(&channel(), THREADS[0]))
        .await
        .expect("readable")
        .expect("filed");
    let name: FiledName = serde_json::from_str(&name.text).expect("a name row");
    assert!(name.name.starts_with("thread-"), "{name:?}");
    let sentence = h
        .state
        .store
        .cached_summary(&sentence_key(
            &h.state.summary_version,
            &channel(),
            THREADS[0],
        ))
        .await
        .expect("readable")
        .expect("filed");
    let sentence: FiledSentence = serde_json::from_str(&sentence.text).expect("a sentence row");
    assert_eq!(
        sentence.at, 3,
        "named at three messages: the root and two replies"
    );

    // A read with nothing due asks nothing.
    let (_, _) = call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(h.summarizer.thread_prompts().len(), 2, "nothing was due");
}

#[tokio::test]
async fn the_name_is_kept_as_the_thread_grows_and_only_the_sentence_follows_the_schedule() {
    let h = harness();
    call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    until_named(&h.names, 2).await;
    let (_, before) = call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    let (_, name_before, sentence_before) = names_of(&before)
        .into_iter()
        .find(|(id, _, _)| id == THREADS[0])
        .unwrap();

    // Three replies: four messages, which is due (3, 4, 8, then every 10; `#484`).
    h.threads.grow(0, 3);
    call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    until_named(&h.names, 3).await;
    let (_, after) = call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    let (_, name_after, sentence_after) = names_of(&after)
        .into_iter()
        .find(|(id, _, _)| id == THREADS[0])
        .unwrap();
    assert_eq!(
        name_after, name_before,
        "a display name is chosen once and kept"
    );
    assert_ne!(sentence_after, sentence_before, "the sentence is refreshed");

    // Four replies is five messages: not due until eight.
    h.threads.grow(0, 4);
    call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(h.names.named(), 3, "five messages is not on the schedule");
}

#[tokio::test]
async fn a_thread_is_not_named_or_shown_named_before_its_third_message() {
    // `#484 summary-card-threshold`: one question and one response is never queued, never read
    // for naming and never served a name; the third message names it as any thread is named.
    let h = harness();
    h.threads.grow(0, 1);
    h.threads.grow(1, 1);
    let (status, first) = call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        h.names.pending() + h.names.named(),
        0,
        "a small thread was queued"
    );
    assert!(
        h.threads.thread_reads.lock().unwrap().is_empty(),
        "a small thread was read"
    );
    assert!(
        h.summarizer.thread_prompts().is_empty(),
        "the model was asked"
    );
    for (_, name, sentence) in names_of(&first) {
        assert_eq!(
            (name, sentence),
            (None, None),
            "a small thread was served named: {first}"
        );
    }

    h.threads.grow(0, 2);
    call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    until_named(&h.names, 1).await;
    let (_, second) = call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    let named: Vec<_> = names_of(&second)
        .into_iter()
        .filter(|(_, name, _)| name.is_some())
        .map(|(id, _, _)| id)
        .collect();
    assert_eq!(
        named,
        [THREADS[0]],
        "only the grown thread is named: {second}"
    );
}

#[tokio::test]
async fn a_quoted_root_with_a_title_line_is_named_at_its_third_message() {
    // `#1814 vibe-talk-thread-card-title-and-summary-due`: a root that opens with a quote
    // block, then one line meant as its title, with two replies (three messages in all).
    let h = harness();
    h.threads.root_says(
        0,
        "> Not Started: the earlier thread about provenance\n\
         > quoted second line\n\
         PROVENANCE THREAD 2026-11-17 TRY2",
    );
    h.threads.grow(0, 2);
    h.threads.grow(1, 1);
    call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    until_named(&h.names, 1).await;
    let (_, body) = call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    let named: Vec<_> = names_of(&body)
        .into_iter()
        .filter(|(_, name, sentence)| name.is_some() && sentence.is_some())
        .map(|(id, _, _)| id)
        .collect();
    assert_eq!(
        named,
        [THREADS[0]],
        "the quoted root's thread is named at three messages: {body}"
    );
}

/// A root of six short lines: one more than the five a card shows by default (`#522`).
const SIX_LINE_ROOT: &str = "Deploy plan\n1. drain\n2. upgrade\n3. verify\n4. undrain\n5. watch";

async fn put_setting(h: &Harness, key: &str, value: &str) {
    let request = Request::builder()
        .method("PUT")
        .uri("/api/v1/client-settings")
        .header("authorization", format!("Bearer {WRITE_TOKEN}"))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "set": [{ "key": key, "value": value, "updated_ms": 0 }] }).to_string(),
        ))
        .unwrap();
    let response = h.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "the setting was refused");
}

#[tokio::test]
async fn a_root_too_long_for_its_card_is_named_from_its_first_reply() {
    // `#522 thread-card-max-lines`: one question and one response is still left alone (`#484`),
    // unless the question is longer than a card shows; that one is named at two messages, and
    // the page is served its name and sentence.
    let h = harness();
    h.threads.root_says(0, SIX_LINE_ROOT);
    h.threads.grow(0, 1);
    h.threads.grow(1, 1);
    call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    until_named(&h.names, 1).await;
    let (_, body) = call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    let named: Vec<_> = names_of(&body)
        .into_iter()
        .filter(|(_, name, sentence)| name.is_some() && sentence.is_some())
        .map(|(id, _, _)| id)
        .collect();
    assert_eq!(
        named,
        [THREADS[0]],
        "only the long root's thread is named: {body}"
    );
    assert_eq!(
        h.summarizer.thread_prompts().len(),
        1,
        "the short one cost a model call"
    );
    let filed = h
        .store
        .cached_summary(&sentence_key(
            &h.state.summary_version,
            &channel(),
            THREADS[0],
        ))
        .await
        .unwrap()
        .expect("a sentence filed");
    let sentence: FiledSentence = serde_json::from_str(&filed.text).unwrap();
    assert_eq!(sentence.at, 2, "filed at the root and its one reply");
}

const MAIN: &str = "/api/v1/channels/2222222222/timeline?view=main";

/// Each root on a page of Main: its id, and the name and sentence its record carries.
fn root_names_of(body: &Value) -> Vec<(String, Option<String>, Option<String>)> {
    body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|message| {
            (
                message["id"].as_str().unwrap().to_owned(),
                message["thread"]["display_name"]
                    .as_str()
                    .map(str::to_owned),
                message["thread"]["summary"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

#[tokio::test]
async fn main_brings_a_named_threads_name_and_sentence_on_its_root() {
    // `#528 thread-card-markdown-and-cap`: a page draws its cards from the read that brought their
    // roots, and from that read's saved copy on a reload, instead of waiting for a read of the
    // thread list, which it sends after Main's and then at most once a minute.
    let h = harness();
    h.threads.root_says(0, SIX_LINE_ROOT);
    h.threads.grow(0, 1);
    h.threads.grow(1, 1);
    let (status, before) = call(&h.app, MAIN, WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{before}");
    assert!(
        root_names_of(&before)
            .iter()
            .all(|(_, name, sentence)| name.is_none() && sentence.is_none()),
        "a root named a thread nobody has named: {before}"
    );
    // Automatic summarization queues due threads from Main too now, so the
    // long root's naming starts here rather than waiting for the thread list.
    until_named(&h.names, 1).await;
    let (_, list) = call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    assert_eq!(list["threads"].as_array().map(Vec::len), Some(2));
    until_named(&h.names, 1).await;
    let (_, listed) = call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    let (_, after) = call(&h.app, MAIN, WRITE_TOKEN).await;
    let roots = root_names_of(&after);
    let listed = names_of(&listed);
    assert_eq!(roots[0].0, "root-0");
    assert!(
        roots[0].1.is_some() && roots[0].2.is_some(),
        "the long root's record names nothing: {after}"
    );
    assert_eq!(
        (&roots[0].1, &roots[0].2),
        (&listed[0].1, &listed[0].2),
        "the root's record and the thread list disagree"
    );
    // The short root's thread, one reply and unnamed, is left alone (`#484`).
    assert_eq!(roots[1], ("root-1".to_owned(), None, None));
    // `#529 page-build-stale-notice`: and every read says which page script this server serves.
    assert_eq!(
        after["page_build"],
        json!(vibe_talk::http::assets::page_build()),
        "a read does not say the page build"
    );
    // A read token is served what is filed, as the thread list serves it.
    let (_, read) = call(&h.app, MAIN, READ_TOKEN).await;
    assert_eq!(
        root_names_of(&read),
        roots,
        "a read token was served other names"
    );
}

#[tokio::test]
async fn client_config_says_whether_this_server_names_threads() {
    // `#528 thread-card-markdown-and-cap`: the page waits for a long root's summary only where one
    // can come.
    let h = harness();
    let (status, body) = call(&h.app, "/api/v1/client-config", WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["thread_names_supported"], json!(true));
    let (state, _discord) = testing::state();
    let (_, body) = call(
        &vibe_talk::http::router(state),
        "/api/v1/client-config",
        WRITE_TOKEN,
    )
    .await;
    assert!(
        body.get("thread_names_supported").is_none(),
        "a server that cannot name threads says it can: {body}"
    );
}

#[tokio::test]
async fn the_owners_card_lines_decide_which_roots_are_too_long() {
    // `#522 thread-card-max-lines`: K is the owner's synced setting, read by the server.
    let h = harness();
    put_setting(&h, "vibe-talk.voice.thread-card-max-lines", "8").await;
    h.threads.root_says(0, SIX_LINE_ROOT);
    h.threads.grow(0, 1);
    h.threads.grow(1, 1);
    let (_, body) = call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        h.names.pending() + h.names.named(),
        0,
        "six lines fit a card of eight"
    );
    for (id, name, sentence) in names_of(&body) {
        assert_eq!(
            (name, sentence),
            (None, None),
            "{id} was served a name: {body}"
        );
    }
    put_setting(&h, "vibe-talk.voice.thread-card-max-lines", "3").await;
    call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    until_named(&h.names, 1).await;
    assert_eq!(
        h.threads.thread_reads.lock().unwrap().as_slice(),
        [THREADS[0]]
    );
}

#[tokio::test]
async fn a_renamed_thread_on_a_delta_is_judged_by_the_owners_card_lines_too() {
    // `#522 thread-card-max-lines`: a delta that carries only a thread renamed since the page was
    // read is served its name by the same rule as a page: a root that fits the owner's card lines
    // waits for its third message, though its name was filed while it did not fit.
    let h = harness();
    h.threads.root_says(0, SIX_LINE_ROOT);
    h.threads.grow(0, 1);
    h.threads.grow(1, 1);
    let (_, first) = call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    let after = first["next_after"]
        .as_str()
        .expect("a forward cursor")
        .to_owned();
    until_named(&h.names, 1).await;
    put_setting(&h, "vibe-talk.voice.thread-card-max-lines", "8").await;
    let (status, delta) = call(
        &h.app,
        &format!("{THREAD_LIST}&after={}", urlencode(&after)),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{delta}");
    let renamed: Vec<_> = names_of(&delta)
        .into_iter()
        .filter(|(id, _, _)| id == THREADS[0])
        .collect();
    assert_eq!(
        renamed.len(),
        1,
        "the renamed thread is not on the delta: {delta}"
    );
    assert_eq!(
        (renamed[0].1.clone(), renamed[0].2.clone()),
        (None, None),
        "a two-message thread whose root fits a card of eight was served its name: {delta}"
    );
}

#[tokio::test]
async fn a_name_filed_before_the_threshold_is_kept_but_not_shown_until_the_third_message() {
    // `#484 summary-card-threshold`: a name and sentence on file (filed when one-message threads
    // were named, or before a reply was deleted) are kept, and served again from the third
    // message, but a page that knows the thread holds two is served neither half.
    let h = harness();
    let now = jiff::Timestamp::now().as_second();
    for thread in THREADS {
        h.store
            .cache_summary(
                &name_key(&channel(), thread),
                &serde_json::to_string(&FiledName {
                    name: "kept-name".to_owned(),
                    touched: now,
                })
                .unwrap(),
                None,
            )
            .await
            .unwrap();
        h.store
            .cache_summary(
                &sentence_key(&h.state.summary_version, &channel(), thread),
                &serde_json::to_string(&FiledSentence {
                    summary: "It is stuck.".to_owned(),
                    at: 3,
                })
                .unwrap(),
                None,
            )
            .await
            .unwrap();
    }
    h.threads.grow(0, 1);
    h.threads.grow(1, 1);
    let (_, small) = call(&h.app, THREAD_LIST, READ_TOKEN).await;
    for (id, name, sentence) in names_of(&small) {
        assert_eq!(
            (name, sentence),
            (None, None),
            "{id} was served its filed name under the threshold: {small}"
        );
    }

    h.threads.grow(0, 2);
    let (_, grown) = call(&h.app, THREAD_LIST, READ_TOKEN).await;
    let shown: Vec<_> = names_of(&grown)
        .into_iter()
        .filter(|(_, name, _)| name.is_some())
        .map(|(id, name, sentence)| (id, name.unwrap(), sentence))
        .collect();
    assert_eq!(
        shown,
        [(
            THREADS[0].to_owned(),
            "kept-name".to_owned(),
            Some("It is stuck.".to_owned())
        )],
        "the kept name did not show again at three messages: {grown}"
    );
}

#[tokio::test]
async fn a_read_token_is_shown_names_but_never_spends_the_model() {
    let h = harness();
    let (status, body) = call(&h.app, THREAD_LIST, READ_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(h.names.pending() + h.names.named(), 0);
    assert!(h.threads.thread_reads.lock().unwrap().is_empty());
    assert!(h.summarizer.thread_prompts().is_empty());

    // Once the owner's read has named them, a read token is served the names.
    call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    until_named(&h.names, 2).await;
    let (_, body) = call(&h.app, THREAD_LIST, READ_TOKEN).await;
    assert!(
        names_of(&body).iter().all(|(_, name, _)| name.is_some()),
        "{body}"
    );
}

#[tokio::test]
async fn a_forward_delta_carries_a_thread_renamed_since_the_page_was_read() {
    let h = harness();
    let (_, first) = call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    let after = first["next_after"]
        .as_str()
        .expect("a forward cursor")
        .to_owned();
    until_named(&h.names, 2).await;

    // Nothing changed upstream, so without the renamed threads this delta would be empty and a page
    // that refreshes by delta would never learn the names.
    let (status, delta) = call(
        &h.app,
        &format!("{THREAD_LIST}&after={}", urlencode(&after)),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{delta}");
    assert!(delta["delta"].is_object(), "this is a delta: {delta}");
    let named = names_of(&delta);
    assert_eq!(named.len(), 2, "{delta}");
    assert!(named.iter().all(|(_, name, _)| name.is_some()), "{delta}");
}

#[tokio::test]
async fn names_survive_a_restart_through_the_store() {
    let h = harness();
    call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    until_named(&h.names, 2).await;

    // A restart: the same store, nothing in memory.
    let restarted = AppState {
        thread_names: Arc::new(unpaced()),
        ..h.state.clone()
    };
    let names = Arc::clone(&restarted.thread_names);
    let app = vibe_talk::http::router(restarted);
    let (_, body) = call(&app, THREAD_LIST, WRITE_TOKEN).await;
    assert!(
        names_of(&body).iter().all(|(_, name, _)| name.is_some()),
        "the names were not read back: {body}"
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(names.named(), 0, "nothing was renamed after the restart");
    assert_eq!(h.summarizer.thread_prompts().len(), 2);
}

#[tokio::test]
async fn a_name_survives_a_policy_change_and_a_flood_of_newer_summaries() {
    // The display name is chosen ONCE. Filed under the summary policy version, it used to be
    // swept by any policy change and evicted by ordinary summary traffic, and the thread was then
    // given a different name.
    let h = harness();
    call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    until_named(&h.names, 2).await;
    let (_, before) = call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    let names_before: Vec<_> = names_of(&before)
        .into_iter()
        .map(|(id, name, _)| (id, name))
        .collect();
    assert!(names_before.iter().all(|(_, name)| name.is_some()));

    // A restart under a CHANGED policy: the startup sweep runs, as `main` runs it...
    let version: Arc<str> = Arc::from("v1-messages-api-w3-c160-0000000000000001");
    assert_ne!(version, h.state.summary_version);
    h.state
        .store
        .forget_summaries_except(&version)
        .await
        .expect("the sweep");
    // ...and then more ordinary summaries than the cache's whole ceiling.
    let ceiling = vibe_talk::store::Retention::default().max_summaries;
    for n in 0..=u64::from(ceiling) {
        h.state
            .store
            .cache_summary(
                &SummaryKey {
                    channel: channel(),
                    message: MessageId(format!("1{n:018}")),
                    content_hash: n,
                    version: version.to_string(),
                },
                "an ordinary summary",
                None,
            )
            .await
            .expect("cache");
    }
    let restarted = AppState {
        thread_names: Arc::new(unpaced()),
        summary_version: Arc::clone(&version),
        ..h.state.clone()
    };
    let names = Arc::clone(&restarted.thread_names);
    let app = vibe_talk::http::router(restarted);
    let (_, after) = call(&app, THREAD_LIST, WRITE_TOKEN).await;
    let names_after: Vec<_> = names_of(&after)
        .into_iter()
        .map(|(id, name, _)| (id, name))
        .collect();
    assert_eq!(
        names_after, names_before,
        "a policy change and {ceiling} newer summaries renamed a thread"
    );

    // The SENTENCES belonged to the old policy, so they are asked for again; the names stay.
    until_named(&names, 2).await;
    let (_, later) = call(&app, THREAD_LIST, WRITE_TOKEN).await;
    let later = names_of(&later);
    assert!(later.iter().all(|(_, _, sentence)| sentence.is_some()));
    assert_eq!(
        later
            .into_iter()
            .map(|(id, name, _)| (id, name))
            .collect::<Vec<_>>(),
        names_before
    );
}

#[tokio::test]
async fn a_store_that_cannot_be_read_never_gives_a_thread_a_second_name() {
    let h = harness();
    call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    until_named(&h.names, 2).await;
    let deps = ThreadDeps::from_state(&h.state);
    let (request, mut page) = thread_page(&h.threads).await;
    h.names
        .annotate(&deps, &channel(), &request, &mut page, true, None)
        .await;
    let names_before = page_names(&page);

    // A restart, so nothing is in memory, and the store's next read fails.
    // The classification arrives already loaded, as a route hands it over,
    // because `fail_next` fails whatever operation comes first: left to
    // load its own, `annotate` would spend the failure there and return
    // before ever looking a name up, and every assertion below would pass
    // for a reason this test isn't about (`#3470` cold review, T2).
    let names = Arc::new(unpaced());
    let classification =
        vibe_talk::classification::Classification::load(&*h.state.store, &channel())
            .await
            .expect("the channel classes before the failure is armed");
    h.store.fail_next("the disk is busy");
    let (request, mut page) = thread_page(&h.threads).await;
    names
        .annotate(
            &deps,
            &channel(),
            &request,
            &mut page,
            true,
            Some(&classification),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        page_names(&page)[0].1,
        None,
        "the name that could not be read is not invented"
    );
    assert_eq!(
        page_names(&page)[1].1,
        names_before[1].1,
        "the lookup behind the failed one still ran, so the failure landed \
         on a name lookup rather than on the way in"
    );
    assert_eq!(
        names.pending() + names.named(),
        0,
        "a thread whose name could not be READ was queued for a new one"
    );
    assert_eq!(
        h.summarizer.thread_prompts().len(),
        2,
        "the model was asked again"
    );

    // Once the store answers, the name it held is the name shown.
    let (request, mut page) = thread_page(&h.threads).await;
    names
        .annotate(&deps, &channel(), &request, &mut page, true, None)
        .await;
    assert_eq!(page_names(&page), names_before);
}

#[tokio::test]
async fn a_naming_queued_on_stale_knowledge_keeps_the_name_already_filed() {
    // One instance learns, through a read token, that the threads have no name, and remembers it.
    // Another then names them. When the first is finally read by the owner, its memory still says
    // "unnamed" and it queues both — and the naming must re-read the store and keep the names.
    let h = harness();
    let deps = ThreadDeps::from_state(&h.state);
    let stale = Arc::new(unpaced());
    let (request, mut page) = thread_page(&h.threads).await;
    stale
        .annotate(&deps, &channel(), &request, &mut page, false, None)
        .await;
    assert!(page_names(&page).iter().all(|(_, name)| name.is_none()));

    call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    until_named(&h.names, 2).await;
    let (request, mut page) = thread_page(&h.threads).await;
    h.names
        .annotate(&deps, &channel(), &request, &mut page, false, None)
        .await;
    let filed = page_names(&page);

    let (request, mut page) = thread_page(&h.threads).await;
    stale
        .annotate(&deps, &channel(), &request, &mut page, true, None)
        .await;
    until_named(&stale, 2).await;
    let (request, mut page) = thread_page(&h.threads).await;
    stale
        .annotate(&deps, &channel(), &request, &mut page, false, None)
        .await;
    assert_eq!(page_names(&page), filed, "a filed name was replaced");
}

#[tokio::test]
async fn an_active_thread_keeps_its_name_row_fresh_without_asking_the_model() {
    // The age limit counts from a row's last write. A thread that stays active but between
    // sentence refreshes must not age its name out, so a read that sees it active rewrites the
    // row, at most daily, with no model call.
    let h = harness();
    let deps = ThreadDeps::from_state(&h.state);
    let now = jiff::Timestamp::now().as_second();
    let old = now - 2 * 24 * 60 * 60;
    *h.threads.updated.lock().unwrap() = Some(
        jiff::Timestamp::from_second(now - 3_600)
            .unwrap()
            .to_string(),
    );
    for thread in THREADS {
        h.store
            .cache_summary(
                &name_key(&channel(), thread),
                &serde_json::to_string(&FiledName {
                    name: "runner-wedged".to_owned(),
                    touched: old,
                })
                .unwrap(),
                None,
            )
            .await
            .unwrap();
        h.store
            .cache_summary(
                &sentence_key(&h.state.summary_version, &channel(), thread),
                &serde_json::to_string(&FiledSentence {
                    summary: "It is stuck.".to_owned(),
                    at: 3,
                })
                .unwrap(),
                None,
            )
            .await
            .unwrap();
    }
    let (request, mut page) = thread_page(&h.threads).await;
    h.names
        .annotate(&deps, &channel(), &request, &mut page, true, None)
        .await;
    let touched = || async {
        let text = h
            .store
            .cached_summary(&name_key(&channel(), THREADS[0]))
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str::<FiledName>(&text.text).unwrap()
    };
    for _ in 0..100 {
        if touched().await.touched > old {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let row = touched().await;
    assert!(row.touched >= now, "the row was not rewritten: {row:?}");
    assert_eq!(row.name, "runner-wedged", "the name itself is unchanged");
    assert!(
        h.summarizer.thread_prompts().is_empty(),
        "keeping a name fresh asked the model"
    );
    assert_eq!(h.names.pending() + h.names.named(), 0);
}

#[tokio::test]
async fn an_active_thread_keeps_its_sentence_row_alive_with_its_name() {
    // `#208 persistent-cache`. The age limit counts from a row's last use, for the sentence as for
    // the name: the read that rewrites an active thread's old name row keeps its sentence row alive
    // too, with no model call. Against a real SQLite store, so the sentence row can be aged by hand.
    let h = harness();
    let dir = testing::TempDir::new("llm-summaries-sentence-touch");
    let file = dir.path().join("store.sqlite3");
    let store = Arc::new(
        vibe_talk::store::sqlite::SqliteStore::open(&file, Default::default()).expect("open"),
    );
    let deps = ThreadDeps {
        cache: None,
        store: store.clone(),
        ..ThreadDeps::from_state(&h.state)
    };
    let now = jiff::Timestamp::now().as_second();
    let old = now - 2 * 24 * 60 * 60;
    *h.threads.updated.lock().unwrap() = Some(
        jiff::Timestamp::from_second(now - 3_600)
            .unwrap()
            .to_string(),
    );
    for thread in THREADS {
        store
            .cache_summary(
                &name_key(&channel(), thread),
                &serde_json::to_string(&FiledName {
                    name: "runner-wedged".to_owned(),
                    touched: old,
                })
                .unwrap(),
                None,
            )
            .await
            .unwrap();
        store
            .cache_summary(
                &sentence_key(&deps.version, &channel(), thread),
                &serde_json::to_string(&FiledSentence {
                    summary: "It is stuck.".to_owned(),
                    at: 3,
                })
                .unwrap(),
                None,
            )
            .await
            .unwrap();
    }
    rusqlite::Connection::open(&file)
        .expect("open")
        .execute("UPDATE summaries SET made_at_ms = ?1", [old * 1_000])
        .expect("age");
    let sentence_made = || async {
        store
            .cached_summary(&sentence_key(&deps.version, &channel(), THREADS[0]))
            .await
            .unwrap()
            .expect("filed")
            .made_at_ms
    };
    assert_eq!(sentence_made().await, old * 1_000);

    let (request, mut page) = thread_page(&h.threads).await;
    h.names
        .annotate(&deps, &channel(), &request, &mut page, true, None)
        .await;
    for _ in 0..100 {
        if sentence_made().await > old * 1_000 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        sentence_made().await >= (now - 60) * 1_000,
        "the sentence row of an active thread was left to age out"
    );
    assert!(
        h.summarizer.thread_prompts().is_empty(),
        "keeping a sentence alive asked the model"
    );
    assert_eq!(h.names.pending() + h.names.named(), 0);
}

/// Assert that every thread in `body` carries `sentence` cut at the cap in force: no longer than the
/// cap, ending "…", and a prefix of the whole sentence at a word boundary.
fn assert_shown_cut(body: &Value, sentence: &str) {
    let cap = vibe_talk::summarize::hard_cap_chars(160);
    let threads = names_of(body);
    assert_eq!(threads.len(), 2, "{body}");
    for (id, _, shown) in threads {
        let shown = shown.unwrap_or_else(|| panic!("{id} has no sentence: {body}"));
        assert!(
            shown.chars().count() <= cap,
            "{id}'s sentence was handed out at {} characters, past the cap of {cap}",
            shown.chars().count()
        );
        let kept = shown.strip_suffix('…').unwrap_or_else(|| {
            panic!("{id}'s cut sentence does not end with an ellipsis: {shown:?}")
        });
        assert!(
            sentence.starts_with(&format!("{kept} ")),
            "{id}'s sentence was cut mid-word or is not the filed one: {shown:?}"
        );
    }
}

#[tokio::test]
async fn a_thread_sentence_is_filed_whole_and_cut_wherever_it_is_shown() {
    // `#208 persistent-cache`, milestone `summary-keep`. A sentence is filed uncut, up to four times
    // the cap, and cut at the cap in force where it is attached to a page: a forward delta carrying a
    // thread renamed since the page was read, a thread list read afterwards, and the same list after
    // a restart, read from the store. Handed out whole, one line of the thread list could be 2,560
    // characters long.
    let h = harness();
    let sentence =
        "The team is reviewing excessive storage use in the build cache and the docs site. "
            .repeat(12);
    let sentence = sentence.trim_end();
    let cap = vibe_talk::summarize::hard_cap_chars(160);
    assert!(sentence.chars().count() > cap);
    assert!(sentence.chars().count() < vibe_talk::summarize::stored_ceiling_chars(160));
    h.summarizer.name_with(sentence);

    let (_, first) = call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    let after = first["next_after"]
        .as_str()
        .expect("a forward cursor")
        .to_owned();
    until_named(&h.names, 2).await;

    // Filed whole, and not marked as cut.
    for thread in THREADS {
        let filed = h
            .store
            .cached_summary(&sentence_key(&h.state.summary_version, &channel(), thread))
            .await
            .expect("readable")
            .expect("filed");
        assert_eq!(filed.cut_at, None, "{thread}");
        let filed: FiledSentence = serde_json::from_str(&filed.text).expect("a sentence row");
        assert_eq!(
            filed.summary, sentence,
            "{thread}'s sentence was cut before it was filed"
        );
    }

    // The delta first, before any full read refreshes the renamed snapshot: what it carries is what
    // the naming itself attached.
    let (status, delta) = call(
        &h.app,
        &format!("{THREAD_LIST}&after={}", urlencode(&after)),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{delta}");
    assert!(delta["delta"].is_object(), "this is a delta: {delta}");
    assert_shown_cut(&delta, sentence);

    // A full read attaches what this server remembers of the filed record.
    let (status, list) = call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_shown_cut(&list, sentence);

    // After a restart the record is read back from the store, and cut the same way.
    let restarted = AppState {
        thread_names: Arc::new(unpaced()),
        ..h.state.clone()
    };
    let app = vibe_talk::http::router(restarted);
    let (status, list) = call(&app, THREAD_LIST, READ_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_shown_cut(&list, sentence);
    assert_eq!(
        h.summarizer.thread_prompts().len(),
        2,
        "showing a sentence asked the model again"
    );
}

#[tokio::test]
async fn a_thread_sentence_cut_below_the_cap_is_shown_as_it_is_and_asked_again_only_by_a_writer() {
    // `#208 persistent-cache`, milestone `summary-keep`. A sentence filed cut shorter than the cap now
    // in force, as the rows the first start re-keys can be. A read token is shown the shorter text it
    // has and nothing is queued; the owner's read asks for that thread's sentence again, keeps its
    // name, and files the whole answer. The other thread, filed whole, is THE CONTROL: on the
    // schedule it is not due, so it is asked for nothing.
    let h = harness();
    let now = jiff::Timestamp::now().as_second();
    let short = "The only mac runner is stuck and the old cap cut this sentence…";
    for (n, thread) in THREADS.iter().enumerate() {
        h.store
            .cache_summary(
                &name_key(&channel(), thread),
                &serde_json::to_string(&FiledName {
                    name: format!("kept-name-{n}"),
                    touched: now,
                })
                .unwrap(),
                None,
            )
            .await
            .unwrap();
        h.store
            .cache_summary(
                &sentence_key(&h.state.summary_version, &channel(), thread),
                &serde_json::to_string(&FiledSentence {
                    summary: short.to_owned(),
                    at: 3,
                })
                .unwrap(),
                (n == 0).then_some(40),
            )
            .await
            .unwrap();
    }

    let (status, read) = call(&h.app, THREAD_LIST, READ_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{read}");
    for (id, _, shown) in names_of(&read) {
        assert_eq!(shown.as_deref(), Some(short), "{id}: {read}");
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        h.names.pending() + h.names.named(),
        0,
        "a read token queued a sentence"
    );
    assert!(h.summarizer.thread_prompts().is_empty());
    assert!(h.threads.thread_reads.lock().unwrap().is_empty());

    call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    until_named(&h.names, 1).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        h.names.named(),
        1,
        "the sentence filed whole was asked for again"
    );
    assert_eq!(
        *h.threads.thread_reads.lock().unwrap(),
        [THREADS[0]],
        "only the sentence cut below the cap is asked for again"
    );
    let refiled = h
        .store
        .cached_summary(&sentence_key(
            &h.state.summary_version,
            &channel(),
            THREADS[0],
        ))
        .await
        .expect("readable")
        .expect("filed");
    assert_eq!(
        refiled.cut_at, None,
        "the whole answer replaced the cut one"
    );
    let (_, list) = call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    let shown: Vec<_> = names_of(&list)
        .into_iter()
        .map(|(id, name, sentence)| (id, name.expect("named"), sentence.expect("a sentence")))
        .collect();
    assert_eq!(
        shown,
        [
            (
                THREADS[0].to_owned(),
                "kept-name-0".to_owned(),
                "thread summary #1".to_owned()
            ),
            (
                THREADS[1].to_owned(),
                "kept-name-1".to_owned(),
                short.to_owned()
            ),
        ],
        "{list}"
    );
}

#[tokio::test]
async fn a_channel_hidden_and_shown_again_has_its_names_and_no_sentence_from_memory() {
    // `#208 persistent-cache`. Hiding a channel deletes its thread sentences and keeps its names in
    // the store. What this server remembers must follow: shown again in the same process, the
    // channel's threads carry their names and no sentence until the owner's read asks for them
    // again. Remembered, a deleted sentence would be shown from memory and never filed again.
    let h = harness();
    call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    until_named(&h.names, 2).await;
    let (_, before) = call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    let before = names_of(&before);
    assert!(before
        .iter()
        .all(|(_, name, sentence)| name.is_some() && sentence.is_some()));
    let names = |threads: &[(String, Option<String>, Option<String>)]| -> Vec<_> {
        threads
            .iter()
            .map(|(id, name, _)| (id.clone(), name.clone()))
            .collect()
    };

    let channel_path = format!("/api/v1/channels/{}", channel().as_str());
    let (status, body) = send(&h.app, "DELETE", &channel_path, WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for thread in THREADS {
        let version = &h.state.summary_version;
        assert!(h
            .store
            .cached_summary(&sentence_key(version, &channel(), thread))
            .await
            .expect("readable")
            .is_none());
        assert!(h
            .store
            .cached_summary(&name_key(&channel(), thread))
            .await
            .expect("readable")
            .is_some());
    }
    let (status, body) = send(
        &h.app,
        "DELETE",
        &format!("{channel_path}/hidden"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, shown) = call(&h.app, THREAD_LIST, READ_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{shown}");
    let shown = names_of(&shown);
    assert_eq!(names(&shown), names(&before), "a name was lost or changed");
    assert!(
        shown.iter().all(|(_, _, sentence)| sentence.is_none()),
        "a sentence deleted with the channel was shown from memory: {shown:?}"
    );

    call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    until_named(&h.names, 4).await;
    let (_, after) = call(&h.app, THREAD_LIST, WRITE_TOKEN).await;
    let after = names_of(&after);
    assert_eq!(
        names(&after),
        names(&before),
        "the sentences were asked for under new names"
    );
    assert!(after.iter().all(|(_, _, sentence)| sentence.is_some()));
    for thread in THREADS {
        assert!(h
            .store
            .cached_summary(&sentence_key(&h.state.summary_version, &channel(), thread))
            .await
            .expect("readable")
            .is_some());
    }
}

#[tokio::test]
async fn a_summariser_that_cannot_name_threads_leaves_the_list_as_it_was() {
    let (mut state, _discord) = testing::state();
    let threads = Arc::new(Threads::default());
    state.replace_chat(threads.clone());
    let names = Arc::clone(&state.thread_names);
    let app = vibe_talk::http::router(state);
    let (status, body) = call(&app, THREAD_LIST, WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(names.pending() + names.named(), 0);
    assert!(threads.thread_reads.lock().unwrap().is_empty());
    assert!(names_of(&body).iter().all(|(_, name, _)| name.is_none()));
}

fn urlencode(raw: &str) -> String {
    raw.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

#[tokio::test]
async fn diagnostics_judge_the_llm_section_and_not_the_absent_elevenlabs_credentials() {
    let dir = testing::TempDir::new("llm-diagnostics");
    let key = dir.path().join("model-key");
    let text = format!(
        "{}\n[summaries.llm]\napi_key_file = \"{}\"\n",
        testing::config_toml_without_elevenlabs(),
        key.display()
    );
    let config = vibe_talk::config::Config::from_toml_and_env(&text, &Default::default())
        .expect("valid configuration");
    let summarizer = vibe_talk::summarize::summarizer_for(
        &config.elevenlabs,
        &config.summaries,
        Arc::new(vibe_talk::elevenlabs::fake::FakeElevenLabs::new()),
    );
    let (state, _discord, _store) = testing::state_with_backend(&text, summarizer);
    let row = |report: &vibe_talk::diagnostics::DiagnosticsReport| {
        report
            .checks
            .iter()
            .find(|check| check.id == "summaries")
            .cloned()
            .expect("a summaries row")
    };

    // The key file is not there yet: red, unconfigured, and naming the setting.
    let missing = row(&vibe_talk::diagnostics::run(&state).await);
    assert_eq!(
        missing.status,
        vibe_talk::diagnostics::Status::Fail,
        "{missing:#?}"
    );
    assert!(missing.unconfigured, "{missing:#?}");
    assert!(
        missing
            .remedy
            .as_deref()
            .is_some_and(|remedy| remedy.contains("summaries.llm.api_key_file")),
        "{missing:#?}"
    );

    // With it in place: green, saying which dialect and model, though ElevenLabs has no key.
    std::fs::write(&key, "sk-diagnostics-test-key").unwrap();
    let present = row(&vibe_talk::diagnostics::run(&state).await);
    assert_eq!(
        present.status,
        vibe_talk::diagnostics::Status::Pass,
        "{present:#?}"
    );
    let said = format!("{present:?}");
    assert!(
        said.contains("anthropic") && said.contains("claude-haiku-4-5"),
        "{said}"
    );
    assert!(!said.contains("sk-diagnostics-test-key"), "{said}");
}

/// Every `[summaries.llm]` example an operator might copy, from the README's Summaries section and
/// from the shipped example file, uncommented.
fn documented_examples() -> Vec<String> {
    let mut examples = Vec::new();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let readme = std::fs::read_to_string(root.join("README.md")).expect("the README");
    let section = readme
        .split("\n## Summaries\n")
        .nth(1)
        .and_then(|rest| rest.split("\n## ").next())
        .expect("the README has a Summaries section");
    let mut fenced = section.split("```toml\n").skip(1);
    for block in fenced.by_ref() {
        examples.push(block.split("```").next().unwrap_or_default().to_owned());
    }
    let example =
        std::fs::read_to_string(root.join("vibe-talk.example.toml")).expect("the example file");
    let mut current: Option<String> = None;
    for line in example.lines() {
        let uncommented = line.strip_prefix("# ").or_else(|| line.strip_prefix('#'));
        match (&mut current, uncommented) {
            (_, Some(text)) if text.trim() == "[summaries.llm]" => {
                examples.extend(current.take());
                current = Some(format!("{text}\n"));
            }
            (Some(_), Some(text)) if text.trim().is_empty() => {}
            (Some(block), Some(text)) if !text.trim().is_empty() => {
                // A table header ends at its bracket, apart from a comment;
                // prose that merely mentions one isn't TOML.
                let header = (text.starts_with("[[")
                    && text[2..].split("]]").nth(1).is_some_and(|rest| {
                        rest.trim().is_empty() || rest.trim().starts_with('#')
                    }))
                    || (text.starts_with('[')
                        && !text.starts_with("[[")
                        && text.split(']').nth(1).is_some_and(|rest| {
                            rest.trim().is_empty() || rest.trim().starts_with('#')
                        }));
                let key = text.split(" = ").next().unwrap_or_default();
                if header
                    || (text.contains(" = ")
                        && !key.is_empty()
                        && key
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.'))
                {
                    block.push_str(text);
                    block.push('\n');
                }
            }
            (Some(_), _) => examples.extend(current.take()),
            _ => {}
        }
    }
    examples.extend(current);
    examples
}

#[test]
fn every_documented_example_is_one_this_server_would_accept() {
    let examples = documented_examples();
    assert!(
        examples.len() >= 6,
        "the README and the example file document at least six sections; found {}: {examples:#?}",
        examples.len()
    );
    for example in examples {
        let text = format!("{}\n{example}", testing::config_toml_without_elevenlabs());
        let cfg = vibe_talk::config::Config::from_toml_and_env(&text, &Default::default())
            .unwrap_or_else(|error| panic!("{error}\n{example}"));
        assert!(cfg.summaries.llm.is_some(), "{example}");
    }
}
