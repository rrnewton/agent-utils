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

[[channels]]
id = "C0000OTHER"
label = "other"
writable = true
"#
    )
}

struct Deployment {
    state: AppState,
    fake: Fake,
    clock: Arc<ManualClock>,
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
    let state = vibe_talk::testing::with_message_cache(state, dir.path(), clock.clone()).await;
    Deployment {
        state,
        fake,
        clock,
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

async fn timeline_channel(state: &AppState, channel: &str, query: &str) -> Value {
    let (status, body) = call(
        state,
        "GET",
        &format!("/api/v1/channels/{channel}/timeline?{query}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// A decoupled fill finished (`#3204`, as `message_cache_serve`'s
/// `filled`): its behind reads ended and the writer caught up, and
/// neither a landed page nor a spent refresh schedule is left behind.
async fn filled(state: &AppState) {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while state.message_cache.any_refresh_running() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the behind reads finished");
    settled(state).await;
    state.landed.age(std::time::Duration::from_secs(3600));
    state
        .refresh_schedule
        .age(std::time::Duration::from_secs(3600));
}

/// One untagged HTTP timeline read taken to the copy its behind read
/// lands (`#3204`): the handler answers the held copy (or a dated
/// empty page) at once, so a binding assertion first lets that read
/// finish, with the schedule aged so it really runs, then re-reads.
/// The route stays the subject — binding and `newest_pins` are its
/// facts pass, which an internal in-band read never runs.
async fn timeline(state: &AppState, query: &str) -> Value {
    landed_channel(state, TEAM, query).await
}

async fn landed_channel(state: &AppState, channel: &str, query: &str) -> Value {
    filled(state).await;
    timeline_channel(state, channel, query).await;
    filled(state).await;
    timeline_channel(state, channel, query).await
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
        plain.get("binding").is_none_or(Value::is_null),
        "an unbound summary carries no binding state: {plain}"
    );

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
    assert!(
        body["threads"]
            .as_array()
            .expect("threads")
            .iter()
            .all(|summary| summary["id"] != json!(ts(300, 0))),
        "the answer itself carries the newer summary, so the scan is not what superseded: {body}"
    );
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

#[tokio::test]
async fn a_same_millisecond_tie_breaks_by_numeric_id() {
    let mut state = FakeState::default();
    let mut older = profiled(&ts(100, 100_000), OWNER, "Owner", "!@fake-agent older tie");
    thread(
        &mut state,
        TEAM,
        &mut older,
        &[(ts(110, 0), "on it".into())],
    );
    let mut newer = profiled(&ts(100, 100_900), OWNER, "Owner", "!@fake-agent newer tie");
    thread(
        &mut state,
        TEAM,
        &mut newer,
        &[(ts(120, 0), "on it".into())],
    );
    state.history.insert(TEAM.to_owned(), vec![newer, older]);
    let d = deployment(state, "binding-tie").await;

    let body = timeline(&d.state, "view=threads&limit=50").await;
    assert_eq!(
        summary_of(&body, &ts(100, 100_000))["binding"]["state"],
        json!("superseded"),
        "the lower numeric id at the same millisecond was not superseded"
    );
    assert_eq!(
        summary_of(&body, &ts(100, 100_900))["binding"]["state"],
        json!("pinned")
    );
}

#[tokio::test]
async fn a_deleted_newer_root_unstrikes_the_older() {
    let d = deployment(two_pins(), "binding-deleted").await;
    timeline(&d.state, "view=main&limit=50").await;
    settled(&d.state).await;
    let struck = timeline(&d.state, "view=threads&limit=50").await;
    assert_eq!(
        summary_of(&struck, &ts(100, 0))["binding"]["state"],
        json!("superseded")
    );

    // The newer root is deleted upstream. Absence deletes a held row only once it is
    // seen strictly before the listing and below the settled band, so the clock first
    // advances past the 600 s settle; then the Main reads prove the absence and the
    // cache tombstones the row, and the bounded scan no longer finds its pin.
    d.fake.with(|state| {
        state
            .history
            .get_mut(TEAM)
            .expect("history")
            .retain(|message| message["ts"] != json!(ts(300, 0)));
        state.replies.remove(&(TEAM.to_owned(), ts(300, 0)));
    });
    d.clock.advance(601_000);
    timeline(&d.state, "view=main&limit=50").await;
    settled(&d.state).await;
    timeline(&d.state, "view=main&limit=50").await;
    settled(&d.state).await;

    let body = timeline(&d.state, "view=threads&limit=50").await;
    assert_eq!(
        summary_of(&body, &ts(100, 0))["binding"]["state"],
        json!("pinned"),
        "a deleted newer root still strikes"
    );
}

#[tokio::test]
async fn binding_costs_no_provider_reads() {
    // The same thread shapes with and without pins: the threads read asks the provider
    // for exactly the same calls either way (no added conversations.replies).
    let bound = deployment(two_pins(), "binding-calls-bound").await;
    timeline(&bound.state, "view=threads&limit=50").await;
    let mut plain_state = FakeState::default();
    for (root_ts, reply_ts) in [
        (ts(100, 0), ts(110, 0)),
        (ts(200, 0), ts(210, 0)),
        (ts(300, 0), ts(310, 0)),
    ] {
        let mut root = profiled(&root_ts, OWNER, "Owner", "an ordinary root");
        thread(
            &mut plain_state,
            TEAM,
            &mut root,
            &[(reply_ts, "on it".into())],
        );
        plain_state
            .history
            .entry(TEAM.to_owned())
            .or_default()
            .insert(0, root);
    }
    let plain = deployment(plain_state, "binding-calls-plain").await;
    timeline(&plain.state, "view=threads&limit=50").await;
    // Both sides' behind reads finished, so the counters are whole:
    // a refresh still in flight on one side is not a call difference.
    filled(&bound.state).await;
    filled(&plain.state).await;
    for method in ["conversations.history", "conversations.replies"] {
        assert_eq!(
            bound.fake.calls(method),
            plain.fake.calls(method),
            "{method} calls differ with pins present"
        );
    }
    // And the cache scan itself: a page with no pins makes no pin read at all.
    assert_eq!(
        plain.state.message_cache.bang_pin_scans(),
        0,
        "a pinless page scanned"
    );
    assert!(
        bound.state.message_cache.bang_pin_scans() >= 1,
        "a pinned page never scanned"
    );
}

#[tokio::test]
async fn root_records_carry_explicit_null_and_replies_omit_the_key() {
    let d = deployment(two_pins(), "binding-null-vs-absent").await;
    let body = timeline(&d.state, "view=threads&limit=50").await;
    let plain = summary_of(&body, &ts(200, 0));
    let root_thread = plain["root"]["thread"].as_object().expect("root record");
    assert!(
        root_thread.contains_key("binding"),
        "facts-path root omits binding: {plain}"
    );
    assert_eq!(root_thread["binding"], Value::Null);

    let thread_body = timeline(
        &d.state,
        &format!("view=thread&thread_id={}&limit=50", ts(200, 0)),
    )
    .await;
    let reply = thread_body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| message["thread"]["is_root"] == json!(false))
        .expect("a reply");
    assert!(
        !reply["thread"]
            .as_object()
            .expect("record")
            .contains_key("binding"),
        "a reply's record carries a binding key: {reply}"
    );

    // A root served off the facts path (the messages window, which never runs the
    // facts pass) omits the key: absent is "not computed", and the page keeps a held
    // binding across such a copy instead of clearing it.
    let (status, window) = call(
        &d.state,
        "GET",
        &format!("/api/v1/channels/{TEAM}/messages?limit=50"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{window}");
    let window_root = window["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| {
            message["content"]
                .as_str()
                .is_some_and(|text| text.contains("ordinary thread"))
        })
        .expect("the plain root in the window");
    assert!(
        !window_root["thread"]
            .as_object()
            .expect("record")
            .contains_key("binding"),
        "an off-facts root copy carries a binding key: {window_root}"
    );
}

#[tokio::test]
async fn with_no_cache_the_answer_pins_alone_supersede() {
    // No message cache: the bounded scan cannot run, and the pins in the answer itself
    // still resolve (the no-cache server sends in-answer pins only).
    let fake = Fake::start(two_pins(), 20).await;
    let (mut state, _discord, _store) =
        vibe_talk::testing::state_with_store_from_toml(&config_text(&fake.base));
    state.replace_providers(Arc::new(
        ChatRouter::from_config(&state.config).expect("providers"),
    ));
    // No copy subsystem is expected here, so this read keeps the
    // in-band path (`miss_timeline` dates nothing): the raw route,
    // not `timeline`'s landed re-read.
    let body = timeline_channel(&state, TEAM, "view=threads&limit=50").await;
    assert_eq!(
        summary_of(&body, &ts(100, 0))["binding"]["state"],
        json!("superseded")
    );
    assert_eq!(body["newest_pins"][0]["thread_id"], json!(ts(300, 0)));
}

#[tokio::test]
async fn the_pin_scan_examines_at_most_2000_rows_and_a_cap_hit_stays_pinned() {
    use vibe_talk::cache::{ChanKey, Incoming, Observation, Scope as CacheScope};
    use vibe_talk::model::{ChannelId, Message, MessageId, UserId};
    use vibe_talk::threads::MessageThread;

    let d = deployment(two_pins(), "binding-cap").await;
    timeline(&d.state, "view=main&limit=50").await;
    settled(&d.state).await;
    let cache = d.state.message_cache.cache().expect("a cache");
    let chan = ChanKey::new("slack", TEAM);
    // Ids minted from their instants: rows::created_ms reads the id's snowflake time
    // first, so a bare "1000" would date every row to 2015 and the scan would miss them.
    let root = |at_ms: i64, text: &str, thread_id: &str| Message {
        system: None,
        edited_timestamp: None,
        mentions: Vec::new(),
        upstream_url: None,
        upstream_app_url: None,
        op_key: None,
        observed_ms: None,
        thread: Some(MessageThread {
            class: None,
            system: None,
            id: thread_id.to_owned(),
            root_message_id: Some(MessageId::at_time_ms(at_ms)),
            is_root: true,
            broadcast: false,
            reply_count: Some(1),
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
        }),
        id: MessageId::at_time_ms(at_ms),
        channel_id: ChannelId(TEAM.to_owned()),
        author: "Owner".to_owned(),
        author_id: UserId(OWNER.to_owned()),
        author_is_bot: false,
        timestamp: vibe_talk::clock::iso_from_ms(at_ms),
        spoken_time: String::new(),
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
        sent_refs: Vec::new(),
        sent_vestigial: false,
    };
    // An older pin, its superseder a minute later, then 2,005 filler roots newer than
    // both: the newest-first scan spends its 2,000 examined rows on filler and never
    // reaches the superseder.
    let t0 = BASE_SECS * 1000;
    let mut rows = vec![
        Incoming::new(root(t0, "!@fake-agent older", "t-old"), CacheScope::Main),
        Incoming::new(
            root(t0 + 60_000, "!@fake-agent newer", "t-new"),
            CacheScope::Main,
        ),
    ];
    for n in 0..2005_i64 {
        rows.push(Incoming::new(
            root(t0 + 120_000 + n * 60_000, "filler", &format!("t-f{n}")),
            CacheScope::Main,
        ));
    }
    cache.offer(
        chan.clone(),
        cache.stamp(&chan),
        Observation::Rows {
            rows,
            scope: None,
            observed_ms: t0 + 200_000_000,
        },
    );
    assert!(
        cache.quiesce_blocking(std::time::Duration::from_secs(20)),
        "the writer caught up"
    );
    let agents: std::collections::HashSet<String> = ["fake-agent".to_owned()].into_iter().collect();
    let (pins, examined) = cache
        .bang_pins(
            &chan,
            t0 - 1,
            &agents,
            &vibe_talk::classification::Excluded::default(),
        )
        .served()
        .expect("the pin scan answers");
    assert_eq!(examined, 2000, "the scan examined past its cap");
    assert!(
        pins.is_empty(),
        "a superseder past the cap was found: {pins:?}"
    );
    // Within the cap the same scan finds the superseder: a second channel holding the
    // same two pins and only ten filler roots after them.
    let chan2 = ChanKey::new("slack", "C0000OTHER");
    let mut rows2 = vec![
        Incoming::new(root(t0, "!@fake-agent older", "t-old"), CacheScope::Main),
        Incoming::new(
            root(t0 + 60_000, "!@fake-agent newer", "t-new"),
            CacheScope::Main,
        ),
    ];
    for n in 0..10_i64 {
        rows2.push(Incoming::new(
            root(t0 + 120_000 + n * 60_000, "filler", &format!("t-f{n}")),
            CacheScope::Main,
        ));
    }
    cache.offer(
        chan2.clone(),
        cache.stamp(&chan2),
        Observation::Rows {
            rows: rows2,
            scope: None,
            observed_ms: t0 + 200_000_000,
        },
    );
    assert!(
        cache.quiesce_blocking(std::time::Duration::from_secs(20)),
        "the writer caught up"
    );
    let (pins, examined) = cache
        .bang_pins(
            &chan2,
            t0 - 1,
            &agents,
            &vibe_talk::classification::Excluded::default(),
        )
        .served()
        .expect("the pin scan answers");
    assert!(examined <= 2000);
    assert_eq!(pins.len(), 2);
    assert_eq!(pins[0].thread_id, "t-new", "pins are not newest first");
}

#[tokio::test]
async fn a_second_round_of_pins_supersedes_across_reads() {
    // Two rounds of pins against one server and cache (the evidence scenes post a
    // second set into a channel the first set already pinned): the second round's
    // older pin is listed and struck by its newer pin, and the first round's newer
    // pin is struck by the second round's.
    let d = deployment(two_pins(), "binding-two-rounds").await;
    let first = timeline(&d.state, "view=threads&limit=50").await;
    assert_eq!(
        summary_of(&first, &ts(100, 0))["binding"]["state"],
        json!("superseded")
    );
    d.fake.with(|state| {
        let mut older = profiled(&ts(400, 0), OWNER, "Owner", "!@fake-agent third pin");
        thread(state, TEAM, &mut older, &[(ts(410, 0), "on it".into())]);
        let mut newer = profiled(&ts(500, 0), OWNER, "Owner", "!@fake-agent fourth pin");
        thread(state, TEAM, &mut newer, &[(ts(510, 0), "on it".into())]);
        let history = state.history.get_mut(TEAM).expect("history");
        history.insert(0, newer);
        history.insert(1, older);
    });
    // The threads read may answer cache-first; read until the refresh lands.
    let mut body = timeline(&d.state, "view=threads&limit=50").await;
    for _ in 0..20 {
        if body["threads"]
            .as_array()
            .is_some_and(|threads| threads.iter().any(|s| s["id"] == json!(ts(400, 0))))
        {
            break;
        }
        settled(&d.state).await;
        body = timeline(&d.state, "view=threads&limit=50").await;
    }
    assert_eq!(
        summary_of(&body, &ts(400, 0))["binding"]["state"],
        json!("superseded"),
        "the second round's older pin is not struck: {body}"
    );
    assert_eq!(
        summary_of(&body, &ts(500, 0))["binding"]["state"],
        json!("pinned")
    );
    assert_eq!(
        summary_of(&body, &ts(300, 0))["binding"]["state"],
        json!("superseded"),
        "the first round's newer pin was not struck by the second round"
    );
}

#[tokio::test]
async fn discord_two_rounds_of_pins_supersede_across_reads() {
    // The evidence scenes' shape against the Discord fake: round one pins, a threads
    // read, round two pins again through the real post route, then threads reads
    // until the refresh lands. The second round's older pin must be listed and struck.
    use vibe_talk::testing::{self, ManualClock, TempDir, WRITE_CHANNEL};

    let dir = TempDir::new("binding-discord-two-rounds");
    let (state, _fake, _voice) = testing::state_from_toml(&testing::config_toml());
    let clock = ManualClock::at(BASE_SECS * 1000 + 3_600_000);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    let channel = WRITE_CHANNEL;

    let post = |text: &str, thread_id: Option<String>| {
        let state = state.clone();
        let text = text.to_owned();
        async move {
            let (status, body) = call(
                &state,
                "POST",
                &format!("/api/v1/channels/{channel}/reply"),
                Some(json!({"text": text, "thread_id": thread_id})),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            body["posted"]["id"].as_str().expect("posted id").to_owned()
        }
    };
    let pin_round = |older_text: &str, newer_text: &str| {
        let post = &post;
        let older_text = older_text.to_owned();
        let newer_text = newer_text.to_owned();
        async move {
            let older = post(&older_text, None).await;
            post("on it", Some(older.clone())).await;
            let newer = post(&newer_text, None).await;
            post("on it", Some(newer.clone())).await;
            (older, newer)
        }
    };
    let threads = |state: &AppState| {
        let state = state.clone();
        async move { landed_channel(&state, channel, "view=threads&limit=50").await }
    };

    let (older1, newer1) = pin_round("!@fake-agent first pin", "!@fake-agent second pin").await;
    let first = threads(&state).await;
    assert_eq!(
        summary_of(&first, &older1)["binding"]["state"],
        json!("superseded"),
        "{first}"
    );
    let (older2, newer2) = pin_round("!@fake-agent third pin", "!@fake-agent fourth pin").await;
    let mut body = threads(&state).await;
    for _ in 0..20 {
        if body["threads"]
            .as_array()
            .is_some_and(|threads| threads.iter().any(|s| s["id"] == json!(older2)))
        {
            break;
        }
        settled(&state).await;
        body = threads(&state).await;
    }
    assert_eq!(
        summary_of(&body, &older2)["binding"]["state"],
        json!("superseded"),
        "the second round's older pin is not struck: {body}"
    );
    assert_eq!(
        summary_of(&body, &newer2)["binding"]["state"],
        json!("pinned")
    );
    assert_eq!(
        summary_of(&body, &newer1)["binding"]["state"],
        json!("superseded"),
        "the first round's newer pin was not struck by the second round"
    );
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
