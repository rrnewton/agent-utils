//! `chat rebind-thread` through the binary (#3058): dry run, no
//! service, a held lease, refusals, and no raw token even under `--show-tokens`.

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
            "agentctl-rebind-cli-{}-{}",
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
            "outbound_enabled": true,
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
                "agent_name": "gone",
                "agent_token": "t-gone-secret",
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
            .env_remove("AGENTCTL_AGENT")
            .env_remove("AGENTCLOUD_SESSION_ID")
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

    fn rebind(&self, thread: &str, agent: &str, extra: &[&str]) -> Run {
        let state = self.state.display().to_string();
        let mut arguments = vec![
            "chat",
            "rebind-thread",
            "--bridge-state",
            &state,
            "--thread",
            thread,
            "--agent",
            agent,
        ];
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
fn rebind_thread_dry_applies_without_a_service_and_exits_by_its_contract() {
    let scratch = Scratch::new();
    let thread = "spaces/example/threads/one";
    let dry = scratch.rebind(thread, "worker", &["--dry-run", "--wait", "1"]);
    assert_eq!(dry.code, Some(0), "{}", dry.stderr);
    let plan: Value = serde_json::from_str(&dry.stdout).expect("plan");
    assert_eq!(plan["schema"], "agentctl-chat-rebind-thread/v1");
    assert_eq!(plan["status"], "dry_run");
    assert_eq!(plan["old_resolution"], "missing");
    assert_eq!(plan["requests"]["moved"]["count"], 0);
    assert!(
        !scratch.state.join("rebind.json").exists(),
        "a dry run journals nothing"
    );
    assert!(!scratch.registry.join(".chat_binding.lock").exists());

    let state = scratch.state.display().to_string();
    let run = scratch.run(&[
        "--show-tokens",
        "chat",
        "rebind-thread",
        "--bridge-state",
        &state,
        "--thread",
        thread,
        "--agent",
        "worker",
    ]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let outcome: Value = serde_json::from_str(&run.stdout).expect("outcome");
    assert_eq!(outcome["status"], "applied");
    assert_eq!(outcome["applied_by"], "command");
    assert_eq!(outcome["service_running"], false);
    assert_eq!(outcome["thread_notice"], "pending", "no helper is required");
    assert_eq!(outcome["parent_notice"], "pending");
    for secret in [
        "t-worker-secret",
        "t-coord-secret",
        "t-gone-secret",
        "agent_token",
    ] {
        assert!(!run.stdout.contains(secret), "{secret:?} in {}", run.stdout);
    }
    let bindings: Value = serde_json::from_str(
        &fs::read_to_string(scratch.state.join("thread-bindings.json")).expect("bindings"),
    )
    .expect("bindings json");
    assert_eq!(bindings["bindings"][0]["ended_reason"], "rebound");
    assert_eq!(bindings["bindings"][1]["agent_name"], "worker");
    assert_eq!(bindings["bindings"][1]["state"], "active");

    // An unproved canonical thread refuses; usage is its own exit.
    let refused = scratch.rebind("spaces/example/threads/never", "coordinator", &[]);
    assert_eq!(refused.code, Some(1), "{}", refused.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&refused.stdout).expect("refusal")["status"],
        "refused"
    );
    assert_eq!(scratch.run(&["chat", "rebind-thread"]).code, Some(2));

    // A held runner lease is a recorded pending operation, never a
    // direct CLI edit beside a service.
    let mut bindings = bindings;
    bindings["bindings"]
        .as_array_mut()
        .expect("rows")
        .push(json!({
            "channel_id": "spaces/example",
            "thread_id": "spaces/example/threads/two",
            "agent_name": "gone",
            "agent_token": "t-gone-secret",
            "root_message_id": "spaces/example/messages/two",
            "opened_at_millis": 1000,
            "state": "active",
            "parent_notice_id": "chat-bind-1111111111111111",
            "parent_notified": true
        }));
    fs::write(
        scratch.state.join("thread-bindings.json"),
        bindings.to_string(),
    )
    .expect("rows");
    let bridge = BridgeState::inspect(&scratch.state).expect("inspect");
    let _lease = bridge.acquire_runner_lease().expect("lease");
    let pending = scratch.rebind(
        "spaces/example/threads/two",
        "coordinator",
        &["--wait", "1"],
    );
    assert_eq!(pending.code, Some(75), "{}", pending.stderr);
    let pending: Value = serde_json::from_str(&pending.stdout).expect("pending");
    assert_eq!(pending["status"], "pending");
    assert_eq!(pending["service_running"], true);
}
