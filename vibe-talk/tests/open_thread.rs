//! `#2858 vibe-talk-discord-bridge-open-threads` viewer slice: opening a thread in a
//! thread-container channel through the real reply route, counted on the fake. The wire
//! itself is counted in `src/discord/threads.rs`; here the route, the send ledger and
//! the fake a browser walk serves are what is proved.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::{json, Value};
use tower::ServiceExt as _;
use vibe_talk::chat::ChatClient;
use vibe_talk::discord::fake::FakeDiscord;
use vibe_talk::model::{ChannelId, MessageId};
use vibe_talk::providers::ChatRouter;
use vibe_talk::state::AppState;
use vibe_talk::testing::{self, CountingChat, ManualClock, TempDir, WRITE_CHANNEL, WRITE_TOKEN};
use vibe_talk::threads::TimelineView;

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

// --- `#3470` cold review: the forum name, with a copy -------------------

async fn get(state: &AppState, uri: &str) -> Value {
    let (status, body) = call(state, "GET", uri, None).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    body
}

fn message_texts(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|message| message["content"].as_str().expect("text").to_owned())
        .collect()
}

fn channel_layout_ids(body: &Value) -> Vec<String> {
    body["entries"]["ids"]
        .as_array()
        .expect("ids")
        .iter()
        .map(|id| id.as_str().expect("an id").to_owned())
        .collect()
}

/// A forum in a real message cache: an ordinary thread, and a weekly
/// thread Discord names apart from its first message. Internal reads
/// fill the copy, as the cache-serve tests fill theirs, because those
/// reads class nothing — whatever hides, shows or surfaces the thread
/// afterwards derived it from the name the copy kept.
struct CachedForum {
    state: AppState,
    fake: Arc<FakeDiscord>,
    clock: Arc<ManualClock>,
    weekly: String,
    root: MessageId,
    request: MessageId,
    answer: MessageId,
    ordinary_root: MessageId,
    ordinary_reply: MessageId,
    _dir: TempDir,
}

impl CachedForum {
    async fn fill(&self) {
        self.clock.advance(60_000);
        for request in [
            vibe_talk::threads::TimelineRequest {
                view: TimelineView::Threads,
                limit: 50,
                ..Default::default()
            },
            vibe_talk::threads::TimelineRequest {
                view: TimelineView::Main,
                limit: 50,
                ..Default::default()
            },
            vibe_talk::threads::TimelineRequest {
                view: TimelineView::Thread,
                limit: 50,
                thread_id: Some(self.weekly.clone()),
                ..Default::default()
            },
            vibe_talk::threads::TimelineRequest {
                view: TimelineView::Thread,
                limit: 50,
                thread_id: Some("9001".to_owned()),
                ..Default::default()
            },
        ] {
            vibe_talk::ops::timeline(
                &self.state,
                vibe_talk::auth::Scope::Write,
                WRITE_CHANNEL,
                &request,
            )
            .await
            .expect("the internal read answered");
        }
        tokio::time::timeout(Duration::from_secs(20), async {
            while self.state.message_cache.any_refresh_running() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the behind reads finished");
        assert!(
            self.state
                .message_cache
                .shadow_settled(Duration::from_secs(20))
                .await,
            "every evaluation was counted"
        );
        if let Some(cache) = self
            .state
            .message_cache
            .cache()
            .filter(|cache| cache.is_open())
        {
            assert!(
                cache.quiesce_blocking(Duration::from_secs(20)),
                "the writer caught up"
            );
        }
        self.state.landed.age(Duration::from_secs(3600));
        self.state.refresh_schedule.age(Duration::from_secs(3600));
    }
}

async fn cached_forum(tag: &str, stored: bool) -> CachedForum {
    let (mut state, fake, _counting) = counted();
    if !stored {
        state.store = Arc::new(vibe_talk::store::disabled::DisabledStore);
    }
    let dir = TempDir::new(tag);
    // The fake writes its messages a minute apart from 12:00 on
    // 2026-08-18, so the copy's clock reads an hour after that.
    let clock = ManualClock::at(1_787_054_400_000 + 3_600_000);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    let (status, seeded) = post(
        &state,
        &format!("/api/v1/channels/{WRITE_CHANNEL}/fake-seed"),
        json!({"author": "someone", "text": "an earlier thread", "thread_container": true,
               "thread_id": "9001", "thread_root": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{seeded}");
    let ordinary_root = MessageId(seeded["id"].as_str().expect("the root").to_owned());
    let weekly_title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    let rooted = fake
        .open_thread(&channel(), &weekly_title, "what does a widget mean?", None)
        .await
        .expect("the forum opens it");
    let root = rooted.id.clone();
    let weekly = root.0.clone();
    let request = fake.seed_thread_at(
        &channel(),
        "agent-bot",
        "Definition request: what does gate mean here?",
        &weekly,
        false,
        Some(&root),
        None,
    );
    let answer = fake.seed_thread_at(
        &channel(),
        "agent-bot",
        "Definition answer: a gate is the validation run.",
        &weekly,
        false,
        Some(&root),
        None,
    );
    let ordinary_reply = fake.seed_thread_at(
        &channel(),
        "someone",
        "an ordinary reply",
        "9001",
        false,
        Some(&ordinary_root),
        None,
    );
    let forum = CachedForum {
        state,
        fake,
        clock,
        weekly,
        root,
        request,
        answer,
        ordinary_root,
        ordinary_reply,
        _dir: dir,
    };
    forum.fill().await;
    // Guards, so a hidden row below means the name classed the thread
    // rather than the copy never holding it. The root's own words can't
    // class anything, which is the shape a Slack fixture can't make.
    let held = forum
        .state
        .message_cache
        .held_message(&channel(), &forum.root)
        .await
        .expect("the copy holds the forum root");
    assert_eq!(held.content, "what does a widget mean?", "{held:?}");
    assert!(
        forum
            .state
            .message_cache
            .held_message(&channel(), &forum.answer)
            .await
            .is_some(),
        "the copy doesn't hold the answer"
    );
    if stored {
        assert!(
            forum
                .state
                .store
                .system_thread(&channel(), &forum.weekly)
                .await
                .expect("reads")
                .is_none(),
            "the internal fill classed the forum thread"
        );
    }
    forum
}

#[tokio::test]
async fn a_forum_name_in_the_copy_hides_shows_and_surfaces_without_a_store() {
    // The name used to die with the provider read that derived it. The
    // copy didn't keep it, so layout, pinned threads and the post hook
    // rebuilt from a store plus title candidates, neither of which held
    // it — and a page post into that thread surfaced nothing, because
    // the reply then went out as the bot where no inbound test could
    // recognise it. There's no store here at all, and layout goes first
    // because it records nothing even where one stands.
    //
    // Dismissal gets a stored twin below for a plain reason: a server
    // with no store can't hold a dismissal of any kind, so the guard
    // that matters is the one deciding what a store may write.
    let forum = cached_forum("forum-name-no-store", false).await;
    let state = &forum.state;
    let weekly = &forum.weekly;
    let timeline = |query: String| format!("/api/v1/channels/{WRITE_CHANNEL}/timeline?{query}");
    let layout = |query: &str| format!("/api/v1/channels/{WRITE_CHANNEL}/layout{query}");
    let thread_layout =
        |query: &str| format!("/api/v1/channels/{WRITE_CHANNEL}/threads/{weekly}/layout{query}");

    let hidden = get(state, &layout("?view=main")).await;
    assert_eq!(
        channel_layout_ids(&hidden),
        std::slice::from_ref(&forum.ordinary_root.0),
        "{hidden}"
    );
    assert_eq!(hidden["total"], 1, "{hidden}");
    let shown = get(state, &layout("?view=main&include_system=true")).await;
    assert_eq!(
        channel_layout_ids(&shown),
        [forum.root.0.clone(), forum.ordinary_root.0.clone()],
        "{shown}"
    );
    assert_eq!(shown["total"], 2, "{shown}");
    let system_bit = u64::from(vibe_talk::channel_layout::FLAG_SYSTEM);
    let flags: Vec<u64> = shown["entries"]["flags"]
        .as_array()
        .expect("flags")
        .iter()
        .map(|word| word.as_u64().expect("a word"))
        .collect();
    for (id, flags) in channel_layout_ids(&shown).iter().zip(flags) {
        assert_eq!(
            flags & system_bit != 0,
            id == &forum.root.0,
            "{id}: {shown}"
        );
    }
    let hidden = get(state, &thread_layout("")).await;
    assert_eq!(hidden["entries"], json!([]), "{hidden}");
    assert!(hidden["total"].is_null(), "{hidden}");
    let shown = get(state, &thread_layout("?include_system=true")).await;
    assert_eq!(
        shown["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .map(|entry| entry["id"].as_str().expect("an id").to_owned())
            .collect::<Vec<_>>(),
        [forum.request.0.clone(), forum.answer.0.clone()],
        "{shown}"
    );
    assert_eq!(shown["total"], 2, "{shown}");

    // The timeline agrees in every view that could carry it, twice over:
    // nothing remembers a decision, so each read derives it again.
    for _ in 0..2 {
        let main = get(state, &timeline("view=main&limit=50".to_owned())).await;
        assert_eq!(message_texts(&main), ["an earlier thread"], "{main}");
        assert_eq!(main["channel_summary"]["thread_count"], 1, "{main}");
        let threads = get(state, &timeline("view=threads&limit=50".to_owned())).await;
        assert_eq!(
            threads["threads"]
                .as_array()
                .expect("threads")
                .iter()
                .map(|thread| thread["id"].as_str().expect("an id").to_owned())
                .collect::<Vec<_>>(),
            ["9001"],
            "{threads}"
        );
        let detail = get(
            state,
            &timeline(format!("view=thread&thread_id={weekly}&limit=50")),
        )
        .await;
        assert!(message_texts(&detail).is_empty(), "{detail}");
        assert!(
            detail["notice"]
                .as_str()
                .is_some_and(|notice| notice.contains("Show system messages")),
            "{detail}"
        );
    }
    let shown = get(
        state,
        &timeline("view=threads&limit=50&include_system=true".to_owned()),
    )
    .await;
    let card = shown["threads"]
        .as_array()
        .expect("threads")
        .iter()
        .find(|thread| thread["id"] == weekly.as_str())
        .unwrap_or_else(|| panic!("the weekly card didn't show: {shown}"));
    assert_eq!(
        card["title"],
        vibe_talk::system_threads::glossary_definition_title("2026-12-21").as_str(),
        "the copy titled it from its root: {card}"
    );
    assert_eq!(
        card["root"]["content"], "what does a widget mean?",
        "{card}"
    );
    assert_eq!(card["system"]["kind"], "glossary_definitions", "{card}");
    assert_eq!(shown["channel_summary"]["thread_count"], 2, "{shown}");

    // A reply typed on the page surfaces it. The post goes out as the
    // bot and there's nowhere to record the surfacing, so this process's
    // memory is the only thing layout and the timeline can consult.
    let (status, posted) = post(
        state,
        &reply(),
        json!({"text": "I have a question about this definition.", "thread_id": weekly}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{posted}");
    assert_eq!(
        posted["posted"]["thread"]["id"],
        weekly.as_str(),
        "{posted}"
    );
    let main = get(state, &timeline("view=main&limit=50".to_owned())).await;
    assert!(
        message_texts(&main)
            .iter()
            .any(|text| text == "what does a widget mean?"),
        "a landed page reply didn't surface it: {main}"
    );
    assert!(
        main["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .all(|message| message["thread"].get("system").is_none()),
        "{main}"
    );
    let layout = get(state, &layout("?view=main")).await;
    assert_eq!(
        channel_layout_ids(&layout),
        [forum.root.0.clone(), forum.ordinary_root.0.clone()],
        "{layout}"
    );

    forum.fill().await;
    let detail = get(
        state,
        &timeline(format!("view=thread&thread_id={weekly}&limit=50")),
    )
    .await;
    assert!(
        message_texts(&detail)
            .iter()
            .any(|text| text.contains("Definition answer"))
            && message_texts(&detail)
                .iter()
                .any(|text| text == "I have a question about this definition."),
        "{detail}"
    );
    assert!(detail["notice"].is_null(), "{detail}");
    assert!(
        detail["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .all(|message| message["thread"].get("system").is_none()),
        "a system stamp survived surfacing: {detail}"
    );
    assert_eq!(
        forum.fake.posted().len(),
        2,
        "the opening and the page reply"
    );

    // The stored twin, where dismissal has something to write to. The
    // batch is the first act that can record anything — layout went
    // before it and records nothing — so a mark missing from the store
    // means the guard classed the forum name itself.
    let forum = cached_forum("forum-name-dismissal", true).await;
    let hidden = get(
        &forum.state,
        &format!("/api/v1/channels/{WRITE_CHANNEL}/layout?view=main"),
    )
    .await;
    assert_eq!(
        channel_layout_ids(&hidden),
        std::slice::from_ref(&forum.ordinary_root.0),
        "{hidden}"
    );
    assert!(
        forum
            .state
            .store
            .system_thread(&channel(), &forum.weekly)
            .await
            .expect("reads")
            .is_none(),
        "layout recorded the forum thread"
    );
    let (status, body) = post(
        &forum.state,
        &format!("/api/v1/channels/{WRITE_CHANNEL}/dismiss"),
        json!({"messages": [
            forum.root.0.clone(),
            forum.answer.0.clone(),
            forum.ordinary_reply.0.clone(),
        ]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["messages"],
        json!([forum.ordinary_reply.0.clone()]),
        "dismissal kept infrastructure: {body}"
    );
    assert_eq!(body["count"], 1, "{body}");
    let marks = forum
        .state
        .store
        .dismissals(&channel())
        .await
        .expect("reads");
    assert_eq!(
        marks,
        std::slice::from_ref(&forum.ordinary_reply),
        "{marks:?}"
    );
    assert!(
        forum
            .state
            .store
            .system_thread(&channel(), &forum.weekly)
            .await
            .expect("reads")
            .is_some(),
        "the dismissal didn't class the thread it refused"
    );
}

#[tokio::test]
async fn a_forum_thread_renamed_to_its_own_root_reads_ordinary_without_a_store() {
    // `#3470` delta review, on the wire. The copy kept the forum name and
    // nothing could take it off again, because a summary whose root
    // explains its title could only say nothing. Without a store the
    // decision is supposed to follow the copy's evidence, so a thread
    // somebody renamed stayed hidden for good and the list went on titling
    // it with the name nobody holds any more. The cache tests drive the
    // freshness clock, since only they can land an older page later; this
    // one proves a rename reaches the copy through a real thread list and
    // that every surface follows it.
    let forum = cached_forum("forum-name-renamed", false).await;
    let state = &forum.state;
    let weekly = &forum.weekly;
    let timeline = |query: String| format!("/api/v1/channels/{WRITE_CHANNEL}/timeline?{query}");
    let layout = |query: &str| format!("/api/v1/channels/{WRITE_CHANNEL}/layout{query}");

    let hidden = get(state, &layout("?view=main")).await;
    assert_eq!(
        channel_layout_ids(&hidden),
        std::slice::from_ref(&forum.ordinary_root.0),
        "the fixture's weekly thread wasn't hidden to begin with: {hidden}"
    );

    // Renamed to the root's own words, and read back through the same
    // internal fills that brought the name in. Nothing else changes: the
    // exchange is the one that was always there.
    forum.fake.rename_thread(weekly, "what does a widget mean?");
    forum.fill().await;

    for _ in 0..2 {
        let layout = get(state, &layout("?view=main")).await;
        assert_eq!(
            channel_layout_ids(&layout),
            [forum.root.0.clone(), forum.ordinary_root.0.clone()],
            "layout kept hiding a renamed thread: {layout}"
        );
        assert_eq!(layout["total"], 2, "{layout}");
        let system_bit = u64::from(vibe_talk::channel_layout::FLAG_SYSTEM);
        assert!(
            layout["entries"]["flags"]
                .as_array()
                .expect("flags")
                .iter()
                .all(|word| word.as_u64().expect("a word") & system_bit == 0),
            "a renamed thread still priced as infrastructure: {layout}"
        );
        let main = get(state, &timeline("view=main&limit=50".to_owned())).await;
        assert_eq!(
            message_texts(&main),
            ["an earlier thread", "what does a widget mean?"],
            "{main}"
        );
        assert_eq!(main["channel_summary"]["thread_count"], 2, "{main}");
        assert!(
            main["messages"]
                .as_array()
                .expect("messages")
                .iter()
                .all(|message| message["thread"].get("system").is_none()),
            "{main}"
        );
        let threads = get(state, &timeline("view=threads&limit=50".to_owned())).await;
        let card = threads["threads"]
            .as_array()
            .expect("threads")
            .iter()
            .find(|thread| thread["id"] == weekly.as_str())
            .unwrap_or_else(|| panic!("the renamed thread didn't list: {threads}"));
        assert_eq!(
            card["title"], "what does a widget mean?",
            "the list titled it with the stale weekly name: {card}"
        );
        assert!(card.get("system").is_none(), "{card}");
        let detail = get(
            state,
            &timeline(format!("view=thread&thread_id={weekly}&limit=50")),
        )
        .await;
        assert!(
            message_texts(&detail)
                .iter()
                .any(|text| text.contains("Definition answer")),
            "the exchange didn't come back with the thread: {detail}"
        );
        assert!(detail["notice"].is_null(), "{detail}");
    }
}

fn thread_titles(body: &Value) -> Vec<String> {
    let mut titles: Vec<String> = body["threads"]
        .as_array()
        .expect("threads")
        .iter()
        .map(|thread| thread["title"].as_str().expect("a title").to_owned())
        .collect();
    titles.sort();
    titles
}

/// Let every read behind an answer finish, then age the page it landed
/// away, so the next read has to stand on the copy and the remembered
/// upstream list alone.
async fn settle_behind_reads(state: &AppState) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while state.message_cache.any_refresh_running() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the behind reads finished");
    if let Some(cache) = state.message_cache.cache().filter(|cache| cache.is_open()) {
        assert!(
            cache.quiesce_blocking(Duration::from_secs(20)),
            "the writer caught up"
        );
    }
    state.landed.age(Duration::from_secs(3600));
}

#[tokio::test]
async fn a_forum_of_unanswered_threads_lists_them_on_every_read_and_says_why_when_it_cant() {
    // `#3470`, the shape the browser walk met. The copy's own list carries
    // no thread counted at no replies, so a forum where nobody has answered
    // anything had no stale list at all and the upstream list it would have
    // merged into never got asked. A titled post then counted where the
    // derived titles beside it hadn't, because the copy keeps its held
    // name, and the miss that followed the one landed answer claimed a
    // shortfall nobody could date — a forum Main page carries a notice and
    // records no head — so the empty answer carried no `refresh_failed`
    // and read as a list proven empty. Every read answers the list here,
    // and a restart, which loses the upstream list with the process, says
    // its empty answer is still coming rather than settled.
    let (state, fake, _counting) = counted();
    let dir = TempDir::new("forum-unanswered-list");
    let clock = ManualClock::at(1_787_054_400_000 + 3_600_000);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    for (thread, words) in [
        ("9001", "Earlier thread root about caching."),
        ("9002", "Second thread root about deploys."),
    ] {
        let (status, seeded) = post(
            &state,
            &format!("/api/v1/channels/{WRITE_CHANNEL}/fake-seed"),
            json!({"author": "someone", "text": words, "thread_container": true,
                   "thread_id": thread, "thread_root": true, "reply_count": 0}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{seeded}");
    }
    let (status, opened) = post(
        &state,
        &reply(),
        json!({"text": "The first words of the new thread, written under its title.",
               "open_thread_title": "A new topic from the composer",
               "idempotency_key": "open-unanswered"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    // The server's own read of the list, as a behind read brings it: the
    // copy takes the records, and the list itself is remembered.
    vibe_talk::ops::timeline(
        &state,
        vibe_talk::auth::Scope::Write,
        WRITE_CHANNEL,
        &vibe_talk::threads::TimelineRequest {
            view: TimelineView::Threads,
            limit: 50,
            ..Default::default()
        },
    )
    .await
    .expect("the internal list answered");
    settle_behind_reads(&state).await;

    let want = [
        "A new topic from the composer".to_owned(),
        "Earlier thread root about caching.".to_owned(),
        "Second thread root about deploys.".to_owned(),
    ];
    // The landed answer is aged away between reads, so every read here
    // stands on the merge alone — the reads that used to come back empty.
    // A list that shows the threads doesn't keep the miss's sentence
    // about an empty answer, either: it says what a copy that could list
    // something of its own says, since a record learned after that
    // upstream read really may not be in it. The restart below is the
    // answer that keeps the miss's words.
    for read in 0..4 {
        let body = get(
            &state,
            &format!("/api/v1/channels/{WRITE_CHANNEL}/timeline?view=threads"),
        )
        .await;
        assert_eq!(thread_titles(&body), want, "read {read}: {body}");
        assert_eq!(
            body["refresh_failed"], "This server's copy may be missing threads it cannot list yet.",
            "read {read} stated a shortfall it hadn't got: {body}"
        );
        settle_behind_reads(&state).await;
    }
    drop(state);

    // A restart on the same copy, with no upstream list in memory. The
    // first answer can't list anything, and it says so.
    let (mut state, _other) = testing::state();
    state.replace_providers(Arc::new(
        ChatRouter::single(fake.clone() as Arc<dyn ChatClient>, "discord", 0)
            .with_fake(fake.clone()),
    ));
    let state = testing::with_message_cache(state, dir.path(), clock).await;
    let body = get(
        &state,
        &format!("/api/v1/channels/{WRITE_CHANNEL}/timeline?view=threads"),
    )
    .await;
    assert_eq!(thread_titles(&body), Vec::<String>::new(), "{body}");
    assert_eq!(body["has_threads"], true, "{body}");
    assert_eq!(
        body["refresh_failed"], "Some threads here are not shown yet.",
        "an empty list nobody could date read as proven empty: {body}"
    );
    // What the read behind it brings lands, and the reads after that keep it.
    let landed = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let body = get(
                &state,
                &format!("/api/v1/channels/{WRITE_CHANNEL}/timeline?view=threads"),
            )
            .await;
            if thread_titles(&body) == want {
                return body;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the behind read landed the list");
    assert_eq!(thread_titles(&landed), want);
    for read in 0..3 {
        let body = get(
            &state,
            &format!("/api/v1/channels/{WRITE_CHANNEL}/timeline?view=threads"),
        )
        .await;
        assert_eq!(
            thread_titles(&body),
            want,
            "read {read} after the restart: {body}"
        );
    }
}

#[tokio::test]
async fn a_hidden_only_forum_keeps_its_miss_without_saying_it_has_threads() {
    // `#3470`, the other half of the forum above. The merge rightly
    // refuses an upstream list carrying nothing this view may see, so a
    // channel whose only thread is hidden keeps its miss — and the
    // recount then undid that, because threads past a cursor were
    // inferred from `has_more` alone. A miss has more because nothing
    // proves it empty, not because a cursor names threads past it, so
    // every hidden read answered no titles beside `has_threads=true`
    // while its own channel summary counted none.
    let (state, fake, _counting) = counted();
    let dir = TempDir::new("forum-hidden-only-list");
    let clock = ManualClock::at(1_787_054_400_000 + 3_600_000);
    let state = testing::with_message_cache(state, dir.path(), clock).await;
    // A thread container and nothing else: the seed that makes the
    // channel one is deleted before any read, so the weekly thread is
    // the only work in it.
    let (status, seeded) = post(
        &state,
        &format!("/api/v1/channels/{WRITE_CHANNEL}/fake-seed"),
        json!({"author": "someone", "text": "container only, deleted before any read.",
               "thread_container": true, "thread_id": "8999", "thread_root": true,
               "reply_count": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{seeded}");
    fake.delete(&MessageId(
        seeded["id"].as_str().expect("the seed").to_owned(),
    ));
    let weekly = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    fake.open_thread(&channel(), &weekly, "what does gate mean?", None)
        .await
        .expect("the forum opens it");
    vibe_talk::ops::timeline(
        &state,
        vibe_talk::auth::Scope::Write,
        WRITE_CHANNEL,
        &vibe_talk::threads::TimelineRequest {
            view: TimelineView::Threads,
            limit: 50,
            ..Default::default()
        },
    )
    .await
    .expect("the internal list answered");
    settle_behind_reads(&state).await;

    for read in 0..3 {
        let body = get(
            &state,
            &format!("/api/v1/channels/{WRITE_CHANNEL}/timeline?view=threads"),
        )
        .await;
        assert_eq!(
            thread_titles(&body),
            Vec::<String>::new(),
            "read {read}: {body}"
        );
        assert_eq!(
            body["has_threads"], false,
            "read {read} said a hidden-only forum has threads: {body}"
        );
        assert_eq!(body["channel_summary"]["thread_count"], 0, "{body}");
        settle_behind_reads(&state).await;
    }
    // The thread is there to be shown, so the empty reads above hid it
    // rather than never holding it.
    let shown = get(
        &state,
        &format!("/api/v1/channels/{WRITE_CHANNEL}/timeline?view=threads&include_system=true"),
    )
    .await;
    assert_eq!(thread_titles(&shown), [weekly], "{shown}");
    assert_eq!(shown["has_threads"], true, "{shown}");
    settle_behind_reads(&state).await;
    let body = get(
        &state,
        &format!("/api/v1/channels/{WRITE_CHANNEL}/timeline?view=threads"),
    )
    .await;
    assert_eq!(thread_titles(&body), Vec::<String>::new(), "{body}");
    assert_eq!(body["has_threads"], false, "{body}");
}
