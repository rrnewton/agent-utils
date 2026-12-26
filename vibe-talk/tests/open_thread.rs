//! `#2858 vibe-talk-discord-bridge-open-threads` viewer slice: opening a thread in a
//! thread-container channel through the real reply route, counted on the fake. The wire
//! itself is counted in `src/discord/threads.rs`; here the route, the send ledger and
//! the fake a browser walk serves are what is proved.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::{json, Value};
use tower::ServiceExt as _;
use vibe_talk::chat::ChatClient;
use vibe_talk::discord::fake::FakeDiscord;
use vibe_talk::model::ChannelId;
use vibe_talk::providers::ChatRouter;
use vibe_talk::state::AppState;
use vibe_talk::testing::{self, CountingChat, WRITE_CHANNEL, WRITE_TOKEN};

async fn call(
    state: &AppState,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {WRITE_TOKEN}"))
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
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

async fn post(state: &AppState, uri: &str, body: Value) -> (StatusCode, Value) {
    call(state, "POST", uri, Some(body)).await
}

fn reply() -> String {
    format!("/api/v1/channels/{WRITE_CHANNEL}/reply")
}

fn channel() -> ChannelId {
    ChannelId(WRITE_CHANNEL.to_owned())
}

fn counted() -> (AppState, Arc<FakeDiscord>, Arc<CountingChat>) {
    let (mut state, fake) = testing::state();
    let counting = Arc::new(CountingChat::new(Arc::clone(&fake) as Arc<dyn ChatClient>));
    state.replace_providers(Arc::new(
        ChatRouter::single(counting.clone(), "discord", 0).with_fake(fake.clone()),
    ));
    (state, fake, counting)
}

/// A forum holding one earlier thread, seeded as a browser walk seeds it: through
/// the fake-seed route's own container flag.
async fn forum() -> (AppState, Arc<FakeDiscord>, Arc<CountingChat>) {
    let (state, fake, counting) = counted();
    let (status, seeded) = post(
        &state,
        &format!("/api/v1/channels/{WRITE_CHANNEL}/fake-seed"),
        json!({"author": "someone", "text": "an earlier thread", "thread_container": true,
               "thread_id": "9001", "thread_root": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{seeded}");
    (state, fake, counting)
}

async fn threads(state: &AppState) -> Vec<Value> {
    let (status, body) = call(
        state,
        "GET",
        &format!("/api/v1/channels/{WRITE_CHANNEL}/timeline?view=threads"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["threads"].as_array().expect("threads").clone()
}

fn ids(answer: &Value) -> Vec<String> {
    answer["parts"]
        .as_array()
        .expect("parts")
        .iter()
        .map(|part| part["id"].as_str().expect("id").to_owned())
        .collect()
}

#[tokio::test]
async fn opening_a_thread_answers_its_root_and_thread_once_however_often_retried() {
    let (state, fake, counting) = forum().await;
    let body = json!({"text": "the first words", "open_thread_title": "A new topic",
                      "idempotency_key": "open-thread-1"});
    let (status, answer) = post(&state, &reply(), body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["posted"]["thread"]["is_root"], true, "{answer}");
    let thread = answer["posted"]["thread"]["id"]
        .as_str()
        .expect("the new thread")
        .to_owned();
    assert_eq!(
        answer["posted"]["id"], thread,
        "one root, under its thread's id"
    );
    assert_eq!(counting.count("open_thread"), 1);
    assert_eq!(fake.posted().len(), 1);

    // The same send under its key: the first answer, and nothing more made.
    let (status, again) = post(&state, &reply(), body).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(ids(&again), ids(&answer));
    assert_eq!(again["posted"]["thread"]["id"], thread);
    assert_eq!(counting.count("open_thread"), 1);
    assert_eq!(fake.posted().len(), 1);

    // The same key and words under another title are another post, refused as such:
    // a title is content, not placement.
    let (status, reused) = post(
        &state,
        &reply(),
        json!({"text": "the first words", "open_thread_title": "Another topic",
               "idempotency_key": "open-thread-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reused}");
    assert_eq!(reused["error"], "key_reused", "{reused}");
    assert_eq!(counting.count("open_thread"), 1);

    let listed = threads(&state).await;
    assert_eq!(listed.len(), 2, "{listed:?}");
    let opened = listed
        .iter()
        .find(|held| held["id"] == thread)
        .expect("the new thread listed");
    assert_eq!(
        opened["title"], "A new topic",
        "the title, not the root's text"
    );

    // A reply inside it posts exactly one message there.
    let (status, replied) = post(
        &state,
        &reply(),
        json!({"text": "inside it", "thread_id": thread, "idempotency_key": "open-thread-2"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replied}");
    assert_eq!(replied["posted"]["thread"]["id"], thread);
    assert_eq!(fake.posted().len(), 2);
}

#[tokio::test]
async fn an_accepted_opening_is_read_back_from_its_outcome_and_a_long_one_stays_inside() {
    let (state, fake, counting) = forum().await;
    // The page's own two phases, a title typed with room around it: trimmed once, so
    // the outcome ask names the same post.
    let body = json!({"text": "accepted words", "open_thread_title": "  Accepted topic  ",
                      "idempotency_key": "open-accepted"});
    let (status, accepted) = post(&state, &format!("{}?ack=accepted", reply()), body.clone()).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    assert_eq!(accepted["parts"], 1);
    let (status, outcome) = post(
        &state,
        &format!("/api/v1/channels/{WRITE_CHANNEL}/reply/outcome?wait=5"),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{outcome}");
    assert_eq!(outcome["posted"]["thread"]["is_root"], true, "{outcome}");
    assert_eq!(counting.count("open_thread"), 1);
    assert!(
        threads(&state)
            .await
            .iter()
            .any(|held| held["title"] == "Accepted topic"),
        "the trimmed title"
    );

    // A post cut in parts opens one thread and puts every part inside it.
    let mut text = String::new();
    let mut run = 0;
    while text.len() < 4_500 {
        run += 1;
        text.push_str(&format!(
            "Paragraph {run} says what was written about the deploy, in plain words. "
        ));
        if run % 4 == 0 {
            text.push_str("\n\n");
        }
    }
    let (status, long) = post(
        &state,
        &reply(),
        json!({"text": text, "open_thread_title": "A long topic",
               "idempotency_key": "open-long"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{long}");
    let parts = long["parts"].as_array().expect("parts");
    assert!(parts.len() >= 3, "the fixture was not cut: {}", parts.len());
    let thread = parts[0]["thread"]["id"].clone();
    assert!(
        parts.iter().all(|part| part["thread"]["id"] == thread),
        "every part inside the one thread: {long}"
    );
    assert_eq!(
        counting.count("open_thread"),
        2,
        "one opening for the long post"
    );
    assert_eq!(
        counting.count("post_in_thread_keyed_marked"),
        parts.len() - 1
    );
    assert_eq!(fake.posted().len(), 1 + parts.len());
    assert_eq!(threads(&state).await.len(), 3);
}

#[tokio::test]
async fn a_missing_permission_names_what_the_bot_needs_and_lists_no_new_thread() {
    let (state, fake, counting) = forum().await;
    fake.refuse_thread_creation(&channel());
    assert_eq!(threads(&state).await.len(), 1);
    let (status, answer) = post(
        &state,
        &reply(),
        json!({"text": "words", "open_thread_title": "A topic",
               "idempotency_key": "open-refused"}),
    )
    .await;
    assert_eq!(status, StatusCode::MULTI_STATUS, "{answer}");
    assert_eq!(answer["posted"], 0);
    let detail = answer["detail"].as_str().expect("why");
    assert!(detail.contains("CREATE_PUBLIC_THREADS"), "{detail}");
    assert!(detail.contains("SEND_MESSAGES_IN_THREADS"), "{detail}");
    assert_eq!(counting.count("open_thread"), 1);
    assert!(fake.posted().is_empty());
    assert_eq!(threads(&state).await.len(), 1, "no new thread afterwards");
}

#[tokio::test]
async fn a_text_channel_and_a_confused_or_titleless_opening_post_nothing() {
    // No provider call at all in a text channel: the kind is answered from memory.
    let (state, fake, counting) = counted();
    fake.seed(&channel(), "someone", "plain words");
    let (status, answer) = post(
        &state,
        &reply(),
        json!({"text": "words", "open_thread_title": "A topic",
               "idempotency_key": "open-text"}),
    )
    .await;
    assert_ne!(status, StatusCode::OK, "{answer}");
    assert!(
        answer["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("not a thread-only")),
        "{answer}"
    );
    assert!(counting.calls().is_empty(), "{:?}", counting.calls());
    assert!(fake.posted().is_empty());
    // And its timeline says nothing about containers.
    let (status, page) = call(
        &state,
        "GET",
        &format!("/api/v1/channels/{WRITE_CHANNEL}/timeline?view=main"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert!(page.get("thread_container").is_none(), "{page}");

    let (state, fake, counting) = forum().await;
    for (key, extra) in [
        ("open-c1", json!({"thread_id": "9001"})),
        ("open-c2", json!({"reply_to": "9001"})),
        ("open-c3", json!({"post_to_main": true})),
        ("open-c4", json!({"open_thread_title": "   "})),
        ("open-c5", json!({"open_thread_title": "a\u{7}topic"})),
    ] {
        let mut body = json!({"text": "words", "open_thread_title": "A topic",
                              "idempotency_key": key});
        for (name, value) in extra.as_object().expect("an object") {
            body[name] = value.clone();
        }
        let (status, answer) = post(&state, &reply(), body).await;
        assert_ne!(status, StatusCode::OK, "{key}: {answer}");
        assert_ne!(status, StatusCode::MULTI_STATUS, "{key}: {answer}");
    }
    assert_eq!(counting.count("open_thread"), 0);
    assert!(fake.posted().is_empty());

    // A top-level post in the container is still refused rather than listed, and the
    // served timeline names the container outright.
    let (status, answer) = post(&state, &reply(), json!({"text": "top level"})).await;
    assert_eq!(status, StatusCode::MULTI_STATUS, "{answer}");
    assert_eq!(answer["posted"], 0);
    let (status, page) = call(
        &state,
        "GET",
        &format!("/api/v1/channels/{WRITE_CHANNEL}/timeline?view=main"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["thread_container"], true, "{page}");
    assert_eq!(page["messages"].as_array().expect("roots").len(), 1);
}

#[tokio::test]
async fn a_forum_name_classes_a_rooted_thread_and_a_derived_title_doesnt() {
    // `#3453`. Discord names a forum thread apart from its first message,
    // and the list carries both, so a weekly thread whose own record was
    // lost has to class from that name even though its root is right there.
    // This fixture is the one that can prove it: the cache-serve Discord
    // deployments title a summary from the root, which is exactly the shape
    // that can't. The thread opens on the fake directly, because the
    // scenario is a thread the provider already holds.
    let (state, fake, _counting) = forum().await;
    let weekly = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    let rooted = fake
        .open_thread(&channel(), &weekly, "what does a widget mean?", None)
        .await
        .expect("the forum opens it");
    let forum_thread = rooted.id.0.clone();
    // The control: a name that's exactly what this server derives from the
    // root's first line is conversation about the title, not the thread.
    let quoted = vibe_talk::system_threads::glossary_definition_title("2026-12-28");
    let conversation = fake
        .open_thread(
            &channel(),
            &quoted,
            &format!("{quoted}\nwhat does it do?"),
            None,
        )
        .await
        .expect("the forum opens it");
    let conversation = conversation.id.0.clone();
    for thread in [&forum_thread, &conversation] {
        assert!(
            state
                .store
                .system_thread(&channel(), thread)
                .await
                .expect("reads")
                .is_none(),
            "nothing has classed {thread} yet"
        );
    }

    let hidden = threads(&state).await;
    let listed = |id: &str| hidden.iter().find(|held| held["id"] == id);
    assert!(
        listed(&forum_thread).is_none(),
        "the forum name didn't class it: {hidden:?}"
    );
    assert!(listed("9001").is_some(), "{hidden:?}");
    let control = listed(&conversation).expect("the derived title hid conversation");
    assert!(control.get("system").is_none(), "{control}");
    let row = state
        .store
        .system_thread(&channel(), &forum_thread)
        .await
        .expect("reads")
        .expect("recorded from the name");
    assert_eq!(row.week.as_deref(), Some("2026-12-21"), "{row:?}");
    assert_eq!(row.system.source, "title", "{row:?}");
    assert_eq!(
        row.root_message_id.as_ref().map(|id| id.as_str()),
        Some(forum_thread.as_str()),
        "{row:?}"
    );
    assert!(state
        .store
        .system_thread(&channel(), &conversation)
        .await
        .expect("reads")
        .is_none());

    let (status, body) = call(
        &state,
        "GET",
        &format!("/api/v1/channels/{WRITE_CHANNEL}/timeline?view=threads&include_system=true"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let card = body["threads"]
        .as_array()
        .expect("threads")
        .iter()
        .find(|held| held["id"] == forum_thread)
        .expect("shown where it stands");
    // The pair the classifier had to tell apart, still standing apart.
    assert_eq!(card["title"], weekly.as_str(), "{card}");
    assert_eq!(
        card["root"]["content"], "what does a widget mean?",
        "{card}"
    );
    assert_eq!(card["system"]["kind"], "glossary_definitions", "{card}");
    assert!(card["root"]["thread"]["system"].is_object(), "{card}");
}
