//! Presentation repair and its shared Herdr tab proof
//! (#3044 worker-repair-registry-parity).
//!
//! `HERDR_BIN` and `PATH` are process-wide, so this binary has one
//! sequential test. Each case still gets its own base, fake proc
//! records, environment and stateful fake Herdr and tmux programs.
//! The fakes log argv tab-separated, with tabs, newlines and
//! backslashes inside an argument escaped, so exact calls can be
//! read back. Runner pids exist only in the fake proc tree; the
//! down cases use dead runners, so no real process is signalled.

#![cfg(target_os = "linux")]

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::time::Duration;

use agentctl::foreign::lifecycle::{
    bring_down_agent_at, gc_at, now_iso, recreate_window_at, require_live_agent_at,
    status_snapshot_at, window_exists, RecreateWindowResult,
};
use agentctl::foreign::ownership::ForeignOwnershipError;
use agentctl::foreign::registry::{read_registry_at, AgentRecord};
use serde_json::{json, Value};

const CREATED: &str = "2026-01-01T00:00:00Z";
const BOOT: &str = "123e4567-e89b-42d3-a456-426614174000";
const PID: i64 = 2_147_483_646;
const PANE_PID: i64 = 2_147_483_645;
const OTHER_PID: i64 = 2_147_483_640;

/// One stateful fake, installed under both backend names. Its JSON
/// config names tab outcomes, workspaces, created ids, tmux windows
/// and panes, and injected rename or break failures. Herdr pane run
/// and tab close answer with empty stdout, as the real actions may.
/// A tmux break or launch records the new window, so a later proof
/// observes the state the earlier call made.
const FAKE_BACKEND: &str = r#"#!/usr/bin/python3
import json, sys, time
from pathlib import Path

here = Path(__file__).parent
name = Path(__file__).name
args = sys.argv[1:]
def escape(value):
    return value.replace("\\", "\\\\").replace("\t", "\\t").replace("\n", "\\n")
with open(here / (name + ".log"), "a") as log:
    log.write("\t".join(escape(arg) for arg in args) + "\n")
config_path = here / "fake.json"
cfg = json.loads(config_path.read_text())
def save():
    config_path.write_text(json.dumps(cfg))
def result(value):
    print(json.dumps({"result": value}))
def fail(message):
    sys.stderr.write(message + "\n")
    raise SystemExit(1)
def after(flag):
    return args[args.index(flag) + 1]
def session(target):
    return target.removeprefix("=").removesuffix(":")

if name == "herdr":
    if args[:2] == ["tab", "get"]:
        outcome = cfg.get("tabs", {}).get(args[2], "missing")
        if outcome == "present":
            result({"tab": {"tab_id": args[2]}})
        elif outcome == "missing":
            fail("tab_not_found")
        elif outcome == "empty":
            pass
        elif outcome == "invalid":
            print("not json")
        elif outcome == "timeout":
            time.sleep(5)
        else:
            fail(outcome)
    elif args[:2] == ["workspace", "get"]:
        label = cfg.get("workspaces", {}).get(args[2])
        if label is None:
            fail("workspace_not_found")
        result({"workspace": {"workspace_id": args[2], "label": label}})
    elif args[:2] == ["workspace", "list"]:
        result({"workspaces": cfg.get("workspace_list", [])})
    elif args[:2] == ["workspace", "create"]:
        result({"workspace": {"workspace_id": cfg["created_workspace"]}})
    elif args[:2] == ["tab", "create"]:
        result({"tab": {"tab_id": cfg["created_tab"]},
                "root_pane": {"pane_id": cfg["created_pane"]}})
    elif args[:2] in (["pane", "run"], ["tab", "close"]):
        pass
    elif args[:2] == ["tab", "rename"]:
        if cfg.get("rename_error"):
            fail(cfg["rename_error"])
        result({})
    elif args[:2] == ["pane", "process-info"]:
        processes = cfg.get("pane_processes", {}).get(after("--pane"), [])
        result({"process_info": {"foreground_processes": processes}})
    elif args[:2] == ["agent", "get"]:
        result({"agent": {"agent_status": "idle"}})
    else:
        sys.stderr.write("fake herdr: unsupported %r\n" % (args,))
        raise SystemExit(2)
else:
    windows = cfg.setdefault("tmux_windows", {})
    def add_window(sess, window):
        if window not in windows.setdefault(sess, []):
            windows[sess].append(window)
        save()
    if args[0] == "list-windows":
        sess = session(after("-t"))
        if sess not in windows:
            fail("no such session")
        for window in windows[sess]:
            print(window)
    elif args[0] == "list-panes":
        for pane, pid in cfg.get("tmux_panes", []):
            print("%s\t%s" % (pane, pid))
    elif args[0] == "has-session":
        if session(after("-t")) not in windows:
            fail("no such session")
    elif args[0] == "break-pane":
        if cfg.get("break_error"):
            fail(cfg["break_error"])
        add_window(session(after("-t")), after("-n"))
    elif args[0] == "new-window":
        add_window(session(after("-t")), after("-n"))
    elif args[0] == "new-session":
        add_window(after("-s"), after("-n"))
    elif args[0] == "kill-window":
        pass
    else:
        sys.stderr.write("fake tmux: unsupported %r\n" % (args,))
        raise SystemExit(2)
"#;

struct Case {
    root: PathBuf,
    base: PathBuf,
    proc_root: PathBuf,
    bin: PathBuf,
    config: Value,
}

impl Case {
    fn new(label: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("agentctl-repair-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let case = Self {
            base: root.join("base"),
            proc_root: root.join("proc"),
            bin: root.join("bin"),
            root,
            config: json!({
                "tabs": {},
                "workspaces": {"w1": "subagents"},
                "workspace_list": [],
                "created_workspace": "w9",
                "created_tab": "w1:t9",
                "created_pane": "w1:p9",
                "pane_processes": {},
                "tmux_windows": {},
                "tmux_panes": [],
            }),
        };
        std::fs::create_dir_all(&case.base).unwrap();
        std::fs::create_dir_all(&case.bin).unwrap();
        let boot = case.proc_root.join("sys/kernel/random/boot_id");
        std::fs::create_dir_all(boot.parent().unwrap()).unwrap();
        std::fs::write(boot, format!("{BOOT}\n")).unwrap();
        for name in ["herdr", "tmux"] {
            let path = case.bin.join(name);
            std::fs::write(&path, FAKE_BACKEND).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        case.write_config();
        // Process-wide, hence the single sequential test. PATH holds
        // only this case's fakes, so a backend call cannot reach a
        // real tmux by falling through.
        std::env::set_var("HERDR_BIN", case.bin.join("herdr"));
        std::env::set_var("PATH", &case.bin);
        for name in [
            "SUBAGENTS_HERDR_WORKSPACE",
            "SUBAGENTS_TMUX_SESSION",
            "CODEX_BIN",
        ] {
            std::env::remove_var(name);
        }
        // A fake interpreter start under load is not a tab outcome;
        // the timeout case sets its own shorter bound.
        std::env::set_var("SUBAGENTS_HERDR_TIMEOUT", "10");
        case
    }

    fn write_config(&self) {
        std::fs::write(
            self.bin.join("fake.json"),
            serde_json::to_string(&self.config).unwrap(),
        )
        .unwrap();
    }

    fn set(&mut self, key: &str, value: Value) {
        self.config[key] = value;
        self.write_config();
    }

    fn tabs(&mut self, tabs: Value) {
        self.set("tabs", tabs);
    }

    fn write_registry(&self, rows: &[Value]) {
        std::fs::write(
            self.base.join("registry.json"),
            serde_json::to_string(rows).unwrap(),
        )
        .unwrap();
    }

    fn registry_bytes(&self) -> Vec<u8> {
        std::fs::read(self.base.join("registry.json")).unwrap()
    }

    fn rows(&self) -> Vec<Value> {
        serde_json::from_slice(&self.registry_bytes()).unwrap()
    }

    fn named(&self, name: &str) -> Value {
        self.rows()
            .into_iter()
            .find(|row| row["name"] == name)
            .unwrap_or_else(|| panic!("no registry row for {name}"))
    }

    fn calls(&self, backend: &str) -> Vec<Vec<String>> {
        let Ok(text) = std::fs::read_to_string(self.bin.join(format!("{backend}.log"))) else {
            return Vec::new();
        };
        text.lines()
            .map(|line| line.split('\t').map(unescape).collect())
            .collect()
    }

    fn herdr_calls(&self) -> Vec<Vec<String>> {
        self.calls("herdr")
    }

    fn tmux_calls(&self) -> Vec<Vec<String>> {
        self.calls("tmux")
    }

    fn events(&self) -> Vec<Value> {
        let Ok(text) = std::fs::read_to_string(self.base.join("state/events.jsonl")) else {
            return Vec::new();
        };
        text.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// One fake `/proc/<pid>/stat`: state, ppid, group and session,
    /// then filler to starttime at field 22.
    fn proc(&self, pid: i64, ppid: i64, start: &str) {
        let dir = self.proc_root.join(pid.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("stat"),
            format!(
                "{pid} (fake) S {ppid} {pid} {pid}{} {start}\n",
                " 0".repeat(15)
            ),
        )
        .unwrap();
    }

    fn live(&self) {
        self.proc(PID, 1, "555");
    }

    fn state_file(&self, name: &str, file: &str, contents: &str) {
        let path = self.base.join("state").join(name).join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn backend(&self, contents: &str) {
        std::fs::write(self.base.join("backend.json"), contents).unwrap();
    }

    fn configured_workspace(&self) {
        self.backend(r#"{"herdr_workspace_id":"w1","default_backend":"herdr"}"#);
    }

    fn transcript_command(&self, name: &str, pid: i64) -> String {
        let transcript = shell_quote(
            &self
                .base
                .join("state")
                .join(name)
                .join("transcript.log")
                .display()
                .to_string(),
        );
        format!(
            "echo '[subagents] presentation view for live runner pid {pid}'; \
             echo '[subagents] input still goes through inbox/MCP, not this pane'; \
             touch {transcript}; tail -n +1 -F {transcript}"
        )
    }

    fn recreate(&self, name: &str) -> Result<RecreateWindowResult, ForeignOwnershipError> {
        recreate_window_at(&self.base, &self.proc_root, name)
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        // The read-only case restores its base itself; this also
        // covers a panic between chmod and that restore.
        let _ = std::fs::set_permissions(&self.base, std::fs::Permissions::from_mode(0o755));
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn unescape(field: &str) -> String {
    let mut out = String::new();
    let mut chars = field.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"@%_+=:,./-".contains(&byte))
    {
        return value.to_string();
    }
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| part.to_string()).collect()
}

fn row(name: &str) -> Value {
    json!({
        "name": name, "harness": "codex", "backend": "herdr",
        "tmux_target": "w1:t1", "cwd": "/work", "model": null,
        "session_id": format!("{name}-session"), "status": "idle",
        "runner_pid": PID, "runner_started_at": "555", "next_seq": 1,
        "created_at": CREATED, "last_turn_at": null, "mode": "headless",
        "presentation_pane": null, "codex_bypass_permissions": false,
        "harness_args": [],
    })
}

/// A row an old writer left, as in the #3038 worker-reset-registry-parity
/// fixtures: no backend,
/// mode, pane, permission policy, harness arguments or runner start.
fn old_row(name: &str, target: &str) -> Value {
    let mut row = row(name);
    row["tmux_target"] = json!(target);
    for field in [
        "backend",
        "mode",
        "presentation_pane",
        "codex_bypass_permissions",
        "harness_args",
        "runner_started_at",
    ] {
        row.as_object_mut().unwrap().remove(field);
    }
    row
}

fn tmux_row(target: &str) -> Value {
    let mut worker = row("worker");
    worker["backend"] = json!("tmux");
    worker["tmux_target"] = json!(target);
    worker
}

fn plant_presentation(case: &Case, name: &str, target: &str, pane: &str) {
    case.state_file(
        name,
        "presentation.json",
        &serde_json::to_string(&json!({
            "name": name, "created_at": CREATED, "backend": "herdr",
            "tmux_target": target, "mode": "tui", "presentation_pane": pane,
        }))
        .unwrap(),
    );
}

fn live_case(label: &str, rows: &[Value]) -> Case {
    let case = Case::new(label);
    case.live();
    case.write_registry(rows);
    case
}

/// A live worker whose configured workspace `w1` still answers.
fn configured_case(label: &str, rows: &[Value], tabs: Value) -> Case {
    let mut case = live_case(label, rows);
    case.configured_workspace();
    case.tabs(tabs);
    case
}

fn assert_no_calls(case: &Case) {
    assert_eq!(case.herdr_calls(), Vec::<Vec<String>>::new(), "herdr calls");
    assert_eq!(case.tmux_calls(), Vec::<Vec<String>>::new(), "tmux calls");
}

fn assert_restored(case: &Case, preview: &str) {
    let events = case.events();
    assert_eq!(events.len(), 1, "events: {events:?}");
    assert_eq!(events[0]["type"], "presentation_restored");
    assert_eq!(events[0]["name"], "worker");
    assert_eq!(events[0]["preview"], preview);
    assert!(events[0].get("seq").is_none(), "event: {}", events[0]);
    assert!(events[0].get("rc").is_none(), "event: {}", events[0]);
}

fn list_windows(session: &str) -> Vec<String> {
    argv(&[
        "list-windows",
        "-t",
        &format!("={session}"),
        "-F",
        "#{window_name}",
    ])
}

fn list_panes() -> Vec<String> {
    argv(&["list-panes", "-a", "-F", "#{pane_id}\t#{pane_pid}"])
}

fn present_status_and_grace() {
    // A proved Herdr tab is already present: no pane, launch, save
    // or event, and the tab proof is the only backend call.
    let mut case = live_case("present", &[row("worker")]);
    case.tabs(json!({"w1:t1": "present"}));
    let before = case.registry_bytes();
    assert_eq!(
        case.recreate("worker").unwrap(),
        RecreateWindowResult {
            name: "worker".to_string(),
            mode: "already_present".to_string(),
            backend: "herdr".to_string(),
            tmux_target: "w1:t1".to_string(),
            pane_id: None,
            window_alive: true,
        }
    );
    assert_eq!(case.herdr_calls(), [argv(&["tab", "get", "w1:t1"])]);
    assert!(case.tmux_calls().is_empty());
    assert_eq!(case.registry_bytes(), before, "no save");
    assert!(case.events().is_empty(), "no event");

    // Status without GC shows that tab alive, not degraded.
    let mut case = live_case("status-present", &[row("worker")]);
    case.tabs(json!({"w1:t1": "present"}));
    let status = status_snapshot_at(&case.base, &case.proc_root, Some("worker"), false).unwrap();
    assert!(status.gc_notes.is_empty());
    assert_eq!(status.agents.len(), 1);
    assert!(status.agents[0].window_alive);
    assert!(status.agents[0].runner_alive);
    assert!(!status.agents[0].presentation_degraded);
    assert_eq!(case.herdr_calls(), [argv(&["tab", "get", "w1:t1"])]);

    // A runner still starting is live when its tab is proved.
    let mut starting = row("worker");
    starting["runner_pid"] = Value::Null;
    starting["runner_started_at"] = Value::Null;
    starting["created_at"] = json!(now_iso());
    let mut case = Case::new("startup-grace");
    case.write_registry(&[starting]);
    case.tabs(json!({"w1:t1": "present"}));
    let record = require_live_agent_at(&case.base, &case.proc_root, "worker").unwrap();
    assert_eq!(record.name, "worker");
    assert_eq!(record.runner_pid, None);
    assert_eq!(case.herdr_calls(), [argv(&["tab", "get", "w1:t1"])]);

    // An empty target is absent without a call. Any non-tmux
    // backend with a target gets the Herdr proof, present or not.
    let mut case = Case::new("window-exists");
    case.tabs(json!({"w1:t1": "present", "w1:t2": "missing"}));
    let empty = AgentRecord {
        backend: "herdr".to_string(),
        ..AgentRecord::default()
    };
    assert!(!window_exists(&case.proc_root, &empty).unwrap());
    assert_no_calls(&case);
    for (target, expected) in [("w1:t1", true), ("w1:t2", false)] {
        let record = AgentRecord {
            backend: "future".to_string(),
            tmux_target: target.to_string(),
            ..AgentRecord::default()
        };
        assert_eq!(
            window_exists(&case.proc_root, &record).unwrap(),
            expected,
            "{target}"
        );
    }
    assert_eq!(
        case.herdr_calls(),
        [
            argv(&["tab", "get", "w1:t1"]),
            argv(&["tab", "get", "w1:t2"])
        ]
    );
}

fn herdr_transcript() {
    // A missing tab in the configured workspace becomes the exact
    // transcript view: both notices, touch, and tail from line one.
    // The fake pane run prints nothing, so its empty success is the
    // action answer. The new target is saved, the event carries the
    // bounded preview alone, and the final tab get proves it.
    let case = configured_case(
        "missing-herdr",
        &[row("worker")],
        json!({"w1:t1": "missing", "w1:t9": "present"}),
    );
    case.state_file("worker", "last-message.txt", "hello\n  repaired world\n");
    let command = case.transcript_command("worker", PID);
    let pane_command = format!("/bin/bash -lc {}", shell_quote(&command));
    let result = case.recreate("worker").unwrap();
    assert_eq!(result.mode, "transcript_view");
    assert_eq!(result.backend, "herdr");
    assert_eq!(result.tmux_target, "w1:t9");
    assert_eq!(result.pane_id, None);
    assert!(result.window_alive);
    assert_eq!(
        case.herdr_calls(),
        [
            argv(&["tab", "get", "w1:t1"]),
            argv(&["workspace", "get", "w1"]),
            argv(&[
                "tab",
                "create",
                "--workspace",
                "w1",
                "--cwd",
                "/work",
                "--label",
                "subagent",
                "--no-focus",
            ]),
            argv(&["pane", "run", "w1:p9", &pane_command]),
            argv(&["tab", "rename", "w1:t9", "worker"]),
            argv(&["tab", "get", "w1:t9"]),
        ]
    );
    assert!(case.tmux_calls().is_empty());
    assert_eq!(case.named("worker")["tmux_target"], "w1:t9");
    assert_eq!(case.named("worker")["session_id"], "worker-session");
    assert_restored(&case, "hello repaired world");

    // The final proof can answer false. Repair still reports the
    // saved transcript view and its event, without inventing life.
    let case = configured_case(
        "final-proof-false",
        &[row("worker")],
        json!({"w1:t1": "missing", "w1:t9": "missing"}),
    );
    let result = case.recreate("worker").unwrap();
    assert_eq!(result.mode, "transcript_view");
    assert_eq!(result.tmux_target, "w1:t9");
    assert_eq!(result.pane_id, None);
    assert!(!result.window_alive);
    assert_eq!(
        case.herdr_calls().last(),
        Some(&argv(&["tab", "get", "w1:t9"])),
        "final proof"
    );
    assert_eq!(case.named("worker")["tmux_target"], "w1:t9");
    assert_restored(&case, "");
}

fn tab_probe_errors() {
    // Only canonical not-found text is absent, covered above. An API
    // error, wording that merely says no such tab, an empty read,
    // invalid JSON and a timeout all propagate unwrapped.
    for (label, outcome, code, message) in [
        (
            "boom",
            "boom",
            "herdr_api_failed",
            "herdr tab get w1:t1 failed: boom",
        ),
        (
            "no-such",
            "no such tab",
            "herdr_api_failed",
            "herdr tab get w1:t1 failed: no such tab",
        ),
        (
            "empty",
            "empty",
            "herdr_api_invalid",
            "herdr tab get w1:t1 returned invalid API JSON: ",
        ),
        (
            "invalid",
            "invalid",
            "herdr_api_invalid",
            "herdr tab get w1:t1 returned invalid API JSON: not json",
        ),
        (
            "timeout",
            "timeout",
            "herdr_unavailable",
            "Herdr probe tab get w1:t1 failed within 2s",
        ),
    ] {
        let mut case = live_case(&format!("tab-{label}"), &[row("worker")]);
        case.tabs(json!({"w1:t1": outcome}));
        if label == "timeout" {
            std::env::set_var("SUBAGENTS_HERDR_TIMEOUT", "2");
        }
        let before = case.registry_bytes();
        let error = case.recreate("worker").unwrap_err();
        assert_eq!(error.code, code, "{label}: {error}");
        assert_eq!(error.message, message, "{label}");
        assert_eq!(
            case.herdr_calls(),
            [argv(&["tab", "get", "w1:t1"])],
            "{label}"
        );
        assert!(case.tmux_calls().is_empty(), "{label}");
        assert_eq!(case.registry_bytes(), before, "{label}");
        assert!(case.events().is_empty(), "{label}");
    }
}

fn guards() {
    // Dead, reused and pid-less runners refuse before a backend
    // call. No pid is named None, as in the other edition.
    for (label, pid) in [
        ("dead", PID.to_string()),
        ("reused", PID.to_string()),
        ("no-pid", "None".to_string()),
    ] {
        let mut worker = row("worker");
        if label == "no-pid" {
            worker["runner_pid"] = Value::Null;
            worker["runner_started_at"] = Value::Null;
        }
        let case = Case::new(label);
        case.write_registry(&[worker]);
        if label == "reused" {
            case.proc(PID, 1, "999");
        }
        let before = case.registry_bytes();
        let error = case.recreate("worker").unwrap_err();
        assert_eq!(error.code, "dead_runner", "{label}: {error}");
        assert_eq!(
            error.message,
            format!("agent 'worker' runner pid {pid} is not alive or was reused"),
            "{label}"
        );
        assert_no_calls(&case);
        assert_eq!(case.registry_bytes(), before, "{label}");
        assert!(case.events().is_empty(), "{label}");
    }

    // An explicit TUI refuses unchanged, with no probe.
    let mut tui = row("worker");
    tui["mode"] = json!("tui");
    tui["presentation_pane"] = json!("w1:p1");
    let case = Case::new("explicit-tui");
    case.write_registry(&[tui]);
    let before = case.registry_bytes();
    let error = case.recreate("worker").unwrap_err();
    assert_eq!(error.code, "tui_recreate_unsupported", "{error}");
    assert_eq!(
        error.message,
        "recreating an interactive TUI would lose its visible conversation; \
         inspect or restore its Herdr tab manually"
    );
    assert_no_calls(&case);
    assert_eq!(case.registry_bytes(), before);
    assert!(case.events().is_empty());

    // A stripped TUI is the canonical reader's row, republished
    // whole from its sidecar, and then refused. It never becomes a
    // headless row that a later load cannot recover the pane from.
    let case = Case::new("stripped-tui");
    case.write_registry(&[old_row("worker", "w1:t1")]);
    plant_presentation(&case, "worker", "w1:t1", "w1:p1");
    let error = case.recreate("worker").unwrap_err();
    assert_eq!(error.code, "tui_recreate_unsupported", "{error}");
    assert_no_calls(&case);
    assert!(case.events().is_empty());
    assert_eq!(
        case.rows(),
        [json!({
            "name": "worker", "harness": "codex", "backend": "herdr",
            "tmux_target": "w1:t1", "cwd": "/work", "model": null,
            "session_id": "worker-session", "status": "idle",
            "runner_pid": PID, "runner_started_at": null, "next_seq": 1,
            "created_at": CREATED, "last_turn_at": null, "mode": "tui",
            "presentation_pane": "w1:p1", "codex_bypass_permissions": true,
            "harness_args": [],
        })]
    );
    assert!(case.base.join("state/worker/presentation.json").is_file());

    // An unrelated row the canonical reader refuses stops repair.
    let case = live_case(
        "unrelated-invalid",
        &[row("worker"), json!({"name": "other"})],
    );
    let before = case.registry_bytes();
    let error = case.recreate("worker").unwrap_err();
    assert_eq!(error.code, "registry_invalid", "{error}");
    assert!(
        error
            .message
            .contains("registry row for 'other' missing keys"),
        "{error}"
    );
    assert_no_calls(&case);
    assert_eq!(case.registry_bytes(), before);
    assert!(case.events().is_empty());
}

fn old_and_duplicate_rows() {
    // A genuinely old headless row keeps the backend its tab id
    // proves and the historical permission policy, true. An
    // unrelated old row is not rewritten into a new policy either.
    let case = configured_case(
        "old-policy",
        &[old_row("worker", "w1:t1"), old_row("other", "w2:t2")],
        json!({"w1:t1": "missing", "w1:t9": "present"}),
    );
    let result = case.recreate("worker").unwrap();
    assert_eq!(result.mode, "transcript_view");
    assert_eq!(result.backend, "herdr");
    for (name, target) in [("worker", "w1:t9"), ("other", "w2:t2")] {
        let saved = case.named(name);
        assert_eq!(saved["backend"], "herdr", "{name}");
        assert_eq!(saved["mode"], "headless", "{name}");
        assert_eq!(saved["codex_bypass_permissions"], true, "{name}");
        assert_eq!(saved["tmux_target"], target, "{name}");
        assert_eq!(saved["session_id"], format!("{name}-session"), "{name}");
        let policy: Value = serde_json::from_slice(
            &std::fs::read(case.base.join("state").join(name).join("permissions.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(policy["codex_bypass_permissions"], true, "{name}");
    }

    // The last duplicate row is the effective one, and the boot
    // identity stays in its sidecar. The first row's tab is present,
    // so only the last row can take the transcript path.
    let mut last = row("worker");
    last["tmux_target"] = json!("w1:t2");
    last["session_id"] = json!("last-session");
    last["next_seq"] = json!(7);
    let case = configured_case(
        "duplicate-boot",
        &[row("worker"), last],
        json!({"w1:t1": "present", "w1:t2": "missing", "w1:t9": "present"}),
    );
    case.state_file(
        "worker",
        "runner-identity.json",
        &serde_json::to_string(&json!({
            "schema": "agentctl-headless-runner/v1", "name": "worker",
            "created_at": CREATED, "runner_pid": PID,
            "runner_started_at": "555", "runner_boot_id": BOOT,
        }))
        .unwrap(),
    );
    let result = case.recreate("worker").unwrap();
    assert_eq!(result.mode, "transcript_view");
    assert_eq!(case.herdr_calls()[0], argv(&["tab", "get", "w1:t2"]));
    assert_eq!(case.rows().len(), 1);
    assert_eq!(case.named("worker")["session_id"], "last-session");
    assert_eq!(case.named("worker")["next_seq"], 7);
    assert_eq!(case.named("worker")["tmux_target"], "w1:t9");
    let text = std::fs::read_to_string(case.base.join("registry.json")).unwrap();
    assert!(
        !text.contains("runner_boot_id") && !text.contains(BOOT),
        "boot identity leaked into the registry: {text}"
    );
    let sidecar: Value = serde_json::from_slice(
        &std::fs::read(case.base.join("state/worker/runner-identity.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(sidecar["runner_boot_id"], BOOT);
    assert_eq!(
        read_registry_at(&case.base).unwrap()["worker"]
            .runner_boot_id
            .as_deref(),
        Some(BOOT),
        "the sidecar boot identity reads back"
    );
}

fn backend_config_and_workspace() {
    // A corrupt or non-object backend.json refuses unchanged. It is
    // a transcript launch error, so repair wraps it.
    for (label, contents, detail) in [
        ("corrupt", "{corrupt", "is not valid JSON"),
        ("non-object", "[]", "must contain a JSON object"),
    ] {
        let mut case = live_case(&format!("backend-{label}"), &[row("worker")]);
        case.tabs(json!({"w1:t1": "missing"}));
        case.backend(contents);
        let before = case.registry_bytes();
        let error = case.recreate("worker").unwrap_err();
        assert_eq!(
            error.code, "presentation_recreate_failed",
            "{label}: {error}"
        );
        assert!(
            error.message.starts_with(
                "failed to create transcript-view window for 'worker': backend config "
            ) && error.message.contains(detail),
            "{label}: {error}"
        );
        assert_eq!(
            std::fs::read_to_string(case.base.join("backend.json")).unwrap(),
            contents,
            "{label}: backend.json unchanged"
        );
        assert_eq!(
            case.herdr_calls(),
            [argv(&["tab", "get", "w1:t1"])],
            "{label}"
        );
        assert_eq!(case.registry_bytes(), before, "{label}");
        assert!(case.events().is_empty(), "{label}");
    }

    // A custom workspace label rejects the listed subagents
    // workspace, creates its own, and remembers it beside the other
    // backend keys.
    let mut case = live_case("custom-workspace", &[row("worker")]);
    std::env::set_var("SUBAGENTS_HERDR_WORKSPACE", "custom-team");
    case.backend(r#"{"default_backend":"herdr","nested":{"keep":1}}"#);
    case.tabs(json!({"w1:t1": "missing", "wC:t9": "present"}));
    case.set(
        "workspace_list",
        json!([{"label": "subagents", "workspace_id": "wOld"}]),
    );
    case.set("created_workspace", json!("wC"));
    case.set("created_tab", json!("wC:t9"));
    case.set("created_pane", json!("wC:p9"));
    let command = case.transcript_command("worker", PID);
    let pane_command = format!("/bin/bash -lc {}", shell_quote(&command));
    let result = case.recreate("worker").unwrap();
    assert_eq!(result.tmux_target, "wC:t9");
    assert!(result.window_alive);
    assert_eq!(
        case.herdr_calls(),
        [
            argv(&["tab", "get", "w1:t1"]),
            argv(&["workspace", "list"]),
            argv(&[
                "workspace",
                "create",
                "--cwd",
                "/work",
                "--label",
                "custom-team",
                "--no-focus",
            ]),
            argv(&[
                "tab",
                "create",
                "--workspace",
                "wC",
                "--cwd",
                "/work",
                "--label",
                "subagent",
                "--no-focus",
            ]),
            argv(&["pane", "run", "wC:p9", &pane_command]),
            argv(&["tab", "rename", "wC:t9", "worker"]),
            argv(&["tab", "get", "wC:t9"]),
        ]
    );
    let saved: Value =
        serde_json::from_slice(&std::fs::read(case.base.join("backend.json")).unwrap()).unwrap();
    assert_eq!(
        saved,
        json!({
            "default_backend": "herdr", "nested": {"keep": 1},
            "herdr_workspace_id": "wC",
        })
    );
}

fn remember_error_and_rename_cleanup() {
    // Remembering a listed workspace reports its write error. The
    // registry lock already exists, so a read-only base still reads
    // the row and fails only when backend.json is written. Root can
    // write a read-only directory, so that user cannot make the case.
    // SAFETY: geteuid takes no arguments and only reads process state.
    if unsafe { libc::geteuid() } != 0 {
        let mut case = live_case("remember-readonly", &[row("worker")]);
        case.tabs(json!({"w1:t1": "missing"}));
        case.set(
            "workspace_list",
            json!([{"label": "subagents", "workspace_id": "w1"}]),
        );
        std::fs::write(case.base.join(".registry.lock"), "").unwrap();
        let before = case.registry_bytes();
        std::fs::set_permissions(&case.base, std::fs::Permissions::from_mode(0o555)).unwrap();
        let outcome = case.recreate("worker");
        std::fs::set_permissions(&case.base, std::fs::Permissions::from_mode(0o755)).unwrap();
        let error = outcome.unwrap_err();
        assert_eq!(error.code, "presentation_recreate_failed", "{error}");
        assert!(
            error.message.contains("cannot write backend config")
                && error
                    .message
                    .contains(&case.base.join("backend.json").display().to_string()),
            "{error}"
        );
        assert_eq!(
            case.herdr_calls(),
            [argv(&["tab", "get", "w1:t1"]), argv(&["workspace", "list"])]
        );
        assert!(!case.base.join("backend.json").exists());
        assert_eq!(case.registry_bytes(), before);
        assert!(case.events().is_empty());
    }

    // A rename failure closes the tab it just made, after proving it
    // is still there. Repair wraps the launch error and writes no
    // event or registry save.
    let mut case = configured_case(
        "rename-cleanup",
        &[row("worker")],
        json!({"w1:t1": "missing", "w1:t9": "present"}),
    );
    case.set("rename_error", json!("rename boom"));
    let before = case.registry_bytes();
    let command = case.transcript_command("worker", PID);
    let pane_command = format!("/bin/bash -lc {}", shell_quote(&command));
    let error = case.recreate("worker").unwrap_err();
    assert_eq!(error.code, "presentation_recreate_failed", "{error}");
    assert_eq!(
        error.message,
        "failed to create transcript-view window for 'worker': \
         herdr tab rename w1:t9 worker failed: rename boom"
    );
    assert_eq!(
        case.herdr_calls(),
        [
            argv(&["tab", "get", "w1:t1"]),
            argv(&["workspace", "get", "w1"]),
            argv(&[
                "tab",
                "create",
                "--workspace",
                "w1",
                "--cwd",
                "/work",
                "--label",
                "subagent",
                "--no-focus",
            ]),
            argv(&["pane", "run", "w1:p9", &pane_command]),
            argv(&["tab", "rename", "w1:t9", "worker"]),
            argv(&["tab", "get", "w1:t9"]),
            argv(&["tab", "close", "w1:t9"]),
        ]
    );
    assert_eq!(case.registry_bytes(), before);
    assert!(case.events().is_empty());
}

/// A live tmux runner below a displaced pane process, with no
/// recorded window in its session.
fn displaced_pane_case(label: &str, target: &str) -> Case {
    let mut case = Case::new(label);
    case.proc(PANE_PID, 1, "111");
    case.proc(PID, PANE_PID, "555");
    case.write_registry(&[tmux_row(target)]);
    case.set("tmux_windows", json!({"sess": []}));
    case.set("tmux_panes", json!([["%7", PANE_PID]]));
    case
}

fn tmux_present_and_break() {
    // A present tmux window is already present, from its recorded
    // session, with no pane lookup, save or event.
    let mut case = live_case("tmux-present", &[tmux_row("sess:worker")]);
    case.set("tmux_windows", json!({"sess": ["other", "worker"]}));
    let before = case.registry_bytes();
    let result = case.recreate("worker").unwrap();
    assert_eq!(result.mode, "already_present");
    assert_eq!(result.backend, "tmux");
    assert_eq!(result.tmux_target, "sess:worker");
    assert_eq!(result.pane_id, None);
    assert!(result.window_alive);
    assert_eq!(case.tmux_calls(), [list_windows("sess")]);
    assert!(case.herdr_calls().is_empty());
    assert_eq!(case.registry_bytes(), before);
    assert!(case.events().is_empty());

    // A displaced live pane breaks into its own window. Only this
    // mode answers a pane, and the registry bytes do not change.
    let case = displaced_pane_case("tmux-break", "sess:worker");
    case.state_file("worker", "last-message.txt", "broken\n preview");
    let before = case.registry_bytes();
    let result = case.recreate("worker").unwrap();
    assert_eq!(result.mode, "break_pane");
    assert_eq!(result.tmux_target, "sess:worker");
    assert_eq!(result.pane_id.as_deref(), Some("%7"));
    assert!(result.window_alive);
    assert_eq!(
        case.tmux_calls(),
        [
            list_windows("sess"),
            list_panes(),
            argv(&[
                "break-pane",
                "-d",
                "-s",
                "%7",
                "-t",
                "=sess:",
                "-n",
                "worker",
            ]),
            list_windows("sess"),
        ]
    );
    assert!(case.herdr_calls().is_empty());
    assert_eq!(case.registry_bytes(), before, "no registry save");
    assert_restored(&case, "broken preview");

    // A break failure stays outside the transcript wrap, even
    // though both failures share the repair code.
    let mut case = displaced_pane_case("tmux-break-failure", "sess:worker");
    case.set("break_error", json!("break boom"));
    let before = case.registry_bytes();
    let error = case.recreate("worker").unwrap_err();
    assert_eq!(error.code, "presentation_recreate_failed", "{error}");
    assert_eq!(
        error.message,
        "failed to break pane %7 into window 'worker': break boom"
    );
    assert!(!error.message.contains("transcript-view"), "{error}");
    assert_eq!(
        case.tmux_calls(),
        [
            list_windows("sess"),
            list_panes(),
            argv(&[
                "break-pane",
                "-d",
                "-s",
                "%7",
                "-t",
                "=sess:",
                "-n",
                "worker",
            ]),
        ]
    );
    assert_eq!(case.registry_bytes(), before);
    assert!(case.events().is_empty());

    // An invalid target with a live pane is the break path's own
    // error, also unwrapped.
    let case = displaced_pane_case("tmux-invalid-pane", "bogus");
    let error = case.recreate("worker").unwrap_err();
    assert_eq!(error.code, "invalid_tmux_target", "{error}");
    assert_eq!(error.message, "invalid recorded tmux window target 'bogus'");
    assert_eq!(case.tmux_calls(), [list_panes()]);
    assert!(case.events().is_empty());
}

fn tmux_transcript_and_failures() {
    // With no displaced pane, an existing session gets a new window
    // running the exact transcript command, then a final proof.
    let mut case = live_case("tmux-transcript", &[tmux_row("sess:worker")]);
    case.set("tmux_windows", json!({"sess": []}));
    case.state_file("worker", "last-message.txt", "tmux preview");
    let command = case.transcript_command("worker", PID);
    let result = case.recreate("worker").unwrap();
    assert_eq!(result.mode, "transcript_view");
    assert_eq!(result.tmux_target, "sess:worker");
    assert_eq!(result.pane_id, None);
    assert!(result.window_alive);
    assert_eq!(
        case.tmux_calls(),
        [
            list_windows("sess"),
            list_panes(),
            argv(&["has-session", "-t", "=sess"]),
            argv(&[
                "new-window",
                "-t",
                "=sess:",
                "-n",
                "worker",
                "-c",
                "/work",
                "bash",
                "-lc",
                &command,
            ]),
            list_windows("sess"),
        ]
    );
    assert!(case.herdr_calls().is_empty());
    assert_eq!(case.named("worker")["tmux_target"], "sess:worker");
    assert_restored(&case, "tmux preview");

    // The same invalid target with no pane reaches transcript
    // launch, so that error is wrapped.
    let case = live_case("tmux-bogus-no-pane", &[tmux_row("bogus")]);
    let before = case.registry_bytes();
    let error = case.recreate("worker").unwrap_err();
    assert_eq!(error.code, "presentation_recreate_failed", "{error}");
    assert_eq!(
        error.message,
        "failed to create transcript-view window for 'worker': \
         invalid recorded tmux window target 'bogus'"
    );
    assert_eq!(case.tmux_calls(), [list_panes()]);
    assert_eq!(case.registry_bytes(), before);
    assert!(case.events().is_empty());

    // A missing tmux binary is a failed unchecked call, not success.
    // The checked launch therefore names new-session.
    let case = live_case("tmux-missing", &[tmux_row("sess:worker")]);
    let empty = case.root.join("empty-bin");
    std::fs::create_dir_all(&empty).unwrap();
    std::env::set_var("PATH", &empty);
    let before = case.registry_bytes();
    let error = case.recreate("worker").unwrap_err();
    assert_eq!(error.code, "presentation_recreate_failed", "{error}");
    assert!(
        error.message.starts_with(
            "failed to create transcript-view window for 'worker': \
             cannot run tmux new-session -d -s sess -n worker -c /work bash -lc "
        ),
        "{error}"
    );
    assert_no_calls(&case);
    assert_eq!(case.registry_bytes(), before);
    assert!(case.events().is_empty());
}

fn gc_probe_errors_and_reap() {
    // GC visits sorted names. A tab-probe error names and preserves
    // the first worker, then GC continues to a dead worker whose
    // present tab it closes before reaping and archiving it.
    let mut dead = row("b-dead");
    dead["tmux_target"] = json!("w1:t2");
    dead["runner_pid"] = json!(OTHER_PID);
    let mut case = Case::new("gc-sorted");
    case.write_registry(&[dead, row("a-error")]);
    case.tabs(json!({"w1:t1": "boom", "w1:t2": "present"}));
    case.state_file("a-error", "keep.txt", "keep");
    case.state_file("b-dead", "transcript.log", "gone");
    let notes = gc_at(&case.base, &case.proc_root).unwrap();
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert_eq!(
        notes[0],
        "a-error Herdr tab probe failed; preserving state: \
         herdr tab get w1:t1 failed: boom"
    );
    assert!(
        notes[1].starts_with(&format!(
            "reaped b-dead (runner pid {OTHER_PID} not alive or reused); \
             state archived to "
        )),
        "{notes:?}"
    );
    assert_eq!(
        case.herdr_calls(),
        [
            argv(&["workspace", "get", "w1"]),
            argv(&["tab", "get", "w1:t1"]),
            argv(&["tab", "get", "w1:t2"]),
            argv(&["tab", "close", "w1:t2"]),
        ]
    );
    assert_eq!(
        case.rows()
            .iter()
            .map(|row| row["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["a-error"]
    );
    assert!(case.base.join("state/a-error/keep.txt").is_file());
    assert!(!case.base.join("state/b-dead").exists());

    // A dead TUI pane takes the same tab proof. Its error preserves
    // the row and state for inspection.
    let mut tui = row("worker");
    tui["mode"] = json!("tui");
    tui["presentation_pane"] = json!("w1:p1");
    let mut case = Case::new("gc-dead-tui-error");
    case.write_registry(&[tui]);
    case.tabs(json!({"w1:t1": "boom"}));
    case.state_file("worker", "keep.txt", "keep");
    let notes = gc_at(&case.base, &case.proc_root).unwrap();
    assert_eq!(
        notes,
        ["worker Herdr tab probe failed; preserving state: \
          herdr tab get w1:t1 failed: boom"]
    );
    assert_eq!(
        case.herdr_calls(),
        [
            argv(&["workspace", "get", "w1"]),
            argv(&["pane", "process-info", "--pane", "w1:p1"]),
            argv(&["agent", "get", "w1:p1"]),
            argv(&["tab", "get", "w1:t1"]),
        ]
    );
    assert_eq!(case.named("worker")["mode"], "tui");
    assert!(case.base.join("state/worker/keep.txt").is_file());

    // Status has no preserve-and-continue list, so it propagates.
    let mut case = live_case("status-probe-error", &[row("worker")]);
    case.tabs(json!({"w1:t1": "boom"}));
    let error = status_snapshot_at(&case.base, &case.proc_root, Some("worker"), false).unwrap_err();
    assert_eq!(error.code, "herdr_api_failed", "{error}");
    assert_eq!(error.message, "herdr tab get w1:t1 failed: boom");
    assert_eq!(case.herdr_calls(), [argv(&["tab", "get", "w1:t1"])]);
}

/// A dead headless Herdr worker, so down signals no real process.
fn dead_down_case(label: &str, outcome: &str) -> Case {
    let mut case = Case::new(label);
    case.write_registry(&[row("worker")]);
    case.tabs(json!({"w1:t1": outcome}));
    case.state_file("worker", "last-message.txt", "last words");
    case.state_file("worker", "keep.txt", "keep");
    case
}

fn down_probe_and_force() {
    // Down closes a present tab for a dead worker, then checks only
    // the legacy tmux guard before archiving it.
    let case = dead_down_case("down-present", "present");
    let result = bring_down_agent_at(
        &case.base,
        &case.proc_root,
        "worker",
        Duration::ZERO,
        true,
        false,
    )
    .unwrap();
    assert!(result.killed_window);
    assert!(result.was_registered);
    assert!(!result.forced);
    let archived = PathBuf::from(result.archived_to.unwrap());
    assert!(
        archived.join("keep.txt").is_file(),
        "{}",
        archived.display()
    );
    assert_eq!(
        case.herdr_calls(),
        [
            argv(&["tab", "get", "w1:t1"]),
            argv(&["tab", "close", "w1:t1"])
        ]
    );
    assert_eq!(case.tmux_calls(), [list_windows("subagents")]);
    assert!(case.rows().is_empty());
    assert_eq!(case.events()[0]["type"], "agent_down");

    // A probe error propagates before close, guard, archive or row
    // removal.
    let case = dead_down_case("down-probe-error", "boom");
    let before = case.registry_bytes();
    let error = bring_down_agent_at(
        &case.base,
        &case.proc_root,
        "worker",
        Duration::ZERO,
        true,
        false,
    )
    .unwrap_err();
    assert_eq!(error.code, "herdr_api_failed", "{error}");
    assert_eq!(error.message, "herdr tab get w1:t1 failed: boom");
    assert_eq!(case.herdr_calls(), [argv(&["tab", "get", "w1:t1"])]);
    assert!(case.tmux_calls().is_empty());
    assert_eq!(case.registry_bytes(), before, "row preserved");
    assert!(case.base.join("state/worker/keep.txt").is_file());
    assert!(case.events().is_empty());

    // Forced down makes no Herdr call at all. The legacy tmux guard
    // lookup is the one backend call it still allows.
    let case = dead_down_case("down-forced", "present");
    let result = bring_down_agent_at(
        &case.base,
        &case.proc_root,
        "worker",
        Duration::ZERO,
        true,
        true,
    )
    .unwrap();
    assert!(!result.killed_window);
    assert!(result.forced);
    assert_eq!(
        result.unverified_presentation.as_deref(),
        Some("herdr presentation w1:t1")
    );
    assert!(case.herdr_calls().is_empty(), "forced down probes no tab");
    assert_eq!(case.tmux_calls(), [list_windows("subagents")]);
    assert!(case.rows().is_empty());
    assert_eq!(case.events()[0]["type"], "agent_down_forced");
}

#[test]
fn repair_and_the_shared_tab_proof() {
    present_status_and_grace();
    herdr_transcript();
    tab_probe_errors();
    guards();
    old_and_duplicate_rows();
    backend_config_and_workspace();
    remember_error_and_rename_cleanup();
    tmux_present_and_break();
    tmux_transcript_and_failures();
    gc_probe_errors_and_reap();
    down_probe_and_force();
}
