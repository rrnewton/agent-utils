//! `#3510 discord-short-links`: what the page sees when the server learns
//! where a chat link goes. A thread first seen in a timeline request is
//! placed in that same answer, every timeline answer carries the stamp of
//! the link knowledge it was drawn under, and held rows no delta carries
//! again can be redrawn by id from this server's own copy.

use std::sync::Arc;
use std::time::Duration;

use crate::http::router;
use crate::model::ChannelId;
use crate::short_refs::{ShortRefs, ShortRefsGuard, SlugsGuard};
use crate::summarize::fake::FakeSummarizer;
use crate::testing::{self, ManualClock, TempDir, READ_TOKEN, WRITE_TOKEN};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::{json, Value};
use tower::ServiceExt as _;

const PARENT: &str = "1538907155300745327";
const GUILD: &str = "1538907155300745000";
const THREAD: &str = "1581805555037638708";
const MESSAGE: &str = "1581807588520099933";

fn toml(extra: &str) -> String {
    format!(
        "[server]\nbind = \"127.0.0.1:0\"\n\n[discord]\nbot_token = \"test-bot-token\"\n\n\
         [auth]\nread_token = \"{READ_TOKEN}\"\nwrite_token = \"{WRITE_TOKEN}\"\n\n\
         [[channels]]\nid = \"{PARENT}\"\nlabel = \"lead team\"\nwritable = false\n{extra}"
    )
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
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string())),
        None => builder.body(Body::empty()),
    }
    .expect("request");
    let response = app.clone().oneshot(request).await.expect("router");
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

/// A server that names threads, holding one unnamed Discord thread and a
/// plain message linking to a reply in it. No snapshot names the thread:
/// the only way this server can place the link is the thread key a read
/// of the thread itself teaches it.
fn first_seen(label: &str) -> (axum::Router, String, ShortRefsGuard, SlugsGuard) {
    // Thread-local guards, as every render test takes them: the reader
    // and the slug source are process-wide in the server, and a test
    // beside this one must neither see these nor replace them.
    let refs = ShortRefsGuard::set(ShortRefs::default(), None);
    let summarizer = Arc::new(FakeSummarizer::naming_threads());
    let (state, fake, _store) = testing::state_with_backend(&toml(""), summarizer);
    let channel = ChannelId(PARENT.to_owned());
    let full = format!("https://discord.com/channels/{GUILD}/{THREAD}/{MESSAGE}");
    let root = fake.seed_thread_at(
        &channel,
        "ada-bot",
        &format!("the thread itself ({label}), citing {full}"),
        THREAD,
        true,
        None,
        None,
    );
    fake.seed_thread_at(
        &channel,
        "ada-bot",
        "a reply in the unnamed thread",
        THREAD,
        false,
        Some(&root),
        None,
    );
    fake.seed(
        &channel,
        "ada-bot",
        &format!("see ({label}) {full} for the answer"),
    );
    let slugs = SlugsGuard::install(
        Arc::clone(&state.thread_names) as Arc<dyn crate::short_refs::ThreadSlugs>
    );
    (router(state), full, refs, slugs)
}

#[tokio::test]
async fn a_thread_first_seen_in_a_timeline_read_is_placed_in_that_answer() {
    let (app, full, _refs, _slugs) = first_seen("main");
    // Read scope, so nothing is queued for naming: the thread stays
    // unnamed, and only the key this request learns can place its link.
    // The route used to render bodies before annotation learned that
    // key, so this very answer drew the thread as a channel the page
    // does not serve, and no delta ever carried the row again.
    let (status, body) = call(
        &app,
        "GET",
        &format!("/api/v1/channels/{PARENT}/timeline?view=main&limit=50"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let placed = format!(r#"data-msg="discord:{PARENT}:{MESSAGE}:{THREAD}""#);
    let html: Vec<&str> = body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter_map(|message| message["content_html"].as_str())
        .collect();
    assert!(
        html.iter().any(|one| one.contains(&placed)),
        "the answer that learned the thread still draws it external: {body}"
    );
    assert!(
        !html
            .iter()
            .any(|one| one.contains(&format!(r#"data-msg="discord:{THREAD}:"#))),
        "the thread still stands as an unserved channel: {body}"
    );
    assert!(html.iter().any(|one| one.contains(&full)), "{body}");
    // The stamp of the link knowledge these bodies were drawn under, so
    // the page can tell a later snapshot or thread key from no change.
    let stamp = body["render_stamp"].as_str().expect("a render stamp");
    assert!(!stamp.is_empty(), "{body}");
}

#[tokio::test]
async fn a_thread_first_seen_in_the_thread_list_is_placed_in_that_answer() {
    let (app, _full, _refs, _slugs) = first_seen("threads");
    let (status, body) = call(
        &app,
        "GET",
        &format!("/api/v1/channels/{PARENT}/timeline?view=threads&limit=50"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let root_html = body["threads"][0]["root"]["content_html"]
        .as_str()
        .expect("the card's root body");
    assert!(
        root_html.contains(&format!(
            r#"data-msg="discord:{PARENT}:{MESSAGE}:{THREAD}""#
        )),
        "the card that taught the key draws its own link external: {root_html}"
    );
    assert!(body["render_stamp"].is_string(), "{body}");
}

/// The catch-up read behind a moved stamp: rows the page holds, redrawn
/// by id from this server's own copy alone. A row the copy does not hold
/// is simply absent, the text rendered rides beside the HTML so the page
/// never lays a body over words it does not hold, and the ask is bounded.
#[tokio::test]
async fn held_rows_redraw_by_id_from_the_servers_own_copy() {
    let dir = TempDir::new("render-stamp");
    let _refs = ShortRefsGuard::set(
        ShortRefs::parse(&format!(
            r#"{{"schema":"agentctl-short-refs/v1","threads":[{{"n":60,"channel":"{PARENT}","root_ts":"{THREAD}","root_message":"{THREAD}"}}],"messages":[{{"n":942,"channel":"{PARENT}","message":"{MESSAGE}","thread_root_ts":"{THREAD}"}}]}}"#
        ))
        .expect("refs parse"),
        None,
    );
    let summarizer = Arc::new(FakeSummarizer::naming_threads());
    let (state, fake, _store) = testing::state_with_backend(&toml(""), summarizer);
    let channel = ChannelId(PARENT.to_owned());
    let full = format!("https://discord.com/channels/{GUILD}/{THREAD}/{MESSAGE}");
    let text = format!("the full link {full} and message 942");
    let held = fake.seed(&channel, "ada-bot", &text);
    fake.seed(&channel, "ada-bot", "newer words with no link in them");
    let clock = ManualClock::at(1_787_054_400_000 + 3_600_000);
    let _slugs = SlugsGuard::install(
        Arc::clone(&state.thread_names) as Arc<dyn crate::short_refs::ThreadSlugs>
    );
    let state = testing::with_message_cache(state, dir.path(), clock).await;
    let app = router(state.clone());
    // A cold copy answers dated and reads behind; wait for the condition,
    // never a duration, then for the writer.
    let kept = state.landed.kept_notified();
    tokio::pin!(kept);
    let (status, _dated) = call(
        &app,
        "GET",
        &format!("/api/v1/channels/{PARENT}/timeline?view=main&limit=50&reason=enter"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::timeout(Duration::from_secs(20), &mut kept)
        .await
        .expect("the behind read landed");
    if let Some(cache) = state.message_cache.cache() {
        assert!(
            cache.quiesce_blocking(Duration::from_secs(20)),
            "the writer caught up"
        );
    }
    let (status, timeline) = call(
        &app,
        "GET",
        &format!("/api/v1/channels/{PARENT}/timeline?view=main&limit=50&reason=poll"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{timeline}");
    let stamp = timeline["render_stamp"]
        .as_str()
        .expect("a render stamp")
        .to_owned();

    let path = format!("/api/v1/channels/{PARENT}/rendered-bodies");
    let (status, body) = call(
        &app,
        "POST",
        &path,
        Some(READ_TOKEN),
        Some(json!({ "message_ids": [held.0, held.0, "999999999999999999"] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["channel_id"], PARENT, "{body}");
    assert_eq!(
        body["render_stamp"], stamp,
        "both answers were drawn under one stamp: {body}"
    );
    let bodies = body["bodies"].as_array().expect("bodies");
    assert_eq!(
        bodies.len(),
        1,
        "one held row once, and the row the copy lacks absent: {body}"
    );
    assert_eq!(bodies[0]["message_id"], held.0);
    assert_eq!(bodies[0]["content"], text);
    let html = bodies[0]["content_html"].as_str().expect("html");
    assert!(
        html.contains(&format!(
            r#"data-msg="discord:{PARENT}:{MESSAGE}:{THREAD}" data-shortref="email""#
        )),
        "{html}"
    );
    assert!(html.contains(">✉️942</a>"), "{html}");
    assert!(!html.contains(&format!(">{full}</a>")), "{html}");

    // Bounded, allowlisted, and read scope first: an anonymous caller
    // learns nothing about the shape, however malformed its body is.
    let many: Vec<String> = (0..129).map(|n| n.to_string()).collect();
    let (status, _body) = call(
        &app,
        "POST",
        &path,
        Some(READ_TOKEN),
        Some(json!({ "message_ids": many })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _body) = call(
        &app,
        "POST",
        "/api/v1/channels/999999999999999999/rendered-bodies",
        Some(READ_TOKEN),
        Some(json!({ "message_ids": [] })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _body) = call(&app, "POST", &path, None, Some(json!({ "message_ids": 7 }))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, empty) = call(
        &app,
        "POST",
        &path,
        Some(READ_TOKEN),
        Some(json!({ "message_ids": [] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert_eq!(empty["bodies"].as_array().map(Vec::len), Some(0));
}
