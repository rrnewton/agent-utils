//! The Muse harness backend against a fake launcher. `#2964`.
//!
//! The fake is a real executable speaking the real event stream, keyed by the
//! model it is asked for, and it records every argv and prompt beside itself:
//! what this backend must prove is what it starts and what it hands over, not
//! what a model would say.

use super::*;

const FAKE: &str = r#"#!/usr/bin/env python3
import json, os, sys, time
here = os.path.dirname(os.path.abspath(__file__))
args = sys.argv[1:]
def value(flag):
    return args[args.index(flag) + 1] if flag in args else None
model = value("--model") or ""
prompt = open(value("--prompt-file")).read()
with open(os.path.join(here, "calls.jsonl"), "a") as log:
    log.write(json.dumps({"argv": args, "model": model, "prompt": prompt,
                          "cwd": os.getcwd(),
                          "tmpdir": os.environ.get("TMPDIR")}) + "\n")
if os.environ.get("TMPDIR"):
    with open(os.path.join(os.environ["TMPDIR"],
                           f"musecode_launcher_fake_{os.getpid()}.sessions"), "w") as f:
        f.write("x" * 138)
def event(payload):
    print(json.dumps({"seq": 1, "payload": payload}), flush=True)
if model.startswith("bad"):
    print("launcher banner", file=sys.stderr)
    print(f"model not found: {model}", file=sys.stderr)
    sys.exit(3)
if model.startswith("hang"):
    time.sleep(60)
if model.startswith("shape"):
    print("not an event stream")
    sys.exit(0)
if model.startswith("slow"):
    with open(os.path.join(here, "order.txt"), "a") as log:
        log.write("start\n")
    time.sleep(0.3)
    with open(os.path.join(here, "order.txt"), "a") as log:
        log.write("end\n")
if "exactly two lines" in prompt:
    text = "runner-wedged\nThe only runner is stuck, so the job never started."
elif model.startswith("empty"):
    text = ""
else:
    text = "The runner stopped overnight and the queue is waiting on it."
event({"kind": "run_usage", "models": [
    {"input_tokens": 100, "output_tokens": 9, "reasoning_tokens": 4}]})
event({"kind": "run_terminal", "terminal": "completed", "reason": None, "text": text})
"#;

struct Fake {
    dir: crate::testing::TempDir,
    program: String,
}

impl Fake {
    fn new(tag: &str) -> Self {
        let dir = crate::testing::TempDir::new(tag);
        let path = dir.path().join("muse");
        std::fs::write(&path, FAKE).expect("write the fake launcher");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .expect("the fake launcher is executable");
        }
        Self {
            program: path.display().to_string(),
            dir,
        }
    }

    fn calls(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.dir.path().join("calls.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("one recorded call"))
            .collect()
    }

    fn config(&self, model: &str) -> LlmConfig {
        LlmConfig {
            backend: crate::config::LlmBackend::MuseExec,
            muse_program: self.program.clone(),
            model: model.to_owned(),
            pool_size: 2,
            timeout_secs: 10,
            ..super::super::tests::llm()
        }
    }
}

fn message(content: &str) -> crate::model::Message {
    crate::model::Message {
        system: None,
        edited_timestamp: None,
        thread: None,
        id: crate::model::MessageId("1".to_owned()),
        channel_id: crate::model::ChannelId("100".to_owned()),
        author: "a".to_owned(),
        author_id: crate::model::UserId("2".to_owned()),
        author_is_bot: false,
        content: content.to_owned(),
        spoken_content: String::new(),
        content_html: String::new(),
        noise: false,
        bridge_warning: false,
        labels: Vec::new(),
        plain_labels: Vec::new(),
        manual_labels: Vec::new(),
        timestamp: "2026-01-01T00:00:00Z".to_owned(),
        spoken_time: "midnight".to_owned(),
        reply_to: None,
        reactions: None,
        heading: None,
        mentions: Vec::new(),
        upstream_url: None,
        upstream_app_url: None,
        op_key: None,
        observed_ms: None,
        sent_refs: Vec::new(),
        sent_vestigial: false,
    }
}

async fn summarise(under: &MuseExecSummarizer) -> Result<Summary, SummaryError> {
    under
        .summarize(&SummaryRequest::new(
            &message("the runner stopped at 02:40 and every job since has queued behind it"),
            &[],
            160,
        ))
        .await
}

#[tokio::test]
async fn one_isolated_harness_call_summarises_with_no_tools_and_no_prompt_in_argv() {
    let fake = Fake::new("muse-exec-summary");
    let mut config = fake.config("small-model");
    config.reasoning_effort = crate::config::ReasoningEffort::Minimal;
    let under = MuseExecSummarizer::new(config);
    let summary = summarise(&under).await.expect("summarises");
    assert_eq!(
        summary.text,
        "The runner stopped overnight and the queue is waiting on it."
    );
    let calls = fake.calls();
    assert_eq!(calls.len(), 1);
    let argv: Vec<&str> = calls[0]["argv"]
        .as_array()
        .expect("argv")
        .iter()
        .map(|a| a.as_str().expect("a word"))
        .collect();
    assert_eq!(&argv[..2], ["exec", "--json"]);
    for flag in ISOLATION_FLAGS {
        assert!(argv.contains(flag), "{flag} missing from {argv:?}");
    }
    assert!(argv.windows(2).any(|w| w == ["--model", "small-model"]));
    assert!(argv
        .windows(2)
        .any(|w| w == ["--reasoning-effort", "minimal"]));
    assert!(
        !argv.iter().any(|a| a.contains("runner stopped at")),
        "channel text reached a process listing: {argv:?}"
    );
    let prompt = calls[0]["prompt"].as_str().expect("the prompt file");
    assert!(prompt.contains(PLAIN_TEXT_RULE), "{prompt}");
    assert!(prompt.contains("under 160 characters"), "{prompt}");
    assert!(prompt.contains("runner stopped at 02:40"), "{prompt}");
    assert_eq!(under.backend(), "muse_exec");
    assert!(under.names_threads());
}

#[tokio::test]
async fn a_withdrawn_model_cools_down_and_the_chain_answers() {
    let fake = Fake::new("muse-exec-fallback");
    let mut config = fake.config("bad-preview");
    config.models.message = vec!["bad-preview".to_owned(), "stable-model".to_owned()];
    let under = MuseExecSummarizer::new(config);
    summarise(&under).await.expect("the fallback answers");
    let calls = fake.calls();
    let models: Vec<&str> = calls
        .iter()
        .map(|c| c["model"].as_str().expect("a model"))
        .collect();
    assert_eq!(models, ["bad-preview", "stable-model"]);
    assert!(
        under.policy_input().contains("bad-preview>stable-model"),
        "the configured chain is the cache key's, not the runtime winner: {}",
        under.policy_input()
    );
    assert!(under.summarizer_health().is_some());
}

#[tokio::test]
async fn threads_are_named_and_discuss_is_one_tool_free_call() {
    let fake = Fake::new("muse-exec-kinds");
    let mut config = fake.config("small-model");
    config.models.thread_name = vec!["thread-model".to_owned()];
    config.models.side_agent = vec!["side-model".to_owned()];
    let under = MuseExecSummarizer::new(config);
    let messages = [message("the job never reported")];
    let naming = under
        .name_thread(&ThreadRequest::new(&messages, 160))
        .await
        .expect("named");
    assert_eq!(naming.slug, "runner-wedged");
    let answer = under
        .complete_prompt("Answer the question.", "a fenced window")
        .await
        .expect("discuss answers");
    assert!(answer.contains("runner stopped"));
    let calls = fake.calls();
    let models: Vec<&str> = calls
        .iter()
        .map(|c| c["model"].as_str().expect("a model"))
        .collect();
    assert_eq!(models, ["thread-model", "side-model"]);
    assert!(calls[1]["prompt"]
        .as_str()
        .expect("prompt")
        .starts_with("Answer the question.\n\n"));
}

#[tokio::test]
async fn refusals_shapes_timeouts_and_a_missing_launcher_fail_by_name() {
    let fake = Fake::new("muse-exec-failures");
    let refused = MuseExecSummarizer::new(fake.config("bad-model"));
    let error = summarise(&refused).await.expect_err("refused");
    assert_eq!(error.code(), "summarizer_refused");
    assert!(error.to_string().contains("model not found"), "{error}");

    let shape = MuseExecSummarizer::new(fake.config("shape-model"));
    let error = summarise(&shape).await.expect_err("no terminal event");
    assert!(matches!(error, SummaryError::Shape(_)), "{error}");

    let empty = MuseExecSummarizer::new(fake.config("empty-model"));
    let error = summarise(&empty).await.expect_err("no text");
    assert!(matches!(error, SummaryError::Shape(_)), "{error}");

    let mut hanging = fake.config("hang-model");
    hanging.timeout_secs = 1;
    let error = summarise(&MuseExecSummarizer::new(hanging))
        .await
        .expect_err("the deadline ends it");
    assert!(error.to_string().contains("within 1s"), "{error}");

    let mut missing = fake.config("small-model");
    missing.muse_program = "/nonexistent/muse".to_owned();
    let error = summarise(&MuseExecSummarizer::new(missing))
        .await
        .expect_err("no launcher");
    assert_eq!(error.code(), "summarizer_not_configured");
    assert!(error.to_string().contains("muse_program"), "{error}");
}

#[tokio::test]
async fn the_pool_bounds_harness_processes_in_flight() {
    let fake = Fake::new("muse-exec-pool");
    let mut config = fake.config("slow-model");
    config.pool_size = 1;
    let under = Arc::new(MuseExecSummarizer::new(config));
    let one = tokio::spawn({
        let under = Arc::clone(&under);
        async move { summarise(&under).await }
    });
    let two = tokio::spawn({
        let under = Arc::clone(&under);
        async move { summarise(&under).await }
    });
    one.await.expect("joined").expect("first answers");
    two.await.expect("joined").expect("second answers");
    assert_eq!(
        std::fs::read_to_string(fake.dir.path().join("order.txt")).expect("the order"),
        "start\nend\nstart\nend\n",
        "two harness processes overlapped in a pool of one"
    );
}

#[test]
fn events_report_terminal_text_and_usage_and_ignore_the_rest() {
    let events = parse_events(
        "banner\n\
         {\"payload\":{\"kind\":\"run_output_delta\",\"text\":\"part\"}}\n\
         {\"payload\":{\"kind\":\"run_usage\",\"models\":[\
         {\"input_tokens\":100,\"output_tokens\":9,\"reasoning_tokens\":4},\
         {\"input_tokens\":20,\"output_tokens\":1}]}}\n\
         {\"payload\":{\"kind\":\"run_terminal\",\"terminal\":\"completed\",\"text\":\"done\"}}\n",
    );
    assert_eq!(events.terminal.as_deref(), Some("completed"));
    assert_eq!(events.text.as_deref(), Some("done"));
    assert_eq!(events.input_tokens, 120);
    assert_eq!(events.output_tokens, 10);
    assert_eq!(events.reasoning_tokens, 4);
}

/// The opt-in live smoke: one real harness call, synthetic text only.
///
/// `VIBE_TALK_MUSE_SMOKE_MODEL=<model> cargo test --lib muse_exec -- --ignored`
/// from `vibe-talk/`. Ignored because it spends a model call through the
/// operator's launcher, which no gate may do on its own.
#[tokio::test]
#[ignore = "live: spends one real muse harness call; set VIBE_TALK_MUSE_SMOKE_MODEL"]
async fn live_muse_harness_summarises_synthetic_text() {
    let model = std::env::var("VIBE_TALK_MUSE_SMOKE_MODEL")
        .expect("name the model to smoke in VIBE_TALK_MUSE_SMOKE_MODEL");
    let mut config = super::super::tests::llm();
    config.backend = crate::config::LlmBackend::MuseExec;
    config.model = model;
    config.reasoning_effort = crate::config::ReasoningEffort::Low;
    config.timeout_secs = 120;
    if let Ok(program) = std::env::var("VIBE_TALK_MUSE_SMOKE_PROGRAM") {
        config.muse_program = program;
    }
    let summary = summarise(&MuseExecSummarizer::new(config))
        .await
        .expect("the live harness answers");
    assert!(!summary.text.trim().is_empty());
    println!("live muse summary: {}", summary.text);
}

#[tokio::test]
async fn fifty_calls_leave_no_launcher_session_files_behind() {
    let fake = Fake::new("muse-exec-tmpdir");
    let under = MuseExecSummarizer::new(fake.config("small-model"));
    for _ in 0..50 {
        summarise(&under).await.expect("summarises");
    }
    let calls = fake.calls();
    assert_eq!(calls.len(), 50);
    for call in &calls {
        let tmpdir = call["tmpdir"]
            .as_str()
            .expect("the child was given a TMPDIR");
        assert_eq!(
            tmpdir,
            call["cwd"].as_str().expect("cwd"),
            "the harness temp directory is the call's own directory"
        );
        assert!(
            !std::path::Path::new(tmpdir).exists(),
            "a call directory outlived its call: {tmpdir}"
        );
    }
}
