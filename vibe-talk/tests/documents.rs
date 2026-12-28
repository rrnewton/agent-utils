//! `documents-index-server` (`#628`): the fold index, fetch-on-demand and list
//! APIs, with a fake provider and a fake GitHub (an in-process fetcher).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::Value;
use tower::ServiceExt as _;
use vibe_talk::documents::{
    Entry, FetchError, FetchedRaw, Fetcher, GithubFetcher, Index, Service, TokenSource,
};
use vibe_talk::elevenlabs::fake::FakeElevenLabs;
use vibe_talk::http::router;
use vibe_talk::model::{ChannelId, Message, MessageId, UserId};
use vibe_talk::speech_tickets::SpeechTickets;
use vibe_talk::testing::{self, READ_CHANNEL, READ_TOKEN, WRITE_TOKEN};

use crate::held_port::HeldClosedPort;

const KEY: &str = "github:octo/widgets@main:docs/report.md";
const URL: &str = "https://github.com/octo/widgets/blob/main/docs/report.md";

/// A fake GitHub: contents by key, with a version the test can advance.
#[derive(Default)]
struct FakeGithub {
    contents: Mutex<HashMap<String, String>>,
    versions: Mutex<HashMap<String, String>>,
    fetches: Mutex<usize>,
}

impl FakeGithub {
    fn put(&self, key: &str, content: &str, version: &str) {
        self.contents
            .lock()
            .expect("lock")
            .insert(key.to_owned(), content.to_owned());
        self.versions
            .lock()
            .expect("lock")
            .insert(key.to_owned(), version.to_owned());
    }
}

#[async_trait::async_trait]
impl Fetcher for FakeGithub {
    async fn fetch(&self, entry: &Entry) -> Result<FetchedRaw, FetchError> {
        *self.fetches.lock().expect("lock") += 1;
        let content = self
            .contents
            .lock()
            .expect("lock")
            .get(&entry.key)
            .cloned()
            .ok_or_else(|| FetchError::Failed("not found".to_owned()))?;
        Ok(FetchedRaw {
            content,
            version: self.versions.lock().expect("lock").get(&entry.key).cloned(),
            moved_to: None,
        })
    }

    async fn current_version(&self, entry: &Entry) -> Result<Option<String>, FetchError> {
        Ok(self.versions.lock().expect("lock").get(&entry.key).cloned())
    }
}

fn message(id: &str, at_ms: i64, text: &str) -> Message {
    Message {
        system: None,
        thread: None,
        id: MessageId(id.to_owned()),
        channel_id: ChannelId(READ_CHANNEL.to_owned()),
        author: "agent".to_owned(),
        author_id: UserId("u1".to_owned()),
        author_is_bot: true,
        timestamp: String::new(),
        spoken_time: String::new(),
        edited_timestamp: None,
        reply_to: None,
        content: text.to_owned(),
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
        observed_ms: Some(at_ms),
        sent_refs: Vec::new(),
        sent_vestigial: false,
    }
}

/// A router whose documents service indexes two mentions of one report, plus a
/// second document, fetching from the fake GitHub.
fn harness() -> (axum::Router, Arc<FakeGithub>) {
    let (app, github, _tickets, _elevenlabs) = speech_harness();
    (app, github)
}

/// [`harness`], plus the speech tickets it mints into and the fake vendor it
/// speaks through: what a document speech ticket holds, and what the vendor
/// was actually told to say (`#1039 documents-read-parity`).
fn speech_harness() -> (
    axum::Router,
    Arc<FakeGithub>,
    Arc<SpeechTickets>,
    Arc<FakeElevenLabs>,
) {
    let (mut state, _discord, elevenlabs) = testing::state_parts();
    let github = Arc::new(FakeGithub::default());
    github.put(KEY, "# Real Title\n\nbody\n\n## Part\n", "v1");
    let index = Arc::new(Index::new(Vec::new()));
    // What the cache fold produces as the two messages are cached.
    let first = message("1000000000000000001", 1_000, &format!("[report]({URL})"));
    let second = message("1000000000000000002", 2_000, URL);
    for m in [&first, &second] {
        index.apply_message(
            m.channel_id.as_str(),
            m.id.as_str(),
            m.created_ms().or(m.observed_ms),
            &m.author,
            None,
            &m.content,
        );
    }
    index.apply_message(
        READ_CHANNEL,
        "1000000000000000003",
        Some(3_000),
        "agent",
        None,
        "https://github.com/octo/widgets/blob/main/docs/other.md",
    );
    state.documents = Arc::new(Service::new(index, github.clone(), 100, 1 << 20));
    let tickets = Arc::clone(&state.speech_tickets);
    (router(state), github, tickets, elevenlabs)
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let request = match body {
        Some(json) => builder
            .header("content-type", "application/json")
            .body(Body::from(json.to_string()))
            .expect("request"),
        None => builder.body(Body::empty()).expect("request"),
    };
    let response = app.clone().oneshot(request).await.expect("router responds");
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

/// [`call`] for an answer that is audio, not JSON: what a ticket plays.
async fn call_bytes(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
) -> (StatusCode, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).expect("request"))
        .await
        .expect("router responds");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (status, bytes.to_vec())
}

/// Fetch the report into the cache, as the page's fetch does before a read.
async fn cache_report(app: &axum::Router) {
    let (status, body) = call(
        app,
        "POST",
        "/api/v1/documents/fetch",
        Some(WRITE_TOKEN),
        Some(serde_json::json!({ "wait": true, "key": KEY })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

fn encoded(key: &str) -> String {
    // The key's `/`, `:` and `@` percent-encoded, as the page sends it.
    key.replace('%', "%25")
        .replace(':', "%3A")
        .replace('@', "%40")
        .replace('/', "%2F")
}

#[tokio::test]
async fn list_is_mention_order_dimmed_then_fetched_with_real_title() {
    let (app, _github) = harness();
    let (status, body) = call(&app, "GET", "/api/v1/documents", Some(READ_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let docs = body["documents"].as_array().expect("documents");
    assert_eq!(docs.len(), 2);
    // Mention order: newest mention at the bottom.
    assert!(
        docs[0]["key"].as_str().expect("key").ends_with("other.md"),
        "{body}"
    );
    assert_eq!(docs[1]["key"], KEY);
    assert_eq!(
        docs[1]["fetched"], false,
        "unfetched rows are dimmed: {body}"
    );
    assert_eq!(
        docs[1]["title"], "report",
        "link label names the dimmed row"
    );
    assert_eq!(docs[1]["mention_count"], 2);
    assert!(body["revision"].as_u64().expect("revision") >= 1);

    // Reading the list at read scope must not fetch; fetching needs write scope.
    let (status, _) = call(
        &app,
        "POST",
        "/api/v1/documents/fetch",
        Some(READ_TOKEN),
        Some(serde_json::json!({ "wait": true, "key": KEY })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, body) = call(
        &app,
        "POST",
        "/api/v1/documents/fetch",
        Some(WRITE_TOKEN),
        Some(serde_json::json!({ "wait": true, "key": KEY })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fetched"][0]["title"], "Real Title");

    let (status, body) = call(&app, "GET", "/api/v1/documents", Some(READ_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK);
    let docs = body["documents"].as_array().expect("documents");
    assert_eq!(docs[1]["fetched"], true);
    assert_eq!(docs[1]["title"], "Real Title");

    // The detail is cacheable by version: content rides with its version.
    let uri = format!("/api/v1/documents/{}", encoded(KEY));
    let (status, body) = call(&app, "GET", &uri, Some(READ_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["document"]["version"], "v1");
    assert!(body["content"]
        .as_str()
        .expect("content")
        .contains("Real Title"));
}

#[tokio::test]
async fn issue_and_gist_rows_carry_their_kinds_and_issue_fields() {
    // `#1176 doc-kind-buckets`: an issue link and a gist link fold beside a
    // markdown link, each with its own kind; the issue row names its number
    // before fetching and its status after.
    let (mut state, _discord, _elevenlabs) = testing::state_parts();
    let github = Arc::new(FakeGithub::default());
    let issue_key = "github:octo/widgets@main:.minibeads/issues/agent-utils-1176.md";
    github.put(
        issue_key,
        "---\ntitle: \"Buckets\"\nstatus: open\n---\n\n# Buckets\n\nbody\n",
        "v9",
    );
    github.put(
        "gist:0123456789abcdef0123456789abcdef",
        "# Gist Note\n",
        "v3",
    );
    let index = Arc::new(Index::new(Vec::new()));
    for (id, at, text) in [
        (
            "1000000000000000011",
            1_000_i64,
            "https://github.com/octo/widgets/blob/main/.minibeads/issues/agent-utils-1176.md",
        ),
        (
            "1000000000000000012",
            2_000,
            "https://gist.github.com/octo/0123456789abcdef0123456789abcdef",
        ),
        (
            "1000000000000000013",
            3_000,
            "https://github.com/octo/widgets/blob/main/docs/plain.md",
        ),
    ] {
        index.apply_message(READ_CHANNEL, id, Some(at), "agent", None, text);
    }
    state.documents = Arc::new(Service::new(index, github, 100, 1 << 20));
    let app = router(state);

    let (status, body) = call(&app, "GET", "/api/v1/documents", Some(READ_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let docs = body["documents"].as_array().expect("documents");
    assert_eq!(docs.len(), 3, "{body}");
    let by_kind: std::collections::HashMap<&str, &Value> = docs
        .iter()
        .map(|d| (d["kind"].as_str().expect("kind"), d))
        .collect();
    assert_eq!(by_kind["github_issue"]["issue_number"], 1176);
    assert_eq!(by_kind["github_issue"]["issue_status"], Value::Null);
    assert_eq!(
        by_kind["github_gist"]["key"],
        "gist:0123456789abcdef0123456789abcdef"
    );
    assert_eq!(by_kind["github_markdown"]["issue_number"], Value::Null);

    let (status, body) = call(
        &app,
        "POST",
        "/api/v1/documents/fetch",
        Some(WRITE_TOKEN),
        Some(serde_json::json!({ "wait": true, "key": issue_key })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(&app, "GET", "/api/v1/documents", Some(READ_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK);
    let docs = body["documents"].as_array().expect("documents");
    let issue = docs
        .iter()
        .find(|d| d["kind"] == "github_issue")
        .expect("issue row");
    assert_eq!(issue["issue_status"], "open", "{body}");
    assert_eq!(issue["title"], "Buckets");
}

#[tokio::test]
async fn fetch_recent_and_freshness_and_since_sync() {
    let (app, github) = harness();
    let (status, body) = call(
        &app,
        "POST",
        "/api/v1/documents/fetch-recent",
        Some(WRITE_TOKEN),
        Some(serde_json::json!({ "wait": true, "limit": 20 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Only the fake-backed document fetches; the other has no fake content.
    assert_eq!(body["fetched"].as_array().expect("fetched").len(), 1);

    // Fetching again is idempotent: no second fetch of the same document.
    let before = *github.fetches.lock().expect("lock");
    let (status, _) = call(
        &app,
        "POST",
        "/api/v1/documents/fetch",
        Some(WRITE_TOKEN),
        Some(serde_json::json!({ "wait": true, "key": KEY })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(*github.fetches.lock().expect("lock"), before);

    // A newer version at the source is reported, not swapped in.
    github.put(KEY, "# Real Title v2\n", "v2");
    let uri = format!("/api/v1/documents/{}/freshness", encoded(KEY));
    // Checking spends credentials, so a read token may not ask.
    let (status, _) = call(&app, "GET", &uri, Some(READ_TOKEN), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = call(&app, "GET", &uri, Some(WRITE_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["update_available"], true);
    assert_eq!(body["version"], "v1");
    assert_eq!(body["latest_version"], "v2");

    // The refresh tap replaces the cached copy.
    let (status, body) = call(
        &app,
        "POST",
        "/api/v1/documents/fetch",
        Some(WRITE_TOKEN),
        Some(serde_json::json!({ "wait": true, "key": KEY, "refresh": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fetched"][0]["version"], "v2");

    // since_revision sync: from 0 everything is a change, and from the
    // cursor that answer carried — revision and classification digest
    // together — nothing is.
    let (status, body) = call(
        &app,
        "GET",
        "/api/v1/documents?since_revision=0",
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changed"].as_array().expect("changed").len(), 2);
    let uri = sync_uri(&body);
    let (status, body) = call(&app, "GET", &uri, Some(READ_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["changed"].as_array().expect("changed").is_empty());
    assert!(body["deleted"].as_array().expect("deleted").is_empty());
}

/// A decoupled fill finished (`#3204`, as `message_cache_serve`'s
/// `filled`): the behind claims ended, every shadow evaluation was
/// counted and the writer caught up, and neither a landed page nor a
/// spent refresh schedule is left to answer (or suppress) the next
/// read. A condition wait, with the timeout only a hang backstop.
async fn filled(state: &vibe_talk::state::AppState) {
    const WAIT: std::time::Duration = std::time::Duration::from_secs(20);
    tokio::time::timeout(WAIT, async {
        while state.message_cache.any_refresh_running() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the behind reads finished");
    assert!(
        state.message_cache.shadow_settled(WAIT).await,
        "every evaluation was counted"
    );
    if let Some(cache) = state.message_cache.cache().filter(|cache| cache.is_open()) {
        assert!(cache.quiesce_blocking(WAIT), "the writer caught up");
    }
    state.landed.age(std::time::Duration::from_secs(3600));
    state
        .refresh_schedule
        .age(std::time::Duration::from_secs(3600));
}

#[tokio::test]
async fn cache_fills_fold_the_index() {
    // The real path: a write-token timeline read fills the cache behind its
    // dated answer (`#3204`), and the fill folds its messages into the
    // document index. An edit read again replaces what the message mentioned.
    const T0: i64 = 1_787_054_400_000;
    let (mut state, fake, _store) = testing::state_with_store_from_toml(&testing::config_toml());
    let seeded = fake.seed_at(
        &ChannelId(READ_CHANNEL.to_owned()),
        "agent",
        &format!("[report]({URL})"),
        T0,
    );
    let chat = Arc::new(testing::TimelineChat::new(fake.clone()));
    state.replace_chat(chat);
    let dir = testing::TempDir::new("documents-fold");
    let clock = testing::ManualClock::at(T0 + 3_600_000);
    let state = testing::with_message_cache(state, dir.path(), clock).await;
    let app = router(state.clone());
    let uri = format!("/api/v1/channels/{READ_CHANNEL}/timeline?view=main&limit=50");
    let (status, body) = call(&app, "GET", &uri, Some(WRITE_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    filled(&state).await;
    assert_eq!(
        state.documents.index.len(),
        1,
        "the fill folded the link in: {body}"
    );
    assert_eq!(state.documents.index.list()[0].key, KEY);

    // Edit upstream and read again: the mention is replaced, not added.
    fake.edit(
        &seeded,
        "https://github.com/octo/widgets/blob/main/docs/other.md",
    );
    let (status, body) = call(&app, "GET", &uri, Some(WRITE_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    filled(&state).await;
    let keys: Vec<String> = state
        .documents
        .index
        .list()
        .into_iter()
        .map(|e| e.key)
        .collect();
    assert_eq!(keys.len(), 1, "{keys:?}");
    assert!(
        keys[0].ends_with("other.md"),
        "the edit replaced the mention: {keys:?}"
    );

    // A read-scope caller fills under the refresher grant (`#2846`),
    // so its fills fold the index in like a write caller's.
    assert!(
        state
            .message_cache
            .begin_foreground(
                vibe_talk::auth::Scope::Read,
                &ChannelId(READ_CHANNEL.to_owned())
            )
            .is_some(),
        "a read-scope caller fills under the refresher grant"
    );
}

#[tokio::test]
async fn paste_documents_fetch_through_the_command_source() {
    let index = Arc::new(Index::new(vec!["https://paste.example/".to_owned()]));
    index.apply_message(
        READ_CHANNEL,
        "1000000000000000009",
        Some(9),
        "agent",
        None,
        "<https://paste.example/Ab12|notes>",
    );
    let service = Service::new(
        index,
        Arc::new(vibe_talk::documents::PasteFetcher::new(vec![
            "/bin/echo".to_owned(),
            "--".to_owned(),
            "{}".to_owned(),
        ])),
        10,
        1 << 20,
    );
    let fetched = service.fetch_one("paste:Ab12").await.expect("paste fetch");
    assert!(fetched.content.contains("Ab12"), "{fetched:?}");
    // Removing its last mention removes the document, and its content with it.
    service
        .index
        .remove_message(READ_CHANNEL, "1000000000000000009");
    assert!(service.index.get("paste:Ab12").is_none());
    assert!(
        service.fetch_one("paste:Ab12").await.is_err(),
        "content never outlives its last mention"
    );
    service.index.remove_channel(READ_CHANNEL);
    assert!(service.index.is_empty());
}

#[tokio::test]
async fn bounded_cache_evicts_oldest() {
    let github = Arc::new(FakeGithub::default());
    let index = Arc::new(Index::new(Vec::new()));
    for n in 0..3i64 {
        let key = format!("github:octo/widgets@main:docs/d{n}.md");
        github.put(&key, &format!("# Doc {n}\n"), "v1");
        index.apply_message(
            READ_CHANNEL,
            &format!("100000000000000000{n}"),
            Some(n + 1),
            "agent",
            None,
            &format!("https://github.com/octo/widgets/blob/main/docs/d{n}.md"),
        );
    }
    let service = Service::new(index, github, 2, 1 << 20);
    for n in 0..3 {
        service
            .fetch_one(&format!("github:octo/widgets@main:docs/d{n}.md"))
            .await
            .expect("fetch");
    }
    let (count, _bytes) = service.cache_stats();
    assert_eq!(count, 2, "the bounded cache holds at most its ceiling");
    assert!(
        service
            .cached("github:octo/widgets@main:docs/d0.md")
            .is_none(),
        "the oldest fetched document was evicted"
    );
}

/// `#1081 documents-relative-links`: a canonical key no message mentioned is
/// admitted by the write-scope fetch (registered mention-less, then fetched);
/// the read path stays read-only, and what does not canonicalise under this
/// deployment's kinds is refused without ever being indexed.
#[tokio::test]
async fn fetch_admits_an_unmentioned_document_by_key() {
    const LINKED: &str = "github:octo/widgets@main:docs/never-mentioned.md";
    let (app, github) = harness();
    github.put(
        LINKED,
        "# Never Mentioned\n\nlinked only from a document\n",
        "v1",
    );
    let uri = format!("/api/v1/documents/{}", encoded(LINKED));

    // GET stays read-only: an unindexed key is unknown until admitted.
    let (status, body) = call(&app, "GET", &uri, Some(READ_TOKEN), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"], "unknown_document", "{body}");

    // A read token still may not fetch — admission included.
    let (status, _) = call(
        &app,
        "POST",
        "/api/v1/documents/fetch",
        Some(READ_TOKEN),
        Some(serde_json::json!({ "wait": true, "key": LINKED })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(&app, "GET", &uri, Some(READ_TOKEN), None).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a read-token fetch admitted it"
    );

    // The write-scope fetch registers and fetches it, exactly once.
    let before = *github.fetches.lock().expect("lock");
    let (status, body) = call(
        &app,
        "POST",
        "/api/v1/documents/fetch",
        Some(WRITE_TOKEN),
        Some(serde_json::json!({ "wait": true, "key": LINKED })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fetched"][0]["title"], "Never Mentioned");
    assert_eq!(*github.fetches.lock().expect("lock"), before + 1);
    let (status, _) = call(
        &app,
        "POST",
        "/api/v1/documents/fetch",
        Some(WRITE_TOKEN),
        Some(serde_json::json!({ "wait": true, "key": LINKED })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        *github.fetches.lock().expect("lock"),
        before + 1,
        "the second fetch was not served from the cache"
    );

    // It reads back mention-less, and lists without disturbing mention order.
    let (status, body) = call(&app, "GET", &uri, Some(READ_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["content"]
        .as_str()
        .expect("content")
        .contains("Never Mentioned"));
    assert_eq!(body["document"]["mention_count"], 0);
    assert!(body["document"]["mentions"]
        .as_array()
        .expect("mentions")
        .is_empty());
    assert_eq!(body["document"]["fetched"], true);

    let (status, body) = call(&app, "GET", "/api/v1/documents", Some(READ_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 3, "{body}");
    let docs = body["documents"].as_array().expect("documents");
    let mentioned: Vec<&str> = docs
        .iter()
        .filter(|d| d["mention_count"].as_u64().expect("count") > 0)
        .map(|d| d["key"].as_str().expect("key"))
        .collect();
    assert_eq!(mentioned.len(), 2, "{body}");
    assert!(
        mentioned[0].ends_with("other.md"),
        "mention order moved: {body}"
    );
    assert_eq!(mentioned[1], KEY, "mention order moved: {body}");

    // Keys that do not canonicalise are refused and never indexed: malformed,
    // an address rather than a key, and a paste with no paste source
    // configured in this harness (an unconfigured kind).
    for bad in [
        "not a key",
        "github:octo/widgets@main:",
        "github:octo/widgets@main:../escape.md",
        "https://github.com/octo/widgets/blob/main/docs/a.md",
        "https://example.com/anything",
        "paste:Ab12",
        "google_doc:DocId123",
    ] {
        let (status, body) = call(
            &app,
            "POST",
            "/api/v1/documents/fetch",
            Some(WRITE_TOKEN),
            Some(serde_json::json!({ "wait": true, "key": bad })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "admitted {bad}: {body}");
    }
    let (status, body) = call(&app, "GET", "/api/v1/documents", Some(READ_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 3, "a refused key was indexed: {body}");
}

/// The same admission for a paste, under its configured prefix.
#[tokio::test]
async fn fetch_admits_an_unmentioned_paste_under_its_prefix() {
    let (mut state, _discord) = testing::state();
    let index = Arc::new(Index::new(vec!["https://paste.example/".to_owned()]));
    state.documents = Arc::new(Service::new(
        index,
        Arc::new(vibe_talk::documents::PasteFetcher::new(vec![
            "/bin/echo".to_owned(),
            "--".to_owned(),
            "{}".to_owned(),
        ])),
        10,
        1 << 20,
    ));
    let app = router(state);
    let (status, body) = call(
        &app,
        "POST",
        "/api/v1/documents/fetch",
        Some(WRITE_TOKEN),
        Some(serde_json::json!({ "wait": true, "key": "paste:Ab12" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(
        &app,
        "GET",
        &format!("/api/v1/documents/{}", encoded("paste:Ab12")),
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["content"].as_str().expect("content").contains("Ab12"));
    assert_eq!(body["document"]["mention_count"], 0);
    // A malformed paste key is refused, not indexed.
    let (status, _) = call(
        &app,
        "POST",
        "/api/v1/documents/fetch",
        Some(WRITE_TOKEN),
        Some(serde_json::json!({ "wait": true, "key": "paste:bad/id" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = call(&app, "GET", "/api/v1/documents", Some(READ_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 1, "{body}");
}

// --- moved-document fallback, against a fake GitHub over HTTP ----------------

/// A one-thread HTTP GitHub: raw paths and one tree answer, both canned.
struct FakeHttpGithub {
    port: u16,
    tree_hits: Arc<std::sync::atomic::AtomicUsize>,
}

fn fake_http_github(tree_paths: Vec<&str>) -> FakeHttpGithub {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let tree_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits = tree_hits.clone();
    let tree = serde_json::json!({
        "tree": tree_paths.iter().map(|p| serde_json::json!({"path": p, "type": "blob"})).collect::<Vec<_>>()
    })
    .to_string();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            use std::io::{Read as _, Write as _};
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]).into_owned();
            let path = request
                .split_whitespace()
                .nth(1)
                .unwrap_or("")
                .split('?')
                .next()
                .unwrap_or("")
                .to_owned();
            let (status, body) = if path.contains("/git/trees/") {
                hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                (200, tree.clone())
            } else if path.ends_with("/reports/old.md") {
                (200, "# Moved report\n\nbody\n".to_owned())
            } else {
                (404, "not found".to_owned())
            };
            let reason = if status == 200 { "OK" } else { "Not Found" };
            let _ = stream.write_all(
                format!("HTTP/1.1 {status} {reason}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len())
                    .as_bytes(),
            );
        }
    });
    FakeHttpGithub { port, tree_hits }
}

fn http_fetcher(fake: &FakeHttpGithub) -> GithubFetcher {
    let base = format!("http://127.0.0.1:{}", fake.port);
    GithubFetcher::new(TokenSource::None, Some(base.clone()), None).with_api_base(base)
}

fn old_entry(r#ref: &str) -> Entry {
    let text = format!("https://github.com/octo/widgets/blob/{ref}/docs/old.md");
    let index = Index::new(Vec::new());
    index.apply_message("c", "m1", Some(1_000), "agent", None, &text);
    index
        .get(&format!("github:octo/widgets@{ref}:docs/old.md"))
        .expect("entry")
}

#[tokio::test]
async fn a_moved_document_fetches_from_its_new_home() {
    let fake = fake_http_github(vec!["docs/other.md", "reports/old.md"]);
    let fetched = http_fetcher(&fake)
        .fetch(&old_entry("main"))
        .await
        .expect("moved fetch");
    assert!(fetched.content.contains("Moved report"));
    assert_eq!(fetched.moved_to.as_deref(), Some("reports/old.md"));
}

#[tokio::test]
async fn a_missing_or_ambiguous_document_says_not_found() {
    for paths in [vec!["docs/other.md"], vec!["a/old.md", "b/old.md"]] {
        let fake = fake_http_github(paths);
        let error = http_fetcher(&fake)
            .fetch(&old_entry("main"))
            .await
            .expect_err("must not fetch");
        let FetchError::Failed(detail) = error else {
            panic!("wrong failure: {error}");
        };
        assert_eq!(detail, "not found at docs/old.md (moved or deleted)");
    }
}

/// A stub GitHub that is a private repository (`#1980
/// vibe-talk-docs-private-github-load`): every path answers 404 without
/// the configured credential, as GitHub does for a repository it will not
/// show an unauthenticated caller, and serves the file and its tree with it.
fn fake_private_github() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            use std::io::{Read as _, Write as _};
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]).into_owned();
            let path = request
                .split_whitespace()
                .nth(1)
                .unwrap_or("")
                .split('?')
                .next()
                .unwrap_or("")
                .to_owned();
            let authed = request
                .lines()
                .any(|line| line.eq_ignore_ascii_case("authorization: Bearer test-token-1980"));
            let (status, body) = if !authed {
                (404, "not found".to_owned())
            } else if path.contains("/git/trees/") {
                (
                    200,
                    serde_json::json!({"tree": [{"path": "docs/private.md", "type": "blob"}]})
                        .to_string(),
                )
            } else if path.ends_with("/docs/private.md") {
                (200, "# Private report\n\nsecret body\n".to_owned())
            } else if path.ends_with("/docs/limited.md") {
                (429, "slow down".to_owned())
            } else {
                (404, "not found".to_owned())
            };
            let reason = match status {
                200 => "OK",
                429 => "Too Many Requests",
                _ => "Not Found",
            };
            let extra = if status == 429 {
                "retry-after: 30\r\n"
            } else {
                ""
            };
            let _ = stream.write_all(
                format!("HTTP/1.1 {status} {reason}\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n{body}", body.len())
                    .as_bytes(),
            );
        }
    });
    base
}

fn private_entry() -> Entry {
    let index = Index::new(Vec::new());
    index.apply_message(
        "c",
        "m-private",
        Some(1_000),
        "agent",
        None,
        "https://github.com/octo/widgets/blob/main/docs/private.md",
    );
    index
        .get("github:octo/widgets@main:docs/private.md")
        .expect("private entry")
}

#[tokio::test]
async fn a_private_document_fetches_only_with_the_configured_credential() {
    let base = fake_private_github();
    // No credential: GitHub's 404 is no access, never "moved or deleted".
    let anonymous =
        GithubFetcher::new(TokenSource::None, Some(base.clone()), None).with_api_base(base.clone());
    let error = anonymous
        .fetch(&private_entry())
        .await
        .expect_err("an unauthenticated private fetch must fail");
    let FetchError::Failed(detail) = error else {
        panic!("wrong failure: {error}");
    };
    assert!(detail.contains("no access"), "{detail}");
    assert!(detail.contains("no GitHub credential"), "{detail}");
    assert!(!detail.contains("moved or deleted"), "{detail}");

    // The credential vibe-talk is already allowed to use (`[documents]`
    // token file/command, sent as a bearer by `send_get`) opens it.
    let credentialed = GithubFetcher::new(
        TokenSource::Static("test-token-1980".to_owned()),
        Some(base.clone()),
        None,
    )
    .with_api_base(base);
    let fetched = credentialed
        .fetch(&private_entry())
        .await
        .expect("credentialed private fetch");
    assert!(fetched.content.contains("Private report"), "{fetched:?}");
}

#[tokio::test]
async fn a_private_document_loads_through_the_real_router() {
    // The owner's exact request through the router (fetch, then read), with
    // only the GitHub upstream stubbed: a private file loads end to end.
    let base = fake_private_github();
    let (mut state, _discord, _elevenlabs) = testing::state_parts();
    let index = Arc::new(Index::new(Vec::new()));
    index.apply_message(
        READ_CHANNEL,
        "1000000000000000099",
        Some(9_000),
        "agent",
        None,
        "https://github.com/octo/widgets/blob/main/docs/private.md",
    );
    let fetcher = GithubFetcher::new(
        TokenSource::Static("test-token-1980".to_owned()),
        Some(base.clone()),
        None,
    )
    .with_api_base(base);
    state.documents = Arc::new(Service::new(index, Arc::new(fetcher), 100, 1 << 20));
    let app = router(state);
    let (status, body) = call(
        &app,
        "POST",
        "/api/v1/documents/fetch",
        Some(WRITE_TOKEN),
        Some(
            serde_json::json!({ "wait": true, "key": "github:octo/widgets@main:docs/private.md" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let uri = format!(
        "/api/v1/documents/{}",
        encoded("github:octo/widgets@main:docs/private.md")
    );
    let (status, body) = call(&app, "GET", &uri, Some(READ_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["content"]
            .as_str()
            .expect("content")
            .contains("Private report"),
        "{body}"
    );
    assert_eq!(
        body["document"]["url"],
        "https://github.com/octo/widgets/blob/main/docs/private.md"
    );
}

#[tokio::test]
async fn a_missing_token_helper_is_named_at_the_vibe_talk_layer_through_the_router() {
    // `#1997 vibe-talk-github-login-error-text`: the configured helper does
    // not exist; the fetch route's answer must carry the layer-named cause
    // unchanged, so the reader and the document row can show it verbatim.
    let base = fake_private_github();
    let (mut state, _discord, _elevenlabs) = testing::state_parts();
    let index = Arc::new(Index::new(Vec::new()));
    index.apply_message(
        READ_CHANNEL,
        "1000000000000000101",
        Some(9_100),
        "agent",
        None,
        "https://github.com/octo/widgets/blob/main/docs/private.md",
    );
    let fetcher = GithubFetcher::new(
        TokenSource::command_with_fallbacks(
            vec![
                "/definitely-missing-github-helper/gh".to_owned(),
                "auth".to_owned(),
                "token".to_owned(),
            ],
            vibe_talk::documents::HelperFallbacks::disabled(),
        ),
        Some(base.clone()),
        None,
    )
    .with_api_base(base);
    state.documents = Arc::new(Service::new(index, Arc::new(fetcher), 100, 1 << 20));
    let app = router(state);
    let (status, body) = call(
        &app,
        "POST",
        "/api/v1/documents/fetch",
        Some(WRITE_TOKEN),
        Some(
            serde_json::json!({ "wait": true, "key": "github:octo/widgets@main:docs/private.md" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(
        body["detail"],
        "vibe-talk could not get your GitHub login: the helper /definitely-missing-github-helper/gh is missing",
        "{body}"
    );
}

#[tokio::test]
async fn healthz_reports_the_github_helper_standing_and_its_fallback() {
    // `#1998 vibe-talk-github-helper-health-fallback`: after a startup-style
    // check with a fake fallback script in a temp dir, /healthz names the
    // standing and surfaces "using fallback <path>" — never the token.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let dir =
            std::env::temp_dir().join(format!("documents-healthz-helper-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).expect("temp dir");
        let good = dir.join("gh-good");
        std::fs::write(&good, "#!/bin/sh\necho fake-token-1998\n").expect("fake helper");
        std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake helper");
        let (mut state, _discord, _elevenlabs) = testing::state_parts();
        let index = Arc::new(Index::new(Vec::new()));
        let fetcher = GithubFetcher::new(
            TokenSource::command_with_fallbacks(
                vec![
                    dir.join("gh-gone").to_string_lossy().into_owned(),
                    "auth".to_owned(),
                    "token".to_owned(),
                ],
                vibe_talk::documents::HelperFallbacks {
                    candidates: vec![good.clone()],
                    denylist: Vec::new(),
                },
            ),
            None,
            None,
        );
        state.documents = Arc::new(Service::new(index, Arc::new(fetcher), 100, 1 << 20));
        let report = state.documents.check_github_helper().await;
        assert_eq!(report.status.as_str(), "ok", "{report:?}");
        let app = router(state);
        let (status, body) = call(&app, "GET", "/healthz", None, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["github_helper"]["status"], "ok", "{body}");
        assert_eq!(
            body["github_helper"]["fallback"],
            format!("using fallback {}", good.display()),
            "{body}"
        );
        assert!(
            !body.to_string().contains("fake-token-1998"),
            "healthz kept a token: {body}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[tokio::test]
async fn a_rate_limited_github_answer_is_named_as_a_rate_limit() {
    let base = fake_private_github();
    let index = Index::new(Vec::new());
    index.apply_message(
        "c",
        "m-limited",
        Some(1_000),
        "agent",
        None,
        "https://github.com/octo/widgets/blob/main/docs/limited.md",
    );
    let entry = index
        .get("github:octo/widgets@main:docs/limited.md")
        .expect("limited entry");
    let fetcher = GithubFetcher::new(
        TokenSource::Static("test-token-1980".to_owned()),
        Some(base.clone()),
        None,
    )
    .with_api_base(base);
    let error = fetcher.fetch(&entry).await.expect_err("rate limited");
    let FetchError::Failed(detail) = error else {
        panic!("wrong failure: {error}");
    };
    assert!(detail.contains("rate limit"), "{detail}");
}

#[tokio::test]
async fn a_commit_ref_never_looks_in_the_tree() {
    let fake = fake_http_github(vec!["reports/old.md"]);
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let error = http_fetcher(&fake)
        .fetch(&old_entry(sha))
        .await
        .expect_err("must not fetch");
    assert!(matches!(error, FetchError::Failed(_)));
    assert_eq!(
        fake.tree_hits.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "a commit ref looked in the tree"
    );
}

/// A raw host that accepts every connection and reads the request, then never
/// answers (`#2241 vibe-talk-document-load-502-readable`): the upstream that
/// used to hold a document fetch open until a front end answered its own 502.
/// Each held connection stays open for the life of the test process.
fn stalled_raw_host() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            use std::io::Read as _;
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            held.push(stream);
        }
    });
    base
}

/// A router whose one document is `docs/stalled.md`, fetched through the real
/// `GithubFetcher` from `raw_base`, under `deadline`.
fn stalled_router(raw_base: String, deadline: std::time::Duration) -> axum::Router {
    let (mut state, _discord, _elevenlabs) = testing::state_parts();
    let index = Arc::new(Index::new(Vec::new()));
    index.apply_message(
        READ_CHANNEL,
        "1000000000000000123",
        Some(9_000),
        "agent",
        None,
        "https://github.com/octo/widgets/blob/main/docs/stalled.md",
    );
    let fetcher =
        GithubFetcher::new(TokenSource::None, Some(raw_base.clone()), None).with_api_base(raw_base);
    state.documents = Arc::new(
        Service::new(index, Arc::new(fetcher), 100, 1 << 20).with_fetch_deadline(deadline),
    );
    router(state)
}

/// `#2241`: a document whose upstream never answers gets this server's own
/// JSON answer, `504 document_fetch_timeout` naming the upstream, through the
/// real router with only the raw host stubbed — never a request held open for
/// a front end to time out. The deadline is injected, and the stub never
/// answers, so the outcome cannot depend on how loaded the host is; no timing
/// is asserted.
#[tokio::test]
async fn a_stalled_upstream_answers_json_504_through_the_real_router() {
    let base = stalled_raw_host();
    let host = base.trim_start_matches("http://").to_owned();
    let app = stalled_router(base, std::time::Duration::from_millis(200));
    let key = "github:octo/widgets@main:docs/stalled.md";
    let (status, body) = call(
        &app,
        "POST",
        "/api/v1/documents/fetch",
        Some(WRITE_TOKEN),
        Some(serde_json::json!({ "wait": true, "key": key })),
    )
    .await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{body}");
    assert_eq!(body["error"], "document_fetch_timeout", "{body}");
    let detail = body["detail"].as_str().expect("detail");
    assert!(
        detail.contains(&format!("GitHub ({host})")),
        "the detail does not name the upstream: {detail}"
    );
    assert!(detail.contains("did not answer within 200 ms"), "{detail}");
    // The page's next read: the row is still there, unfetched, and names its
    // own address for the reader's way out.
    let (status, body) = call(
        &app,
        "GET",
        &format!("/api/v1/documents/{}", encoded(key)),
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["content"].is_null(), "{body}");
    assert_eq!(
        body["document"]["url"],
        "https://github.com/octo/widgets/blob/main/docs/stalled.md"
    );
}

/// `#2634 vibe-talk-docs-github-fetch-502`: the shipped deadline must sit
/// inside the window a front proxy or tunnel allows (at most 20 s), or the
/// front end answers its own 502 before vibe-talk's own error can arrive.
#[test]
fn the_default_fetch_deadline_is_inside_the_front_end_window() {
    assert!(
        vibe_talk::documents::FETCH_DEADLINE <= std::time::Duration::from_secs(20),
        "FETCH_DEADLINE {:?} is outside the front-end window",
        vibe_talk::documents::FETCH_DEADLINE
    );
}

/// `#2634`: a direct fetch that cannot connect, with no proxy configured
/// anywhere, says so — that is the deployment whose only egress is a forward
/// proxy it never told vibe-talk about.
#[tokio::test]
async fn a_refused_direct_fetch_says_no_proxy_is_configured() {
    let closed = HeldClosedPort::new();
    let base = format!("http://{}", closed.address());
    let fetcher =
        GithubFetcher::new(TokenSource::None, Some(base.clone()), None).with_api_base(base);
    let error = fetcher
        .fetch(&old_entry("main"))
        .await
        .expect_err("a refused connect must fail");
    let FetchError::Failed(detail) = error else {
        panic!("wrong failure: {error}");
    };
    assert!(
        detail.contains("No proxy is configured"),
        "the cause does not name the missing proxy: {detail}"
    );
}

/// `#2634`: with a proxy configured, a fetch that cannot get through it says
/// GitHub is unreachable through that proxy — a different cause, and a
/// different fix, from having no proxy at all.
#[tokio::test]
async fn a_refused_proxy_says_github_is_unreachable_through_it() {
    // Both held at once, so they're two ports and neither can be taken meanwhile.
    let origin = HeldClosedPort::new();
    let dead_proxy = HeldClosedPort::new();
    let base = format!("http://{}", origin.address());
    let proxy = format!("http://{}", dead_proxy.address());
    let fetcher =
        GithubFetcher::new(TokenSource::None, Some(base.clone()), Some(proxy)).with_api_base(base);
    let error = fetcher
        .fetch(&old_entry("main"))
        .await
        .expect_err("a refused proxy must fail");
    let FetchError::Failed(detail) = error else {
        panic!("wrong failure: {error}");
    };
    assert!(
        detail.contains("through the configured proxy"),
        "the cause does not name the proxy route: {detail}"
    );
}

/// A fetcher that panics, standing in for any handler bug on the fetch path.
struct PanickingFetcher;

#[async_trait::async_trait]
impl Fetcher for PanickingFetcher {
    async fn fetch(&self, _entry: &Entry) -> Result<FetchedRaw, FetchError> {
        panic!("fetcher bug: internal detail 2241");
    }

    async fn current_version(&self, _entry: &Entry) -> Result<Option<String>, FetchError> {
        Ok(None)
    }
}

/// Everything a test subscriber writes, shared with the test.
#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log lock").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuffer {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// `#2241`: a handler that panics answers JSON 500 `internal_error` with a
/// fixed sentence (never the panic's words), through the real router, and
/// leaves exactly ONE ERROR line in the log naming the route, the cause code
/// and the panic's message, so a caught panic is never silent.
#[tokio::test]
async fn a_panicking_handler_answers_json_500_and_logs_one_error_line() {
    let logs = LogBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let (mut state, _discord, _elevenlabs) = testing::state_parts();
    let index = Arc::new(Index::new(Vec::new()));
    index.apply_message(
        READ_CHANNEL,
        "1000000000000000124",
        Some(9_000),
        "agent",
        None,
        "https://github.com/octo/widgets/blob/main/docs/panics.md",
    );
    state.documents = Arc::new(Service::new(
        index,
        Arc::new(PanickingFetcher),
        100,
        1 << 20,
    ));
    let app = router(state);
    let (status, body) = call(
        &app,
        "POST",
        "/api/v1/documents/fetch",
        Some(WRITE_TOKEN),
        Some(serde_json::json!({ "wait": true, "key": "github:octo/widgets@main:docs/panics.md" })),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(body["error"], "internal_error", "{body}");
    assert_eq!(
        body["detail"],
        vibe_talk::http::panic_layer::PANIC_DETAIL,
        "{body}"
    );
    assert!(
        !body.to_string().contains("internal detail 2241"),
        "the panic's words reached the caller: {body}"
    );
    let text = String::from_utf8(logs.0.lock().expect("log lock").clone()).expect("utf-8 log");
    let errors: Vec<&str> = text
        .lines()
        .filter(|line| line.contains(" ERROR "))
        .collect();
    assert_eq!(errors.len(), 1, "want exactly one ERROR line:\n{text}");
    let line = errors[0];
    for part in [
        "/api/v1/documents/fetch",
        "internal_error",
        "fetcher bug: internal detail 2241",
    ] {
        assert!(line.contains(part), "the ERROR line lacks {part:?}: {line}");
    }
}
/// `#1039 documents-read-parity`: a cached document prepares like a channel
/// message — one ticket naming the server's cached words, its blocks listed,
/// each block playable through the same ticket URL. Text a caller puts in
/// the request is never what is spoken.
#[tokio::test]
async fn document_speech_prepare_mints_a_ticket_from_cached_content() {
    let (app, github, _tickets, elevenlabs) = speech_harness();
    github.put(
        KEY,
        "First paragraph of the report says hello to the reader.\n\n\
         Second paragraph of the report says goodbye to the reader.\n",
        "v1",
    );
    cache_report(&app).await;

    // The percent-encoded key, as the page sends it, at read scope. The
    // decoy text rides along to prove it is not what gets spoken.
    let uri = format!("/api/v1/documents/{}/speech/prepare", encoded(KEY));
    let (status, body) = call(
        &app,
        "POST",
        &uri,
        Some(READ_TOKEN),
        Some(serde_json::json!({
            "text": "caller supplied words that must never be spoken"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["expires_in_seconds"], 600, "{body}");
    let prepared = body["prepared"].as_array().expect("prepared");
    assert_eq!(prepared.len(), 1, "{body}");
    assert_eq!(prepared[0]["message_id"], KEY, "{body}");
    let url = prepared[0]["url"].as_str().expect("url").to_owned();
    assert!(url.starts_with("/api/v1/speech/"), "{url}");
    let blocks = prepared[0]["blocks"].as_array().expect("blocks listed");
    assert_eq!(blocks.len(), 2, "{body}");
    assert_eq!(blocks[0]["kind"], "paragraph", "{body}");
    assert_eq!(blocks[0]["spoken"], true, "{body}");
    assert!(blocks[0]["chars"].as_u64().expect("chars") > 0, "{body}");
    assert_eq!(blocks[0]["element"], 0, "{body}");
    assert_eq!(blocks[0]["piece"], 0, "{body}");
    assert_eq!(blocks[0]["pieces"], 1, "{body}");
    assert_eq!(blocks[1]["element"], 1, "{body}");

    // Block 0 plays from the ticket, with no bearer token, as an
    // `<audio src>` asks; the vendor is told the cached paragraph.
    let (status, audio) = call_bytes(
        &app,
        "GET",
        &format!("{url}?selection=doc-read&block=0"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!audio.is_empty(), "no audio came back for block 0");
    let spoken = elevenlabs.spoken().join("\n");
    assert!(spoken.contains("First paragraph"), "{spoken}");
    assert!(
        !spoken.contains("caller supplied"),
        "caller text was spoken: {spoken}"
    );

    // A block the preparation never listed is not there to play.
    let (status, body) = call(
        &app,
        "GET",
        &format!("{url}?selection=doc-read&block=99"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"], "unknown_speech_block", "{body}");
}

/// `#3398 highlighted-paragraph-hold`: a block the reader drew but the speech
/// rules have nothing to say for keeps its element in the prepared read. The
/// shared cutter fixture stops at the cut itself, so this is what pins the
/// rest of the endpoint's path — the pieces, the speech rules, the described
/// blocks and the ticket. Dropping the empty fence anywhere along it would
/// leave the paragraph after it naming element 1, and the light would land
/// on the fence the reader drew there.
#[tokio::test]
async fn document_speech_prepare_keeps_an_empty_fences_element() {
    let (app, github, tickets, _elevenlabs) = speech_harness();
    github.put(
        KEY,
        "First paragraph of the report says hello to the reader.\n\n\
         ```\n```\n\n\
         Second paragraph of the report says goodbye to the reader.\n",
        "v1",
    );
    cache_report(&app).await;

    let uri = format!("/api/v1/documents/{}/speech/prepare", encoded(KEY));
    let (status, body) = call(
        &app,
        "POST",
        &uri,
        Some(READ_TOKEN),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let blocks = body["prepared"][0]["blocks"]
        .as_array()
        .expect("blocks listed");
    assert_eq!(blocks.len(), 3, "{body}");
    for (block, (kind, spoken, element)) in blocks.iter().zip([
        ("paragraph", true, 0),
        ("code", false, 1),
        ("paragraph", true, 2),
    ]) {
        assert_eq!(block["kind"], kind, "{body}");
        assert_eq!(block["spoken"], spoken, "{body}");
        assert_eq!(block["element"], element, "{body}");
        assert_eq!(block["piece"], 0, "{body}");
        assert_eq!(block["pieces"], 1, "{body}");
    }
    assert_eq!(blocks[1]["chars"], 0, "{body}");
    for at in [0, 2] {
        assert!(
            blocks[at]["chars"].as_u64().expect("chars") > 0,
            "block {at} says nothing: {body}"
        );
    }

    // The ticket holds the same three in the same order, so `?block=2` is the
    // paragraph the description calls element 2 and not the fence.
    let url = body["prepared"][0]["url"].as_str().expect("url");
    let ticket = url.strip_prefix("/api/v1/speech/").expect("ticket url");
    let prepared = tickets.claim(ticket).expect("the minted ticket is held");
    assert_eq!(prepared.blocks.len(), 3, "{:?}", prepared.blocks);
    assert!(
        prepared.blocks[0].contains("First paragraph"),
        "{:?}",
        prepared.blocks
    );
    assert!(
        prepared.blocks[1].trim().is_empty(),
        "{:?}",
        prepared.blocks
    );
    assert!(
        prepared.blocks[2].contains("Second paragraph"),
        "{:?}",
        prepared.blocks
    );
}

/// `#1530 discuss-summary-cloud-read-404`: a Discuss summary read hands the
/// shared owner a `discuss:` key, which is not a Documents key at all. The
/// server saved that summary in the scope's Discuss record, so preparing its
/// speech must mint a ticket from the saved words — after a reload and after
/// close/reopen the same key is derived again and must prepare again — and a
/// key naming no saved summary must say so as a Discuss failure, never as
/// `unknown_document`.
#[tokio::test]
async fn discuss_summary_speech_prepare_mints_a_ticket_from_the_saved_record() {
    use vibe_talk::store::StateStore as _;
    let (mut state, _discord, store, elevenlabs) = testing::state_with_store_and_voice();
    let github = Arc::new(FakeGithub::default());
    let index = Arc::new(Index::new(Vec::new()));
    state.documents = Arc::new(Service::new(index, github, 100, 1 << 20));
    let tickets = Arc::clone(&state.speech_tickets);
    let _ = tickets;
    let app = router(state);
    let summary = |text: &str, created_ms: i64| {
        serde_json::json!({
            "view": "flat", "since_ms": null,
            "window": {"count": 2, "unread_count": 2, "read_count": 0,
                       "from_id": "1", "through_id": "2",
                       "truncated": false, "noise_hidden": 0},
            "covered_ids": ["1", "2"], "cited_ids": [], "markable_ids": [],
            "footer_links": [], "text": text, "text_html": "",
            "unknown_terms": [], "backend": "fake", "model": "fake-model",
            "stamp": {"context_ms": 1, "model_ms": 2, "first_token_ms": null,
                      "total_ms": 3, "input_tokens": null, "output_tokens": null,
                      "input_chars": 4, "output_chars": 9, "unknown_term_count": 0},
            "created_ms": created_ms
        })
    };
    let record: vibe_talk::contract::DiscussRecord = serde_json::from_value(serde_json::json!({
        "current_summary": summary("First discuss point for the reader.\n\nSecond discuss point follows it.", 4242),
        "timeline": [{"kind": "summary", "summary": summary("Earlier discuss point kept in the timeline.", 1111)}]
    }))
    .expect("discuss record");
    store
        .put_discuss_record(&ChannelId(READ_CHANNEL.to_owned()), "", &record)
        .await
        .expect("seed discuss record");

    let key = format!("discuss:{READ_CHANNEL}||4242");
    let uri = format!(
        "/api/v1/documents/{}/speech/prepare",
        encoded(&key).replace('|', "%7C")
    );
    // Twice, as a read after reload / close-reopen asks again for the same key.
    for attempt in 0..2 {
        let (status, body) = call(
            &app,
            "POST",
            &uri,
            Some(READ_TOKEN),
            Some(serde_json::json!({
                "text": "caller supplied words that must never be spoken"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "attempt {attempt}: {body}");
        let prepared = body["prepared"].as_array().expect("prepared");
        assert_eq!(prepared.len(), 1, "{body}");
        assert_eq!(prepared[0]["message_id"], key, "{body}");
        let url = prepared[0]["url"].as_str().expect("url").to_owned();
        let (status, audio) = call_bytes(
            &app,
            "GET",
            &format!("{url}?selection=doc-read&block=0"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(!audio.is_empty(), "no audio came back for block 0");
    }
    let spoken = elevenlabs.spoken().join("\n");
    assert!(spoken.contains("First discuss point"), "{spoken}");
    assert!(
        !spoken.contains("caller supplied"),
        "caller text spoken: {spoken}"
    );

    // A superseded summary prepares by its own generation.
    let old_uri = format!(
        "/api/v1/documents/{}/speech/prepare",
        encoded(&format!("discuss:{READ_CHANNEL}||1111")).replace('|', "%7C")
    );
    let (status, body) = call(
        &app,
        "POST",
        &old_uri,
        Some(READ_TOKEN),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["prepared"].as_array().expect("prepared").len(),
        1,
        "{body}"
    );

    // A fresh summary whose record generation is not named yet (0) prepares
    // the scope's current summary.
    let fresh_uri = format!(
        "/api/v1/documents/{}/speech/prepare",
        encoded(&format!("discuss:{READ_CHANNEL}||0")).replace('|', "%7C")
    );
    let (status, body) = call(
        &app,
        "POST",
        &fresh_uri,
        Some(READ_TOKEN),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // A key naming no saved summary is a Discuss failure an owner can act
    // on, never the documents 404.
    let missing_uri = format!(
        "/api/v1/documents/{}/speech/prepare",
        encoded(&format!("discuss:{READ_CHANNEL}||9999")).replace('|', "%7C")
    );
    let (status, body) = call(
        &app,
        "POST",
        &missing_uri,
        Some(READ_TOKEN),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"], "unknown_discuss_summary", "{body}");
}

/// `#1039 documents-read-parity`: an unknown key is the documents 404; a
/// known document nobody has fetched prepares nothing, and asking does not
/// fetch it.
#[tokio::test]
async fn document_speech_prepare_unknown_is_404_and_uncached_is_empty() {
    let (app, github) = harness();

    let uri = format!(
        "/api/v1/documents/{}/speech/prepare",
        encoded("github:octo/widgets@main:docs/nope.md")
    );
    let (status, body) = call(
        &app,
        "POST",
        &uri,
        Some(READ_TOKEN),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"], "unknown_document", "{body}");

    // Indexed by the harness's third message, never fetched.
    let uri = format!(
        "/api/v1/documents/{}/speech/prepare",
        encoded("github:octo/widgets@main:docs/other.md")
    );
    let fetches_before = *github.fetches.lock().expect("lock");
    let (status, body) = call(
        &app,
        "POST",
        &uri,
        Some(READ_TOKEN),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["prepared"], serde_json::json!([]), "{body}");
    assert_eq!(body["expires_in_seconds"], 600, "{body}");
    assert_eq!(
        *github.fetches.lock().expect("lock"),
        fetches_before,
        "preparing speech fetched the document"
    );
}

/// `#1039 documents-read-parity`: pace and voice are kept on the ticket the
/// way channel preparation keeps them — the pace clamped to the spoken
/// range, the voice trimmed, a voice of only blank space none at all.
#[tokio::test]
async fn document_speech_prepare_keeps_clamped_speed_and_trimmed_voice() {
    let (app, _github, tickets, _elevenlabs) = speech_harness();
    cache_report(&app).await;
    let uri = format!("/api/v1/documents/{}/speech/prepare", encoded(KEY));
    let claim = |body: &Value| {
        let url = body["prepared"][0]["url"].as_str().expect("url");
        let ticket = url.strip_prefix("/api/v1/speech/").expect("ticket url");
        tickets.claim(ticket).expect("the minted ticket is held")
    };

    let (status, body) = call(
        &app,
        "POST",
        &uri,
        Some(READ_TOKEN),
        Some(serde_json::json!({ "speed": 99.0, "voice": "  some-voice  " })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let prepared = claim(&body);
    assert_eq!(prepared.channel, "", "a document has no channel");
    assert_eq!(prepared.message, KEY);
    assert_eq!(prepared.speed, Some(2.0), "the pace was not clamped");
    assert_eq!(
        prepared.voice.as_deref(),
        Some("some-voice"),
        "the voice was not trimmed"
    );

    let (status, body) = call(
        &app,
        "POST",
        &uri,
        Some(READ_TOKEN),
        Some(serde_json::json!({ "speed": 0.01, "voice": "   " })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let prepared = claim(&body);
    assert_eq!(prepared.speed, Some(0.5), "the pace was not clamped");
    assert_eq!(prepared.voice, None, "a blank voice names no voice");

    // And a ticket minted this way still plays whole.
    let url = body["prepared"][0]["url"].as_str().expect("url");
    let (status, audio) = call_bytes(&app, "GET", url, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!audio.is_empty(), "no audio came back");
}

#[tokio::test]
async fn search_finds_only_fetched_documents_by_title_and_body() {
    let (app, github) = harness();
    const OTHER_KEY: &str = "github:octo/widgets@main:docs/other.md";
    github.put(OTHER_KEY, "# Other Notes\n\nzebraword lives here\n", "v1");
    // Before any fetch, nothing is searched.
    let (status, body) = call(
        &app,
        "GET",
        "/api/v1/documents/search?q=body",
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["searched"], 0);
    assert_eq!(body["hits"].as_array().map(Vec::len), Some(0));

    cache_report(&app).await;
    // Body match.
    let (status, body) = call(
        &app,
        "GET",
        "/api/v1/documents/search?q=body",
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["searched"], 1, "one fetched document searched: {body}");
    assert_eq!(body["hits"][0]["key"], KEY);
    assert_eq!(body["terms"], serde_json::json!(["body"]));
    assert_eq!(body["hits"][0]["title_match"], false);
    assert!(body["hits"][0]["snippet"]
        .as_str()
        .is_some_and(|s| s.contains("body")));
    // Title match, case-insensitively, in the shared language.
    let (_, body) = call(
        &app,
        "GET",
        "/api/v1/documents/search?q=%22real%20title%22",
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(body["hits"][0]["key"], KEY);
    assert_eq!(body["hits"][0]["title_match"], true);
    // No message leakage: "report" is the mentioning messages' link label and
    // the row's file name, but neither the fetched title nor its body.
    let (_, body) = call(
        &app,
        "GET",
        "/api/v1/documents/search?q=report",
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(body["hits"].as_array().map(Vec::len), Some(0), "{body}");
    // No unfetched leakage: the other document holds "zebraword" but is not fetched.
    let (_, body) = call(
        &app,
        "GET",
        "/api/v1/documents/search?q=zebraword",
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(body["hits"].as_array().map(Vec::len), Some(0), "{body}");
    assert_eq!(body["searched"], 1);
    // An empty query is refused, and a hit needs the read token like the list.
    let (status, _) = call(
        &app,
        "GET",
        "/api/v1/documents/search?q=",
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(&app, "GET", "/api/v1/documents/search?q=body", None, None).await;
    assert_ne!(status, StatusCode::OK);
}

// --- fetched-document persistence (`documents-fetched-persist`) -------------

fn persist_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "documents-fetched-persist-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("persist dir");
    dir
}

#[tokio::test]
async fn fetched_documents_survive_a_service_restart_and_list_as_downloaded() {
    let dir = persist_dir("restart");
    let index_path = dir.join("documents-index.json");
    let fetched_path = dir.join("documents-fetched.json");
    let github = Arc::new(FakeGithub::default());
    github.put(KEY, "# Real Title\n\nbody\n", "v1");
    // First server life: no persisted file exists, so it starts empty.
    {
        let index = Arc::new(Index::load(Vec::new(), index_path.clone()).expect("index"));
        index.apply_message(
            READ_CHANNEL,
            "1000000000000000001",
            Some(1_000),
            "agent",
            None,
            &format!("[report]({URL})"),
        );
        let service = Service::with_persistence(
            index,
            github.clone(),
            100,
            1 << 20,
            Some(fetched_path.clone()),
        );
        assert_eq!(service.cache_len(), 0, "no file yet, cache starts empty");
        let fetched = service.fetch_one(KEY).await.expect("fetch");
        assert_eq!(fetched.title, "Real Title");
        assert_eq!(fetched.version, "v1");
    }
    // Second server life on the same directory, with a fetcher that has
    // nothing: the copy must come from disk, never a refetch.
    let empty = Arc::new(FakeGithub::default());
    let index = Arc::new(Index::load(Vec::new(), index_path.clone()).expect("reload index"));
    let service = Arc::new(Service::with_persistence(
        index,
        empty,
        100,
        1 << 20,
        Some(fetched_path.clone()),
    ));
    let cached = service.cached(KEY).expect("still cached after restart");
    assert_eq!(cached.content, "# Real Title\n\nbody\n");
    assert_eq!(cached.version, "v1");
    assert_eq!(cached.title, "Real Title");
    // The list payload is the page's downloaded truth after a restart.
    let (mut state, _discord, _elevenlabs) = testing::state_parts();
    state.documents = service;
    let app = router(state);
    let (status, body) = call(&app, "GET", "/api/v1/documents", Some(READ_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let docs = body["documents"].as_array().expect("documents");
    let row = docs.iter().find(|d| d["key"] == KEY).expect("row");
    assert_eq!(row["fetched"], true, "downloaded after restart: {body}");
    assert_eq!(row["title"], "Real Title");
    assert_eq!(row["version"], "v1");
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn persisted_cache_respects_ceilings_across_restarts() {
    let dir = persist_dir("ceilings");
    let fetched_path = dir.join("documents-fetched.json");
    let github = Arc::new(FakeGithub::default());
    let keys: Vec<String> = (0..3)
        .map(|n| format!("github:octo/widgets@main:docs/d{n}.md"))
        .collect();
    for (n, key) in keys.iter().enumerate() {
        github.put(key, &format!("# Doc {n}\n"), "v1");
    }
    let build = |fetched_path: std::path::PathBuf, max_entries: usize, max_bytes: usize| {
        let index = Arc::new(Index::new(Vec::new()));
        for (n, _key) in keys.iter().enumerate() {
            index.apply_message(
                READ_CHANNEL,
                &format!("100000000000000001{n}"),
                Some(n as i64 + 1),
                "agent",
                None,
                &format!("https://github.com/octo/widgets/blob/main/docs/d{n}.md"),
            );
        }
        Service::with_persistence(
            index,
            github.clone(),
            max_entries,
            max_bytes,
            Some(fetched_path),
        )
    };
    // Count ceiling: fetching three into a two-entry cache evicts the oldest,
    // and a restart holds the same two.
    {
        let service = build(fetched_path.clone(), 2, 1 << 20);
        for key in &keys {
            service.fetch_one(key).await.expect("fetch");
        }
        assert_eq!(service.cache_len(), 2);
    }
    {
        let service = build(fetched_path.clone(), 2, 1 << 20);
        assert_eq!(service.cache_len(), 2, "count ceiling held across restart");
        assert!(service.cached(&keys[0]).is_none(), "oldest stayed evicted");
        assert!(service.cached(&keys[2]).is_some());
    }
    // Byte ceiling: each "# Doc n\n" is 8 bytes, so 10 bytes holds one.
    let byte_path = dir.join("documents-fetched-bytes.json");
    {
        let service = build(byte_path.clone(), 100, 10);
        for key in &keys {
            service.fetch_one(key).await.expect("fetch");
        }
        assert_eq!(service.cache_len(), 1, "byte ceiling holds one 8-byte doc");
    }
    {
        let service = build(byte_path.clone(), 100, 10);
        assert_eq!(service.cache_len(), 1, "byte ceiling held across restart");
        assert!(service.cached(&keys[2]).is_some(), "newest kept");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn a_corrupt_fetched_file_is_ignored_and_fetch_still_works() {
    let dir = persist_dir("corrupt");
    let fetched_path = dir.join("documents-fetched.json");
    for garbage in ["not json at all", "{\"version\":1,\"docs\":[{\"key\":"] {
        std::fs::write(&fetched_path, garbage).expect("write corrupt file");
        let github = Arc::new(FakeGithub::default());
        github.put(KEY, "# Real Title\n\nbody\n", "v1");
        let index = Arc::new(Index::new(Vec::new()));
        index.apply_message(
            READ_CHANNEL,
            "1000000000000000001",
            Some(1_000),
            "agent",
            None,
            &format!("[report]({URL})"),
        );
        // Construction must not fail: the corrupt file is ignored.
        let service =
            Service::with_persistence(index, github, 100, 1 << 20, Some(fetched_path.clone()));
        assert_eq!(service.cache_len(), 0, "corrupt file ignored: {garbage:?}");
        let fetched = service.fetch_one(KEY).await.expect("fetch after corrupt");
        assert_eq!(fetched.title, "Real Title");
        // The write-through replaced the corrupt file with a whole one.
        let text = std::fs::read_to_string(&fetched_path).expect("persisted file");
        let parsed: Value = serde_json::from_str(&text).expect("persisted file parses");
        assert_eq!(parsed["docs"].as_array().expect("docs").len(), 1);
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn persisted_write_is_atomic_and_keyed_by_identity_and_version() {
    let dir = persist_dir("atomic");
    let fetched_path = dir.join("documents-fetched.json");
    let github = Arc::new(FakeGithub::default());
    let sha = vibe_talk::documents::version_of("# Real Title\n\nbody\n");
    github.put(KEY, "# Real Title\n\nbody\n", &sha);
    let index = Arc::new(Index::new(Vec::new()));
    index.apply_message(
        READ_CHANNEL,
        "1000000000000000001",
        Some(1_000),
        "agent",
        None,
        &format!("[report]({URL})"),
    );
    let service =
        Service::with_persistence(index, github, 100, 1 << 20, Some(fetched_path.clone()));
    let fetched = service.fetch_one(KEY).await.expect("fetch");
    assert!(fetched_path.exists(), "fetched file written");
    let tmp = fetched_path.with_extension("json.tmp");
    assert!(!tmp.exists(), "no temp file left behind: {}", tmp.display());
    let parsed: Value =
        serde_json::from_str(&std::fs::read_to_string(&fetched_path).expect("read persisted"))
            .expect("persisted parses as one whole file");
    assert_eq!(parsed["version"], 1);
    let docs = parsed["docs"].as_array().expect("docs");
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0]["key"], KEY, "keyed by the cache identity");
    assert_eq!(
        docs[0]["version"], fetched.version,
        "stored content version"
    );
    assert_eq!(
        docs[0]["version"], sha,
        "keyed by the same SHA-256 content version as the cache"
    );
    std::fs::remove_dir_all(&dir).ok();
}

// --- fetch behind the answer (`#2852 documents-held-first-paint`) -----------
// Order and counts only: a gated fetcher holds flights open, answers are
// read while a flight is out, then it is released. No timing is asserted;
// timeouts below only bound a hang into a failure.

#[derive(Default)]
struct GatedFetcher {
    answers: Mutex<HashMap<String, (String, String)>>,
    held: Mutex<std::collections::HashSet<String>>,
    /// `enter:<key>` / `leave:<key>` in order, and the most calls at once.
    log: Mutex<Vec<String>>,
    in_flight: Mutex<usize>,
    max_in_flight: Mutex<usize>,
    released: tokio::sync::Notify,
}

impl GatedFetcher {
    fn put(&self, key: &str, content: &str, version: &str) {
        self.answers
            .lock()
            .expect("lock")
            .insert(key.to_owned(), (content.to_owned(), version.to_owned()));
    }
    fn hold(&self, key: &str) {
        self.held.lock().expect("lock").insert(key.to_owned());
    }
    fn release(&self, key: &str) {
        self.held.lock().expect("lock").remove(key);
        self.released.notify_waiters();
    }
    fn log(&self) -> Vec<String> {
        self.log.lock().expect("lock").clone()
    }
    fn calls(&self, key: &str) -> usize {
        self.log()
            .iter()
            .filter(|one| *one == &format!("enter:{key}"))
            .count()
    }
    async fn until_entered(&self, key: &str, count: usize) {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while self.calls(key) < count {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the flight entered the fetcher");
    }
}

#[async_trait::async_trait]
impl Fetcher for GatedFetcher {
    async fn fetch(&self, entry: &Entry) -> Result<FetchedRaw, FetchError> {
        {
            let mut now = self.in_flight.lock().expect("lock");
            *now += 1;
            let mut max = self.max_in_flight.lock().expect("lock");
            *max = (*max).max(*now);
        }
        self.log
            .lock()
            .expect("lock")
            .push(format!("enter:{}", entry.key));
        loop {
            let notified = self.released.notified();
            tokio::pin!(notified);
            let _ = notified.as_mut().enable();
            if !self.held.lock().expect("lock").contains(&entry.key) {
                break;
            }
            notified.await;
        }
        *self.in_flight.lock().expect("lock") -= 1;
        self.log
            .lock()
            .expect("lock")
            .push(format!("leave:{}", entry.key));
        match self.answers.lock().expect("lock").get(&entry.key).cloned() {
            Some((content, version)) => Ok(FetchedRaw {
                content,
                version: Some(version),
                moved_to: None,
            }),
            None => Err(FetchError::Failed("not found".to_owned())),
        }
    }
    async fn current_version(&self, _entry: &Entry) -> Result<Option<String>, FetchError> {
        Ok(None)
    }
    fn upstream(&self, _entry: &Entry) -> Option<String> {
        Some("GitHub".to_owned())
    }
}

fn doc_key(name: &str) -> String {
    format!("github:octo/widgets@main:docs/{name}.md")
}

/// A router indexing `docs` (name, mentioned ms; message `m-<name>`), fetching
/// through a gated fetcher, with the document events subscribed.
fn flight_harness(
    docs: &[(&str, i64)],
) -> (
    axum::Router,
    Arc<GatedFetcher>,
    Arc<Index>,
    tokio::sync::broadcast::Receiver<vibe_talk::contract::LiveDocumentEvent>,
) {
    let (mut state, _discord, _elevenlabs) = testing::state_parts();
    let index = Arc::new(Index::new(Vec::new()));
    for (name, ms) in docs {
        index.apply_message(
            READ_CHANNEL,
            &format!("m-{name}"),
            Some(*ms),
            "agent",
            None,
            &format!("https://github.com/octo/widgets/blob/main/docs/{name}.md"),
        );
    }
    let fetcher = Arc::new(GatedFetcher::default());
    state.documents = Arc::new(Service::new(
        Arc::clone(&index),
        fetcher.clone(),
        100,
        1 << 20,
    ));
    let events = state.live.subscribe_documents();
    (router(state), fetcher, index, events)
}

async fn next_document_event(
    events: &mut tokio::sync::broadcast::Receiver<vibe_talk::contract::LiveDocumentEvent>,
) -> vibe_talk::contract::LiveDocumentEvent {
    tokio::time::timeout(std::time::Duration::from_secs(10), events.recv())
        .await
        .expect("a document event arrived")
        .expect("the stream stands")
}

async fn post_fetch(app: &axum::Router, body: Value) -> (StatusCode, Value) {
    call(
        app,
        "POST",
        "/api/v1/documents/fetch",
        Some(WRITE_TOKEN),
        Some(body),
    )
    .await
}

async fn get_doc(app: &axum::Router, key: &str) -> (StatusCode, Value) {
    call(
        app,
        "GET",
        &format!("/api/v1/documents/{}", encoded(key)),
        Some(READ_TOKEN),
        None,
    )
    .await
}

#[tokio::test]
async fn a_behind_fetch_answers_the_held_state_and_lands_by_event() {
    let (app, fetcher, _index, mut events) = flight_harness(&[("a", 1_000), ("b", 2_000)]);
    let (a, b) = (doc_key("a"), doc_key("b"));
    fetcher.put(&a, "# A\n\nHeld words.\n", "v1");
    fetcher.put(&b, "# B\n\nLanded words.\n", "v1");
    // Scope first: a read token starts nothing (`#2852` keeps WRITE).
    let (status, _) = call(
        &app,
        "POST",
        "/api/v1/documents/fetch",
        Some(READ_TOKEN),
        Some(serde_json::json!({ "key": a, "refresh": true })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(fetcher.calls(&a), 0, "a refused start spent a fetch");
    let (status, _) = post_fetch(&app, serde_json::json!({ "key": a, "wait": true })).await;
    assert_eq!(status, StatusCode::OK);
    let _ = next_document_event(&mut events).await;

    // The discriminator: with the fetcher held, the POST still answers.
    fetcher.put(&a, "# A\n\nFresh words.\n", "v2");
    fetcher.hold(&a);
    let (status, body) = post_fetch(&app, serde_json::json!({ "key": a, "refresh": true })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fetching"], true, "{body}");
    assert_eq!(body["held"]["version"], "v1", "{body}");
    assert!(body["held"]["fetched_ms"].is_number(), "{body}");
    // A second start joins the one flight.
    let (status, body) = post_fetch(&app, serde_json::json!({ "key": a, "refresh": true })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fetching"], true);
    fetcher.until_entered(&a, 2).await;
    assert_eq!(fetcher.calls(&a), 2, "two starts spent two fetches");
    // GET and the list row serve the held copy with the flight said.
    let (status, body) = get_doc(&app, &a).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["content"]
        .as_str()
        .expect("content")
        .contains("Held words"));
    assert_eq!(body["document"]["fetching"], true, "{body}");
    assert!(body["document"].get("fetch_error").is_none(), "{body}");
    let (_, list) = call(&app, "GET", "/api/v1/documents", Some(READ_TOKEN), None).await;
    let row = list["documents"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|row| row["key"] == a)
        .expect("row a")
        .clone();
    assert_eq!(row["fetching"], true, "{row}");
    assert_eq!(row["version"], "v1", "{row}");

    fetcher.release(&a);
    let event = next_document_event(&mut events).await;
    assert_eq!(
        (event.key.as_str(), event.stored, event.version.as_deref()),
        (a.as_str(), true, Some("v2"))
    );
    // Completion ordering: the event is never observed before GET serves it.
    let (_, body) = get_doc(&app, &a).await;
    assert!(
        body["content"]
            .as_str()
            .expect("content")
            .contains("Fresh words"),
        "{body}"
    );
    assert!(body["document"].get("fetching").is_none(), "{body}");

    // Unheld: identity and fetching at once, one fetch total.
    fetcher.hold(&b);
    let (status, body) = post_fetch(&app, serde_json::json!({ "key": b })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fetching"], true);
    assert!(body["held"].is_null(), "{body}");
    fetcher.until_entered(&b, 1).await;
    let (_, body) = get_doc(&app, &b).await;
    assert!(body["content"].is_null(), "{body}");
    assert_eq!(body["document"]["file_name"], "b.md", "{body}");
    assert_eq!(body["document"]["fetching"], true, "{body}");
    fetcher.release(&b);
    assert!(next_document_event(&mut events).await.stored);
    let (_, body) = get_doc(&app, &b).await;
    assert!(body["content"]
        .as_str()
        .expect("content")
        .contains("Landed words"));
    assert_eq!(fetcher.calls(&b), 1);
}

#[tokio::test(start_paused = true)]
async fn a_deadline_failure_stands_in_place_over_the_held_copy_and_its_row() {
    let (app, fetcher, _index, mut events) = flight_harness(&[("a", 1_000)]);
    let a = doc_key("a");
    fetcher.put(&a, "# A\n\nHeld words.\n", "v1");
    let (status, _) = post_fetch(&app, serde_json::json!({ "key": a, "wait": true })).await;
    assert_eq!(status, StatusCode::OK);
    let _ = next_document_event(&mut events).await;
    fetcher.hold(&a);
    let (status, body) = post_fetch(&app, serde_json::json!({ "key": a, "refresh": true })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    fetcher.until_entered(&a, 2).await;
    tokio::time::advance(std::time::Duration::from_secs(16)).await;
    let event = next_document_event(&mut events).await;
    let sentence =
        "GitHub did not answer within 15 s, so vibe-talk stopped waiting; try again later";
    assert!(!event.stored);
    assert_eq!(event.fetch_error.expect("fetch error").detail, sentence);
    let (_, body) = get_doc(&app, &a).await;
    assert!(
        body["content"]
            .as_str()
            .expect("content")
            .contains("Held words"),
        "{body}"
    );
    assert_eq!(
        body["document"]["fetch_error"]["detail"], sentence,
        "{body}"
    );
    assert!(
        body["document"]["fetch_error"]["at_ms"].is_number(),
        "{body}"
    );
    assert!(body["document"].get("fetching").is_none(), "{body}");
    let (_, list) = call(&app, "GET", "/api/v1/documents", Some(READ_TOKEN), None).await;
    assert_eq!(
        list["documents"][0]["fetch_error"]["detail"], sentence,
        "{list}"
    );
    // A new start clears the failure while its flight is out.
    let (status, _) = post_fetch(&app, serde_json::json!({ "key": a, "refresh": true })).await;
    assert_eq!(status, StatusCode::OK);
    fetcher.until_entered(&a, 3).await;
    let (_, body) = get_doc(&app, &a).await;
    assert!(body["document"].get("fetch_error").is_none(), "{body}");
    fetcher.release(&a);
    assert!(next_document_event(&mut events).await.stored);
}

#[tokio::test]
async fn content_never_outlives_its_last_mention_in_flight_or_search() {
    let (app, fetcher, index, mut events) = flight_harness(&[
        ("keep", 1_000),
        ("gone", 2_000),
        ("waited", 3_000),
        ("after", 4_000),
    ]);
    for (key, word) in [
        ("keep", "keeperword"),
        ("gone", "goneword"),
        ("waited", "waitedword"),
        ("after", "afterword"),
    ] {
        fetcher.put(&doc_key(key), &format!("# {key}\n\n{word}\n"), "v1");
    }
    let (status, _) = post_fetch(
        &app,
        serde_json::json!({ "key": doc_key("keep"), "wait": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let _ = next_document_event(&mut events).await;
    let search = |word: &'static str| {
        let app = app.clone();
        async move {
            call(
                &app,
                "GET",
                &format!("/api/v1/documents/search?q={word}"),
                Some(READ_TOKEN),
                None,
            )
            .await
            .1
        }
    };

    // Unindexed mid-flight, behind: nothing stored, the event says only so.
    let gone = doc_key("gone");
    fetcher.hold(&gone);
    let (status, _) = post_fetch(&app, serde_json::json!({ "key": gone })).await;
    assert_eq!(status, StatusCode::OK);
    fetcher.until_entered(&gone, 1).await;
    index.remove_message(READ_CHANNEL, "m-gone");
    fetcher.release(&gone);
    let event = next_document_event(&mut events).await;
    assert_eq!((event.key.as_str(), event.stored), (gone.as_str(), false));
    assert!(
        event.version.is_none() && event.fetched_ms.is_none() && event.fetch_error.is_none(),
        "{event:?}"
    );
    assert_eq!(get_doc(&app, &gone).await.0, StatusCode::NOT_FOUND);
    let found = search("goneword").await;
    assert_eq!(found["hits"].as_array().expect("hits").len(), 0, "{found}");
    assert_eq!(
        found["searched"], 1,
        "searched counts a copy nobody may surface: {found}"
    );

    // Unindexed mid-flight, waited on: the unindexed refusal, no metadata.
    let waited = doc_key("waited");
    fetcher.hold(&waited);
    let ((status, body), ()) = tokio::join!(
        post_fetch(&app, serde_json::json!({ "key": waited, "wait": true })),
        async {
            fetcher.until_entered(&waited, 1).await;
            index.remove_message(READ_CHANNEL, "m-waited");
            fetcher.release(&waited);
        }
    );
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"], "unknown_document", "{body}");
    assert!(body.get("fetched").is_none(), "{body}");
    let _ = next_document_event(&mut events).await;

    // Mention dropped after the store: search neither hits nor counts it.
    let (status, _) = post_fetch(
        &app,
        serde_json::json!({ "key": doc_key("after"), "wait": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let _ = next_document_event(&mut events).await;
    assert_eq!(search("afterword").await["searched"], 2);
    index.remove_message(READ_CHANNEL, "m-after");
    let found = search("afterword").await;
    assert_eq!(found["hits"].as_array().expect("hits").len(), 0, "{found}");
    assert_eq!(found["searched"], 1, "{found}");
}

#[tokio::test]
async fn fetch_recent_answers_its_attempts_and_runs_one_flight_at_a_time() {
    let (app, fetcher, _index, mut events) =
        flight_harness(&[("a", 1_000), ("b", 2_000), ("c", 3_000)]);
    let (a, b, c) = (doc_key("a"), doc_key("b"), doc_key("c"));
    for key in [&a, &b, &c] {
        fetcher.put(key, "# Doc\n\nWords.\n", "v1");
        fetcher.hold(key);
    }
    let (status, body) = call(
        &app,
        "POST",
        "/api/v1/documents/fetch-recent",
        Some(WRITE_TOKEN),
        Some(serde_json::json!({ "limit": 20 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["attempts"],
        serde_json::json!([
            { "key": c, "state": "running" },
            { "key": b, "state": "queued" },
            { "key": a, "state": "queued" },
        ]),
        "{body}"
    );
    fetcher.until_entered(&c, 1).await;
    assert_eq!(
        fetcher.log(),
        vec![format!("enter:{c}")],
        "a queued flight started early"
    );
    // Queued counts as fetching on GET and the row; a manual start joins it.
    let (_, body) = get_doc(&app, &b).await;
    assert_eq!(body["document"]["fetching"], true, "{body}");
    let (_, list) = call(&app, "GET", "/api/v1/documents", Some(READ_TOKEN), None).await;
    assert!(
        list["documents"]
            .as_array()
            .expect("rows")
            .iter()
            .all(|row| row["fetching"] == true),
        "{list}"
    );
    let (status, body) = post_fetch(&app, serde_json::json!({ "key": b })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fetching"], true);
    fetcher.release(&c);
    assert_eq!(next_document_event(&mut events).await.key, c);
    fetcher.until_entered(&b, 1).await;
    assert_eq!(
        fetcher.log(),
        vec![
            format!("enter:{c}"),
            format!("leave:{c}"),
            format!("enter:{b}")
        ],
        "the second flight entered before the first completed"
    );
    fetcher.release(&b);
    assert_eq!(next_document_event(&mut events).await.key, b);
    fetcher.until_entered(&a, 1).await;
    fetcher.release(&a);
    assert_eq!(next_document_event(&mut events).await.key, a);
    assert_eq!(
        *fetcher.max_in_flight.lock().expect("lock"),
        1,
        "the batch ran flights together"
    );
    for key in [&a, &b, &c] {
        assert_eq!(fetcher.calls(key), 1, "{key} fetched more than once");
    }
}

#[tokio::test]
async fn tool_and_speech_callers_keep_their_synchronous_held_answers() {
    let (app, fetcher, _index, mut events) = flight_harness(&[("a", 1_000), ("b", 2_000)]);
    let (a, b) = (doc_key("a"), doc_key("b"));
    fetcher.put(&a, "Held paragraph for the reader.\n", "v1");
    fetcher.put(&b, "# B\n\nWords.\n", "v1");
    // Under the server's tool reason an absent `wait` still waits: a tool
    // must not mistake "fetching" for the document.
    let (status, body) = vibe_talk::read_reason::ReadReason::Tool
        .scope(post_fetch(&app, serde_json::json!({ "key": a })))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fetched"][0]["version"], "v1", "{body}");
    let _ = next_document_event(&mut events).await;
    // Speech prepare triggers no fetch: held copy while a flight is out,
    // the empty answer where unheld, both at once.
    fetcher.hold(&a);
    fetcher.hold(&b);
    let _ = post_fetch(&app, serde_json::json!({ "key": a, "refresh": true })).await;
    let _ = post_fetch(&app, serde_json::json!({ "key": b })).await;
    fetcher.until_entered(&a, 2).await;
    fetcher.until_entered(&b, 1).await;
    for (key, prepared) in [(&a, 1), (&b, 0)] {
        let (status, body) = call(
            &app,
            "POST",
            &format!("/api/v1/documents/{}/speech/prepare", encoded(key)),
            Some(READ_TOKEN),
            Some(serde_json::json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["prepared"].as_array().expect("prepared").len(),
            prepared,
            "{body}"
        );
    }
    fetcher.release(&a);
    fetcher.release(&b);
    let _ = next_document_event(&mut events).await;
    let _ = next_document_event(&mut events).await;
}

#[tokio::test]
async fn a_panicking_flight_completes_its_slot_instead_of_hanging() {
    // The preserved WIP's second hang: the panic unwound the spawned task
    // before the slot filled. Behind, it is an internal failure in place
    // (never the panic's words) and the key is free to start again.
    let (mut state, _discord, _elevenlabs) = testing::state_parts();
    let index = Arc::new(Index::new(Vec::new()));
    index.apply_message(
        READ_CHANNEL,
        "m-panics",
        Some(1_000),
        "agent",
        None,
        "https://github.com/octo/widgets/blob/main/docs/panics.md",
    );
    state.documents = Arc::new(Service::new(
        index,
        Arc::new(PanickingFetcher),
        100,
        1 << 20,
    ));
    let mut events = state.live.subscribe_documents();
    let app = router(state);
    let key = doc_key("panics");
    for _ in 0..2 {
        let (status, body) = post_fetch(&app, serde_json::json!({ "key": key })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let event = next_document_event(&mut events).await;
        assert!(!event.stored);
        let detail = event.fetch_error.expect("fetch error").detail;
        assert!(detail.contains("internal error"), "{detail}");
        assert!(!detail.contains("internal detail 2241"), "{detail}");
        let (_, body) = get_doc(&app, &key).await;
        assert!(
            body["document"].get("fetching").is_none(),
            "the dead flight stands: {body}"
        );
    }
}

/// `#3417 docs-channel-filter`: a channel scope answers that channel's
/// documents with that channel's mentions, times and order — a document
/// linked recently elsewhere doesn't sort as this channel's newest — and
/// full-text search takes the same scope, while no scope stays global.
#[tokio::test]
async fn a_channel_scope_orders_counts_and_searches_by_its_own_mentions() {
    let (mut state, _discord, _elevenlabs) = testing::state_parts();
    let github = Arc::new(FakeGithub::default());
    let index = Arc::new(Index::new(Vec::new()));
    let doc = |name: &str| format!("https://github.com/octo/widgets/blob/main/docs/{name}.md");
    // Shared is old in lead and newest in build; each channel also holds
    // one document of its own, mentioned between the shared pair.
    for (channel, id, at, name) in [
        ("lead", "m1", 1_000, "shared"),
        ("build", "m2", 2_000, "buildonly"),
        ("lead", "m3", 3_000, "leadonly"),
        ("build", "m4", 9_000, "shared"),
        ("build", "m5", 9_500, "shared"),
    ] {
        index.apply_message(channel, id, Some(at), "agent", None, &doc(name));
    }
    for name in ["shared", "buildonly", "leadonly"] {
        github.put(
            &format!("github:octo/widgets@main:docs/{name}.md"),
            &format!("# {name}\n\nquokkaword in {name}\n"),
            "v1",
        );
    }
    state.documents = Arc::new(Service::new(index, github, 100, 1 << 20));
    let app = router(state);
    for name in ["shared", "buildonly", "leadonly"] {
        let (status, body) = call(
            &app,
            "POST",
            "/api/v1/documents/fetch",
            Some(WRITE_TOKEN),
            Some(serde_json::json!({
                "wait": true,
                "key": format!("github:octo/widgets@main:docs/{name}.md"),
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let keys = |body: &Value| {
        body["documents"]
            .as_array()
            .expect("documents")
            .iter()
            .map(|row| {
                row["key"]
                    .as_str()
                    .expect("key")
                    .rsplit('/')
                    .next()
                    .expect("file")
                    .to_owned()
            })
            .collect::<Vec<String>>()
    };

    let (_, body) = call(
        &app,
        "GET",
        "/api/v1/documents?limit=100&channel=lead",
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(keys(&body), ["shared.md", "leadonly.md"], "{body}");
    assert_eq!(body["total"], 2, "the total is the channel's: {body}");
    let shared = &body["documents"][0];
    assert_eq!(
        shared["mention_count"], 1,
        "build's mentions counted in lead: {body}"
    );
    assert_eq!(shared["last_mentioned_ms"], 1_000, "{body}");
    assert_eq!(
        shared["mentions"].as_array().map(Vec::len),
        Some(1),
        "{body}"
    );
    assert_eq!(shared["mentions"][0]["channel_id"], "lead");

    let (_, body) = call(
        &app,
        "GET",
        "/api/v1/documents?limit=100&channel=build",
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(keys(&body), ["buildonly.md", "shared.md"], "{body}");
    assert_eq!(body["documents"][1]["mention_count"], 2, "{body}");
    assert_eq!(body["documents"][1]["last_mentioned_ms"], 9_500, "{body}");
    // Paging uses the scoped time too: nothing in lead is newer than its
    // own newest, where the global time would have paged shared in again.
    let (_, body) = call(
        &app,
        "GET",
        "/api/v1/documents?limit=100&channel=lead&before_ms=3000",
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(keys(&body), ["shared.md"], "{body}");
    // No scope is the global list the page's All reads.
    let (_, body) = call(
        &app,
        "GET",
        "/api/v1/documents?limit=100",
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(
        keys(&body),
        ["buildonly.md", "leadonly.md", "shared.md"],
        "{body}"
    );

    let (_, body) = call(
        &app,
        "GET",
        "/api/v1/documents/search?q=quokkaword&channel=lead",
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(
        body["searched"], 2,
        "the searched count is the channel's: {body}"
    );
    let hits: Vec<&str> = body["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .filter_map(|hit| hit["key"].as_str())
        .collect();
    assert!(hits.iter().all(|key| !key.contains("buildonly")), "{body}");
    assert_eq!(hits.len(), 2, "{body}");
    // The glossary's unscoped search still sees every channel.
    let (_, body) = call(
        &app,
        "GET",
        "/api/v1/documents/search?q=quokkaword",
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(body["searched"], 3, "{body}");
}

// --- `#3467`: system mentions never make a document ----------------------
//
// Every fixture below classes its thread the way production does: a real
// copy filled through `ops::timeline`, which records nothing, or an own
// record the store holds for a root this server posted. Nothing hands a
// surface an exclusion set somebody built by hand, because that would
// prove the filter agrees with the fixture rather than with the copy.

/// 2026-08-18T12:00:00Z, where the system fixtures write, minutes apart.
const SYSTEM_T0: i64 = 1_787_054_400_000;
const SYSTEM_MINUTE: i64 = 60_000;

fn system_doc_url(name: &str) -> String {
    format!("https://github.com/octo/widgets/blob/main/docs/{name}.md")
}

/// The file names one answer's `field` rows carry, in the order it gave them.
fn document_files(body: &Value, field: &str) -> Vec<String> {
    body[field]
        .as_array()
        .unwrap_or_else(|| panic!("no {field}: {body}"))
        .iter()
        .map(|row| {
            row["key"]
                .as_str()
                .expect("a key")
                .rsplit('/')
                .next()
                .expect("a file")
                .to_owned()
        })
        .collect()
}

/// The sync a client holding `body`'s cursor would ask for: its revision
/// and the classification digest that answer carried beside it.
fn sync_uri(body: &Value) -> String {
    format!(
        "/api/v1/documents?since_revision={}&classification_digest={}",
        body["revision"].as_u64().expect("a revision"),
        body["classification_digest"].as_str().expect("a digest")
    )
}

async fn get_ok(app: &axum::Router, uri: &str) -> Value {
    let (status, body) = call(app, "GET", uri, Some(READ_TOKEN), None).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    body
}

async fn post_ok(app: &axum::Router, uri: &str, body: Value) -> Value {
    let (status, answer) = call(app, "POST", uri, Some(WRITE_TOKEN), Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {answer}");
    answer
}

/// Bring `views` into the copy through the internal reader. That read
/// classes nothing on purpose, which is what keeps a title-only proof
/// honest: whatever hides a mention afterwards derived the thread from
/// the copy. Main alone won't do it either, since Main caches no replies,
/// so a fixture about a reply names its thread here.
async fn fill_document_views(
    state: &vibe_talk::state::AppState,
    clock: &testing::ManualClock,
    views: &[(&str, vibe_talk::threads::TimelineView, Option<&str>)],
) {
    clock.advance(SYSTEM_MINUTE);
    for (channel, view, thread) in views {
        let request = vibe_talk::threads::TimelineRequest {
            view: *view,
            thread_id: thread.map(str::to_owned),
            limit: 50,
            ..Default::default()
        };
        vibe_talk::ops::timeline(state, vibe_talk::auth::Scope::Write, channel, &request)
            .await
            .expect("the internal read answered");
    }
    filled(state).await;
}

/// The store holds no system row for any of `channels`, so classification
/// has to come from the copy rather than from a row an earlier read wrote.
async fn assert_no_system_rows(state: &vibe_talk::state::AppState, channels: &[&str]) {
    for channel in channels {
        let rows = state
            .store
            .system_threads(&ChannelId((*channel).to_owned()))
            .await
            .expect("reads");
        assert!(rows.is_empty(), "{channel} was classed already: {rows:?}");
    }
}

/// The fake GitHub behind the index the cache sink already folds into.
/// Replacing the service around a fresh index wouldn't rewire that sink,
/// and the fills would fold somewhere nobody reads.
fn documents_behind(state: &mut vibe_talk::state::AppState, github: &Arc<FakeGithub>) {
    let index = Arc::clone(&state.documents.index);
    state.documents = Arc::new(Service::new(index, github.clone(), 100, 1 << 20));
}

/// A configuration naming Ada as the owner. The fake numbers authors as
/// it meets them, so Ada has to speak first in any fixture using this.
fn owner_config() -> String {
    testing::config_toml() + "\n[owner]\nuser_ids = [\"2000000000000000001\"]\n"
}

/// What the poster records when it opens the weekly thread itself.
async fn record_own_weekly(
    state: &vibe_talk::state::AppState,
    channel: &ChannelId,
    thread: &str,
    root: &MessageId,
) {
    state
        .store
        .record_system_thread(
            channel,
            &vibe_talk::store::SystemThreadRecord {
                thread_id: thread.to_owned(),
                system: vibe_talk::system_threads::SystemThread {
                    kind: vibe_talk::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                    source: vibe_talk::system_threads::SOURCE_OWN_RECORD.to_owned(),
                },
                week: Some("2026-12-21".to_owned()),
                root_message_id: Some(root.clone()),
            },
        )
        .await
        .expect("the poster records its own root");
}

#[tokio::test]
async fn a_definition_answers_sources_arent_documents_until_the_owner_joins() {
    // `#3467`, whole. The unit is the mention, so one fixture has to
    // carry all three shapes at once: a document only the answer linked,
    // one the answer linked newest after ordinary conversation linked it
    // first, and one nobody but a person touched. The weekly thread
    // shares a channel with the ordinary document and not with the shared
    // one's real mention, because a scope whose only mention was
    // infrastructure claiming it anyway is a leak the global list can't
    // show. The root's fixed title is the only signal anywhere.
    use vibe_talk::threads::TimelineView::{Main, Thread};
    let write = testing::WRITE_CHANNEL;
    let (mut state, fake, _store) = testing::state_with_store_from_toml(&owner_config());
    let github = Arc::new(FakeGithub::default());
    for (name, unique) in [
        ("shared", "sharedword"),
        ("ordinary", "ordinaryword"),
        ("system", "envelopeword"),
    ] {
        github.put(
            &doc_key(name),
            &format!("# {name}\n\nquokkaword and {unique} in {name}\n"),
            "v1",
        );
    }
    documents_behind(&mut state, &github);
    let weekly = "3000000000000000001";
    let title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    // Ada first, or she isn't the owner the configuration named.
    fake.seed_at(
        &ChannelId(READ_CHANNEL.to_owned()),
        "Ada",
        &system_doc_url("shared"),
        SYSTEM_T0,
    );
    let channel = ChannelId(write.to_owned());
    fake.seed_at(
        &channel,
        "Ada",
        &system_doc_url("ordinary"),
        SYSTEM_T0 + 10 * SYSTEM_MINUTE,
    );
    let root = fake.seed_thread_at(
        &channel,
        "agent-bot",
        &title,
        weekly,
        true,
        None,
        Some(SYSTEM_T0 + 20 * SYSTEM_MINUTE),
    );
    fake.seed_thread_at(
        &channel,
        "agent-bot",
        &format!("Definition answer, from {}", system_doc_url("system")),
        weekly,
        false,
        Some(&root),
        Some(SYSTEM_T0 + 30 * SYSTEM_MINUTE),
    );
    // Newest of everything, and the only label the shared document has:
    // an order, a time or a name taken from this mention is each a way
    // of crediting the owner with reading he never did.
    fake.seed_thread_at(
        &channel,
        "agent-bot",
        &format!("[the envelope's label]({})", system_doc_url("shared")),
        weekly,
        false,
        Some(&root),
        Some(SYSTEM_T0 + 40 * SYSTEM_MINUTE),
    );
    let dir = testing::TempDir::new("documents-system");
    let clock = testing::ManualClock::at(SYSTEM_T0 + 60 * SYSTEM_MINUTE);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    fill_document_views(
        &state,
        &clock,
        &[
            (READ_CHANNEL, Main, None),
            (write, Main, None),
            (write, Thread, Some(weekly)),
        ],
    )
    .await;
    assert_no_system_rows(&state, &[READ_CHANNEL, write]).await;
    // The fold itself kept every link. Filtering there is the shortcut
    // this fixture's last stage exists to catch, so the guard says the
    // links really arrived before any surface is asked to hide them.
    assert_eq!(state.documents.index.len(), 3, "a fill lost a link");
    assert_eq!(
        state
            .documents
            .index
            .get(&doc_key("shared"))
            .expect("folded")
            .mentions
            .len(),
        2
    );
    let app = router(state.clone());

    let body = get_ok(&app, "/api/v1/documents?limit=100").await;
    assert_eq!(
        document_files(&body, "documents"),
        ["shared.md", "ordinary.md"],
        "the answer's source listed, or its newest mention ordered the list: {body}"
    );
    assert_eq!(body["total"], 2, "{body}");
    let shared = &body["documents"][0];
    assert_eq!(shared["mention_count"], 1, "{body}");
    assert_eq!(shared["first_mentioned_ms"], SYSTEM_T0, "{body}");
    assert_eq!(shared["last_mentioned_ms"], SYSTEM_T0, "{body}");
    assert_eq!(shared["mentions"][0]["channel_id"], READ_CHANNEL, "{body}");
    assert_eq!(
        shared["title"], "shared.md",
        "a label only the envelope wrote named the row: {body}"
    );
    let body = get_ok(
        &app,
        &format!("/api/v1/documents?limit=100&channel={write}"),
    )
    .await;
    assert_eq!(
        document_files(&body, "documents"),
        ["ordinary.md"],
        "the channel whose only shared mention was infrastructure claimed it: {body}"
    );
    assert_eq!(body["total"], 1, "{body}");
    assert_no_system_rows(&state, &[READ_CHANNEL, write]).await;

    // The recent batch chooses from what a reader may see, in both its
    // shapes. One place goes to the ordinary document, because the
    // newest mention anybody may see is its; the batch after it names
    // the shared one and nothing else, so no credentials went to a
    // document only infrastructure linked.
    let body = post_ok(
        &app,
        "/api/v1/documents/fetch-recent",
        serde_json::json!({ "wait": true, "limit": 1 }),
    )
    .await;
    assert_eq!(
        document_files(&body, "fetched"),
        ["ordinary.md"],
        "the batch spent its one place inside the weekly thread: {body}"
    );
    let body = post_ok(
        &app,
        "/api/v1/documents/fetch-recent",
        serde_json::json!({ "limit": 20 }),
    )
    .await;
    assert_eq!(
        document_files(&body, "attempts"),
        ["shared.md"],
        "the attempt list named infrastructure: {body}"
    );
    // Join the flight the batch queued, so the search below isn't racing it.
    let body = post_ok(
        &app,
        "/api/v1/documents/fetch",
        serde_json::json!({ "wait": true, "key": doc_key("shared") }),
    )
    .await;
    assert_eq!(document_files(&body, "fetched"), ["shared.md"], "{body}");
    assert_eq!(
        *github.fetches.lock().expect("lock"),
        2,
        "a batch fetched the answer's source behind its answer"
    );

    // An explicit fetch by key stands exactly as it was. Holding the copy
    // is what makes the search worth asking, since a copy nobody fetched
    // can't surface however the filter is written.
    let body = post_ok(
        &app,
        "/api/v1/documents/fetch",
        serde_json::json!({ "wait": true, "key": doc_key("system") }),
    )
    .await;
    assert_eq!(document_files(&body, "fetched"), ["system.md"], "{body}");
    let detail = get_ok(
        &app,
        &format!("/api/v1/documents/{}", encoded(&doc_key("system"))),
    )
    .await;
    assert!(
        detail["content"]
            .as_str()
            .expect("content")
            .contains("envelopeword"),
        "{detail}"
    );
    let body = get_ok(&app, "/api/v1/documents/search?q=quokkaword").await;
    assert_eq!(
        body["searched"], 2,
        "search examined a copy only the fold still holds: {body}"
    );
    let mut hits = document_files(&body, "hits");
    hits.sort();
    assert_eq!(hits, ["ordinary.md", "shared.md"], "{body}");
    let body = get_ok(&app, "/api/v1/documents/search?q=envelopeword").await;
    assert_eq!(body["searched"], 2, "{body}");
    assert!(
        document_files(&body, "hits").is_empty(),
        "the answer's source taught search its own words: {body}"
    );
    // Scoped, the shared copy neither hits nor counts: its mention in
    // this channel didn't survive, whatever the folded entry still says.
    let body = get_ok(
        &app,
        &format!("/api/v1/documents/search?q=quokkaword&channel={write}"),
    )
    .await;
    assert_eq!(body["searched"], 1, "{body}");
    assert_eq!(document_files(&body, "hits"), ["ordinary.md"], "{body}");

    // A cursor carrying only a revision resyncs whole. Classification
    // moves without the fold changing — this thread was classed from the
    // copy, after the fold last moved — so the server can't know whether
    // that client is keeping the hidden document, missing a surfaced
    // one, or holding the stripped row's old mentions. The whole answer
    // settles all three: everything visible, and the hidden key deleted.
    let revision = state.documents.index.revision();
    let body = get_ok(
        &app,
        &format!("/api/v1/documents?since_revision={revision}"),
    )
    .await;
    assert_eq!(body["revision"], revision, "{body}");
    assert_eq!(
        body["deleted"],
        serde_json::json!([doc_key("system")]),
        "{body}"
    );
    assert_eq!(
        document_files(&body, "changed"),
        ["shared.md", "ordinary.md"],
        "the sync left the stripped row as the page held it: {body}"
    );
    assert_eq!(body["changed"][0]["mention_count"], 1, "{body}");
    assert_eq!(body["changed"][0]["last_mentioned_ms"], SYSTEM_T0, "{body}");
    assert_eq!(body["total"], 2, "{body}");
    // The cursor that answer carried does describe this classification,
    // so the next sync has nothing to say. Without that, every sync
    // would be a whole resync wearing a cursor.
    let hidden_cursor = sync_uri(&body);
    let body = get_ok(&app, &hidden_cursor).await;
    assert!(
        document_files(&body, "changed").is_empty()
            && body["deleted"].as_array().expect("deleted").is_empty(),
        "a matching digest still resynced whole: {body}"
    );
    assert_eq!(body["total"], 2, "{body}");

    // The owner joins the thread, and everything comes back. This stage
    // is the one that catches filtering in the fold: a link refused there
    // could never return, however ordinary the thread later became.
    fake.seed_thread_at(
        &channel,
        "Ada",
        "Thanks, that definition works for me.",
        weekly,
        false,
        Some(&root),
        Some(SYSTEM_T0 + 50 * SYSTEM_MINUTE),
    );
    fill_document_views(&state, &clock, &[(write, Thread, Some(weekly))]).await;
    let body = get_ok(&app, "/api/v1/documents?limit=100").await;
    assert_eq!(
        document_files(&body, "documents"),
        ["ordinary.md", "system.md", "shared.md"],
        "the owner's reply didn't bring the thread's documents back: {body}"
    );
    assert_eq!(body["total"], 3, "{body}");
    let shared = &body["documents"][2];
    assert_eq!(shared["mention_count"], 2, "{body}");
    assert_eq!(
        shared["last_mentioned_ms"],
        SYSTEM_T0 + 40 * SYSTEM_MINUTE,
        "{body}"
    );
    assert_eq!(body["documents"][1]["mention_count"], 1, "{body}");
    // The copy search couldn't see is ordinary evidence now, and a sync
    // from the cursor captured while the thread was hidden brings
    // everything back. The fold never moved for the owner's reply, so
    // the digest is the only part of that cursor that can know.
    let body = get_ok(&app, "/api/v1/documents/search?q=envelopeword").await;
    assert_eq!(body["searched"], 3, "{body}");
    assert_eq!(document_files(&body, "hits"), ["system.md"], "{body}");
    let body = get_ok(&app, &hidden_cursor).await;
    let mut changed = document_files(&body, "changed");
    changed.sort();
    assert_eq!(changed, ["ordinary.md", "shared.md", "system.md"], "{body}");
    assert!(
        body["deleted"].as_array().expect("deleted").is_empty(),
        "{body}"
    );
    assert_eq!(body["total"], 3, "{body}");
}

#[tokio::test]
async fn a_threadless_root_still_takes_its_answers_documents_with_it() {
    // `#3467` over `#3470`'s central Discord shape. Discord gives a
    // top-level message no thread record until a thread exists, and the
    // copy can still hold it that way beside replies naming both their
    // thread and their root. The fold knows the reply's thread and
    // nothing about the root, so the copy's join is the only thing that
    // can class the mention.
    use vibe_talk::threads::TimelineView::{Main, Thread};
    let write = testing::WRITE_CHANNEL;
    let (mut state, fake, _store) = testing::state_with_store();
    let github = Arc::new(FakeGithub::default());
    documents_behind(&mut state, &github);
    let channel = ChannelId(write.to_owned());
    let weekly = "3000000000000000001";
    let title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    fake.seed_at(&channel, "Ada", &system_doc_url("ordinary"), SYSTEM_T0);
    let root = fake.seed_at(
        &channel,
        "agent-bot",
        &title,
        SYSTEM_T0 + 10 * SYSTEM_MINUTE,
    );
    let answer = fake.seed_thread_at(
        &channel,
        "agent-bot",
        &format!("Definition answer, from {}", system_doc_url("system")),
        weekly,
        false,
        Some(&root),
        Some(SYSTEM_T0 + 20 * SYSTEM_MINUTE),
    );
    let dir = testing::TempDir::new("documents-threadless");
    let clock = testing::ManualClock::at(SYSTEM_T0 + 60 * SYSTEM_MINUTE);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    fill_document_views(
        &state,
        &clock,
        &[(write, Main, None), (write, Thread, Some(weekly))],
    )
    .await;
    assert_no_system_rows(&state, &[write]).await;
    // The shape, proved from the copy rather than assumed from the seeds.
    let held_root = state
        .message_cache
        .held_message(&channel, &root)
        .await
        .expect("the copy holds the root");
    assert!(
        held_root.thread.is_none(),
        "the fixture's root gained a thread: {held_root:?}"
    );
    let held_answer = state
        .message_cache
        .held_message(&channel, &answer)
        .await
        .expect("the copy holds the answer");
    assert_eq!(
        held_answer.thread.as_ref().map(|thread| (
            thread.id.as_str(),
            thread.root_message_id.clone(),
            thread.is_root
        )),
        Some((weekly, Some(root.clone()), false)),
        "{held_answer:?}"
    );
    assert_eq!(state.documents.index.len(), 2, "a fill lost a link");

    let app = router(state.clone());
    let body = get_ok(&app, "/api/v1/documents?limit=100").await;
    assert_eq!(
        document_files(&body, "documents"),
        ["ordinary.md"],
        "the joined thread's answer still made a document: {body}"
    );
    assert_eq!(body["total"], 1, "{body}");
    assert_no_system_rows(&state, &[write]).await;
}

#[tokio::test]
async fn a_forum_name_takes_the_roots_own_link_and_hashtag_with_it() {
    // `#3467`. Discord names a forum thread apart from its first message,
    // and that first message is where a root mention lives: the fold
    // records no thread for any root, so nothing in the entry itself
    // places this link. The name the copy kept, and the root id beside
    // it, have to do the whole job. A hashtag rides in the same root,
    // since the label scan excludes by the same classification and an
    // unanswered-looking root is exactly where its SQL could part ways
    // with layout.
    use vibe_talk::chat::ChatClient as _;
    use vibe_talk::threads::TimelineView::{Main, Thread, Threads};
    let write = testing::WRITE_CHANNEL;
    let (mut state, fake, _store) = testing::state_with_store();
    let github = Arc::new(FakeGithub::default());
    documents_behind(&mut state, &github);
    let channel = ChannelId(write.to_owned());
    let dir = testing::TempDir::new("documents-forum");
    let clock = testing::ManualClock::at(SYSTEM_T0 + 60 * SYSTEM_MINUTE);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    fake.mark_thread_container(&channel);
    let ordinary_root = fake.seed_thread_at(
        &channel,
        "Ada",
        &format!("ordinary work #kvm {}", system_doc_url("ordinary")),
        "9001",
        true,
        None,
        Some(SYSTEM_T0),
    );
    let weekly_title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    let rooted = fake
        .open_thread(
            &channel,
            &weekly_title,
            &format!(
                "what does a widget mean? #forumenvelope {}",
                system_doc_url("system")
            ),
            None,
        )
        .await
        .expect("the forum opens it");
    let root = rooted.id.clone();
    let weekly = root.0.clone();
    fake.seed_thread_at(
        &channel,
        "agent-bot",
        "Definition answer: a gate is the validation run.",
        &weekly,
        false,
        Some(&root),
        None,
    );
    fake.seed_thread_at(
        &channel,
        "Ada",
        "an ordinary reply",
        "9001",
        false,
        Some(&ordinary_root),
        None,
    );
    fill_document_views(
        &state,
        &clock,
        &[
            (write, Threads, None),
            (write, Main, None),
            (write, Thread, Some(&weekly)),
            (write, Thread, Some("9001")),
        ],
    )
    .await;
    assert_no_system_rows(&state, &[write]).await;
    // Guards: the copy holds a root whose own words class nothing, and
    // the fold placed its link in no thread at all.
    let held = state
        .message_cache
        .held_message(&channel, &root)
        .await
        .expect("the copy holds the forum root");
    assert!(
        held.content.contains("what does a widget mean?"),
        "{held:?}"
    );
    let folded = state
        .documents
        .index
        .get(&doc_key("system"))
        .expect("the fill folded the root's link");
    assert_eq!(folded.mentions.len(), 1, "{folded:?}");
    assert_eq!(folded.mentions[0].message_id, root.0, "{folded:?}");
    assert_eq!(
        folded.mentions[0].thread_id, None,
        "the fold placed a root in a thread: {folded:?}"
    );

    let app = router(state.clone());
    let body = get_ok(&app, "/api/v1/documents?limit=100").await;
    assert_eq!(
        document_files(&body, "documents"),
        ["ordinary.md"],
        "the forum name didn't take the root's link: {body}"
    );
    assert_eq!(body["total"], 1, "{body}");
    let body = get_ok(&app, "/api/v1/labels").await;
    let labels: Vec<(&str, u64)> = body["labels"]
        .as_array()
        .expect("labels")
        .iter()
        .map(|row| {
            (
                row["name"].as_str().expect("a name"),
                row["count"].as_u64().expect("a count"),
            )
        })
        .collect();
    assert_eq!(
        labels,
        [("kvm", 1)],
        "the root's hashtag counted, or the ordinary one didn't: {body}"
    );
    assert_no_system_rows(&state, &[write]).await;
}

#[tokio::test]
async fn a_cold_cache_answers_from_the_own_record_and_the_fold_alone() {
    // `#3467` with no message cache at all: a restart that kept its fold
    // and its store, and lost or never had a copy. Nothing can place a
    // message here, so the row the poster recorded and the ids the fold
    // itself holds are the whole classification — the root by its own
    // id, since a root mention names no thread, and the reply by the
    // thread the fold recorded. A document nothing mentions stands
    // beside them, because an entry the fetch route admitted isn't
    // infrastructure either.
    let write = testing::WRITE_CHANNEL;
    let dir = testing::TempDir::new("documents-cold");
    let path = dir.path().join("documents.json");
    {
        let index = Index::load(Vec::new(), path.clone()).expect("a fresh fold");
        index.apply_message(
            write,
            "ordinary-message",
            Some(SYSTEM_T0),
            "Ada",
            None,
            &system_doc_url("ordinary"),
        );
        index.apply_message(
            write,
            "weekly-root",
            Some(SYSTEM_T0 + 10 * SYSTEM_MINUTE),
            "vibe-talk",
            None,
            &format!(
                "this week's definitions, from {}",
                system_doc_url("rootdoc")
            ),
        );
        index.apply_message(
            write,
            "weekly-answer",
            Some(SYSTEM_T0 + 20 * SYSTEM_MINUTE),
            "agent-bot",
            Some("weekly-thread"),
            &format!("Definition answer, from {}", system_doc_url("system")),
        );
        assert!(
            index.register_key(&doc_key("unmentioned")).is_some(),
            "the key didn't register"
        );
    }
    let (mut state, _fake, _store) = testing::state_with_store();
    assert!(state.message_cache.cache().is_none(), "a cache stood open");
    let github = Arc::new(FakeGithub::default());
    for (name, unique) in [
        ("ordinary", "ordinaryword"),
        ("unmentioned", "unmentionedword"),
        ("rootdoc", "rootword"),
        ("system", "envelopeword"),
    ] {
        github.put(
            &doc_key(name),
            &format!("# {name}\n\nquokkaword and {unique} in {name}\n"),
            "v1",
        );
    }
    let index = Arc::new(Index::load(Vec::new(), path).expect("the fold reloads"));
    assert_eq!(index.len(), 4, "the reloaded fold lost an entry");
    state.documents = Arc::new(Service::new(index, github.clone(), 100, 1 << 20));
    record_own_weekly(
        &state,
        &ChannelId(write.to_owned()),
        "weekly-thread",
        &MessageId("weekly-root".to_owned()),
    )
    .await;
    let app = router(state.clone());

    let body = get_ok(&app, "/api/v1/documents?limit=100").await;
    assert_eq!(
        document_files(&body, "documents"),
        ["unmentioned.md", "ordinary.md"],
        "the own record didn't take the root and the reply, or it took more: {body}"
    );
    assert_eq!(body["total"], 2, "{body}");
    assert_eq!(body["documents"][0]["mention_count"], 0, "{body}");
    // A sync from a revision-only cursor deletes both hidden keys, the
    // root's included, where trusting that revision would leave them
    // standing on a client that had ever been sent them.
    let revision = state.documents.index.revision();
    let body = get_ok(
        &app,
        &format!("/api/v1/documents?since_revision={revision}"),
    )
    .await;
    let mut deleted: Vec<String> = body["deleted"]
        .as_array()
        .expect("deleted")
        .iter()
        .map(|key| key.as_str().expect("a key").to_owned())
        .collect();
    deleted.sort();
    assert_eq!(deleted, [doc_key("rootdoc"), doc_key("system")], "{body}");
    assert_eq!(body["total"], 2, "{body}");

    // The batch takes what stands, mention-less entry included, and
    // spends nothing on either hidden document.
    let body = post_ok(
        &app,
        "/api/v1/documents/fetch-recent",
        serde_json::json!({ "wait": true, "limit": 20 }),
    )
    .await;
    assert_eq!(
        document_files(&body, "fetched"),
        ["ordinary.md", "unmentioned.md"],
        "{body}"
    );
    assert_eq!(*github.fetches.lock().expect("lock"), 2);
    // Explicit fetches still hold both copies, and search still won't
    // examine them: the row alone decides it, with no copy to ask.
    for name in ["rootdoc", "system"] {
        let body = post_ok(
            &app,
            "/api/v1/documents/fetch",
            serde_json::json!({ "wait": true, "key": doc_key(name) }),
        )
        .await;
        assert_eq!(
            document_files(&body, "fetched"),
            [format!("{name}.md")],
            "{body}"
        );
    }
    let body = get_ok(&app, "/api/v1/documents/search?q=quokkaword").await;
    assert_eq!(body["searched"], 2, "{body}");
    let mut hits = document_files(&body, "hits");
    hits.sort();
    assert_eq!(hits, ["ordinary.md", "unmentioned.md"], "{body}");
    for word in ["rootword", "envelopeword"] {
        let body = get_ok(&app, &format!("/api/v1/documents/search?q={word}")).await;
        assert_eq!(body["searched"], 2, "{body}");
        assert!(document_files(&body, "hits").is_empty(), "{word}: {body}");
    }
}

#[tokio::test]
async fn a_thread_renamed_away_from_the_weekly_title_syncs_its_document_back() {
    // `#3467` cold review, the classification move no fixture made: out
    // of the classed set altogether. Reconciling the keys classed now
    // handles a title arriving and the owner joining, but a renamed
    // forum thread leaves nothing classed to reconcile, so the list
    // brought its document back while a sync from the hidden revision
    // never mentioned it — one document locally against a stated total
    // of two. The document is linked only by the root, whose own words
    // class nothing, and only the Threads list is re-read after the
    // rename, because that's where a forum name lives.
    use vibe_talk::chat::ChatClient as _;
    use vibe_talk::threads::TimelineView::{Main, Thread, Threads};
    let write = testing::WRITE_CHANNEL;
    let (mut state, fake, _store) = testing::state_with_store();
    let github = Arc::new(FakeGithub::default());
    documents_behind(&mut state, &github);
    let channel = ChannelId(write.to_owned());
    let dir = testing::TempDir::new("documents-forum-rename");
    let clock = testing::ManualClock::at(SYSTEM_T0 + 60 * SYSTEM_MINUTE);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    fake.mark_thread_container(&channel);
    fake.seed_thread_at(
        &channel,
        "Ada",
        &format!("ordinary work {}", system_doc_url("ordinary")),
        "9001",
        true,
        None,
        Some(SYSTEM_T0),
    );
    let title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    let rooted = fake
        .open_thread(
            &channel,
            &title,
            &format!("what does a widget mean? {}", system_doc_url("system")),
            None,
        )
        .await
        .expect("the forum opens it");
    let weekly = rooted.id.0.clone();
    fake.seed_thread_at(
        &channel,
        "agent-bot",
        "Definition answer: a gate is the validation run.",
        &weekly,
        false,
        Some(&rooted.id),
        None,
    );
    fill_document_views(
        &state,
        &clock,
        &[
            (write, Threads, None),
            (write, Main, None),
            (write, Thread, Some(&weekly)),
            (write, Thread, Some("9001")),
        ],
    )
    .await;
    assert_no_system_rows(&state, &[write]).await;
    assert_eq!(state.documents.index.len(), 2, "a fill lost a link");
    let app = router(state.clone());

    let hidden = get_ok(&app, "/api/v1/documents?limit=100").await;
    assert_eq!(
        document_files(&hidden, "documents"),
        ["ordinary.md"],
        "{hidden}"
    );
    assert_eq!(hidden["total"], 1, "{hidden}");
    let hidden_cursor = sync_uri(&hidden);
    let body = get_ok(&app, &hidden_cursor).await;
    assert!(
        document_files(&body, "changed").is_empty()
            && body["deleted"].as_array().expect("deleted").is_empty(),
        "a matching digest resynced whole: {body}"
    );

    fake.rename_thread(&weekly, "weekly notes, renamed");
    fill_document_views(&state, &clock, &[(write, Threads, None)]).await;
    assert_no_system_rows(&state, &[write]).await;
    let body = get_ok(&app, "/api/v1/documents?limit=100").await;
    assert_eq!(body["total"], 2, "the rename didn't bring it back: {body}");
    assert_ne!(
        body["classification_digest"], hidden["classification_digest"],
        "the digest didn't move when the thread left the classed set: {body}"
    );

    // The sync the review drove: from the hidden cursor, with the fold
    // itself unmoved by a rename.
    let body = get_ok(&app, &hidden_cursor).await;
    let mut changed = document_files(&body, "changed");
    changed.sort();
    assert_eq!(
        changed,
        ["ordinary.md", "system.md"],
        "yesterday's classed key never came back: {body}"
    );
    assert!(
        body["deleted"].as_array().expect("deleted").is_empty(),
        "{body}"
    );
    assert_eq!(body["total"], 2, "{body}");
    assert_eq!(body["truncated"], false, "{body}");

    // Ordinary fold work after that still syncs as one changed key. A
    // digest over every entry would move for a new ordinary document
    // and make every sync a whole resync, which is the price this
    // fixture exists to refuse.
    let cursor = sync_uri(&body);
    fake.seed_thread_at(
        &channel,
        "Ada",
        &format!("later work {}", system_doc_url("later")),
        "9002",
        true,
        None,
        Some(SYSTEM_T0 + 90 * SYSTEM_MINUTE),
    );
    // Its thread alone, since re-reading Main re-folds every root in it
    // and the log would rightly name them all.
    fill_document_views(&state, &clock, &[(write, Thread, Some("9002"))]).await;
    let body = get_ok(&app, &cursor).await;
    assert_eq!(
        document_files(&body, "changed"),
        ["later.md"],
        "an ordinary document resynced the whole copy: {body}"
    );
    assert!(
        body["deleted"].as_array().expect("deleted").is_empty(),
        "{body}"
    );
    assert_eq!(body["total"], 3, "{body}");
}
