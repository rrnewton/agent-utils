//! `chat health`: whether a bridge is working, in one line, and why (#677 chat-bridge-repoint).
//! It reads the bridge's records, `/proc/locks` and the registry, and asks Herdr about the target
//! agent's pane; it writes nothing and never contacts the chat provider.

use std::fmt::Write as _;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use crate::chat_runtime::{self, BridgeState, RequestTimes, UnsentReply};
use crate::subagents::{ManagedAgents, ManagedApi};

use super::{age_text, channel_lock, ChatServiceError};

/// Send attempts at which an unsent reply counts as a retry loop.
pub const RETRY_LOOP_ATTEMPTS: u64 = 20;
/// Silence after the last admitted owner request, with the event stream
/// carrying nothing, past which `chat health` calls the bridge deaf
/// (#1892: a bridge admitted nothing for six days while reporting ok).
pub const OWNER_SILENCE_AFTER: Duration = Duration::from_secs(48 * 60 * 60);
/// How long the owner rescan may be held back by the host listing budget
/// before `chat health` reports it (#1892).
pub const RESCAN_BUDGET_HOLD_AFTER: Duration = Duration::from_secs(30 * 60);
/// A budget hold counts as current only when its last log line is this fresh.
const RESCAN_BUDGET_HOLD_RECENT: Duration = Duration::from_secs(15 * 60);
/// An un-carried find counts as current only when its last log line is this fresh.
const UNCARRIED_FIND_RECENT: Duration = Duration::from_secs(24 * 60 * 60);
/// Bytes of the plugin diagnostics log's tail `chat health` reads.
const PLUGIN_LOG_TAIL_BYTES: u64 = 512 * 1024;
/// Age at which a captured reply that is still not sent counts as stuck.
const UNSENT_REPLY_STUCK: Duration = Duration::from_secs(10 * 60);
/// Requests each list in the report names before it counts the rest.
const MAX_LISTED: usize = 10;
/// Exit status of `chat health` when the bridge is down.
pub const EXIT_DOWN: i32 = 1;
/// Exit status of `chat health` when the bridge works with problems.
pub const EXIT_DEGRADED: i32 = 3;
/// Exit status of `chat health` when the service runs but its owner loop has stalled: the same
/// as down, since nothing is delivered or sent (#783 chat-reply-capture-miss).
pub const EXIT_STALLED: i32 = EXIT_DOWN;

/// `chat health` settings.
#[derive(Clone, Copy, Debug)]
pub struct HealthOptions {
    /// Age of the last provider commit past which the event stream counts as stale.
    pub stale_after: Duration,
}

/// One `chat health` report.
#[derive(Debug)]
pub struct Health {
    /// `ok`, `degraded`, `stalled`, `down` or `deregistered`.
    pub verdict: &'static str,
    /// The whole report, as `--json` prints it.
    pub document: Value,
    /// The report as text: the verdict line, then details.
    pub text: String,
}

impl Health {
    /// The command's exit status: 0 when ok or deregistered, [`EXIT_DEGRADED`],
    /// [`EXIT_STALLED`] or [`EXIT_DOWN`].
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        match self.verdict {
            "ok" | "deregistered" => 0,
            "degraded" => EXIT_DEGRADED,
            "stalled" => EXIT_STALLED,
            _ => EXIT_DOWN,
        }
    }
}

#[derive(Default)]
struct Problems {
    down: Vec<String>,
    stalled: Vec<String>,
    degraded: Vec<String>,
}

fn when(millis: Option<u64>, now: u64) -> String {
    millis.map_or_else(
        || "never".to_owned(),
        |at| {
            format!(
                "{} ({} ago)",
                chat_runtime::utc_timestamp(at),
                age_text(now.saturating_sub(at))
            )
        },
    )
}

fn short(key: &str) -> &str {
    key.get(..12).unwrap_or(key)
}

/// What Herdr and the registry say about the agent the bridge types into.
fn probe_target<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    agent: &str,
) -> (Value, Option<String>) {
    match manager.is_headless(agent) {
        Err(error) => (
            json!({"agent": agent, "alive": false, "problem": error.to_string()}),
            Some(format!(
                "target {agent} is not a usable registered agent: {error}"
            )),
        ),
        Ok(true) => match manager.status(agent) {
            Ok(status) => {
                let agent_status = status["agent_status"].as_str().unwrap_or("unknown");
                let alive = matches!(agent_status, "working" | "idle" | "starting");
                (
                    json!({"agent": agent, "headless": true, "status": agent_status, "alive": alive}),
                    (!alive).then(|| format!("headless target {agent} is {agent_status}")),
                )
            }
            Err(error) => (
                json!({"agent": agent, "headless": true, "alive": false, "problem": error.to_string()}),
                Some(format!(
                    "headless target {agent}'s status is unreadable: {error}"
                )),
            ),
        },
        Ok(false) if manager.is_cloud(agent).unwrap_or(false) => match manager.status(agent) {
            Ok(status) => {
                let agent_status = status["agent_status"].as_str().unwrap_or("unknown");
                let alive = matches!(agent_status, "working" | "idle" | "starting" | "waiting");
                (
                    json!({"agent": agent, "headless": false, "cloud": true, "status": agent_status, "alive": alive}),
                    (!alive).then(|| {
                        format!(
                            "agentcloud target {agent} is {agent_status}{}",
                            status["probe_error"]
                                .as_str()
                                .map(|error| format!(": {error}"))
                                .unwrap_or_default()
                        )
                    }),
                )
            }
            Err(error) => (
                json!({"agent": agent, "headless": false, "cloud": true, "alive": false, "problem": error.to_string()}),
                Some(format!(
                    "agentcloud target {agent}'s status is unreadable: {error}"
                )),
            ),
        },
        Ok(false) => match manager.pane_info(agent) {
            Ok(info) => {
                let problem = info.agent.is_none().then(|| {
                    format!(
                        "Herdr detects no agent harness in target {agent}'s pane {}",
                        info.pane_id
                    )
                });
                (
                    json!({
                        "agent": agent,
                        "headless": false,
                        "pane_id": info.pane_id,
                        "harness": info.agent,
                        "status": info.status,
                        "alive": true,
                    }),
                    problem,
                )
            }
            Err(error) => (
                json!({"agent": agent, "headless": false, "alive": false, "problem": error.to_string()}),
                Some(format!("target {agent}'s pane is not alive: {error}")),
            ),
        },
    }
}

/// Who holds each configured channel's lock.
fn channel_holders(configuration: &chat_runtime::BridgeConfiguration) -> Vec<Value> {
    let directory = channel_lock::lock_directory();
    configuration
        .channel_ids
        .iter()
        .map(|channel| {
            let path =
                channel_lock::lock_path(&directory, &configuration.subscription_plugin, channel);
            let holder = crate::lock_wait::holder_of(&path);
            let recorded: Option<Value> = std::fs::read_to_string(&path)
                .ok()
                .and_then(|text| serde_json::from_str(text.trim()).ok());
            json!({
                "channel_id": channel,
                "lock": path.display().to_string(),
                "holder_pid": holder,
                "holder_bridge_state": recorded.as_ref().and_then(|value| value["bridge_state"].as_str()),
            })
        })
        .collect()
}

/// The `event-sinks.json` of an older sibling state (`NAME.old-*`, the shape a
/// moved-aside state takes) when the live state configures no sinks: the sinks
/// were left behind by a re-initialisation, and the bridge pushes nothing.
fn stranded_sink_config(state_root: &Path) -> Option<PathBuf> {
    if state_root.join(crate::chat_event_sink::SINKS_FILE).exists() {
        return None;
    }
    let parent = state_root.parent()?;
    let live = state_root.file_name()?.to_str()?;
    let prefix = format!("{live}.old");
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(parent)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix))
        })
        .map(|path| path.join(crate::chat_event_sink::SINKS_FILE))
        .filter(|path| path.is_file())
        .collect();
    candidates.sort();
    candidates.into_iter().next()
}

/// The registry a bridge runs with, and how `chat health` learned it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BridgeRegistry {
    /// The registry directory.
    pub path: PathBuf,
    /// `service command line` or `bridge index`.
    pub source: &'static str,
}

/// The registry the bridge whose state is `state_root` runs with: the `--registry` argument of
/// its running `chat run` (resolved against that process's working directory), else the
/// registry that `chat run` recorded for the state in the bridge index; `None` when neither is
/// known (#791 chat-health-wrong-registry).
#[must_use]
pub fn bridge_registry(state_root: &Path) -> Option<BridgeRegistry> {
    if chat_runtime::deregister::journal_present(state_root) {
        return None;
    }
    let runner = BridgeState::inspect(state_root)
        .ok()
        .and_then(|state| state.runner_pid());
    if let Some(path) = runner.and_then(service_registry_argument) {
        return Some(BridgeRegistry {
            path,
            source: "service command line",
        });
    }
    crate::chat_lookup::registry_for_state(state_root).map(|path| BridgeRegistry {
        path,
        source: "bridge index",
    })
}

/// The `--registry` value of process `pid`'s command line, made absolute against its working
/// directory.
fn service_registry_argument(pid: u64) -> Option<PathBuf> {
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let argv: Vec<&[u8]> = cmdline.split(|byte| *byte == 0).collect();
    let value = argv.windows(2).find_map(|pair| {
        if pair[0] == b"--registry" {
            Some(pair[1])
        } else {
            pair[0].strip_prefix(b"--registry=")
        }
    })?;
    let value = PathBuf::from(std::ffi::OsStr::from_bytes(value));
    if value.as_os_str().is_empty() {
        return None;
    }
    if value.is_absolute() {
        return Some(value);
    }
    let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
    Some(cwd.join(value))
}

/// Which registry `chat health` probes the target in, and what it says about that.
#[derive(Clone, Debug)]
pub struct RegistryChoice {
    /// The registry to probe the target in.
    pub probe: PathBuf,
    /// The `registry` section of the report.
    pub document: Value,
    /// The report line, when the bridge's registry is not the one the command was given.
    pub line: Option<String>,
    /// Set when the bridge's registry differs and cannot be used: a target the given registry
    /// does not know is then reported as this mismatch, not as down.
    pub mismatch: Option<String>,
}

fn same_directory(left: &Path, right: &Path) -> bool {
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

/// Probe the target in the bridge's own registry when it is known and differs from `given`, the
/// registry this command was given, so a caller in another project does not see a working
/// bridge as down; `given` otherwise.
#[must_use]
pub fn choose_registry(given: &Path, bridge: Option<BridgeRegistry>) -> RegistryChoice {
    let document = |probe: &Path| {
        json!({
            "given": given,
            "bridge": bridge.as_ref().map(|found| &found.path),
            "bridge_source": bridge.as_ref().map(|found| found.source),
            "probed": probe,
        })
    };
    match bridge.as_ref() {
        Some(found) if !same_directory(&found.path, given) => {
            if found.path.is_dir() {
                RegistryChoice {
                    probe: found.path.clone(),
                    document: document(&found.path),
                    line: Some(format!(
                        "registry: the bridge runs with {} (from its {}), not {}, which this \
                         command was given; the target was looked up in the bridge's",
                        found.path.display(),
                        found.source,
                        given.display()
                    )),
                    mismatch: None,
                }
            } else {
                let mismatch = format!(
                    "registry mismatch: the bridge runs with {} (from its {}), which cannot be \
                     read here; the target was looked up in {}, which this command was given",
                    found.path.display(),
                    found.source,
                    given.display()
                );
                RegistryChoice {
                    probe: given.to_path_buf(),
                    document: document(given),
                    line: Some(mismatch.clone()),
                    mismatch: Some(mismatch),
                }
            }
        }
        _ => RegistryChoice {
            probe: given.to_path_buf(),
            document: document(given),
            line: None,
            mismatch: None,
        },
    }
}

/// What the bridge's plugin diagnostics log proves about the owner channel
/// (#1892), from lines every bridge already writes; no new persisted state.
#[derive(Clone, Copy, Debug, Default)]
struct PluginLogEvidence {
    /// Last `event N: request ...` line: the stream last carried a request.
    last_stream_request_at: Option<u64>,
    /// First and last `... the stream did not carry` find lines.
    first_uncarried_found_at: Option<u64>,
    last_uncarried_found_at: Option<u64>,
    /// The first `rescan: the host listing budget holds ...` line since the last rescan pass
    /// that made a listing call, and the last such line: a continuous hold (#2338). A pass that
    /// listed something between two holds ends the first, so intermittent back-offs between
    /// working passes never add up to one long hold.
    first_budget_hold_at: Option<u64>,
    last_budget_hold_at: Option<u64>,
}

/// Whether a plugin log message is a rescan pass that made at least one listing call:
/// `rescan: pass made N history and M thread listing call(s); ...` with N + M above zero.
fn productive_rescan_pass(message: &str) -> bool {
    let Some(rest) = message
        .split_once("rescan: pass made ")
        .map(|(_, rest)| rest)
    else {
        return false;
    };
    let number = |text: &str| -> Option<u64> {
        let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    let history = number(rest);
    let threads = rest
        .split_once(" history and ")
        .and_then(|(_, rest)| number(rest));
    matches!((history, threads), (Some(history), Some(threads)) if history + threads > 0)
}

/// [`PluginLogEvidence`] from the lines of a plugin diagnostics log, oldest first.
fn parse_plugin_log(text: &str) -> PluginLogEvidence {
    let mut evidence = PluginLogEvidence::default();
    for line in text.lines() {
        let Some((millis, message)) = line.split_once(' ') else {
            continue;
        };
        let Ok(at) = millis.parse::<u64>() else {
            continue;
        };
        if message.contains(": request ") {
            evidence.last_stream_request_at = Some(at);
        }
        if message.contains("the stream did not carry") {
            evidence.first_uncarried_found_at.get_or_insert(at);
            evidence.last_uncarried_found_at = Some(at);
        }
        if productive_rescan_pass(message) {
            evidence.first_budget_hold_at = None;
        }
        if message.contains("rescan: the host listing budget holds") {
            evidence.first_budget_hold_at.get_or_insert(at);
            evidence.last_budget_hold_at = Some(at);
        }
    }
    evidence
}

/// Read the tail of the plugin diagnostics log the bridge configuration
/// names (`backend_configuration.data.diagnostics_log`), when one is named
/// and readable. Lines are `<unix millis> slack-plugin: <message>`.
fn plugin_log_evidence(
    configuration: &chat_runtime::BridgeConfiguration,
) -> Option<PluginLogEvidence> {
    use std::io::{Read, Seek, SeekFrom};
    let path = configuration
        .backend_configuration
        .as_ref()?
        .data
        .get("diagnostics_log")?
        .as_str()?;
    let mut file = std::fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let start = length.saturating_sub(PLUGIN_LOG_TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    Some(parse_plugin_log(&text))
}

/// What `chat health` read, before it judges it.
struct Observed {
    configuration: chat_runtime::BridgeConfiguration,
    /// `chat status`'s document.
    status: Value,
    runner: Option<u64>,
    runner_comm: Option<String>,
    /// The runner lease is held, by a process this one cannot see (another PID namespace),
    /// when `runner` is `None` (#2338).
    runner_hidden: bool,
    /// [`channel_holders`].
    channels: Vec<Value>,
    checkpoint_age: Option<u64>,
    alive_age: Option<u64>,
    /// How long ago the owner loop last turned, with the stall bound it runs with.
    owner_loop: Option<(u64, Option<Duration>)>,
    /// [`probe_target`].
    target: (Value, Option<String>),
    times: Vec<RequestTimes>,
    unsent: Vec<UnsentReply>,
    /// [`stranded_sink_config`], as text.
    stranded_sinks: Option<String>,
    /// [`choose_registry`].
    registry: RegistryChoice,
    /// The target's harness and the conversation its record names, when its record is readable.
    binding: Option<(String, Option<String>)>,
    /// `reply-source.json`: where reply text comes from, and the capture misses.
    reply_source: Option<Value>,
    /// The replies a restart held back as stale.
    held: Vec<chat_runtime::HeldReply>,
    /// [`plugin_log_evidence`], when a log was named and readable.
    plugin_log: Option<PluginLogEvidence>,
    now: u64,
}

/// The health of a journal-bearing state (#3085), or `None` when no
/// journal stands. This reads the deregistration journal alone: no
/// bridge configuration, status, plugin log, channel lock, request,
/// registry record, target, or terminal backend is touched, so a
/// clean archive cannot fail on work it deliberately retired and a
/// damaged `bridge.json` cannot hide the journal. A valid complete
/// archive is `deregistered` at exit 0; an incomplete, corrupt,
/// future, or mismatched journal is `down` at exit 1, naming the
/// stage where one is known. The document keeps the live report's
/// keys, with null or empty facts where nothing was probed.
pub(crate) fn journal_health(
    state_root: &Path,
    given: &Path,
    options: HealthOptions,
) -> Option<Health> {
    journal_health_with_registry(
        state_root,
        json!({
            "given": given,
            "bridge": Value::Null,
            "bridge_source": Value::Null,
            "probed": Value::Null,
        }),
        options,
    )
}

fn journal_health_with_registry(
    state_root: &Path,
    mut registry: Value,
    options: HealthOptions,
) -> Option<Health> {
    registry["probed"] = Value::Null;
    use chat_runtime::deregister::Deregistration;
    let journal = chat_runtime::deregister::deregistration(state_root);
    let (verdict, deregistration, problem, headline) = match &journal {
        Deregistration::Absent => return None,
        Deregistration::Unreadable => {
            let problem = "its deregistration journal is unreadable (corrupt, future, or \
                           mismatched), stage unreadable; it is not a live bridge"
                .to_owned();
            (
                "down",
                json!({
                    "stage": "unreadable", "state": Value::Null, "bridge_id": Value::Null,
                    "destination": Value::Null, "reason": Value::Null, "author": Value::Null,
                    "deregistration_id": Value::Null,
                }),
                Some(problem.clone()),
                format!("chat health: DOWN: {problem}"),
            )
        }
        Deregistration::Valid(value) => {
            let stage = value["stage"].as_str().unwrap_or("unreadable");
            let destination = journal.destination();
            let shown = destination
                .as_ref()
                .map(|path| format!("{path:?}"))
                .unwrap_or_else(|| "an unknown destination".to_owned());
            let deregistration = json!({
                "stage": value["stage"],
                "state": value["plan"]["state"],
                "bridge_id": value["plan"]["bridge_id"],
                "destination": value["plan"]["destination"],
                "reason": value["reason"],
                "author": value["author"],
                "deregistration_id": value["deregistration_id"],
            });
            if stage == "complete" {
                (
                    "deregistered",
                    deregistration,
                    None,
                    format!(
                        "chat health: DEREGISTERED: a valid complete deregistration journal \
                         archives this bridge at {shown}; it is not a live bridge, and no \
                         target or terminal backend was probed"
                    ),
                )
            } else {
                let problem = format!(
                    "its deregistration is incomplete at stage {stage}, destination {shown}; \
                     it is not a live bridge, so rerun the original `chat deregister` apply \
                     command"
                );
                (
                    "down",
                    deregistration,
                    Some(problem.clone()),
                    format!("chat health: DOWN: {problem}"),
                )
            }
        }
    };
    let down: Vec<String> = problem.into_iter().collect();
    let document = json!({
        "schema": "agentctl-chat-health/v1",
        "verdict": verdict,
        "deregistration": deregistration,
        "problems": {"down": down, "stalled": [], "degraded": []},
        "owner_loop": {"last_turn_age_seconds": Value::Null, "stall_after_seconds": Value::Null},
        "service": Value::Null,
        "channels": [],
        "event_stream": {
            "last_item_age_seconds": Value::Null,
            "checkpoint_age_seconds": Value::Null,
            "stale_after_seconds": options.stale_after.as_secs(),
            "cursor_present": Value::Null,
            "runtime_evidence": Value::Null,
            "gap_reconcile": Value::Null,
        },
        "target": Value::Null,
        "last_admitted_at_millis": Value::Null,
        "owner_channel": {
            "last_stream_request_at_millis": Value::Null,
            "last_uncarried_found_at_millis": Value::Null,
            "rescan_budget_hold_first_at_millis": Value::Null,
            "rescan_budget_hold_last_at_millis": Value::Null,
            "silence_after_seconds": OWNER_SILENCE_AFTER.as_secs(),
            "rescan_budget_hold_after_seconds": RESCAN_BUDGET_HOLD_AFTER.as_secs(),
        },
        "last_delivered_at_millis": Value::Null,
        "last_reply_sent_at_millis": Value::Null,
        "requests": {
            "retained": Value::Null, "stalled": [], "uncertain": [],
            "delivered_unanswered": [],
        },
        "unsent_replies": Value::Null,
        "event_sinks": {"stranded_config": Value::Null},
        "retry_loop_attempts": RETRY_LOOP_ATTEMPTS,
        "reply_breaker": Value::Null,
        "service_health": Value::Null,
        "repoint": Value::Null,
        "registry": registry,
        "binding": Value::Null,
        "reply_source": Value::Null,
        "held_replies": Value::Null,
    });
    Some(Health {
        verdict,
        document,
        text: format!("{headline}\n"),
    })
}

/// Build the `chat health` report for the bridge state at `state_root`, with `manager` on the
/// registry `registry` chose ([`choose_registry`]).
pub fn health<A: ManagedApi + ?Sized>(
    state_root: &Path,
    manager: &ManagedAgents<'_, A>,
    options: HealthOptions,
    registry: RegistryChoice,
) -> Result<Health, ChatServiceError> {
    if let Some(report) =
        journal_health_with_registry(state_root, registry.document.clone(), options)
    {
        return Ok(report);
    }
    let state = BridgeState::inspect(state_root)?;
    let now = chat_runtime::unix_millis();
    let runner = state.runner_pid();
    let runner_hidden = runner.is_none() && state.runner_lease_held();
    let plugin_log = plugin_log_evidence(state.config());
    let observed = Observed {
        status: state.status()?,
        runner,
        runner_comm: runner.and_then(crate::lock_wait::comm_of),
        runner_hidden,
        channels: channel_holders(state.config()),
        checkpoint_age: state.checkpoint_age_millis(now),
        alive_age: state.provider_alive_age_millis(now),
        owner_loop: state.owner_loop_alive(now),
        target: probe_target(manager, &state.config().agent_name),
        times: state.request_times()?,
        unsent: state.unsent_replies()?,
        stranded_sinks: stranded_sink_config(state_root).map(|path| path.display().to_string()),
        configuration: state.config().clone(),
        binding: crate::chat_transcript::recorded_conversation(
            &registry.probe,
            &state.config().agent_name,
        ),
        reply_source: state.reply_source_record(),
        held: state.held_replies()?,
        plugin_log,
        registry,
        now,
    };
    // A journal that appeared during the reads wins over facts read
    // from a state that is no longer live.
    if let Some(report) =
        journal_health_with_registry(state_root, observed.registry.document.clone(), options)
    {
        return Ok(report);
    }
    Ok(assess(observed, options))
}

/// Bound readers in `chat health` (#3073): the lines to show, and what
/// degrades a running bridge. A reader with no readable source, a screen
/// that will not read, and either conflict degrade it, because a bound
/// agent unreadable for a day must not read healthy. Capture misses
/// degrade it by their own count, with late continuations counted apart
/// and never judged, as the target's are.
fn bound_health(record: &Value, running: bool) -> (Vec<String>, Vec<String>) {
    let mut lines = Vec::new();
    let mut degraded = Vec::new();
    for reader in record["readers"].as_array().into_iter().flatten() {
        let agent = reader["agent"].as_str().unwrap_or("?");
        let reason = reader["reason"].as_str().unwrap_or("source not recorded");
        lines.push(format!(
            "bound reply text: {agent}: {reason}{}",
            reader["screen_problem"]
                .as_str()
                .map(|problem| format!("; {problem}"))
                .unwrap_or_default()
        ));
        let late = reader["late_continuation_count"]
            .as_u64()
            .unwrap_or_else(|| {
                reader["capture_misses"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|miss| miss["kind"] == "late-continuation")
                    .count() as u64
            });
        if late > 0 {
            lines.push(format!(
                "late continuations: {late} late continuation block(s) of bound agent \
                 {agent} were not posted; `agentctl chat late-blocks` lists them"
            ));
        }
        if !running {
            continue;
        }
        if reader["source_available"] == Value::Bool(false) {
            degraded.push(format!(
                "bound agent {agent} has a reply reader but no readable source: {reason}"
            ));
        }
        if let Some(problem) = reader["screen_problem"].as_str() {
            degraded.push(format!("bound agent {agent}: {problem}"));
        }
        if reader["pane_conflict"] == Value::Bool(true) {
            degraded.push(format!(
                "bound agent {agent} shares its recorded pane with another registered \
                 agent, so that screen is not read"
            ));
        }
        if reader["transcript_conflict"] == Value::Bool(true) {
            degraded.push(format!(
                "bound agent {agent} shares its transcript or log with another reader, \
                 so that source is not trusted"
            ));
        }
        let misses: Vec<&Value> = reader["capture_misses"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|miss| miss["kind"] != "late-continuation")
            .collect();
        // The degraded count is its own field: the total also holds late
        // continuations, which the list below has already filtered out.
        let count = reader["degraded_miss_count"]
            .as_u64()
            .unwrap_or(misses.len() as u64);
        if count > 0 {
            degraded.push(format!(
                "{count} reply block(s) of bound agent {agent} were never captured or \
                 never printed (reply ID {}); warnings were sent",
                misses
                    .iter()
                    .take(MAX_LISTED)
                    .map(|miss| miss["reply_id"].as_str().unwrap_or("?"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    for problem in record["problems"].as_array().into_iter().flatten() {
        let line = format!(
            "bound agent {} has no reply reader ({}): {}",
            problem["stored_agent"].as_str().unwrap_or("?"),
            problem["problem"].as_str().unwrap_or("unknown"),
            problem["detail"].as_str().unwrap_or("no detail recorded")
        );
        if running {
            degraded.push(line.clone());
        }
        lines.push(line);
    }
    (lines, degraded)
}

/// Judge what `chat health` read.
fn assess(observed: Observed, options: HealthOptions) -> Health {
    let Observed {
        configuration,
        status,
        runner,
        runner_comm,
        runner_hidden,
        channels,
        checkpoint_age,
        alive_age,
        owner_loop,
        target: (target, target_problem),
        times,
        unsent,
        stranded_sinks,
        registry,
        binding,
        reply_source,
        held,
        plugin_log,
        now,
    } = observed;
    let configuration = &configuration;
    let mut problems = Problems::default();
    // A record written while the bridge served another agent says nothing about this one: the
    // service writes this agent's at its next scan (#852 unknown-tui-bridge).
    let stale_source_agent = reply_source
        .as_ref()
        .and_then(|record| record["agent"].as_str())
        .filter(|agent| *agent != configuration.agent_name)
        .map(str::to_owned);
    let reply_source = reply_source.filter(|_| stale_source_agent.is_none());
    // Running, whether or not this process can see the runner (#2338).
    let running = runner.is_some() || runner_hidden;
    let process = match runner {
        Some(pid) => json!({"running": true, "pid": pid, "comm": runner_comm}),
        None if runner_hidden => json!({"running": true, "pid": null, "visible": false}),
        None => {
            problems
                .down
                .push("no chat run holds this state (its runner lock is free)".to_owned());
            json!({"running": false})
        }
    };
    for channel in &channels {
        let id = channel["channel_id"].as_str().unwrap_or("?");
        let other = channel["holder_bridge_state"]
            .as_str()
            .map(|state| format!(", state {state}"))
            .unwrap_or_default();
        match (channel["holder_pid"].as_u64(), runner) {
            (Some(pid), Some(runner)) if pid != runner => problems.down.push(format!(
                "channel {id} is held by another bridge (process {pid}{other})"
            )),
            (Some(pid), None) => problems.down.push(format!(
                "channel {id} is held by another bridge (process {pid}{other}) while this state \
                 has no running service"
            )),
            _ => {}
        }
    }

    // #2338: a full request store holds new messages uncommitted, unacknowledged; nearly full
    // means the reply windows are not keeping up.
    let capacity = &status["request_capacity"];
    if let Some(hold) = capacity["hold"].as_object() {
        problems.down.push(format!(
            "new owner messages are held: the request store is full ({} of {} requests kept), \
             {} new message(s) wait uncommitted since {} ({} refusal(s)); they are admitted as \
             soon as space frees (old answered requests: `agentctl chat close --request KEY`)",
            hold.get("request_count")
                .and_then(Value::as_u64)
                .unwrap_or_default(),
            hold.get("max_requests")
                .and_then(Value::as_u64)
                .unwrap_or_default(),
            hold.get("waiting_messages")
                .and_then(Value::as_u64)
                .unwrap_or_default(),
            when(hold.get("held_since_millis").and_then(Value::as_u64), now),
            hold.get("refusals")
                .and_then(Value::as_u64)
                .unwrap_or_default(),
        ));
    } else if let (Some(count), Some(limit)) = (
        capacity["request_count"].as_u64(),
        capacity["max_requests"].as_u64(),
    ) {
        let high = capacity["reply_windows"]["high_water_percent"]
            .as_u64()
            .unwrap_or(chat_runtime::reply_windows::DEFAULT_HIGH_WATER_PERCENT);
        if limit > 0 && count.saturating_mul(100) >= limit.saturating_mul(high) {
            problems.degraded.push(format!(
                "the request store is nearly full: {count} of {limit} requests kept (warned \
                 from {high}%)"
            ));
        }
    }
    let stale_millis = u64::try_from(options.stale_after.as_millis()).unwrap_or(u64::MAX);
    if status["runtime_evidence"]["healthy"] == Value::Bool(false) {
        problems.down.push(format!(
            "the event stream stopped: {}",
            status["runtime_evidence"]["basis"]
                .as_str()
                .unwrap_or("see chat status")
        ));
    } else if running && alive_age.is_some_and(|age| age > stale_millis) {
        problems.degraded.push(format!(
            "the event stream has delivered nothing, not even a heartbeat, for {} (stale after \
             {})",
            age_text(alive_age.unwrap_or(0)),
            age_text(stale_millis)
        ));
    }
    // #2440 D5: a provider gap the bridge kept running through, whose window is reconciled from
    // the provider's history; shown for a day, degraded until it is finished.
    let reconcile = &status["gap_reconcile"];
    if reconcile["finished"] == Value::Bool(false) {
        let mut line = format!(
            "the chat provider lost events in a gap ({}); the bridge kept running and is \
             admitting the window's messages ({}) from the channel's history",
            reconcile["reasons"]
                .as_array()
                .map(|reasons| reasons
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("; "))
                .unwrap_or_default(),
            reconcile["window"].as_str().unwrap_or("unknown window"),
        );
        if reconcile["window_exceeds_history"] == Value::Bool(true) {
            line.push_str(
                "; part of the window is older than that history and cannot be backfilled",
            );
        }
        if reconcile["agent_told"] != Value::Bool(true) {
            line.push_str("; the agent has not been given the alarm yet");
        }
        problems.degraded.push(line);
    }
    for (field, label) in [
        ("subscription_down", "the chat subscription is down"),
        ("send_path_down", "the reply send path is down"),
    ] {
        let value = &status["delivery_alarm"][field];
        if !value.is_null() {
            problems.degraded.push(format!("{label}: {value}"));
        }
    }
    if !status["service_health"]["owner_loop"].is_null() {
        problems.degraded.push(format!(
            "the owner loop is failing: {}",
            status["service_health"]["owner_loop"]["last_error"]
                .as_str()
                .unwrap_or("see chat status")
        ));
    }

    if let Some(problem) = target_problem {
        // Looked up in a registry the bridge does not use, an unknown or dead target says
        // nothing about the bridge: report the mismatch, not down (#791).
        match registry.mismatch.as_ref() {
            Some(mismatch) => problems.degraded.push(format!("{mismatch} ({problem})")),
            None => problems.down.push(problem),
        }
    }
    if let Some(old) = &stranded_sinks {
        problems.degraded.push(format!(
            "event sinks are configured in the older state {old} but not in this state, so \
             posts are not pushed to them; carry them over with `chat init --from` on the old \
             state directory, or copy its event-sinks.json and token files here"
        ));
    }

    // A coordinator whose record names no conversation may have its transcript found only by
    // discovery, or not at all, which leaves reply text to its screen (#783
    // chat-reply-capture-miss).
    let headless = target["headless"].as_bool() == Some(true);
    let source = reply_source.as_ref().map(|record| &record["source"]);
    let binding_line = match (&binding, headless) {
        (Some((harness, None)), false) if agent_harness::transcript(harness).is_some() => {
            let agent = &configuration.agent_name;
            let found_by_record = source.is_some_and(|source| {
                !source["path"].is_null() && source["discovered"] != Value::Bool(true)
            });
            let reading = match source {
                None => "the running service records no reply source, so its transcript may not \
                         be found and reply text may come only from its screen"
                    .to_owned(),
                Some(source) if source["path"].is_null() => {
                    "no transcript of it was found, so reply text comes only from its screen"
                        .to_owned()
                }
                Some(source) => format!(
                    "the bridge reads its transcript {} ({})",
                    source["path"].as_str().unwrap_or("?"),
                    source["evidence"].as_str().unwrap_or("?")
                ),
            };
            let remedy = match source.and_then(|source| source["unbound_session"].as_str()) {
                Some(session) => format!(
                    "; the bridge binds conversation {session}, which a live process names, \
                     once the record's locks are free"
                ),
                None => format!("; bind it with `agentctl bind-session {agent} SESSION_ID`"),
            };
            let line = format!("target {agent} has no native session binding: {reading}{remedy}");
            if !found_by_record {
                problems.degraded.push(line.clone());
            }
            Some(line)
        }
        _ => None,
    };
    let misses: Vec<&Value> = reply_source
        .as_ref()
        .and_then(|record| record["capture_misses"].as_array())
        .map(|misses| misses.iter().collect())
        .unwrap_or_default();
    // Late continuations are counted, never a degraded verdict (#2205, 1539).
    let (late_misses, misses): (Vec<&Value>, Vec<&Value>) = misses
        .into_iter()
        .partition(|miss| miss["kind"] == "late-continuation");
    let late_line = (running && !late_misses.is_empty()).then(|| {
        format!(
            "late continuations: {} late continuation block(s) of {} were not posted; \
             `agentctl chat late-blocks` lists them",
            late_misses.len(),
            configuration.agent_name
        )
    });
    let bound_sources = status["bound_reply_sources"]
        .as_object()
        .filter(|record| record["agent"] == configuration.agent_name)
        .map(|_| status["bound_reply_sources"].clone());
    let (bound_lines, bound_degraded) = bound_sources
        .as_ref()
        .map_or_else(Default::default, |record| bound_health(record, running));
    problems.degraded.extend(bound_degraded);
    if running && !misses.is_empty() {
        problems.degraded.push(format!(
            "{} reply block(s) in {}'s transcript were never captured or never printed \
             (reply ID {}); warnings were sent",
            misses.len(),
            configuration.agent_name,
            misses
                .iter()
                .take(MAX_LISTED)
                .map(|miss| miss["reply_id"].as_str().unwrap_or("?"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    let last = |pick: fn(&RequestTimes) -> Option<u64>| times.iter().filter_map(pick).max();
    let last_admitted = last(|request| Some(request.admitted_at_millis));

    // #1892: a running bridge that has admitted no owner request for
    // OWNER_SILENCE_AFTER while its stream carried nothing (the rescan
    // still finds messages the stream did not carry) is deaf, not ok; so
    // is an owner rescan held back by the listing budget past
    // RESCAN_BUDGET_HOLD_AFTER. Both signals are lines the plugin already
    // writes, so a pinned older bridge is judged the same way.
    if running {
        if let Some(evidence) = plugin_log {
            let silence_millis = u64::try_from(OWNER_SILENCE_AFTER.as_millis()).unwrap_or(u64::MAX);
            let admitted_silent = match last_admitted {
                Some(at) => now.saturating_sub(at) > silence_millis,
                None => evidence
                    .first_uncarried_found_at
                    .zip(evidence.last_uncarried_found_at)
                    .is_some_and(|(first, last)| last.saturating_sub(first) > silence_millis),
            };
            let stream_silent = evidence
                .last_stream_request_at
                .is_none_or(|at| now.saturating_sub(at) > silence_millis);
            let finds_current = evidence.last_uncarried_found_at.is_some_and(|at| {
                now.saturating_sub(at)
                    <= u64::try_from(UNCARRIED_FIND_RECENT.as_millis()).unwrap_or(u64::MAX)
            });
            if admitted_silent && stream_silent && finds_current {
                problems.degraded.push(format!(
                    "no owner request admitted {} while the event stream carried nothing \
                     (the rescan still finds messages the stream did not carry; last \
                     stream-carried request {})",
                    last_admitted.map_or_else(
                        || "ever".to_owned(),
                        |at| format!("for {}", age_text(now.saturating_sub(at)))
                    ),
                    when(evidence.last_stream_request_at, now)
                ));
            }
            if let (Some(first), Some(last)) =
                (evidence.first_budget_hold_at, evidence.last_budget_hold_at)
            {
                let held_for = last.saturating_sub(first);
                let hold_after =
                    u64::try_from(RESCAN_BUDGET_HOLD_AFTER.as_millis()).unwrap_or(u64::MAX);
                let hold_recent =
                    u64::try_from(RESCAN_BUDGET_HOLD_RECENT.as_millis()).unwrap_or(u64::MAX);
                if held_for > hold_after && now.saturating_sub(last) <= hold_recent {
                    problems.degraded.push(format!(
                        "the owner rescan has been held back by the host listing budget for \
                         {} (last hold {} ago)",
                        age_text(held_for),
                        age_text(now.saturating_sub(last))
                    ));
                }
            }
        }
    }
    let last_delivered = last(|request| request.delivered_at_millis);
    let last_replied = last(|request| request.last_reply_sent_at_millis);

    // The alarm lists every request not typed, uncertain ones too; those are reported below.
    let stalled: Vec<Value> = status["delivery_alarm"]["stalled"]
        .as_array()
        .map(|stalled| {
            stalled
                .iter()
                .filter(|entry| entry["phase"] != "delivery_uncertain")
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    if !stalled.is_empty() {
        problems.degraded.push(format!(
            "{} request(s) not typed into {} after {} or more",
            stalled.len(),
            configuration.agent_name,
            age_text(
                status["delivery_alarm"]["stall_after_seconds"]
                    .as_u64()
                    .unwrap_or(0)
                    .saturating_mul(1_000)
            )
        ));
    }
    let uncertain: Vec<&RequestTimes> = times
        .iter()
        .filter(|request| request.phase == "delivery_uncertain" && request.settlement.is_none())
        .collect();
    if !uncertain.is_empty() {
        problems.degraded.push(format!(
            "{} request(s) with uncertain delivery, not retyped",
            uncertain.len()
        ));
    }
    let awaiting: Vec<&RequestTimes> = times
        .iter()
        .filter(|request| {
            request.phase == "delivered" && request.replies_captured == 0 && !request.replies_closed
        })
        .collect();

    let loops: Vec<&UnsentReply> = unsent
        .iter()
        .filter(|reply| {
            reply
                .send_attempts
                .is_some_and(|count| count >= RETRY_LOOP_ATTEMPTS)
                || reply.send_permanent_failure.is_some()
        })
        .collect();
    for reply in &loops {
        problems.degraded.push(match &reply.send_permanent_failure {
            Some(reason) => format!(
                "reply {} of request {} will not be sent: {reason}",
                reply.ordinal,
                short(&reply.key)
            ),
            None => format!(
                "reply {} of request {} retried {} times (last failure: {})",
                reply.ordinal,
                short(&reply.key),
                reply.send_attempts.unwrap_or(0),
                reply.last_send_failure_code.as_deref().unwrap_or("unknown")
            ),
        });
    }
    // Held replies wait for the coordinator on purpose: they are reported below, not as stuck
    // (#781 chat-no-stale-replies-on-restart).
    if !held.is_empty() {
        problems.degraded.push(format!(
            "{} reply(ies) held back as stale after a restart, waiting for the coordinator to send \
             or drop each (`agentctl chat held`)",
            held.len()
        ));
    }
    let stuck_millis = u64::try_from(UNSENT_REPLY_STUCK.as_millis()).unwrap_or(u64::MAX);
    let stuck_replies = unsent
        .iter()
        .filter(|reply| {
            !held
                .iter()
                .any(|entry| entry.key == reply.key && entry.ordinal == reply.ordinal)
        })
        .filter(|reply| {
            !loops
                .iter()
                .any(|looping| looping.key == reply.key && looping.ordinal == reply.ordinal)
                && reply
                    .captured_at_millis
                    .is_some_and(|at| now.saturating_sub(at) > stuck_millis)
        })
        .count();
    if stuck_replies > 0 {
        problems.degraded.push(format!(
            "{stuck_replies} captured repl(ies) unsent for more than {}",
            age_text(stuck_millis)
        ));
    }
    // #2420 D1: the breaker paces a busy thread, never holds it; only a reply paced longer than
    // PACED_VISIBLE_AFTER_SECONDS, or a runaway thread, is a problem worth naming.
    let longest_paced = status["reply_breaker"]["paced_waiting"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|paced| paced["waiting_seconds"].as_u64())
        .max()
        .unwrap_or(0);
    if longest_paced > crate::chat_runtime::PACED_VISIBLE_AFTER_SECONDS {
        problems.degraded.push(format!(
            "a reply has been paced for {longest_paced} s by the reply post-rate breaker"
        ));
    }
    let runaways = status["reply_breaker"]["runaways"]
        .as_array()
        .map_or(0, Vec::len);
    if runaways > 0 {
        problems.degraded.push(format!(
            "{runaways} thread(s) sent replies like a loop (more than 60 in 10 minutes); they are \
             paced, never stopped"
        ));
    }
    // Duplicate suppression (chat-fallback-dedup) holds only identical sends, distinctly
    // from pacing: name it so a held duplicate is not read as a pacing stall. Status
    // lists a hold only once a third identical attempt recorded its trip, so two
    // identical sends alone never degrade health.
    let identical_holds = status["reply_breaker"]["identical_holds"]
        .as_array()
        .map_or(0, Vec::len);
    if identical_holds > 0 {
        problems.degraded.push(format!(
            "{identical_holds} identical repl(ies) held by duplicate suppression (the same reply \
             sent repeatedly to one thread); different replies still go out"
        ));
    }
    if let Some(pending) = status["repoint"]["pending"].as_object() {
        problems.degraded.push(format!(
            "a repoint to {} requested by {} is not applied yet",
            pending
                .get("agent_name")
                .and_then(Value::as_str)
                .unwrap_or("?"),
            pending
                .get("requested_by")
                .and_then(Value::as_str)
                .unwrap_or("?")
        ));
    }

    // A running service whose owner loop has not turned for its stall bound delivers and sends
    // nothing, whatever its saved records say.
    if let (true, Some((age, Some(bound)))) = (running, owner_loop) {
        if u128::from(age) > bound.as_millis() {
            problems.stalled.push(format!(
                "the owner loop of {} has not turned for {} (bound {}); chat run stops and its \
                 unit starts it again",
                runner.map_or_else(
                    || "the service".to_owned(),
                    |pid| format!("service process {pid}")
                ),
                age_text(age),
                age_text(u64::try_from(bound.as_millis()).unwrap_or(u64::MAX))
            ));
        }
    }
    // A journal never reaches here: `health` judges it alone,
    // before and after the live reads.
    let verdict = if !problems.down.is_empty() {
        "down"
    } else if !problems.stalled.is_empty() {
        "stalled"
    } else if !problems.degraded.is_empty() {
        "degraded"
    } else {
        "ok"
    };
    let headline = match verdict {
        "ok" => {
            let into = target["pane_id"]
                .as_str()
                .map(|pane| format!(" in pane {pane}"))
                .unwrap_or_default();
            format!(
                "chat health: OK: typing into {}{into}; last request admitted {}",
                configuration.agent_name,
                last_admitted
                    .map(|at| format!("{} ago", age_text(now.saturating_sub(at))))
                    .unwrap_or_else(|| "never".to_owned())
            )
        }
        verdict => format!(
            "chat health: {}: {}",
            verdict.to_ascii_uppercase(),
            problems
                .down
                .iter()
                .chain(&problems.stalled)
                .chain(&problems.degraded)
                .cloned()
                .collect::<Vec<_>>()
                .join("; ")
        ),
    };

    let mut text = headline;
    text.push('\n');
    if let Some(line) = registry.line.as_ref() {
        let _ = writeln!(text, "{line}");
    }
    let _ = writeln!(
        text,
        "service: {}",
        match runner {
            Some(pid) => format!(
                "running, process {pid}{}",
                process["comm"]
                    .as_str()
                    .map(|comm| format!(" ({comm})"))
                    .unwrap_or_default()
            ),
            None if runner_hidden => "running, its process not visible from here (another PID \
                 namespace: its runner lease is held)"
                .to_owned(),
            None => "not running".to_owned(),
        }
    );
    for channel in &channels {
        let _ = writeln!(
            text,
            "channel {}: {}",
            channel["channel_id"].as_str().unwrap_or("?"),
            match channel["holder_pid"].as_u64() {
                Some(pid) if Some(pid) == runner => "served by this bridge".to_owned(),
                Some(pid) => format!("held by process {pid}"),
                None if runner_hidden => "holder not visible from here".to_owned(),
                None if runner.is_some() =>
                    "lock not held (the running build predates one bridge per channel)".to_owned(),
                None => "no bridge".to_owned(),
            }
        );
    }
    let _ = writeln!(
        text,
        "event stream: last item {}; checkpoint written {}; cursor {}",
        match alive_age {
            Some(age) => when(Some(now.saturating_sub(age)), now),
            None => "unknown (the service build records none)".to_owned(),
        },
        when(checkpoint_age.map(|age| now.saturating_sub(age)), now),
        if status["cursor_present"] == Value::Bool(true) {
            "saved"
        } else {
            "none yet"
        }
    );
    let _ = writeln!(
        text,
        "target: {}{}{}",
        configuration.agent_name,
        match (target["headless"].as_bool(), target["pane_id"].as_str()) {
            (Some(true), _) => " (headless)".to_owned(),
            (_, Some(pane)) => format!(
                " in pane {pane} ({}, {})",
                target["harness"].as_str().unwrap_or("no harness"),
                target["status"].as_str().unwrap_or("unknown")
            ),
            _ => String::new(),
        },
        if target["alive"] == Value::Bool(true) {
            ""
        } else {
            ": NOT ALIVE"
        }
    );
    if let Some(line) = &binding_line {
        let _ = writeln!(text, "{line}");
    }
    if let Some(line) = &late_line {
        let _ = writeln!(text, "{line}");
    }
    for entry in held.iter().take(MAX_LISTED) {
        let _ = writeln!(
            text,
            "  held: {} captured {}: {}",
            entry.handle(),
            when(Some(entry.captured_at_millis), now),
            entry.reason.describe()
        );
    }
    if let Some(source) = source {
        let _ = writeln!(
            text,
            "reply text: {}",
            match source["path"].as_str() {
                Some(path) => format!(
                    "transcript {path} ({}){}",
                    source["evidence"].as_str().unwrap_or("?"),
                    if source["discovered"] == Value::Bool(true) {
                        ", discovered"
                    } else {
                        ""
                    }
                ),
                None if source["session_history"] == Value::Bool(true) => format!(
                    "the agentcloud session's history: {}",
                    source["evidence"].as_str().unwrap_or("?")
                ),
                None if source["evidence"].as_str()
                    == Some(crate::chat_transcript::HEADLESS_NO_LOG_EVIDENCE) =>
                {
                    format!(
                        "the headless event log when it appears: {}",
                        crate::chat_transcript::HEADLESS_NO_LOG_EVIDENCE
                    )
                }
                None => format!(
                    "the screen only: {}",
                    source["evidence"]
                        .as_str()
                        .unwrap_or("no transcript was found")
                ),
            }
        );
    } else if let Some(previous) = &stale_source_agent {
        let _ = writeln!(
            text,
            "reply text: not looked for yet: the recorded source is the previous agent \
             {previous}'s, and the service records {}'s at its next scan",
            configuration.agent_name
        );
    }
    for line in &bound_lines {
        let _ = writeln!(text, "{line}");
    }
    let _ = writeln!(text, "last admitted: {}", when(last_admitted, now));
    let _ = writeln!(text, "last delivered: {}", when(last_delivered, now));
    let _ = writeln!(text, "last reply sent: {}", when(last_replied, now));
    let _ = writeln!(
        text,
        "requests: {} retained; {} stalled; {} uncertain; {} delivered and unanswered; {} \
         unsent repl(ies)",
        times.len(),
        stalled.len(),
        uncertain.len(),
        awaiting.len(),
        unsent.len()
    );
    for request in uncertain.iter().take(MAX_LISTED) {
        let _ = writeln!(
            text,
            "  uncertain {}: {}",
            short(&request.key),
            request
                .delivery_error
                .as_deref()
                .map(|detail| detail.chars().take(240).collect::<String>())
                .unwrap_or_default()
        );
    }
    for reply in loops.iter().take(MAX_LISTED) {
        let _ = writeln!(
            text,
            "  retry loop: reply {} of {}: {} attempts, last failure {}",
            reply.ordinal,
            short(&reply.key),
            reply.send_attempts.unwrap_or(0),
            reply.last_send_failure_code.as_deref().unwrap_or("unknown")
        );
    }
    // Said once here, beside the warning each reply earns (#694). Every message still goes out,
    // so it changes no verdict.
    let unlinked = BridgeState::unlinked_references(configuration);
    if let Some(why) = &unlinked {
        let _ = writeln!(text, "links: {why}");
    }
    if let Some(last) = status["repoint"]["last"].as_object() {
        let _ = writeln!(
            text,
            "last repoint: {} -> {} by {}, {}",
            last.get("previous_agent")
                .and_then(Value::as_str)
                .unwrap_or("?"),
            last.get("agent_name")
                .and_then(Value::as_str)
                .unwrap_or("?"),
            last.get("requested_by")
                .and_then(Value::as_str)
                .unwrap_or("?"),
            when(last.get("applied_at_millis").and_then(Value::as_u64), now)
        );
    }

    let document = json!({
        "schema": "agentctl-chat-health/v1",
        "verdict": verdict,
        "deregistration": status["deregistration"],
        "unlinked_references": unlinked,
        "problems": {
            "down": problems.down,
            "stalled": problems.stalled,
            "degraded": problems.degraded,
        },
        "owner_loop": {
            "last_turn_age_seconds": owner_loop.map(|(age, _)| age / 1_000),
            "stall_after_seconds": owner_loop.and_then(|(_, bound)| bound).map(|bound| bound.as_secs()),
        },
        "service": process,
        "channels": channels,
        "event_stream": {
            "last_item_age_seconds": alive_age.map(|age| age / 1_000),
            "checkpoint_age_seconds": checkpoint_age.map(|age| age / 1_000),
            "stale_after_seconds": options.stale_after.as_secs(),
            "cursor_present": status["cursor_present"],
            "runtime_evidence": status["runtime_evidence"],
            "gap_reconcile": status["gap_reconcile"],
        },
        "target": target,
        "last_admitted_at_millis": last_admitted,
        "owner_channel": {
            "last_stream_request_at_millis": plugin_log.and_then(|evidence| evidence.last_stream_request_at),
            "last_uncarried_found_at_millis": plugin_log.and_then(|evidence| evidence.last_uncarried_found_at),
            "rescan_budget_hold_first_at_millis": plugin_log.and_then(|evidence| evidence.first_budget_hold_at),
            "rescan_budget_hold_last_at_millis": plugin_log.and_then(|evidence| evidence.last_budget_hold_at),
            "silence_after_seconds": OWNER_SILENCE_AFTER.as_secs(),
            "rescan_budget_hold_after_seconds": RESCAN_BUDGET_HOLD_AFTER.as_secs(),
        },
        "last_delivered_at_millis": last_delivered,
        "last_reply_sent_at_millis": last_replied,
        "requests": {
            "retained": times.len(),
            "stalled": stalled,
            "uncertain": uncertain.iter().map(|request| json!({
                "key": request.key,
                "admitted_at_millis": request.admitted_at_millis,
                "detail": request.delivery_error,
            })).collect::<Vec<_>>(),
            "delivered_unanswered": awaiting.iter().map(|request| json!({
                "key": request.key,
                "delivered_at_millis": request.delivered_at_millis,
            })).collect::<Vec<_>>(),
        },
        "unsent_replies": unsent,
        "event_sinks": {"stranded_config": stranded_sinks},
        "retry_loop_attempts": RETRY_LOOP_ATTEMPTS,
        "reply_breaker": status["reply_breaker"],
        "service_health": status["service_health"],
        "repoint": status["repoint"],
        "registry": registry.document,
        "binding": binding.as_ref().map(|(harness, session)| json!({
            "harness": harness,
            "native_session": session,
        })),
        "reply_source": reply_source,
        "bound_reply_sources": bound_sources,
        "held_replies": held,
    });
    Health {
        verdict,
        document,
        text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;

    fn configuration() -> chat_runtime::BridgeConfiguration {
        serde_json::from_value(json!({
            "subscription_plugin": "fixture",
            "channel_ids": ["C1"],
            "allowed_senders": ["U1"],
            "agent_name": "coord",
            "agent_label": "coord",
            "outbound_enabled": false,
            "ack_reaction": null
        }))
        .expect("configuration")
    }

    fn healthy() -> Observed {
        Observed {
            configuration: configuration(),
            status: json!({
                "cursor_present": true,
                "runtime_evidence": {"healthy": true, "basis": "fine"},
                "delivery_alarm": {
                    "stall_after_seconds": 60,
                    "stalled": [],
                    "subscription_down": null,
                    "send_path_down": null,
                },
                "service_health": {"owner_loop": null},
                "reply_breaker": {"held_threads": []},
                "repoint": {"pending": null, "last": null},
            }),
            runner: Some(42),
            runner_comm: Some("agentctl".to_owned()),
            runner_hidden: false,
            channels: vec![
                json!({"channel_id": "C1", "lock": "/l", "holder_pid": 42, "holder_bridge_state": "/s"}),
            ],
            checkpoint_age: Some(5_000),
            alive_age: Some(10_000),
            owner_loop: Some((2_000, Some(Duration::from_secs(300)))),
            target: (
                json!({"agent": "coord", "headless": false, "pane_id": "w1:p2", "harness": "claude", "status": "idle", "alive": true}),
                None,
            ),
            times: vec![request("a", "delivered", 1)],
            unsent: Vec::new(),
            stranded_sinks: None,
            registry: choose_registry(Path::new("/registry"), None),
            binding: Some(("claude".to_owned(), Some("s-1".to_owned()))),
            reply_source: None,
            held: Vec::new(),
            plugin_log: None,
            now: NOW,
        }
    }

    fn request(key: &str, phase: &'static str, replies: u32) -> RequestTimes {
        RequestTimes {
            key: key.repeat(64),
            thread_id: "C1/threads/1".to_owned(),
            posted_at_millis: Some(NOW - 120_000),
            admitted_at_millis: NOW - 119_000,
            acknowledged_at_millis: Some(NOW - 118_000),
            accepted_at_millis: None,
            delivered_at_millis: (phase == "delivered").then_some(NOW - 117_000),
            first_reply_sent_at_millis: (replies > 0).then_some(NOW - 100_000),
            last_reply_sent_at_millis: (replies > 0).then_some(NOW - 100_000),
            phase,
            delivery_error: (phase == "delivery_uncertain").then(|| "typed, then lost".to_owned()),
            replies_captured: replies,
            replies_closed: false,
            settlement: None,
            stamp: None,
            turn_timing: None,
        }
    }

    fn options() -> HealthOptions {
        HealthOptions {
            stale_after: Duration::from_secs(300),
        }
    }

    #[test]
    fn a_runner_this_process_cannot_see_is_running_not_down() {
        // #2338: from a sandboxed shell with its own PID namespace, /proc/locks leaves out the
        // runner's lock; the lease probe still finds it held.
        let mut observed = healthy();
        observed.runner = None;
        observed.runner_comm = None;
        observed.runner_hidden = true;
        observed.channels = vec![json!({"channel_id": "C1", "lock": "/l", "holder_pid": null})];
        let health = assess(observed, options());
        assert_eq!(health.verdict, "ok", "{}", health.text);
        assert!(
            health.text.contains("not visible from here"),
            "{}",
            health.text
        );
        assert_eq!(health.document["service"]["running"], true);
        assert_eq!(health.document["service"]["visible"], false);

        let mut observed = healthy();
        observed.runner = None;
        let health = assess(observed, options());
        assert_eq!(health.verdict, "down", "{}", health.text);
        assert!(
            health.text.contains("runner lock is free"),
            "{}",
            health.text
        );
    }

    #[test]
    fn the_lease_probe_sees_a_held_lease_and_leaves_it_takeable() {
        let root = crate::chat_runtime::tests::temporary("health-lease-probe");
        let state = BridgeState::initialize(&root, crate::chat_runtime::tests::config())
            .expect("initialize state");
        assert!(!state.runner_lease_held());
        let lease = state.acquire_runner_lease().expect("lease");
        assert!(state.runner_lease_held());
        drop(lease);
        assert!(!state.runner_lease_held());
        // The probe released its shared lock: a runner can take the lease.
        drop(state.acquire_runner_lease().expect("lease after the probe"));
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn only_a_continuous_budget_hold_is_reported() {
        // #2338: a pass that lists between holds ends the hold. One bridge's log held a back-off
        // after most passes for a day while every pass listed, and health said "held 24.1 h".
        let mut log = String::new();
        let start = NOW - 24 * 60 * 60 * 1_000;
        let mut at = start;
        while at < NOW - 60_000 {
            log.push_str(&format!(
                "{at} slack-plugin: rescan: pass made 3 history and 1 thread listing call; 0 \
                 threads postponed\n{at} slack-plugin: rescan: the host listing budget holds \
                 every bridge back after a rate limit after 4 listings; next pass in 90 s\n"
            ));
            at += 90_000;
        }
        let evidence = parse_plugin_log(&log);
        let since = evidence.first_budget_hold_at.expect("a hold");
        assert!(
            NOW - since < 120_000,
            "the hold restarts at each listing pass"
        );
        let mut observed = healthy();
        observed.plugin_log = Some(evidence);
        assert_eq!(assess(observed, options()).verdict, "ok");

        // Holds with only empty passes between them for 45 minutes: one continuous hold.
        let mut held = String::from(
            "1 slack-plugin: rescan: pass made 2 history and 0 thread listing calls; ok\n",
        );
        let mut at = NOW - 45 * 60 * 1_000;
        while at < NOW - 60_000 {
            held.push_str(&format!(
                "{at} slack-plugin: rescan: pass made 0 history and 0 thread listing calls; \
                 held\n{at} slack-plugin: rescan: the host listing budget holds every bridge \
                 back; next pass in 90 s\n"
            ));
            at += 90_000;
        }
        let evidence = parse_plugin_log(&held);
        assert_eq!(evidence.first_budget_hold_at, Some(NOW - 45 * 60 * 1_000));
        let mut observed = healthy();
        observed.plugin_log = Some(evidence);
        let health = assess(observed, options());
        assert_eq!(health.verdict, "degraded", "{}", health.text);
        assert!(
            health
                .text
                .contains("held back by the host listing budget for 43"),
            "{}",
            health.text
        );
    }

    #[test]
    fn an_identical_send_hold_degrades_health_only_once_it_trips() {
        // chat-fallback-dedup: two identical sends are allowed repeats, so the status
        // a bridge reports for them (no identical hold) is ok; health degrades only
        // for a recorded trip's hold.
        let mut observed = healthy();
        observed.status["reply_breaker"]["identical_holds"] = json!([]);
        assert_eq!(assess(observed, options()).verdict, "ok");

        let mut observed = healthy();
        observed.status["reply_breaker"]["identical_holds"] = json!([{
            "channel_id": "C1",
            "thread_id": "spaces/example/threads/one",
            "body_hash": "0".repeat(64),
            "at_millis": NOW - 1_000,
            "held_until_millis": NOW + 500_000,
            "held_for_seconds": 500,
            "identical_sends": 2,
        }]);
        let health = assess(observed, options());
        assert_eq!(health.verdict, "degraded", "{}", health.text);
        assert!(
            health.text.contains("held by duplicate suppression"),
            "{}",
            health.text
        );
    }

    #[test]
    fn an_unfinished_gap_reconcile_is_degraded_and_a_finished_one_only_shown() {
        // #2440 D5: the bridge keeps running past a provider gap; health says so, degraded,
        // until the window is reconciled, and the stream is never reported stopped for it.
        let mut observed = healthy();
        observed.status["gap_reconcile"] = json!({
            "reasons": ["event stream lost events from sequence 10 to 20: retention"],
            "window": "2026-11-27 23:10 ET to 2026-11-27 23:40 ET",
            "window_exceeds_history": false,
            "agent_told": false,
            "finished": false,
        });
        let health = assess(observed, options());
        assert_eq!(health.verdict, "degraded", "{}", health.text);
        assert!(
            health.text.contains(
                "the chat provider lost events in a gap (event stream lost events from sequence \
                 10 to 20: retention); the bridge kept running and is admitting the window's \
                 messages (2026-11-27 23:10 ET to 2026-11-27 23:40 ET) from the channel's history"
            ) && health
                .text
                .contains("the agent has not been given the alarm yet"),
            "{}",
            health.text
        );
        assert!(
            !health.text.contains("the event stream stopped"),
            "{}",
            health.text
        );
        assert_eq!(
            health.document["event_stream"]["gap_reconcile"]["finished"],
            false
        );
        let mut observed = healthy();
        observed.status["gap_reconcile"] = json!({
            "reasons": ["lost"],
            "window": "w",
            "window_exceeds_history": true,
            "agent_told": true,
            "finished": true,
        });
        let health = assess(observed, options());
        assert_eq!(health.verdict, "ok", "{}", health.text);
        assert_eq!(
            health.document["event_stream"]["gap_reconcile"]["finished"],
            true
        );
    }

    #[test]
    fn a_full_request_store_is_down_and_a_nearly_full_one_degraded() {
        // #2338: a held message is an owner message nobody acknowledged.
        let mut observed = healthy();
        observed.status["request_capacity"] = json!({
            "request_count": 2048,
            "max_requests": 2048,
            "hold": {
                "request_count": 2048,
                "max_requests": 2048,
                "waiting_messages": 12,
                "held_since_millis": NOW - 600_000,
                "refusals": 40,
            },
        });
        let health = assess(observed, options());
        assert_eq!(health.verdict, "down", "{}", health.text);
        assert!(
            health
                .text
                .contains("the request store is full (2048 of 2048")
                && health.text.contains("12 new message(s) wait uncommitted"),
            "{}",
            health.text
        );

        let mut observed = healthy();
        observed.status["request_capacity"] =
            json!({"request_count": 1900, "max_requests": 2048, "hold": null});
        let health = assess(observed, options());
        assert_eq!(health.verdict, "degraded", "{}", health.text);
        assert!(
            health.text.contains("nearly full: 1900 of 2048"),
            "{}",
            health.text
        );

        let mut observed = healthy();
        observed.status["request_capacity"] =
            json!({"request_count": 1800, "max_requests": 2048, "hold": null});
        assert_eq!(assess(observed, options()).verdict, "ok");
    }

    #[test]
    fn a_deaf_bridge_with_a_silent_stream_is_degraded_not_ok() {
        // #1892: nothing admitted for six days, the stream carried no
        // request in that span, and the rescan still finds messages the
        // stream did not carry: degraded, never ok.
        let six_days = 6 * 24 * 60 * 60 * 1_000;
        let mut observed = healthy();
        observed.times = vec![RequestTimes {
            admitted_at_millis: NOW - six_days,
            ..request("a", "delivered", 1)
        }];
        observed.plugin_log = Some(PluginLogEvidence {
            last_stream_request_at: Some(NOW - six_days),
            first_uncarried_found_at: Some(NOW - six_days),
            last_uncarried_found_at: Some(NOW - 60_000),
            first_budget_hold_at: None,
            last_budget_hold_at: None,
        });
        let health = assess(observed, options());
        assert_eq!(health.verdict, "degraded", "{}", health.text);
        assert!(
            health.text.contains("no owner request admitted"),
            "{}",
            health.text
        );
        assert_eq!(
            health.document["owner_channel"]["silence_after_seconds"],
            48 * 60 * 60
        );
    }

    #[test]
    fn an_owner_rescan_held_by_the_budget_is_degraded_not_ok() {
        // #1892: rescan budget-hold lines spanning over half an hour, the
        // latest one fresh, mean the owner rescan is being held back.
        let mut observed = healthy();
        observed.plugin_log = Some(PluginLogEvidence {
            last_stream_request_at: Some(NOW - 60_000),
            first_uncarried_found_at: None,
            last_uncarried_found_at: None,
            first_budget_hold_at: Some(NOW - 45 * 60 * 1_000),
            last_budget_hold_at: Some(NOW - 60_000),
        });
        let health = assess(observed, options());
        assert_eq!(health.verdict, "degraded", "{}", health.text);
        assert!(
            health.text.contains("held back by the host listing budget"),
            "{}",
            health.text
        );
    }

    #[test]
    fn sinks_left_in_an_older_state_are_a_degraded_warning() {
        let mut observed = healthy();
        observed.stranded_sinks = Some("/state/coord.old-gap-20261102/event-sinks.json".to_owned());
        let health = assess(observed, options());
        assert_eq!(health.verdict, "degraded", "{}", health.text);
        assert_eq!(health.exit_code(), EXIT_DEGRADED);
        assert!(
            health
                .text
                .contains("event sinks are configured in the older state"),
            "{}",
            health.text
        );
        assert_eq!(
            health.document["event_sinks"]["stranded_config"],
            "/state/coord.old-gap-20261102/event-sinks.json"
        );
    }

    #[test]
    fn a_reply_source_recorded_for_the_previous_agent_is_not_shown() {
        // #852 unknown-tui-bridge: after a repoint, the record the service wrote while it served
        // the previous agent names that agent's transcript and misses; health shows neither.
        let health = assess(
            Observed {
                reply_source: Some(json!({
                    "agent": "coordb",
                    "source": {"path": "/t/old.jsonl", "evidence": "e", "discovered": false},
                    "capture_misses": [{"key": "a", "reply_id": "31", "block_at_millis": NOW}],
                })),
                ..healthy()
            },
            options(),
        );
        assert_eq!(health.verdict, "ok", "{}", health.text);
        assert!(!health.text.contains("/t/old.jsonl"), "{}", health.text);
        assert!(
            health.text.contains(
                "reply text: not looked for yet: the recorded source is the previous \
                           agent coordb's"
            ),
            "{}",
            health.text
        );
        // An agentcloud target's replies come from its session history, and health says so.
        let health = assess(
            Observed {
                reply_source: Some(json!({
                    "agent": "coord",
                    "source": {"path": null, "evidence": crate::chat_transcript::CLOUD_EVIDENCE,
                               "discovered": false, "session_history": true},
                    "capture_misses": [],
                })),
                ..healthy()
            },
            options(),
        );
        assert!(
            health.text.contains(
                "reply text: the agentcloud session's history: the agent is an agentcloud session"
            ),
            "{}",
            health.text
        );
        assert!(!health.text.contains("the screen only"), "{}", health.text);
        // The same record written for this agent is shown.
        let health = assess(
            Observed {
                reply_source: Some(json!({
                    "agent": "coord",
                    "source": {"path": null, "evidence": "the target's harness (unknown) writes \
                               no transcript agentctl reads", "discovered": false},
                    "capture_misses": [],
                })),
                ..healthy()
            },
            options(),
        );
        assert!(
            health
                .text
                .contains("reply text: the screen only: the target's harness (unknown)"),
            "{}",
            health.text
        );
    }

    #[test]
    fn a_target_without_a_session_binding_or_with_uncaptured_replies_is_degraded() {
        let unbound = |source: Option<Value>| Observed {
            binding: Some(("claude".to_owned(), None)),
            reply_source: source.map(|source| json!({"source": source, "capture_misses": []})),
            ..healthy()
        };
        // No reply source recorded (an older service): it may read only the screen.
        let health = assess(unbound(None), options());
        assert_eq!(health.verdict, "degraded", "{}", health.text);
        assert!(
            health
                .text
                .contains("target coord has no native session binding"),
            "{}",
            health.text
        );
        assert!(health
            .text
            .contains("agentctl bind-session coord SESSION_ID"));
        // Nothing found: the screen only.
        let health = assess(
            unbound(Some(
                json!({"path": null, "evidence": "none", "discovered": false}),
            )),
            options(),
        );
        assert_eq!(health.verdict, "degraded", "{}", health.text);
        assert!(health
            .text
            .contains("reply text comes only from its screen"));
        assert!(health.text.contains("reply text: the screen only"));
        // Discovered through a live process: read, and about to be bound.
        let health = assess(
            unbound(Some(
                json!({"path": "/t/s-live.jsonl", "evidence": "process 7 names it",
                "discovered": true, "unbound_session": "s-live"}),
            )),
            options(),
        );
        assert_eq!(health.verdict, "degraded", "{}", health.text);
        assert!(
            health.text.contains("the bridge binds conversation s-live"),
            "{}",
            health.text
        );
        assert_eq!(health.document["binding"]["native_session"], Value::Null);
        // Found through the record's own process: said, but no problem.
        let health = assess(
            unbound(Some(
                json!({"path": "/t/s-1.jsonl", "evidence": "process 7 names it",
                "discovered": false}),
            )),
            options(),
        );
        assert_eq!(health.verdict, "ok", "{}", health.text);
        assert!(health.text.contains("has no native session binding"));
        // A headless target needs no native session binding: nothing to say here.
        let mut headless = unbound(None);
        headless.target.0 =
            json!({"agent": "coord", "headless": true, "status": "idle", "alive": true});
        assert_eq!(assess(headless, options()).verdict, "ok");

        // A reply block the bridge never captured.
        let health = assess(
            Observed {
                reply_source: Some(json!({
                    "source": {"path": "/t/s-1.jsonl", "evidence": "e", "discovered": false},
                    "capture_misses": [{"key": "a", "reply_id": "31", "block_at_millis": NOW}],
                })),
                ..healthy()
            },
            options(),
        );
        assert_eq!(health.verdict, "degraded", "{}", health.text);
        assert!(
            health
                .text
                .contains("never captured or never printed (reply ID 31)"),
            "{}",
            health.text
        );
        assert!(health
            .text
            .contains("reply text: transcript /t/s-1.jsonl (e)"));
    }

    #[test]
    fn replies_held_after_a_restart_are_degraded_and_not_called_stuck() {
        let mut observed = healthy();
        observed.held = vec![chat_runtime::HeldReply {
            key: "a".repeat(64),
            ordinal: 1,
            captured_at_millis: NOW - 4 * 3_600_000,
            held_at_millis: NOW - 60_000,
            reason: chat_runtime::HoldReason::Stale,
        }];
        observed.unsent = vec![UnsentReply {
            key: "a".repeat(64),
            ordinal: 1,
            phase: "pending".to_owned(),
            captured_at_millis: Some(NOW - 4 * 3_600_000),
            send_attempts: Some(0),
            last_send_failure_code: None,
            last_send_failure_at_millis: None,
            send_permanent_failure: None,
        }];
        let health = assess(observed, options());
        assert_eq!(health.verdict, "degraded", "{}", health.text);
        assert!(
            health.text.contains("held back as stale"),
            "{}",
            health.text
        );
        assert!(
            !health.text.contains("unsent for more than"),
            "{}",
            health.text
        );
        assert!(health.text.contains(&format!("held: {}/1", "a".repeat(64))));
        assert_eq!(health.document["held_replies"][0]["reason"], "stale");
    }

    #[test]
    fn a_working_bridge_is_ok_in_one_line() {
        let health = assess(healthy(), options());
        assert_eq!(health.verdict, "ok", "{}", health.text);
        assert_eq!(health.exit_code(), 0);
        let first = health.text.lines().next().expect("verdict line");
        assert_eq!(
            first,
            "chat health: OK: typing into coord in pane w1:p2; last request admitted 2.0 min ago"
        );
        assert!(health.text.contains("channel C1: served by this bridge"));
        assert!(health
            .text
            .contains("target: coord in pane w1:p2 (claude, idle)"));
        assert_eq!(health.document["schema"], "agentctl-chat-health/v1");
    }

    #[test]
    fn a_running_service_whose_owner_loop_stopped_turning_is_stalled_not_degraded() {
        // #783: a loop hung on one delivery for 12 minutes read only as DEGRADED.
        let mut observed = healthy();
        observed.owner_loop = Some((12 * 60_000, Some(Duration::from_secs(300))));
        let health = assess(observed, options());
        assert_eq!(health.verdict, "stalled", "{}", health.text);
        assert_eq!(health.exit_code(), EXIT_STALLED);
        assert_eq!(health.exit_code(), EXIT_DOWN);
        let first = health.text.lines().next().expect("verdict line");
        assert!(
            first.starts_with("chat health: STALLED: the owner loop of service process 42 has not turned for 12.0 min"),
            "{first}"
        );
        assert_eq!(
            health.document["problems"]["stalled"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(health.document["owner_loop"]["last_turn_age_seconds"], 720);
        assert_eq!(health.document["owner_loop"]["stall_after_seconds"], 300);

        // Within its bound, without a bound, or with no service at all, it is not stalled.
        let mut observed = healthy();
        observed.owner_loop = Some((299_000, Some(Duration::from_secs(300))));
        assert_eq!(assess(observed, options()).verdict, "ok");
        let mut observed = healthy();
        observed.owner_loop = Some((12 * 60_000, None));
        assert_eq!(assess(observed, options()).verdict, "ok");
        let mut observed = healthy();
        observed.owner_loop = None;
        assert_eq!(assess(observed, options()).verdict, "ok");
        let mut observed = healthy();
        observed.runner = None;
        observed.owner_loop = Some((12 * 60_000, Some(Duration::from_secs(300))));
        assert_eq!(assess(observed, options()).verdict, "down");
    }

    #[test]
    fn the_target_is_looked_up_in_the_bridges_registry_and_a_mismatch_is_not_down() {
        // #791: run from another project, chat health looked the target up in that project's
        // registry and called a working bridge down.
        let root = std::env::temp_dir().join(format!("agentctl-791-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let given = root.join("caller/.agentctl");
        let bridge = root.join("team/.agentctl");
        std::fs::create_dir_all(&given).unwrap();
        std::fs::create_dir_all(&bridge).unwrap();

        let same = choose_registry(
            &given,
            Some(BridgeRegistry {
                path: given.clone(),
                source: "bridge index",
            }),
        );
        assert_eq!(same.probe, given);
        assert!(same.line.is_none() && same.mismatch.is_none());
        let unknown = choose_registry(&given, None);
        assert_eq!(unknown.probe, given);
        assert!(unknown.line.is_none());

        let other = choose_registry(
            &given,
            Some(BridgeRegistry {
                path: bridge.clone(),
                source: "service command line",
            }),
        );
        assert_eq!(other.probe, bridge);
        assert!(other.mismatch.is_none());
        let line = other.line.clone().unwrap();
        assert!(line.contains("from its service command line"), "{line}");
        let mut observed = healthy();
        observed.registry = other;
        let health = assess(observed, options());
        assert_eq!(health.verdict, "ok", "{}", health.text);
        assert!(
            health.text.contains("registry: the bridge runs with"),
            "{}",
            health.text
        );
        assert_eq!(
            health.document["registry"]["bridge_source"],
            "service command line"
        );

        // A bridge registry that cannot be read here: the target problem found in the given
        // registry is a registry mismatch, degraded, never down.
        let missing = choose_registry(
            &given,
            Some(BridgeRegistry {
                path: root.join("gone/.agentctl"),
                source: "bridge index",
            }),
        );
        assert_eq!(missing.probe, given);
        let mut observed = healthy();
        observed.registry = missing;
        observed.target = (
            json!({"agent": "coord", "alive": false}),
            Some("target coord is not a usable registered agent: unknown agent".to_owned()),
        );
        let health = assess(observed, options());
        assert_eq!(health.verdict, "degraded", "{}", health.text);
        assert!(health.text.contains("registry mismatch"), "{}", health.text);
        assert!(health.document["problems"]["down"]
            .as_array()
            .unwrap()
            .is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_services_own_registry_argument_is_read_from_its_command_line() {
        let root = std::env::temp_dir().join(format!("agentctl-791-cmd-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        for (arguments, expected) in [
            (
                vec!["--registry", "team/.agentctl"],
                root.join("team/.agentctl"),
            ),
            (
                vec!["--registry=/abs/.agentctl"],
                PathBuf::from("/abs/.agentctl"),
            ),
        ] {
            let mut child = std::process::Command::new("sh")
                .args(["-c", "sleep 30; :", "agentctl"])
                .args(&arguments)
                .args(["chat", "run"])
                .current_dir(&root)
                .spawn()
                .unwrap();
            let pid = u64::from(child.id());
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let mut found = None;
            while found.is_none() && std::time::Instant::now() < deadline {
                found = service_registry_argument(pid);
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = child.kill();
            let _ = child.wait();
            let canonical = |path: &Path| {
                std::fs::canonicalize(path.parent().unwrap()).map_or(path.to_path_buf(), |parent| {
                    parent.join(path.file_name().unwrap())
                })
            };
            assert_eq!(
                found.as_deref().map(canonical),
                Some(canonical(&expected)),
                "{arguments:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn no_service_another_bridge_or_a_dead_target_is_down() {
        let mut observed = healthy();
        observed.runner = None;
        let health = assess(observed, options());
        assert_eq!(health.verdict, "down");
        assert_eq!(health.exit_code(), EXIT_DOWN);
        assert!(health
            .text
            .starts_with("chat health: DOWN: no chat run holds this state"));

        let mut observed = healthy();
        observed.channels[0]["holder_pid"] = json!(7);
        let health = assess(observed, options());
        assert!(health
            .text
            .contains("channel C1 is held by another bridge (process 7, state /s)"));

        let mut observed = healthy();
        observed.target = (
            json!({"agent": "coord", "alive": false}),
            Some("target coord's pane is not alive: gone".to_owned()),
        );
        let health = assess(observed, options());
        assert_eq!(health.verdict, "down");
        assert!(health.text.contains("NOT ALIVE"));
    }

    #[test]
    fn a_silent_stream_uncertain_requests_and_retry_loops_are_degraded() {
        let mut observed = healthy();
        observed.alive_age = Some(600_000);
        observed.times.push(request("b", "delivery_uncertain", 0));
        observed.status["delivery_alarm"]["stalled"] = json!([
            {"key": "b".repeat(64), "phase": "delivery_uncertain"},
            {"key": "c".repeat(64), "phase": "pending"},
        ]);
        observed.unsent.push(UnsentReply {
            key: "d".repeat(64),
            ordinal: 2,
            phase: "sending".to_owned(),
            captured_at_millis: Some(NOW - 1_000),
            send_attempts: Some(140),
            last_send_failure_code: Some("operation_conflict".to_owned()),
            last_send_failure_at_millis: Some(NOW - 500),
            send_permanent_failure: None,
        });
        observed.unsent.push(UnsentReply {
            key: "e".repeat(64),
            ordinal: 1,
            phase: "pending".to_owned(),
            captured_at_millis: Some(NOW - 3_600_000),
            send_attempts: None,
            last_send_failure_code: None,
            last_send_failure_at_millis: None,
            send_permanent_failure: None,
        });
        observed.status["repoint"]["pending"] =
            json!({"agent_name": "coord2", "requested_by": "ops"});
        let health = assess(observed, options());
        assert_eq!(health.verdict, "degraded", "{}", health.text);
        assert_eq!(health.exit_code(), EXIT_DEGRADED);
        let first = health.text.lines().next().expect("verdict line");
        for part in [
            "chat health: DEGRADED: ",
            "delivered nothing, not even a heartbeat, for 10.0 min",
            "1 request(s) not typed into coord",
            "1 request(s) with uncertain delivery",
            "reply 2 of request dddddddddddd retried 140 times (last failure: operation_conflict)",
            "1 captured repl(ies) unsent for more than 10.0 min",
            "a repoint to coord2 requested by ops is not applied yet",
        ] {
            assert!(first.contains(part), "{part:?} missing from {first}");
        }
        assert!(health
            .text
            .contains("  uncertain bbbbbbbbbbbb: typed, then lost"));
        assert!(health
            .text
            .contains("  retry loop: reply 2 of dddddddddddd: 140 attempts"));
    }

    #[test]
    fn an_older_service_without_a_liveness_record_is_not_called_stale() {
        let mut observed = healthy();
        observed.alive_age = None;
        let health = assess(observed, options());
        assert_eq!(health.verdict, "ok", "{}", health.text);
        assert!(health.text.contains("last item unknown"));
    }

    /// One journal the validator accepts, at the state itself.
    fn write_journal(state: &Path, stage: &str) {
        use sha2::{Digest as _, Sha256};
        use std::os::unix::fs::MetadataExt as _;
        let canonical = std::fs::canonicalize(state).unwrap();
        let metadata = std::fs::metadata(&canonical).unwrap();
        // Compact, with sorted keys, exactly as the digest reads it.
        let plan = format!(
            "{{\"bridge_alerts_opt_out\":[],\"bridge_id\":\"0123456789abcdef\",\
             \"bridge_json_sha256\":\"{}\",\"claims\":[],\"destination\":{},\"device\":\"{}\",\
             \"discovery\":{{}},\"inert_evidence\":{{}},\"inode\":\"{}\",\"open_requests\":[],\
             \"open_work\":{{}},\"registry\":\"/registry\",\"restore_units\":{{}},\"state\":{},\
             \"successor\":null,\"target_agent\":\"coord\",\"unknown_state_entries\":0}}",
            "0".repeat(64),
            serde_json::to_string(&canonical.with_file_name("archive")).unwrap(),
            metadata.dev(),
            metadata.ino(),
            serde_json::to_string(&canonical).unwrap(),
        );
        let digest = Sha256::digest(plan.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let journal = json!({
            "schema": "agentctl-chat-deregistration/v1",
            "deregistration_id": "0123456789abcdef0123456789abcdef",
            "stage": stage,
            "plan": serde_json::from_str::<Value>(&plan).unwrap(),
            "plan_sha256": digest,
            "reason": "replaced", "author": "operator",
            "write_off_open_work": true, "requires_write_off": true,
            "queue_rows": [], "claim_outcomes": [],
            "started_at_millis": 1, "updated_at_millis": 2,
            "completed_at_millis": if stage == "complete" { json!(2) } else { Value::Null },
            "blocked_reason": Value::Null,
        });
        let path = state.join("deregistration.json");
        std::fs::write(&path, journal.to_string()).unwrap();
        // The journal reader refuses any group or other bits, so
        // an ordinary umask must not decide this fixture (#3085).
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[test]
    fn a_complete_archive_is_deregistered_without_any_probe() {
        // #3085: the journal alone judges it. The state holds no
        // bridge.json at all, so any configuration, plugin, channel,
        // request, or target read would fail this test outright.
        let root = crate::chat_runtime::tests::temporary("health-deregistered");
        let state = root.join("state");
        std::fs::create_dir(&state).unwrap();
        write_journal(&state, "complete");
        let health = journal_health(&state, Path::new("/registry"), options()).unwrap();
        assert_eq!(health.verdict, "deregistered", "{}", health.text);
        assert_eq!(health.exit_code(), 0);
        assert_eq!(health.document["deregistration"]["stage"], "complete");
        assert_eq!(health.document["target"], Value::Null);
        assert_eq!(health.document["registry"]["probed"], Value::Null);
        assert!(health.document["problems"]["down"]
            .as_array()
            .unwrap()
            .is_empty());

        write_journal(&state, "planned");
        let health = journal_health(&state, Path::new("/registry"), options()).unwrap();
        assert_eq!(health.verdict, "down", "{}", health.text);
        assert_eq!(health.exit_code(), 1);
        assert!(health.text.contains("stage planned"), "{}", health.text);

        std::fs::write(state.join("deregistration.json"), "{").unwrap();
        let health = journal_health(&state, Path::new("/registry"), options()).unwrap();
        assert_eq!(health.verdict, "down", "{}", health.text);
        assert_eq!(health.exit_code(), 1);
        assert_eq!(health.document["deregistration"]["stage"], "unreadable");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bound_health_counts_degraded_misses_apart_and_judges_unreadable_readers() {
        let record = json!({
            "readers": [
                {
                    "agent": "worker", "reason": "replies are read from its transcript",
                    "source_available": true, "pane_conflict": false,
                    "transcript_conflict": false, "screen_problem": null,
                    "capture_miss_count": 40, "degraded_miss_count": 3,
                    "late_continuation_count": 37,
                    "capture_misses": [
                        {"kind": "never-printed", "reply_id": "001"},
                        {"kind": "late-continuation", "reply_id": "002"}
                    ]
                },
                {
                    "agent": "stopped", "reason": "no source can be read",
                    "source_available": false, "pane_conflict": true,
                    "transcript_conflict": true,
                    "screen_problem": "its screen cannot be read: refused",
                    "capture_misses": []
                }
            ],
            "problems": []
        });
        let (lines, degraded) = bound_health(&record, true);
        assert!(
            degraded
                .iter()
                .any(|line| line.starts_with("3 reply block(s) of bound agent worker")),
            "{degraded:?}"
        );
        assert!(
            !degraded.iter().any(|line| line.starts_with("40 ")),
            "{degraded:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("37 late continuation")),
            "{lines:?}"
        );
        for part in [
            "no readable source",
            "its screen cannot be read",
            "shares its recorded pane",
            "shares its transcript or log",
        ] {
            assert!(
                degraded.iter().any(|line| line.contains(part)),
                "{part}: {degraded:?}"
            );
        }
        // A bridge that is not running is not degraded by its last record.
        assert!(bound_health(&record, false).1.is_empty());
    }
}
