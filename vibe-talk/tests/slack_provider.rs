//! `vibe_talk::slack::HttpSlackClient` against a loopback fake of the Slack Web API subset.
//!
//! The fake caps every page at a handful of entries, far below what the client asks for, because
//! a server is allowed to do that and the bridge this client is meant to work through does it.

use crate::slack_fake;

use std::time::{Duration, Instant};

use serde_json::json;
use slack_fake::{
    plain, profiled, system, thread, ts, Fake, FakeState, METHODS, SELF_USER, TEAM, TOKEN,
};
use vibe_talk::chat::{ChatClient, ChatError};
use vibe_talk::directory::DirectoryRequest;
use vibe_talk::live::{poll_once, LiveHub};
use vibe_talk::model::{ChannelId, ChannelInfo, Message, MessageId};
use vibe_talk::probe::{classify, Diagnosis};
use vibe_talk::slack::{message_id_from_ts, ts_from_message_id, HttpSlackClient};
use vibe_talk::threads::{MessageThread, TimelineRequest, TimelineView};

const CH: &str = "C0000MAIN1";

fn channel() -> ChannelId {
    ChannelId(CH.to_owned())
}

fn ts_list(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .map(|message| ts_from_message_id(&message.id).expect("a Slack-encoded id"))
        .collect()
}

fn mid(ts: &str) -> MessageId {
    message_id_from_ts(ts).expect("encodable ts")
}

/// `n` real messages ten seconds apart, with a join event after every seventh.
fn linear(n: usize) -> (FakeState, Vec<String>) {
    let mut state = FakeState::default();
    let mut list = Vec::new();
    let mut real = Vec::new();
    for i in 0..n {
        let index = i64::try_from(i).expect("small");
        let at = ts(index * 10, (index * 37) % 1_000_000);
        list.push(profiled(&at, "UADA00001", "Ada", &format!("message {i}")));
        real.push(at);
        if i % 7 == 3 {
            list.push(system(&ts(index * 10 + 5, 0), "channel_join"));
        }
    }
    state.history.insert(CH.to_owned(), list);
    (state, real)
}

fn page_request(view: TimelineView, limit: u16) -> TimelineRequest {
    TimelineRequest {
        view,
        thread_id: None,
        before: None,
        after: None,
        limit,
    }
}

fn assert_no_stray_methods(fake: &Fake) {
    fake.with(|state| {
        for (method, _) in &state.requests {
            assert!(
                METHODS.contains(&method.as_str()),
                "the client called {method}, outside the Web API subset"
            );
        }
    });
}

#[tokio::test]
async fn fetch_page_has_discord_semantics_through_a_page_cap_smaller_than_the_limit() {
    let (state, real) = linear(120);
    let fake = Fake::start(state, 20).await;
    let client = fake.client();

    let newest = client
        .fetch_page(&channel(), 50, None, None)
        .await
        .expect("newest");
    assert_eq!(
        ts_list(&newest),
        real[70..],
        "both None is the newest `limit`"
    );
    assert!(
        fake.calls("conversations.history") > 1,
        "a capped page must be followed, never assumed full"
    );

    let older = client
        .fetch_page(&channel(), 50, Some(&newest[0].id), None)
        .await
        .expect("before");
    assert_eq!(
        ts_list(&older),
        real[20..70],
        "before is the NEWEST `limit` strictly older than the cursor"
    );

    let newer = client
        .fetch_page(&channel(), 50, None, Some(&mid(&real[9])))
        .await
        .expect("after");
    assert_eq!(
        ts_list(&newer),
        real[10..60],
        "after is the OLDEST `limit` strictly newer than the cursor"
    );

    let boundary = MessageId::at_time_ms(mid(&real[100]).created_at_ms().expect("dated") - 1);
    let since = client
        .fetch_page(&channel(), 5, None, Some(&boundary))
        .await
        .expect("time boundary");
    assert_eq!(
        ts_list(&since),
        real[100..105],
        "a time boundary works as a cursor"
    );

    assert!(client
        .fetch_page(&channel(), 5, Some(&newest[0].id), Some(&newest[1].id))
        .await
        .is_err());
    assert!(newest.iter().all(|message| message.channel_id == channel()));
    assert!(newest
        .windows(2)
        .all(|pair| pair[0].id.numeric() < pair[1].id.numeric()));
    assert_no_stray_methods(&fake);
}

#[tokio::test]
async fn the_live_poller_walks_forward_across_many_pages_without_skipping_anything() {
    // More messages than one window collection reads, so the first walks must narrow by time.
    let (state, real) = linear(330);
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    let hub = LiveHub::new();
    let mut subscription = hub.subscribe(&channel(), None);
    let mut cursor = Some(mid(&real[4]).numeric().expect("numeric"));
    let mut published = Vec::new();
    for _ in 0..200 {
        let tick = poll_once(&client, &hub, &channel(), 10, &mut cursor)
            .await
            .expect("tick");
        while let Ok(live) = subscription.receiver.try_recv() {
            published.push(live.message);
        }
        if tick.published == 0 && !tick.backlog {
            break;
        }
    }
    assert_eq!(
        ts_list(&published),
        real[5..],
        "every message after the cursor, once each, in order"
    );
    assert!(
        fake.requests("conversations.history")
            .iter()
            .any(|params| params.contains_key("oldest") && params.contains_key("latest")),
        "the walk never needed to narrow, so this test did not exercise the bound"
    );

    // New arrivals are picked up from where the walk stopped.
    let fresh = [ts(5000, 1), ts(5001, 2)];
    fake.with(|state| {
        let list = state.history.get_mut(CH).expect("channel");
        for at in &fresh {
            list.push(plain(at, "UADA00001", "late"));
        }
    });
    poll_once(&client, &hub, &channel(), 10, &mut cursor)
        .await
        .expect("tick");
    let mut late = Vec::new();
    while let Ok(live) = subscription.receiver.try_recv() {
        late.push(live.message);
    }
    assert_eq!(ts_list(&late), fresh);
}

#[tokio::test]
async fn a_forward_walk_through_long_runs_of_system_events_never_jumps_a_message() {
    // Thousands of joins and leaves around the two messages the poller must not jump over: far
    // more than one call may read, so the walk has to make progress across calls.
    let mut state = FakeState::default();
    let mut list: Vec<_> = (0..2600)
        .map(|i| system(&ts(i, 0), "channel_join"))
        .collect();
    list.push(plain(&ts(3000, 0), "UADA00001", "first words"));
    list.extend((0..2400).map(|i| system(&ts(4000 + i, 0), "channel_leave")));
    list.push(plain(&ts(7000, 0), "UADA00001", "second words"));
    list.extend((0..30).map(|i| system(&ts(8000 + i, 0), "channel_join")));
    state.history.insert(CH.to_owned(), list);
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    let mut cursor = mid(&ts(-1, 0));
    let mut walked = Vec::new();
    let mut empty_calls = 0;
    for _ in 0..200 {
        let page = client
            .fetch_page(&channel(), 10, None, Some(&cursor))
            .await
            .expect("after");
        match page.last() {
            Some(last) => cursor = last.id.clone(),
            None => empty_calls += 1,
        }
        walked.extend(page);
        if walked.len() == 2 {
            break;
        }
    }
    assert_eq!(ts_list(&walked), [ts(3000, 0), ts(7000, 0)]);
    assert!(
        empty_calls > 0,
        "the runs were short enough to cross in one call, so resumption was not exercised"
    );
    // Past the last message there is nothing, and saying so is not an error.
    assert!(client
        .fetch_page(&channel(), 10, None, Some(&cursor))
        .await
        .expect("after the end")
        .is_empty());
}

#[tokio::test]
async fn system_events_are_omitted_and_words_are_kept_with_bot_authors_named() {
    let mut state = FakeState::default();
    let mut list = vec![
        profiled(&ts(1, 0), "UADA00001", "Ada", "hello"),
        json!({"type":"message","subtype":"bot_message","ts":ts(2, 0),"bot_id":"B0CIBOT01",
            "username":"ci-bot","text":"build green"}),
        json!({"type":"message","subtype":"file_share","ts":ts(3, 0),"user":"UADA00001",
            "user_profile":{"display_name":"Ada"},"text":"a file"}),
        json!({"type":"message","subtype":"me_message","ts":ts(4, 0),"user":"UADA00001",
            "user_profile":{"display_name":"Ada"},"text":"waves"}),
        json!({"type":"message","ts":ts(5, 0),"user":"UAPPBOT01","bot_id":"B0APPBOT1",
            "bot_profile":{"name":"Deploy App"},"text":"deployed"}),
        json!({"type":"message","subtype":"thread_broadcast","ts":ts(6, 0),"thread_ts":ts(1, 0),
            "user":"UADA00001","user_profile":{"display_name":"Ada"},"text":"also sent to channel"}),
    ];
    for (offset, subtype) in [
        "channel_join",
        "channel_leave",
        "channel_topic",
        "channel_purpose",
        "channel_name",
        "group_join",
        "tombstone",
        "pinned_item",
    ]
    .into_iter()
    .enumerate()
    {
        list.push(system(
            &ts(10 + i64::try_from(offset).expect("small"), 0),
            subtype,
        ));
    }
    state.history.insert(CH.to_owned(), list);
    let fake = Fake::start(state, 3).await;
    let client = fake.client();
    let messages = client.fetch_recent(&channel(), 50).await.expect("read");
    assert_eq!(
        messages
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>(),
        [
            "hello",
            "build green",
            "a file",
            "waves",
            "deployed",
            "also sent to channel"
        ]
    );
    let ci = &messages[1];
    assert_eq!(
        (ci.author.as_str(), ci.author_id.as_str(), ci.author_is_bot),
        ("ci-bot", "B0CIBOT01", true)
    );
    let app = &messages[4];
    assert_eq!(
        (
            app.author.as_str(),
            app.author_id.as_str(),
            app.author_is_bot
        ),
        ("Deploy App", "UAPPBOT01", true),
        "an app's bot user keeps its mentionable user id"
    );
    assert!(!messages[0].author_is_bot);
    assert_eq!(messages[0].timestamp, "2023-11-14T22:13:21.000000Z");
    assert!(messages[0].spoken_time.is_empty() && messages[0].spoken_content.is_empty());
    assert_eq!(messages[0].reply_to, None);
    let broadcast = messages[5].thread.as_ref().expect("broadcast membership");
    assert_eq!(broadcast.id, ts(1, 0));
    assert!(!broadcast.is_root);
    assert_eq!(broadcast.root_message_id, Some(mid(&ts(1, 0))));
    assert_eq!(
        fake.calls("users.info"),
        0,
        "authors who carry a profile need no lookup"
    );
}

#[tokio::test]
async fn author_lookups_are_cached_and_a_failed_lookup_degrades_to_the_raw_id() {
    let mut state = FakeState::default();
    state.history.insert(
        CH.to_owned(),
        vec![
            plain(&ts(1, 0), "UADA00001", "one"),
            plain(&ts(2, 0), "UROBOT001", "two"),
            plain(&ts(3, 0), "UGONE0001", "three"),
            plain(&ts(4, 0), "UADA00001", "four"),
        ],
    );
    state.users.insert(
        "UADA00001".to_owned(),
        json!({"id":"UADA00001","name":"ada","real_name":"Ada L",
            "profile":{"display_name":"Ada Lovelace","real_name":"Ada L"}}),
    );
    state.users.insert(
        "UROBOT001".to_owned(),
        json!({"id":"UROBOT001","name":"robot","is_bot":true,"profile":{"display_name":""}}),
    );
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    for _ in 0..3 {
        let messages = client.fetch_recent(&channel(), 10).await.expect("read");
        assert_eq!(
            messages
                .iter()
                .map(|message| (message.author.as_str(), message.author_is_bot))
                .collect::<Vec<_>>(),
            [
                ("Ada Lovelace", false),
                ("robot", true),
                ("UGONE0001", false),
                ("Ada Lovelace", false)
            ]
        );
    }
    assert_eq!(
        fake.calls("users.info"),
        3,
        "one lookup per author across three reads, the failed one included"
    );
}

/// A channel whose root `ts(100, 0)` has `count` replies.
fn threaded_fixture(count: usize) -> (FakeState, String, Vec<String>) {
    let mut state = FakeState::default();
    let root_ts = ts(100, 0);
    let mut root = profiled(&root_ts, "UADA00001", "Ada", "the linked conversation");
    let replies: Vec<(String, String)> = (0..count)
        .map(|i| {
            let index = i64::try_from(i).expect("small");
            (ts(200 + index, index), format!("reply {i}"))
        })
        .collect();
    thread(&mut state, CH, &mut root, &replies);
    state.history.insert(
        CH.to_owned(),
        vec![
            profiled(&ts(50, 0), "UADA00001", "Ada", "before"),
            root,
            profiled(&ts(150, 0), "UADA00001", "Ada", "after"),
        ],
    );
    let mut all = vec![root_ts.clone()];
    all.extend(replies.into_iter().map(|(at, _)| at));
    (state, root_ts, all)
}

#[tokio::test]
async fn a_channel_narrowed_to_one_thread_reads_posts_and_pages_inside_that_thread() {
    for root_always in [false, true] {
        let (mut state, root_ts, all) = threaded_fixture(45);
        state.root_always = root_always;
        let fake = Fake::start(state, 20).await;
        let client = fake.client();
        let link = format!(
            "https://example.slack.com/archives/{CH}/p{}",
            root_ts.replace('.', "")
        );
        let registered = client
            .register_channel(&link, "release thread")
            .await
            .expect("register");
        assert_eq!(registered.id.as_str(), format!("{CH}~{root_ts}"));
        assert!(!registered.created, "nothing upstream was created");
        assert!(registered.writable);
        let scoped = registered.id;

        let everything = client
            .fetch_page(&scoped, 100, None, None)
            .await
            .expect("whole thread");
        assert_eq!(ts_list(&everything), all, "root first, then every reply");
        assert!(everything[0].thread.as_ref().expect("root").is_root);
        assert_eq!(
            everything[0].thread.as_ref().expect("root").reply_count,
            Some(45)
        );
        assert!(everything
            .iter()
            .all(|message| message.channel_id == scoped));

        let recent = client.fetch_recent(&scoped, 10).await.expect("recent");
        assert_eq!(ts_list(&recent), all[36..]);
        let older = client
            .fetch_page(&scoped, 10, Some(&recent[0].id), None)
            .await
            .expect("before");
        assert_eq!(ts_list(&older), all[26..36]);

        // Walk forward from the root, as the live poller would.
        let mut cursor = mid(&root_ts);
        let mut walked = Vec::new();
        loop {
            let page = client
                .fetch_page(&scoped, 7, None, Some(&cursor))
                .await
                .expect("after");
            let Some(last) = page.last() else { break };
            cursor = last.id.clone();
            walked.extend(page);
        }
        assert_eq!(ts_list(&walked), all[1..], "root_always={root_always}");

        let mut request = page_request(TimelineView::Main, 20);
        let mut pages = Vec::new();
        loop {
            let page = client
                .fetch_timeline(&scoped, &request)
                .await
                .expect("main");
            assert!(!page.has_threads, "a thread-scoped channel has no children");
            assert!(page.threads.is_empty());
            let scope = page.thread.as_ref().expect("names its thread");
            assert_eq!(scope.id, root_ts);
            assert_eq!(scope.reply_count, Some(45));
            assert!(scope.reply_count_exact);
            assert_eq!(scope.title, "the linked conversation");
            pages.insert(0, ts_list(&page.messages));
            request.before = page.next_before;
            if request.before.is_none() {
                break;
            }
        }
        assert_eq!(
            pages.concat(),
            all,
            "Main pages back through root and replies"
        );

        let threads = client
            .fetch_timeline(&scoped, &page_request(TimelineView::Threads, 20))
            .await
            .expect("threads");
        assert!(threads.threads.is_empty() && !threads.has_threads);
        assert_eq!(threads.thread.expect("scope").id, root_ts);

        let wrong = TimelineRequest {
            thread_id: Some(ts(150, 0)),
            ..page_request(TimelineView::Thread, 20)
        };
        assert!(matches!(
            client
                .fetch_timeline(&scoped, &wrong)
                .await
                .expect_err("other thread")
                .cause(),
            ChatError::Refused(_)
        ));

        let posted = client
            .post_message(&scoped, "on it", Some(&mid(&all[3])))
            .await
            .expect("post");
        let sent = fake.requests("chat.postMessage");
        assert_eq!(sent[0]["thread_ts"], root_ts, "posts go into the thread");
        assert_eq!(sent[0]["channel"], CH);
        assert_eq!(posted.channel_id, scoped);
        assert_eq!(posted.thread.as_ref().expect("membership").id, root_ts);
        assert!(client
            .post_in_thread(&scoped, &ts(150, 0), "elsewhere", None)
            .await
            .is_err());

        let report = vibe_talk::probe::probe_channels(
            &client,
            &[ChannelInfo {
                id: scoped.clone(),
                label: "release thread".to_owned(),
                writable: true,
                alias: None,
                added: true,
                provider: Some("slack".to_owned()),
                write_source: None,
            }],
        )
        .await;
        assert!(!report.is_failure(), "{}", report.render());
        assert_no_stray_methods(&fake);
    }
}

/// A conversation with three threads of different sizes and activity.
fn three_threads() -> (FakeState, [String; 3]) {
    let mut state = FakeState::default();
    let long_title = format!("{}\nsecond line", "word ".repeat(30));
    let (r1, r2, r3) = (ts(10, 0), ts(20, 0), ts(30, 0));
    let mut root1 = profiled(&r1, "UADA00001", "Ada", &long_title);
    let mut root2 = profiled(&r2, "UADA00001", "Ada", "  busy thread  \nmore");
    let mut root3 = profiled(&r3, "UADA00001", "Ada", "");
    // Activity order: r2 (500) < r1 (1000) < r3 (2000), unlike creation order.
    thread(
        &mut state,
        CH,
        &mut root1,
        &[(ts(900, 0), "a".into()), (ts(1000, 0), "b".into())],
    );
    let busy: Vec<(String, String)> = (0..60)
        .map(|i| (ts(400 + i, 0), format!("busy {i}")))
        .collect();
    let mut busy = busy;
    busy.last_mut().expect("reply").0 = ts(500, 0);
    busy.sort();
    busy.dedup_by(|a, b| a.0 == b.0);
    thread(&mut state, CH, &mut root2, &busy);
    thread(&mut state, CH, &mut root3, &[(ts(2000, 0), "late".into())]);
    let mut list = vec![root1, root2, root3];
    for i in 0..30 {
        list.push(profiled(
            &ts(40 + i, 0),
            "UADA00001",
            "Ada",
            &format!("chat {i}"),
        ));
    }
    // A broadcast reply shows in the channel and in its thread.
    let broadcast = json!({"type":"message","subtype":"thread_broadcast","ts":ts(1000, 0),
        "thread_ts":r1,"user":"UREPLIER1","user_profile":{"display_name":"Replier"},"text":"b"});
    list.push(broadcast);
    state.history.insert(CH.to_owned(), list);
    (state, [r1, r2, r3])
}

#[tokio::test]
async fn the_main_view_pages_back_through_the_whole_conversation() {
    let (state, _) = three_threads();
    let fake = Fake::start(state, 4).await;
    let client = fake.client();
    // The conversation's own timeline: `fetch_recent` carries thread replies too
    // (`#307 slack-reply-live`).
    let expected = ts_list(
        &client
            .fetch_page(&channel(), 1000, None, None)
            .await
            .expect("all"),
    );
    assert_eq!(expected.len(), 34);
    let mut request = page_request(TimelineView::Main, 7);
    let mut pages = Vec::new();
    loop {
        let page = client
            .fetch_timeline(&channel(), &request)
            .await
            .expect("main page");
        assert!(page.has_threads);
        assert!(page.thread.is_none());
        assert_eq!(page.has_more, page.next_before.is_some());
        assert!(page.messages.len() <= 7);
        pages.insert(0, ts_list(&page.messages));
        request.before = page.next_before;
        if request.before.is_none() {
            break;
        }
    }
    assert_eq!(pages.concat(), expected);

    // A cursor is bound to the view it was issued for.
    let first = client
        .fetch_timeline(&channel(), &page_request(TimelineView::Main, 7))
        .await
        .expect("main");
    let crossed = TimelineRequest {
        before: first.next_before,
        ..page_request(TimelineView::Threads, 7)
    };
    assert!(matches!(
        client
            .fetch_timeline(&channel(), &crossed)
            .await
            .expect_err("cursor from another view")
            .cause(),
        ChatError::Refused(_)
    ));
}

#[tokio::test]
async fn the_thread_list_orders_by_latest_reply_and_pages_with_a_bound_cursor() {
    let (state, [r1, r2, r3]) = three_threads();
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    let mut request = page_request(TimelineView::Threads, 2);
    let first = client
        .fetch_timeline(&channel(), &request)
        .await
        .expect("threads");
    assert!(first.has_threads && first.has_more && first.messages.is_empty());
    assert_eq!(first.notice, None, "the whole history was scanned");
    assert_eq!(
        first
            .threads
            .iter()
            .map(|summary| summary.id.clone())
            .collect::<Vec<_>>(),
        [r1.clone(), r3.clone()],
        "newest activity last, oldest first within the page"
    );
    let title = &first.threads[0].title;
    assert!(
        title.chars().count() <= 80 && title.ends_with('…'),
        "{title:?}"
    );
    assert!(!title.contains("second line"));
    assert_eq!(
        first.threads[1].title, "Thread",
        "an empty root has a neutral title"
    );
    assert_eq!(first.threads[0].updated_at, "2023-11-14T22:30:00.000000Z");
    assert_eq!(first.threads[0].reply_count, Some(2));
    assert!(first.threads[0].reply_count_exact);
    assert_eq!(first.threads[0].root.as_ref().expect("root").id, mid(&r1));
    request.before = first.next_before;
    let second = client
        .fetch_timeline(&channel(), &request)
        .await
        .expect("older threads");
    assert_eq!(second.threads.len(), 1);
    assert_eq!(second.threads[0].id, r2);
    assert_eq!(second.threads[0].title, "busy thread");
    assert!(!second.has_more && second.next_before.is_none());
    assert!(client
        .fetch_timeline(&ChannelId("C0000OTHER".to_owned()), &request)
        .await
        .is_err());
}

#[tokio::test]
async fn the_thread_view_verifies_membership_and_pages_back_to_the_root() {
    let (state, [_, r2, _]) = three_threads();
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    let mut request = TimelineRequest {
        thread_id: Some(r2.clone()),
        ..page_request(TimelineView::Thread, 25)
    };
    let mut pages = Vec::new();
    loop {
        let page = client
            .fetch_timeline(&channel(), &request)
            .await
            .expect("thread page");
        assert!(page.has_threads);
        let selected = page.thread.as_ref().expect("selected thread");
        assert_eq!(selected.id, r2);
        assert_eq!(selected.reply_count, Some(60));
        assert!(page.messages.iter().all(|message| message
            .thread
            .as_ref()
            .expect("membership")
            .id
            == r2));
        pages.insert(0, page.messages);
        request.before = page.next_before;
        if request.before.is_none() {
            break;
        }
    }
    assert_eq!(pages.len(), 3);
    let all: Vec<Message> = pages.concat();
    assert_eq!(all.len(), 61);
    assert!(all[0].thread.as_ref().expect("root").is_root);
    assert!(all[1..]
        .iter()
        .all(|message| !message.thread.as_ref().expect("reply").is_root));

    let missing = TimelineRequest {
        thread_id: Some(ts(77_777, 0)),
        ..page_request(TimelineView::Thread, 25)
    };
    let error = client
        .fetch_timeline(&channel(), &missing)
        .await
        .expect_err("not a thread here");
    assert!(
        matches!(error.cause(), ChatError::Status { status: 404, body } if body.contains("thread_not_found")),
        "{error}"
    );
    assert_eq!(classify(&error), Diagnosis::UnknownChannel);
    let not_canonical = TimelineRequest {
        thread_id: Some("1700000020.0".to_owned()),
        ..page_request(TimelineView::Thread, 25)
    };
    assert!(client
        .fetch_timeline(&channel(), &not_canonical)
        .await
        .is_err());
}

#[tokio::test]
async fn the_flat_view_merges_replies_of_the_roots_on_the_page_and_states_its_bound() {
    let (state, [r1, r2, r3]) = three_threads();
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    let page = client
        .fetch_timeline(&channel(), &page_request(TimelineView::Flat, 50))
        .await
        .expect("flat");
    let got = ts_list(&page.messages);
    assert!(got.windows(2).all(|pair| pair[0] < pair[1]), "oldest first");
    for root in [&r1, &r2, &r3] {
        assert!(got.contains(root));
    }
    assert!(got.contains(&ts(900, 0)) && got.contains(&ts(2000, 0)));
    let busy = page
        .messages
        .iter()
        .filter(|message| {
            message
                .thread
                .as_ref()
                .is_some_and(|thread| thread.id == r2 && !thread.is_root)
        })
        .count();
    assert_eq!(busy, 50, "the newest 50 replies of the busy thread");
    assert_eq!(
        got.iter().filter(|at| **at == ts(1000, 0)).count(),
        1,
        "a broadcast reply appears once"
    );
    let notice = page.notice.expect("the busy thread exceeded the bound");
    // `#603 server-side-search`: every thread on the page is read; only the busy one's length
    // bounds it.
    assert!(
        notice.contains("1 thread here has more than 50 replies"),
        "{notice}"
    );

    let (state, _, _) = threaded_fixture(3);
    let small = Fake::start(state, 20).await;
    let quiet = small
        .client()
        .fetch_timeline(&channel(), &page_request(TimelineView::Flat, 50))
        .await
        .expect("small flat");
    assert_eq!(quiet.messages.len(), 6);
    assert_eq!(quiet.notice, None, "no bound applied, so none is stated");
}

/// `#2433 slack-timeline-budget-drops-reads`: six threads, each with replies, the most recently
/// active rooted last: `(roots newest activity first, fixture)`.
fn six_threads() -> (Vec<String>, FakeState) {
    let mut state = FakeState::default();
    let mut list = Vec::new();
    let mut roots = Vec::new();
    for n in 0..6_i64 {
        let root_ts = ts(10 + n, 0);
        let mut root = profiled(&root_ts, "UADA00001", "Ada", &format!("root {n}"));
        thread(
            &mut state,
            CH,
            &mut root,
            &[(ts(1_000 + 100 * n, 0), format!("reply in thread {n}"))],
        );
        list.push(root);
        roots.push(root_ts);
    }
    state.history.insert(CH.to_owned(), list);
    roots.reverse();
    (roots, state)
}

/// `#2433 slack-timeline-budget-drops-reads`, the reproduction: a Flat read whose first four
/// thread reads are all still in flight when its 90 s budget runs out. The budget used to
/// cancel the read: the four requests in flight were dropped (the transport in front of Slack
/// then wrote into closed connections), the page built so far was thrown away, and the read
/// failed. Now every request already sent runs to its answer, no thread read begins past the
/// budget, and the read answers with the four threads it read and the other two owed.
///
/// The gate holds the four requests until the test opens it, so the budget runs out with them in
/// flight at any host load; the clock is paused only to step it past the budget.
#[tokio::test]
async fn a_flat_read_that_reaches_its_budget_mid_batch_keeps_what_it_read_and_owes_the_rest() {
    let (roots, state) = six_threads();
    let fake = Fake::start(state, 20).await;
    let gate = slack_fake::ReplyGate::new();
    fake.with(|state| {
        state
            .gates
            .insert("conversations.replies".to_owned(), gate.clone())
    });
    let profile = vibe_talk::upstream_profile::UpstreamProfile::new().provider("slack", "Slack");
    let client = std::sync::Arc::new(
        HttpSlackClient::new(&vibe_talk::slack::SlackConfig {
            request_timeout_seconds: 3_600,
            ..fake.config()
        })
        .expect("client")
        .with_shim_profile(std::sync::Arc::clone(&profile)),
    );
    let reading = {
        let client = std::sync::Arc::clone(&client);
        tokio::spawn(async move {
            client
                .fetch_timeline(&channel(), &page_request(TimelineView::Flat, 50))
                .await
        })
    };
    // Hang backstop only: a Flat read reads four threads at once.
    tokio::time::timeout(Duration::from_secs(60), async {
        while gate.arrived() < 4 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the first four thread reads reached the fake");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(91)).await;
    tokio::time::resume();
    gate.open();
    let page = tokio::time::timeout(Duration::from_secs(60), reading)
        .await
        .expect("the read ended")
        .expect("the read ran")
        .expect("the read answers with what it has, not an error");
    let said: Vec<&str> = page
        .messages
        .iter()
        .map(|message| message.content.as_str())
        .collect();
    for n in [5, 4, 3, 2] {
        let reply = format!("reply in thread {n}");
        assert!(said.contains(&reply.as_str()), "{reply}: {said:?}");
    }
    for n in [1, 0] {
        let reply = format!("reply in thread {n}");
        assert!(
            !said.contains(&reply.as_str()),
            "{reply} was read past the budget"
        );
    }
    let owed: Vec<String> = page.owed_threads.iter().map(|id| id.0.clone()).collect();
    let expected: Vec<String> = roots[4..].iter().map(|root| mid(root).0).collect();
    assert_eq!(owed, expected, "the two threads not begun are owed");
    assert!(page.notice.is_some(), "the page says threads were left out");
    assert_eq!(gate.arrived(), 4, "no thread read began past the budget");
    let report = profile.report();
    assert!(
        report
            .shim_calls
            .iter()
            .all(|call| call.outcome != vibe_talk::upstream_profile::Outcome::Abandoned),
        "a request in flight was abandoned: {:?}",
        report.shim_calls
    );
}

/// `#2433`: a timeline budget expiry is transient, like a request that timed out, never a
/// refusal the server keeps as the view's next answer.
#[test]
fn a_time_budget_expiry_is_transient_not_refused() {
    let error = ChatError::time_budget_spent("the timeline");
    assert!(!matches!(error.cause(), ChatError::Refused(_)), "{error}");
    assert!(
        matches!(error.cause(), ChatError::Transport(detail) if detail.contains("time budget")),
        "{error}"
    );
    assert_eq!(
        vibe_talk::upstream_profile::Outcome::of(&error),
        vibe_talk::upstream_profile::Outcome::Transport
    );
}

#[tokio::test]
async fn posting_escapes_room_pings_and_a_reply_goes_into_the_targets_thread() {
    let (state, [r1, _, _]) = three_threads();
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    assert_eq!(client.self_author_id(), None);

    let posted = client
        .post_message(&channel(), "deploy & <!channel> <@UADA00001>", None)
        .await
        .expect("post");
    let sent = fake.requests("chat.postMessage");
    assert_eq!(
        sent[0]["text"],
        "deploy &amp; &lt;!channel&gt; <@UADA00001>"
    );
    assert!(!sent[0].contains_key("thread_ts"));
    assert_eq!(posted.content, "deploy & <!channel> <@UADA00001>");
    assert_eq!(posted.channel_id, channel());
    assert_eq!(posted.author_id.as_str(), SELF_USER);
    assert!(posted.author_is_bot);
    assert_eq!(
        client.self_author_id().as_deref(),
        Some(SELF_USER),
        "a post teaches the client which account it posts as"
    );

    client
        .post_message(&channel(), "ack", Some(&mid(&r1)))
        .await
        .expect("reply to a root");
    client
        .post_message(&channel(), "ack", Some(&mid(&ts(1000, 0))))
        .await
        .expect("reply to a broadcast");
    let plain_target = ts(40, 0);
    client
        .post_message(&channel(), "ack", Some(&mid(&plain_target)))
        .await
        .expect("reply starts a thread");
    let sent = fake.requests("chat.postMessage");
    assert_eq!(sent[1]["thread_ts"], r1);
    assert_eq!(
        sent[2]["thread_ts"], r1,
        "a broadcast's thread is its parent's"
    );
    assert_eq!(sent[3]["thread_ts"], plain_target);

    for (content, reply_to) in [
        ("   ", None),
        (&*"x".repeat(40_001), None),
        ("ack", Some(mid(&ts(901, 0)))),
    ] {
        let error = client
            .post_message(&channel(), content, reply_to.as_ref())
            .await
            .expect_err("refused");
        assert!(matches!(error.cause(), ChatError::Refused(_)), "{error}");
    }
    assert_eq!(fake.calls("chat.postMessage"), 4, "a refusal sends nothing");
}

#[tokio::test]
async fn a_top_level_post_answering_a_thread_reply_sends_no_thread_ts() {
    // `#1052 post-to-main`: the same in-thread target an ordinary reply refuses above is
    // answered top-level on request — no thread_ts, so Slack starts no thread and joins
    // none; the answered message travels only in the post's metadata, where reads draw the
    // reply arrow from. Ordinary replies keep threading exactly as before.
    let (state, [r1, _, _]) = three_threads();
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    let in_thread = ts(901, 0);
    let posted = client
        .post_message_top_level_keyed(
            &channel(),
            "promoted to its own discussion",
            Some(&mid(&in_thread)),
            None,
        )
        .await
        .expect("top-level post");
    let sent = fake.requests("chat.postMessage");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        !sent[0].contains_key("thread_ts"),
        "no thread_ts is sent: {sent:?}"
    );
    assert!(sent[0].contains_key("metadata"), "{sent:?}");
    let metadata: serde_json::Value =
        serde_json::from_str(sent[0]["metadata"].as_str()).expect("metadata");
    assert_eq!(
        metadata["event_payload"]["reply_to"],
        serde_json::json!(mid(&in_thread).0),
        "{metadata}"
    );
    let membership = posted.thread.as_ref().expect("membership");
    assert!(membership.is_root, "the post is a root: {posted:?}");
    assert_eq!(
        membership.id,
        ts_from_message_id(&posted.id).expect("a Slack-encoded id"),
        "the post roots its own thread: {posted:?}"
    );
    assert_ne!(r1, in_thread);
}

#[tokio::test]
async fn thread_posts_and_lookups_verify_the_thread_first() {
    let (state, [r1, _, r3]) = three_threads();
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    let posted = client
        .post_in_thread(&channel(), &r1, "in the thread", Some(&mid(&r3)))
        .await
        .expect("thread post");
    assert_eq!(posted.thread.as_ref().expect("membership").id, r1);
    assert_eq!(fake.requests("chat.postMessage")[0]["thread_ts"], r1);

    let error = client
        .post_in_thread(&channel(), &ts(77_777, 0), "nowhere", None)
        .await
        .expect_err("unknown thread");
    assert!(matches!(
        error.cause(),
        ChatError::Status { status: 404, .. }
    ));
    assert_eq!(fake.calls("chat.postMessage"), 1, "verified before posting");

    let reply = client
        .fetch_thread_message(&channel(), &r1, &mid(&ts(900, 0)))
        .await
        .expect("reply");
    assert_eq!(reply.content, "a");
    let root = client
        .fetch_thread_message(&channel(), &r1, &mid(&r1))
        .await
        .expect("root");
    assert!(root.thread.expect("root membership").is_root);
    assert!(client
        .fetch_thread_message(&channel(), &r3, &mid(&ts(900, 0)))
        .await
        .is_err());
}

/// `#252 thread-button-state`. Slack lets any message on a conversation's own timeline head a
/// thread, and writes `thread_ts` only once somebody has answered. So a message nobody has answered
/// is named as the root of its own thread, by its `ts`, with an exact count of nothing — as every
/// message nobody has answered on Google Chat is — and that thread can be opened and posted into
/// before it has a reply: the first post is what starts it.
#[tokio::test]
async fn a_message_nobody_has_answered_heads_its_own_empty_thread_which_its_first_post_starts() {
    let (mut state, [r1, _, _]) = three_threads();
    let fresh = ts(3000, 250);
    state
        .history
        .get_mut(CH)
        .expect("the conversation")
        .push(profiled(
            &fresh,
            "UADA00001",
            "Ada",
            "nobody has answered this",
        ));
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    assert!(
        client.replies_in_thread(),
        "a Slack reply is a thread reply"
    );

    // The conversation's own timeline: `fetch_recent` carries thread replies too
    // (`#307 slack-reply-live`).
    let messages = client
        .fetch_page(&channel(), 50, None, None)
        .await
        .expect("read");
    let lone = messages
        .iter()
        .find(|message| message.id == mid(&fresh))
        .expect("the new message");
    assert_eq!(
        lone.thread,
        Some(MessageThread {
            class: None,
            system: None,
            hue: None,
            display_name: None,
            summary: None,
            id: fresh.clone(),
            root_message_id: Some(mid(&fresh)),
            is_root: true,
            broadcast: false,
            reply_count: Some(0),
            reply_count_exact: true,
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
        "a message nobody has answered names no thread to start"
    );
    let answered = messages
        .iter()
        .find(|message| message.id == mid(&r1))
        .and_then(|message| message.thread.as_ref())
        .expect("an answered root");
    assert_eq!(
        (answered.id.as_str(), answered.is_root, answered.reply_count),
        (r1.as_str(), true, Some(2))
    );
    // Every message on the conversation's own timeline heads a thread or is in one.
    assert!(messages.iter().all(|message| message.thread.is_some()));

    // Its thread is the message alone, with no reply yet, and opens without one.
    let request = TimelineRequest {
        thread_id: Some(fresh.clone()),
        ..page_request(TimelineView::Thread, 25)
    };
    let page = client
        .fetch_timeline(&channel(), &request)
        .await
        .expect("the empty thread");
    assert_eq!(ts_list(&page.messages), std::slice::from_ref(&fresh));
    assert_eq!(page.messages[0].thread, lone.thread);
    let summary = page.thread.expect("the thread is named");
    assert_eq!(
        (summary.id.as_str(), summary.reply_count),
        (fresh.as_str(), Some(0))
    );

    // The first post into it goes into the message's thread, and is a reply in it.
    let posted = client
        .post_in_thread(&channel(), &fresh, "the first reply", None)
        .await
        .expect("the first reply");
    assert_eq!(fake.requests("chat.postMessage")[0]["thread_ts"], fresh);
    let membership = posted.thread.expect("the reply's thread");
    assert_eq!(
        (
            membership.id.as_str(),
            membership.is_root,
            membership.root_message_id
        ),
        (fresh.as_str(), false, Some(mid(&fresh)))
    );
    let page = client
        .fetch_timeline(&channel(), &request)
        .await
        .expect("the thread, answered");
    assert_eq!(
        ts_list(&page.messages),
        [fresh.clone(), ts_from_message_id(&posted.id).expect("ts")]
    );
}

#[tokio::test]
async fn registration_accepts_every_link_shape_and_verifies_access() {
    let (state, root_ts, _) = threaded_fixture(2);
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    let scoped = format!("{CH}~{root_ts}");
    let packed = root_ts.replace('.', "");
    for (source, expected) in [
        (CH.to_owned(), CH.to_owned()),
        (scoped.clone(), scoped.clone()),
        (
            format!("https://example.slack.com/archives/{CH}"),
            CH.to_owned(),
        ),
        (
            format!("https://example.slack.com/archives/{CH}/p{packed}"),
            scoped.clone(),
        ),
        (
            format!(
                "https://example.slack.com/archives/{CH}/p1700000201000001?thread_ts={root_ts}&cid={CH}"
            ),
            scoped.clone(),
        ),
        (
            format!("https://app.slack.com/client/T0000TEAM/{CH}"),
            CH.to_owned(),
        ),
        (
            format!("https://app.slack.com/client/T0000TEAM/{CH}/thread/{CH}-{root_ts}"),
            scoped.clone(),
        ),
    ] {
        let registered = client
            .register_channel(&source, "label")
            .await
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(registered.id.as_str(), expected, "{source}");
        assert!(!registered.created && registered.writable);
    }
    assert_eq!(fake.calls("conversations.info"), 7);

    let unknown = client
        .register_channel("C0000NOPE1", "label")
        .await
        .expect_err("no such conversation");
    assert!(matches!(
        unknown.cause(),
        ChatError::Status { status: 404, .. }
    ));
    let no_thread = client
        .register_channel(&format!("{CH}~{}", ts(77_777, 0)), "label")
        .await
        .expect_err("no such thread");
    assert!(matches!(
        no_thread.cause(),
        ChatError::Status { status: 404, .. }
    ));
    let unparseable = client
        .register_channel("https://example.slack.com/huddle/T1/C2", "label")
        .await
        .expect_err("not a conversation link");
    assert!(
        matches!(unparseable.cause(), ChatError::Refused(detail) if detail.contains("archives"))
    );
    client
        .unregister_channel(&ChannelId(scoped))
        .await
        .expect("nothing upstream to remove");

    let mut config = fake.config();
    config.channel_registration = false;
    config.registered_channels_writable = false;
    let disabled = HttpSlackClient::new(&config).expect("client");
    assert!(matches!(
        disabled
            .register_channel(CH, "label")
            .await
            .expect_err("disabled")
            .cause(),
        ChatError::Refused(_)
    ));
}

/// One directory request settled (`#3201`): the local answer, the behind
/// refresh it recorded, the identical request again, bounded. Tests whose
/// subject is pending, staleness or a stored failure call the trait raw.
async fn discover(
    client: &dyn ChatClient,
    request: &DirectoryRequest,
) -> Result<vibe_talk::directory::DirectoryPage, ChatError> {
    for _ in 0..64 {
        let page = client.discover_channels(request).await?;
        if !page.pending {
            return Ok(page);
        }
        client.refresh_channel_directory().await;
    }
    panic!("directory request stayed pending: {request:?}")
}

fn directory_fixture() -> FakeState {
    let mut state = FakeState::default();
    let mut memberships = Vec::new();
    for i in 0..10 {
        memberships.push(
            json!({"id": format!("C00000CH{i}"), "name": format!("team-{i}"),
            "is_private": false}),
        );
    }
    memberships.push(json!({"id":"C0000OPS01","name":"eng-ops"}));
    memberships.push(json!({"id":"G0000OPS02","name":"ops-private","is_private":true}));
    memberships.push(json!({"id":"D0000ADA01","is_im":true,"user":"UADA00001"}));
    memberships.push(json!({"id":"D0000GHX01","is_im":true,"user":"UGHOST001"}));
    memberships.push(json!({"id":"G0000MPIM1","is_mpim":true,"name":"mpdm-ada--grace--alan-1"}));
    for i in 0..6 {
        memberships.push(json!({"id": format!("C00000OP{i}"), "name": format!("ops-{i}")}));
    }
    state.memberships = memberships;
    state.users.insert(
        "UADA00001".to_owned(),
        json!({"id":"UADA00001","name":"ada","profile":{"display_name":"","real_name":"Ada Lovelace"}}),
    );
    state
}

#[tokio::test]
async fn discovery_names_conversations_filters_and_never_overflows_a_page() {
    let fake = Fake::start(directory_fixture(), 4).await;
    let client = fake.client();
    let mut request = DirectoryRequest {
        query: None,
        cursor: None,
        limit: 5,
    };
    let mut names = Vec::new();
    loop {
        let page = discover(&client, &request).await.expect("page");
        assert!(page.entries.len() <= 5);
        for entry in &page.entries {
            assert!(entry.registered_channel_id.is_none());
            assert!(vibe_talk::slack::ids::is_conversation_id(&entry.source));
        }
        names.extend(
            page.entries
                .into_iter()
                .map(|entry| (entry.source, entry.name)),
        );
        request.cursor = page.next_cursor;
        if request.cursor.is_none() {
            break;
        }
    }
    assert_eq!(names.len(), 21, "every membership exactly once: {names:?}");
    let named = |id: &str| {
        names
            .iter()
            .find(|(source, _)| source == id)
            .map(|(_, name)| name.as_str())
    };
    assert_eq!(named("C00000CH0"), Some("#team-0"));
    assert_eq!(named("D0000ADA01"), Some("DM: Ada Lovelace"));
    assert_eq!(named("D0000GHX01"), Some("DM: UGHOST001"));
    assert_eq!(named("G0000MPIM1"), Some("Group: ada, grace, alan"));

    let mut request = DirectoryRequest {
        query: Some("OPS".to_owned()),
        cursor: None,
        limit: 3,
    };
    let mut matched = Vec::new();
    loop {
        let page = discover(&client, &request).await.expect("page");
        assert!(page.entries.len() <= 3);
        matched.extend(page.entries.into_iter().map(|entry| entry.name));
        request.cursor = page.next_cursor;
        if request.cursor.is_none() {
            break;
        }
    }
    let mut expected = vec!["#eng-ops".to_owned(), "#ops-private".to_owned()];
    expected.extend((0..6).map(|i| format!("#ops-{i}")));
    assert_eq!(
        matched, expected,
        "case-insensitive, in order, none repeated"
    );

    let mut config = fake.config();
    config.channel_discovery = false;
    let disabled = HttpSlackClient::new(&config).expect("client");
    assert!(disabled
        .discover_channels(&DirectoryRequest {
            query: None,
            cursor: None,
            limit: 5
        })
        .await
        .is_err());
    assert_no_stray_methods(&fake);
}

/// `#371 channel-search-hash`: Slack writes every channel `#name`, and a search finds it whether
/// or not it is typed with the `#`, in any case: `#OPS` finds `#eng-ops` as `ops` does.
#[tokio::test]
async fn discovery_finds_a_channel_with_or_without_its_hash_in_any_case() {
    let fake = Fake::start(directory_fixture(), 50).await;
    let client = fake.client();
    let names = |query: &str| {
        let request = DirectoryRequest {
            query: Some(query.to_owned()),
            cursor: None,
            limit: 50,
        };
        let client = &client;
        async move {
            discover(client, &request)
                .await
                .expect("page")
                .entries
                .into_iter()
                .map(|entry| entry.name)
                .collect::<Vec<_>>()
        }
    };
    let plain = names("ops").await;
    assert!(plain.contains(&"#eng-ops".to_owned()), "{plain:?}");
    assert_eq!(names("#OPS").await, plain);
    assert_eq!(names("# Ops").await, plain);
    assert_eq!(names("#eng-OPS").await, ["#eng-ops"]);
}

/// `#371 channel-search-hash`: searches typed one after another walk the listing Slack gave the
/// first, until it is two minutes old or the list of channels here changes.
#[tokio::test]
async fn discovery_keeps_slacks_listing_for_searches_that_follow() {
    let fake = Fake::start(directory_fixture(), 50).await;
    let listings =
        || fake.with(|state| state.calls.get("users.conversations").copied().unwrap_or(0));
    let client = fake.client();
    let count = |query: &'static str| {
        let request = DirectoryRequest {
            query: Some(query.to_owned()),
            cursor: None,
            limit: 50,
        };
        let client = &client;
        async move {
            discover(client, &request)
                .await
                .expect("page")
                .entries
                .len()
        }
    };
    assert_eq!(count("team").await, 10);
    assert_eq!(listings(), 1);
    assert_eq!(count("#team-1").await, 1);
    assert_eq!(count("TEAM-2").await, 1);
    assert_eq!(listings(), 1, "a search that followed asked Slack again");
    client.forget_channel_directory();
    assert_eq!(count("team").await, 10);
    assert_eq!(
        listings(),
        2,
        "the list of channels changed, yet the old listing was used"
    );

    // A ZERO keep is always stale, never unkept (`#3201`): cold pending with
    // no call, one behind listing, then a dated complete answer whose refresh
    // lists again because nothing is ever fresh.
    let every = fake.client().with_directory_keep(Duration::ZERO);
    let before = listings();
    let request = DirectoryRequest {
        query: Some("ops".to_owned()),
        cursor: None,
        limit: 50,
    };
    assert!(
        every
            .discover_channels(&request)
            .await
            .expect("cold")
            .pending
    );
    assert_eq!(listings(), before, "the cold read asked Slack");
    every.refresh_channel_directory().await;
    assert_eq!(listings(), before + 1);
    let dated = every.discover_channels(&request).await.expect("dated");
    assert!(!dated.pending && dated.as_of_ms.is_some(), "{dated:?}");
    assert_eq!(listings(), before + 1);
    every.refresh_channel_directory().await;
    assert_eq!(listings(), before + 2);
    let brief = fake.client().with_directory_keep(Duration::from_millis(50));
    let ask = || {
        brief.discover_channels(&DirectoryRequest {
            query: None,
            cursor: None,
            limit: 50,
        })
    };
    discover(
        &brief,
        &DirectoryRequest {
            query: None,
            cursor: None,
            limit: 50,
        },
    )
    .await
    .expect("page");
    ask().await.expect("page");
    assert_eq!(listings(), before + 3);
    tokio::time::sleep(Duration::from_millis(80)).await;
    ask().await.expect("page");
    // `#2949 vibe-talk-channel-add-slow-slack-timeout`: past its keep, the listing is
    // answered from the kept pages while the refresh runs behind the answer, so the
    // listing count rises when the refresh runs rather than on the searching
    // person's wait. (The route spawns the refresh; here it is run directly.)
    assert_eq!(listings(), before + 3, "the stale answer waited on Slack");
    brief.refresh_channel_directory().await;
    assert_eq!(
        listings(),
        before + 4,
        "the stale listing was never refreshed"
    );
}

/// `#371 channel-search-hash`: an answer that fills part-way through a Slack page resumes inside it,
/// and walking the kept listing gives every conversation once, as walking Slack itself does.
#[tokio::test]
async fn paging_through_the_kept_listing_gives_every_conversation_once() {
    let fake = Fake::start(directory_fixture(), 4).await;
    let client = fake.client();
    let listings =
        || fake.with(|state| state.calls.get("users.conversations").copied().unwrap_or(0));
    let walk = || async {
        let mut request = DirectoryRequest {
            query: None,
            cursor: None,
            limit: 3,
        };
        let mut names = Vec::new();
        loop {
            let page = discover(&client, &request).await.expect("page");
            names.extend(page.entries.into_iter().map(|entry| entry.source));
            request.cursor = page.next_cursor;
            if request.cursor.is_none() {
                break names;
            }
        }
    };
    let first = walk().await;
    let read = listings();
    assert_eq!(first.len(), 21, "{first:?}");
    let again = walk().await;
    assert_eq!(
        again, first,
        "the kept listing repeated or skipped a conversation"
    );
    assert_eq!(
        listings(),
        read,
        "walking the kept listing asked Slack again"
    );
}

/// `#2949 vibe-talk-channel-add-slow-slack-timeout`: the listing is asked for in pages of
/// 200, the most `users.conversations` gives, so a first walk is half the calls it was.
#[tokio::test]
async fn discovery_asks_for_the_widest_listing_pages() {
    let fake = Fake::start(directory_fixture(), 4).await;
    let client = fake.client();
    discover(
        &client,
        &DirectoryRequest {
            query: None,
            cursor: None,
            limit: 5,
        },
    )
    .await
    .expect("page");
    let limits: Vec<String> = fake.with(|state| {
        state
            .requests
            .iter()
            .filter(|(method, _)| method == "users.conversations")
            .map(|(_, params)| params.get("limit").cloned().unwrap_or_default())
            .collect()
    });
    assert!(!limits.is_empty(), "no listing was asked for");
    assert!(
        limits.iter().all(|limit| limit == "200"),
        "the listing was asked for in pages of {limits:?}"
    );
}

/// `#2949 vibe-talk-channel-add-slow-slack-timeout`: past its keep, a search is answered
/// from the kept pages at once, not after Slack re-lists; the refresh lands behind it.
#[tokio::test]
async fn discovery_answers_from_a_stale_listing_without_waiting() {
    let mut state = directory_fixture();
    state.delay = Some(Duration::from_millis(300));
    let fake = Fake::start(state, 50).await;
    let client = fake.client().with_directory_keep(Duration::from_millis(50));
    let request = DirectoryRequest {
        query: Some("team".to_owned()),
        cursor: None,
        limit: 50,
    };
    assert_eq!(
        discover(&client, &request)
            .await
            .expect("first search")
            .entries
            .len(),
        10
    );
    tokio::time::sleep(Duration::from_millis(80)).await;
    let began = Instant::now();
    let answered = client
        .discover_channels(&request)
        .await
        .expect("stale search");
    assert_eq!(answered.entries.len(), 10);
    assert!(
        began.elapsed() < Duration::from_millis(200),
        "the stale search waited {:?} on Slack",
        began.elapsed()
    );
}

fn wide_directory_fixture() -> FakeState {
    let mut state = FakeState::default();
    for i in 0..32 {
        state.memberships.push(
            json!({"id": format!("C0000WIDE{i:02}"), "name": format!("team-{i}"), "is_private": false}),
        );
    }
    state
}

/// `#3201 vibe-talk-directory-pending-first` (was `#2963`'s one inline page):
/// a cold search answers empty pending with no call at all, and the identical
/// request completes after the one behind walk.
#[tokio::test]
async fn a_cold_search_answers_pending_and_completes_behind_it() {
    let fake = Fake::start(wide_directory_fixture(), 4).await;
    let client = fake.client();
    let listings =
        || fake.with(|state| state.calls.get("users.conversations").copied().unwrap_or(0));
    let request = DirectoryRequest {
        query: Some("team-3".to_owned()),
        cursor: None,
        limit: 50,
    };
    let first = client.discover_channels(&request).await.expect("cold");
    assert_eq!(listings(), 0, "the cold answer asked Slack");
    assert!(first.pending && first.partial && !first.truncated);
    assert_eq!(first.next_cursor, None);
    assert!(first.entries.is_empty());
    client.refresh_channel_directory().await;
    assert_eq!(listings(), 8, "the walk behind re-asked for pages");
    let done = client.discover_channels(&request).await.expect("repoll");
    assert!(!done.pending && !done.partial);
    assert_eq!(
        done.entries
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        ["#team-3", "#team-30", "#team-31"]
    );
    assert_eq!(listings(), 8, "completing the search asked Slack again");
}

/// `#3201 vibe-talk-directory-pending-first`: a cold search whose matches sit
/// on the last listing page answers pending with no entries — never a final
/// "none" — and the identical request finds them after the behind walk.
#[tokio::test]
async fn a_cold_search_with_no_first_page_match_answers_pending_not_none() {
    let fake = Fake::start(wide_directory_fixture(), 4).await;
    let client = fake.client();
    let listings =
        || fake.with(|state| state.calls.get("users.conversations").copied().unwrap_or(0));
    let request = DirectoryRequest {
        query: Some("team-29".to_owned()),
        cursor: None,
        limit: 50,
    };
    let first = client.discover_channels(&request).await.expect("cold");
    assert_eq!(listings(), 0);
    assert!(first.entries.is_empty() && first.pending && first.partial);
    assert_eq!(first.next_cursor, None);
    client.refresh_channel_directory().await;
    let done = client.discover_channels(&request).await.expect("repoll");
    assert_eq!(
        done.entries
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        ["#team-29"]
    );
    assert_eq!(listings(), 8);
}

/// `#2963 vibe-talk-directory-cold-search`: warming the listing at startup walks it
/// once behind nobody's wait, so the first search answers from kept pages; warming
/// a warm listing asks Slack nothing, and a disabled directory warms nothing.
#[tokio::test]
async fn warming_the_directory_at_startup_makes_the_first_search_warm() {
    let fake = Fake::start(wide_directory_fixture(), 4).await;
    let client = fake.client();
    let listings =
        || fake.with(|state| state.calls.get("users.conversations").copied().unwrap_or(0));
    client.warm_channel_directory().await;
    assert_eq!(listings(), 8, "the warm did not walk the listing once");
    let found = client
        .discover_channels(&DirectoryRequest {
            query: Some("team-29".to_owned()),
            cursor: None,
            limit: 50,
        })
        .await
        .expect("search");
    assert_eq!(
        found
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        ["#team-29"]
    );
    assert!(
        !found.partial && !found.pending,
        "the warmed search answered partial"
    );
    assert_eq!(listings(), 8, "the warmed search asked Slack again");
    client.warm_channel_directory().await;
    assert_eq!(listings(), 8, "warming a warm listing listed it again");
    client.forget_channel_directory();
    client.warm_channel_directory().await;
    assert_eq!(listings(), 16, "the warm after a forget did not re-walk");

    let mut config = fake.config();
    config.channel_discovery = false;
    let disabled = HttpSlackClient::new(&config).expect("client");
    disabled.warm_channel_directory().await;
    assert_eq!(listings(), 16, "a disabled directory warmed");
}

/// `#2963 vibe-talk-directory-cold-search`: an answer resting on a stale kept page
/// is dated, and a fresh one is not.
#[tokio::test]
async fn a_stale_directory_answer_is_dated() {
    let fake = Fake::start(directory_fixture(), 50).await;
    let client = fake.client().with_directory_keep(Duration::from_millis(50));
    let request = DirectoryRequest {
        query: Some("team".to_owned()),
        cursor: None,
        limit: 50,
    };
    let fresh = discover(&client, &request).await.expect("fresh");
    assert_eq!(fresh.as_of_ms, None, "a fresh answer was dated");
    assert!(!fresh.partial && !fresh.pending);
    tokio::time::sleep(Duration::from_millis(80)).await;
    let stale = client.discover_channels(&request).await.expect("stale");
    assert_eq!(stale.entries.len(), 10);
    assert!(
        !stale.partial && !stale.pending,
        "a complete stale answer read as partial"
    );
    let as_of = stale.as_of_ms.expect("the stale answer was not dated");
    let now_ms = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_millis(),
    )
    .expect("ms fits");
    assert!(
        as_of <= now_ms && now_ms - as_of >= 50,
        "as_of {as_of} does not date the kept page (now {now_ms})"
    );
}

/// `#2949 vibe-talk-channel-add-slow-slack-timeout`: naming the group DMs a search
/// returns does not serialize their member lookups behind one another.
#[tokio::test]
async fn discovery_names_group_dms_concurrently() {
    let mut state = FakeState {
        delay: Some(Duration::from_millis(250)),
        ..Default::default()
    };
    for i in 0..6 {
        let id = format!("G0000MP{i:02}");
        state
            .memberships
            .push(json!({"id": id, "is_mpim": true, "name": format!("mpdm-ada--grace--alan-{i}")}));
        state.members.insert(
            id,
            vec![
                "UADA00001".to_owned(),
                "UGRACE001".to_owned(),
                "UALAN0001".to_owned(),
            ],
        );
    }
    for (id, name) in [
        ("UADA00001", "Ada Lovelace"),
        ("UGRACE001", "Grace Hopper"),
        ("UALAN0001", "Alan Turing"),
    ] {
        state.users.insert(
            id.to_owned(),
            json!({"id": id, "name": "x", "profile": {"display_name": name, "real_name": name}}),
        );
    }
    let fake = Fake::start(state, 50).await;
    let client = fake.client();
    let request = DirectoryRequest {
        query: Some("grace".to_owned()),
        cursor: None,
        limit: 50,
    };
    // Naming is behind now (`#3201`); the concurrency bound is the refresh's.
    assert!(
        client
            .discover_channels(&request)
            .await
            .expect("cold")
            .pending
    );
    assert_eq!(fake.calls("conversations.members"), 0);
    let began = Instant::now();
    client.refresh_channel_directory().await;
    let page = client.discover_channels(&request).await.expect("page");
    assert_eq!(page.entries.len(), 6, "{:?}", page.entries);
    assert!(
        began.elapsed() < Duration::from_millis(1000),
        "naming six group DMs took {:?}",
        began.elapsed()
    );
}

/// `#3201 vibe-talk-directory-pending-first`: a cold browse answers pending
/// with no call, the listing warms behind it, and the identical browse and
/// the search that follows answer from kept pages.
#[tokio::test]
async fn discovery_warms_the_listing_behind_a_browse() {
    let fake = Fake::start(directory_fixture(), 4).await;
    let client = fake.client();
    let listings =
        || fake.with(|state| state.calls.get("users.conversations").copied().unwrap_or(0));
    let request = DirectoryRequest {
        query: None,
        cursor: None,
        limit: 5,
    };
    let page = client.discover_channels(&request).await.expect("cold");
    assert!(page.pending && page.partial && page.entries.is_empty());
    assert_eq!(page.next_cursor, None);
    assert_eq!(listings(), 0, "the browse asked Slack");
    // 21 memberships in pages of 4: six pages in all; a second refresh finds
    // every page fresh and asks nothing.
    client.refresh_channel_directory().await;
    assert_eq!(listings(), 6, "the listing never warmed");
    client.refresh_channel_directory().await;
    assert_eq!(listings(), 6, "a warm listing was listed again");
    let page = client.discover_channels(&request).await.expect("repoll");
    assert_eq!(page.entries.len(), 5);
    assert!(page.next_cursor.is_some() && !page.pending);
    let found = client
        .discover_channels(&DirectoryRequest {
            query: Some("team".to_owned()),
            cursor: None,
            limit: 50,
        })
        .await
        .expect("search");
    assert_eq!(found.entries.len(), 10);
    assert_eq!(listings(), 6, "the warmed search asked Slack again");
}

/// `#2949 vibe-talk-channel-add-slow-slack-timeout`: the add check's one read is a
/// person's, so the live work's held-back share of the history ceiling does not make
/// it wait; and given a budget, the check gives up at it as a rate limit would.
#[tokio::test]
async fn the_add_check_probe_spends_the_whole_history_ceiling() {
    use vibe_talk::probe::probe_channel_with_wait;
    use vibe_talk::read_reason::ReadReason;

    let (state, _real) = linear(3);
    let fake = Fake::start(state, 50).await;
    let ceilings: std::collections::BTreeMap<String, u32> =
        [("conversations.history".to_owned(), 4)].into();
    let client = fake.client().with_calls_per_minute(&ceilings);
    let info = ChannelInfo {
        id: channel(),
        label: "main".to_owned(),
        writable: true,
        alias: None,
        added: true,
        provider: Some("slack".to_owned()),
        write_source: None,
    };
    // Spend the live share (three quarters of four) as the live poller would.
    for _ in 0..3 {
        ReadReason::LivePoll
            .scope(client.probe_channel(&channel(), 1))
            .await
            .expect("live probe");
    }
    let (diagnosis, _) = tokio::time::timeout(
        Duration::from_secs(2),
        probe_channel_with_wait(&client, &info, Some(Duration::from_secs(5))),
    )
    .await
    .expect("the add check waited out the live share");
    assert!(
        matches!(diagnosis, Diagnosis::Readable { .. }),
        "{diagnosis:?}"
    );
    // The ceiling is spent now: a budgeted check answers in time, not after the
    // window — refused at once by the budget, or timed out by its own.
    let began = Instant::now();
    let (diagnosis, _) =
        probe_channel_with_wait(&client, &info, Some(Duration::from_millis(300))).await;
    assert!(
        matches!(diagnosis, Diagnosis::TimedOut(_) | Diagnosis::RateLimited),
        "{diagnosis:?}"
    );
    assert!(
        began.elapsed() < Duration::from_secs(2),
        "the budgeted check took {:?}",
        began.elapsed()
    );
}

/// A failed listing is not kept (`#3201`): cold pending, the behind failure
/// stored and surfaced once by the poll that is missing the page, and a retry
/// asks Slack again and lands.
#[tokio::test]
async fn a_failed_listing_is_not_kept() {
    let fake = Fake::start(directory_fixture(), 50).await;
    let client = fake.client();
    let request = DirectoryRequest {
        query: None,
        cursor: None,
        limit: 50,
    };
    fake.with(|state| {
        state.fail.insert(
            "users.conversations".to_owned(),
            "internal_error".to_owned(),
        );
    });
    assert!(
        client
            .discover_channels(&request)
            .await
            .expect("cold")
            .pending
    );
    assert_eq!(fake.calls("users.conversations"), 0);
    client.refresh_channel_directory().await;
    assert_eq!(fake.calls("users.conversations"), 1);
    assert!(
        client.discover_channels(&request).await.is_err(),
        "the stored failure never surfaced"
    );
    fake.with(|state| state.fail.clear());
    assert_eq!(
        discover(&client, &request)
            .await
            .expect("retry")
            .entries
            .len(),
        21,
        "a failure was kept"
    );
    assert_eq!(fake.calls("users.conversations"), 2);
}

/// Wait until a gate has seen `n` arrivals; the clock is a hang backstop only.
async fn gate_saw(gate: &slack_fake::ReplyGate, n: usize) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while gate.arrived() < n {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the gated call arrived");
}

fn gated_client(fake: &Fake) -> std::sync::Arc<HttpSlackClient> {
    let mut config = fake.config();
    config.request_timeout_seconds = 3_600;
    std::sync::Arc::new(HttpSlackClient::new(&config).expect("client"))
}

/// `#3201 vibe-talk-directory-pending-first`: a cold listing gated upstream —
/// pending before release, pending again while the one behind walk is held
/// (a concurrent refresh claims nothing), rows after, one chain of calls.
#[tokio::test]
async fn a_gated_cold_listing_answers_pending_until_it_lands() {
    let fake = Fake::start(directory_fixture(), 4).await;
    let gate = slack_fake::ReplyGate::new();
    fake.with(|state| {
        state
            .gates
            .insert("users.conversations".to_owned(), gate.clone())
    });
    let client = gated_client(&fake);
    let request = DirectoryRequest {
        query: Some("team".to_owned()),
        cursor: None,
        limit: 50,
    };
    let cold = client.discover_channels(&request).await.expect("cold");
    assert!(cold.pending && cold.entries.is_empty());
    assert_eq!(gate.arrived(), 0, "the read went upstream");
    let behind = {
        let client = client.clone();
        tokio::spawn(async move { client.refresh_channel_directory().await })
    };
    gate_saw(&gate, 1).await;
    assert!(
        client
            .discover_channels(&request)
            .await
            .expect("held")
            .pending,
        "the answer waited on the held listing"
    );
    client.refresh_channel_directory().await;
    assert_eq!(gate.arrived(), 1, "a second refresh walked too");
    gate.open();
    behind.await.expect("refresh");
    let done = client.discover_channels(&request).await.expect("repoll");
    assert_eq!(done.entries.len(), 10);
    assert!(!done.pending);
    assert_eq!(fake.calls("users.conversations"), 6, "exactly one chain");
}

/// `#3201 vibe-talk-directory-pending-first`: naming never happens on a read.
/// A gated `users.info` holds the behind naming while the read answers
/// pending; once filed, the name is the filed one even after Slack's changes
/// and naming is gated again, with naming counts unchanged.
#[tokio::test]
async fn directory_names_are_filed_behind_and_never_read_live() {
    let fake = Fake::start(directory_fixture(), 50).await;
    let gate = slack_fake::ReplyGate::new();
    fake.with(|state| state.gates.insert("users.info".to_owned(), gate.clone()));
    let client = gated_client(&fake);
    let request = DirectoryRequest {
        query: Some("Ada".to_owned()),
        cursor: None,
        limit: 50,
    };
    assert!(
        client
            .discover_channels(&request)
            .await
            .expect("cold")
            .pending
    );
    assert_eq!(fake.calls("users.info"), 0);
    let behind = {
        let client = client.clone();
        tokio::spawn(async move { client.refresh_channel_directory().await })
    };
    gate_saw(&gate, 1).await;
    assert!(
        client
            .discover_channels(&request)
            .await
            .expect("held")
            .pending
    );
    gate.open();
    behind.await.expect("refresh");
    let done = client.discover_channels(&request).await.expect("repoll");
    assert!(
        done.entries.iter().any(|e| e.name == "DM: Ada Lovelace"),
        "{:?}",
        done.entries
    );
    // Slack renames her and naming is held again: the read is still local.
    let regate = slack_fake::ReplyGate::new();
    fake.with(|state| {
        state.users.insert(
            "UADA00001".to_owned(),
            json!({"id":"UADA00001","name":"ada","profile":{"display_name":"","real_name":"Changed Name"}}),
        );
        state.gates.insert("users.info".to_owned(), regate.clone());
        state.gates.insert("conversations.members".to_owned(), regate.clone());
    });
    let naming = (
        fake.calls("users.info"),
        fake.calls("conversations.members"),
    );
    let again = client.discover_channels(&request).await.expect("filed");
    assert!(again.entries.iter().any(|e| e.name == "DM: Ada Lovelace"));
    assert_eq!(regate.arrived(), 0, "the read named live");
    assert_eq!(
        (
            fake.calls("users.info"),
            fake.calls("conversations.members")
        ),
        naming
    );
}

/// `#3201 vibe-talk-directory-pending-first`: a gap after a kept prefix. The
/// chain's second page fails once behind; that failure surfaces to the poll
/// missing it, the next poll answers the prefix pending, and the identical
/// request completes with no duplicates.
#[tokio::test]
async fn a_gap_after_a_kept_prefix_answers_the_prefix_pending() {
    let fake = Fake::start(wide_directory_fixture(), 4).await;
    fake.with(|state| {
        state.fail_latest.insert(
            "users.conversations".to_owned(),
            ("internal_error".to_owned(), 1),
        );
    });
    let client = fake.client();
    let request = DirectoryRequest {
        query: Some("team-3".to_owned()),
        cursor: None,
        limit: 50,
    };
    assert!(
        client
            .discover_channels(&request)
            .await
            .expect("cold")
            .pending
    );
    client.refresh_channel_directory().await;
    assert!(
        client.discover_channels(&request).await.is_err(),
        "the gap page's stored failure never surfaced"
    );
    let prefix = client.discover_channels(&request).await.expect("prefix");
    assert!(prefix.pending && prefix.partial);
    assert_eq!(prefix.next_cursor, None);
    assert_eq!(
        prefix
            .entries
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        ["#team-3"]
    );
    client.refresh_channel_directory().await;
    let done = client.discover_channels(&request).await.expect("repoll");
    assert_eq!(
        done.entries
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        ["#team-3", "#team-30", "#team-31"],
        "the prefix was duplicated or the gap stayed"
    );
}

/// `#3201 vibe-talk-directory-pending-first`: an exact wanted cursor is
/// fetched before the chain, so a refetched chain that no longer reaches an
/// old gap cursor (the listing now fits one page) still answers it.
#[tokio::test]
async fn an_exact_wanted_cursor_is_fetched_before_a_changed_chain() {
    let fake = Fake::start(wide_directory_fixture(), 4).await;
    fake.with(|state| {
        state.fail_latest.insert(
            "users.conversations".to_owned(),
            ("internal_error".to_owned(), 1),
        );
    });
    let client = fake.client().with_directory_keep(Duration::from_millis(50));
    let browse = DirectoryRequest {
        query: None,
        cursor: None,
        limit: 4,
    };
    assert!(
        client
            .discover_channels(&browse)
            .await
            .expect("cold")
            .pending
    );
    client.refresh_channel_directory().await;
    let first = client.discover_channels(&browse).await.expect("root");
    let continuation = DirectoryRequest {
        query: None,
        cursor: first.next_cursor.clone(),
        limit: 50,
    };
    assert!(continuation.cursor.is_some());
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(client.discover_channels(&continuation).await.is_err());
    assert!(
        client
            .discover_channels(&continuation)
            .await
            .expect("gap")
            .pending
    );
    // The chain changes under it: one page now holds the whole listing.
    fake.with(|state| state.page_cap = 50);
    let before = fake.requests("users.conversations").len();
    client.refresh_channel_directory().await;
    let sent = fake.requests("users.conversations");
    assert_eq!(
        sent[before].get("cursor").map(String::as_str),
        Some("off:4"),
        "the exact cursor was not fetched first: {sent:?}"
    );
    assert!(!sent[before + 1].contains_key("cursor"), "then the chain");
    let done = client
        .discover_channels(&continuation)
        .await
        .expect("repoll");
    assert_eq!(done.entries.len(), 28);
    assert!(!done.pending);
}

/// `#3201`: a stale listing whose refresh fails keeps answering dated — a
/// stored failure surfaces only when its page is missing.
#[tokio::test]
async fn a_stale_listing_survives_a_failing_refresh() {
    let fake = Fake::start(directory_fixture(), 50).await;
    let client = fake.client().with_directory_keep(Duration::from_millis(50));
    let request = DirectoryRequest {
        query: Some("team".to_owned()),
        cursor: None,
        limit: 50,
    };
    assert_eq!(
        discover(&client, &request)
            .await
            .expect("warm")
            .entries
            .len(),
        10
    );
    tokio::time::sleep(Duration::from_millis(80)).await;
    fake.with(|state| {
        state.fail.insert(
            "users.conversations".to_owned(),
            "internal_error".to_owned(),
        );
    });
    assert!(client
        .discover_channels(&request)
        .await
        .expect("stale")
        .as_of_ms
        .is_some());
    client.refresh_channel_directory().await;
    let stale = client
        .discover_channels(&request)
        .await
        .expect("still stale");
    assert_eq!(stale.entries.len(), 10);
    assert!(stale.as_of_ms.is_some() && !stale.pending);
}

/// `#3201`: past the chain bound and the kept-page budget — ten kept pages
/// answer partial with a real continuation, and pages the 25-page chain never
/// reached land by exact wants.
#[tokio::test]
async fn a_listing_past_the_chain_bound_lands_page_by_page() {
    let mut state = FakeState::default();
    for i in 0..110 {
        state.memberships.push(
            json!({"id": format!("C0000WIDE{i:03}"), "name": format!("team-{i}"), "is_private": false}),
        );
    }
    let fake = Fake::start(state, 4).await;
    let client = fake.client();
    let mut request = DirectoryRequest {
        query: Some("team-109".to_owned()),
        cursor: None,
        limit: 50,
    };
    assert!(
        client
            .discover_channels(&request)
            .await
            .expect("cold")
            .pending
    );
    client.refresh_channel_directory().await;
    assert_eq!(fake.calls("users.conversations"), 25, "the chain bound");
    let first = client.discover_channels(&request).await.expect("kept walk");
    assert!(first.partial && !first.pending && first.next_cursor.is_some());
    request.cursor = first.next_cursor;
    let mut names = Vec::new();
    loop {
        let page = discover(&client, &request).await.expect("page");
        names.extend(page.entries.into_iter().map(|e| e.name));
        request.cursor = page.next_cursor;
        if request.cursor.is_none() {
            break;
        }
    }
    assert_eq!(names, ["#team-109"]);
    assert_eq!(fake.calls("users.conversations"), 28, "exact pages only");
}

#[tokio::test]
async fn identity_comes_from_auth_test_and_is_remembered() {
    let (state, _) = linear(1);
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    assert_eq!(client.self_author_id(), None);
    let identity = client.identity().await.expect("identity");
    assert_eq!(identity.id, SELF_USER);
    assert_eq!(identity.username, "vibe-bot");
    assert_eq!(client.self_author_id().as_deref(), Some(SELF_USER));
    assert_eq!(client.owner_author_id().as_deref(), Some("UOWNER001"));
    assert_eq!(client.provider_name(), "Slack");
}

/// `#208 persistent-cache`: the message cache takes an account to be the same one only when its
/// workspace matches too, so the workspace is `auth.test`'s `team_id`, and a missing or blank one
/// is no workspace rather than an empty name.
#[tokio::test]
async fn identity_carries_the_workspace_auth_test_names_and_no_blank_one() {
    let (state, _) = linear(1);
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    assert_eq!(
        client
            .identity()
            .await
            .expect("identity")
            .workspace
            .as_deref(),
        Some(TEAM)
    );
    fake.with(|state| state.team = Some("T0000OTHER".to_owned()));
    assert_eq!(
        client
            .identity()
            .await
            .expect("identity")
            .workspace
            .as_deref(),
        Some("T0000OTHER")
    );
    fake.with(|state| state.team = Some(String::new()));
    assert_eq!(client.identity().await.expect("identity").workspace, None);
    fake.with(|state| state.team = Some("   ".to_owned()));
    assert_eq!(client.identity().await.expect("identity").workspace, None);
}

#[tokio::test]
async fn slack_errors_map_to_statuses_the_probe_classifies() {
    for (method, error, status, diagnosis) in [
        ("auth.test", "invalid_auth", 401, Diagnosis::InvalidToken),
        ("auth.test", "token_revoked", 401, Diagnosis::InvalidToken),
        (
            "conversations.history",
            "missing_scope",
            403,
            Diagnosis::NoAccess,
        ),
        (
            "conversations.history",
            "not_in_channel",
            403,
            Diagnosis::NoAccess,
        ),
        (
            "conversations.history",
            "channel_not_found",
            404,
            Diagnosis::UnknownChannel,
        ),
    ] {
        let (mut state, _) = linear(3);
        state.fail.insert(method.to_owned(), error.to_owned());
        let fake = Fake::start(state, 20).await;
        let client = fake.client();
        let failure = if method == "auth.test" {
            client.identity().await.expect_err("fails")
        } else {
            client.fetch_recent(&channel(), 5).await.expect_err("fails")
        };
        let rendered = failure.to_string();
        assert!(
            matches!(failure.cause(), ChatError::Status { status: got, body } if *got == status && body.contains(error)),
            "{rendered}"
        );
        assert_eq!(classify(&failure), diagnosis, "{error}");
        assert!(rendered.starts_with("Slack returned HTTP"), "{rendered}");
        assert!(!rendered.contains(TOKEN));
        if error == "missing_scope" {
            assert!(
                rendered.contains("needed scope: channels:history"),
                "{rendered}"
            );
        }
    }

    let (mut state, _) = linear(3);
    state
        .fail
        .insert("conversations.history".to_owned(), "fatal_error".to_owned());
    let fake = Fake::start(state, 20).await;
    let failure = fake
        .client()
        .fetch_recent(&channel(), 5)
        .await
        .expect_err("fails");
    assert!(
        matches!(failure.cause(), ChatError::Status { body, .. } if body.contains("conversations.history answered fatal_error")),
        "{failure}"
    );

    let mut config = fake.config();
    config.token = vibe_talk::config::Secret::new("xoxb-wrong-token");
    let wrong = HttpSlackClient::new(&config).expect("client");
    assert_eq!(
        classify(&wrong.identity().await.expect_err("bad token")),
        Diagnosis::InvalidToken
    );
}

#[tokio::test]
async fn a_rate_limit_is_waited_out_within_budget_and_reported_beyond_it() {
    let (mut state, real) = linear(3);
    state.rate_limit_once = Some(("conversations.history".to_owned(), 1));
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    let started = Instant::now();
    let messages = client.fetch_recent(&channel(), 5).await.expect("retried");
    assert!(
        started.elapsed() >= Duration::from_millis(950),
        "Retry-After was not honoured: {:?}",
        started.elapsed()
    );
    assert_eq!(ts_list(&messages), real);
    assert_eq!(fake.calls("conversations.history"), 2);

    fake.with(|state| state.rate_limit_once = Some(("conversations.history".to_owned(), 120)));
    let started = Instant::now();
    let error = client
        .fetch_recent(&channel(), 5)
        .await
        .expect_err("beyond the budget");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "a wait longer than the budget must be refused before it is taken"
    );
    assert!(matches!(error.cause(), ChatError::RateLimited(limit)
        if limit.provider == "slack" && limit.route == "conversations.history" && limit.attempts == 1));
    assert_eq!(error.retry_after(), Some(Duration::from_secs(120)));
    assert_eq!(classify(&error), Diagnosis::RateLimited);
    let rendered = error.to_string();
    assert!(rendered.starts_with("Slack RATE LIMIT"), "{rendered}");

    // An author lookup never waits: the name degrades to the id instead.
    let mut state = FakeState::default();
    state
        .history
        .insert(CH.to_owned(), vec![plain(&ts(1, 0), "UADA00001", "hi")]);
    state.users.insert(
        "UADA00001".to_owned(),
        json!({"id":"UADA00001","name":"ada"}),
    );
    state.rate_limit_once = Some(("users.info".to_owned(), 20));
    let fake = Fake::start(state, 20).await;
    let started = Instant::now();
    let messages = fake
        .client()
        .fetch_recent(&channel(), 5)
        .await
        .expect("read");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(messages[0].author, "UADA00001");
}

#[tokio::test]
async fn the_token_never_appears_in_an_error_or_a_debug_rendering() {
    let (mut state, _) = linear(3);
    state.echo_token_500 = true;
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    let error = client
        .fetch_recent(&channel(), 5)
        .await
        .expect_err("server error");
    let rendered = error.to_string();
    assert!(rendered.contains("HTTP 500"), "{rendered}");
    assert!(rendered.contains("<redacted>"), "{rendered}");
    assert!(!rendered.contains(TOKEN), "token leaked: {rendered}");
    assert!(!format!("{error:?}").contains(TOKEN));
    assert!(!format!("{client:?}").contains(TOKEN));
    assert!(!format!("{:?}", fake.config()).contains(TOKEN));
    for failure in [
        client.identity().await.expect_err("fails"),
        client
            .register_channel(CH, "label")
            .await
            .expect_err("fails"),
        client
            .post_message(&channel(), "hello", None)
            .await
            .expect_err("fails"),
    ] {
        assert!(!failure.to_string().contains(TOKEN));
    }
}

#[tokio::test]
async fn an_id_from_another_provider_is_refused_before_any_request() {
    let (state, _) = linear(3);
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    for bad in ["1532416065114607829", "general", "C0000MAIN1~nope"] {
        let error = client
            .fetch_recent(&ChannelId(bad.to_owned()), 5)
            .await
            .expect_err("not a Slack channel");
        assert!(matches!(error.cause(), ChatError::Refused(_)), "{bad}");
    }
    let foreign = MessageId(((1_u64 << 22) | 1000).to_string());
    assert!(client
        .fetch_page(&channel(), 5, Some(&foreign), None)
        .await
        .is_err());
    assert_eq!(fake.calls("conversations.history"), 0);
}

/// `#203 incremental-refresh`. A server that repeats a thread's root on every replies page must
/// not make a thread delta stop short. A delta asks for one more reply than it returns to learn
/// whether more remain; were the root counted in that, three new replies on pages of two would come
/// back as two and no `more`. The page reader drops anything outside its bounds, the root included,
/// before a caller counts, and this pins that it stays so.
#[tokio::test]
async fn a_thread_delta_with_more_replies_than_a_page_says_so_when_the_root_is_repeated() {
    let (mut state, [_, r2, _]) = three_threads();
    state.root_always = true;
    let fake = Fake::start(state, 4).await;
    let client = fake.client();
    let thread = TimelineRequest {
        thread_id: Some(r2.clone()),
        ..page_request(TimelineView::Thread, 25)
    };
    let newest = client
        .fetch_timeline(&channel(), &thread)
        .await
        .expect("thread");
    fake.with(|state| {
        let replies = state
            .replies
            .get_mut(&(CH.to_owned(), r2.clone()))
            .expect("replies");
        for second in 5000..5003 {
            replies.push(
                json!({"type": "message", "ts": ts(second, 0), "thread_ts": r2,
                "user": "UREPLIER1", "text": format!("reply {second}"),
                "user_profile": {"display_name": "Replier"}}),
            );
        }
    });
    let two = TimelineRequest {
        thread_id: Some(r2.clone()),
        ..page_request(TimelineView::Thread, 2)
    };
    let first = client
        .fetch_timeline(
            &channel(),
            &TimelineRequest {
                after: newest.next_after.clone(),
                ..two.clone()
            },
        )
        .await
        .expect("thread delta");
    assert_eq!(ts_list(&first.messages), [ts(5000, 0), ts(5001, 0)]);
    assert!(
        first.delta.as_ref().expect("a delta").more,
        "a third new reply waited for the next refresh"
    );
    let rest = client
        .fetch_timeline(
            &channel(),
            &TimelineRequest {
                after: first.next_after.clone(),
                ..two
            },
        )
        .await
        .expect("the rest");
    assert_eq!(ts_list(&rest.messages), [ts(5002, 0)]);
    assert!(!rest.delta.expect("a delta").more);
}

/// `#203 incremental-refresh`. A conversation's Main, and one thread, are read forward with
/// `oldest=`: only what was posted after the newest message delivered, oldest first, and said to
/// carry additions only. The thread list and Flat issue no native cursor.
#[tokio::test]
async fn main_and_a_thread_are_read_forward_from_the_newest_ts_delivered() {
    let (state, [_, r2, _]) = three_threads();
    let fake = Fake::start(state, 4).await;
    let client = fake.client();
    let main = page_request(TimelineView::Main, 7);
    let newest = client
        .fetch_timeline(&channel(), &main)
        .await
        .expect("main");
    let cursor = newest.next_after.expect("Main is read forward natively");
    fake.with(|state| {
        let list = state.history.get_mut(CH).expect("history");
        list.push(profiled(&ts(3000, 0), "UADA00001", "Ada", "after the read"));
        list.push(profiled(&ts(3001, 0), "UADA00001", "Ada", "and again"));
    });
    let first = client
        .fetch_timeline(
            &channel(),
            &TimelineRequest {
                after: Some(cursor),
                ..page_request(TimelineView::Main, 1)
            },
        )
        .await
        .expect("delta");
    assert_eq!(ts_list(&first.messages), [ts(3000, 0)]);
    let said = first.delta.as_ref().expect("a delta");
    assert!(said.more && !said.complete, "{said:?}");
    assert!(!first.has_more && first.next_before.is_none());
    assert!(fake
        .requests("conversations.history")
        .last()
        .is_some_and(|params| params.contains_key("oldest")));
    let second = client
        .fetch_timeline(
            &channel(),
            &TimelineRequest {
                after: first.next_after.clone(),
                ..page_request(TimelineView::Main, 1)
            },
        )
        .await
        .expect("the rest");
    assert_eq!(ts_list(&second.messages), [ts(3001, 0)]);
    assert!(!second.delta.expect("a delta").more);

    let thread = TimelineRequest {
        thread_id: Some(r2.clone()),
        ..page_request(TimelineView::Thread, 25)
    };
    let newest = client
        .fetch_timeline(&channel(), &thread)
        .await
        .expect("thread");
    let cursor = newest
        .next_after
        .expect("a thread is read forward natively");
    fake.with(|state| {
        state
            .replies
            .get_mut(&(CH.to_owned(), r2.clone()))
            .expect("replies")
            .push(
                json!({"type": "message", "ts": ts(5000, 0), "thread_ts": r2, "user": "UREPLIER1",
                "text": "a reply after the read", "user_profile": {"display_name": "Replier"}}),
            );
    });
    let delta = client
        .fetch_timeline(
            &channel(),
            &TimelineRequest {
                after: Some(cursor.clone()),
                ..thread.clone()
            },
        )
        .await
        .expect("thread delta");
    assert_eq!(
        ts_list(&delta.messages),
        [ts(5000, 0)],
        "the root or an old reply came back"
    );
    assert_eq!(delta.thread.expect("the current summary").id, r2);
    // Bound to the view it was issued for.
    let crossed = client
        .fetch_timeline(
            &channel(),
            &TimelineRequest {
                after: Some(cursor),
                ..page_request(TimelineView::Main, 7)
            },
        )
        .await
        .expect_err("a thread's cursor read as Main's");
    assert!(
        matches!(crossed.cause(), ChatError::CursorExpired(_)),
        "{crossed}"
    );
    // A cursor this backend did not issue for this read — a bridge's, from before the channel was
    // configured here, or one carried over a change to what the view is — is gone, not a bad
    // request: the page reads the newest page instead of failing every refresh with it.
    for request in [
        TimelineRequest {
            after: Some("rev-1".to_owned()),
            ..page_request(TimelineView::Main, 7)
        },
        TimelineRequest {
            after: first.next_after.clone(),
            ..page_request(TimelineView::Threads, 7)
        },
    ] {
        let error = client
            .fetch_timeline(&channel(), &request)
            .await
            .expect_err("a cursor this backend cannot continue");
        assert!(
            matches!(error.cause(), ChatError::CursorExpired(_)),
            "{:?}: {error}",
            request.view
        );
    }
    for view in [TimelineView::Threads, TimelineView::Flat] {
        let page = client
            .fetch_timeline(&channel(), &page_request(view, 7))
            .await
            .expect("page");
        assert_eq!(
            page.next_after, None,
            "{view:?} issued a native forward cursor"
        );
    }
}

/// Put `client` into the state a refused read leaves it in: Slack answered a rate limit a moment
/// ago, with a `Retry-After` that has already run out. The read gives up at once, as a read the
/// message cache stands in for does.
async fn begin_limiting(fake: &Fake, client: &HttpSlackClient) {
    fake.with(|state| state.rate_limit_once = Some(("conversations.history".to_owned(), 0)));
    let error = vibe_talk::read_reason::hurry(true, client.fetch_recent(&channel(), 5))
        .await
        .expect_err("refused");
    assert!(
        matches!(error.cause(), ChatError::RateLimited(_)),
        "{error}"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
}

/// `#699 vt-send-priority`. Live, a send took 35 s: 30 of them its own read of the thread it was
/// posting into, refused three times behind a ten-second `Retry-After` while background reads kept
/// the account's bucket empty. Now, while Slack is limiting, a send and its read try again on their
/// own short schedule, live work pauses beside it, and a person's read holds until it is out.
#[tokio::test]
async fn a_send_while_slack_refuses_reads_goes_out_first() {
    use vibe_talk::read_reason::ReadReason;
    let (state, [r1, _, _]) = three_threads();
    let fake = Fake::start(state, 20).await;
    let client = std::sync::Arc::new(fake.client());
    begin_limiting(&fake, &client).await;
    fake.with(|state| {
        // The bucket refills in a fraction of the ten seconds Slack names.
        state
            .rate_limit_many
            .insert("conversations.replies".to_owned(), (10, 2));
        state
            .rate_limit_many
            .insert("chat.postMessage".to_owned(), (10, 1));
        // So the post is plainly in flight while the reads below are asked.
        state.post_delay = Some(Duration::from_millis(600));
    });
    let history_before = fake.calls("conversations.history");
    let started = Instant::now();
    let send = {
        let client = std::sync::Arc::clone(&client);
        let r1 = r1.clone();
        tokio::spawn(async move {
            let posted = client
                .post_in_thread(&channel(), &r1, "the owner's words", None)
                .await;
            (posted, Instant::now())
        })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    let live = ReadReason::LivePoll
        .scope(client.fetch_recent(&channel(), 5))
        .await
        .expect_err("live work pauses beside a send");
    assert!(matches!(live.cause(), ChatError::RateLimited(_)), "{live}");
    let read_started = Instant::now();
    let person = client
        .fetch_recent(&channel(), 5)
        .await
        .expect("a person's read still goes");
    let read_done = Instant::now();
    assert!(!person.is_empty());
    let (posted, posted_at) = send.await.expect("send task");
    let posted = posted.expect("posted");
    assert_eq!(posted.content, "the owner's words");
    assert!(
        posted_at.duration_since(started) < Duration::from_secs(8),
        "the send waited out Slack's Retry-After: {:?}",
        posted_at.duration_since(started)
    );
    assert!(
        read_started < posted_at && read_done >= posted_at,
        "a person's read asked while the send was in flight went ahead of it"
    );
    assert_eq!(
        fake.calls("conversations.replies"),
        3,
        "two refused, one read"
    );
    assert_eq!(fake.calls("chat.postMessage"), 2, "one refused, one posted");
    assert_eq!(
        fake.calls("conversations.history"),
        history_before + 1,
        "only the person's read was sent; live work was not"
    );
    // The send's read was answered in the end, so the ten seconds Slack named for it are over: a
    // person's read of a thread goes at once.
    let started = Instant::now();
    client
        .fetch_thread_message(&channel(), &r1, &mid(&r1))
        .await
        .expect("root");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "waited out a Retry-After that had cleared: {:?}",
        started.elapsed()
    );
}

/// `#699 vt-send-priority`. While Slack is limiting, the reads nobody is waiting on give way:
/// naming and backfill are not sent, a read the message cache would answer is not sent, and live
/// work goes but makes one try, never waiting out a `Retry-After`. A person's read still goes.
#[tokio::test]
async fn background_reads_give_way_while_slack_is_limiting() {
    use vibe_talk::read_reason::ReadReason;
    let (state, _) = linear(3);
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    begin_limiting(&fake, &client).await;
    let sent = fake.calls("conversations.history");
    for reason in [ReadReason::Naming, ReadReason::Backfill] {
        let error = reason
            .scope(client.fetch_recent(&channel(), 5))
            .await
            .expect_err("paused");
        assert!(
            matches!(error.cause(), ChatError::RateLimited(_)),
            "{reason}"
        );
        let wait = error.retry_after().expect("says how long");
        assert!(
            wait > Duration::ZERO && wait <= Duration::from_secs(10),
            "a paused read is told to come back soon, not when limiting ends: {wait:?}"
        );
    }
    vibe_talk::read_reason::hurry(true, client.fetch_recent(&channel(), 5))
        .await
        .expect_err("the cache answers it");
    assert_eq!(
        fake.calls("conversations.history"),
        sent,
        "nothing was sent"
    );

    // Live work goes, every read of a tick, with no send in flight.
    for _ in 0..2 {
        ReadReason::LivePoll
            .scope(client.fetch_recent(&channel(), 5))
            .await
            .expect("live work goes");
    }
    assert_eq!(fake.calls("conversations.history"), sent + 2);
    // But it gives up at a rate limit rather than waiting out ten seconds, so the poller's own
    // backoff takes over.
    fake.with(|state| state.rate_limit_once = Some(("conversations.history".to_owned(), 10)));
    let started = Instant::now();
    let error = ReadReason::LivePoll
        .scope(client.fetch_recent(&channel(), 5))
        .await
        .expect_err("one try");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(error.retry_after(), Some(Duration::from_secs(10)));
    assert_eq!(fake.calls("conversations.history"), sent + 3);

    // A client Slack has not refused reads for naming as before.
    let calm = fake.client();
    ReadReason::Naming
        .scope(calm.fetch_recent(&channel(), 5))
        .await
        .expect("not limiting");
}

/// `#1847 vibe-talk-slack-communication-audit`: a limited answer on the
/// backfill path teaches the shared learned ceiling, and the next background
/// read is held by it without being sent — while a person's read still goes.
/// The client here has no configured `calls_per_minute` at all, as the live
/// deployment that showed no ceiling-change lines: learning starts from the
/// base ceiling (20), so one 429 halves the background ceiling to 10.
#[tokio::test]
async fn a_backfill_429_lowers_the_shared_ceiling_for_the_next_background_read() {
    use vibe_talk::read_reason::ReadReason;
    let (mut state, _) = linear(5);
    state
        .rate_limit_many
        .insert("conversations.history".to_owned(), (1, usize::MAX));
    let fake = Fake::start(state, 20).await;
    let client = fake.client();

    // Backfill gives up at the first limit; that answer teaches the ceiling.
    let limited = ReadReason::Backfill
        .scope(client.fetch_page(&channel(), 5, None, None))
        .await;
    assert!(
        limited
            .as_ref()
            .is_err_and(|error| error.to_string().contains("RATE LIMIT")),
        "{limited:?}"
    );
    assert_eq!(fake.calls("conversations.history"), 1);

    // The next background reads — refresh and backfill alike — are held by
    // the shared budget the 429 fed, without being sent (the client refuses
    // them itself: no further call reaches the fake). The learned ceiling
    // this teaches (20 halved to 10) is asserted in `slack::budget`'s tests.
    fake.with(|state| state.rate_limit_many.clear());
    for reason in [ReadReason::Refresh, ReadReason::Backfill] {
        let held = reason
            .scope(client.fetch_page(&channel(), 5, None, None))
            .await;
        assert!(held.is_err(), "{reason} was not held after the 429");
        assert_eq!(
            fake.calls("conversations.history"),
            1,
            "a held {reason} read must not be sent"
        );
    }

    // A person's read is never held by what background work taught: it waits
    // out the one-second Retry-After and goes through.
    ReadReason::Enter
        .scope(client.fetch_page(&channel(), 5, None, None))
        .await
        .expect("a person's read goes through");
    assert_eq!(fake.calls("conversations.history"), 2);
}

/// `#699 vt-send-priority`. A reply into a thread a read has just returned goes in without reading
/// the thread again first; one into a thread nobody has read lately is still proved first.
#[tokio::test]
async fn a_reply_into_a_thread_just_read_is_not_read_again_first() {
    let (state, [r1, _, r3]) = three_threads();
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    client
        .fetch_thread_message(&channel(), &r1, &mid(&r1))
        .await
        .expect("root");
    let reads = fake.calls("conversations.replies");
    client
        .post_in_thread(&channel(), &r1, "straight in", None)
        .await
        .expect("posted");
    assert_eq!(fake.calls("conversations.replies"), reads);
    client
        .post_in_thread(&channel(), &r3, "proved first", None)
        .await
        .expect("posted");
    assert_eq!(fake.calls("conversations.replies"), reads + 1);
    assert_eq!(fake.calls("chat.postMessage"), 2);
}
