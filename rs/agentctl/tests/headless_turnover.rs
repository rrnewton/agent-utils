//! `agentctl turnover` end to end (#686 agent-turnover): a headless agent with a fake
//! stream-json `claude` on PATH is turned over three ways (mechanically during a running turn,
//! after a handoff that came too late, and with the agent's own handoff), and once abandoned.
//! Each new session must read the handoff first, then the messages that waited for it; the
//! record keeps its name and token and changes only its session; the lineage shows every step.
//! The state a turnover did not write is refused where it stands (#3041
//! headless-turnover-state-failures): aliases, a concurrent command, a lost or cancelled
//! request, a damaged journal, a drifted session or handoff, a cancelled prompt under its
//! mark, and a wrapper on another session.
//! Skips (passes) when python3 is not installed. Linux only: the wrapper reads `/proc`.

#![cfg(target_os = "linux")]

use std::fs::{self, DirBuilder};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// A stand-in for `claude -p` stream-json, enough for the wrapper: each input is acknowledged,
/// started, written to the transcript and answered. `SLOW` makes a turn last five seconds. A
/// turnover handoff request is answered after `FAKE_HANDOFF_DELAY` seconds by writing the file it
/// names, ending with its nonce line. Every input is logged to `FAKE_INPUTS` with its session.
const FAKE_CLAUDE: &str = r##"#!/usr/bin/env python3
import json, os, re, sys, threading, time, queue
args = sys.argv[1:]
session = args[args.index("--session-id") + 1] if "--session-id" in args else args[args.index("--resume") + 1]
config = os.environ["CLAUDE_CONFIG_DIR"]
project = re.sub(r"[^A-Za-z0-9]", "-", os.getcwd())
transcript = os.path.join(config, "projects", project, session + ".jsonl")
inputs = queue.Queue()
def reader():
    for line in sys.stdin:
        inputs.put(json.loads(line))
    inputs.put(None)
threading.Thread(target=reader, daemon=True).start()
def out(value):
    sys.stdout.write(json.dumps(value) + "\n")
    sys.stdout.flush()
def life(uuid, state):
    out({"type": "command_lifecycle", "command_uuid": uuid, "state": state})
def handoff(text):
    found = re.search(r"handoff for your successor to this file:\n\n(\S+)\n", text)
    nonce = re.search(r"<!-- agentctl-turnover \S+ -->", text)
    if not found or not nonce:
        return
    time.sleep(float(os.environ.get("FAKE_HANDOFF_DELAY", "0")))
    with open(found.group(1), "w") as handle:
        handle.write("# Handoff from the fake\n\nPurpose: test the turnover.\n\n" + nonce.group(0) + "\n")
while True:
    message = inputs.get()
    if message is None:
        break
    if message.get("type") == "control_request":
        out({"type": "control_response", "response": {"subtype": "success",
             "request_id": message["request_id"], "response": {"still_queued": []}}})
        continue
    uuid = message["uuid"]
    text = message["message"]["content"]
    with open(os.environ["FAKE_INPUTS"], "a") as log:
        log.write(json.dumps({"session": session, "text": text}) + "\n")
    life(uuid, "queued")
    life(uuid, "started")
    os.makedirs(os.path.dirname(transcript), exist_ok=True)
    with open(transcript, "a") as handle:
        handle.write(json.dumps({"type": "user", "uuid": uuid}) + "\n")
    out({"type": "system", "subtype": "init", "claude_code_version": "9.9.9", "model": "fake",
         "permissionMode": "dontAsk", "session_id": session, "tools": ["Bash"]})
    if "SLOW" in text:
        time.sleep(5)
    if "agentctl-turnover" in text and "Write ONE self-contained handoff" in text:
        handoff(text)
    out({"type": "assistant", "parent_tool_use_id": None, "message": {"content": [
        {"type": "text", "text": "echo: " + text[:40]}]}})
    out({"type": "result", "subtype": "success", "duration_ms": 5,
         "usage": {"input_tokens": 1, "output_tokens": 2}, "permission_denials": []})
    life(uuid, "completed")
"##;

fn executable(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(name))
        .find(|candidate| {
            fs::metadata(candidate)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

struct Fixture {
    root: PathBuf,
    registry: PathBuf,
    work: PathBuf,
    bin: PathBuf,
    config: PathBuf,
    inputs: PathBuf,
}

impl Fixture {
    fn new() -> Option<Self> {
        executable("python3")?;
        let root = std::env::temp_dir().join(format!(
            "agentctl-turnover-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|now| now.as_nanos())
                .unwrap_or(0)
        ));
        let work = root.join("work");
        let bin = root.join("bin");
        let config = root.join("claude-config");
        for directory in [&root, &work, &bin, &config] {
            DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(directory)
                .unwrap();
        }
        let fake = bin.join("claude");
        fs::write(&fake, FAKE_CLAUDE).unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
        Some(Self {
            registry: root.join("registry"),
            inputs: root.join("inputs.log"),
            root,
            work,
            bin,
            config,
        })
    }

    fn agentctl(&self, args: &[&str]) -> Output {
        self.agentctl_as(args, None)
    }

    fn agentctl_as(&self, args: &[&str], agent: Option<&str>) -> Output {
        let path = format!(
            "{}:{}",
            self.bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut command = Command::new(env!("CARGO_BIN_EXE_agentctl"));
        command
            .arg("--registry")
            .arg(&self.registry)
            .args(args)
            .env("PATH", path)
            .env("CLAUDE_CONFIG_DIR", &self.config)
            .env("FAKE_INPUTS", &self.inputs)
            .env("FAKE_HANDOFF_DELAY", "3")
            .env_remove("HERDR_WORKSPACE_ID");
        match agent {
            Some(agent) => command.env("AGENTCTL_AGENT", agent),
            None => command.env_remove("AGENTCTL_AGENT"),
        };
        command.output().expect("run agentctl")
    }

    fn json(&self, args: &[&str]) -> Value {
        let output = self.agentctl(args);
        assert!(
            output.status.success(),
            "agentctl {args:?} failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("agentctl {args:?} output is not JSON: {error}"))
    }

    fn inputs(&self) -> Vec<(String, String)> {
        fs::read_to_string(&self.inputs)
            .unwrap_or_default()
            .lines()
            .map(|line| {
                let value: Value = serde_json::from_str(line).unwrap();
                (
                    value["session"].as_str().unwrap().to_owned(),
                    value["text"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    fn wait_for(&self, what: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn session(&self) -> String {
        let record: Value = serde_json::from_slice(
            &fs::read(self.registry.join("agents/to-turn/agent.json")).unwrap(),
        )
        .unwrap();
        record["headless"]["session"].as_str().unwrap().to_owned()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.agentctl(&["stop", "to-turn"]);
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn first_input_of(inputs: &[(String, String)], session: &str) -> Vec<String> {
    inputs
        .iter()
        .filter(|(owner, _)| owner == session)
        .map(|(_, text)| text.clone())
        .collect()
}

const NONCE: &str = "33333333-3333-4333-8333-333333333333";
const FRESH: &str = "22222222-2222-4222-8222-222222222222";
/// The standing-prompt test's own fresh session. The wrapper refuses a
/// second writer by scanning `/proc` for the session, so two tests
/// launching FRESH in parallel refuse each other.
const JOURNALLED: &str = "35835835-8358-4358-8358-358358358358";
const DRIFTED: &str = "99999999-9999-4999-8999-999999999999";

fn start_no_launch(fixture: &Fixture) {
    let work = fixture.work.display().to_string();
    fixture.json(&[
        "start",
        "to-turn",
        "--mode",
        "headless",
        "--harness",
        "claude",
        "--effort",
        "high",
        "--harness-arg=--permission-mode=bypassPermissions",
        "--no-launch",
        "--cwd",
        &work,
    ]);
}

fn record(fixture: &Fixture) -> Value {
    serde_json::from_slice(&fs::read(fixture.registry.join("agents/to-turn/agent.json")).unwrap())
        .unwrap()
}

fn write_record(fixture: &Fixture, record: &Value) {
    fs::write(
        fixture.registry.join("agents/to-turn/agent.json"),
        format!("{}\n", serde_json::to_string_pretty(record).unwrap()),
    )
    .unwrap();
}

fn private(path: &Path, bytes: &[u8]) {
    let directory = path.parent().unwrap();
    fs::create_dir_all(directory).unwrap();
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn journal_path(fixture: &Fixture) -> PathBuf {
    fixture.registry.join(".lineage/to-turn/turnover.json")
}

fn read_journal(fixture: &Fixture) -> Value {
    serde_json::from_slice(&fs::read(journal_path(fixture)).unwrap()).unwrap()
}

/// A journal this build could have written, for the record as it stands.
fn crafted(fixture: &Fixture, phase: &str, kind: &str) -> Value {
    let record = record(fixture);
    let mut journal = json!({
        "schema": "agentctl-turnover/v1",
        "name": "to-turn",
        "token": record["token"],
        "old_session": record["headless"]["session"],
        "nonce": NONCE,
        "handoff_path": fixture.registry.join(".lineage/to-turn/handoffs/3.md").display().to_string(),
        "started_at": 1.5,
        "handoff_kind": kind,
        "phase": phase,
    });
    if kind == "agent" {
        journal["request_id"] = json!(format!("turnover-request-{NONCE}"));
    }
    if matches!(phase, "switching" | "feeding" | "starting") {
        journal["new_session"] = json!(FRESH);
        journal["handoff_sha256"] = json!(digest(b"the handoff\n"));
        journal["systemd_unit"] = Value::Null;
    }
    if phase == "starting" {
        journal["prompt_id"] = json!(format!("turnover-{NONCE}"));
    }
    journal
}

fn write_journal(fixture: &Fixture, journal: &Value) {
    private(
        &journal_path(fixture),
        format!("{}\n", serde_json::to_string_pretty(journal).unwrap()).as_bytes(),
    );
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn refused(fixture: &Fixture, args: &[&str], needle: &str) {
    let output = fixture.agentctl(args);
    assert!(
        !output.status.success(),
        "agentctl {args:?} succeeded: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(needle), "{needle:?} not in {stderr}");
}

fn queue_file(fixture: &Fixture, phase: &str, identifier: &str) -> PathBuf {
    fixture
        .registry
        .join(format!("agents/to-turn/queue/{phase}/{identifier}.json"))
}

/// A socket answering every control request with `answer`, until the
/// flag is set.
fn status_server(
    socket: &Path,
    answer: Value,
) -> (
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    std::thread::JoinHandle<()>,
) {
    let listener = UnixListener::bind(socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let server_done = done.clone();
    let server = std::thread::spawn(move || {
        while !server_done.load(std::sync::atomic::Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut request = [0_u8; 256];
                    let _ = stream.read(&mut request);
                    let _ = stream.write_all(format!("{answer}\n").as_bytes());
                }
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    });
    (done, server)
}

#[test]
fn a_headless_agent_turns_over_to_a_fresh_session_that_reads_the_handoff_first() {
    let Some(fixture) = Fixture::new() else {
        eprintln!("python3 not installed; skipping");
        return;
    };
    let work = fixture.work.display().to_string();
    fixture.json(&[
        "start",
        "to-turn",
        "--mode",
        "headless",
        "--harness",
        "claude",
        "--effort",
        "high",
        "--harness-arg=--permission-mode=bypassPermissions",
        "--detached",
        "--cwd",
        &work,
    ]);
    let token = |fixture: &Fixture| -> String {
        let record: Value = serde_json::from_slice(
            &fs::read(fixture.registry.join("agents/to-turn/agent.json")).unwrap(),
        )
        .unwrap();
        record["token"].as_str().unwrap().to_owned()
    };
    let first_token = token(&fixture);
    let first = fixture.session();

    // 1. Mechanical, while a turn runs: the message queued behind it waits for the new session.
    fixture.json(&["send", "to-turn", "SLOW one"]);
    let queued = fixture.agentctl(&["send", "to-turn", "queued two", "--ready-timeout", "0"]);
    assert!(queued.status.code().is_some(), "{queued:?}");
    let turned = fixture.json(&["turnover", "to-turn", "--no-ask", "--wait", "60"]);
    assert_eq!(turned["turned_over"], true, "{turned:#}");
    assert_eq!(turned["handoff_kind"], "mechanical");
    let second = fixture.session();
    assert_ne!(second, first);
    assert_eq!(turned["new_session"], second.as_str());
    assert_eq!(token(&fixture), first_token, "the record keeps its token");
    fixture.wait_for("the new session's inputs", || {
        first_input_of(&fixture.inputs(), &second).len() >= 2
    });
    let seen = first_input_of(&fixture.inputs(), &second);
    assert!(
        seen[0].starts_with("[from agentctl-turnover via agentctl]")
            && seen[0].contains("Mechanical handoff for to-turn")
            && seen[0].contains(&format!("previous session ({first})")),
        "{}",
        seen[0]
    );
    // Owner 358: the successor is taught inside that first prompt,
    // under the turnover header, and the queued work behind it
    // repeats nothing.
    assert!(
        seen[0].contains("You are to-turn, an agent managed through agentctl.")
            && seen[0].contains("Run agentctl orientation to read this again.")
            && seen[0].find("Run agentctl orientation").unwrap()
                < seen[0].find("Mechanical handoff").unwrap(),
        "{}",
        seen[0]
    );
    assert!(seen[1].ends_with("queued two"), "{}", seen[1]);
    assert!(!seen[1].contains("agentctl orientation"), "{}", seen[1]);
    assert!(first_input_of(&fixture.inputs(), &first)
        .iter()
        .all(|text| !text.ends_with("queued two")));
    assert!(!fixture
        .registry
        .join(".lineage/to-turn/turnover.json")
        .exists());

    // 2. A handoff that comes too late: exit 75, nothing changed, the journal waits.
    let late = fixture.agentctl(&["turnover", "to-turn", "--handoff-timeout", "1"]);
    assert_eq!(late.status.code(), Some(75), "{late:?}");
    let report: Value = serde_json::from_slice(&late.stdout).unwrap();
    assert_eq!(report["timed_out"], true);
    assert_eq!(fixture.session(), second);
    let journal: Value = serde_json::from_slice(
        &fs::read(fixture.registry.join(".lineage/to-turn/turnover.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(journal["phase"], "asking");

    // 3. Rerun: the same request's handoff arrives, and the new session reads it first.
    let turned = fixture.json(&["turnover", "to-turn", "--handoff-timeout", "60"]);
    assert_eq!(turned["handoff_kind"], "agent", "{turned:#}");
    let third = fixture.session();
    assert_ne!(third, second);
    fixture.wait_for("the third session's first input", || {
        !first_input_of(&fixture.inputs(), &third).is_empty()
    });
    let seen = first_input_of(&fixture.inputs(), &third);
    assert!(seen[0].contains("# Handoff from the fake"), "{}", seen[0]);
    assert!(!seen[0].contains("<!-- agentctl-turnover"), "{}", seen[0]);
    let requests = first_input_of(&fixture.inputs(), &second)
        .iter()
        .filter(|text| text.contains("Write ONE self-contained handoff"))
        .count();
    assert_eq!(requests, 1, "a rerun waits for the request it already made");
    let handoff = fs::read_to_string(turned["handoff"].as_str().unwrap()).unwrap();
    assert!(handoff.ends_with(" -->\n"));

    // 4. Abandoned while asking: the agent keeps its session.
    let late = fixture.agentctl(&["turnover", "to-turn", "--handoff-timeout", "1"]);
    assert_eq!(late.status.code(), Some(75));
    let aborted = fixture.json(&["turnover", "to-turn", "--abort"]);
    assert_eq!(aborted["aborted"], true);
    assert_eq!(fixture.session(), third);
    assert!(!fixture
        .registry
        .join(".lineage/to-turn/turnover.json")
        .exists());

    // The lineage shows both turnovers, each with its handoff.
    let history = fixture.json(&["history", "to-turn", "--json"]);
    let steps: Vec<(String, String, String)> = history["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            (
                entry["kind"].as_str().unwrap().to_owned(),
                entry
                    .get("relation")
                    .or_else(|| entry.get("reason"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                entry["session"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    let expected = [
        ("generation", "start", first.as_str()),
        ("ended", "turned-over", first.as_str()),
        ("generation", "turnover", second.as_str()),
        ("ended", "turned-over", second.as_str()),
        ("generation", "turnover", third.as_str()),
    ]
    .map(|(kind, detail, session)| (kind.to_owned(), detail.to_owned(), session.to_owned()));
    assert_eq!(steps, expected, "{history:#}");
    let entries = history["entries"].as_array().unwrap();
    assert_eq!(entries[4]["status"], "live");
    assert_eq!(entries[2]["status"], "turned-over");
    assert_eq!(entries[2]["handoff"]["kind"], "mechanical");
    assert!(Path::new(entries[4]["handoff"]["path"].as_str().unwrap()).is_file());
}

#[test]
fn a_headless_send_keeps_stdout_one_json_document_and_receipts_on_stderr() {
    // #2590 MUST1: the persisted receipt goes to stderr; stdout stays a
    // single JSON document naming the same message id.
    let Some(fixture) = Fixture::new() else {
        eprintln!("python3 not installed; skipping");
        return;
    };
    let work = fixture.work.display().to_string();
    fixture.json(&[
        "start",
        "to-turn",
        "--mode",
        "headless",
        "--harness",
        "claude",
        "--effort",
        "high",
        "--harness-arg=--permission-mode=bypassPermissions",
        "--detached",
        "--cwd",
        &work,
    ]);
    // `--queue-only`, not a zero timeout: a send exits by its outcome
    // (#3091 headless-muse-honesty), and a zero timeout would race the wrapper between the
    // pending exit and delivery. Queue-only waits no time either, and
    // exits 0 whatever the wrapper did first; the receipt below is
    // written before any delivery wait in both cases.
    let output = fixture.agentctl(&["send", "to-turn", "hello receipt", "--queue-only"]);
    assert!(
        output.status.success(),
        "send failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let document: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("stdout is not one JSON document: {error}"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    let receipt: Value = stderr
        .lines()
        .find_map(|line| serde_json::from_str(line).ok())
        .unwrap_or_else(|| panic!("no receipt JSON on stderr: {stderr}"));
    assert_eq!(receipt["outcome"], "pending");
    assert_eq!(receipt["queued"], true);
    assert_eq!(receipt["message_id"], document["message_id"]);
    // The line alone follows the prompt: the resolved agent and the
    // receipt command for it (#2590, #2874's shape).
    assert_eq!(receipt["agent"], "to-turn");
    assert_eq!(
        receipt["receipt"],
        format!(
            "agentctl receipt to-turn {}",
            document["message_id"].as_str().unwrap()
        )
    );
}

#[test]
fn an_owner_agent_can_enqueue_and_a_refused_sender_changes_nothing() {
    // #2590: `owner` is a valid agent name, so its brief enqueues,
    // stamped as the agent rather than the human owner. A `:` sender
    // (a console identity only the wrapper may write) is refused before
    // a start registers anything and before a turnover journals.
    let Some(fixture) = Fixture::new() else {
        eprintln!("python3 not installed; skipping");
        return;
    };
    let work = fixture.work.display().to_string();
    let start = |name: &str, brief: Option<&str>| {
        let mut args: Vec<String> = [
            "start",
            name,
            "--mode",
            "headless",
            "--harness",
            "claude",
            "--effort",
            "high",
            "--harness-arg=--permission-mode=bypassPermissions",
            "--no-launch",
            "--cwd",
            &work,
        ]
        .iter()
        .map(|arg| arg.to_string())
        .collect();
        if let Some(brief) = brief {
            args.extend(["--brief".to_string(), brief.to_string()]);
        }
        args
    };
    let run = |args: &[String], agent: Option<&str>| {
        fixture.agentctl_as(&args.iter().map(String::as_str).collect::<Vec<_>>(), agent)
    };
    let output = run(&start("owner", None), None);
    assert!(
        output.status.success(),
        "start owner failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = run(&start("blocked", Some("brief")), Some("console:alice"));
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("AGENTCTL_AGENT"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !fixture.registry.join("agents/blocked").exists(),
        "a refused sender left a half-registered agent"
    );
    let output = run(&start("to-turn", Some("owner agent brief")), Some("owner"));
    assert!(
        output.status.success(),
        "start as the owner agent failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    let brief = document["brief_message_id"].as_str().unwrap();
    let item: Value = serde_json::from_slice(
        &fs::read(
            fixture
                .registry
                .join(format!("agents/to-turn/queue/inbox.v2/{brief}.json")),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(item["from"], "owner", "{item}");
    assert_eq!(item["sender_agent"], "owner", "{item}");
    let output = fixture.agentctl_as(&["turnover", "to-turn", "--no-ask"], Some("console:alice"));
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("AGENTCTL_AGENT"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !fixture
            .registry
            .join(".lineage/to-turn/turnover.json")
            .exists(),
        "a refused sender left a turnover journal"
    );
}

#[test]
fn a_journal_an_older_build_left_under_an_old_name_is_moved_not_begun_again() {
    // #3041: the older build journalled under the caller's kept old name
    // while naming the canonical record and handoff, so canonicalising
    // first alone left its turnover invisible and began a second beside
    // it. Its capture of a whole handoff whose wrapper had exited also
    // kept the timeout's flag past `asking`.
    let Some(fixture) = Fixture::new() else {
        eprintln!("python3 not installed; skipping");
        return;
    };
    start_no_launch(&fixture);
    let mut renamed = record(&fixture);
    renamed["name_history"] = json!([{
        "name": "old-name", "renamed_at": 1.5, "journal_id": "a".repeat(32),
    }]);
    write_record(&fixture, &renamed);
    private(
        &fixture.registry.join("aliases/old-name.json"),
        format!(
            "{}\n",
            json!({
                "schema": "agentctl-alias/v1",
                "old": "old-name",
                "new": "to-turn",
                "token": record(&fixture)["token"],
                "created": 1.0,
                "expires": 4_102_444_800.0,
            })
        )
        .as_bytes(),
    );
    let generated = "00000000000000000001-4242";
    let mut journal = crafted(&fixture, "asking", "agent");
    journal["request_id"] = json!(generated);
    journal["timed_out"] = json!(true);
    let old_journal = fixture.registry.join(".lineage/old-name/turnover.json");
    private(
        &old_journal,
        format!("{}\n", serde_json::to_string_pretty(&journal).unwrap()).as_bytes(),
    );
    private(
        &queue_file(&fixture, "inbox.v2", generated),
        format!(
            "{}\n",
            json!({
                "id": generated,
                "text": format!("Write ONE self-contained handoff\n<!-- agentctl-turnover {NONCE} -->"),
                "queued_at": 1.5,
            })
        )
        .as_bytes(),
    );
    fs::set_permissions(
        fixture.registry.join("agents/to-turn/queue"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();

    // Invoked canonically, not even by the alias that began it: the same
    // turnover waits on the same request, at the canonical path.
    let late = fixture.agentctl(&["turnover", "to-turn", "--handoff-timeout", "1"]);
    assert_eq!(late.status.code(), Some(75), "{late:?}");
    assert!(!old_journal.exists(), "moved, not copied");
    assert_eq!(read_journal(&fixture)["nonce"], NONCE);
    assert_eq!(read_journal(&fixture)["request_id"], generated);
    assert!(queue_file(&fixture, "inbox.v2", generated).exists());
    assert!(!queue_file(&fixture, "inbox.v2", &format!("turnover-request-{NONCE}")).exists());

    // The split the older build could already have written is refused by
    // name, and a reused name's own journal is left where it stands.
    private(
        &old_journal,
        format!("{}\n", serde_json::to_string_pretty(&journal).unwrap()).as_bytes(),
    );
    refused(
        &fixture,
        &["turnover", "to-turn", "--abort"],
        "has 2 turnover journals",
    );
    journal["token"] = json!("another-generation");
    private(
        &old_journal,
        format!("{}\n", serde_json::to_string_pretty(&journal).unwrap()).as_bytes(),
    );
    let aborted = fixture.json(&["turnover", "to-turn", "--abort"]);
    assert_eq!(aborted["aborted"], true);
    assert!(old_journal.exists(), "another generation's journal stands");
    assert!(queue_file(&fixture, "cancelled", generated).exists());

    // The timeout's flag past `asking` is that build's honest capture.
    let mut captured = crafted(&fixture, "captured", "agent");
    captured["timed_out"] = json!(true);
    write_journal(&fixture, &captured);
    let aborted = fixture.json(&["turnover", "to-turn", "--abort"]);
    assert_eq!(aborted["phase"], "captured");
}

#[test]
fn an_alias_journals_canonically_and_a_lost_or_cancelled_request_recovers() {
    // #3041: the caller's old alias split the journal from the record, a
    // request lost after its journal was never repaired, a cancelled one
    // left a plain rerun waiting, and the timeout's promised --no-ask was
    // ignored in `asking`.
    let Some(fixture) = Fixture::new() else {
        eprintln!("python3 not installed; skipping");
        return;
    };
    start_no_launch(&fixture);
    let first = fixture.session();
    private(
        &fixture.registry.join("aliases/old-name.json"),
        format!(
            "{}\n",
            json!({
                "schema": "agentctl-alias/v1",
                "old": "old-name",
                "new": "to-turn",
                "token": record(&fixture)["token"],
                "created": 1.0,
                "expires": 4_102_444_800.0,
            })
        )
        .as_bytes(),
    );
    let late = fixture.agentctl(&["turnover", "old-name", "--handoff-timeout", "1"]);
    assert_eq!(late.status.code(), Some(75), "{late:?}");
    assert!(!fixture.registry.join(".lineage/old-name").exists());
    let journal = read_journal(&fixture);
    assert_eq!(journal["name"], "to-turn");
    let nonce = journal["nonce"].as_str().unwrap().to_owned();
    let request = format!("turnover-request-{nonce}");
    assert_eq!(journal["request_id"], request.as_str());
    let pending = queue_file(&fixture, "inbox.v2", &request);
    assert!(pending.exists(), "the recorded request stands");

    // Lost between journal and queue, or deleted: a canonical rerun
    // repairs the same identifier instead of beginning again.
    fs::remove_file(&pending).unwrap();
    let late = fixture.agentctl(&["turnover", "to-turn", "--handoff-timeout", "1"]);
    assert_eq!(late.status.code(), Some(75), "{late:?}");
    assert!(pending.exists(), "the request was repaired");
    assert_eq!(read_journal(&fixture)["nonce"], nonce.as_str());

    // Cancelled: a plain rerun names it and its remedies at once.
    let cancelled = queue_file(&fixture, "cancelled", &request);
    fs::create_dir_all(cancelled.parent().unwrap()).unwrap();
    fs::set_permissions(
        cancelled.parent().unwrap(),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    fs::rename(&pending, &cancelled).unwrap();
    refused(
        &fixture,
        &["turnover", "to-turn", "--handoff-timeout", "60"],
        "was cancelled; rerun with --no-ask",
    );

    // The promised recovery: cancel what is known, write a different
    // handoff number, and turn over mechanically.
    let turned = fixture.json(&["turnover", "to-turn", "--no-ask", "--wait", "60"]);
    assert_eq!(turned["turned_over"], true, "{turned:#}");
    assert_eq!(turned["handoff_kind"], "mechanical");
    assert!(
        turned["handoff"].as_str().unwrap().ends_with("/2.md"),
        "a different handoff number: {turned:#}"
    );
    assert_ne!(fixture.session(), first);
    assert!(cancelled.exists() && !pending.exists());
    let fresh = fixture.session();
    fixture.wait_for("the fresh session's handoff", || {
        !first_input_of(&fixture.inputs(), &fresh).is_empty()
    });
    assert!(first_input_of(&fixture.inputs(), &fresh)[0].contains("Mechanical handoff"));
}

#[test]
fn a_concurrent_turnover_refuses_an_abort_cancels_and_damaged_state_stays() {
    // #3041: turnovers were not serialised, an abort left its request live,
    // and an unknown phase, an equal or empty session, a drifted session or
    // digest, and a later pause all drove effects.
    let Some(fixture) = Fixture::new() else {
        eprintln!("python3 not installed; skipping");
        return;
    };
    start_no_launch(&fixture);
    let first = fixture.session();
    let late = fixture.agentctl(&["turnover", "to-turn", "--handoff-timeout", "1"]);
    assert_eq!(late.status.code(), Some(75), "{late:?}");
    let nonce = read_journal(&fixture)["nonce"].as_str().unwrap().to_owned();
    let request = format!("turnover-request-{nonce}");

    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(fixture.registry.join("locks/to-turn.turnover.lock"))
        .unwrap();
    fs2::FileExt::try_lock_exclusive(&lock).unwrap();
    refused(
        &fixture,
        &["turnover", "to-turn", "--abort"],
        "already running; refusing a concurrent turnover",
    );
    drop(lock);
    let aborted = fixture.json(&["turnover", "to-turn", "--abort"]);
    assert_eq!(aborted["aborted"], true);
    assert!(!journal_path(&fixture).exists());
    assert!(
        queue_file(&fixture, "cancelled", &request).exists(),
        "the abort cancelled the request"
    );
    assert!(!queue_file(&fixture, "inbox.v2", &request).exists());

    let empty = fixture.root.join("empty.md");
    fs::write(&empty, " \n").unwrap();
    refused(
        &fixture,
        &[
            "turnover",
            "to-turn",
            "--handoff-file",
            empty.to_str().unwrap(),
        ],
        "has no body",
    );
    assert!(!journal_path(&fixture).exists());

    private(
        &fixture.registry.join(".lineage/to-turn/handoffs/3.md"),
        b"the handoff\n",
    );
    for (label, mut journal, needle) in [
        (
            "unknown",
            {
                let mut journal = crafted(&fixture, "starting", "mechanical");
                journal["phase"] = json!("done");
                journal
            },
            "is not a turnover phase",
        ),
        (
            "equal",
            {
                let mut journal = crafted(&fixture, "switching", "mechanical");
                journal["new_session"] = json!(first);
                journal
            },
            "is not a fresh harness session",
        ),
        (
            "empty",
            {
                let mut journal = crafted(&fixture, "switching", "mechanical");
                journal["new_session"] = json!("");
                journal
            },
            "is not a fresh harness session",
        ),
        (
            "digest",
            {
                let mut journal = crafted(&fixture, "switching", "mechanical");
                journal["handoff_sha256"] = json!(digest(b"another file\n"));
                journal
            },
            "changed since its digest was recorded",
        ),
    ] {
        journal["future_key"] = json!(label);
        write_journal(&fixture, &journal);
        refused(&fixture, &["turnover", "to-turn"], needle);
        assert_eq!(
            read_journal(&fixture)["future_key"],
            label,
            "journal intact"
        );
        assert_eq!(fixture.session(), first);
        assert!(
            record(&fixture)["headless"].get("takeover").is_none(),
            "{label} left no mark"
        );
    }

    // A socket refusing status in `switching` is named, never read as no
    // wrapper and then held or stopped, and it leaves no mark.
    write_journal(&fixture, &crafted(&fixture, "switching", "mechanical"));
    let socket = fixture.registry.join("agents/to-turn/control.sock");
    let (done, server) = status_server(&socket, json!({"ok": false, "error": "no wrapper here"}));
    refused(
        &fixture,
        &["turnover", "to-turn"],
        "refused status: no wrapper here",
    );
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    server.join().unwrap();
    fs::remove_file(&socket).unwrap();
    assert_eq!(fixture.session(), first);
    assert!(record(&fixture)["headless"].get("takeover").is_none());

    write_journal(&fixture, &crafted(&fixture, "captured", "mechanical"));
    let mut drifted = record(&fixture);
    drifted["headless"]["session"] = json!(DRIFTED);
    write_record(&fixture, &drifted);
    refused(
        &fixture,
        &["turnover", "to-turn"],
        "not the session its captured",
    );
    drifted["headless"]["session"] = json!(first);
    drifted["paused"] = json!(true);
    write_record(&fixture, &drifted);
    refused(&fixture, &["turnover", "to-turn"], "is paused");
    assert!(journal_path(&fixture).exists());
    drifted["paused"] = json!(false);
    write_record(&fixture, &drifted);

    // A legacy journal with no identifier finds the waiting request by its
    // exact nonce, records it, and queues no second request.
    let mut legacy = crafted(&fixture, "asking", "agent");
    legacy.as_object_mut().unwrap().remove("request_id");
    write_journal(&fixture, &legacy);
    let generated = "00000000000000000001-4242";
    private(
        &queue_file(&fixture, "inbox.v2", generated),
        format!(
            "{}\n",
            json!({
                "id": generated,
                "text": format!("Write ONE self-contained handoff\n<!-- agentctl-turnover {NONCE} -->"),
                "queued_at": 1.5,
            })
        )
        .as_bytes(),
    );
    let late = fixture.agentctl(&["turnover", "to-turn", "--handoff-timeout", "1"]);
    assert_eq!(late.status.code(), Some(75), "{late:?}");
    assert_eq!(read_journal(&fixture)["request_id"], generated);
    assert!(!queue_file(&fixture, "inbox.v2", &format!("turnover-request-{NONCE}")).exists());
    let aborted = fixture.json(&["turnover", "to-turn", "--abort"]);
    assert_eq!(aborted["aborted"], true);
    assert!(queue_file(&fixture, "cancelled", generated).exists());
}

#[test]
fn the_mark_stands_through_a_cancelled_prompt_and_a_wrong_session_wrapper() {
    // #3041: switching cleared the fence before feeding, any prompt state
    // suppressed queueing, and a live old-session wrapper satisfied the
    // start. The mark and journal stand through both refusals, and the
    // honest feeding then reads the handoff first.
    let Some(fixture) = Fixture::new() else {
        eprintln!("python3 not installed; skipping");
        return;
    };
    start_no_launch(&fixture);
    let first = fixture.session();
    private(
        &fixture.registry.join(".lineage/to-turn/handoffs/3.md"),
        b"the handoff\n",
    );
    // A normal `starting`, whose mark is legitimately gone: a cancelled
    // prompt is refused without fencing it again.
    let journal = crafted(&fixture, "starting", "mechanical");
    write_journal(&fixture, &journal);
    let mut switched = record(&fixture);
    switched["headless"]["session"] = json!(FRESH);
    write_record(&fixture, &switched);
    let prompt = format!("turnover-{NONCE}");
    let cancelled = queue_file(&fixture, "cancelled", &prompt);
    private(
        &cancelled,
        format!(
            "{}\n",
            json!({"id": prompt, "text": "set aside", "queued_at": 1.5})
        )
        .as_bytes(),
    );
    refused(
        &fixture,
        &["turnover", "to-turn"],
        "was cancelled; the turnover journal is left intact",
    );
    assert_eq!(read_journal(&fixture)["phase"], "starting");
    assert!(
        record(&fixture)["headless"].get("takeover").is_none(),
        "no new mark from a refusal"
    );

    // Captured from the old session, switched under this turnover's mark.
    let mut journal = crafted(&fixture, "feeding", "mechanical");
    journal["old_session"] = json!(first);
    write_journal(&fixture, &journal);
    switched["headless"]["takeover"] = json!({
        "schema": "agentctl-headless-takeover/v1",
        "token": NONCE,
        "state": "turnover",
        "purpose": "turnover",
        "since": 1.5,
        "systemd_unit": null,
    });
    write_record(&fixture, &switched);
    refused(
        &fixture,
        &["turnover", "to-turn"],
        "was cancelled; the turnover journal is left intact",
    );
    assert_eq!(read_journal(&fixture)["phase"], "feeding");
    assert_eq!(
        record(&fixture)["headless"]["takeover"]["token"],
        NONCE,
        "the fence stands"
    );
    fs::remove_file(&cancelled).unwrap();

    // Status answers from the old session: refused before queueing.
    let socket = fixture.registry.join("agents/to-turn/control.sock");
    let (done, server) = status_server(
        &socket,
        json!({
            "ok": true, "status": "idle", "busy": false, "current": null,
            "session": first, "wrapper_pid": std::process::id(),
        }),
    );
    refused(
        &fixture,
        &["turnover", "to-turn"],
        &format!("runs session {first}, not {FRESH}"),
    );
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    server.join().unwrap();
    fs::remove_file(&socket).unwrap();
    assert!(!queue_file(&fixture, "inbox.v2", &prompt).exists());
    assert_eq!(record(&fixture)["headless"]["takeover"]["token"], NONCE);

    let turned = fixture.json(&["turnover", "to-turn", "--wait", "60"]);
    assert_eq!(turned["turned_over"], true, "{turned:#}");
    assert_eq!(turned["new_session"], FRESH);
    assert!(record(&fixture)["headless"].get("takeover").is_none());
    fixture.wait_for("the fresh session's handoff", || {
        !first_input_of(&fixture.inputs(), FRESH).is_empty()
    });
    let seen = first_input_of(&fixture.inputs(), FRESH);
    assert!(seen[0].contains("the handoff"), "{}", seen[0]);
    assert!(
        seen[0].contains(&format!("previous session ({first})")),
        "{}",
        seen[0]
    );
}

#[test]
fn a_standing_prompt_proves_by_the_journalled_words_not_a_fresh_render() {
    // Owner 358: the orientation renders once and journals before the
    // prompt queues. A manager and a settings file that both changed
    // between feeding and the rerun therefore can't refuse the
    // prompt this turnover already fed, and the successor reads the
    // words it was actually given.
    let Some(fixture) = Fixture::new() else {
        eprintln!("python3 not installed; skipping");
        return;
    };
    start_no_launch(&fixture);
    let first = fixture.session();
    private(
        &fixture.registry.join(".lineage/to-turn/handoffs/3.md"),
        b"the handoff\n",
    );
    let orientation = "You are to-turn, and you answer to old-lead through agentctl.\n\n\
        When you stop working on an assignment, open your reply with one of two words. \
        DONE: means the work is finished.\n\nRun agentctl orientation to read this again.";
    let mut journal = crafted(&fixture, "feeding", "mechanical");
    journal["old_session"] = json!(first);
    journal["orientation"] = json!(orientation);
    journal["new_session"] = json!(JOURNALLED);
    write_journal(&fixture, &journal);
    let mut switched = record(&fixture);
    switched["headless"]["session"] = json!(JOURNALLED);
    switched["headless"]["takeover"] = json!({
        "schema": "agentctl-headless-takeover/v1",
        "token": NONCE,
        "state": "turnover",
        "purpose": "turnover",
        "since": 1.5,
        "systemd_unit": null,
    });
    write_record(&fixture, &switched);
    let prompt = format!("turnover-{NONCE}");
    private(
        &queue_file(&fixture, "inbox.v2", &prompt),
        format!(
            "{}\n",
            json!({
                "id": prompt,
                "text": format!(
                    "[from agentctl-turnover via agentctl]\n{orientation}\n\n\
                     You are to-turn. You continue the work of this agent's previous \
                     session ({first}), which was turned over to you. Its handoff \
                     follows, and it is all you have of that session. Messages that \
                     were still waiting for it come after this one.\n\nthe handoff"
                ),
                "queued_at": 1.5,
                "delivery_attempts": 0,
                "from": "agentctl",
                "priority": "urgent",
                "deliver": "now",
                "not_after": null,
            })
        )
        .as_bytes(),
    );
    // Both changed under the standing prompt: the registry teaches
    // other words now, and no record answers to old-lead.
    fs::write(
        fixture.registry.join("settings.json"),
        r#"{"done_markers": ["FINISHED:", "STUCK:"]}"#,
    )
    .unwrap();
    let turned = fixture.json(&["turnover", "to-turn", "--wait", "60"]);
    assert_eq!(turned["turned_over"], true, "{turned:#}");
    fixture.wait_for("the fresh session's handoff", || {
        !first_input_of(&fixture.inputs(), JOURNALLED).is_empty()
    });
    let seen = first_input_of(&fixture.inputs(), JOURNALLED);
    assert!(seen[0].contains("answer to old-lead"), "{}", seen[0]);
    assert!(!seen[0].contains("FINISHED:"), "{}", seen[0]);
}
