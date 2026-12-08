//! `#2884 vibe-talk-scheduled-send-and-drafts-list`: server-held scheduled sends, end to end
//! through the real router and the worker's own passes, on a clock the test moves by hand (no
//! wall-clock waits). A send fires once at its time; the same id is an idempotent retry; every
//! change is a compare-and-set on the version, so a claimed send cannot be changed; a restart with
//! a send in flight never posts it twice and never loses it; a send found late is held, never
//! posted late in the owner's name; a changed write token holds it; and only the write token
//! reaches any of it.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::{json, Value};
use tower::ServiceExt as _;
use vibe_talk::chat::{OpKeyCarrier, OpKeyDedupe};
use vibe_talk::contract::{ScheduledSend, ScheduledState};
use vibe_talk::discord::fake::FakeDiscord;
use vibe_talk::http::router;
use vibe_talk::scheduled::{self, Scheduled, LATE_GRACE_MS};
use vibe_talk::state::AppState;
use vibe_talk::store::{StateStore as _, StoredScheduledSend};
use vibe_talk::testing::{READ_TOKEN, WRITE_CHANNEL, WRITE_TOKEN};

/// The clock at the start of every case.
const T0: i64 = 1_700_000_000_000;
const MINUTE: i64 = 60_000;

struct Rig {
    app: axum::Router,
    state: AppState,
    discord: Arc<FakeDiscord>,
    clock: Arc<AtomicI64>,
}

impl Rig {
    fn new() -> Self {
        let (state, discord, _store) = vibe_talk::testing::state_with_store();
        let clock = Arc::new(AtomicI64::new(T0));
        let reading = Arc::clone(&clock);
        let state = AppState {
            scheduled: Arc::new(Scheduled::with_clock(WRITE_TOKEN, Box::new(move || reading.load(Ordering::SeqCst)))),
            ..state
        };
        Self { app: router(state.clone()), state, discord, clock }
    }

    fn at(&self, ms: i64) {
        self.clock.store(ms, Ordering::SeqCst);
    }

    async fn call(&self, method: &str, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
        let builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("accept", "application/json")
            .header("authorization", format!("Bearer {token}"));
        let request = match body {
            Some(json) => builder.header("content-type", "application/json").body(Body::from(json.to_string())),
            None => builder.body(Body::empty()),
        }
        .expect("request");
        let response = self.app.clone().oneshot(request).await.expect("router responds");
        let status = response.status();
        let bytes = response.into_body().collect().await.expect("body").to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn schedule(&self, id: &str, text: &str, at: i64) -> (StatusCode, Value) {
        self.call(
            "POST",
            "/api/v1/scheduled",
            WRITE_TOKEN,
            Some(json!({"id": id, "channel_id": WRITE_CHANNEL, "text": text, "send_at_ms": at, "device_label": "phone"})),
        )
        .await
    }

    async fn row(&self, id: &str) -> ScheduledSend {
        self.state.store.scheduled_send(id).await.expect("store").expect("held").send
    }

    async fn stored(&self, id: &str) -> StoredScheduledSend {
        self.state.store.scheduled_send(id).await.expect("store").expect("held")
    }

    /// Force the stored row into `to` (one compare-and-set), as a crash mid-post would leave it.
    async fn force(&self, id: &str, to: ScheduledState, attempt_ms: Option<i64>) {
        let held = self.stored(id).await;
        let mut next = held.clone();
        next.send.version += 1;
        next.send.state = to;
        next.send.attempt_ms = attempt_ms;
        assert!(self.state.store.swap_scheduled_send(held.send.version, &next).await.expect("store"));
    }

    fn posts(&self) -> Vec<String> {
        self.discord.posted().into_iter().map(|post| post.content).collect()
    }
}

#[tokio::test]
async fn a_scheduled_send_fires_once_at_its_time_and_says_so() {
    let rig = Rig::new();
    let mut live = rig.state.live.subscribe_scheduled();
    let (status, body) = rig.schedule("sched-a1", "good morning", T0 + 10 * MINUTE).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["state"], "pending");
    assert_eq!(live.try_recv().expect("a live event for the new send").send.state, ScheduledState::Pending);

    assert_eq!(scheduled::run_due(&rig.state).await.expect("pass"), 0, "a send went before its time");
    assert!(rig.posts().is_empty());
    rig.at(T0 + 10 * MINUTE);
    assert_eq!(scheduled::run_due(&rig.state).await.expect("pass"), 1);
    assert_eq!(rig.posts(), vec!["good morning".to_owned()], "the send did not post once, as written");
    let row = rig.row("sched-a1").await;
    assert_eq!(row.state, ScheduledState::Sent);
    assert_eq!(row.outcome.expect("an outcome").posted.len(), 1, "the posted message is not named");
    scheduled::run_due(&rig.state).await.expect("pass");
    assert_eq!(rig.posts().len(), 1, "a second pass posted it again");
}

#[tokio::test]
async fn the_same_id_is_an_idempotent_retry_and_other_words_under_it_are_refused() {
    let rig = Rig::new();
    let (first, body) = rig.schedule("sched-b1", "hello", T0 + 5 * MINUTE).await;
    assert_eq!(first, StatusCode::CREATED);
    let (again, same) = rig.schedule("sched-b1", "hello", T0 + 5 * MINUTE).await;
    assert_eq!(again, StatusCode::OK, "a retry of the same send was not answered as held");
    assert_eq!(same, body);
    let (other, refused) = rig.schedule("sched-b1", "other words", T0 + 5 * MINUTE).await;
    assert_eq!(other, StatusCode::CONFLICT);
    assert_eq!(refused["error"], "key_reused");
    let (_, list) = rig.call("GET", "/api/v1/scheduled", WRITE_TOKEN, None).await;
    assert_eq!(list["sends"].as_array().map(Vec::len), Some(1), "a retry scheduled a second send");
}

#[tokio::test]
async fn every_change_is_a_compare_and_set_and_a_claimed_send_cannot_be_changed() {
    let rig = Rig::new();
    rig.schedule("sched-c1", "draft one", T0 + 10 * MINUTE).await;
    let (status, edited) = rig
        .call("PATCH", "/api/v1/scheduled/sched-c1", WRITE_TOKEN, Some(json!({"version": 1, "text": "draft two"})))
        .await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    assert_eq!((edited["version"].as_i64(), edited["text"].as_str()), (Some(2), Some("draft two")));
    // A device that saw version 1 loses: nothing it asks for happens.
    let (stale, refused) = rig
        .call("PATCH", "/api/v1/scheduled/sched-c1", WRITE_TOKEN, Some(json!({"version": 1, "text": "draft three"})))
        .await;
    assert_eq!((stale, refused["error"].as_str()), (StatusCode::CONFLICT, Some("scheduled_changed")));
    assert_eq!(rig.row("sched-c1").await.text, "draft two");

    // The worker's claim wins the race: once it is sending, no edit, cancel or send-now touches it.
    rig.force("sched-c1", ScheduledState::Sending, Some(T0)).await;
    for (method, uri, body) in [
        ("PATCH", "/api/v1/scheduled/sched-c1", json!({"version": 3, "text": "too late"})),
        ("POST", "/api/v1/scheduled/sched-c1/cancel", json!({"version": 3})),
        ("POST", "/api/v1/scheduled/sched-c1/send-now", json!({"version": 3})),
    ] {
        let (status, answer) = rig.call(method, uri, WRITE_TOKEN, Some(body)).await;
        assert_eq!((status, answer["error"].as_str()), (StatusCode::CONFLICT, Some("scheduled_settled")), "{method} {uri}");
    }
    assert_eq!(rig.row("sched-c1").await.state, ScheduledState::Sending);
}

#[tokio::test]
async fn cancel_stops_it_and_send_now_posts_at_once() {
    let rig = Rig::new();
    rig.schedule("sched-d1", "never mind", T0 + 30 * MINUTE).await;
    let (status, cancelled) = rig.call("POST", "/api/v1/scheduled/sched-d1/cancel", WRITE_TOKEN, Some(json!({"version": 1}))).await;
    assert_eq!((status, cancelled["state"].as_str()), (StatusCode::OK, Some("cancelled")));
    rig.at(T0 + 31 * MINUTE);
    scheduled::run_due(&rig.state).await.expect("pass");
    assert!(rig.posts().is_empty(), "a cancelled send posted");

    rig.schedule("sched-d2", "right now", T0 + 60 * MINUTE).await;
    let (status, due) = rig.call("POST", "/api/v1/scheduled/sched-d2/send-now", WRITE_TOKEN, Some(json!({"version": 1}))).await;
    assert_eq!(status, StatusCode::OK, "{due}");
    scheduled::run_due(&rig.state).await.expect("pass");
    assert_eq!(rig.posts(), vec!["right now".to_owned()]);
    assert_eq!(rig.row("sched-d2").await.state, ScheduledState::Sent);
}

#[tokio::test]
async fn a_restart_with_a_send_in_flight_never_posts_it_twice_and_never_loses_it() {
    // It went, and the post-key record knows: settled from the record, nothing posted again.
    let rig = Rig::new();
    rig.schedule("sched-e1", "went before the crash", T0 + MINUTE).await;
    rig.at(T0 + MINUTE);
    scheduled::run_due(&rig.state).await.expect("pass");
    assert_eq!(rig.posts().len(), 1);
    rig.force("sched-e1", ScheduledState::Sending, Some(T0 + MINUTE)).await;
    assert_eq!(scheduled::reconcile(&rig.state).await.expect("reconcile"), 1);
    assert_eq!(rig.row("sched-e1").await.state, ScheduledState::Sent, "the record's answer was not used");
    scheduled::run_due(&rig.state).await.expect("pass");
    assert_eq!(rig.posts().len(), 1, "a send that went before the crash went again");

    // Nobody knows, and the provider dedupes the key: it goes again under the same key, once.
    let rig = Rig::new();
    rig.discord.carry_op_keys(OpKeyCarrier { carried: true, dedupes: OpKeyDedupe::Always, readable: false });
    rig.schedule("sched-e2", "claimed, never posted", T0 + MINUTE).await;
    rig.at(T0 + MINUTE);
    rig.force("sched-e2", ScheduledState::Sending, Some(T0 + MINUTE)).await;
    scheduled::reconcile(&rig.state).await.expect("reconcile");
    assert_eq!(rig.row("sched-e2").await.state, ScheduledState::Pending, "a safe repeat was not re-armed");
    scheduled::run_due(&rig.state).await.expect("pass");
    assert_eq!(rig.posts(), vec!["claimed, never posted".to_owned()], "the lost send was lost");

    // Nobody knows and the provider would post a repeat: uncertain, held for the owner, never sent blind.
    let rig = Rig::new();
    rig.schedule("sched-e3", "maybe went", T0 + MINUTE).await;
    rig.at(T0 + MINUTE);
    rig.force("sched-e3", ScheduledState::Sending, Some(T0 + MINUTE)).await;
    scheduled::reconcile(&rig.state).await.expect("reconcile");
    let row = rig.row("sched-e3").await;
    assert_eq!(row.state, ScheduledState::Uncertain);
    assert!(row.outcome.and_then(|outcome| outcome.detail).is_some_and(|detail| detail.contains("may have gone") || detail.contains("whether it went")));
    scheduled::run_due(&rig.state).await.expect("pass");
    assert!(rig.posts().is_empty(), "an uncertain send was posted without the owner");
    // The owner's own tap posts it, under a key of its own.
    let version = rig.row("sched-e3").await.version;
    let (status, _) = rig.call("POST", "/api/v1/scheduled/sched-e3/send-now", WRITE_TOKEN, Some(json!({"version": version}))).await;
    assert_eq!(status, StatusCode::OK);
    scheduled::run_due(&rig.state).await.expect("pass");
    assert_eq!(rig.posts(), vec!["maybe went".to_owned()]);
    assert_ne!(rig.stored("sched-e3").await.attempt_key.as_deref(), Some("sched-e3"), "the owner's repeat reused the first key");
}

#[tokio::test]
async fn a_send_found_past_the_grace_is_missed_not_posted_late() {
    let rig = Rig::new();
    rig.schedule("sched-f1", "late by a lot", T0 + MINUTE).await;
    rig.schedule("sched-f2", "late by a little", T0 + 2 * MINUTE).await;
    rig.at(T0 + MINUTE + LATE_GRACE_MS + MINUTE);
    scheduled::run_due(&rig.state).await.expect("pass");
    assert_eq!(rig.row("sched-f1").await.state, ScheduledState::Missed, "a send far past its time was not held");
    assert_eq!(rig.row("sched-f2").await.state, ScheduledState::Sent, "a send within the grace was not posted");
    assert_eq!(rig.posts(), vec!["late by a little".to_owned()]);
    // Missed is the owner's to act on: an edit to a time ahead puts it back.
    let version = rig.row("sched-f1").await.version;
    let ahead = T0 + MINUTE + LATE_GRACE_MS + 10 * MINUTE;
    let (status, edited) = rig
        .call("PATCH", "/api/v1/scheduled/sched-f1", WRITE_TOKEN, Some(json!({"version": version, "send_at_ms": ahead})))
        .await;
    assert_eq!((status, edited["state"].as_str()), (StatusCode::OK, Some("pending")), "{edited}");
}

#[tokio::test]
async fn a_refusal_fails_it_with_the_words_kept() {
    let rig = Rig::new();
    rig.discord.refuse_post_after(0, 403, r#"{"message":"Missing Permissions","code":50013}"#);
    rig.schedule("sched-g1", "keep these words", T0 + MINUTE).await;
    rig.at(T0 + MINUTE);
    scheduled::run_due(&rig.state).await.expect("pass");
    let row = rig.row("sched-g1").await;
    assert_eq!(row.state, ScheduledState::Failed);
    assert_eq!(row.text, "keep these words");
    assert!(row.outcome.and_then(|outcome| outcome.detail).is_some(), "a failure that says nothing");
}

#[tokio::test]
async fn a_send_scheduled_under_a_replaced_write_token_is_held() {
    let rig = Rig::new();
    rig.schedule("sched-h1", "from an old token", T0 + MINUTE).await;
    let held = rig.stored("sched-h1").await;
    let mut next = held.clone();
    next.send.version += 1;
    next.authorized_by = scheduled::token_fingerprint("a token since rotated away");
    assert!(rig.state.store.swap_scheduled_send(held.send.version, &next).await.expect("store"));
    rig.at(T0 + MINUTE);
    scheduled::run_due(&rig.state).await.expect("pass");
    assert_eq!(rig.row("sched-h1").await.state, ScheduledState::Held);
    assert!(rig.posts().is_empty(), "a send from a replaced token posted");
}

#[tokio::test]
async fn the_time_window_and_the_words_are_checked() {
    let rig = Rig::new();
    let (soon, body) = rig.schedule("sched-i1", "too soon", T0 + 1_000).await;
    assert_eq!((soon, body["error"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid_scheduled_send")));
    let (far, _) = rig.schedule("sched-i2", "too far", T0 + 31 * 24 * 60 * MINUTE).await;
    assert_eq!(far, StatusCode::BAD_REQUEST);
    let (empty, _) = rig.schedule("sched-i3", "   ", T0 + 5 * MINUTE).await;
    assert_eq!(empty, StatusCode::BAD_REQUEST);
    let (bad_id, _) = rig.schedule("not ok!", "words", T0 + 5 * MINUTE).await;
    assert_eq!(bad_id, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn only_the_write_token_reaches_scheduled_sends() {
    let rig = Rig::new();
    let (read, _) = rig.call("GET", "/api/v1/scheduled", READ_TOKEN, None).await;
    assert_eq!(read, StatusCode::FORBIDDEN);
    let (post, _) = rig
        .call(
            "POST",
            "/api/v1/scheduled",
            READ_TOKEN,
            Some(json!({"id": "sched-j1", "channel_id": WRITE_CHANNEL, "text": "x", "send_at_ms": T0 + 5 * MINUTE})),
        )
        .await;
    assert_eq!(post, StatusCode::FORBIDDEN);
    assert!(rig.state.store.scheduled_sends().await.expect("store").is_empty(), "a read token scheduled a send");
}

#[tokio::test]
async fn with_no_store_nothing_is_scheduled() {
    let (state, discord) = vibe_talk::testing::state_with(Arc::new(vibe_talk::store::disabled::DisabledStore));
    let app = router(state);
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/scheduled")
        .header("authorization", format!("Bearer {WRITE_TOKEN}"))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"id": "sched-k1", "channel_id": WRITE_CHANNEL, "text": "x", "send_at_ms": vibe_talk::store::now_ms() + 5 * MINUTE})
                .to_string(),
        ))
        .expect("request");
    let response = app.oneshot(request).await.expect("router responds");
    assert!(!response.status().is_success(), "a server with no store said it scheduled a send");
    assert!(discord.posted().is_empty());
}
