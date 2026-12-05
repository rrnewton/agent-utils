//! `#2812 vibe-talk-thread-card-bound-agent`, Part A: the binding a thread card shows,
//! resolved by this server from cached roots alone, over the real router against the
//! Slack-shaped fake. A plain `@name` here means pinned at start, never live.

use crate::slack_fake;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::{json, Value};
use slack_fake::{profiled, thread, ts, Fake, FakeState, BASE_SECS, TOKEN};
use tower::ServiceExt as _;
use vibe_talk::providers::ChatRouter;
use vibe_talk::state::AppState;
use vibe_talk::testing::{ManualClock, TempDir, READ_TOKEN, WRITE_TOKEN};

const TEAM: &str = "C0000MAIN1";
const OWNER: &str = "UOWNER001";
const ADA: &str = "UADA00001";

fn config_text(api_base: &str) -> String {
    format!(
        r#"
[auth]
read_token = "{READ_TOKEN}"
write_token = "{WRITE_TOKEN}"

[[providers]]
key = "slack"
kind = "slack"
api_base = "{api_base}"
token = "{TOKEN}"
owner_user_id = "{OWNER}"
registered_channels_writable = true

[[channels]]
id = "{TEAM}"
label = "team"
writable = true
"#
    )
}

struct Deployment {
    state: AppState,
    fake: Fake,
    _dir: TempDir,
}

async fn deployment(fixture: FakeState, tag: &str) -> Deployment {
    let fake = Fake::start(fixture, 20).await;
    let (mut state, _discord, _store) =
        vibe_talk::testing::state_with_store_from_toml(&config_text(&fake.base));
    let router = ChatRouter::from_config(&state.config).expect("providers build");
    state.replace_providers(Arc::new(router));
    let dir = TempDir::new(tag);
    let clock = ManualClock::at(BASE_SECS * 1000 + 3_600_000);
    let state = vibe_talk::testing::with_message_cache(state, dir.path(), clock).await;
    Deployment {
        state,
        fake,
        _dir: dir,
    }
}

async fn call(
    state: &AppState,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {WRITE_TOKEN}"));
    let request = match body {
        Some(json) => builder
            .header("content-type", "application/json")
            .body(Body::from(json.to_string())),
        None => builder.body(Body::empty()),
    }
    .expect("request");
    let response = vibe_talk::http::router(state.clone())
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

async fn timeline(state: &AppState, query: &str) -> Value {
    let (status, body) = call(
        state,
        "GET",
        &format!("/api/v1/channels/{TEAM}/timeline?{query}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn settled(state: &AppState) {
    assert!(
        state
            .message_cache
            .shadow_settled(std::time::Duration::from_secs(20))
            .await,
        "every evaluation was counted"
    );
    if let Some(cache) = state.message_cache.cache() {
        assert!(
            cache.quiesce_blocking(std::time::Duration::from_secs(20)),
            "the writer caught up"
        );
    }
}

/// The summary of the thread rooted at `root_ts` in a threads answer.
fn summary_of<'a>(body: &'a Value, root_ts: &str) -> &'a Value {
    body["threads"]
        .as_array()
        .expect("threads")
        .iter()
        .find(|summary| summary["id"] == json!(root_ts))
        .unwrap_or_else(|| panic!("no summary for {root_ts} in {body}"))
}

/// A fixture: two answered `!@fake-agent` threads (older at +100s, newer at +300s), one
/// plain answered thread (+200s), newest first as Slack history answers.
fn two_pins() -> FakeState {
    let mut state = FakeState::default();
    let mut older = profiled(&ts(100, 0), OWNER, "Owner", "!@fake-agent first pin");
    thread(
        &mut state,
        TEAM,
        &mut older,
        &[(ts(110, 0), "on it".into())],
    );
    let mut plain = profiled(&ts(200, 0), ADA, "Ada", "an ordinary thread");
    thread(
        &mut state,
        TEAM,
        &mut plain,
        &[(ts(210, 0), "hello".into())],
    );
    let mut newer = profiled(&ts(300, 0), OWNER, "Owner", "!@fake-agent second pin");
    thread(
        &mut state,
        TEAM,
        &mut newer,
        &[(ts(310, 0), "on it".into())],
    );
    state
        .history
        .insert(TEAM.to_owned(), vec![newer, plain, older]);
    state
}

#[tokio::test]
async fn the_newer_pin_supersedes_the_older_and_the_plain_thread_has_none() {
    let d = deployment(two_pins(), "binding-two-pins").await;
    let body = timeline(&d.state, "view=threads&limit=50").await;

    let older = summary_of(&body, &ts(100, 0));
    assert_eq!(older["binding"]["agent"], json!("fake-agent"));
    assert_eq!(older["binding"]["state"], json!("superseded"), "{older}");
    assert_eq!(older["binding"]["superseded_by"], json!(ts(300, 0)));
    assert_eq!(older["binding"]["source"], json!("root"));
    // The root's own record mirrors it, as an object (computed, not absent).
    assert_eq!(
        older["root"]["thread"]["binding"]["state"],
        json!("superseded")
    );

    let newer = summary_of(&body, &ts(300, 0));
    assert_eq!(newer["binding"]["state"], json!("pinned"), "{newer}");

    let plain = summary_of(&body, &ts(200, 0));
    assert!(
        plain.get("binding").is_some(),
        "summary binding always serialized: {plain}"
    );
    assert_eq!(plain["binding"], Value::Null);

    // The envelope names the newest pin, so a held card can strike in this same answer.
    let pins = body["newest_pins"].as_array().expect("newest_pins");
    assert_eq!(pins.len(), 1, "{body}");
    assert_eq!(pins[0]["agent"], json!("fake-agent"));
    assert_eq!(pins[0]["thread_id"], json!(ts(300, 0)));
}

#[tokio::test]
async fn a_newer_root_only_in_the_cache_still_supersedes() {
    let d = deployment(two_pins(), "binding-cache-only").await;
    // Fill the cache from Main, then take the newer root out of the provider: the threads
    // answer below carries only the older summary, and the bounded cache scan must find
    // the newer pin the answer does not.
    timeline(&d.state, "view=main&limit=50").await;
    settled(&d.state).await;
    d.fake.with(|state| {
        state
            .history
            .get_mut(TEAM)
            .expect("history")
            .retain(|message| message["ts"] != json!(ts(300, 0)));
        state.replies.remove(&(TEAM.to_owned(), ts(300, 0)));
    });

    let body = timeline(&d.state, "view=threads&limit=50").await;
    let older = summary_of(&body, &ts(100, 0));
    assert_eq!(older["binding"]["state"], json!("superseded"), "{older}");
    assert_eq!(older["binding"]["superseded_by"], json!(ts(300, 0)));
    assert_eq!(body["newest_pins"][0]["thread_id"], json!(ts(300, 0)));
}

#[tokio::test]
async fn an_unanswered_newer_root_pins_and_supersedes_from_main() {
    let mut fixture = two_pins();
    // A newer `!@fake-agent` root with no replies: it heads no listed thread, but it is
    // the newest pin, and Main's root records carry the binding.
    fixture.history.get_mut(TEAM).expect("history").insert(
        0,
        profiled(&ts(400, 0), OWNER, "Owner", "!@fake-agent fresh pin"),
    );
    let d = deployment(fixture, "binding-unanswered").await;

    let body = timeline(&d.state, "view=main&limit=50").await;
    let root_of = |want: &str| {
        body["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .find(|message| {
                message["content"]
                    .as_str()
                    .is_some_and(|text| text.contains(want))
            })
            .unwrap_or_else(|| panic!("no root {want} in {body}"))
            .clone()
    };
    let fresh = root_of("fresh pin");
    assert_eq!(
        fresh["thread"]["binding"]["state"],
        json!("pinned"),
        "{fresh}"
    );
    let second = root_of("second pin");
    assert_eq!(
        second["thread"]["binding"]["state"],
        json!("superseded"),
        "{second}"
    );
    assert_eq!(body["newest_pins"][0]["thread_id"], json!(ts(400, 0)));
}

#[tokio::test]
async fn bot_and_reserved_roots_never_pin() {
    let mut state = FakeState::default();
    let mut bot_root = json!({"type": "message", "subtype": "bot_message", "ts": ts(300, 0),
        "bot_id": "B0BRIDGE1", "text": "!@fake-agent from a bot",
        "bot_profile": {"name": "bridge"}});
    thread(
        &mut state,
        TEAM,
        &mut bot_root,
        &[(ts(310, 0), "on it".into())],
    );
    let mut reserved = profiled(&ts(200, 0), OWNER, "Owner", "!@archive reserved name");
    thread(
        &mut state,
        TEAM,
        &mut reserved,
        &[(ts(210, 0), "on it".into())],
    );
    let mut real = profiled(&ts(100, 0), OWNER, "Owner", "!@fake-agent the real pin");
    thread(&mut state, TEAM, &mut real, &[(ts(110, 0), "on it".into())]);
    state
        .history
        .insert(TEAM.to_owned(), vec![bot_root, reserved, real]);
    let d = deployment(state, "binding-bot-reserved").await;

    let body = timeline(&d.state, "view=threads&limit=50").await;
    // The bot root is newer, but only a human pin counts: the real pin stays pinned.
    assert_eq!(
        summary_of(&body, &ts(100, 0))["binding"]["state"],
        json!("pinned")
    );
    assert_eq!(summary_of(&body, &ts(300, 0))["binding"], Value::Null);
    assert_eq!(summary_of(&body, &ts(200, 0))["binding"], Value::Null);
}

#[tokio::test]
async fn a_done_newer_root_still_supersedes() {
    let d = deployment(two_pins(), "binding-done").await;
    let main = timeline(&d.state, "view=main&limit=50").await;
    let newer_id = main["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| {
            message["content"]
                .as_str()
                .is_some_and(|text| text.contains("second pin"))
        })
        .expect("newer root")["id"]
        .as_str()
        .expect("id")
        .to_owned();
    let (status, body) = call(
        &d.state,
        "POST",
        &format!("/api/v1/channels/{TEAM}/dismiss"),
        Some(json!({"messages": [newer_id]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let body = timeline(&d.state, "view=threads&limit=50").await;
    // Supersession is a binding fact, not a reading mark: Done changes nothing.
    assert_eq!(
        summary_of(&body, &ts(100, 0))["binding"]["state"],
        json!("superseded")
    );
    assert_eq!(summary_of(&body, &ts(300, 0))["root_done"], json!(true));
}

#[tokio::test]
async fn a_delta_carries_newest_pins_for_the_page_to_strike_with() {
    let d = deployment(two_pins(), "binding-delta").await;
    let first = timeline(&d.state, "view=main&limit=50").await;
    let after = first["next_after"]
        .as_str()
        .expect("a forward cursor")
        .to_owned();
    settled(&d.state).await;

    // A third pin lands; the delta re-serves only what is new, and carries the pin fact.
    d.fake.with(|state| {
        let mut root = profiled(&ts(500, 0), OWNER, "Owner", "!@fake-agent third pin");
        thread(state, TEAM, &mut root, &[(ts(510, 0), "on it".into())]);
        state
            .history
            .get_mut(TEAM)
            .expect("history")
            .insert(0, root);
    });
    let body = timeline(&d.state, &format!("view=main&limit=50&after={after}")).await;
    assert_eq!(
        body["newest_pins"][0]["thread_id"],
        json!(ts(500, 0)),
        "{body}"
    );
    assert_eq!(body["newest_pins"][0]["agent"], json!("fake-agent"));
}

#[test]
fn bang_names_follow_the_registry_rule() {
    use vibe_talk::threads::bang_agent_of;
    assert_eq!(
        bang_agent_of("!@fake-agent please look"),
        Some("fake-agent")
    );
    assert_eq!(bang_agent_of(" !@fake-agent leading space"), None);
    for reserved in [
        "archive",
        "agents",
        "locks",
        "bridges",
        "aliases",
        "turnover-pins",
        "restore",
        "restore-reports",
        "lean-settings",
    ] {
        assert_eq!(
            bang_agent_of(&format!("!@{reserved} hi")),
            None,
            "{reserved}"
        );
    }
}
