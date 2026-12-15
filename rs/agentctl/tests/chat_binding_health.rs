//! `chat binding-health` through the binary (#3056), and the
//! watcher's `chat alarm ack --bridge-down` stamp (#3059): no
//! Herdr, no provider, no raw token even under `--show-tokens`, and
//! the exit contract. Each test uses only its own scratch state.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use agentctl::chat_runtime::{BridgeConfiguration, BridgeState};
use serde_json::{json, Value};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct Scratch {
    root: PathBuf,
    state: PathBuf,
    registry: PathBuf,
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn private(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("private");
}

impl Scratch {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "agentctl-binding-health-cli-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).expect("scratch");
        private(&root, 0o700);
        fs::create_dir(root.join("home")).expect("home");
        let state = root.join("bridge");
        let configuration: BridgeConfiguration = serde_json::from_value(json!({
            "subscription_plugin": "fixture",
            "channel_ids": ["spaces/example"],
            "allowed_senders": ["users/owner"],
            "agent_name": "coordinator",
            "agent_label": "coordinator",
            "outbound_enabled": false,
            "ack_reaction": null
        }))
        .expect("configuration");
        BridgeState::initialize(&state, configuration).expect("initialize");
        let registry = root.join("registry");
        for (name, token) in [
            ("coordinator", "t-coord-secret"),
            ("worker", "t-worker-secret"),
        ] {
            let dir = registry.join("agents").join(name);
            fs::create_dir_all(&dir).expect("agent dir");
            private(&registry, 0o700);
            private(&dir, 0o700);
            let record = dir.join("agent.json");
            fs::write(
                &record,
                json!({"schema": 1, "name": name, "token": token, "harness": "claude",
                       "cwd": "/tmp", "created_at": 0, "lifecycle": "running",
                       "arguments": []})
                .to_string(),
            )
            .expect("record");
            private(&record, 0o600);
        }
        fs::write(
            state.join("thread-bindings.json"),
            json!({"schema": "agentctl-chat-bindings/v1", "bindings": [{
                "channel_id": "spaces/example",
                "thread_id": "spaces/example/threads/one",
                "agent_name": "worker",
                "agent_token": "t-worker-secret",
                "root_message_id": "spaces/example/messages/one",
                "opened_at_millis": 1000,
                "state": "active",
                "parent_notice_id": "chat-bind-0000000000000000",
                "parent_notified": true
            }]})
            .to_string(),
        )
        .expect("bindings");
        Self {
            root,
            state,
            registry,
        }
    }

    fn run(&self, arguments: &[&str]) -> Run {
        let home = self.root.join("home");
        let stdout_path = self.root.join("stdout");
        let stderr_path = self.root.join("stderr");
        let mut child = Command::new(env!("CARGO_BIN_EXE_agentctl"))
            .current_dir(&self.root)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_RUNTIME_DIR", home.join("runtime"))
            .env_remove("AGENTCTL_REGISTRY")
            .arg("--registry")
            .arg(&self.registry)
            .arg("--herdr-bin")
            .arg(self.root.join("absent-herdr"))
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(fs::File::create(&stdout_path).expect("stdout"))
            .stderr(fs::File::create(&stderr_path).expect("stderr"))
            .spawn()
            .expect("run agentctl");
        let deadline = Instant::now() + Duration::from_secs(60);
        let status = loop {
            if let Some(status) = child.try_wait().expect("poll") {
                break status;
            }
            assert!(Instant::now() < deadline, "command exceeded its limit");
            thread::sleep(Duration::from_millis(10));
        };
        Run {
            code: status.code(),
            stdout: fs::read_to_string(stdout_path).expect("stdout"),
            stderr: fs::read_to_string(stderr_path).expect("stderr"),
        }
    }

    fn health(&self, extra: &[&str]) -> Run {
        let state = self.state.display().to_string();
        let mut arguments = vec!["chat", "binding-health", "--bridge-state", &state];
        arguments.extend(extra);
        self.run(&arguments)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn binding_health_is_read_only_token_free_and_exits_by_its_contract() {
    let scratch = Scratch::new();
    let run = scratch.health(&["--json"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let document: Value = serde_json::from_str(&run.stdout).expect("one document");
    assert_eq!(document["schema"], "agentctl-chat-binding-health/v1");
    assert_eq!(document["bindings"][0]["health"], "running");
    assert_eq!(document["bridge"]["target"]["health"], "running");
    assert!(
        !scratch.state.join("binding-health.json").exists(),
        "the CLI writes nothing; the file is the running bridge's"
    );
    // --show-tokens changes nothing here, in either form.
    let state = scratch.state.display().to_string();
    for run in [
        scratch.run(&[
            "--show-tokens",
            "chat",
            "binding-health",
            "--bridge-state",
            &state,
            "--json",
        ]),
        scratch.health(&[]),
    ] {
        assert_eq!(run.code, Some(0), "{}", run.stderr);
        for secret in [
            "t-worker-secret",
            "t-coord-secret",
            "agent_token",
            &scratch.state.display().to_string(),
            &scratch.registry.display().to_string(),
        ] {
            assert!(!run.stdout.contains(secret), "{secret:?} in {}", run.stdout);
        }
    }
    assert!(scratch.health(&[]).stdout.contains("health=running"));
    // Broken state is data where a document can stand, and a file
    // that cannot be read at all fails.
    fs::remove_dir_all(scratch.registry.join("agents/worker")).expect("retire worker");
    let broken = scratch.health(&["--json"]);
    assert_eq!(broken.code, Some(0), "{}", broken.stderr);
    let document: Value = serde_json::from_str(&broken.stdout).expect("document");
    assert_eq!(document["bindings"][0]["health"], "missing");
    fs::write(scratch.state.join("thread-bindings.json"), "{").expect("corrupt");
    let failed = scratch.health(&["--json"]);
    assert_eq!(failed.code, Some(1), "{}", failed.stderr);
    assert!(failed.stdout.is_empty());
    assert_eq!(scratch.run(&["chat", "binding-health"]).code, Some(2));
}

#[test]
fn bridge_down_ack_stamps_without_an_in_bridge_episode() {
    // #3059 chat-bridge-down-alert: a bridge that never admitted
    // work has no warning to acknowledge, and the watcher's stamp
    // must still land, alone, until `clear` takes it off.
    let scratch = Scratch::new();
    let state = scratch.state.display().to_string();
    let alarm = |extra: &[&str]| {
        let mut arguments = vec!["chat", "alarm"];
        arguments.extend(extra);
        arguments.extend(["--bridge-state", &state]);
        scratch.run(&arguments)
    };
    assert_eq!(alarm(&["ack"]).code, Some(1), "no messages are held");
    assert_eq!(
        alarm(&["status", "--bridge-down"]).code,
        Some(2),
        "the flag is ack's alone"
    );
    let run = alarm(&["ack", "--bridge-down"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let outcome: Value = serde_json::from_str(&run.stdout).expect("outcome");
    assert_eq!(outcome["outcome"], "bridge_down_acknowledged");
    let stamp = outcome["acked_at_millis"].as_u64().expect("stamp");
    assert!(stamp > 0);
    let silence: Value = serde_json::from_str(
        &fs::read_to_string(scratch.state.join("owner-alarm-silence.json")).expect("silence"),
    )
    .expect("silence document");
    assert_eq!(silence["bridge_down_acked_at_millis"], stamp);
    assert!(
        silence.get("acked_at_millis").is_none(),
        "no in-bridge warning was acknowledged: {silence}"
    );
    let run = alarm(&["clear"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let silence: Value = serde_json::from_str(
        &fs::read_to_string(scratch.state.join("owner-alarm-silence.json")).expect("silence"),
    )
    .expect("silence document");
    assert!(silence.get("bridge_down_acked_at_millis").is_none());
}
