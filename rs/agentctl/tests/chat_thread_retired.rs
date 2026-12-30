//! `chat thread` and `chat sent` for a retired request (#2455
//! chat-retired-request-message).
//!
//! The state is created by `BridgeState::initialize` (the state writer
//! behind `chat init`) under a scratch HOME with synthetic fixture data
//! only. One synthetic request is admitted, then retirement is simulated
//! with exactly the artifacts the runtime leaves behind: the request
//! record is removed and its `tombstones/key-<key>.json` guard remains.
//! Both commands must then name the retirement and exit 69, never surface
//! a raw OS error; an unknown reply ID must not be reported as retired.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use agentctl::chat_runtime::{BridgeConfiguration, BridgeState, ReactionSetting};
use chat_subscription::{
    ChannelId, CommittableEvent, DeliveryBatch, DeliveryId, EventSequence, InboundMessage,
    MessageId, ProviderCursor, SenderId, ThreadId,
};

const RUN_LIMIT: Duration = Duration::from_secs(60);
const RETIRED_AT_MILLIS: u64 = 1_795_824_000_000;

struct Scratch {
    root: PathBuf,
    state: PathBuf,
    key: String,
    reply_id: String,
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Scratch {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "agentctl-chat-thread-retired-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("home")).expect("scratch home");
        let state = root.join("state");
        fs::create_dir(&state).expect("state directory");
        fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).expect("private state");
        let bridge = BridgeState::initialize(
            &state,
            BridgeConfiguration {
                slack_workspace_url: Some("https://example.invalid".to_owned()),
                discord_guild_id: None,
                issue_url_template: None,
                unknown: Default::default(),
                subscription_plugin: "fixture".to_owned(),
                subscription_environment: Vec::new(),
                channel_ids: vec!["CFIXTURE01".to_owned()],
                allowed_senders: vec!["Ufixture001".to_owned()],
                max_grant_seconds: agentctl::chat_runtime::DEFAULT_MAX_GRANT_SECONDS,
                agent_name: "worker".to_owned(),
                agent_label: "worker".to_owned(),
                outbound_enabled: true,
                ack_reaction: ReactionSetting::Disabled,
                receipt_reaction: ReactionSetting::Inherit,
                delivery_latency_reaction: Some(false),
                delivery_latency_test_override: false,
                reject_reaction: ReactionSetting::Inherit,
                backend_configuration: None,
                outbound_command: None,
                reply_alias_range: None,
                slack_format: None,
                slack_format_by_channel: std::collections::BTreeMap::new(),
                long_markdown_route: false,
                relay_channels: Vec::new(),
                system_senders: Vec::new(),
                labels: None,
                reply_windows: None,
                command_only_replies: false,
            },
        )
        .expect("initialize state");
        let message = InboundMessage::new(
            ChannelId::new("CFIXTURE01").expect("channel"),
            MessageId::new("1700000000.000200").expect("message"),
            ThreadId::new("1700000000.000200").expect("thread"),
            SenderId::new("Ufixture001").expect("sender"),
            "synthetic request",
            "2026-09-30T12:00:00Z",
            false,
        )
        .expect("inbound message");
        let batch = DeliveryBatch::new(
            EventSequence::new(1).expect("sequence"),
            ProviderCursor::new("cursor-fixture").expect("cursor"),
            DeliveryId::new("delivery-fixture").expect("delivery"),
            vec![CommittableEvent::message_created(message)],
        )
        .expect("delivery batch");
        let key = bridge
            .admit_batch(&batch)
            .expect("admit request")
            .new_request_keys
            .remove(0);
        let reply_id = bridge
            .next_reply_route(&key)
            .expect("reply route")
            .expect("open request")
            .identifier;
        Self {
            root,
            state,
            key,
            reply_id,
        }
    }

    /// Leave exactly what retirement leaves: no request record, its
    /// tombstone guard in place, aliases untouched.
    fn retire(&self) {
        let request_path = self
            .state
            .join("requests")
            .join(format!("{}.json", self.key));
        let record: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&request_path).expect("request record"))
                .expect("request JSON");
        let tombstone = serde_json::json!({
            "version": 1,
            "retirement_sequence": 1,
            "request_key": self.key,
            "message_fingerprint": "a".repeat(64),
            "reply_nonce": record["reply_nonce"],
            "admitted_cursor": record["admitted_cursor"],
            "retired_at_millis": RETIRED_AT_MILLIS,
            "first_line": "synthetic request",
            "channel_id": "CFIXTURE01",
            "thread_id": "1700000000.000200",
        });
        let tombstone_path = self
            .state
            .join("tombstones")
            .join(format!("key-{}.json", self.key));
        fs::write(&tombstone_path, tombstone.to_string()).expect("tombstone");
        fs::set_permissions(&tombstone_path, fs::Permissions::from_mode(0o600))
            .expect("private tombstone");
        fs::remove_file(&request_path).expect("remove request");
    }

    fn chat(&self, arguments: &[&str]) -> Run {
        let home = self.root.join("home");
        let stdout_path = self.root.join("stdout");
        let stderr_path = self.root.join("stderr");
        let mut child = Command::new(env!("CARGO_BIN_EXE_agentctl"))
            .current_dir(&self.root)
            .env("HOME", &home)
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env_remove("AGENTCTL_AGENT")
            .env_remove("AGENTCTL_CHAT_BRIDGE")
            .env("AGENTCTL_CHAT_BRIDGE_INDEX", "off")
            .arg("--registry")
            .arg(self.root.join("registry"))
            .arg("--herdr-bin")
            .arg(self.root.join("absent-herdr"))
            .arg("chat")
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(fs::File::create(&stdout_path).expect("stdout file"))
            .stderr(fs::File::create(&stderr_path).expect("stderr file"))
            .spawn()
            .expect("run agentctl");
        let deadline = Instant::now() + RUN_LIMIT;
        let status = loop {
            match child.try_wait().expect("wait") {
                Some(status) => break status,
                None if Instant::now() > deadline => {
                    child.kill().expect("kill");
                    panic!("chat {arguments:?} ran longer than {RUN_LIMIT:?}");
                }
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        Run {
            code: status.code(),
            stdout: fs::read_to_string(&stdout_path).expect("read stdout"),
            stderr: fs::read_to_string(&stderr_path).expect("read stderr"),
        }
    }
}

#[test]
fn thread_and_sent_name_a_retired_request_and_exit_69() {
    let scratch = Scratch::new();
    let state = scratch.state.to_str().expect("UTF-8 state").to_owned();

    // While the request is held, its thread reads normally.
    let held = scratch.chat(&["thread", &scratch.reply_id, "--bridge-state", &state]);
    assert_eq!(held.code, Some(0), "held stderr: {}", held.stderr);
    assert!(held.stdout.contains("synthetic request"), "{}", held.stdout);

    scratch.retire();

    let thread = scratch.chat(&["thread", &scratch.reply_id, "--bridge-state", &state]);
    assert_eq!(thread.code, Some(69), "thread stderr: {}", thread.stderr);
    assert!(
        thread.stderr.contains("was retired on"),
        "thread stderr: {}",
        thread.stderr
    );
    assert!(
        thread
            .stderr
            .contains("its first line was \"synthetic request\""),
        "thread stderr: {}",
        thread.stderr
    );
    assert!(
        thread
            .stderr
            .contains("https://example.invalid/archives/CFIXTURE01/p1700000000000200"),
        "thread stderr: {}",
        thread.stderr
    );
    assert!(
        !thread.stderr.contains("os error"),
        "thread stderr: {}",
        thread.stderr
    );

    let sent = scratch.chat(&["sent", &scratch.reply_id, "--bridge-state", &state]);
    assert_eq!(sent.code, Some(69), "sent stderr: {}", sent.stderr);
    assert!(
        sent.stderr.contains("was retired on"),
        "sent stderr: {}",
        sent.stderr
    );

    // A reply ID this bridge never gave is not a retirement.
    let unknown = scratch.chat(&["thread", "999999", "--bridge-state", &state]);
    assert_ne!(unknown.code, Some(69), "unknown stderr: {}", unknown.stderr);
    assert!(
        !unknown.stderr.contains("was retired on"),
        "unknown stderr: {}",
        unknown.stderr
    );

    let _ = fs::remove_dir_all(&scratch.root);
}
