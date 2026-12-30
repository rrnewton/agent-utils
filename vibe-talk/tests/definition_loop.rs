//! The definition-request loop, recorded at the provider boundary in
//! both directions. `#3455 definition-requests-weekly-thread`.
//!
//! The shared fixtures in `rs/agentctl/tests/fixtures/` pin rendering
//! from both sides, and that wasn't enough. Nobody fed what Daily
//! actually constructs through the bridge's admission, so a tab inside
//! a term, a budget the bridge would refuse, and the whole Slack shape
//! all hid in the gap between two suites that were each green. This
//! file closes the producer side of it by running real Daily passes
//! and holding what the fake providers received against
//! `producer-transcript.json`. The bridge side reads that transcript
//! and admits the posts, which is why the two crates still need no
//! dependency between them: a change here that the bridge wouldn't
//! take turns this test red first, and regenerating the transcript
//! turns the bridge's red instead of letting either drift quietly.
//!
//! Two cases, because one channel can't show both shapes.
//! `slack-default` leaves both daily caps at their defaults and puts
//! the real Slack client in front of the loopback fake, so the client
//! converts the sources, forms the permalinks, escapes the outgoing
//! text, and splits at the cap a bridge deployment really gets.
//! `discord-tight-cap` narrows the post cap and the envelope budget
//! and stages an outage, so the transcript holds several runs where
//! the backlog and the day's work together would have met the
//! bridge's daily cap as a refusal.
//!
//! What the fakes don't do matters here. The Slack fake stores the
//! text it was sent verbatim: it neither auto-links a bare domain nor
//! strips a fence label, the way Slack itself does. The escaped fence
//! leaves nothing to link in the first place, and this test asserts
//! that on the wire, while label stripping belongs to the bridge and
//! answer sides, which read a post back. The Discord provider is the
//! daily fixtures' own backend, whose thread id is its root's id,
//! exactly as a native Discord thread's channel id is its starter
//! message's. That backend forms no permalink either, so a Discord
//! source travels without one; the Slack case is where a real client
//! forms them.
//!
//! Rewrite the transcript with `VIBE_TALK_UPDATE_FIXTURES=1 cargo test
//! --test integration definition_loop::`, and read the diff before
//! believing it.
//!
//! The closing test at the bottom runs the other direction. The bridge
//! side generated `fixtures/definition_answers.json` from the admitted
//! transcript, through its real fence escaping and the Slack plugin's
//! Markdown-to-mrkdwn converter, so the fixture holds what Slack
//! stores rather than what an agent typed. That test puts those bytes
//! in the fake's thread as the bridge bot's replies, lets the live
//! poller read them back through the real Slack client, and runs the
//! next Daily pass over what the cache then holds. Regenerating one
//! fixture without the other fails there by correlation id, which is
//! the tripwire that keeps the two crates honest without a dependency
//! between them.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use vibe_talk::definition_requests::{
    bridge_message, bridge_thread, BridgeKind, DefinitionRequest,
};
use vibe_talk::http::daily::run_pass;
use vibe_talk::model::ChannelId;
use vibe_talk::providers::ChatRouter;
use vibe_talk::testing::{self, WRITE_CHANNEL};
use vibe_talk::threads::TimelineView;

use crate::daily_summaries::{
    base_ms, cached_state_at, fill_channel, held_state, loop_config, message_at, nulls, run_day,
    summary_reporting, usage, Backend, DAY, HOUR,
};
use crate::slack_fake::{add_reply_message, profiled, Fake, FakeState, SELF_USER, TOKEN};

/// The Slack channel the default case runs in, as the envelope carries it.
pub(crate) const SLACK_CHANNEL: &str = "C0000MAIN1";
/// The Slack coding agent, which wrote the sources and may answer.
pub(crate) const SLACK_AGENT: &str = "U0AGENT001";
/// The bridge's own Slack bot, distinct from vibe-talk's account. It
/// posts the agent's answers back into the thread, and extraction
/// only reads accounts the provider names as coding agents, so the
/// scenario names it beside [`SLACK_AGENT`] the way a deployment has
/// to. Without it the answer trip would learn nothing and blame the
/// fence.
pub(crate) const SLACK_BRIDGE_BOT: &str = "U0BRIDGEBOT";
/// The owner's Slack account.
pub(crate) const SLACK_OWNER: &str = "UOWNER001";
/// A person a source mentions, so the client has a mention to convert.
const SLACK_ADA: &str = "UADA00001";
/// The account vibe-talk posts as on Discord: a snowflake, since a
/// bridge plugin may refuse a sender that isn't an account id.
const DISCORD_BOT: &str = "333333333333333333";

/// The recorded transcript. Field order here is the order on disk, so
/// a regenerated file diffs where the posts changed and nowhere else.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Transcript {
    /// The schema version the bridge side checks.
    pub(crate) version: u32,
    /// The cases, in the order this file runs them.
    pub(crate) cases: Vec<TranscriptCase>,
}

/// One deployment's runs.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct TranscriptCase {
    /// The case's name.
    pub(crate) name: String,
    /// `slack` or `discord`.
    pub(crate) provider: String,
    /// The bridge channel id, which is the raw id the envelope carries.
    pub(crate) channel_id: String,
    /// The bridge sender: the Slack bot user id, or the Discord bot's.
    pub(crate) sender_id: String,
    /// `daily_definition_request_envelopes` for this case. The bridge
    /// test uses it as its `daily_request_cap`, so the two caps can't
    /// be set to different numbers by hand.
    pub(crate) envelope_budget: usize,
    /// The Daily runs, oldest first.
    pub(crate) runs: Vec<TranscriptRun>,
}

/// One Daily run's posts.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct TranscriptRun {
    /// The run's UTC day, `YYYY-MM-DD`.
    pub(crate) day: String,
    /// Only the weekly root and the envelopes go in, in the order the
    /// provider received them. Nothing else Daily does reaches a
    /// provider in these scenarios, and the capture fails rather than
    /// skipping a post it can't classify, so a new kind of post can't
    /// slip past the transcript.
    pub(crate) posts: Vec<TranscriptPost>,
}

/// One post, in both id namespaces.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct TranscriptPost {
    /// `root` or `envelope`.
    pub(crate) kind: String,
    /// The bridge message id, from `bridge_message`: Slack counts a
    /// message by its timestamp, and a Discord reply physically stands
    /// in its thread's channel.
    pub(crate) message_id: String,
    /// The bridge thread id, or `null` for the root.
    pub(crate) thread_id: Option<String>,
    /// The raw Slack `ts`, or the Discord snowflake.
    pub(crate) provider_message_id: String,
    /// The raw root `ts`, or the Discord thread id. `null` for the root.
    pub(crate) provider_thread_id: Option<String>,
    /// When the provider says it landed, RFC 3339 in UTC.
    pub(crate) timestamp: String,
    /// Whether it stands in a thread.
    pub(crate) is_thread_reply: bool,
    /// The exact text the provider received. This is read back out of
    /// the fake, never rendered again here, because a transcript that
    /// re-rendered the envelope would prove the renderer agrees with
    /// itself and nothing about what Daily posted.
    pub(crate) text: String,
}

/// The envelope inside `post`, parsed the way a reader has to: the
/// fence's `\u` escapes decipher under serde, so assertions can name
/// the domain and the mention the wire deliberately doesn't spell.
pub(crate) fn envelope_of(post: &TranscriptPost) -> DefinitionRequest {
    let fence = post
        .text
        .lines()
        .find(|line| line.starts_with('{'))
        .unwrap_or_else(|| panic!("no fence in {:?}", post.text));
    serde_json::from_str(fence).expect("the fence holds an envelope")
}

fn envelopes_of(case: &TranscriptCase) -> Vec<(&TranscriptPost, DefinitionRequest)> {
    case.runs
        .iter()
        .flat_map(|run| &run.posts)
        .filter(|post| post.kind == "envelope")
        .map(|post| (post, envelope_of(post)))
        .collect()
}

/// What every case has to show, wherever it posted.
fn assert_case(case: &TranscriptCase) {
    let roots = case
        .runs
        .iter()
        .flat_map(|run| &run.posts)
        .filter(|post| post.kind == "root")
        .count();
    assert_eq!(roots, 1, "{} opened {roots} weekly threads", case.name);
    for run in &case.runs {
        let envelopes = run
            .posts
            .iter()
            .filter(|post| post.kind == "envelope")
            .count();
        assert!(
            envelopes <= case.envelope_budget,
            "{} posted {envelopes} envelopes on {}, past its budget of {}",
            case.name,
            run.day,
            case.envelope_budget
        );
        let stamps: Vec<&str> = run
            .posts
            .iter()
            .map(|post| post.timestamp.as_str())
            .collect();
        let mut sorted = stamps.clone();
        sorted.sort_unstable();
        assert_eq!(stamps, sorted, "{} posts out of order", case.name);
    }
    let root = case
        .runs
        .iter()
        .flat_map(|run| &run.posts)
        .find(|post| post.kind == "root")
        .expect("a root");
    assert!(!root.is_thread_reply && root.thread_id.is_none());
    for (post, envelope) in envelopes_of(case) {
        assert!(post.is_thread_reply, "an envelope outside the thread");
        assert!(
            post.timestamp > root.timestamp,
            "an envelope before its root"
        );
        // Admission compares an envelope with the post that carries
        // it, so the producer's own copy of those rules runs here too.
        // The bridge running its copy is the other half of the loop.
        assert!(
            envelope.bridge_admits(),
            "the bridge would refuse {envelope:?}"
        );
        assert_eq!(envelope.channel_id, case.channel_id);
        assert_eq!(Some(&envelope.thread_id), post.thread_id.as_ref());
        assert_eq!(
            post.provider_thread_id.as_deref(),
            Some(root.provider_message_id.as_str()),
            "an envelope in some other thread"
        );
        for term in &envelope.terms {
            assert_eq!(term.term.trim(), term.term, "an untrimmed term travelled");
            assert!(
                !term.term.chars().any(char::is_control),
                "a control character travelled in {:?}",
                term.term
            );
            assert!(
                term.sources
                    .iter()
                    .all(|source| source.channel_id == case.channel_id),
                "an excerpt crossed channels"
            );
        }
    }
}

/// A Slack `ts` for `ms`, canonical to the microsecond.
pub(crate) fn slack_ts(ms: i64) -> String {
    format!("{}.{:06}", ms / 1_000, (ms % 1_000) * 1_000)
}

fn slack_ts_ms(ts: &str) -> i64 {
    let (secs, micros) = ts.split_once('.').expect("a canonical ts");
    secs.parse::<i64>().expect("seconds") * 1_000
        + micros.parse::<i64>().expect("microseconds") / 1_000
}

/// One message from the Slack coding agent, in the shape Slack sends
/// for an app bot. It wrote the sources; its answers come back
/// through the bridge instead.
pub(crate) fn slack_agent_message(ts: &str, text: &str) -> Value {
    json!({"type": "message", "ts": ts, "user": SLACK_AGENT,
        "bot_id": "B0AGENT001", "bot_profile": {"id": "B0AGENT001", "name": "Coder"},
        "text": text})
}

/// One message from the bridge's Slack bot, which is the account an
/// answer actually arrives as. The answer-closing test is its caller.
pub(crate) fn slack_bridge_message(ts: &str, text: &str) -> Value {
    json!({"type": "message", "ts": ts, "user": SLACK_BRIDGE_BOT,
        "bot_id": "B0BRIDGE01", "bot_profile": {"id": "B0BRIDGE01", "name": "herdr-chat-bridge"},
        "text": text})
}

/// The Slack default case, still standing after its run.
///
/// The transcript test only wants the case, but the answer trip has to
/// rerun the scenario and then answer in the thread Daily opened, so
/// the handles travel together rather than being rebuilt by whoever
/// needs them next.
#[allow(dead_code)]
pub(crate) struct SlackScenario {
    /// The deployment, with its cache, store, and real Slack client.
    pub(crate) state: vibe_talk::state::AppState,
    /// The loopback Slack fake, holding the thread to answer in.
    pub(crate) fake: Fake,
    /// The deployment's directory, Daily's state file included.
    pub(crate) dir: testing::TempDir,
    /// The scripted model.
    pub(crate) summarizer: Arc<vibe_talk::summarize::fake::FakeSummarizer>,
    /// The cache's clock.
    pub(crate) clock: Arc<testing::ManualClock>,
    /// What the fake received.
    pub(crate) case: TranscriptCase,
    /// The weekly root's `ts`.
    pub(crate) root_ts: String,
    /// The instant the run was given, which ends its period.
    pub(crate) run_until_ms: i64,
}

/// The Slack day: three terms cheap evidence can't ground, in a
/// channel that also carries the owner's word and a landing.
///
/// The markers are the point of the sources, and each one sits in a
/// message that mentions its term, inside the excerpt cap. A bare
/// domain, a mention and a permalink in Slack's own angle form, a tab
/// from a pasted status line, and a bare date are the shapes Slack
/// rewrites inside a code block and the fence escaping exists to
/// survive. `moonbase` can be defined later, `gate lease` answered in
/// prose, and `zephyr` is a lane name, so the answer trip gets a
/// defined, a prose, and a not-a-term verdict out of one morning.
fn slack_history(monday: i64) -> Vec<Value> {
    let moonbase_first = slack_ts(monday + 9 * HOUR + 35 * 60_000);
    let permalink = format!(
        "https://acme.slack.com/archives/{SLACK_CHANNEL}/p{}",
        moonbase_first.replace('.', "")
    );
    vec![
        slack_agent_message(
            &slack_ts(monday + 8 * HOUR + 5 * 60_000),
            "The gate lease expired before validation finished, so the lane went back behind \
             three others and the afternoon's landing slipped. The status line it pasted read \
             queued\tgate lease\texpired, which tells us the order and nothing about the rule. \
             On 2026-09-18 the same lane waited twice for a gate lease it had already held \
             once, and nobody in the thread said what ends one.",
        ),
        profiled(
            &slack_ts(monday + 8 * HOUR + 40 * 60_000),
            SLACK_OWNER,
            "Reader",
            "Bookmarks were the point of this week; please don't mix the disk story into that.",
        ),
        slack_agent_message(
            &slack_ts(monday + 9 * HOUR + 10 * 60_000),
            &format!(
                "<@{SLACK_ADA}> asked whether a gate lease survives a restart of the machine \
                 that granted it. The run under discussion kept its place, but the log only \
                 shows the gate lease being read back, never granted. Until somebody says \
                 which process owns a gate lease, every restart is a guess about which lanes \
                 are still allowed to validate at once."
            ),
        ),
        slack_agent_message(
            &moonbase_first,
            "Moonbase still owns the nightly cache sweep, and the sweep ran before the first \
             validation of the day again. The runbook at www.example.com doesn't name \
             moonbase at all, which is why the summary keeps tripping over it. Whoever moved \
             the sweep into moonbase left the schedule in a unit file and the reasoning \
             nowhere a reader can find it.",
        ),
        slack_agent_message(
            &slack_ts(monday + 10 * HOUR + 5 * 60_000),
            &format!(
                "The cache that moonbase filed overnight held every thread the morning read \
                 asked for, so nothing went back to the provider. The earlier report is \
                 <{permalink}> and it uses moonbase the same way, as the thing that decides \
                 when a sweep may start. Neither message says whether moonbase is a service, \
                 a schedule, or the machine both run on."
            ),
        ),
        slack_agent_message(
            &slack_ts(monday + 10 * HOUR + 40 * 60_000),
            "Zephyr went green on the second try after the disk filled, and zephyr is the lane \
             that had been waiting since Friday. The name turns up in three reports this week \
             and means the same branch in each of them. Nothing here suggests zephyr outlives \
             the landing it was created for, but the summary couldn't tell a lane name from a \
             term of art.",
        ),
        slack_agent_message(
            &slack_ts(monday + 11 * HOUR + 5 * 60_000),
            "When zephyr lands, the two lanes stacked behind it need a fresh validation each, \
             because both touched the cache writer. The coordinator moved zephyr ahead of them \
             for that reason alone. Readers keep asking what zephyr is, and the thread answers \
             with a branch and a deadline rather than a definition anyone could reuse next \
             month.",
        ),
        slack_agent_message(
            &slack_ts(monday + 11 * HOUR + 30 * 60_000),
            "Discuss bookmarks landed and deployed. A reader can now save a place in a long \
             summary and return to it after a reload, which closes the last route that lost \
             their position.",
        ),
    ]
}

/// Run `slack-default`: a Slack-only deployment assembled the way
/// `slack_deployment` assembles one and `main` does, with the cache,
/// store, and scripted model Daily needs beside it.
///
/// Neither daily cap is written, because the defaults are the case.
/// Three terms a day and sixteen envelopes are what a deployment that
/// only named its channel gets, and the envelope budget in the
/// transcript comes back out of the parsed configuration rather than
/// off this line. The API base isn't Slack's own, so the client cuts
/// posts at the 4,000 bytes a bridge in front of Slack accepts; that
/// cap, not a fixture's, decides whether the batch splits. Live
/// polling is on, because the closing test drives the poller's tick
/// and `main` only spawns that loop for a provider that asked for it.
pub(crate) async fn slack_default_scenario() -> SlackScenario {
    let base = base_ms();
    let monday = base + DAY;
    let until = monday + 12 * HOUR;
    let mut fixture = FakeState::default();
    fixture
        .history
        .insert(SLACK_CHANNEL.to_owned(), slack_history(monday));
    fixture.users.insert(
        SLACK_ADA.to_owned(),
        json!({"id": SLACK_ADA, "name": "ada", "is_bot": false,
            "profile": {"display_name": "Ada", "real_name": "Ada Real"}}),
    );
    // Daily's own clock is the instant the run is given, and the
    // provider's stands seven minutes later. A summary and three
    // lookups take that long in production, and posts that landed
    // before the run started would give the bridge a rescan window
    // no real deployment produces.
    fixture.next_post_micros = Some((until + 7 * 60_000) * 1_000);
    let fake = Fake::start(fixture, 20).await;
    let dir = testing::TempDir::new("definition-loop-slack");
    // A person has already reviewed `gate`, so an answer that names
    // it as a dependency can close over a real entry and a later
    // warm-up can carry the closure whole. The term itself still
    // dangles: knowing the head isn't knowing the lease.
    let glossary = dir.path().join("team.md");
    std::fs::write(&glossary, "# team\n\n- **gate**: the validation run.\n").expect("glossary");
    let text = format!(
        "[auth]\nread_token = \"{}\"\nwrite_token = \"{}\"\n\n\
         [[providers]]\nkey = \"slack\"\nkind = \"slack\"\napi_base = \"{}\"\n\
         token = \"{TOKEN}\"\nowner_user_id = \"{SLACK_OWNER}\"\n\
         registered_channels_writable = true\nlive_poll_seconds = 30\n\
         workspace_url = \"https://acme.slack.com\"\n\
         coding_agent_user_ids = [\"{SLACK_AGENT}\", \"{SLACK_BRIDGE_BOT}\"]\n\n\
         [[channels]]\nid = \"{SLACK_CHANNEL}\"\nlabel = \"team\"\nwritable = true\n\n\
         [storage]\npath = \"{}\"\n\n\
         [summaries]\ndaily_channels = [\"team\"]\ndaily_max_messages = 50\n\
         daily_ask_coding_agent = true\n\
         daily_definition_request_channels = [\"team\"]\n\
         catchup_warmup_files = [\"{}\"]\n",
        testing::READ_TOKEN,
        testing::WRITE_TOKEN,
        fake.base,
        dir.path().join("store.db").display(),
        glossary.display()
    );
    let (mut state, _discord, _store, summarizer) = testing::state_with_summarizer(&text);
    assert_eq!(
        state.config.summaries.daily_glossary_terms, 3,
        "the default term cap"
    );
    let envelope_budget = state.config.summaries.daily_definition_request_envelopes;
    assert_eq!(envelope_budget, 16, "the default envelope budget");
    let router = ChatRouter::from_config(&state.config).expect("providers build");
    state.replace_providers(Arc::new(router));
    // Retrieval stops searching once its time budget goes, and an
    // exact transcript can't depend on how hot the machine was. The
    // searches themselves are the real ones; only the clock that cuts
    // them short is out of the way.
    state.glossary_time_budget_ms = 600_000;
    let clock = testing::ManualClock::at(base + 40 * DAY);
    let mut state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    fill_channel(&state, SLACK_CHANNEL, TimelineView::Flat, None).await;

    // The model writes the terms the way models do: a tab where the
    // space belongs, and a trailing space inside the backticks. Either
    // one used to poison the whole envelope at the bridge, every term
    // in it included. Cheap evidence then defines nothing, however
    // many terms and dependencies the resolver asks about.
    let mut answers = vec![summary_reporting(&["gate\tlease", "`moonbase `", "zephyr"])];
    answers.extend(nulls(12));
    summarizer.answer_prompts_with(answers);
    let report = run_pass(&state, until).await.expect("daily pass");
    assert_eq!(report.failed, 0, "{report:?}");
    // The reviewed head really reached the warm-up, so an answer
    // naming it as a dependency has something to close over.
    let filed = vibe_talk::http::daily::load_state(&dir.path().join("daily-summaries/state.json"))
        .expect("state");
    let warmup = filed.channels[SLACK_CHANNEL]
        .calibration
        .warmup
        .as_ref()
        .expect("warm-up");
    assert!(
        warmup.kept.iter().any(|term| term.term == "gate"),
        "the reviewed gate didn't reach the warm-up: {warmup:?}"
    );

    let posts = slack_posts(&fake);
    // What the fake stored is what the client sent, byte for byte.
    let sent: Vec<String> = fake
        .requests("chat.postMessage")
        .iter()
        .map(|params| params.get("text").cloned().unwrap_or_default())
        .collect();
    assert_eq!(
        sent,
        posts
            .iter()
            .map(|post| post.text.clone())
            .collect::<Vec<_>>(),
        "the transcript holds the text chat.postMessage carried"
    );
    let root_ts = posts
        .iter()
        .find(|post| post.kind == "root")
        .expect("a weekly root")
        .provider_message_id
        .clone();
    let case = TranscriptCase {
        name: "slack-default".to_owned(),
        provider: "slack".to_owned(),
        channel_id: SLACK_CHANNEL.to_owned(),
        sender_id: SELF_USER.to_owned(),
        envelope_budget,
        runs: vec![TranscriptRun {
            day: vibe_talk::clock::iso_from_ms(until)[..10].to_owned(),
            posts,
        }],
    };
    assert_case(&case);
    assert_slack_material(&case);
    SlackScenario {
        state,
        fake,
        dir,
        summarizer,
        clock,
        case,
        root_ts,
        run_until_ms: until,
    }
}

/// Every post vibe-talk made, out of the fake's own history and
/// replies. Sources stand in the same history, so the sender is what
/// separates a post from a message Daily only read.
fn slack_posts(fake: &Fake) -> Vec<TranscriptPost> {
    let (roots, replies) = fake.with(|held| {
        let roots: Vec<Value> = held
            .history
            .get(SLACK_CHANNEL)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|message| message["user"] == json!(SELF_USER))
            .collect();
        let replies: Vec<Value> = held
            .replies
            .iter()
            .filter(|((channel, _), _)| channel == SLACK_CHANNEL)
            .flat_map(|(_, list)| list.iter().cloned())
            .filter(|message| message["user"] == json!(SELF_USER))
            .collect();
        (roots, replies)
    });
    let mut posts = Vec::new();
    for (message, reply) in roots
        .iter()
        .map(|m| (m, false))
        .chain(replies.iter().map(|m| (m, true)))
    {
        let ts = message["ts"].as_str().expect("a ts").to_owned();
        let text = message["text"].as_str().expect("text").to_owned();
        let thread_ts = message["thread_ts"].as_str().map(str::to_owned);
        let kind = if text.contains(vibe_talk::definition_requests::REQUEST_SCHEMA) {
            assert!(reply, "an envelope outside its thread: {text}");
            "envelope"
        } else {
            assert!(!reply, "a thread post that isn't an envelope: {text}");
            "root"
        };
        // Only the channel and the encoded id reach the translator,
        // because those are all it reads. The words come from the fake.
        let mut held = message_at(slack_ts_ms(&ts), SELF_USER, "");
        held.channel_id = ChannelId(SLACK_CHANNEL.to_owned());
        held.id = vibe_talk::slack::message_id_from_ts(&ts).expect("a Slack message id");
        posts.push(TranscriptPost {
            kind: kind.to_owned(),
            message_id: bridge_message(BridgeKind::Slack, &held).expect("a bridge message id"),
            thread_id: thread_ts
                .as_deref()
                .map(|root| bridge_thread(SLACK_CHANNEL, root)),
            provider_message_id: ts.clone(),
            provider_thread_id: thread_ts,
            timestamp: vibe_talk::clock::iso_from_ms(slack_ts_ms(&ts)),
            is_thread_reply: reply,
            text,
        });
    }
    posts.sort_by(|a, b| a.provider_message_id.cmp(&b.provider_message_id));
    posts
}

/// The Slack case isn't vacuous: the terms came back cleaned, and the
/// excerpts still hold every shape they were staged for.
fn assert_slack_material(case: &TranscriptCase) {
    let envelopes = envelopes_of(case);
    let terms: Vec<&str> = envelopes
        .iter()
        .flat_map(|(_, envelope)| envelope.terms.iter())
        .map(|term| term.term.as_str())
        .collect();
    assert_eq!(
        terms,
        ["gate lease", "moonbase", "zephyr"],
        "the default cap's three, cleaned"
    );
    let excerpts: Vec<&str> = envelopes
        .iter()
        .flat_map(|(_, envelope)| envelope.terms.iter())
        .flat_map(|term| term.sources.iter())
        .map(|source| source.excerpt.as_str())
        .collect();
    assert_eq!(excerpts.len(), 6, "two sources a term: {excerpts:?}");
    let mention = format!("<@{SLACK_ADA}>");
    for marker in [
        "www.example.com",
        mention.as_str(),
        "https://acme.slack.com/archives/C0000MAIN1/p",
        "queued\tgate lease\texpired",
        " 2026-09-18 ",
    ] {
        assert!(
            excerpts.iter().any(|excerpt| excerpt.contains(marker)),
            "no excerpt kept {marker:?}, so a clip hollowed the case: {excerpts:?}"
        );
    }
    // The client formed a permalink for every source, and the fence
    // spells none of the linkable shapes out. That's the whole reason
    // a provider that auto-links has nothing to work on.
    for (_, envelope) in &envelopes {
        for source in envelope.terms.iter().flat_map(|term| &term.sources) {
            let link = source.permalink.as_deref().expect("a Slack permalink");
            assert!(
                link.starts_with("https://acme.slack.com/archives/C0000MAIN1/p"),
                "{link}"
            );
        }
    }
    for (post, _) in &envelopes {
        for spelled in ["www.example.com", "<@", "2026-09-18", "https://"] {
            assert!(
                !post.text.contains(spelled),
                "{spelled} travelled unescaped, where Slack would rewrite it"
            );
        }
        assert!(
            post.text.len() <= 4_000,
            "{} bytes past the bridge cap",
            post.text.len()
        );
    }
}

/// One Discord run, and whether work still stood unposted after it.
///
/// The second answer is what makes the budget proof mean anything. A
/// run that posted two envelopes because two was all it had shows
/// nothing about a cap, so the filed record says whether a batch, or
/// an envelope of one, was still waiting when the run ended.
async fn discord_run(
    state: &vibe_talk::state::AppState,
    backend: &Arc<Backend>,
    summarizer: &Arc<vibe_talk::summarize::fake::FakeSummarizer>,
    dir: &testing::TempDir,
    until: i64,
    messages: Vec<vibe_talk::model::Message>,
    unknowns: &[&str],
) -> (TranscriptRun, bool) {
    let before = backend.posted.lock().expect("posted").len();
    let mut answers = vec![summary_reporting(unknowns)];
    answers.extend(nulls(12));
    run_day(state, backend, summarizer, until, messages, answers).await;
    let landed = backend.posted.lock().expect("posted")[before..].to_vec();
    let posts = landed
        .iter()
        .map(|message| {
            assert_eq!(message.author_id.as_str(), DISCORD_BOT);
            let thread = message.thread.as_ref().filter(|thread| !thread.is_root);
            let kind = if message
                .content
                .contains(vibe_talk::definition_requests::REQUEST_SCHEMA)
            {
                assert!(thread.is_some(), "an envelope outside its thread");
                "envelope"
            } else {
                assert!(thread.is_none(), "a thread post that isn't an envelope");
                "root"
            };
            TranscriptPost {
                kind: kind.to_owned(),
                message_id: bridge_message(BridgeKind::Discord, message)
                    .expect("a bridge message id"),
                thread_id: thread.map(|thread| bridge_thread(WRITE_CHANNEL, &thread.id)),
                provider_message_id: message.id.as_str().to_owned(),
                provider_thread_id: thread.map(|thread| thread.id.clone()),
                timestamp: message.timestamp.clone(),
                is_thread_reply: thread.is_some(),
                text: message.content.clone(),
            }
        })
        .collect();
    let standing = held_state(dir).pending_requests.iter().any(|request| {
        !request.terms.is_empty()
            && (request.posts.is_empty() || request.posts.iter().any(|post| !post.posted))
    });
    (
        TranscriptRun {
            day: vibe_talk::clock::iso_from_ms(until)[..10].to_owned(),
            posts,
        },
        standing,
    )
}

/// Run `discord-tight-cap`: an outage, a backlog, and new work on top
/// of it, under a budget of two envelopes a UTC day.
///
/// This mirrors `the_envelope_budget_spans_backlog_and_today_oldest_first`
/// and keeps going, because the bridge needs the posts rather than the
/// receipt. The tight post cap puts one term in an envelope, so Monday
/// files two and posts neither, Tuesday spends both slots on the
/// backlog while its own term stands, Wednesday posts that term and
/// one of its own two, and Thursday finishes. Every run after the
/// outage either fills the budget with work still waiting or ends the
/// queue, which is the shape a daily admission cap has to admit whole.
///
/// The cap is 1,700 rather than the budget test's 1,300. That test
/// only needed two posts, and at 1,300 the split sheds every source
/// to make a term fit, which would hand the bridge envelopes with no
/// evidence in them at all.
async fn discord_tight_cap_case() -> TranscriptCase {
    let base = base_ms();
    let monday = base + DAY;
    let backend = Arc::new(Backend::default());
    *backend.post_chars.lock().expect("cap") = Some(1_700);
    *backend.fail_thread_posts_after.lock().expect("failures") = Some(0);
    *backend.posting_account.lock().expect("account") = Some(DISCORD_BOT.to_owned());
    let config = format!(
        "{}daily_definition_request_envelopes = 2\n",
        loop_config(10)
    );
    let (mut state, summarizer, dir) =
        cached_state_at(backend.clone(), &config, base + 40 * DAY).await;
    state.glossary_time_budget_ms = 600_000;
    let envelope_budget = state.config.summaries.daily_definition_request_envelopes;
    assert_eq!(envelope_budget, 2);

    let mut runs = Vec::new();
    let mut standing = Vec::new();
    let mut record = |run: TranscriptRun, left: bool| {
        runs.push(run);
        standing.push(left);
    };
    let (run, left) = discord_run(
        &state,
        &backend,
        &summarizer,
        &dir,
        monday,
        vec![
            usage(base + HOUR, "moonbase"),
            usage(base + 2 * HOUR, "zephyr"),
        ],
        &["moonbase", "zephyr"],
    )
    .await;
    record(run, left);

    *backend.fail_thread_posts_after.lock().expect("failures") = None;
    for (until, messages, unknowns) in [
        (
            monday + DAY,
            vec![usage(monday + HOUR, "harbor")],
            vec!["harbor"],
        ),
        (
            monday + 2 * DAY,
            vec![
                usage(monday + DAY + HOUR, "splice"),
                usage(monday + DAY + 2 * HOUR, "quiesce"),
            ],
            vec!["splice", "quiesce"],
        ),
        (
            monday + 3 * DAY,
            vec![message_at(
                monday + 2 * DAY + HOUR,
                "agent",
                "Search improved again, and the gate passed on the first try.",
            )],
            Vec::new(),
        ),
    ] {
        let (run, left) = discord_run(
            &state,
            &backend,
            &summarizer,
            &dir,
            until,
            messages,
            &unknowns,
        )
        .await;
        record(run, left);
    }

    let case = TranscriptCase {
        name: "discord-tight-cap".to_owned(),
        provider: "discord".to_owned(),
        channel_id: WRITE_CHANNEL.to_owned(),
        sender_id: DISCORD_BOT.to_owned(),
        envelope_budget,
        runs,
    };
    assert_case(&case);
    let counts: Vec<usize> = case
        .runs
        .iter()
        .map(|run| {
            run.posts
                .iter()
                .filter(|post| post.kind == "envelope")
                .count()
        })
        .collect();
    assert!(
        counts
            .iter()
            .zip(&standing)
            .any(|(count, left)| *count == envelope_budget && *left),
        "no run filled the budget with work still waiting, so the cap proved nothing: \
         {counts:?} with {standing:?} standing"
    );
    assert_eq!(
        standing.last(),
        Some(&false),
        "the transcript ends with work nobody posted: {counts:?}"
    );
    // A native Discord reply physically stands in its thread's
    // channel, so the bridge id names the thread rather than the
    // channel that owns it. That translation is half of this case.
    for (post, envelope) in envelopes_of(&case) {
        let thread = post.provider_thread_id.as_deref().expect("a thread");
        assert_eq!(
            post.message_id,
            format!("{thread}/messages/{}", post.provider_message_id)
        );
        assert_ne!(thread, WRITE_CHANNEL);
        assert!(
            post.text.chars().count() <= 1_700,
            "{} characters past the provider cap",
            post.text.chars().count()
        );
        assert_eq!(
            envelope.terms.len(),
            1,
            "the tight cap splits a term to an envelope"
        );
        assert!(
            !envelope.terms[0].sources.is_empty(),
            "the split shed every source, so the bridge would read an ask with no evidence"
        );
    }
    let envelopes = envelopes_of(&case);
    let terms: Vec<&str> = envelopes
        .iter()
        .flat_map(|(_, envelope)| envelope.terms.iter())
        .map(|term| term.term.as_str())
        .collect();
    assert_eq!(
        terms,
        ["moonbase", "zephyr", "harbor", "splice", "quiesce"],
        "oldest first"
    );
    case
}

/// The transcript the bridge side reads.
fn transcript_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../rs/agentctl/tests/fixtures/definition-request/producer-transcript.json")
}

#[tokio::test]
async fn the_transcript_holds_what_real_daily_passes_posted() {
    let slack = slack_default_scenario().await;
    let transcript = Transcript {
        version: 1,
        cases: vec![slack.case.clone(), discord_tight_cap_case().await],
    };
    let text = format!(
        "{}\n",
        serde_json::to_string_pretty(&transcript).expect("the transcript serializes")
    );
    let path = transcript_path();
    if std::env::var("VIBE_TALK_UPDATE_FIXTURES").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().expect("a directory")).expect("mkdir");
        std::fs::write(&path, &text).expect("write the transcript");
        return;
    }
    let held = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        held == text,
        "{} isn't what Daily posts any more. Read what changed, then rewrite it with \
         VIBE_TALK_UPDATE_FIXTURES=1 cargo test --test integration definition_loop:: \
         and let the bridge side judge the new posts.\n--- recorded ---\n{held}\n--- posted ---\n{text}",
        path.display()
    );
}

/// The answers the bridge side recorded for `slack-default`, in the
/// shape its generator writes.
#[derive(Debug, Deserialize)]
struct RecordedAnswers {
    version: u32,
    channel_id: String,
    thread_id: String,
    provider_thread_id: String,
    author_id: String,
    answers: Vec<RecordedAnswer>,
}

/// One recorded answer. `slack_text` is what Slack stores and the only
/// form this test posts; `body` stands beside it so the fixture can't
/// quietly become the agent's own Markdown again.
#[derive(Debug, Deserialize)]
struct RecordedAnswer {
    term: String,
    correlation_id: String,
    kind: String,
    body: String,
    slack_text: String,
}

/// Read the recorded answers and hold them against the envelopes this
/// run of the scenario actually posted.
///
/// The correlation check is the point. A transcript regenerated
/// without regenerating the answers would otherwise surface much
/// later as a term nobody answered, which reads like an extraction
/// bug; here it fails by name, with the fix in the message.
fn recorded_answers(scenario: &SlackScenario) -> RecordedAnswers {
    let recorded: RecordedAnswers =
        serde_json::from_str(include_str!("fixtures/definition_answers.json"))
            .expect("the recorded answers parse");
    assert_eq!(recorded.version, 1);
    assert_eq!(recorded.channel_id, SLACK_CHANNEL);
    assert_eq!(recorded.author_id, SLACK_BRIDGE_BOT);
    assert_eq!(
        recorded.provider_thread_id, scenario.root_ts,
        "the recorded answers stand in another weekly thread; regenerate \
         definition_answers.json from the bridge side"
    );
    assert_eq!(
        recorded.thread_id,
        bridge_thread(SLACK_CHANNEL, &scenario.root_ts)
    );
    let asked: Vec<(String, String)> = envelopes_of(&scenario.case)
        .iter()
        .flat_map(|(_, envelope)| envelope.terms.iter())
        .map(|term| (term.term.clone(), term.correlation_id.clone()))
        .collect();
    let answered: Vec<(&str, &str)> = recorded
        .answers
        .iter()
        .map(|answer| (answer.term.as_str(), answer.kind.as_str()))
        .collect();
    assert_eq!(
        answered,
        [
            ("gate lease", "prose_only"),
            ("moonbase", "defined"),
            ("zephyr", "not_a_term")
        ],
        "one of each answer shape, in fixture order"
    );
    for answer in &recorded.answers {
        let (_, correlation) = asked
            .iter()
            .find(|(term, _)| term == &answer.term)
            .unwrap_or_else(|| {
                panic!(
                    "the recorded answers answer {:?}, which this scenario never \
                     asked about ({asked:?}); regenerate definition_answers.json \
                     from the bridge side",
                    answer.term
                )
            });
        assert_eq!(
            &answer.correlation_id, correlation,
            "the recorded answer for {:?} carries a stale correlation id, so \
             the transcript moved without the answers; regenerate \
             definition_answers.json from the bridge side",
            answer.term
        );
        // What Slack stores isn't what the agent typed: the fence label
        // is gone and the prose link stands in angle form. A fixture
        // that lost that conversion would let this test pass on
        // Markdown no Slack read ever returns.
        assert_ne!(answer.body, answer.slack_text, "{:?}", answer.term);
        if answer.kind == "prose_only" {
            assert!(
                answer
                    .slack_text
                    .contains("<https://example.test/gate-lease|https://example.test/gate-lease>"),
                "{}",
                answer.slack_text
            );
        } else {
            assert!(
                !answer
                    .slack_text
                    .contains("```vibe-talk-definition-response"),
                "Slack stripped no fence label: {}",
                answer.slack_text
            );
        }
    }
    recorded
}

/// One tick of the live poller, exactly as `main`'s loop runs it: the
/// deployment's own Slack client, its configured fetch limit, the
/// live-poll read reason, and classification through the state before
/// anything reaches the hub. Only the loop's sleeping is missing.
async fn poll_slack(
    state: &vibe_talk::state::AppState,
    cursor: &mut Option<u64>,
) -> vibe_talk::live::Tick {
    let channel = ChannelId(SLACK_CHANNEL.to_owned());
    let client = state
        .providers
        .client_for(&channel)
        .expect("the Slack client")
        .clone();
    let tick = vibe_talk::read_reason::ReadReason::LivePoll
        .scope(vibe_talk::live::poll_once_for_state(
            state,
            client.as_ref(),
            &channel,
            state.config.chat.default_fetch_limit,
            cursor,
        ))
        .await
        .expect("the live poller ticks");
    let cache = state.message_cache.cache().expect("installed");
    assert!(cache.quiesce_blocking(std::time::Duration::from_secs(20)));
    tick
}

/// The closing trip: the bridge bot answers in the thread Daily
/// opened, in the exact form Slack stores, and the next Daily pass
/// learns a fence for free, a prose definition through one model call,
/// and a not-a-term verdict it doesn't ask about again.
///
/// Ingestion is the honest part, so it gets its own paragraph.
/// Extraction reads the cache only (`held_thread_read`), and the older
/// daily tests filed thread replies with `fill_view`, as a reader
/// opening the thread files them. A hidden system thread won't get a
/// reader, so that fill stood in for the one step nobody had shown.
/// This test uses the live poller instead, because it's the closest
/// thing production has to how such a thread actually fills: a seed
/// tick, then a tick whose newest history page carries the weekly
/// root with its `latest_reply` moved, so the real Slack client reads
/// `conversations.replies` apart, converts Slack's stored mrkdwn back
/// inside its own message builder, and the hub classes the batch
/// before the cache is offered it. No timeline read opens the thread,
/// and nothing here converts text by hand. The seed lands later than
/// a running server's would — just after Daily posted, rather than at
/// startup — but a reply newer than the seed is news either way, and
/// the test drives the ticks directly rather than waiting on the
/// loop's timer.
///
/// What that doesn't prove matters as much. The poller only reads a
/// thread whose root stands on the newest history page, reads at most
/// four moved threads a tick, and doesn't run at all where
/// `live_poll_seconds` is off; the relist isn't a substitute either,
/// since it revisits threads a reply was pushed in and the stream
/// doesn't carry another bot's posts. Whether live ingestion reliably
/// fills hidden system threads in a busy deployment — a root pushed
/// off the newest page before the agent answers, say — stays a
/// separate open question from the verdict here. This test shows one
/// ordinary poller sequence reading the thread, and then the part
/// that was never in doubt once it does: the client's conversion and
/// Daily's own extraction agreeing about what Slack stored.
#[tokio::test]
async fn the_recorded_answers_close_the_loop_on_the_next_daily_pass() {
    let scenario = slack_default_scenario().await;
    let recorded = recorded_answers(&scenario);
    let state = &scenario.state;
    let fake = &scenario.fake;
    let until = scenario.run_until_ms;
    assert!(
        state.config.providers[0].live_poll_seconds > 0,
        "the tick below is one main would spawn"
    );

    // The poller was running before anyone answered. Its first tick
    // seeds and publishes nothing, exactly as it does at startup.
    let mut cursor = None;
    let seed = poll_slack(state, &mut cursor).await;
    assert_eq!(seed.published, 0, "{seed:?}");
    assert!(cursor.is_some());

    // The bridge bot answers through the afternoon, in fixture order
    // and after the envelopes. `add_reply_message` moves the root's
    // reply count and latest reply the way Slack's own bookkeeping
    // does, which is the signal the poller reads; the text itself is
    // the fixture's, untouched.
    let last_envelope_ms = scenario
        .case
        .runs
        .iter()
        .flat_map(|run| &run.posts)
        .map(|post| slack_ts_ms(&post.provider_message_id))
        .max()
        .expect("posts");
    let answer_times: Vec<i64> = (1..=3).map(|hours| until + hours * HOUR).collect();
    assert!(answer_times[0] > last_envelope_ms);
    let replies_before = fake.calls("conversations.replies");
    fake.with(|held| {
        for (answer, at) in recorded.answers.iter().zip(&answer_times) {
            add_reply_message(
                held,
                SLACK_CHANNEL,
                &scenario.root_ts,
                slack_bridge_message(&slack_ts(*at), &answer.slack_text),
            );
        }
    });
    let tick = poll_slack(state, &mut cursor).await;
    assert!(
        fake.calls("conversations.replies") > replies_before,
        "the poller never read the thread apart: {tick:?}"
    );

    // The cache now holds the client's conversion, which is neither a
    // hand-made copy nor the agent's Markdown. This control is what
    // lets the learning below mean anything: an extraction that quietly read
    // pre-converted text would prove nothing about the round trip.
    let channel = ChannelId(SLACK_CHANNEL.to_owned());
    for (answer, at) in recorded.answers.iter().zip(&answer_times) {
        let id = vibe_talk::slack::message_id_from_ts(&slack_ts(*at)).expect("a message id");
        let held = state
            .message_cache
            .held_message(&channel, &id)
            .await
            .unwrap_or_else(|| {
                panic!(
                    "the poller didn't file the {:?} answer: {tick:?}",
                    answer.term
                )
            });
        assert_eq!(held.author_id.as_str(), SLACK_BRIDGE_BOT);
        if answer.kind == "prose_only" {
            // An angle link whose label repeats its address comes back
            // as the bare address, which is the form prose extraction's
            // link check has to find standing in the reply.
            assert!(
                held.content
                    .ends_with("spells it out: https://example.test/gate-lease"),
                "the client didn't convert the prose link back: {}",
                held.content
            );
            assert!(!held.content.contains("<https://"), "{}", held.content);
        } else {
            // The escaped fence survived both conversions whole, label
            // still stripped. Serde deciphering the `\u` escapes is
            // extraction's job below, not the client's.
            assert!(
                held.content.contains(&answer.correlation_id),
                "{}",
                held.content
            );
            assert!(held.content.contains("\\u0032"), "{}", held.content);
            assert!(
                !held.content.contains("```vibe-talk-definition-response"),
                "{}",
                held.content
            );
        }
    }

    // The next morning gives the summary something to say. The window
    // uses moonbase without naming the gate anywhere, so the gate can
    // only reach the warm-up through the answer's dependency, and it
    // uses zephyr again, so the verdict has a chance to be ignored.
    // The poller files these too; nothing reads a timeline.
    let next = until + DAY;
    fake.with(|held| {
        let history = held.history.get_mut(SLACK_CHANNEL).expect("the channel");
        history.push(slack_agent_message(
            &slack_ts(until + 20 * HOUR),
            "Moonbase ran cleanly this morning, and search finds bookmarked passages by \
             their words after a reload.",
        ));
        history.push(slack_agent_message(
            &slack_ts(until + 21 * HOUR),
            "Zephyr went green again after the disk filled, and the lanes stacked behind \
             it need a fresh validation each.",
        ));
        // The provider's clock moves with the day, as it did for the
        // first run, so a post this run shouldn't make would still land
        // at a sane time and the count below would catch it.
        held.next_post_micros = Some((next + 7 * 60_000) * 1_000);
    });
    poll_slack(state, &mut cursor).await;
    let posts_before = fake.calls("chat.postMessage");

    // Three model calls, in the order a run makes them. Pending
    // extraction goes first, so a definition already given can warm up
    // the summary: the fences settle moonbase and zephyr for free, and
    // the one prose candidate for gate lease spends the only extraction
    // call. The summary follows, reporting zephyr unknown again, and
    // learning's cheap lookup for zephyr is third. The fake answers
    // "catchup #n" rather than failing when its script runs out, so the
    // script alone can't catch an extra call; the exact prompt list
    // below is the accounting, and a missing call shifts every answer
    // onto the wrong prompt besides.
    scenario.summarizer.answer_prompts_with(vec![
        "{\"verdict\":\"defined\",\"definition\":\"the exclusive hold a validation run \
         keeps on the shared gate slots until it finishes or expires\",\
         \"source_url\":\"https://example.test/gate-lease\",\"dependencies\":[]}"
            .to_owned(),
        summary_reporting(&["zephyr"]),
        "{\"term\": null}".to_owned(),
    ]);
    let calls_before = scenario.summarizer.prompt_calls().len();
    let report = run_pass(state, next).await.expect("the next daily pass");
    assert_eq!(
        (report.due, report.summarised, report.failed),
        (1, 1, 0),
        "{report:?}"
    );
    let calls: Vec<(String, String)> = scenario.summarizer.prompt_calls()[calls_before..].to_vec();
    assert_eq!(
        calls.len(),
        3,
        "prose extraction, the summary, and zephyr's lookup, nothing more: {:?}",
        calls.iter().map(|(system, _)| system).collect::<Vec<_>>()
    );
    assert_eq!(calls[0].0, "You extract glossary definitions.");
    assert!(
        calls[0].1.contains("what \"gate lease\" means")
            && calls[0]
                .1
                .contains("spells it out: https://example.test/gate-lease")
            && !calls[0].1.contains("<https://"),
        "the prose model saw the client's converted reply: {}",
        calls[0].1
    );
    assert!(
        !calls[0].1.contains("moonbase") && !calls[0].1.contains("zephyr"),
        "the fences didn't need the model: {}",
        calls[0].1
    );
    assert!(
        calls[1]
            .0
            .starts_with("You write one channel's daily summary"),
        "{}",
        calls[1].0
    );
    assert!(
        !calls[1].1.contains("[codex coordinator]")
            && recorded
                .answers
                .iter()
                .all(|answer| !calls[1].1.contains(&answer.correlation_id)),
        "the hidden thread leaked into the summary: {}",
        calls[1].1
    );
    assert!(
        calls[2].0.starts_with("You maintain a project glossary") && calls[2].1.contains("zephyr"),
        "{} / {}",
        calls[2].0,
        calls[2].1
    );

    // Every answer settled its term, and the receipt charges the whole
    // extraction the one prose call it made. The fences were free.
    let filed =
        vibe_talk::http::daily::load_state(&scenario.dir.path().join("daily-summaries/state.json"))
            .expect("state")
            .channels[SLACK_CHANNEL]
            .clone();
    assert!(
        filed.pending_requests.is_empty() && filed.pending_question.is_none(),
        "nothing stands for the week: {filed:?}"
    );
    let pending = &filed.calibration.pending;
    assert_eq!(pending.extractions, 3, "{pending:?}");
    assert_eq!(pending.spend.model_calls, 1, "{pending:?}");
    assert_eq!(pending.learned, ["gate lease", "moonbase"]);
    use vibe_talk::definition_requests::AnswerVerdict;
    let verdicts: Vec<(&str, AnswerVerdict)> = pending
        .verdicts
        .iter()
        .map(|held| (held.term.as_str(), held.verdict))
        .collect();
    assert_eq!(
        verdicts,
        [
            ("gate lease", AnswerVerdict::Defined),
            ("moonbase", AnswerVerdict::Defined),
            ("zephyr", AnswerVerdict::NotATerm)
        ]
    );

    // Moonbase came out of the escaped fence whole: the period, the
    // link with its bullet label, and the bare date all travelled as
    // `\u` escapes, and the row spells every one of them back.
    let entries = vibe_talk::glossary_resolver::learned_entries(state);
    let entry = |term: &str| {
        entries
            .iter()
            .find(|entry| entry.term == term)
            .unwrap_or_else(|| panic!("nothing learned {term}: {entries:?}"))
    };
    let moonbase = entry("moonbase");
    assert_eq!(
        moonbase.definition,
        "The nightly job that sweeps stale cache entries before the first gate runs."
    );
    assert_eq!(
        moonbase.source,
        Some(vibe_talk::glossary_dynamic::GlossarySource::Link {
            href: "https://example.test/moonbase#L12".to_owned(),
            label: "moonbase.rs • L12".to_owned(),
        })
    );
    assert_eq!(moonbase.dependencies, ["gate"]);
    assert_eq!(moonbase.defined_on, None);
    assert_eq!(moonbase.verified_on.as_deref(), Some("2026-09-21"));

    // Gate lease rests on the code checks, not on the script's say-so:
    // `explicit_definition` read the reply the client converted, with
    // the bridge's `[codex coordinator]` prefix still on it, and the
    // link the model copied stood in that same converted text.
    let lease = entry("gate lease");
    assert_eq!(
        lease.definition,
        "the exclusive hold a validation run keeps on the shared gate slots until it \
         finishes or expires"
    );
    assert_eq!(
        lease.source,
        Some(vibe_talk::glossary_dynamic::GlossarySource::Link {
            href: "https://example.test/gate-lease".to_owned(),
            label: "definition site".to_owned(),
        })
    );

    // The window never named the gate, so the reviewed gate joins the
    // warm-up only because the answer named it. A closure arrives
    // whole or not at all, and zero occurrences is what shows it.
    let warmup = filed.calibration.warmup.as_ref().expect("warm-up");
    let kept = |term: &str| {
        warmup
            .kept
            .iter()
            .find(|held| held.term == term)
            .unwrap_or_else(|| panic!("{term} didn't reach the warm-up: {warmup:?}"))
    };
    assert!(kept("moonbase").occurrences > 0, "{warmup:?}");
    assert_eq!(
        kept("gate").occurrences,
        0,
        "the closure pulled it in, not the window"
    );

    // Zephyr's verdict is filed as a fact about the term, and this same
    // run proved it terminal: the summary reported zephyr again, the
    // lookup defined nothing, and learning still didn't ask.
    assert!(
        entries.iter().all(|entry| entry.term != "zephyr"),
        "{entries:?}"
    );
    let attempt = filed
        .definition_attempts
        .iter()
        .find(|held| held.normalized == "zephyr")
        .unwrap_or_else(|| panic!("no attempt record: {:?}", filed.definition_attempts));
    assert_eq!(attempt.verdict, Some(AnswerVerdict::NotATerm));
    assert_eq!(attempt.attempts, 1);
    assert_eq!(attempt.last_answered_ms, Some(answer_times[2]));
    let learning = filed.calibration.learning.as_ref().expect("learning");
    assert!(
        learning.unasked.iter().any(|held| {
            held.term == "zephyr"
                && held.reason == vibe_talk::glossary_calibration::UnattemptedReason::NotATerm
        }),
        "{learning:?}"
    );
    assert_eq!(learning.requests_posted, 0, "{learning:?}");
    assert_eq!(
        fake.calls("chat.postMessage"),
        posts_before,
        "the run posted something, and zephyr was the only term in play"
    );
}
