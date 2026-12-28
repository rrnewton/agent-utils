//! `#210 voice-catchup-speed`: a catch-up answers by a deadline against a slow chat provider that
//! reads one channel at a time, from what the server holds when a channel is not read again in
//! time.
//!
//! The provider here is [`vibe_talk::testing::SlowChat`]: every read queues for one slot and then
//! takes two seconds, the measured median of the adapter this was written against. The clock is
//! paused, so the durations asserted below are exact and the suite spends none of them.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tokio::time::Instant;
use tower::ServiceExt as _;

use vibe_talk::auth::Scope;
use vibe_talk::chat::ChatClient;
use vibe_talk::discord::fake::FakeDiscord;
use vibe_talk::live::LiveKind;
use vibe_talk::mcp::protocol::{dispatch, Outcome};
use vibe_talk::model::ChannelId;
use vibe_talk::ops::{self, ActivityRequest, Currency, OpError};
use vibe_talk::recent::{self, ACTIVITY_DEADLINE, COLD_DEADLINE};
use vibe_talk::state::AppState;
use vibe_talk::testing::{self, SlowChat, READ_CHANNEL, READ_TOKEN, WRITE_CHANNEL, WRITE_TOKEN};

/// A third channel, so a catch-up costs what the measured ones did: three reads.
const THIRD: &str = "3333333333";

/// One read once it holds the slot: the measured median was 1.9 seconds.
const READ: Duration = Duration::from_secs(2);

const HOUR_MS: i64 = 3_600_000;

struct Harness {
    state: AppState,
    fake: Arc<FakeDiscord>,
    slow: Arc<SlowChat>,
}

/// How the provider in a [`Harness`] behaves.
#[derive(Clone, Copy, Default)]
struct Provider {
    /// An adapter delivers live events, as on the deployment this was written against: a held
    /// window is reused for [`recent::REUSE_LIVE_FED`] rather than [`recent::REUSE_UNFED`].
    fed: bool,
    /// Every read answers with the channel as it stood when the read took the slot.
    as_of_start: bool,
}

fn harness_with(delay: Duration) -> Harness {
    harness_from(delay, Provider::default())
}

fn harness_from(delay: Duration, provider: Provider) -> Harness {
    let mut toml = testing::config_toml().replace(
        "[elevenlabs]",
        &format!("[[channels]]\nid = \"{THIRD}\"\nlabel = \"night shift\"\nwritable = false\n\n[elevenlabs]"),
    );
    if provider.fed {
        toml.push_str("\n[ingest]\ntoken = \"test-ingest-token-0000000000\"\n");
    }
    let (mut state, fake, _elevenlabs) = testing::state_from_toml(&toml);
    fake.register_channel(&channel(THIRD));
    let now = ops::now_ms();
    for (id, text) in [
        (READ_CHANNEL, "build is green"),
        (WRITE_CHANNEL, "ship it"),
        (THIRD, "pager is quiet"),
    ] {
        fake.seed_at(&channel(id), "agent", text, now - HOUR_MS);
    }
    let mut slow = SlowChat::new(Arc::clone(&fake), delay);
    if provider.as_of_start {
        slow = slow.answering_as_of_the_start();
    }
    let slow = Arc::new(slow);
    let client: Arc<dyn ChatClient> = slow.clone();
    state.replace_chat(client);
    Harness { state, fake, slow }
}

fn harness() -> Harness {
    harness_with(READ)
}

fn channel(id: &str) -> ChannelId {
    ChannelId(id.to_owned())
}

async fn catch_up(state: &AppState) -> ops::Activity {
    ops::activity(
        state,
        Scope::Read,
        ActivityRequest {
            hours: None,
            per_channel_limit: None,
            channel: None,
            now_ms: ops::now_ms(),
            unread_only: false,
            channels: &[],
            include_system: false,
        },
    )
    .await
    .expect("a catch-up answers")
}

fn part<'a>(activity: &'a ops::Activity, id: &str) -> &'a ops::ChannelActivity {
    activity
        .channels
        .iter()
        .find(|c| c.channel.id.as_str() == id)
        .unwrap_or_else(|| panic!("{id} is not in the answer"))
}

fn said(activity: &ops::Activity, id: &str) -> Vec<String> {
    part(activity, id)
        .read
        .as_ref()
        .unwrap_or_else(|e| panic!("{id} was not answered: {e}"))
        .entries
        .iter()
        .map(|e| e.summary.clone())
        .collect()
}

fn current(activity: &ops::Activity, id: &str) -> bool {
    part(activity, id).currency == Currency::Current
}

fn tool_call() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": "recent_activity", "arguments": {} },
    })
}

fn text_of(outcome: &Outcome) -> String {
    let Outcome::Reply(response) = outcome else {
        panic!("expected a reply, got {outcome:?}");
    };
    let result = response.result.as_ref().expect("a result");
    assert_eq!(result["isError"], false, "{result}");
    result["content"][0]["text"]
        .as_str()
        .expect("text")
        .to_owned()
}

/// The measured case, cold: nothing held, three reads in series. The catch-up waits for reads it
/// has nothing to stand in for, and still answers inside the voice runtime's fifteen seconds.
#[tokio::test(start_paused = true)]
async fn a_cold_catch_up_waits_for_the_reads_it_has_nothing_to_stand_in_for() {
    let h = harness();
    let began = Instant::now();
    let activity = catch_up(&h.state).await;
    let took = began.elapsed();

    assert_eq!(took, 3 * READ, "three reads, one at a time: {took:?}");
    assert!(took < COLD_DEADLINE);
    for (id, text) in [
        (READ_CHANNEL, "build is green"),
        (WRITE_CHANNEL, "ship it"),
        (THIRD, "pager is quiet"),
    ] {
        assert_eq!(said(&activity, id), [text]);
        assert!(current(&activity, id), "{id}");
    }
    assert_eq!(h.slow.reads(), 3, "one read per channel");
}

/// What the call-start warm-up buys: the greeting covers the reads, and the agent's first
/// catch-up is answered from them well inside the deadline, without asking again.
#[tokio::test(start_paused = true)]
async fn a_catch_up_after_a_call_starts_answers_inside_the_deadline() {
    let h = harness();
    assert_eq!(recent::warm(&h.state), 3);
    // A second call start in the same breath reads nothing more.
    recent::warm(&h.state);
    // The greeting: measured at five to six seconds before the first tool call.
    tokio::time::sleep(Duration::from_millis(5_500)).await;

    let began = Instant::now();
    let activity = catch_up(&h.state).await;
    let took = began.elapsed();

    assert!(took <= ACTIVITY_DEADLINE, "{took:?}");
    assert_eq!(
        took,
        Duration::from_millis(500),
        "it waited only for the third read to land"
    );
    for id in [READ_CHANNEL, WRITE_CHANNEL, THIRD] {
        assert!(current(&activity, id), "{id}");
    }
    assert_eq!(
        h.slow.reads(),
        3,
        "the catch-up used the call start's reads instead of queueing its own"
    );
}

/// The incident of 10-07: one provider command stalled for a minute. `#649 voice-agent-tools`: the
/// catch-up answers at once from the held copies, labelled, and reads every channel behind the
/// answer; the next catch-up finds the channel read in time current, and the stalled channel and
/// the one queued behind it still labelled. Neither catch-up waited, and the second asked the
/// provider for nothing.
#[tokio::test(start_paused = true)]
async fn a_stalled_channel_is_answered_from_its_held_copy_and_a_retry_adds_no_reads() {
    let h = harness();
    catch_up(&h.state).await;
    // Long enough that every window must be read again.
    tokio::time::sleep(Duration::from_secs(20)).await;
    h.slow
        .stall(&channel(WRITE_CHANNEL), Duration::from_secs(58));
    let before = h.slow.reads();

    let began = Instant::now();
    let activity = catch_up(&h.state).await;
    let took = began.elapsed();

    assert_eq!(
        took,
        Duration::ZERO,
        "answered at once from the held copies"
    );
    for id in [READ_CHANNEL, WRITE_CHANNEL, THIRD] {
        match part(&activity, id).currency {
            Currency::Held { age, failed } => {
                assert!(age >= Duration::from_secs(20), "{id}: {age:?}");
                assert_eq!(failed, None, "{id}: still being read, not failed");
            }
            other => panic!("{id} was presented as {other:?}"),
        }
    }
    assert_eq!(
        said(&activity, WRITE_CHANNEL),
        ["ship it"],
        "stale, not dropped"
    );
    // The reads it started run on behind the answer.
    tokio::time::sleep(ACTIVITY_DEADLINE).await;
    assert_eq!(h.slow.reads() - before, 3);

    // The retry, at the voice runtime's pace.
    let began = Instant::now();
    let text = text_of(&dispatch(&h.state, Scope::Read, &tool_call()).await);
    assert_eq!(began.elapsed(), Duration::ZERO);
    assert_eq!(
        h.slow.reads() - before,
        3,
        "the retry queued more reads behind the stalled one"
    );
    let lead = text
        .lines()
        .find(|line| line.starts_with("lead team"))
        .expect("the stalled channel has a block");
    assert!(lead.contains("NOT CURRENT"), "{lead}");
    assert!(lead.contains("a fresh read is running"), "{lead}");
    assert!(lead.contains("as of "), "{lead}");
    assert!(lead.contains("may be missing newer messages"), "{lead}");
    let build = text
        .lines()
        .find(|line| line.starts_with("build noise"))
        .expect("the current channel has a block");
    assert!(!build.contains("NOT CURRENT"), "{build}");

    // When the stall clears, the reads already running bring every channel up to date.
    tokio::time::sleep(Duration::from_secs(60)).await;
    let before = h.slow.reads();
    let activity = catch_up(&h.state).await;
    for id in [WRITE_CHANNEL, THIRD] {
        assert!(current(&activity, id), "{id}");
    }
    tokio::time::sleep(READ).await;
    assert_eq!(
        h.slow.reads() - before,
        1,
        "only the window past reuse is read again"
    );
}

/// The voice runtime gives up at fifteen seconds and drops the call. The reads it started do not
/// go to waste: they land in the windows, and the retry is answered from them at once.
#[tokio::test(start_paused = true)]
async fn an_abandoned_catch_up_still_fills_the_windows_for_the_next_one() {
    let h = harness();
    let abandoned = tokio::time::timeout(Duration::from_millis(500), catch_up(&h.state)).await;
    assert!(abandoned.is_err(), "the caller gave up first");

    tokio::time::sleep(Duration::from_secs(7)).await;
    for id in [READ_CHANNEL, WRITE_CHANNEL, THIRD] {
        assert!(h.state.live.recent().holds(&channel(id)), "{id}");
    }
    let before = h.slow.reads();
    let began = Instant::now();
    let activity = catch_up(&h.state).await;
    assert_eq!(
        began.elapsed(),
        Duration::ZERO,
        "answered from what the abandoned call read"
    );
    assert_eq!(h.slow.reads(), before);
    for id in [READ_CHANNEL, WRITE_CHANNEL, THIRD] {
        assert!(current(&activity, id), "{id}");
    }
}

/// A read that fails is answered from the held copy, naming the failure, rather than failing the
/// whole answer the way it does when nothing is held.
#[tokio::test(start_paused = true)]
async fn a_failed_read_is_answered_from_the_held_copy_and_names_the_failure() {
    let h = harness_with(Duration::from_millis(500));
    catch_up(&h.state).await;
    tokio::time::sleep(Duration::from_secs(20)).await;
    h.fake.revoke_token();
    // `#649 voice-agent-tools`: this catch-up answers from the held copies at once, and the reads
    // it starts fail behind it; the next one names the failure.
    catch_up(&h.state).await;
    tokio::time::sleep(Duration::from_secs(2)).await;

    let activity = catch_up(&h.state).await;
    for id in [READ_CHANNEL, WRITE_CHANNEL, THIRD] {
        match part(&activity, id).currency {
            Currency::Held { failed, .. } => assert_eq!(failed, Some("chat_error"), "{id}"),
            other => panic!("{id} was presented as {other:?}"),
        }
        assert!(
            part(&activity, id).read.is_ok(),
            "{id}: the held copy was not served"
        );
    }
    let text = text_of(&dispatch(&h.state, Scope::Read, &tool_call()).await);
    assert!(
        text.contains("the latest read of it failed (chat_error)"),
        "{text}"
    );
}

/// A channel with nothing held and a read still running is said to be not read in time — not an
/// error that fails the answer, and not a channel with no messages.
#[tokio::test(start_paused = true)]
async fn a_channel_with_nothing_held_says_it_was_not_read_in_time() {
    let h = harness();
    h.slow
        .stall(&channel(READ_CHANNEL), Duration::from_secs(58));
    let activity = catch_up(&h.state).await;
    assert!(matches!(
        part(&activity, READ_CHANNEL).read,
        Err(OpError::NotReadInTime)
    ));
    for id in [WRITE_CHANNEL, THIRD] {
        assert!(
            matches!(part(&activity, id).read, Err(OpError::NotReadInTime)),
            "{id}: queued behind the stall"
        );
    }
    let text = text_of(&dispatch(&h.state, Scope::Read, &tool_call()).await);
    assert!(
        text.contains("not read — the chat service did not answer in time"),
        "{text}"
    );
    assert!(
        text.contains("call recent_activity again in a moment"),
        "{text}"
    );
    // `#649 voice-agent-tools`: what the agent told the owner on 2026-10-28 was this answer's
    // first line, "No messages in the last 12 hours in any channel".
    assert!(text.starts_with("NOTHING COULD BE READ"), "{text}");
    assert!(!text.contains("No messages in the last"), "{text}");
}

/// The live feed keeps a held window current: a message pushed after the read is in the next
/// catch-up, which reuses the window and asks the provider for nothing.
#[tokio::test(start_paused = true)]
async fn a_pushed_message_reaches_a_reused_window_without_a_read() {
    let h = harness();
    catch_up(&h.state).await;
    let before = h.slow.reads();
    let lead = channel(WRITE_CHANNEL);
    let id = h.fake.seed_at(&lead, "lead", "just landed", ops::now_ms());
    let pushed = h.fake.message(&id).expect("seeded");
    h.state.live.publish(&lead, pushed);

    let activity = catch_up(&h.state).await;
    assert_eq!(h.slow.reads(), before);
    assert_eq!(said(&activity, WRITE_CHANNEL), ["ship it", "just landed"]);
}

/// Opening a voice session starts the reads its first catch-up will want.
#[tokio::test(start_paused = true)]
async fn opening_a_voice_session_reads_the_channels_ahead_of_the_agent() {
    let h = harness();
    let app = vibe_talk::http::router(h.state.clone());
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/voice-session")
                .header("authorization", format!("Bearer {WRITE_TOKEN}"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("the route answers");
    assert_eq!(response.status(), StatusCode::OK);
    tokio::time::sleep(3 * READ + Duration::from_millis(1)).await;
    assert_eq!(h.slow.reads(), 3);
    for id in [READ_CHANNEL, WRITE_CHANNEL, THIRD] {
        assert!(h.state.live.recent().holds(&channel(id)), "{id}");
    }
}

/// A live adapter feeds every window, and a provider answers with the channel as it stood when the
/// read began: the deployment's shape, and the one in which a read can land after a push it does
/// not show.
fn fed_harness() -> Harness {
    harness_from(
        READ,
        Provider {
            fed: true,
            as_of_start: true,
        },
    )
}

/// Start a catch-up that needs every window read again, and come back while the lead team's read
/// is running: it took the slot two seconds in, after the first channel's, and answers with the
/// channel as it was then. Returns the catch-up, which answered at once from the held windows
/// (`#649 voice-agent-tools`) and left the reads running.
async fn into_the_lead_teams_read(h: &Harness) -> tokio::task::JoinHandle<ops::Activity> {
    catch_up(&h.state).await;
    tokio::time::sleep(recent::REUSE_LIVE_FED + Duration::from_secs(1)).await;
    let state = h.state.clone();
    let running = tokio::spawn(async move { catch_up(&state).await });
    tokio::time::sleep(READ + Duration::from_millis(400)).await;
    running
}

/// A message created upstream while the lead team's read is running reaches this server as a
/// push, and is in the window then held. The read lands after it without it; the push must
/// survive that, or the next catch-up says the channel is current while missing its newest message.
#[tokio::test(start_paused = true)]
async fn a_message_pushed_while_its_channel_is_being_read_survives_the_read_landing() {
    let h = fed_harness();
    let lead = channel(WRITE_CHANNEL);
    let running = into_the_lead_teams_read(&h).await;
    let id = h
        .fake
        .seed_at(&lead, "lead", "pushed mid read", ops::now_ms());
    h.state
        .live
        .publish(&lead, h.fake.message(&id).expect("seeded"));

    running
        .await
        .expect("the catch-up that started the read ran");
    // `#649 voice-agent-tools`: a catch-up while the read runs answers at once from the window.
    let first = catch_up(&h.state).await;
    assert!(!current(&first, WRITE_CHANNEL), "not read again yet");
    assert_eq!(said(&first, WRITE_CHANNEL), ["ship it", "pushed mid read"]);

    // The read has landed by now, without the message: it answered from before it was created.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let second = catch_up(&h.state).await;
    assert!(current(&second, WRITE_CHANNEL));
    assert_eq!(
        said(&second, WRITE_CHANNEL),
        ["ship it", "pushed mid read"],
        "the read that landed after the push undid it, and the window was served as current"
    );
}

/// The same for a delete: a message deleted while its channel is being read stays deleted when the
/// read that still had it lands.
#[tokio::test(start_paused = true)]
async fn a_message_deleted_while_its_channel_is_being_read_stays_deleted() {
    let h = fed_harness();
    let lead = channel(WRITE_CHANNEL);
    let doomed = h
        .fake
        .seed_at(&lead, "lead", "about to be deleted", ops::now_ms());
    let running = into_the_lead_teams_read(&h).await;
    let tombstone = h.fake.message(&doomed).expect("seeded");
    h.fake.delete(&doomed);
    assert!(h.state.live.publish_ingested(
        "delete-1".to_owned(),
        LiveKind::Delete,
        false,
        &lead,
        tombstone,
    ));

    running
        .await
        .expect("the catch-up that started the read ran");
    // `#649 voice-agent-tools`: a catch-up while the read runs answers at once from the window.
    let first = catch_up(&h.state).await;
    assert!(!current(&first, WRITE_CHANNEL), "not read again yet");
    assert_eq!(said(&first, WRITE_CHANNEL), ["ship it"]);

    tokio::time::sleep(Duration::from_secs(3)).await;
    let second = catch_up(&h.state).await;
    assert!(current(&second, WRITE_CHANNEL));
    assert_eq!(
        said(&second, WRITE_CHANNEL),
        ["ship it"],
        "the read that landed after the delete brought the deleted message back as current"
    );
}

/// `GET` or `DELETE` `path` on the router, as `token`, and the status it answered.
async fn call(state: &AppState, method: &str, path: &str, token: &str) -> StatusCode {
    vibe_talk::http::router(state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("the route answers")
        .status()
}

/// The owner's erase: `DELETE /api/v1/storage`.
async fn purge(state: &AppState) {
    assert_eq!(
        call(state, "DELETE", "/api/v1/storage", WRITE_TOKEN).await,
        StatusCode::OK
    );
}

/// The page's ordinary read of a channel is the newest copy of it, and the catch-up that follows
/// answers from it rather than asking the provider for the same channel again.
#[tokio::test(start_paused = true)]
async fn an_ordinary_read_of_a_channel_is_what_the_next_catch_up_answers_from() {
    let h = harness();
    let path = format!("/api/v1/channels/{READ_CHANNEL}/messages");
    assert_eq!(
        call(&h.state, "GET", &path, READ_TOKEN).await,
        StatusCode::OK
    );
    assert_eq!(h.slow.reads(), 1);
    assert!(
        h.state.live.recent().holds(&channel(READ_CHANNEL)),
        "a channel read did not reach the catch-up's memory"
    );

    let activity = catch_up(&h.state).await;
    assert_eq!(
        h.slow.reads(),
        3,
        "the catch-up read again the channel the page had just read"
    );
    assert!(current(&activity, READ_CHANNEL));
    assert_eq!(said(&activity, READ_CHANNEL), ["build is green"]);
}

/// A message pushed while the page's ordinary read of its channel is running is in the window that
/// read leaves behind, though the provider answered from before it was created.
#[tokio::test(start_paused = true)]
async fn a_push_that_arrives_while_a_channel_read_runs_survives_the_read_landing() {
    let h = fed_harness();
    let lead = channel(WRITE_CHANNEL);
    let state = h.state.clone();
    let reading =
        tokio::spawn(async move { ops::messages(&state, Scope::Read, WRITE_CHANNEL, None).await });
    tokio::time::sleep(READ / 2).await;
    let id = h
        .fake
        .seed_at(&lead, "lead", "pushed mid read", ops::now_ms());
    h.state
        .live
        .publish(&lead, h.fake.message(&id).expect("seeded"));
    let window = reading.await.expect("the read ran").expect("the read");
    assert!(
        window
            .messages
            .iter()
            .all(|m| m.content != "pushed mid read"),
        "the provider was meant to answer from before the push"
    );

    let activity = catch_up(&h.state).await;
    assert!(current(&activity, WRITE_CHANNEL));
    assert_eq!(
        said(&activity, WRITE_CHANNEL),
        ["ship it", "pushed mid read"],
        "the channel read that landed after the push undid it"
    );
}

/// `DELETE /api/v1/storage` erases the store, and the catch-up's windows and the pushes kept
/// beside them are channel text too, so it empties them as well.
#[tokio::test(start_paused = true)]
async fn the_storage_purge_leaves_no_channel_text_in_the_catch_up_memory() {
    let h = harness();
    catch_up(&h.state).await;
    let lead = channel(WRITE_CHANNEL);
    let id = h.fake.seed_at(&lead, "lead", "just landed", ops::now_ms());
    h.state
        .live
        .publish(&lead, h.fake.message(&id).expect("seeded"));
    for id in [READ_CHANNEL, WRITE_CHANNEL, THIRD] {
        assert!(h.state.live.recent().holds(&channel(id)), "{id}");
    }

    purge(&h.state).await;
    assert!(
        h.state.live.recent().is_empty(),
        "the catch-up's channel text outlived the purge"
    );
    for id in [READ_CHANNEL, WRITE_CHANNEL, THIRD] {
        assert!(!h.state.live.recent().holds(&channel(id)), "{id}");
    }
}

/// A read already running when the purge comes read the channel before the owner asked for its
/// windows to go. It must not put its window back when it lands.
#[tokio::test(start_paused = true)]
async fn a_refresh_running_across_the_purge_does_not_put_its_window_back() {
    let h = harness();
    assert_eq!(recent::warm(&h.state), 3);
    // The first channel is being read; the other two are queued behind it.
    tokio::time::sleep(READ / 2).await;
    purge(&h.state).await;

    tokio::time::sleep(3 * READ).await;
    assert_eq!(
        h.slow.reads(),
        3,
        "every read begun before the purge has landed"
    );
    assert!(
        h.state.live.recent().is_empty(),
        "a read begun before the purge put its window back"
    );
}

/// The catch-up after a purge does not answer from the windows held before it: it reads every
/// channel again, and so sees what the provider has now.
#[tokio::test(start_paused = true)]
async fn the_catch_up_after_a_purge_reads_every_channel_again() {
    let h = harness();
    catch_up(&h.state).await;
    let before = h.slow.reads();
    // Said upstream and not pushed: only a read can know of it.
    h.fake
        .seed_at(&channel(WRITE_CHANNEL), "lead", "said since", ops::now_ms());

    purge(&h.state).await;
    let activity = catch_up(&h.state).await;
    assert_eq!(
        h.slow.reads() - before,
        3,
        "the catch-up answered from windows the purge should have dropped"
    );
    for id in [READ_CHANNEL, WRITE_CHANNEL, THIRD] {
        assert!(current(&activity, id), "{id}");
    }
    assert_eq!(said(&activity, WRITE_CHANNEL), ["ship it", "said since"]);
}

/// Nor does it wait on the reads that were running when the purge came, whose windows will be
/// dropped: it starts its own, and every channel is answered from them.
#[tokio::test(start_paused = true)]
async fn a_catch_up_right_after_a_purge_does_not_wait_on_reads_begun_before_it() {
    let h = harness_with(Duration::from_millis(500));
    assert_eq!(recent::warm(&h.state), 3);
    tokio::time::sleep(Duration::from_millis(250)).await;
    purge(&h.state).await;

    let activity = catch_up(&h.state).await;
    assert_eq!(h.slow.reads(), 6, "three before the purge, three after");
    for (id, text) in [
        (READ_CHANNEL, "build is green"),
        (WRITE_CHANNEL, "ship it"),
        (THIRD, "pager is quiet"),
    ] {
        assert_eq!(said(&activity, id), [text], "{id}");
        assert!(current(&activity, id), "{id}");
    }
}

/// The text of a tool result that may be an error, and whether it was one.
fn result_of(outcome: &Outcome) -> (String, bool) {
    let Outcome::Reply(response) = outcome else {
        panic!("expected a reply, got {outcome:?}");
    };
    let result = response.result.as_ref().expect("a result");
    (
        result["content"][0]["text"]
            .as_str()
            .expect("text")
            .to_owned(),
        result["isError"].as_bool().expect("isError"),
    )
}

/// `#437 voice-full-text-catchup`. The calls of 2026-10-22: a read queued behind a stalled
/// provider ran past the voice runtime's fifteen seconds, and the runtime dropped it with nothing
/// said. A read tool now answers by its own deadline, saying why, and points at the catch-up that
/// answers from what this server holds.
#[tokio::test(start_paused = true)]
async fn a_read_tool_answers_by_its_deadline_when_the_chat_service_stalls() {
    let h = harness();
    h.slow
        .stall(&channel(READ_CHANNEL), Duration::from_secs(58));
    for (tool, arguments) in [
        ("read_page", json!({ "channel_id": READ_CHANNEL })),
        ("digest_channel", json!({ "channel_id": READ_CHANNEL })),
        (
            "find_message",
            json!({ "channel_id": READ_CHANNEL, "query": "green" }),
        ),
    ] {
        let began = Instant::now();
        let outcome = dispatch(
            &h.state,
            Scope::Read,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": tool, "arguments": arguments },
            }),
        )
        .await;
        assert_eq!(
            began.elapsed(),
            vibe_talk::mcp::protocol::TOOL_DEADLINE,
            "{tool}"
        );
        assert!(vibe_talk::mcp::protocol::TOOL_DEADLINE < Duration::from_secs(15));
        let (text, failed) = result_of(&outcome);
        assert!(failed, "{tool}: {text}");
        assert!(text.starts_with("not_read_in_time"), "{tool}: {text}");
        assert!(
            text.contains(&format!("say the {tool} read timed out")),
            "{tool}: {text}"
        );
        assert!(text.contains("recent_activity"), "{tool}: {text}");
    }
}

/// `#437 voice-full-text-catchup`. "Catch me up on that channel" is the same catch-up as "catch me
/// up": answered from the reads the call start made, with no read of its own, and only that
/// channel's messages in it.
#[tokio::test(start_paused = true)]
async fn a_catch_up_on_one_channel_answers_from_the_call_starts_reads() {
    let h = harness();
    assert_eq!(recent::warm(&h.state), 3);
    tokio::time::sleep(Duration::from_millis(6_500)).await;
    let reads = h.slow.reads();

    let began = Instant::now();
    let outcome = dispatch(
        &h.state,
        Scope::Read,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "recent_activity", "arguments": { "channel_id": "lead team" } },
        }),
    )
    .await;
    assert!(began.elapsed() < ACTIVITY_DEADLINE, "{:?}", began.elapsed());
    let (text, failed) = result_of(&outcome);
    assert!(!failed, "{text}");
    assert!(text.contains("ship it"), "{text}");
    assert!(
        !text.contains("build is green") && !text.contains("pager is quiet"),
        "only the channel asked for: {text}"
    );
    assert_eq!(h.slow.reads(), reads, "no read of its own");
}

/// `#437 voice-full-text-catchup`. The deadline cuts the wait, not the read: a chat service that
/// answers after it still fills this server's copy, and the next catch-up answers from it without
/// asking again.
#[tokio::test(start_paused = true)]
async fn a_read_that_misses_its_deadline_still_lands_for_the_next_catch_up() {
    let h = harness();
    h.slow
        .stall(&channel(READ_CHANNEL), Duration::from_secs(14));
    let outcome = dispatch(
        &h.state,
        Scope::Read,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            // A window read, as the page's ordinary read is: the read that feeds the catch-up.
            "params": { "name": "digest_channel", "arguments": { "channel_id": READ_CHANNEL } },
        }),
    )
    .await;
    assert!(result_of(&outcome).1, "missed its deadline");
    h.slow.release(&channel(READ_CHANNEL));
    // The stalled read lands two seconds after the deadline.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let before = h.slow.reads();

    let activity = catch_up(&h.state).await;
    assert!(current(&activity, READ_CHANNEL));
    assert_eq!(said(&activity, READ_CHANNEL), ["build is green"]);
    assert_eq!(
        h.slow.reads() - before,
        2,
        "only the two channels nothing had read were read; the late read was kept"
    );
}

/// Call one tool with `arguments` on a read credential, and answer its text.
async fn ask(state: &AppState, tool: &str, arguments: Value) -> String {
    let call = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": tool, "arguments": arguments },
    });
    text_of(&dispatch(state, Scope::Read, &call).await)
}

/// The owner, 2026-12-27: the voice agent "told me there were no unread messages in a channel with
/// tons of unread messages". The channel's agents answer in threads, and Discord's own page of a
/// channel leaves thread replies out, so every successful read emptied the catch-up. It reads them
/// now, first call and later ones, and the tools that read the channel's own messages say that
/// they do not.
#[tokio::test(start_paused = true)]
async fn news_in_threads_is_unread_news_on_every_call() {
    let (state, fake) = testing::state();
    fake.keep_replies_apart();
    let lead = channel(WRITE_CHANNEL);
    let now = ops::now_ms();
    let root = fake.seed_at(&lead, "agent", "the plan", now - 30 * HOUR_MS);
    fake.seed_thread_at(
        &lead,
        "agent",
        "the tests are green",
        root.as_str(),
        false,
        Some(&root),
        Some(now - HOUR_MS),
    );
    let unread = json!({ "channel_id": WRITE_CHANNEL, "unread_only": true });
    for call in 0..3 {
        let text = ask(&state, "recent_activity", unread.clone()).await;
        assert!(text.contains("the tests are green"), "call {call}: {text}");
        assert!(
            !text.contains("no unread messages in"),
            "call {call}: {text}"
        );
        // Far enough apart that each call's read has landed and the next must read again.
        tokio::time::sleep(Duration::from_secs(90)).await;
    }
    // A read of the channel's own messages does not take the replies away again.
    ops::messages(&state, Scope::Read, WRITE_CHANNEL, None)
        .await
        .expect("the channel is read");
    let text = ask(&state, "recent_activity", unread).await;
    assert!(text.contains("the tests are green"), "{text}");
    for tool in ["read_page", "count_messages"] {
        let text = ask(&state, tool, json!({ "channel_id": WRITE_CHANNEL })).await;
        assert!(
            text.contains("Replies inside threads are NOT included here"),
            "{tool}: {text}"
        );
    }
}

/// An empty copy whose newest read failed says that the channel could not be checked, never that
/// nothing is unread.
#[tokio::test(start_paused = true)]
async fn nothing_in_a_copy_that_could_not_be_refreshed_is_not_nothing_unread() {
    let (state, fake) = testing::state();
    let lead = channel(WRITE_CHANNEL);
    fake.seed_at(&lead, "agent", "old news", ops::now_ms() - 30 * HOUR_MS);
    let unread = json!({ "channel_id": WRITE_CHANNEL, "unread_only": true });
    let text = ask(&state, "recent_activity", unread.clone()).await;
    assert!(text.contains("no unread messages in the last"), "{text}");

    tokio::time::sleep(Duration::from_secs(600)).await;
    fake.fail_next("the chat service is down");
    // This call starts the read that fails; it already cannot vouch for a copy this old.
    for call in 0..2 {
        let text = ask(&state, "recent_activity", unread.clone()).await;
        assert!(
            text.contains("COULD NOT CHECK for unread messages"),
            "call {call}: {text}"
        );
        assert!(
            !text.contains("no unread messages in"),
            "call {call}: {text}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    for (tool, arguments) in [
        ("read_page", json!({ "channel_id": WRITE_CHANNEL })),
        (
            "find_message",
            json!({ "channel_id": WRITE_CHANNEL, "query": "a green build" }),
        ),
    ] {
        fake.fail_next("the chat service is down");
        let call = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": tool, "arguments": arguments },
        });
        let Outcome::Reply(response) = dispatch(&state, Scope::Read, &call).await else {
            panic!("{tool} answers");
        };
        let result = response.result.as_ref().expect("a result");
        let text = result["content"][0]["text"].as_str().expect("text");
        assert!(
            result["isError"] == true || text.contains("NOT CURRENT"),
            "{tool}: {text}"
        );
    }
}
