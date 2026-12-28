//! `chat thread` and `chat history` against a current-runtime bridge state
//! (#2454 chat-history-config-space).
//!
//! The state is created by `BridgeState::initialize` (the state writer
//! behind `chat init`) under a scratch HOME, with a synthetic `channel_ids`
//! configuration that has no `space`. One synthetic request is admitted and
//! one synthetic reply stored; both commands then run as subprocesses and
//! must print the reply. No real message text, provider IDs, or channel
//! names appear here: every identifier is a fixture string.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use agentctl::chat_runtime::{BridgeConfiguration, BridgeState, ReactionSetting};
use chat_subscription::{
    ChannelId, CommittableEvent, DeliveryBatch, DeliveryId, EventSequence, InboundMessage,
    MessageId, ProviderCursor, SenderId, ThreadId,
};

const RUN_LIMIT: Duration = Duration::from_secs(60);
const REPLY_TEXT: &str = "synthetic retained reply";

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
            "agentctl-chat-history-current-{}",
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
                slack_workspace_url: None,
                discord_guild_id: None,
                issue_url_template: None,
                unknown: Default::default(),
                subscription_plugin: "fixture".to_owned(),
                subscription_environment: Vec::new(),
                channel_ids: vec!["Cfixture001".to_owned()],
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
            ChannelId::new("Cfixture001").expect("channel"),
            MessageId::new("1700000000.000100").expect("message"),
            ThreadId::new("1700000000.000100").expect("thread"),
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
fn thread_and_history_read_a_current_layout_bridge() {
    let scratch = Scratch::new();
    let state = scratch.state.to_str().expect("UTF-8 state").to_owned();
    // Store one reply through the real reply command.
    let reply_file = scratch.root.join("reply.txt");
    fs::write(&reply_file, REPLY_TEXT).expect("reply file");
    let stored = scratch.chat(&[
        "reply",
        &scratch.reply_id,
        "--bridge-state",
        &state,
        "--request",
        &scratch.key,
        "--file",
        reply_file.to_str().expect("UTF-8 file"),
        "--keep-file",
    ]);
    assert_eq!(stored.code, Some(0), "reply stderr: {}", stored.stderr);

    let history = scratch.chat(&[
        "history",
        "--bridge-state",
        &state,
        "--request",
        &scratch.key[..12],
    ]);
    assert_eq!(history.code, Some(0), "history stderr: {}", history.stderr);
    assert!(
        history.stdout.contains(REPLY_TEXT),
        "history stdout: {}",
        history.stdout
    );
    assert!(
        history.stdout.contains("\"count\": 1"),
        "{}",
        history.stdout
    );

    let thread = scratch.chat(&["thread", &scratch.reply_id, "--bridge-state", &state]);
    assert_eq!(thread.code, Some(0), "thread stderr: {}", thread.stderr);
    assert!(
        thread.stdout.contains(REPLY_TEXT),
        "thread stdout: {}",
        thread.stdout
    );
    assert!(
        thread.stdout.contains("synthetic request"),
        "thread stdout: {}",
        thread.stdout
    );

    let context = scratch.chat(&[
        "context",
        "--bridge-state",
        &state,
        "--request",
        &scratch.key[..12],
    ]);
    assert_eq!(context.code, Some(1), "context stdout: {}", context.stdout);
    assert!(
        context.stderr.contains("names no chat space"),
        "context stderr: {}",
        context.stderr
    );
    let _ = Path::new(&scratch.root);
    let _ = fs::remove_dir_all(&scratch.root);
}
