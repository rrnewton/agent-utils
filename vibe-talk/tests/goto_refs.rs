//! `#2927 goto-message`: resolving a typed message number over HTTP.
//!
//! `GET /api/v1/channels/{id}/short-refs/resolve` answers what a number (or a
//! thread slug, or a pasted chat link) names, so the page's "Go to message"
//! modal can jump to it. Numbers resolve STRICTLY in the channel named: the
//! renderer's unique-across-channels fallback (`#1915`) is for prose already
//! written, and a number typed here must never borrow another channel's
//! numbering. Read scope, like every read.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::Value;
use tower::ServiceExt as _;
use vibe_talk::http::router;
use vibe_talk::testing::{self, READ_CHANNEL, READ_TOKEN, WRITE_CHANNEL};

struct Harness {
    router: axum::Router,
}

/// The short-reference tables both channels share, as the bridge writes them:
/// message 1863 and thread 60 in the read channel; message 77 only in the
/// write channel, so a strict lookup in the read channel must refuse it.
/// Seeded through the shared tables: the reader's configuration is
/// process-wide, so per-test files would race each other's deletion.
fn seed_refs() {
    testing::seed_shared_short_refs();
}

/// A channel id in Discord's snowflake shape, for the link tests: the shared
/// harness's ids are ten digits, which no chat link recognises.
const SNOW_CHANNEL: &str = "111111111111111111";
const SNOW_GUILD: &str = "100000000000000009";
const SNOW_MESSAGE: &str = "900100000000000001";

impl Harness {
    fn new() -> Self {
        seed_refs();
        let (state, _discord, _store) = testing::state_with_store();
        Self {
            router: router(state),
        }
    }

    /// The harness over a snowflake-shaped channel, as a pasted Discord
    /// link names one.
    fn snowflake() -> Self {
        seed_refs();
        let toml = format!(
            "[server]\nbind = \"127.0.0.1:0\"\n\n[discord]\nbot_token = \"test-bot-token\"\n\n[auth]\nread_token = \"{}\"\nwrite_token = \"{}\"\n\n[[channels]]\nid = \"{SNOW_CHANNEL}\"\nlabel = \"snow channel\"\nwritable = false\n",
            testing::READ_TOKEN,
            testing::WRITE_TOKEN,
        );
        let (state, _discord, _store) = testing::state_with_store_from_toml(&toml);
        Self {
            router: router(state),
        }
    }

    async fn resolve(
        &self,
        channel: &str,
        query: &str,
        token: Option<&str>,
    ) -> (StatusCode, Value) {
        let uri = format!("/api/v1/channels/{channel}/short-refs/resolve?{query}");
        let mut builder = Request::builder().method("GET").uri(uri);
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
}

/// `#2951 vibe-talk-goto-refs-seed-race`: the seed configures a process-global
/// reader, so one harness finishing must not empty the table under another
/// still running. Seeded per test from a temporary directory, the finishing
/// harness's drop deleted the seed file and the running one's next resolve
/// reloaded an empty table.
#[tokio::test]
async fn a_finished_harness_does_not_empty_the_table_for_a_running_one() {
    let running = Harness::new();
    let (status, body) = running
        .resolve(READ_CHANNEL, "kind=message&n=1863", Some(READ_TOKEN))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    {
        let finished = Harness::new();
        let (status, body) = finished
            .resolve(READ_CHANNEL, "kind=message&n=1863", Some(READ_TOKEN))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let (status, body) = running
        .resolve(READ_CHANNEL, "kind=message&n=1863", Some(READ_TOKEN))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["message"], "9001");
}

#[tokio::test]
async fn a_message_number_resolves_in_its_channel() {
    let harness = Harness::new();
    let (status, body) = harness
        .resolve(READ_CHANNEL, "kind=message&n=1863", Some(READ_TOKEN))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["channel"]["id"], READ_CHANNEL);
    assert_eq!(body["kind"], "message");
    assert_eq!(body["message"], "9001");
    assert_eq!(body["thread"], "9000");
}

#[tokio::test]
async fn a_top_level_message_number_resolves_without_a_thread() {
    let harness = Harness::new();
    let (status, body) = harness
        .resolve(READ_CHANNEL, "kind=message&n=1864", Some(READ_TOKEN))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["message"], "9002");
    assert!(body["thread"].is_null(), "{body}");
}

#[tokio::test]
async fn a_thread_number_resolves_to_its_thread() {
    let harness = Harness::new();
    let (status, body) = harness
        .resolve(READ_CHANNEL, "kind=thread&n=60", Some(READ_TOKEN))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["kind"], "thread");
    assert!(body["message"].is_null(), "{body}");
    assert_eq!(body["thread"], "9000");
}

#[tokio::test]
async fn a_number_from_another_channel_is_not_borrowed() {
    let harness = Harness::new();
    // 77 exists, but only in the write channel: strict per-channel lookup.
    let (status, body) = harness
        .resolve(READ_CHANNEL, "kind=message&n=77", Some(READ_TOKEN))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(
        body["detail"].as_str().unwrap_or("").contains("77"),
        "the refusal names the number: {body}"
    );
    let (status, body) = harness
        .resolve(WRITE_CHANNEL, "kind=message&n=77", Some(READ_TOKEN))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["channel"]["id"], WRITE_CHANNEL);
    assert_eq!(body["message"], "9101");
}

#[tokio::test]
async fn an_unknown_number_is_refused_in_plain_words() {
    let harness = Harness::new();
    let (status, body) = harness
        .resolve(READ_CHANNEL, "kind=message&n=424242", Some(READ_TOKEN))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let detail = body["detail"].as_str().unwrap_or("");
    assert!(detail.contains("424242"), "{body}");
    let (status, body) = harness
        .resolve(READ_CHANNEL, "kind=thread&n=424242", Some(READ_TOKEN))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(
        body["detail"].as_str().unwrap_or("").contains("424242"),
        "{body}"
    );
}

#[tokio::test]
async fn an_unauthenticated_resolve_is_refused() {
    let harness = Harness::new();
    let (status, _body) = harness
        .resolve(READ_CHANNEL, "kind=message&n=1863", None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_pasted_chat_link_resolves_to_its_message() {
    let harness = Harness::snowflake();
    let url = format!("https://discord.com/channels/{SNOW_GUILD}/{SNOW_CHANNEL}/{SNOW_MESSAGE}");
    let query = format!("url={}", urlencoding(&url));
    let (status, body) = harness
        .resolve(SNOW_CHANNEL, &query, Some(READ_TOKEN))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["channel"]["id"], SNOW_CHANNEL);
    assert_eq!(body["message"], SNOW_MESSAGE);
    assert_eq!(body["service"], "discord");
}

#[tokio::test]
async fn a_pasted_discord_thread_link_resolves_under_its_parent() {
    // `#3510 discord-short-links`: Discord puts the thread where a
    // channel stands in its address, so the go-to box used to call the
    // thread a channel this server does not read. The shared snapshot
    // places it under its parent, reply and bare thread alike.
    const THREAD: &str = "1581805555037638711";
    let harness = Harness::snowflake();
    let reply = format!("https://discord.com/channels/{SNOW_GUILD}/{THREAD}/{SNOW_MESSAGE}");
    let (status, body) = harness
        .resolve(
            SNOW_CHANNEL,
            &format!("url={}", urlencoding(&reply)),
            Some(READ_TOKEN),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["channel"]["id"], SNOW_CHANNEL);
    assert_eq!(body["kind"], "message");
    assert_eq!(body["message"], SNOW_MESSAGE);
    assert_eq!(body["thread"], THREAD);
    assert_eq!(body["service"], "discord");

    let bare = format!("https://discord.com/channels/{SNOW_GUILD}/{THREAD}");
    let (status, body) = harness
        .resolve(
            SNOW_CHANNEL,
            &format!("url={}", urlencoding(&bare)),
            Some(READ_TOKEN),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["channel"]["id"], SNOW_CHANNEL);
    assert_eq!(body["kind"], "thread");
    assert!(body["message"].is_null(), "{body}");
    assert_eq!(body["thread"], THREAD);
}

#[tokio::test]
async fn a_link_to_an_unread_channel_says_so() {
    let harness = Harness::snowflake();
    let url =
        format!("https://discord.com/channels/{SNOW_GUILD}/333333333333333333/{SNOW_MESSAGE}");
    let query = format!("url={}", urlencoding(&url));
    let (status, body) = harness
        .resolve(SNOW_CHANNEL, &query, Some(READ_TOKEN))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or("")
            .contains("does not read"),
        "{body}"
    );
}

#[tokio::test]
async fn a_link_that_names_no_message_says_so() {
    let harness = Harness::new();
    let query = format!("url={}", urlencoding("https://example.invalid/some/page"));
    let (status, body) = harness
        .resolve(READ_CHANNEL, &query, Some(READ_TOKEN))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn a_malformed_query_is_a_bad_request() {
    let harness = Harness::new();
    for query in ["", "kind=message", "kind=banana&n=1", "kind=message&n=abc"] {
        let (status, body) = harness.resolve(READ_CHANNEL, query, Some(READ_TOKEN)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
    }
}

/// Percent-encode a query value, as a link pasted into the modal travels.
fn urlencoding(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}
