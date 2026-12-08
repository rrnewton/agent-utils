//! `#1550 thread-list-pins`: the owner's pinned threads, over HTTP.
//!
//! Thread pins are SEPARATE from message pins (`tests/pins.rs`, #206): no
//! snapshot is kept, only the owner's choice per thread. A bang-bound thread
//! (root `!@NAME`, #917) is pinned by default with no record; unpinning one
//! records `pinned: false`, and that record is what keeps it unpinned.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::{json, Value};
use tower::ServiceExt as _;
use vibe_talk::http::router;
use vibe_talk::testing::{self, READ_CHANNEL, READ_TOKEN, WRITE_TOKEN};

struct Harness {
    router: axum::Router,
    discord: Arc<vibe_talk::discord::fake::FakeDiscord>,
}

impl Harness {
    fn new() -> Self {
        let (state, discord, _store) = testing::state_with_store();
        Self {
            router: router(state),
            discord,
        }
    }

    async fn call(&self, method: &str, uri: &str, token: Option<&str>) -> (StatusCode, Value) {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            builder = builder.header("authorization", format!("Bearer {token}"));
        }
        let request = builder.body(Body::empty()).expect("request");
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("router responds");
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

    async fn list(&self, channel: &str) -> Value {
        let (status, body) = self
            .call(
                "GET",
                &format!("/api/v1/channels/{channel}/thread-pins"),
                Some(READ_TOKEN),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }
}

fn records(list: &Value) -> Vec<(String, bool)> {
    list["records"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|record| {
            (
                record["thread_id"].as_str().expect("an id").to_owned(),
                record["pinned"].as_bool().expect("a flag"),
            )
        })
        .collect()
}

#[tokio::test]
async fn pin_unpin_are_idempotent_listed_and_scoped() {
    let harness = Harness::new();
    let empty = harness.list(READ_CHANNEL).await;
    assert_eq!(records(&empty), Vec::new());
    assert_eq!(empty["revision"], json!(0));

    let uri = format!("/api/v1/channels/{READ_CHANNEL}/thread-pins/thread-a");
    let (status, body) = harness.call("PUT", &uri, Some(WRITE_TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["pinned"], json!(true));
    assert_eq!(body["changed"], json!(true));

    // A repeat changes nothing and does not move the revision.
    let (status, again) = harness.call("PUT", &uri, Some(WRITE_TOKEN)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["changed"], json!(false));
    assert_eq!(again["revision"], body["revision"]);

    let listed = harness.list(READ_CHANNEL).await;
    assert_eq!(records(&listed), vec![("thread-a".to_owned(), true)]);

    // Unpinning records the choice (it does not erase the row): this is what
    // keeps a bang-bound thread, pinned by default, unpinned.
    let (status, body) = harness.call("DELETE", &uri, Some(WRITE_TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["pinned"], json!(false));
    assert_eq!(body["changed"], json!(true));
    let listed = harness.list(READ_CHANNEL).await;
    assert_eq!(
        records(&listed),
        vec![("thread-a".to_owned(), false)],
        "an unpin is a kept record, not an absence"
    );

    // Message pins are a different list: nothing above touched them.
    let (status, pins) = harness
        .call(
            "GET",
            &format!("/api/v1/channels/{READ_CHANNEL}/pins"),
            Some(READ_TOKEN),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(pins["pins"].as_array().expect("a list").len(), 0);
}

#[tokio::test]
async fn listing_is_a_read_and_writing_needs_the_write_scope() {
    let harness = Harness::new();
    let uri = format!("/api/v1/channels/{READ_CHANNEL}/thread-pins/thread-a");
    let (status, _) = harness.call("PUT", &uri, Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = harness
        .call(
            "GET",
            &format!("/api/v1/channels/{READ_CHANNEL}/thread-pins"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = harness
        .call(
            "GET",
            "/api/v1/channels/no-such-channel/thread-pins",
            Some(READ_TOKEN),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn thread_pins_survive_the_store_being_closed_and_reopened() {
    let dir = std::env::temp_dir().join(format!("vibe-talk-thread-pins-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.join("state.sqlite3");
    let channel = vibe_talk::model::ChannelId(READ_CHANNEL.to_owned());
    {
        let store = vibe_talk::store::sqlite::SqliteStore::open(
            &path,
            vibe_talk::store::Retention::default(),
        )
        .expect("open");
        use vibe_talk::store::StateStore as _;
        store
            .set_thread_pin(&channel, "thread-a", true)
            .await
            .expect("pin");
        store
            .set_thread_pin(&channel, "thread-b", false)
            .await
            .expect("unpin a default");
    }
    let store =
        vibe_talk::store::sqlite::SqliteStore::open(&path, vibe_talk::store::Retention::default())
            .expect("reopen");
    use vibe_talk::store::StateStore as _;
    let pins = store.thread_pins(&channel).await.expect("read");
    assert_eq!(
        pins.records
            .iter()
            .map(|r| (r.thread_id.as_str(), r.pinned))
            .collect::<Vec<_>>(),
        vec![("thread-a", true), ("thread-b", false)]
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = Arc::new(());
}

/// `#2919 thread-picker-pinned-paging`: the pinned threads as summaries, from this server's
/// own records and copy. The harness's cache holds nothing, so these pins answer bare — the
/// store half of the route, which must stand on its own.
async fn pinned_threads(harness: &Harness, query: &str) -> (StatusCode, Value) {
    harness
        .call(
            "GET",
            &format!("/api/v1/channels/{READ_CHANNEL}/pinned-threads{query}"),
            Some(READ_TOKEN),
        )
        .await
}

fn pinned_ids(body: &Value) -> Vec<String> {
    body["threads"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|thread| thread["id"].as_str().expect("an id").to_owned())
        .collect()
}

async fn pin(harness: &Harness, thread: &str) {
    let (status, body) = harness
        .call(
            "PUT",
            &format!("/api/v1/channels/{READ_CHANNEL}/thread-pins/{thread}"),
            Some(WRITE_TOKEN),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn pinned_threads_lists_explicit_pins_and_unpin_removes_them() {
    let harness = Harness::new();
    let fetches = harness.discord.fetch_count();
    pin(&harness, "thread-a").await;
    pin(&harness, "thread-b").await;
    let (status, body) = pinned_threads(&harness, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], json!(2));
    assert_eq!(body["has_more"], json!(false));
    assert_eq!(body["next_before"], Value::Null);
    // Oldest first within the page; both pins share the store's clock, so the id tie-break
    // orders them.
    assert_eq!(pinned_ids(&body), vec!["thread-a", "thread-b"]);
    for thread in body["threads"].as_array().expect("a list") {
        assert_eq!(thread["pinned"], json!(true), "{thread}");
        assert_eq!(
            thread["title"],
            json!("Thread"),
            "a bare pin is named neutrally"
        );
    }
    assert_eq!(
        harness.discord.fetch_count(),
        fetches,
        "the pinned route read upstream"
    );

    let (status, _) = harness
        .call(
            "DELETE",
            &format!("/api/v1/channels/{READ_CHANNEL}/thread-pins/thread-a"),
            Some(WRITE_TOKEN),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = pinned_threads(&harness, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(pinned_ids(&body), vec!["thread-b"]);
    assert_eq!(body["total"], json!(1));

    // The records list carries each pin's time, the bare summary's activity.
    let listed = harness.list(READ_CHANNEL).await;
    for record in listed["records"].as_array().expect("a list") {
        assert!(
            record["updated_ms"].as_i64().is_some_and(|ms| ms > 0),
            "a record with no pin time: {record}"
        );
    }
}

#[tokio::test]
async fn pinned_threads_pages_by_keyset_without_repeating_or_skipping() {
    let harness = Harness::new();
    for n in 1..=5 {
        pin(&harness, &format!("thread-{n}")).await;
    }
    let (status, first) = pinned_threads(&harness, "?limit=2").await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(pinned_ids(&first), vec!["thread-4", "thread-5"]);
    assert_eq!(first["has_more"], json!(true));
    assert_eq!(first["total"], json!(5));
    let cursor = first["next_before"].as_str().expect("a cursor").to_owned();

    // One pin leaves between fetches: the keyset page after it repeats nothing served and
    // skips nothing that stood still.
    let (status, _) = harness
        .call(
            "DELETE",
            &format!("/api/v1/channels/{READ_CHANNEL}/thread-pins/thread-3"),
            Some(WRITE_TOKEN),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, second) =
        pinned_threads(&harness, &format!("?limit=2&before={}", urlencode(&cursor))).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(pinned_ids(&second), vec!["thread-1", "thread-2"]);
    assert_eq!(second["has_more"], json!(false));
    assert_eq!(second["total"], json!(4));
}

fn urlencode(value: &str) -> String {
    value.replace(':', "%3A")
}

#[tokio::test]
async fn pinned_threads_is_read_scoped_and_refuses_bad_asks() {
    let harness = Harness::new();
    let uri = format!("/api/v1/channels/{READ_CHANNEL}/pinned-threads");
    let (status, _) = harness.call("GET", &uri, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = harness.call("GET", &uri, Some("not-a-token")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = harness.call("GET", &uri, Some(WRITE_TOKEN)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a write token reads, as it reads the pins list"
    );
    let (status, _) = harness
        .call(
            "GET",
            "/api/v1/channels/no-such-channel/pinned-threads",
            Some(READ_TOKEN),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for bad in [
        "?before=soon",
        "?before=123%3A",
        "?before=-5%3Ax",
        "?before=%3Ax",
    ] {
        let (status, body) = pinned_threads(&harness, bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
}

#[test]
fn a_bang_root_names_its_agent_and_an_ordinary_root_does_not() {
    use vibe_talk::threads::bang_agent_of;
    assert_eq!(bang_agent_of("!@liteinst please look"), Some("liteinst"));
    assert_eq!(bang_agent_of("!@liteinst"), Some("liteinst"));
    assert_eq!(bang_agent_of("hello !@liteinst"), None);
    assert_eq!(bang_agent_of("!@Bad Name hi"), None);
    assert_eq!(bang_agent_of("!help"), None);
    assert_eq!(bang_agent_of(""), None);
}
