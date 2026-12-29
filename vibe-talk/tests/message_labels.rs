//! `#2279 vibe-talk-post-facto-labels` (owner requests 380, 382): a label added to a message
//! from its menu, after the fact, through the REAL router with the page's exact requests. Only
//! the external upstream (a loopback Slack fake) is stubbed, never the route under test.
//!
//! One label set: a menu-added `#kvm` is the typed `#kvm`'s label in the served message, the
//! `label:` search, the labels browse and its counts; a plain name rides beside; thread replies
//! are labelled by their own ids; every change goes out as a `labels` stream event; nothing is
//! ever sent to the chat provider.

use crate::slack_fake;

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::{json, Value};
use tower::ServiceExt as _;
use vibe_talk::providers::ChatRouter;
use vibe_talk::state::AppState;
use vibe_talk::testing::{self, ManualClock, TempDir, READ_TOKEN, WRITE_TOKEN};

const SLACK: &str = "slack";
const CH: &str = "C0000MAIN1";
/// A failure guard only: every wait below is for a condition, and passes as soon as it holds.
const GUARD: Duration = Duration::from_secs(120);

async fn send(
    state: &AppState,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"));
    let request = match body {
        Some(json) => builder
            .header("content-type", "application/json")
            .body(Body::from(json.to_string()))
            .expect("request"),
        None => builder.body(Body::empty()).expect("request"),
    };
    let response = vibe_talk::http::router(state.clone())
        .oneshot(request)
        .await
        .expect("the router answers");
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

async fn ok(state: &AppState, method: &str, uri: &str, body: Option<Value>) -> Value {
    let (status, answer) = send(state, method, uri, WRITE_TOKEN, body).await;
    assert_eq!(status, StatusCode::OK, "{method} {uri}: {answer}");
    answer
}

async fn settled(state: &AppState) {
    assert!(state.message_cache.shadow_settled(GUARD).await);
    if let Some(cache) = state.message_cache.cache() {
        assert!(cache.quiesce_blocking(GUARD), "the writer caught up");
    }
}

/// A decoupled fill finished (`#3204`, as `message_cache_serve`'s
/// `filled`): its behind reads ended and the writer caught up, and
/// neither a landed page nor a spent refresh schedule is left behind.
async fn filled(state: &AppState) {
    tokio::time::timeout(GUARD, async {
        while state.message_cache.any_refresh_running() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the behind reads finished");
    settled(state).await;
    state.landed.age(Duration::from_secs(3600));
    state.refresh_schedule.age(Duration::from_secs(3600));
}

/// The page's exact label write: `PUT`/`DELETE` with `{"name": ...}` (`web/src/view/channel/labelpicker.ts`).
fn label_uri(message: &str) -> String {
    format!("/api/v1/channels/{CH}/message-labels/{message}")
}

fn search_uri(query: &str) -> String {
    let encoded: String = query
        .bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            other => format!("%{other:02X}"),
        })
        .collect();
    format!("/api/v1/channels/{CH}/search?q={encoded}&tz=UTC")
}

fn hit_ids(body: &Value) -> Vec<String> {
    body["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .map(|m| m["id"].as_str().expect("id").to_owned())
        .collect()
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|list| {
            list.iter()
                .map(|one| one.as_str().expect("a string").to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// The served message `id` from a timeline answer.
fn served<'a>(body: &'a Value, id: &str) -> &'a Value {
    body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|m| m["id"] == id)
        .unwrap_or_else(|| panic!("{id} not served: {body}"))
}

/// Read SSE frames until one carries `needle`, or fail at the guard.
async fn read_until(body: &mut Body, needle: &str) -> String {
    let mut text = String::new();
    while !text.contains(needle) {
        let frame = tokio::time::timeout(GUARD, body.frame())
            .await
            .unwrap_or_else(|_| panic!("no {needle:?} on the stream; so far: {text:?}"))
            .expect("the stream ended")
            .expect("the frame is readable");
        if let Some(data) = frame.data_ref() {
            text.push_str(&String::from_utf8_lossy(data));
        }
    }
    text
}

async fn open_stream(state: &AppState, uri: &str) -> Body {
    let request = Request::builder()
        .method("GET")
        .uri(uri)
        .header("authorization", format!("Bearer {READ_TOKEN}"))
        .body(Body::empty())
        .expect("request");
    let response = vibe_talk::http::router(state.clone())
        .oneshot(request)
        .await
        .expect("the router answers");
    assert_eq!(response.status(), StatusCode::OK);
    response.into_body()
}

/// Any Slack Web API method that writes, by the methods the client could call.
fn writes_upstream(method: &str) -> bool {
    [
        "chat.postMessage",
        "chat.update",
        "chat.delete",
        "pins.",
        "reactions.add",
        "reactions.remove",
        "stars.",
        "bookmarks.",
        "conversations.mark",
    ]
    .iter()
    .any(|prefix| method.starts_with(prefix))
}

struct Deployment {
    state: AppState,
    fake: slack_fake::Fake,
    /// The thread's id as a thread read names it (its root's ts).
    thread: String,
    /// Message ids as the server serves them, by text.
    ids: std::collections::HashMap<String, String>,
    _dir: TempDir,
}

impl Deployment {
    fn id(&self, text: &str) -> String {
        self.ids
            .get(text)
            .unwrap_or_else(|| panic!("no message {text:?}: {:?}", self.ids))
            .clone()
    }
}

/// A Slack channel of four messages (one typed `#kvm`, one a thread root with a reply), read
/// into a serving cache through the server's own routes.
async fn deployment(tag: &str) -> Deployment {
    let mut fixture = slack_fake::FakeState::default();
    let texts = [
        "plain words",
        "fixed it #kvm",
        "thread root here",
        "last one",
    ];
    let mut history: Vec<Value> = texts
        .iter()
        .enumerate()
        .map(|(n, text)| {
            slack_fake::profiled(
                &slack_fake::ts(i64::try_from(n).expect("small") * 60, 0),
                "UADA00001",
                "Ada",
                text,
            )
        })
        .collect();
    let root = slack_fake::ts(120, 0);
    let reply = slack_fake::ts(130, 0);
    slack_fake::thread(
        &mut fixture,
        CH,
        &mut history[2],
        &[(reply.clone(), "a reply in the thread".to_owned())],
    );
    fixture.history.insert(CH.to_owned(), history);
    let fake = slack_fake::Fake::start(fixture, 10).await;
    let dir = TempDir::new(tag);
    let clock = ManualClock::at((slack_fake::BASE_SECS + 3_600) * 1_000);
    let text = format!(
        r#"
[auth]
read_token = "{READ_TOKEN}"
write_token = "{WRITE_TOKEN}"

[[providers]]
key = "{SLACK}"
kind = "slack"
api_base = "{base}"
token = "{token}"

[[channels]]
id = "{CH}"
label = "team"
writable = true
"#,
        base = fake.base,
        token = slack_fake::TOKEN,
    );
    let (mut state, _discord, _store) = testing::state_with_store_from_toml(&text);
    let router = ChatRouter::from_config(&state.config).expect("providers build");
    state.replace_providers(Arc::new(router));
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    // Untagged timeline reads answer the held copy (here a dated empty
    // page) at once and read behind it (`#3204`): start both fills,
    // let them land, then take the ids from the copy.
    let main_uri = format!("/api/v1/channels/{CH}/timeline?view=main&limit=50");
    let thread_uri =
        format!("/api/v1/channels/{CH}/timeline?view=thread&thread_id={root}&limit=50");
    ok(&state, "GET", &main_uri, None).await;
    ok(&state, "GET", &thread_uri, None).await;
    filled(&state).await;
    let main = ok(&state, "GET", &main_uri, None).await;
    let thread = ok(&state, "GET", &thread_uri, None).await;
    let mut ids = std::collections::HashMap::new();
    for body in [&main, &thread] {
        for message in body["messages"].as_array().expect("messages") {
            ids.insert(
                message["content"].as_str().expect("text").to_owned(),
                message["id"].as_str().expect("id").to_owned(),
            );
        }
    }
    let _ = reply;
    filled(&state).await;
    Deployment {
        state,
        fake,
        thread: root,
        ids,
        _dir: dir,
    }
}

#[tokio::test]
async fn a_menu_label_is_the_typed_label_everywhere_and_comes_off_again() {
    let d = deployment("labels-post-facto").await;
    let state = &d.state;
    let plain_id = d.id("plain words");
    let typed_id = d.id("fixed it #kvm");
    let mut stream = open_stream(state, &format!("/api/v1/channels/{CH}/stream")).await;
    let mut all = open_stream(state, "/api/v1/live/stream").await;
    let requests_before = d.fake.with(|s| s.requests.len());

    // Add `#KVM` to a message whose text has no hashtag: the answer carries the merged state,
    // derived from the server's copy, and the name as normalized.
    let added = ok(
        state,
        "PUT",
        &label_uri(&plain_id),
        Some(json!({"name": "#KVM"})),
    )
    .await;
    assert_eq!(added["name"], "#kvm", "{added}");
    assert_eq!(added["changed"], true);
    assert_eq!(strings(&added["event"]["labels"]), ["kvm"], "{added}");
    assert_eq!(strings(&added["event"]["manual_labels"]), ["#kvm"]);
    assert_eq!(added["event"]["derived"], true);

    // Both streams carry the change as a `labels` event naming the message, with no cursor.
    for body in [&mut stream, &mut all] {
        let text = read_until(body, "event: labels").await;
        let frame = text
            .split("\n\n")
            .find(|frame| frame.contains("event: labels"))
            .expect("the labels frame");
        assert!(frame.contains(&plain_id), "{frame}");
        assert!(
            !frame.contains("\nid:") && !frame.starts_with("id:"),
            "{frame}"
        );
    }

    // A plain label beside it.
    let plain = ok(
        state,
        "PUT",
        &label_uri(&plain_id),
        Some(json!({"name": "  Merge   Queue "})),
    )
    .await;
    assert_eq!(plain["name"], "merge queue");
    assert_eq!(strings(&plain["event"]["plain_labels"]), ["merge queue"]);

    // The served message: one label set, typed and menu labels merged at serve time.
    let timeline = ok(
        state,
        "GET",
        &format!("/api/v1/channels/{CH}/timeline?view=main&limit=50"),
        None,
    )
    .await;
    // Every read says where the menu labels are, so a page that missed the event catches up.
    assert!(
        timeline["labels_revision"].as_i64().is_some_and(|r| r > 0),
        "{timeline}"
    );
    let page = ok(
        state,
        "GET",
        &format!("/api/v1/channels/{CH}/page?limit=50"),
        None,
    )
    .await;
    assert_eq!(
        page["labels_revision"], timeline["labels_revision"],
        "{page}"
    );
    // ...and the channel's complete list names the message, with the labels as served.
    let list = ok(
        state,
        "GET",
        &format!("/api/v1/channels/{CH}/message-labels"),
        None,
    )
    .await;
    assert_eq!(
        list["messages"][0]["message_id"],
        plain_id.as_str(),
        "{list}"
    );
    assert_eq!(
        strings(&list["messages"][0]["plain_labels"]),
        ["merge queue"]
    );
    let message = served(&timeline, &plain_id);
    assert_eq!(strings(&message["labels"]), ["kvm"], "{message}");
    assert_eq!(strings(&message["plain_labels"]), ["merge queue"]);
    assert_eq!(strings(&message["manual_labels"]), ["#kvm", "merge queue"]);
    let typed = served(&timeline, &typed_id);
    assert_eq!(strings(&typed["labels"]), ["kvm"]);
    assert!(typed.get("manual_labels").is_none(), "{typed}");

    // Search: the explicit form finds the typed and the menu-added `#kvm` alike, the bare
    // form too (older links), and the phrase form finds the plain label.
    let both = ok(state, "GET", &search_uri("label:#kvm"), None).await;
    let mut found = hit_ids(&both);
    found.sort();
    assert_eq!(found, [plain_id.clone(), typed_id.clone()], "{both}");
    let bare = ok(state, "GET", &search_uri("label:kvm"), None).await;
    assert_eq!(hit_ids(&bare).len(), 2, "{bare}");
    let phrase = ok(state, "GET", &search_uri("label:\"merge queue\""), None).await;
    assert_eq!(
        hit_ids(&phrase),
        std::slice::from_ref(&plain_id),
        "{phrase}"
    );

    // The browse: `kvm` counted once per message (2), the plain label in its own list.
    let browse = ok(state, "GET", "/api/v1/labels", None).await;
    let kvm = browse["labels"]
        .as_array()
        .expect("labels")
        .iter()
        .find(|entry| entry["name"] == "kvm")
        .unwrap_or_else(|| panic!("kvm listed: {browse}"));
    assert_eq!(kvm["count"], 2, "{browse}");
    assert_eq!(browse["plain"][0]["name"], "merge queue", "{browse}");
    assert_eq!(browse["plain"][0]["count"], 1);

    // Adding the typed message's own `#kvm` from the menu changes nothing a reader sees, and
    // removing it says the text carries it.
    ok(
        state,
        "PUT",
        &label_uri(&typed_id),
        Some(json!({"name": "#kvm"})),
    )
    .await;
    let kept = ok(
        state,
        "DELETE",
        &label_uri(&typed_id),
        Some(json!({"name": "#kvm"})),
    )
    .await;
    assert_eq!(kept["text_derived"], true, "{kept}");
    assert_eq!(strings(&kept["event"]["labels"]), ["kvm"]);

    // Remove the menu `#kvm`: gone from that message, the typed one stands.
    let removed = ok(
        state,
        "DELETE",
        &label_uri(&plain_id),
        Some(json!({"name": "#kvm"})),
    )
    .await;
    assert_eq!(removed["changed"], true);
    assert!(strings(&removed["event"]["labels"]).is_empty(), "{removed}");
    let after = ok(state, "GET", &search_uri("label:#kvm"), None).await;
    assert_eq!(hit_ids(&after), std::slice::from_ref(&typed_id), "{after}");

    // Server-local: not one write reached the chat provider at any point.
    let requests = d.fake.with(|s| s.requests.clone());
    assert!(requests.len() >= requests_before);
    let wrote: Vec<&String> = requests
        .iter()
        .map(|(method, _)| method)
        .filter(|method| writes_upstream(method))
        .collect();
    assert!(wrote.is_empty(), "a label reached the provider: {wrote:?}");
}

#[tokio::test]
async fn a_thread_reply_is_labelled_by_its_own_id_and_names_are_checked() {
    let d = deployment("labels-thread-reply").await;
    let state = &d.state;
    let reply = d.id("a reply in the thread");
    let root = d.id("thread root here");
    let added = ok(
        state,
        "PUT",
        &label_uri(&reply),
        Some(json!({"name": "#followup"})),
    )
    .await;
    assert_eq!(strings(&added["event"]["labels"]), ["followup"], "{added}");
    assert_eq!(
        added["event"]["derived"], true,
        "the reply's text is held: {added}"
    );

    // The thread read serves the label on the reply, not on its root.
    let thread = ok(
        state,
        "GET",
        &format!(
            "/api/v1/channels/{CH}/timeline?view=thread&thread_id={}&limit=50",
            d.thread
        ),
        None,
    )
    .await;
    assert_eq!(strings(&served(&thread, &reply)["labels"]), ["followup"]);
    assert!(served(&thread, &root).get("labels").is_none(), "{thread}");
    let found = ok(state, "GET", &search_uri("label:#followup"), None).await;
    assert_eq!(hit_ids(&found), std::slice::from_ref(&reply), "{found}");

    // The channel scopes the id: another channel is refused, not a second label.
    let (status, refused) = send(
        state,
        "PUT",
        &format!("/api/v1/channels/C0000OTHER/message-labels/{reply}"),
        WRITE_TOKEN,
        Some(json!({"name": "#followup"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{refused}");

    // Names the normalizer refuses, with the reason; the read token may not write.
    for name in ["#1abc", "#pinned", "pinned", "auto:x", ""] {
        let (status, refused) = send(
            state,
            "PUT",
            &label_uri(&reply),
            WRITE_TOKEN,
            Some(json!({"name": name})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name:?}: {refused}");
    }
    let (status, _) = send(
        state,
        "PUT",
        &label_uri(&reply),
        READ_TOKEN,
        Some(json!({"name": "#x"})),
    )
    .await;
    assert!(
        status.is_client_error(),
        "the read token must not label: {status}"
    );
}

// --- `#3467`: infrastructure counts toward no label ----------------------
//
// These fixtures are Discord, where the Slack deployment above can't
// easily put a fixed title beside an owner. The copy fills through
// `ops::timeline`, which records nothing, and the menu labels go on
// through the page's real `PUT` route. Every absence stands beside an
// ordinary count of the same kind, because `ops::labels` swallows a
// scan refusal: a browse that scanned nothing at all would otherwise
// read exactly like a browse that excluded everything it should.

const SYSTEM_T0: i64 = 1_787_054_400_000;
const SYSTEM_MINUTE: i64 = 60_000;
const WEEKLY: &str = "3000000000000000001";

struct SystemLabels {
    state: AppState,
    fake: Arc<vibe_talk::discord::fake::FakeDiscord>,
    clock: Arc<ManualClock>,
    root: vibe_talk::model::MessageId,
    answer: vibe_talk::model::MessageId,
    control: vibe_talk::model::MessageId,
    _dir: TempDir,
}

impl SystemLabels {
    fn channel(&self) -> vibe_talk::model::ChannelId {
        vibe_talk::model::ChannelId(testing::WRITE_CHANNEL.to_owned())
    }

    /// Bring Main and the weekly thread into the copy. Main alone caches
    /// no replies, and an internal read classes nothing, so the tally
    /// derives the thread from the copy or from a store row a test
    /// recorded on purpose.
    async fn fill(&self) {
        use vibe_talk::threads::TimelineView::{Main, Thread};
        self.clock.advance(SYSTEM_MINUTE);
        for (view, thread) in [(Main, None), (Thread, Some(WEEKLY))] {
            let request = vibe_talk::threads::TimelineRequest {
                view,
                thread_id: thread.map(str::to_owned),
                limit: 50,
                ..Default::default()
            };
            vibe_talk::ops::timeline(
                &self.state,
                vibe_talk::auth::Scope::Write,
                testing::WRITE_CHANNEL,
                &request,
            )
            .await
            .expect("the internal read answered");
            // Settle each view's behind-read before starting the next so Main's
            // serve-correction pass cannot race Thread(WEEKLY)'s cache write.
            filled(&self.state).await;
        }
    }

    async fn assert_no_system_rows(&self) {
        let rows = self
            .state
            .store
            .system_threads(&self.channel())
            .await
            .expect("reads");
        assert!(rows.is_empty(), "the thread was classed already: {rows:?}");
    }

    /// The page's own label write, by message id.
    async fn label(&self, message: &vibe_talk::model::MessageId, name: &str) {
        let uri = format!(
            "/api/v1/channels/{}/message-labels/{}",
            testing::WRITE_CHANNEL,
            message.0
        );
        let added = ok(&self.state, "PUT", &uri, Some(json!({ "name": name }))).await;
        assert_eq!(added["changed"], true, "{name}: {added}");
    }

    /// A menu hashtag and a plain name on the answer, and the same pair of
    /// kinds on an ordinary message.
    async fn menu_labels(&self) {
        self.label(&self.answer, "#envelope").await;
        self.label(&self.answer, "envelope plain").await;
        self.label(&self.control, "#followup").await;
        self.label(&self.control, "merge queue").await;
    }

    async fn browse(&self) -> Value {
        ok(&self.state, "GET", "/api/v1/labels", None).await
    }
}

/// One counted list of a browse answer, as name and count pairs.
fn counted(body: &Value, field: &str) -> Vec<(String, u64)> {
    body[field]
        .as_array()
        .unwrap_or_else(|| panic!("no {field}: {body}"))
        .iter()
        .map(|row| {
            (
                row["name"].as_str().expect("a name").to_owned(),
                row["count"].as_u64().expect("a count"),
            )
        })
        .collect()
}

fn pairs(rows: &[(&str, u64)]) -> Vec<(String, u64)> {
    rows.iter()
        .map(|(name, count)| ((*name).to_owned(), *count))
        .collect()
}

/// A channel where a person and the weekly answer typed the same `#kvm`,
/// with an unlabelled ordinary message beside them for the menu. Ada
/// speaks first, because the fake numbers authors as it meets them and
/// the configuration names the owner before the server starts.
async fn system_labels(tag: &str, root_text: &str) -> SystemLabels {
    let text = testing::config_toml() + "\n[owner]\nuser_ids = [\"2000000000000000001\"]\n";
    let (state, fake, _store) = testing::state_with_store_from_toml(&text);
    let channel = vibe_talk::model::ChannelId(testing::WRITE_CHANNEL.to_owned());
    fake.seed_at(&channel, "Ada", "fixed it #kvm", SYSTEM_T0);
    let control = fake.seed_at(
        &channel,
        "Ada",
        "ordinary control",
        SYSTEM_T0 + 10 * SYSTEM_MINUTE,
    );
    let root = fake.seed_thread_at(
        &channel,
        "agent-bot",
        root_text,
        WEEKLY,
        true,
        None,
        Some(SYSTEM_T0 + 20 * SYSTEM_MINUTE),
    );
    let answer = fake.seed_thread_at(
        &channel,
        "agent-bot",
        "Definition answer: a gate is the validation run #kvm",
        WEEKLY,
        false,
        Some(&root),
        Some(SYSTEM_T0 + 30 * SYSTEM_MINUTE),
    );
    let dir = TempDir::new(tag);
    let clock = ManualClock::at(SYSTEM_T0 + 60 * SYSTEM_MINUTE);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    let labels = SystemLabels {
        state,
        fake,
        clock,
        root,
        answer,
        control,
        _dir: dir,
    };
    labels.fill().await;
    labels.assert_no_system_rows().await;
    // The guard that makes every absence below mean something: the copy
    // really holds the answer, so a scan that never reached it can't pass.
    let held = labels
        .state
        .message_cache
        .held_message(&labels.channel(), &labels.answer)
        .await
        .expect("the copy holds the answer");
    assert!(held.content.contains("#kvm"), "{held:?}");
    labels
}

#[tokio::test]
async fn a_weekly_thread_counts_toward_no_label_until_the_owner_joins_it() {
    // `#3467`. The same typed `#kvm` stands on both sides, which is the
    // shape a filter by label name would get wrong in one direction or
    // the other. The menu pair matters for a different reason: a menu
    // label only ever counts through the row it was added to, so the
    // scan's exclusion has to take the row rather than the text.
    let title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    let labels = system_labels("labels-system", &title).await;
    labels.menu_labels().await;

    let body = labels.browse().await;
    assert_eq!(
        counted(&body, "labels"),
        pairs(&[("followup", 1), ("kvm", 1)]),
        "the answer's typed or menu hashtag counted, or an ordinary one didn't: {body}"
    );
    assert_eq!(
        counted(&body, "plain"),
        pairs(&[("merge queue", 1)]),
        "the answer's plain name counted, or the ordinary one didn't: {body}"
    );
    // A tally records nothing, however much it derived to answer.
    labels.assert_no_system_rows().await;

    // The owner joins, and the thread's labels are ordinary history.
    labels.fake.seed_thread_at(
        &labels.channel(),
        "Ada",
        "Thanks, that definition works for me.",
        WEEKLY,
        false,
        Some(&labels.root),
        Some(SYSTEM_T0 + 50 * SYSTEM_MINUTE),
    );
    labels.fill().await;
    let body = labels.browse().await;
    assert_eq!(
        counted(&body, "labels"),
        pairs(&[("envelope", 1), ("followup", 1), ("kvm", 2)]),
        "the owner's reply didn't bring the counts back: {body}"
    );
    assert_eq!(
        counted(&body, "plain"),
        pairs(&[("envelope plain", 1), ("merge queue", 1)]),
        "{body}"
    );
}

#[tokio::test]
async fn an_own_record_alone_takes_a_renamed_threads_labels_out() {
    // `#3467`, the other signal. Somebody renamed this root, so the copy
    // holds no title a candidate could match and the first browse counts
    // the thread whole — which is also the proof that the scan really
    // reaches these rows. The poster's own record lands after the fill,
    // and the same tally has to lose exactly the infrastructure.
    let labels = system_labels("labels-own-record", "weekly notes, renamed").await;
    labels.menu_labels().await;
    let body = labels.browse().await;
    assert_eq!(
        counted(&body, "labels"),
        pairs(&[("envelope", 1), ("followup", 1), ("kvm", 2)]),
        "a renamed root classed anyway, or the scan never reached it: {body}"
    );
    assert_eq!(
        counted(&body, "plain"),
        pairs(&[("envelope plain", 1), ("merge queue", 1)]),
        "{body}"
    );

    labels
        .state
        .store
        .record_system_thread(
            &labels.channel(),
            &vibe_talk::store::SystemThreadRecord {
                thread_id: WEEKLY.to_owned(),
                system: vibe_talk::system_threads::SystemThread {
                    kind: vibe_talk::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                    source: vibe_talk::system_threads::SOURCE_OWN_RECORD.to_owned(),
                },
                week: Some("2026-12-21".to_owned()),
                root_message_id: Some(labels.root.clone()),
            },
        )
        .await
        .expect("the poster records its own root");
    let body = labels.browse().await;
    assert_eq!(
        counted(&body, "labels"),
        pairs(&[("followup", 1), ("kvm", 1)]),
        "the own record didn't reach the scan, or it took ordinary work with it: {body}"
    );
    assert_eq!(
        counted(&body, "plain"),
        pairs(&[("merge queue", 1)]),
        "{body}"
    );
}

#[tokio::test]
async fn the_test_credential_counts_a_surfaced_thread_and_notes_nothing() {
    // `#3467` cold review. The tally resolved with `Writes::Memory` and
    // its route discarded the scope, so the one caller whose reads must
    // leave nothing behind could leave an in-process surfacing note.
    // The owner has already joined here and nobody has read the channel
    // since, which is the only shape where the tally itself derives the
    // surfacing; an ordinary tally afterwards is the control that says
    // the note really was absent rather than unobservable.
    let title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    let labels = system_labels("labels-test-credential", &title).await;
    labels.menu_labels().await;
    labels.fake.seed_thread_at(
        &labels.channel(),
        "Ada",
        "Thanks, that definition works for me.",
        WEEKLY,
        false,
        Some(&labels.root),
        Some(SYSTEM_T0 + 50 * SYSTEM_MINUTE),
    );
    labels.fill().await;
    assert!(
        labels
            .state
            .live
            .surfaced_in_process(&labels.channel())
            .is_empty(),
        "the fill noted the surfacing before the tally could"
    );

    let counted_labels = vibe_talk::ops::labels(&labels.state, vibe_talk::auth::Scope::TestRead)
        .await
        .expect("the test credential's tally");
    let rows: Vec<(&str, usize)> = counted_labels
        .labels
        .iter()
        .map(|row| (row.name.as_str(), row.count))
        .collect();
    assert_eq!(
        rows,
        [("envelope", 1), ("followup", 1), ("kvm", 2)],
        "the test credential didn't get the answer an ordinary caller would"
    );
    assert!(
        labels
            .state
            .live
            .surfaced_in_process(&labels.channel())
            .is_empty(),
        "the test credential noted a surfacing"
    );
    labels.assert_no_system_rows().await;

    let body = labels.browse().await;
    assert_eq!(
        counted(&body, "labels"),
        pairs(&[("envelope", 1), ("followup", 1), ("kvm", 2)]),
        "{body}"
    );
    assert_eq!(
        labels
            .state
            .live
            .surfaced_in_process(&labels.channel())
            .iter()
            .map(|(thread, _)| thread.clone())
            .collect::<Vec<_>>(),
        [WEEKLY],
        "an ordinary tally derived the surfacing and noted it nowhere"
    );
}
