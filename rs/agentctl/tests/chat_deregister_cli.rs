//! `chat deregister`, archive health, and the journal fence over
//! the whole chat command surface, through the binary
//! (#3085 chat-bridge-deregister). The archive is real, made by
//! the command itself from a bridge that holds one request, a held
//! reply, an event sink with its token, a recording outbound
//! helper, and a discovered subscription plugin that records when
//! it is spawned. Recording fakes also stand where the terminal
//! backend, the service manager, and every other plausible child
//! would be reached, and PATH holds that fake bin alone, so an
//! unexpected spawn leaves a line in the marker instead of running
//! for real and leaving no trace.
//!
//! The classification table in `cli.rs`
//! (`every_chat_subcommand_has_a_fence_class_row`) says which class
//! each argv shape has, exhaustively against clap. This file runs
//! those shapes: every mutation that names a state fences on the
//! archive and leaves its tree byte-identical, every read-only
//! command answers from the archive and leaves it byte-identical
//! too, and deregister itself stays exempt. `graceful-stop-main`
//! names no state, so it has a class row there and no row here;
//! pretending otherwise would be worse than saying so.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use agentctl::chat_runtime::{BridgeConfiguration, BridgeState, PostContext};
use chat_subscription::{
    ChannelId, CommittableEvent, DeliveryBatch, DeliveryId, EventSequence, InboundMessage,
    MessageId, ProviderCursor, SenderId, ThreadId,
};
use serde_json::{json, Value};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// How long one run may take before it is killed. A `chat run` the
/// fence failed to refuse would serve for ever, so the bound is
/// what turns that regression into a named failure.
const RUN_LIMIT: Duration = Duration::from_secs(30);
/// The sentence every fence refusal carries, from
/// `check_deregistration_fence`.
const FENCE: &str = "holds a deregistration journal; it is not a live bridge";
const THREAD: &str = "spaces/example/threads/one";
const PIN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const REQUEST_WORDS: &str = "the archived request words";
const REPLY_WORDS: &str = "the archived reply words";

struct Scratch {
    root: PathBuf,
    registry: PathBuf,
    marker: PathBuf,
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn private(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("private");
}

fn write_private(path: &Path, contents: &str, mode: u32) {
    fs::write(path, contents).expect("write private file");
    private(path, mode);
}

impl Scratch {
    /// A scratch root, home, and fake bin, with no bridge yet.
    fn shell() -> Self {
        let root = std::env::temp_dir().join(format!(
            "agentctl-chat-deregister-cli-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).expect("scratch");
        private(&root, 0o700);
        // Canonical from here on: the outbound transport refuses a
        // helper spelling that is not already canonical, and a
        // temporary directory may sit behind a link.
        let root = fs::canonicalize(&root).expect("canonical scratch");
        fs::create_dir(root.join("home")).expect("home");
        let registry = root.join("registry");
        // Recording fakes: any spawn leaves a line in the marker
        // and then fails, so a command that reaches one cannot
        // also pass by accident. There is deliberately no
        // `agentctl` fake, because a help page may probe the
        // agentctl on PATH for its version; with PATH holding this
        // bin alone it finds none and prints the explicit form.
        let bin = root.join("bin");
        fs::create_dir(&bin).expect("bin");
        let marker = root.join("spawned");
        for name in [
            "herdr",
            "systemctl",
            "systemd-run",
            "curl",
            "tmux",
            "git",
            "codex",
            "claude",
            "muse",
            "agentcloudctl",
            "agentterm",
            "wrkslots",
            "python3",
            "sh",
        ] {
            let fake = bin.join(name);
            write_private(
                &fake,
                &format!(
                    "#!/bin/sh\necho \"{name} $@\" >> {}\nexit 1\n",
                    marker.display()
                ),
                0o700,
            );
        }
        Self {
            root,
            registry,
            marker,
        }
    }

    fn state(&self) -> PathBuf {
        self.registry.join("bridges/old")
    }

    /// The bridge configuration, naming the recording outbound
    /// helper when one stands. The transport copies the helper
    /// into a sealed memfd and spawns `/proc/self/fd/N`, so a
    /// shebang script would record nothing: the helper is a copy
    /// of the native shell and the recording rides in its `-c`
    /// argument, built from builtins alone.
    fn configuration(&self, helper: bool) -> Value {
        let mut configuration = json!({
            "subscription_plugin": "fixture",
            "channel_ids": ["spaces/example"],
            "allowed_senders": ["users/owner"],
            "agent_name": "coordinator",
            "agent_label": "coordinator",
            "outbound_enabled": true,
            "ack_reaction": null
        });
        if helper {
            let executable = self.root.join("bin/outbound-helper");
            if !executable.exists() {
                fs::copy(fs::canonicalize("/bin/sh").expect("shell"), &executable)
                    .expect("copy helper");
                private(&executable, 0o700);
            }
            configuration["outbound_command"] = json!({
                "executable": executable,
                "arguments": [
                    "-c",
                    format!("echo outbound-helper >> {}; exit 1", self.marker.display())
                ],
                "environment": [],
                "timeout_millis": 2000,
                "shutdown_grace_millis": 50
            });
        }
        configuration
    }

    fn initialize(&self, helper: bool) -> BridgeState {
        let configuration: BridgeConfiguration =
            serde_json::from_value(self.configuration(helper)).expect("configuration");
        BridgeState::initialize(&self.state(), configuration).expect("initialize")
    }

    fn new() -> Self {
        let scratch = Self::shell();
        scratch.initialize(false);
        scratch
    }

    /// One bridge with the recording helper, one admitted request
    /// whose reply a restart held back, and an event sink with
    /// its token. Returns the request key and its reply ID. The
    /// admission is not backdated, or stranded exits 3 instead
    /// of 0; only the hold is judged at a later clock.
    fn seeded() -> (Self, String, String) {
        let scratch = Self::shell();
        let bridge = scratch.initialize(true);
        let message = InboundMessage::new(
            ChannelId::new("spaces/example").expect("channel"),
            MessageId::new("spaces/example/messages/one").expect("message"),
            ThreadId::new(THREAD).expect("thread"),
            SenderId::new("users/owner").expect("sender"),
            REQUEST_WORDS,
            "2026-09-30T12:00:00Z",
            false,
        )
        .expect("inbound message");
        let batch = DeliveryBatch::new(
            EventSequence::new(1).expect("sequence"),
            ProviderCursor::new("cursor").expect("cursor"),
            DeliveryId::new("delivery").expect("delivery"),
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
        bridge
            .submit_reply_authored(&key, &reply_id, REPLY_WORDS, &PostContext::unknown())
            .expect("store reply");
        let now = u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_millis(),
        )
        .expect("millis");
        let entries = bridge
            .hold_stale_replies(
                now + 4 * 3_600_000,
                agentctl::chat_runtime::DEFAULT_HOLD_REPLIES_OLDER_THAN,
            )
            .expect("hold");
        assert_eq!(entries.len(), 1, "{entries:?}");
        // A sink a running bridge would use, curl on PATH and all:
        // `init --from` must copy neither it nor its token out.
        write_private(
            &scratch.state().join("sink.token"),
            "secret-token-1\n",
            0o600,
        );
        write_private(
            &scratch.state().join("event-sinks.json"),
            r#"{"version": 1, "sender": {"id": "U0BRIDGE01", "name": "bridge"},
                "sinks": [{"name": "reader",
                "url": "https://reader.example/api/v1/live/tail",
                "token_file": "sink.token",
                "kinds": ["message.posted", "reaction.added"]}]}"#,
            0o600,
        );
        (scratch, key, reply_id)
    }

    /// Install the bridge's `fixture` subscription plugin in the
    /// scratch plugin home: a compiled recorder that appends to
    /// the marker and exits 1. Nothing simpler records anything.
    /// The manifest cannot request arguments, and the supervisor
    /// spawns the pinned descriptor path with none, so neither a
    /// script nor a copied shell could say it ran.
    /// `foreign/daemon.rs` compiles its gate double the same way,
    /// through `$RUSTC` or `rustc`.
    fn install_plugin(&self) -> PathBuf {
        let home = self.root.join("home/.agentctl");
        let directory = home.join("plugins/fixture");
        fs::create_dir_all(&directory).expect("plugin directory");
        for path in [&home, &home.join("plugins"), &directory] {
            private(path, 0o700);
        }
        let source = self.root.join("recorder.rs");
        fs::write(
            &source,
            format!(
                "use std::io::Write;\n\
                 fn main() {{\n\
                     let mut marker = std::fs::OpenOptions::new()\n\
                         .create(true).append(true).open({:?}).unwrap();\n\
                     writeln!(marker, \"subscription-plugin\").unwrap();\n\
                     std::process::exit(1);\n\
                 }}\n",
                self.marker.display().to_string()
            ),
        )
        .expect("recorder source");
        let backend = directory.join("backend");
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
        let compiled = Command::new(&rustc)
            .args(["--edition", "2021", "-O"])
            .arg(&source)
            .arg("-o")
            .arg(&backend)
            .output()
            .expect("compile plugin recorder");
        assert!(
            compiled.status.success(),
            "the plugin recorder did not compile: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        private(&backend, 0o700);
        write_private(
            &directory.join("manifest.json"),
            &json!({
                "schema": "agentctl-plugin-manifest/v1alpha1",
                "name": "fixture",
                "capability": "chat-subscription.fixture",
                "executable": "backend",
                "protocol": {"name": "agentctl-chat-subscription", "min": 1, "max": 1},
                "implementation": "implemented"
            })
            .to_string(),
            0o600,
        );
        home
    }

    fn chat(&self, arguments: &[&str]) -> Run {
        self.chat_env(arguments, &[])
    }

    fn chat_env(&self, arguments: &[&str], environment: &[(&str, &str)]) -> Run {
        let home = self.root.join("home");
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let stdout_path = self.root.join(format!("run-{sequence}.stdout"));
        let stderr_path = self.root.join(format!("run-{sequence}.stderr"));
        let mut command = Command::new(env!("CARGO_BIN_EXE_agentctl"));
        command
            .current_dir(&self.root)
            .env("HOME", &home)
            .env("AGENTCTL_HOME", home.join(".agentctl"))
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_RUNTIME_DIR", home.join("runtime"))
            .env("AGENTCTL_CHAT_BRIDGE_INDEX", "off")
            .env("AGENTCTL_SYSTEMCTL", self.root.join("bin/systemctl"))
            .env("AGENTCTL_SYSTEMD_RUN", self.root.join("bin/systemd-run"))
            // The fake bin alone: the binary is absolute, the fakes
            // use /bin/sh, and the helper needs only builtins.
            .env("PATH", self.root.join("bin"));
        // Nothing inherited may name a caller, a bridge, a
        // registry, a backend, a pane, or a stale checkout. The
        // author lookup an apply without --by runs then reads the
        // scratch records and this process's ancestry alone.
        for name in [
            "AGENTCTL_AGENT",
            "AGENTCLOUD_SESSION_ID",
            "AGENTCTL_CHAT_BRIDGE",
            "AGENTCTL_REGISTRY",
            "AGENTCTL_TERM_BACKEND",
            "AGENTCTL_SLACK_FORMAT",
            "AGENTCTL_CHAT_REPLY_TEXT",
            "AGENT_UTILS_CHECKOUT",
            "HERDR_ENV",
            "HERDR_PANE_ID",
            "HERDR_WORKSPACE_ID",
        ] {
            command.env_remove(name);
        }
        command
            .envs(environment.iter().copied())
            .arg("--registry")
            .arg(&self.registry)
            .arg("--herdr-bin")
            .arg(self.root.join("bin/herdr"))
            .arg("chat")
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(fs::File::create(&stdout_path).expect("stdout file"))
            .stderr(fs::File::create(&stderr_path).expect("stderr file"));
        let mut child = command.spawn().expect("run chat command");
        let deadline = Instant::now() + RUN_LIMIT;
        let status = loop {
            match child.try_wait().expect("wait") {
                Some(status) => break status,
                None if Instant::now() > deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!(
                        "chat {arguments:?} ran longer than {RUN_LIMIT:?} and was killed: {}",
                        fs::read_to_string(&stderr_path).unwrap_or_default()
                    );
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

    fn spawned(&self) -> String {
        fs::read_to_string(&self.marker).unwrap_or_default()
    }

    fn clear_marker(&self) {
        let _ = fs::remove_file(&self.marker);
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn document(run: &Run) -> Value {
    serde_json::from_str(&run.stdout)
        .unwrap_or_else(|_| panic!("one JSON document: {} {}", run.stdout, run.stderr))
}

/// Every entry under `root`, by relative path: its kind, its mode,
/// and a regular file's bytes or a link's target. Comparing two
/// of these is the byte-identical claim, lock files included, so
/// a read that creates `.mutation.lock` or a fence that lands
/// after one recovery write both show up here.
fn tree(root: &Path) -> BTreeMap<PathBuf, (String, u32, Vec<u8>)> {
    fn walk(root: &Path, at: &Path, found: &mut BTreeMap<PathBuf, (String, u32, Vec<u8>)>) {
        let mut entries: Vec<PathBuf> = fs::read_dir(at)
            .expect("list tree")
            .map(|entry| entry.expect("tree entry").path())
            .collect();
        entries.sort();
        for path in entries {
            let metadata = fs::symlink_metadata(&path).expect("tree metadata");
            let mode = metadata.permissions().mode();
            let relative = path.strip_prefix(root).expect("relative").to_path_buf();
            if metadata.file_type().is_symlink() {
                let target = fs::read_link(&path).expect("link target");
                found.insert(
                    relative,
                    (
                        "link".to_owned(),
                        mode,
                        target.to_string_lossy().into_owned().into_bytes(),
                    ),
                );
            } else if metadata.is_dir() {
                found.insert(relative, ("directory".to_owned(), mode, Vec::new()));
                walk(root, &path, found);
            } else if metadata.is_file() {
                found.insert(
                    relative,
                    (
                        "file".to_owned(),
                        mode,
                        fs::read(&path).expect("file bytes"),
                    ),
                );
            } else {
                found.insert(relative, ("other".to_owned(), mode, Vec::new()));
            }
        }
    }
    let mut found = BTreeMap::new();
    walk(root, root, &mut found);
    found
}

/// Assert `after` is `before`, naming the first entries that
/// moved rather than printing two whole state trees.
fn assert_tree_unchanged(
    label: &str,
    before: &BTreeMap<PathBuf, (String, u32, Vec<u8>)>,
    after: &BTreeMap<PathBuf, (String, u32, Vec<u8>)>,
) {
    if before == after {
        return;
    }
    let mut moved = Vec::new();
    for (path, entry) in before {
        match after.get(path) {
            None => moved.push(format!("{} went", path.display())),
            Some(now) if now != entry => moved.push(format!(
                "{} changed ({} {:o} {} bytes, now {} {:o} {} bytes)",
                path.display(),
                entry.0,
                entry.1,
                entry.2.len(),
                now.0,
                now.1,
                now.2.len()
            )),
            Some(_) => {}
        }
    }
    for path in after.keys() {
        if !before.contains_key(path) {
            moved.push(format!("{} appeared", path.display()));
        }
    }
    panic!("{label} changed the archive: {}", moved.join("; "));
}

/// One pinned apply, from a dry run's report. `extra` carries
/// `--write-off-open-work` where the plan needs it, and no `--by`
/// stands unless the caller adds one.
fn apply(scratch: &Scratch, report: &Value, reason: &str, extra: &[&str]) -> Run {
    let state = report["state"].as_str().expect("state");
    let destination = report["destination"].as_str().expect("destination");
    let bridge_id = report["bridge_id"].as_str().expect("id");
    let expected_state = format!(
        "{}:{}",
        report["plan"]["device"].as_str().unwrap(),
        report["plan"]["inode"].as_str().unwrap()
    );
    let digest = report["plan_sha256"].as_str().expect("digest");
    let mut arguments = vec![
        "deregister",
        "--apply",
        "--bridge-state",
        state,
        "--archive-to",
        destination,
        "--expected-bridge-id",
        bridge_id,
        "--expected-state",
        &expected_state,
        "--expected-plan-sha256",
        digest,
        "--reason",
        reason,
    ];
    arguments.extend_from_slice(extra);
    scratch.chat(&arguments)
}

#[test]
fn a_real_archive_reads_deregistered_without_spawning_anything() {
    let scratch = Scratch::new();
    let dry = scratch.chat(&["deregister", "--bridge", "old"]);
    assert_eq!(dry.code, Some(0), "{} {}", dry.stdout, dry.stderr);
    let report = document(&dry);
    assert_eq!(report["schema"], "agentctl-chat-deregister/v1");
    assert_eq!(report["applied"], false);
    assert_eq!(report["requires_write_off"], false, "{report}");
    assert_eq!(scratch.spawned(), "", "the dry run spawned a fake");

    let state = report["state"].as_str().expect("state").to_owned();
    let destination = report["destination"]
        .as_str()
        .expect("destination")
        .to_owned();
    // No --by: the author lookup builds a Herdr client and reads
    // the registry records and this process's ancestry, and it
    // must still contact no backend and spawn no child. The
    // scratch environment names no agent, so the author it finds
    // is the operator, and the same command matches the journal
    // when it runs again below.
    let applied = apply(&scratch, &report, "replaced", &[]);
    assert_eq!(
        applied.code,
        Some(0),
        "{} {}",
        applied.stdout,
        applied.stderr
    );
    let done = document(&applied);
    assert_eq!(done["stage"], "complete", "{done}");
    assert_eq!(done["applied"], true);
    assert_eq!(done["author"], "operator", "{done}");
    assert!(!Path::new(&state).exists(), "no link is left");
    assert_eq!(scratch.spawned(), "", "the apply spawned a fake");

    // Health through the CLI, not the journal helper: the client
    // the handler would build for a live bridge is a recording
    // fake, and it stays untouched.
    let health = scratch.chat(&["health", "--bridge-state", &destination, "--json"]);
    assert_eq!(health.code, Some(0), "{} {}", health.stdout, health.stderr);
    let health = document(&health);
    assert_eq!(health["verdict"], "deregistered", "{health}");
    assert_eq!(health["deregistration"]["stage"], "complete");
    assert_eq!(health["target"], Value::Null);
    assert_eq!(health["registry"]["probed"], Value::Null);
    let status = scratch.chat(&["status", "--bridge-state", &destination]);
    assert_eq!(status.code, Some(0), "{} {}", status.stdout, status.stderr);
    assert_eq!(
        document(&status)["deregistration"]["stage"],
        "complete",
        "{}",
        status.stdout
    );
    assert_eq!(
        scratch.spawned(),
        "",
        "a read of the archive spawned a fake"
    );

    // The same apply found complete exits 0, and a differing one
    // stops at 75 without claiming it applied anything.
    let again = apply(&scratch, &report, "replaced", &[]);
    assert_eq!(again.code, Some(0), "{} {}", again.stdout, again.stderr);
    let differing = apply(&scratch, &report, "another story", &["--by", "operator"]);
    assert_eq!(differing.code, Some(75), "{}", differing.stdout);
    assert_eq!(document(&differing)["applied"], false);
    assert_eq!(scratch.spawned(), "");
}

#[test]
fn every_mutation_fences_on_a_real_archive_and_every_read_answers_from_it() {
    let (scratch, key, reply_id) = Scratch::seeded();
    let plugin_home = scratch.install_plugin();
    let live = scratch.state().to_string_lossy().into_owned();

    // Positive controls first, because an empty marker proves
    // nothing if the fakes were never reachable. The discovered
    // plugin records when the production supervisor spawns its
    // pinned command, and a publish against the live bridge
    // reaches the configured helper and fails there.
    #[cfg(target_os = "linux")]
    {
        let inventory = agentctl::plugins::discover_at(plugin_home.clone());
        assert!(
            inventory.refused.is_empty(),
            "the fixture plugin was refused: {:?}",
            inventory.refused
        );
        assert_eq!(
            inventory
                .discovered
                .iter()
                .map(|plugin| plugin.name.as_str())
                .collect::<Vec<_>>(),
            ["fixture"]
        );
        let mut child = inventory
            .launch_command("fixture")
            .expect("pinned plugin command")
            .spawn()
            .expect("spawn plugin recorder");
        let status = child
            .shutdown(Duration::from_secs(5))
            .expect("plugin recorder exits");
        assert_eq!(status.code(), Some(1));
        assert_eq!(scratch.spawned(), "subscription-plugin\n");
        scratch.clear_marker();
    }
    #[cfg(not(target_os = "linux"))]
    let _ = &plugin_home;
    let publish = scratch.chat(&[
        "publish",
        "--bridge-state",
        &live,
        "--channel-id",
        "spaces/example",
        "--request-id",
        "123e4567-e89b-42d3-a456-426614174000",
        "a live publish the helper refuses",
    ]);
    assert_eq!(
        publish.code,
        Some(1),
        "{} {}",
        publish.stdout,
        publish.stderr
    );
    assert_eq!(
        scratch.spawned(),
        "outbound-helper\n",
        "the live publish never reached the helper"
    );
    scratch.clear_marker();

    // Context while the bridge still lives, for the comparison
    // below: current Rust state stores message.message_id, while
    // read_context wants message.id and a configured adapter, so
    // it has a named refusal here too.
    let live_context = scratch.chat(&["context", "--bridge-state", &live, "--request", &key]);
    assert_eq!(live_context.code, Some(1), "{}", live_context.stdout);
    assert!(
        live_context
            .stderr
            .contains("saved source message names no chat space message"),
        "{}",
        live_context.stderr
    );

    let dry = scratch.chat(&["deregister", "--bridge", "old"]);
    assert_eq!(dry.code, Some(0), "{} {}", dry.stdout, dry.stderr);
    let report = document(&dry);
    assert_eq!(report["requires_write_off"], true, "{report}");
    let destination = report["destination"]
        .as_str()
        .expect("destination")
        .to_owned();
    let applied = apply(
        &scratch,
        &report,
        "replaced",
        &["--write-off-open-work", "--by", "operator"],
    );
    assert_eq!(
        applied.code,
        Some(0),
        "{} {}",
        applied.stdout,
        applied.stderr
    );
    assert_eq!(document(&applied)["stage"], "complete");
    assert_eq!(
        scratch.spawned(),
        "",
        "deregistering a bridge with a plugin, a helper, and a sink spawned something"
    );
    let archive = Path::new(&destination);
    let archive_tree = tree(archive);
    assert!(
        archive_tree.contains_key(Path::new("event-sinks.json"))
            && archive_tree.contains_key(Path::new("sink.token"))
            && archive_tree.contains_key(Path::new(".run.lock"))
            && archive_tree.contains_key(Path::new(".state.lock")),
        "the archive is missing its sink, token, or locks: {:?}",
        archive_tree.keys().collect::<Vec<_>>()
    );

    // Files the gap and reply rows name. The evidence is private,
    // as read_artifact_bytes requires, and its pins pass
    // valid_key; pin comparison stands after the gate.
    let evidence = scratch.root.join("evidence.json");
    write_private(&evidence, "{}\n", 0o600);
    let evidence = evidence.to_string_lossy().into_owned();
    let reply_file = scratch.root.join("reply.md");
    fs::write(&reply_file, "a reply the archive must refuse\n").expect("reply file");
    let reply_file = reply_file.to_string_lossy().into_owned();
    let config = scratch.root.join("bridge.json");
    write_private(
        &config,
        &serde_json::to_string_pretty(&scratch.configuration(true)).expect("config"),
        0o600,
    );
    let config = config.to_string_lossy().into_owned();
    let held = format!("{key}/1");
    // Every mutation that reaches its gate before it validates
    // anything else, so dummy targets are enough and none of them
    // spawns anything. Exit codes are not uniform, and each row
    // pins its own: jam and both latency mutations map the gate
    // error to a usage failure at 2, migrate-state prints its
    // refusal as JSON on stdout at 1, and everything else exits
    // 1 on stderr. The archive tree is compared after every row,
    // not the registry tree, because open-thread legitimately
    // creates the registry's chat-binding lock before it gates.
    let d = destination.as_str();
    let mut mutations: Vec<(&str, i32, Vec<String>)> = Vec::new();
    let mut mutation = |label: &'static str, code: i32, argv: &[&str]| {
        mutations.push((
            label,
            code,
            argv.iter().map(|word| word.to_string()).collect(),
        ));
    };
    mutation(
        "grant",
        1,
        &["grant", "--bridge-state", d, "users/guest", "--for", "12h"],
    );
    mutation("revoke", 1, &["revoke", "--bridge-state", d, "users/guest"]);
    mutation(
        "grant-limit",
        1,
        &["grant-limit", "--bridge-state", d, "--for", "7d"],
    );
    for name in ["retry-checkpoint-gap", "retry-boundary-gap"] {
        mutation(
            name,
            1,
            &[
                name,
                "--bridge-state",
                d,
                "--expected-gap-sha256",
                PIN,
                "--expected-checkpoint-sha256",
                PIN,
                "--expected-configuration-sha256",
                PIN,
                "--keep-cursor",
                "cursor",
                "--evidence-file",
                &evidence,
                "--evidence-sha256",
                PIN,
            ],
        );
    }
    mutation(
        "accept-checkpoint-boundary",
        1,
        &[
            "accept-checkpoint-boundary",
            "--bridge-state",
            d,
            "--expected-checkpoint-sha256",
            PIN,
            "--expected-configuration-sha256",
            PIN,
            "--keep-cursor",
            "cursor",
        ],
    );
    mutation(
        "repoint",
        1,
        &["repoint", "--bridge-state", d, "--agent", "coordinator"],
    );
    mutation(
        "latency --export",
        2,
        &["latency", "--bridge-state", d, "--export"],
    );
    mutation(
        "latency --backfill",
        2,
        &["latency", "--bridge-state", d, "--backfill"],
    );
    mutation(
        "jam",
        2,
        &[
            "jam",
            "--bridge-state",
            d,
            "--start",
            "45m",
            "--cause",
            "other",
        ],
    );
    mutation(
        "settle",
        1,
        &[
            "settle",
            "--bridge-state",
            d,
            &key,
            "--settle-as",
            "delivered",
        ],
    );
    mutation(
        "retire",
        1,
        &["retire", "--bridge-state", d, &key, "--reason", "stale"],
    );
    mutation(
        "held --send",
        1,
        &["held", "--bridge-state", d, "--send", &held],
    );
    mutation(
        "held --drop",
        1,
        &["held", "--bridge-state", d, "--drop", &held],
    );
    mutation("alarm ack", 1, &["alarm", "--bridge-state", d, "ack"]);
    mutation(
        "alarm ack --bridge-down",
        1,
        &["alarm", "--bridge-state", d, "ack", "--bridge-down"],
    );
    mutation(
        "alarm snooze",
        1,
        &["alarm", "--bridge-state", d, "snooze", "2h"],
    );
    mutation("alarm clear", 1, &["alarm", "--bridge-state", d, "clear"]);
    mutation(
        "publish",
        1,
        &[
            "publish",
            "--bridge-state",
            d,
            "--channel-id",
            "spaces/example",
            "--request-id",
            "123e4567-e89b-42d3-a456-426614174000",
            "hello",
        ],
    );
    mutation(
        "open-thread",
        1,
        &[
            "open-thread",
            "--bridge-state",
            d,
            "--agent",
            "coordinator",
            "--text",
            "hello",
        ],
    );
    mutation(
        "unbind",
        1,
        &["unbind", "--bridge-state", d, "--thread", THREAD],
    );
    mutation(
        "rebind-thread",
        1,
        &[
            "rebind-thread",
            "--bridge-state",
            d,
            "--thread",
            THREAD,
            "--agent",
            "coordinator",
        ],
    );
    // A dry plan fences too: it checks the fence by name where
    // the apply takes the gate.
    mutation(
        "rebind-thread --dry-run",
        1,
        &[
            "rebind-thread",
            "--bridge-state",
            d,
            "--thread",
            THREAD,
            "--agent",
            "coordinator",
            "--dry-run",
        ],
    );
    // Open takes the mutation gate as its first act after
    // inspecting, so neither of these reaches outbound
    // validation, a lease, a pane, or the plugin.
    mutation("tick", 1, &["tick", "--bridge-state", d]);
    mutation("run", 1, &["run", "--bridge-state", d]);
    mutation(
        "reply",
        1,
        &[
            "reply",
            "--bridge-state",
            d,
            "--request",
            &key,
            "--reply-id",
            &reply_id,
            "--file",
            &reply_file,
            "--keep-file",
        ],
    );
    mutation(
        "close",
        1,
        &["close", "--bridge-state", d, "--request", &key],
    );
    mutation("migrate-state", 1, &["migrate-state", "--bridge-state", d]);
    mutation(
        "migrate-state --apply",
        1,
        &["migrate-state", "--bridge-state", d, "--apply"],
    );
    for (label, code, argv) in &mutations {
        let run = scratch.chat(&argv.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(
            run.code,
            Some(*code),
            "{label}: {} {}",
            run.stdout,
            run.stderr
        );
        if label.starts_with("migrate-state") {
            let refusal = document(&run);
            assert_eq!(refusal["applied"], false, "{label}: {refusal}");
            assert!(
                refusal["refused"]
                    .as_str()
                    .is_some_and(|reason| reason.contains(FENCE)),
                "{label}: {refusal}"
            );
        } else {
            assert!(
                run.stderr.contains(FENCE),
                "{label} did not fence: {} {}",
                run.stdout,
                run.stderr
            );
            assert_eq!(run.stdout, "", "{label} printed a result");
        }
        assert_tree_unchanged(label, &archive_tree, &tree(archive));
        assert_eq!(scratch.spawned(), "", "{label} spawned something");
    }
    // Every read, against the same archive. An explicit
    // --bridge-state bypasses discovery, so the unclaimed archive
    // is reachable for help, thread, sent, late-blocks, held, and
    // alarm, and bindings reads an explicitly named state
    // directly instead of reporting it unchecked. Each row pins a
    // word its answer must carry, because exit 0 alone could be
    // an empty listing of the wrong bridge. Late-blocks builds a
    // transcript reader for the target; no record stands for the
    // coordinator, so the reader rests and the listing is its
    // empty sentence at 0, which the code says plainly:
    // record_hints and headless_events_dir both need the record.
    let mut reads: Vec<(&str, Vec<String>, &str)> = Vec::new();
    let mut read = |label: &'static str, argv: &[&str], marker: &'static str| {
        reads.push((
            label,
            argv.iter().map(|word| word.to_string()).collect(),
            marker,
        ));
    };
    read("quickstart", &["quickstart"], "# agentctl chat quickstart");
    read("userguide", &["userguide"], "durable event-driven");
    read("help", &["help"], "Answering a chat request");
    read("help reply", &["help", "reply"], "--reply-id");
    read(
        "help ID",
        &["help", "--bridge-state", d, &reply_id],
        "Chat request ",
    );
    read("status", &["status", "--bridge-state", d], "complete");
    read(
        "grants",
        &["grants", "--bridge-state", d, "--json"],
        "users/owner",
    );
    read(
        "health",
        &["health", "--bridge-state", d, "--json"],
        "deregistered",
    );
    read(
        "latency",
        &["latency", "--bridge-state", d, "--json"],
        "agentctl-chat-latency/v1",
    );
    read(
        "latency --by profile",
        &["latency", "--bridge-state", d, "--by", "profile", "--json"],
        "\"profiles\"",
    );
    read(
        "inspect",
        &["inspect", "--bridge-state", d, "--request", &key],
        THREAD,
    );
    read(
        "stranded",
        &["stranded", "--bridge-state", d, "--all", "--json"],
        "agentctl-chat-stranded/v1",
    );
    read(
        "thread",
        &["thread", "--bridge-state", d, "--thread", THREAD],
        REQUEST_WORDS,
    );
    read(
        "sent",
        &["sent", "--bridge-state", d, "--request", &key, "--json"],
        REPLY_WORDS,
    );
    read(
        "late-blocks",
        &["late-blocks", "--bridge-state", d],
        "no late continuation blocks",
    );
    read(
        "held",
        &["held", "--bridge-state", d, "--json"],
        REPLY_WORDS,
    );
    read(
        "alarm",
        &["alarm", "--bridge-state", d, "--json"],
        "agentctl-chat-alarm/v1",
    );
    read(
        "bindings",
        &["bindings", "--bridge-state", d, "coordinator", "--json"],
        "agentctl-chat-bindings/v1",
    );
    read(
        "binding-health",
        &["binding-health", "--bridge-state", d, "--json"],
        "agentctl-chat-binding-health/v1",
    );
    read(
        "history",
        &["history", "--bridge-state", d, "--request", &key],
        REPLY_WORDS,
    );
    for (label, argv, marker) in &reads {
        let run = scratch.chat(&argv.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(run.code, Some(0), "{label}: {} {}", run.stdout, run.stderr);
        assert!(
            run.stdout.contains(*marker),
            "{label} did not answer from the archive ({marker:?} missing): {}",
            run.stdout
        );
        assert_tree_unchanged(label, &archive_tree, &tree(archive));
        assert_eq!(scratch.spawned(), "", "{label} spawned something");
    }
    // Context is the one read that cannot succeed on a current
    // archive, and working around that would hide it. The honest
    // claim is the same named refusal at 1 that the live bridge
    // gave, byte for byte, with the archive untouched.
    let context = scratch.chat(&["context", "--bridge-state", d, "--request", &key]);
    assert_eq!(context.code, Some(1), "{}", context.stdout);
    assert_eq!(context.stdout, "");
    assert_eq!(
        context.stderr, live_context.stderr,
        "context refused the archive differently from the live bridge"
    );
    assert_tree_unchanged("context", &archive_tree, &tree(archive));
    assert_eq!(scratch.spawned(), "");
    // The exempt row both ways: a dry run on the archive reports
    // the complete journal at 0 and changes nothing, beside the
    // same and differing applies the first test runs.
    let dry_archive = scratch.chat(&["deregister", "--bridge-state", d]);
    assert_eq!(
        dry_archive.code,
        Some(0),
        "{} {}",
        dry_archive.stdout,
        dry_archive.stderr
    );
    let dry_archive = document(&dry_archive);
    assert_eq!(dry_archive["stage"], "complete", "{dry_archive}");
    assert_eq!(dry_archive["applied"], true, "{dry_archive}");
    assert_tree_unchanged("deregister dry run", &archive_tree, &tree(archive));
    assert_eq!(scratch.spawned(), "");

    // Init --from gates the source before it even loads the
    // config, so the destination is never created and no sink or
    // token is copied out of the archive.
    let new_state = scratch.root.join("new-bridge");
    let new_arg = new_state.to_string_lossy().into_owned();
    let carried = scratch.chat(&[
        "init",
        "--bridge-state",
        &new_arg,
        "--config",
        &config,
        "--from",
        d,
    ]);
    assert_eq!(
        carried.code,
        Some(1),
        "{} {}",
        carried.stdout,
        carried.stderr
    );
    assert!(carried.stderr.contains(FENCE), "{}", carried.stderr);
    assert!(
        fs::symlink_metadata(&new_state).is_err(),
        "init --from created {}",
        new_state.display()
    );
    assert_tree_unchanged("init --from", &archive_tree, &tree(archive));
    assert_eq!(scratch.spawned(), "");

    // Launch needs its scaffolding, because it probes Herdr and
    // validates plugin and outbound authority before it fences.
    // The scripted Herdr records its two probes and answers them,
    // a recording codex stands on PATH, the discovered plugin and
    // the pinned helper satisfy validation, and the coordinator
    // is unregistered. The gate then refuses before any
    // coordinator or bridge spawns, which the marker proves: the
    // two probes are all it holds.
    #[cfg(target_os = "linux")]
    {
        write_private(
            &scratch.root.join("bin/herdr"),
            &format!(
                "#!/bin/sh\n\
                 echo \"herdr $@\" >> {marker}\n\
                 case \"$1 $2\" in\n\
                   \"pane get\")\n\
                     echo '{{\"result\":{{\"pane\":{{\"pane_id\":\"w1:p1\",\
                     \"workspace_id\":\"w1\",\"cwd\":\"/work\",\"agent\":null,\
                     \"agent_status\":\"unknown\"}}}}}}' ;;\n\
                   \"workspace get\")\n\
                     echo '{{\"result\":{{\"workspace\":{{\"workspace_id\":\"w1\",\
                     \"label\":\"subagents\"}}}}}}' ;;\n\
                   *) exit 1 ;;\n\
                 esac\n",
                marker = scratch.marker.display()
            ),
            0o700,
        );
        let launch = scratch.chat_env(
            &["launch", "--bridge-state", d, "--config", &config],
            &[
                ("HERDR_ENV", "1"),
                ("HERDR_PANE_ID", "w1:p1"),
                ("HERDR_WORKSPACE_ID", "w1"),
            ],
        );
        assert_eq!(launch.code, Some(1), "{} {}", launch.stdout, launch.stderr);
        assert!(
            launch.stderr.contains(FENCE),
            "launch did not fence: {} {}",
            launch.stdout,
            launch.stderr
        );
        assert_eq!(
            scratch.spawned(),
            "herdr pane get w1:p1\nherdr workspace get w1\n",
            "launch spawned past its two Herdr probes"
        );
        assert_tree_unchanged("launch", &archive_tree, &tree(archive));
        scratch.clear_marker();
    }
    // Init on the archive itself, with the same plugin and
    // helper authority. A headless target record makes it skip
    // the pane probe, so BridgeState::initialize and its fence
    // are what it reaches. The record goes in only now, after
    // launch needed the coordinator unregistered, and it is a
    // whole flat schema-1 record because load validates one.
    let agents = scratch.registry.join("agents");
    let coordinator = agents.join("coordinator");
    fs::create_dir_all(&coordinator).expect("agent directory");
    private(&agents, 0o700);
    private(&coordinator, 0o700);
    write_private(
        &coordinator.join("agent.json"),
        r#"{
          "name": "coordinator",
          "token": "0123456789abcdef0123456789abcdef",
          "harness": "claude",
          "cwd": "/work/project",
          "created_at": 1760000000.5,
          "schema": 1,
          "lifecycle": "running",
          "workspace_id": null,
          "tab_id": null,
          "pane_id": null,
          "session_agent": null,
          "session_value": null,
          "model": null,
          "resume": null,
          "arguments": [],
          "startup_warning": null,
          "effective_reasoning_effort": null,
          "error": null,
          "goal": null,
          "goal_delivery": null,
          "goal_session_id": null,
          "goal_command": null,
          "goal_messages": {},
          "goal_message_id": null,
          "adapter": "harness-wrapper",
          "mode": "headless",
          "backend": "herdr",
          "paused": false,
          "runtime_home": null,
          "pane_reported_by_agentctl": false,
          "custom_process_identity": null,
          "foreign_shell_identity": null,
          "terminal_id": null,
          "harness_identity": null,
          "name_history": [],
          "anchor_rule": null,
          "former_names": [],
          "native_session": null,
          "profile": null,
          "reasoning_effort": null,
          "slot": null,
          "slot_project": null,
          "slot_isolation": null,
          "environment_names": []
        }
        "#,
        0o600,
    );
    let init = scratch.chat(&["init", "--bridge-state", d, "--config", &config]);
    assert_eq!(init.code, Some(1), "{} {}", init.stdout, init.stderr);
    assert!(
        init.stderr.contains(FENCE),
        "init did not fence: {} {}",
        init.stdout,
        init.stderr
    );
    assert_eq!(init.stdout, "");
    assert_tree_unchanged("init", &archive_tree, &tree(archive));
    assert_eq!(scratch.spawned(), "", "init spawned something");
}
