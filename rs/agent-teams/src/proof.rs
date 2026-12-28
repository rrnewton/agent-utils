//! Sender proof (design section 8.2) and coordinator resolution over the
//! control tree.
//!
//! Control is a tree: the registry's designated coordinator at the root,
//! lieutenants below it (`managed_by` = root) managing workers in turn.
//! Cross-team sending stays with the root coordinator, registered
//! services, and a lieutenant the root explicitly granted a revocable
//! team-speaker right (#3135 org-move-team-speaker). The grant lives in
//! agentctl; this module reads only its resolved `org speaker list`
//! view, never the record field behind it. The receiving side delivers
//! to the designated coordinator unless that same view proves a current
//! speaker address, never to whoever happened to start the receiver.

use crate::jsonfile::DataResult;
use crate::model::{Declaration, Designation};
use agent_queue::identity::{liveness, observe, Ancestry, ProcessLiveness};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// One process identity, as recorded in agentctl's `harness_identity`:
/// the shared `agent-queue` type, so sender proof here and agentctl's own
/// pinning can never disagree about what names a process generation.
pub use agent_queue::identity::ProcessIdentity;

/// Identity of a live process, observed coherently (pidfd-backed), if it exists.
pub fn identity_of(pid: u64) -> Option<ProcessIdentity> {
    observe(pid).ok().map(|live| live.identity)
}

/// Whether a recorded identity still names the same live process. A full
/// identity uses the crate's liveness probe; a partial one recorded before
/// executable fields were stored falls back to boot + start-ticks equality
/// against a fresh observation, which is the weaker proof it was pinned with.
pub fn identity_alive(identity: &ProcessIdentity) -> bool {
    if identity.valid() {
        return liveness(identity) == ProcessLiveness::Alive;
    }
    identity_of(identity.pid).is_some_and(|live| {
        live.boot_id == identity.boot_id && live.starttime_ticks == identity.starttime_ticks
    })
}

/// The ancestor PIDs of this process, nearest first (including self).
pub fn ancestry() -> Vec<u64> {
    Ancestry::of_self()
        .map(|ancestry| ancestry.links.iter().map(|link| link.pid).collect())
        .unwrap_or_else(|_| vec![u64::from(std::process::id())])
}

/// Whether any ancestor (or self) has exactly this identity: the crate's
/// double-walked ancestry, compared on boot, PID and start ticks.
pub fn ancestry_contains(identity: &ProcessIdentity) -> bool {
    Ancestry::of_self()
        .map(|ancestry| ancestry.contains(identity))
        .unwrap_or(false)
}

/// Parse a recorded harness identity: the full `agent-queue` shape when
/// present, else the older boot/PID/ticks subset (executable fields zero).
fn parse_identity(value: &Value) -> Option<ProcessIdentity> {
    if let Ok(full) = serde_json::from_value::<ProcessIdentity>(value.clone()) {
        return Some(full);
    }
    Some(ProcessIdentity {
        version: 1,
        boot_id: value.get("boot_id")?.as_str()?.to_string(),
        pid: value.get("pid")?.as_u64()?,
        starttime_ticks: value.get("starttime_ticks")?.as_u64()?,
        executable_device: value
            .get("executable_device")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        executable_inode: value
            .get("executable_inode")
            .and_then(Value::as_u64)
            .unwrap_or(0),
    })
}

/// The agentctl binary used for designation reads: `$AGENT_TEAMS_AGENTCTL`,
/// else `agentctl` on PATH.
/// First executable named `name` on the `:`-separated `path_var`, if any.
fn find_on_path(name: &str, path_var: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path_var)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// The agentctl binary to shell out to: `$AGENT_TEAMS_AGENTCTL`, else
/// `agentctl` on PATH, else the per-user install locations. The PATH step
/// matters because serve usually runs under a non-login ssh whose PATH
/// lacks `~/bin` and `~/.local/bin` - the first helper-process auto-drain
/// died exactly there (live trial 5b, 2026-10-25).
pub(crate) fn agentctl_binary() -> PathBuf {
    if let Some(chosen) = std::env::var_os("AGENT_TEAMS_AGENTCTL") {
        return PathBuf::from(chosen);
    }
    if let Some(path) = std::env::var_os("PATH").and_then(|paths| find_on_path("agentctl", &paths))
    {
        return path;
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for candidate in [home.join(".local/bin/agentctl"), home.join("bin/agentctl")] {
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from("agentctl")
}

/// PATH for a spawned agentctl: ours, with the per-user bin directories
/// prepended when missing. agentctl in turn shells out by bare name (for
/// example `herdr`), and a non-login ssh PATH lacks both directories -
/// live trial 5c's first drain failed exactly there, after the same fix
/// one level up found agentctl itself.
fn augmented_path(
    current: Option<&std::ffi::OsStr>,
    home: Option<&Path>,
) -> Option<std::ffi::OsString> {
    let home = home?;
    let mut dirs = vec![home.join(".local/bin"), home.join("bin")];
    if let Some(current) = current {
        dirs.extend(std::env::split_paths(current));
    }
    std::env::join_paths(dirs).ok()
}

/// A `Command` for agentctl with [`augmented_path`] applied.
pub(crate) fn agentctl_command() -> std::process::Command {
    agentctl_command_for(&agentctl_binary())
}

fn agentctl_command_for(binary: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(binary);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(path) = augmented_path(std::env::var_os("PATH").as_deref(), home.as_deref()) {
        command.env("PATH", path);
    }
    command
}

/// Whether an `agentctl capabilities` document lists the `inbox.v2` queue
/// lane (phase P2). Team items land in that lane, so an agentctl without
/// it queues them where no drainer ever types them.
fn lanes_supported(capabilities: &Value) -> bool {
    capabilities
        .get("queue")
        .and_then(|queue| queue.get("lanes"))
        .and_then(Value::as_array)
        .is_some_and(|lanes| lanes.iter().any(|lane| lane.as_str() == Some("inbox.v2")))
}

/// Ask the configured agentctl whether it supports queue lanes: `Some`
/// when it answered, `None` when it could not be run or parsed.
pub(crate) fn agentctl_supports_lanes() -> Option<bool> {
    let output = agentctl_command().arg("capabilities").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let document: Value = serde_json::from_slice(&output.stdout).ok()?;
    Some(lanes_supported(&document))
}

/// `agentctl coordinator show` as JSON: the designation as agentctl itself
/// resolves it (following the designated generation through rename/revive),
/// rather than the raw file. `None` when the binary is unavailable, predates
/// the command, or no coordinator is designated (show exits 1 then).
pub fn coordinator_show(registry: &Path) -> Option<Value> {
    coordinator_show_with(registry, &agentctl_binary())
}

/// Run one agentctl read, retrying the just-written-executable race
/// below. `None` when the binary could not be run at all.
fn agentctl_output(binary: &Path, registry: &Path, args: &[&str]) -> Option<std::process::Output> {
    // A just-written executable can still be open in a sibling thread's
    // forked child for a moment (ETXTBSY, #2588's second race); that is
    // not an unavailable binary, so try again briefly.
    let mut attempt = 0;
    loop {
        match agentctl_command_for(binary)
            .arg("--registry")
            .arg(registry)
            .args(args)
            .output()
        {
            Ok(output) => return Some(output),
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 50 =>
            {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
}

/// [`coordinator_show`] through one named binary, so a test can use a fake
/// without pointing the whole test process at it through the environment
/// (#2588: health tests in the same binary read that variable too).
fn coordinator_show_with(registry: &Path, binary: &Path) -> Option<Value> {
    let output = agentctl_output(binary, registry, &["coordinator", "show"])?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    let value: Value = serde_json::from_str(&text[start..=end]).ok()?;
    if value.get("designated").and_then(Value::as_bool) == Some(true) {
        Some(value)
    } else {
        None
    }
}

/// Read an agentctl registry's designated coordinator name: from
/// `agentctl coordinator show` first, falling back to the designation file
/// (`REGISTRY/coordinator.json`, `{"name": ...}`) for older binaries.
pub fn registry_coordinator_name(registry: &Path) -> Option<String> {
    registry_coordinator_name_with(registry, &agentctl_binary())
}

fn registry_coordinator_name_with(registry: &Path, binary: &Path) -> Option<String> {
    if let Some(show) = coordinator_show_with(registry, binary) {
        if let Some(name) = show.get("name").and_then(Value::as_str) {
            return Some(name.to_string());
        }
    }
    let value: Value =
        serde_json::from_str(&std::fs::read_to_string(registry.join("coordinator.json")).ok()?)
            .ok()?;
    value.get("name")?.as_str().map(str::to_string)
}

/// One team-speaker grant as agentctl resolves it (#3135
/// org-move-team-speaker). `current` is agentctl's judgement — the
/// grant's root generation is still the designated coordinator and
/// the speaker is not that coordinator — and agent-teams does not
/// re-derive it, in particular it does not re-test whether the
/// lieutenant still manages anyone.
#[derive(Debug, Clone, PartialEq)]
pub struct TeamSpeaker {
    /// The speaker's current agent name.
    pub name: String,
    /// The grant's public identifier (never a token).
    pub grant_id: String,
    /// The root coordinator's name at grant time.
    pub granted_by: String,
    /// Grant time, unix seconds.
    pub granted_at: i64,
    /// Whether the grant is in force now.
    pub current: bool,
    /// Why it is not current, when agentctl says.
    pub reason: Option<String>,
}

/// The resolved speaker view of one registry
/// (`agentctl-team-speakers/v1`).
#[derive(Debug, Clone, PartialEq)]
pub struct TeamSpeakers {
    /// The designated coordinator's name, when one is designated.
    pub coordinator: Option<String>,
    /// Every grant agentctl lists, current or not.
    pub speakers: Vec<TeamSpeaker>,
}

impl TeamSpeakers {
    /// The grant row for `name`, current or not.
    pub fn row(&self, name: &str) -> Option<&TeamSpeaker> {
        self.speakers.iter().find(|speaker| speaker.name == name)
    }
    /// The grant for `name` when it is in force now.
    pub fn current(&self, name: &str) -> Option<&TeamSpeaker> {
        self.row(name).filter(|speaker| speaker.current)
    }
}

/// Whether a declaration can have team speakers at all: the grant is
/// consulted only for a registry designation delivering through an
/// agentctl queue, because only there does a speaker have a queue of
/// their own to send from and receive into.
pub fn speaker_eligible(declaration: &Declaration) -> bool {
    matches!(declaration.designation, Designation::Registry)
        && declaration.deliverer_kind == "agentctl-queue"
}

/// The registry a declaration names in its deliverer, when any.
pub fn declaration_registry(declaration: &Declaration) -> Option<PathBuf> {
    declaration
        .deliverer
        .get("registry")
        .and_then(Value::as_str)
        .map(crate::jsonfile::expand_home)
}

/// Grant ID recorded for a speaker of a team that declares `members`.
pub const MEMBER_GRANT: &str = "declaration-members";

/// Everyone who speaks for `declaration`'s team beside its coordinator:
/// with `members` every registered agent that is running, otherwise the
/// lieutenants agentctl lists.
pub fn team_roster(declaration: &Declaration) -> Result<TeamSpeakers, String> {
    team_roster_with(declaration, &agentctl_binary())
}

fn team_roster_with(declaration: &Declaration, binary: &Path) -> Result<TeamSpeakers, String> {
    let registry = declaration_registry(declaration)
        .ok_or_else(|| "this declaration names no registry".to_string())?;
    if !declaration.members {
        return team_speakers_with(&registry, binary);
    }
    let coordinator = registry_coordinator_name_with(&registry, binary);
    let speakers = agent_queue::registry::names(&registry)
        .map_err(|error| format!("registry {} is unreadable: {error}", registry.display()))?
        .into_iter()
        .filter(|name| coordinator.as_ref() != Some(name))
        .map(|name| {
            let running = match agent_record(&registry, &name) {
                Some((identity, _)) => identity_alive(&identity),
                None => cloud_info(&registry, &name).is_some(),
            };
            TeamSpeaker {
                name,
                grant_id: MEMBER_GRANT.to_string(),
                granted_by: String::new(),
                granted_at: 0,
                current: running,
                reason: (!running).then(|| "that agent is not running".to_string()),
            }
        })
        .collect();
    Ok(TeamSpeakers {
        coordinator,
        speakers,
    })
}

/// Ask agentctl for one registry's resolved speakers:
/// `agentctl --registry R org speaker list`. The error means no
/// speakers can be proved — most often an agentctl too old to answer
/// the command — and it says so, rather than blaming the lieutenant
/// who happened to ask. A malformed answer proves nobody either; a
/// partial guess is never taken from it.
pub fn team_speakers(registry: &Path) -> Result<TeamSpeakers, String> {
    team_speakers_with(registry, &agentctl_binary())
}

/// [`team_speakers`] through one named binary (tests, as in
/// [`coordinator_show_with`]).
fn team_speakers_with(registry: &Path, binary: &Path) -> Result<TeamSpeakers, String> {
    let unavailable = |why: &str| {
        format!(
            "agentctl does not answer `org speaker list` for registry {} ({why}); \
             it is probably too old, so no team speakers can be proved until it is upgraded",
            registry.display()
        )
    };
    let output = agentctl_output(binary, registry, &["org", "speaker", "list"])
        .ok_or_else(|| unavailable("the binary could not be run"))?;
    if !output.status.success() {
        return Err(unavailable(&format!("it exited {}", output.status)));
    }
    let document: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| unavailable("it printed no JSON document"))?;
    if document.get("schema").and_then(Value::as_str) != Some("agentctl-team-speakers/v1") {
        return Err(unavailable("it printed an unknown schema"));
    }
    // The answer must be about the registry that was asked about:
    // canonical paths, so a symlinked spelling still matches.
    let named = document
        .get("registry")
        .and_then(Value::as_str)
        .map(PathBuf::from);
    let same = match (&named, registry.canonicalize()) {
        (Some(named), Ok(want)) => named.canonicalize().is_ok_and(|got| got == want),
        _ => false,
    };
    if !same {
        return Err(unavailable("it answered for another registry"));
    }
    let Some(rows) = document.get("speakers").and_then(Value::as_array) else {
        return Err(unavailable("its speakers field is not a list"));
    };
    let mut speakers = Vec::new();
    for row in rows {
        let (Some(name), Some(grant_id), Some(current)) = (
            row.get("name")
                .and_then(Value::as_str)
                .filter(|n| !n.is_empty()),
            row.get("grant_id")
                .and_then(Value::as_str)
                .filter(|g| !g.is_empty()),
            row.get("current").and_then(Value::as_bool),
        ) else {
            return Err(unavailable("a speaker row is malformed"));
        };
        speakers.push(TeamSpeaker {
            name: name.to_string(),
            grant_id: grant_id.to_string(),
            granted_by: row
                .get("granted_by")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            granted_at: row.get("granted_at").and_then(Value::as_i64).unwrap_or(0),
            current,
            reason: row
                .get("reason")
                .and_then(Value::as_str)
                .filter(|reason| !reason.is_empty())
                .map(str::to_string),
        });
    }
    Ok(TeamSpeakers {
        coordinator: document
            .get("coordinator")
            .and_then(|coordinator| coordinator.get("name"))
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .map(str::to_string),
        speakers,
    })
}

/// Read one agent record's pinned harness identity, plus its `managed_by`
/// controller name, when recorded.
pub fn agent_record(registry: &Path, agent: &str) -> Option<(ProcessIdentity, Option<String>)> {
    // Either registry layout (#593 registry-agents-subdir).
    let directory = agent_queue::registry::directory(registry, agent).ok()?;
    let text = std::fs::read_to_string(directory.join("agent.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    // Records name the acting process either way: Muse panes pin
    // harness_identity, other harnesses custom_process_identity (the same
    // fallback agentctl's acting_process uses).
    let identity = value
        .get("harness_identity")
        .filter(|v| !v.is_null())
        .or_else(|| value.get("custom_process_identity"))?;
    let parsed = parse_identity(identity)?;
    let managed_by = value
        .get("managed_by")
        .and_then(|m| m.get("agent"))
        .and_then(Value::as_str)
        .map(str::to_string);
    Some((parsed, managed_by))
}

/// The designated coordinator's identity for a registry designation.
pub fn coordinator_identity(
    designation: &Designation,
    registry: Option<&Path>,
) -> Option<ProcessIdentity> {
    coordinator_identity_with(designation, registry, &agentctl_binary())
}

fn coordinator_identity_with(
    designation: &Designation,
    registry: Option<&Path>,
    binary: &Path,
) -> Option<ProcessIdentity> {
    match designation {
        Designation::Pinned {
            boot_id,
            pid,
            starttime_ticks,
            executable_device,
            executable_inode,
        } => Some(ProcessIdentity {
            version: 1,
            boot_id: boot_id.clone(),
            pid: u64::try_from(*pid).ok()?,
            starttime_ticks: u64::try_from(*starttime_ticks).ok()?,
            executable_device: *executable_device,
            executable_inode: *executable_inode,
        }),
        Designation::Registry => {
            let registry = registry?;
            let name = registry_coordinator_name_with(registry, binary)?;
            if let Some((identity, _)) = agent_record(registry, &name) {
                return Some(identity);
            }
            // The record carries no pinned identity (for example a session
            // registered without one): observe the harness process agentctl
            // itself reports for the designated coordinator, this boot only.
            let pid = coordinator_show_with(registry, binary)?
                .get("harness_pid")
                .and_then(Value::as_u64)?;
            identity_of(pid)
        }
    }
}

/// Agentcloud facts recorded for one agent: its session and the
/// orchestrator endpoint every probe of that session must use.
#[derive(Debug, Clone, PartialEq)]
pub struct CloudInfo {
    /// The agentcloud session ID (`session_value` in the record).
    pub session_id: String,
    /// Recorded orchestrator endpoint (`agentcloud.endpoint`), when present.
    pub endpoint: Option<String>,
}

/// The agentcloud facts recorded for `agent`, when it is an agentcloud
/// session. Unlike [`agent_record`], this needs no pinned process identity:
/// an agentcloud record carries `harness_identity: null` and
/// `harness_pid: null` by design, because the orchestrator spawns a fresh
/// harness process per turn, so no local pid can name the session.
pub fn cloud_info(registry: &Path, agent: &str) -> Option<CloudInfo> {
    let directory = agent_queue::registry::directory(registry, agent).ok()?;
    let text = std::fs::read_to_string(directory.join("agent.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let cloud = value.get("agentcloud").cloned().unwrap_or(Value::Null);
    if value.get("harness").and_then(Value::as_str) != Some("agentcloud")
        && value.get("adapter").and_then(Value::as_str) != Some("agentcloud")
        && cloud.is_null()
    {
        return None;
    }
    let session_id = value
        .get("session_value")
        .and_then(Value::as_str)
        .filter(|session| !session.is_empty())?
        .to_string();
    let endpoint = cloud
        .get("endpoint")
        .and_then(Value::as_str)
        .filter(|endpoint| !endpoint.is_empty())
        .map(str::to_string);
    Some(CloudInfo {
        session_id,
        endpoint,
    })
}

/// Whether an agentcloud session can receive work, as its orchestrator
/// reports it. `Unreachable` is deliberately distinct from `NotLive`: the
/// probe itself failed (binary missing, timeout, non-zero exit, unparsable
/// output), so liveness is unverified rather than disproved, and callers
/// must say so instead of silently passing or failing the coordinator.
#[derive(Debug, Clone, PartialEq)]
pub enum CloudLiveness {
    /// The session is active: running, attached, or waiting for input.
    Live,
    /// The orchestrator answered and the session is absent or inactive.
    NotLive,
    /// The orchestrator could not be asked; liveness is unverified.
    Unreachable(String),
}

/// Judge one session from an `agentcloudctl list` document (a JSON array
/// of fleet rows). A session counts as live when the orchestrator reports
/// it active: a run in flight, a node attached (its `agentterm` viewer),
/// or an activity other than `idle` (for example `waiting` on a queued
/// first prompt). A merely on-disk row (`running: false`, `activity:
/// "idle"`, nothing attached) is a finished session, not a coordinator.
pub fn parse_cloud_liveness(listing: &Value, session_id: &str) -> CloudLiveness {
    let Some(rows) = listing.as_array() else {
        return CloudLiveness::Unreachable("agentcloudctl list printed no JSON array".to_string());
    };
    let Some(row) = rows
        .iter()
        .find(|row| row.get("session_id").and_then(Value::as_str) == Some(session_id))
    else {
        return CloudLiveness::NotLive;
    };
    let running = row.get("running").and_then(Value::as_bool) == Some(true);
    let attached = row
        .get("attached_nodes")
        .and_then(Value::as_array)
        .is_some_and(|nodes| !nodes.is_empty());
    let active = row
        .get("activity")
        .and_then(Value::as_str)
        .is_some_and(|activity| !activity.is_empty() && activity != "idle");
    if running || attached || active {
        CloudLiveness::Live
    } else {
        CloudLiveness::NotLive
    }
}

/// The outcome of injecting one input into an agentcloud session.
#[derive(Debug, Clone, PartialEq)]
pub enum CloudInject {
    /// The orchestrator journaled the input.
    Injected,
    /// The orchestrator refused it before journaling; a retry is safe.
    Refused(String),
    /// The input may have been journaled; never retry it blind.
    Uncertain(String),
}

/// Inject one input into an agentcloud session:
/// `agentcloudctl send --session S --text TEXT --idempotency-key ID
/// --end-of-turn` on the session's recorded endpoint, bounded like a
/// liveness probe. The idempotency key makes a retry after `Refused`
/// journal nothing twice.
pub fn inject_cloud_input(info: &CloudInfo, id: &str, text: &str) -> CloudInject {
    inject_cloud_input_with(info, id, text, &agentcloudctl_binary())
}

/// [`inject_cloud_input`] through one named binary, so a test can use a
/// fake without setting process-wide environment other tests read (#2588).
pub(crate) fn inject_cloud_input_with(
    info: &CloudInfo,
    id: &str,
    text: &str,
    binary: &Path,
) -> CloudInject {
    let mut command = std::process::Command::new(binary);
    command.arg("send");
    if let Some(endpoint) = &info.endpoint {
        command.args(["--ws-url", endpoint]);
    }
    command.args([
        "--session",
        &info.session_id,
        "--text",
        text,
        "--idempotency-key",
        id,
        "--end-of-turn",
    ]);
    match run_bounded(command, CLOUD_PROBE_TIMEOUT * 2) {
        Ok((true, _)) => CloudInject::Injected,
        Ok((false, _)) => CloudInject::Refused(
            "agentcloudctl send exited non-zero; the session refused or could not take the input"
                .to_string(),
        ),
        Err(reason) => CloudInject::Uncertain(reason),
    }
}

/// The `agentcloudctl` binary used for session probes:
/// `$AGENT_TEAMS_AGENTCLOUDCTL`, else `agentcloudctl` on PATH.
pub(crate) fn agentcloudctl_binary() -> PathBuf {
    if let Some(chosen) = std::env::var_os("AGENT_TEAMS_AGENTCLOUDCTL") {
        return PathBuf::from(chosen);
    }
    PathBuf::from("agentcloudctl")
}

/// How long one agentcloud liveness probe may run. The orchestrator is a
/// network service; an unbounded probe would hang `check` exactly when it
/// is down, which is when the answer matters most.
const CLOUD_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Run `command` to completion under `timeout`, returning its success and
/// stdout. The child's stdout is drained on its own thread so a verbose
/// listing can never fill the pipe and stall the probe past its bound.
fn run_bounded(
    mut command: std::process::Command,
    timeout: std::time::Duration,
) -> Result<(bool, String), String> {
    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::null());
    // One deadline for spawn and run together.
    let deadline = std::time::Instant::now() + timeout;
    // ETXTBSY is a just-written executable still open in a sibling
    // thread's forked child (#2588); nothing ran, so try again briefly.
    let mut child = loop {
        match command.spawn() {
            Ok(child) => break child,
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(error) => return Err(format!("cannot run probe: {error}")),
        }
    };
    let reader = child.stdout.take().map(|mut stdout| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = std::io::Read::read_to_string(&mut stdout, &mut text);
            text
        })
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("probe timed out after {}s", timeout.as_secs()));
            }
            Err(error) => return Err(format!("probe wait failed: {error}")),
        }
    };
    let stdout = reader
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    Ok((status.success(), stdout))
}

/// Probe one agentcloud session's liveness through `agentcloudctl list`,
/// bounded by [`CLOUD_PROBE_TIMEOUT`]. The recorded endpoint is passed
/// explicitly so the probe reaches the orchestrator the session lives on.
pub fn probe_cloud_liveness(info: &CloudInfo) -> CloudLiveness {
    probe_cloud_liveness_with(&agentcloudctl_binary(), info, CLOUD_PROBE_TIMEOUT)
}

fn probe_cloud_liveness_with(
    ctl: &Path,
    info: &CloudInfo,
    timeout: std::time::Duration,
) -> CloudLiveness {
    let mut command = std::process::Command::new(ctl);
    command.arg("list");
    if let Some(endpoint) = &info.endpoint {
        command.args(["--ws-url", endpoint]);
    }
    match run_bounded(command, timeout) {
        Ok((true, stdout)) => match serde_json::from_str::<Value>(&stdout) {
            Ok(listing) => parse_cloud_liveness(&listing, &info.session_id),
            Err(error) => CloudLiveness::Unreachable(format!(
                "agentcloudctl list printed invalid JSON: {error}"
            )),
        },
        Ok((false, _)) => CloudLiveness::Unreachable(
            "agentcloudctl list exited non-zero; orchestrator unreachable or refused the probe"
                .to_string(),
        ),
        Err(reason) => CloudLiveness::Unreachable(reason),
    }
}

/// Liveness of one registered agent's agentcloud session, when it is one.
pub fn cloud_liveness(registry: &Path, agent: &str) -> Option<CloudLiveness> {
    let info = cloud_info(registry, agent)?;
    Some(probe_cloud_liveness(&info))
}

/// Whether a designation's coordinator can receive work, however it is
/// hosted: a pinned or Herdr-hosted coordinator by its process identity,
/// an agentcloud coordinator by its orchestrator-reported session state.
#[derive(Debug, Clone, PartialEq)]
pub enum CoordinatorLiveness {
    /// The coordinator can receive work now.
    Live,
    /// The coordinator is verifiably gone or inactive.
    NotLive,
    /// Liveness could not be verified (the orchestrator is unreachable);
    /// distinct from both answers above, never a silent pass.
    Unreachable(String),
}

/// Liveness of the coordinator a designation names.
pub fn coordinator_liveness(
    designation: &Designation,
    registry: Option<&Path>,
) -> CoordinatorLiveness {
    if let Designation::Registry = designation {
        if let Some(registry) = registry {
            if let Some(name) = registry_coordinator_name(registry) {
                if let Some(liveness) = cloud_liveness(registry, &name) {
                    return match liveness {
                        CloudLiveness::Live => CoordinatorLiveness::Live,
                        CloudLiveness::NotLive => CoordinatorLiveness::NotLive,
                        CloudLiveness::Unreachable(reason) => {
                            CoordinatorLiveness::Unreachable(reason)
                        }
                    };
                }
            }
        }
    }
    match coordinator_identity(designation, registry) {
        Some(identity) if identity_alive(&identity) => CoordinatorLiveness::Live,
        _ => CoordinatorLiveness::NotLive,
    }
}

/// Walk `managed_by` from `agent` up to the tree root; returns the chain
/// (agent first, root last). Cycles stop the walk.
pub fn managed_by_chain(registry: &Path, agent: &str) -> Vec<String> {
    let mut chain = vec![agent.to_string()];
    let mut current = agent.to_string();
    for _ in 0..64 {
        match agent_record(registry, &current).and_then(|(_, parent)| parent) {
            Some(parent) if !chain.contains(&parent) => {
                chain.push(parent.clone());
                current = parent;
            }
            _ => break,
        }
    }
    chain
}

/// How the caller stands to a team's coordinator.
#[derive(Debug, PartialEq)]
pub enum SenderStanding {
    /// The caller is (inside) the designated root coordinator.
    Coordinator,
    /// The caller is a lieutenant with a current team-speaker grant
    /// (#3135 org-move-team-speaker), sending as themselves.
    Speaker {
        /// The agent the caller proved to be.
        agent: String,
        /// The grant that lets them send.
        grant_id: String,
    },
    /// The caller is an agent of the team who may not send cross-team.
    NotCoordinator {
        /// The agent the caller proved to be.
        agent: String,
        /// Whether that agent manages others (a lieutenant). Wording
        /// only: a grant is never re-tested against it.
        lieutenant: bool,
        /// Why, naming the team-speaker rule that decided it.
        reason: String,
    },
    /// The caller matched more than one registered agent equally
    /// well, so nobody is proved.
    Ambiguous {
        /// What tied, and why that refuses the send.
        reason: String,
    },
    /// No agent of this team was found in the ancestry.
    Unknown,
}

/// One record's `managed_by` name, read even when the record carries
/// no process identity (an agentcloud worker's parent still counts).
fn record_parent(registry: &Path, agent: &str) -> Option<String> {
    if let Some((_, parent)) = agent_record(registry, agent) {
        return parent;
    }
    let directory = agent_queue::registry::directory(registry, agent).ok()?;
    let text = std::fs::read_to_string(directory.join("agent.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value
        .get("managed_by")
        .and_then(|edge| edge.get("agent"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Who the caller is in one registry, before any standing is judged.
enum Caller {
    Agent {
        name: String,
        identity: Option<ProcessIdentity>,
    },
    Ambiguous(String),
    None,
}

/// Resolve the caller to one registered agent of `registry`.
///
/// The nearest registered process in the ancestry wins
/// ([`Ancestry::nearest`], which itself refuses a tie), and only a
/// caller no local record names falls back to an agentcloud session.
/// That order matters twice over: a lieutenant nested under the
/// coordinator's process must read as themselves, never as the
/// coordinator an ancestor scan would have found first, and a local
/// agent cannot become a cloud session by setting an environment
/// variable. A coordinator with no local identity — an agentcloud
/// coordinator beside a local lieutenant, say — therefore strands
/// nobody, because the coordinator is not looked up at all here.
fn resolve_caller(registry: &Path, cloud_session: Option<&str>) -> Caller {
    let Ok(names) = agent_queue::registry::names(registry) else {
        return Caller::None;
    };
    let candidates: Vec<(String, ProcessIdentity)> = names
        .iter()
        .filter_map(|name| agent_record(registry, name).map(|(id, _)| (name.clone(), id)))
        .collect();
    if let Ok(ancestry) = Ancestry::of_self() {
        let identities: Vec<&ProcessIdentity> =
            candidates.iter().map(|(_, identity)| identity).collect();
        match ancestry.nearest(identities.iter().copied()) {
            Some((index, _)) => {
                let (name, identity) = candidates[index].clone();
                return Caller::Agent {
                    name,
                    identity: Some(identity),
                };
            }
            None => {
                // `nearest` answers None for a tie as well as for no
                // match; a tie proves nobody and must refuse loudly,
                // not fall through to a cloud session or a coordinator.
                let depths: Vec<(usize, &str)> = candidates
                    .iter()
                    .filter_map(|(name, identity)| {
                        ancestry
                            .position(identity)
                            .map(|depth| (depth, name.as_str()))
                    })
                    .collect();
                if let Some(nearest) = depths.iter().map(|(depth, _)| *depth).min() {
                    let tied: Vec<&str> = depths
                        .iter()
                        .filter(|(depth, _)| *depth == nearest)
                        .map(|(_, name)| *name)
                        .collect();
                    return Caller::Ambiguous(format!(
                        "this process ancestry names {} equally well, so nobody is proved; \
                         a team message needs one proved sender (the coordinator, or a \
                         lieutenant with a current team-speaker grant)",
                        tied.join(" and ")
                    ));
                }
            }
        }
    }
    // An agentcloud session has no local harness process to find in
    // the ancestry: the caller proves itself by running inside the
    // session (`$AGENTCLOUD_SESSION_ID`, stamped into every execution
    // the session drives). A cloud lieutenant proves itself exactly
    // the way a cloud coordinator always has.
    let Some(session) = cloud_session.filter(|session| !session.is_empty()) else {
        return Caller::None;
    };
    let matched: Vec<&String> = names
        .iter()
        .filter(|name| cloud_info(registry, name).is_some_and(|info| info.session_id == session))
        .collect();
    match matched.as_slice() {
        [] => Caller::None,
        [name] => Caller::Agent {
            name: (*name).clone(),
            identity: None,
        },
        many => Caller::Ambiguous(format!(
            "$AGENTCLOUD_SESSION_ID names {} in this registry, so nobody is proved; \
             a team message needs one proved sender (the coordinator, or a lieutenant \
             with a current team-speaker grant)",
            many.iter()
                .map(|name| name.as_str())
                .collect::<Vec<_>>()
                .join(" and ")
        )),
    }
}

/// Prove the caller's standing for one declaration on this host: the
/// designated coordinator, a lieutenant with a current team-speaker
/// grant, or a refusal that names the rule.
pub fn sender_standing(declaration: &Declaration, registry: Option<&Path>) -> SenderStanding {
    let cloud = std::env::var("AGENTCLOUD_SESSION_ID").ok();
    sender_standing_with(declaration, registry, &agentctl_binary(), cloud.as_deref())
}

/// [`sender_standing`] through one named binary and cloud session, so
/// a test needs no process-wide environment (#2588).
fn sender_standing_with(
    declaration: &Declaration,
    registry: Option<&Path>,
    binary: &Path,
    cloud_session: Option<&str>,
) -> SenderStanding {
    let caller = registry.map_or(Caller::None, |registry| {
        resolve_caller(registry, cloud_session)
    });
    let (agent, identity) = match caller {
        Caller::Ambiguous(reason) => return SenderStanding::Ambiguous { reason },
        Caller::Agent { name, identity } => (name, identity),
        Caller::None => {
            // Nobody registered is in the ancestry. The coordinator
            // can still be proved where no record could name them: a
            // pinned process, or a registry coordinator whose record
            // carries no identity and whom agentctl reports by pid.
            let coordinator = coordinator_identity_with(&declaration.designation, registry, binary);
            return if coordinator.is_some_and(|identity| ancestry_contains(&identity)) {
                SenderStanding::Coordinator
            } else {
                SenderStanding::Unknown
            };
        }
    };
    let Some(registry) = registry else {
        return SenderStanding::Unknown;
    };
    let names = agent_queue::registry::names(registry).unwrap_or_default();
    let lieutenant = names.iter().any(|other| {
        other != &agent && record_parent(registry, other).as_deref() == Some(agent.as_str())
    });
    let who = format!(
        "you are {agent}{}",
        if lieutenant { ", a lieutenant" } else { "" }
    );
    let refused = |reason: String| SenderStanding::NotCoordinator {
        agent: agent.clone(),
        lieutenant,
        reason,
    };
    if let Designation::Pinned { .. } = declaration.designation {
        let pinned = coordinator_identity_with(&declaration.designation, Some(registry), binary);
        let is_pinned = match (&identity, &pinned) {
            (Some(mine), Some(pinned)) => {
                mine.boot_id == pinned.boot_id
                    && mine.pid == pinned.pid
                    && mine.starttime_ticks == pinned.starttime_ticks
            }
            _ => false,
        };
        if is_pinned {
            return SenderStanding::Coordinator;
        }
        return refused(format!(
            "{who}; this declaration pins its coordinator's process, and a team-speaker \
             grant is consulted only for a registry designation with an agentctl-queue \
             deliverer, so only the pinned coordinator may send; ask your coordinator"
        ));
    }
    if registry_coordinator_name_with(registry, binary).as_deref() == Some(agent.as_str()) {
        return SenderStanding::Coordinator;
    }
    if !speaker_eligible(declaration) {
        return refused(format!(
            "{who}; this team delivers through a {}, and a team-speaker grant is \
             consulted only for a registry designation with an agentctl-queue deliverer, \
             so only the designated coordinator may send; ask your coordinator",
            declaration.deliverer_kind
        ));
    }
    let speakers = match team_roster_with(declaration, binary) {
        Ok(speakers) => speakers,
        Err(reason) => return refused(format!("{who}; {reason}; ask your coordinator")),
    };
    if let Some(grant) = speakers.current(&agent) {
        return SenderStanding::Speaker {
            agent,
            grant_id: grant.grant_id.clone(),
        };
    }
    if let Some(row) = speakers.row(&agent) {
        let why = row
            .reason
            .clone()
            .unwrap_or_else(|| "agentctl does not list it as current".to_string());
        return refused(format!(
            "{who}; your team-speaker grant is not current ({why}), so only the \
             designated coordinator or a lieutenant with a current grant may send; \
             ask your coordinator"
        ));
    }
    if lieutenant {
        refused(format!(
            "{who}, with no current team-speaker grant; only the designated coordinator \
             or a lieutenant the root granted a team-speaker right may send (the root can \
             grant one with `agentctl org speaker grant {agent}`); ask your coordinator"
        ))
    } else {
        refused(format!(
            "{who}; only the designated coordinator or a lieutenant the root granted a \
             team-speaker right may send cross-team; ask your coordinator"
        ))
    }
}

/// Whether this process runs inside the systemd unit `unit` (service proof).
pub fn inside_unit(unit: &str) -> bool {
    std::fs::read_to_string("/proc/self/cgroup")
        .map(|text| {
            text.lines()
                .any(|line| line.split('/').any(|component| component == unit))
        })
        .unwrap_or(false)
}

/// Whether the ancestry contains any known agent harness process of a registry
/// (a worker refused as itself cannot retry as a service).
pub fn ancestry_has_agent(registry: &Path) -> bool {
    let Ok(names) = agent_queue::registry::names(registry) else {
        return false;
    };
    names.iter().any(|name| {
        agent_record(registry, name).is_some_and(|(identity, _)| ancestry_contains(&identity))
    })
}

/// The state directory: `$AGENT_TEAMS_STATE_DIR`, else
/// `$XDG_STATE_HOME/agent-teams`, else `~/.local/state/agent-teams`.
pub fn state_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("AGENT_TEAMS_STATE_DIR") {
        return PathBuf::from(dir);
    }
    if let Some(xdg) = std::env::var_os("XDG_STATE_HOME") {
        return PathBuf::from(xdg).join("agent-teams");
    }
    crate::jsonfile::expand_home("~/.local/state/agent-teams")
}

/// The config directory holding `teams.json` and `routes.d`.
pub fn config_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(xdg).join("agent-teams");
    }
    crate::jsonfile::expand_home("~/.config/agent-teams")
}

/// This host's key: `$AGENT_TEAMS_HOST`, else the machine hostname's first label.
pub fn this_host() -> String {
    if let Ok(host) = std::env::var("AGENT_TEAMS_HOST") {
        if !host.is_empty() {
            return host;
        }
    }
    // The name `machine add` gave this host, when it is not the hostname.
    if let Ok(host) = std::fs::read_to_string(config_dir().join("host")) {
        if !host.trim().is_empty() {
            return host.trim().to_string();
        }
    }
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| {
            s.trim()
                .split('.')
                .next()
                .unwrap_or("localhost")
                .to_string()
        })
        .unwrap_or_else(|_| "localhost".to_string())
}

/// Load every declaration under `<state>/teams.d/*/declaration.json`.
pub fn load_declarations(
    state: &Path,
) -> DataResult<Vec<(String, PathBuf, crate::model::Declaration)>> {
    let mut out = Vec::new();
    let dir = state.join("teams.d");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(out);
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path().join("declaration.json"))
        .filter(|p| p.exists())
        .collect();
    paths.sort();
    for path in paths {
        let declaration = crate::model::load_declaration(&path)?;
        out.push((declaration.team.clone(), path, declaration));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_identity_is_alive_and_in_ancestry() {
        let me = identity_of(u64::from(std::process::id())).expect("self identity");
        assert!(me.valid());
        assert!(identity_alive(&me));
        assert!(ancestry_contains(&me));
        let stale = ProcessIdentity {
            starttime_ticks: me.starttime_ticks + 1,
            ..me.clone()
        };
        assert!(!identity_alive(&stale));
        assert!(!ancestry_contains(&stale));
    }

    #[test]
    fn coordinator_show_parses_fake_agentctl() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("agent-teams-fake-agentctl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let script = dir.join("agentctl");
        let body = "#!/bin/sh\necho '{\"designated\": true, \"name\": \"coordinator\", \"harness_pid\": PID}'\n"
            .replace("PID", &std::process::id().to_string());
        {
            let mut file = std::fs::File::create(&script).expect("script");
            file.write_all(body.as_bytes()).expect("script body");
        }
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("script mode");
        // #2588: never set AGENT_TEAMS_AGENTCTL here. It is process-wide,
        // and health tests running in parallel resolve their fixtures
        // through coordinator_show: this fake answers "coordinator" for
        // every registry, so their designated agent read as missing.
        let show = coordinator_show_with(Path::new("/nonexistent-registry"), &script);
        let show = show.expect("show JSON");
        assert_eq!(show["name"], "coordinator");
        assert_eq!(show["harness_pid"], u64::from(std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn post_exec_record_identity_is_live_and_proves_the_sender() {
        // The identity a headless record must end with after an exec'ing
        // launcher (#1221): observed stably from the live harness process.
        // This process stands in for that harness.
        let me = agent_queue::identity::observe_stable(
            u64::from(std::process::id()),
            std::time::Duration::from_secs(2),
        )
        .expect("stable identity")
        .identity;
        let dir = std::env::temp_dir().join(format!(
            "agent-teams-post-exec-{}-{}",
            std::process::id(),
            me.starttime_ticks
        ));
        let agent_dir = dir.join("agents").join("coordinator");
        std::fs::create_dir_all(&agent_dir).expect("agent dir");
        let record = serde_json::json!({
            "name": "coordinator", "harness_identity": me,
            "managed_by": null,
        });
        std::fs::write(
            agent_dir.join("agent.json"),
            serde_json::to_string(&record).expect("record json"),
        )
        .expect("record file");
        std::fs::write(dir.join("coordinator.json"), "{\"name\": \"coordinator\"}")
            .expect("designation file");
        let (identity, _) = agent_record(&dir, "coordinator").expect("record");
        assert_eq!(identity, me);
        // Liveness and sender proof both accept the post-exec identity.
        assert!(identity_alive(&identity));
        assert!(ancestry_contains(&identity));
        assert_eq!(
            coordinator_liveness(&Designation::Registry, Some(&dir)),
            CoordinatorLiveness::Live
        );
        let declaration = crate::model::parse_declaration(serde_json::json!({
            "team": "tools",
            "deliverer": {"kind": "agentctl-queue", "registry": dir.to_string_lossy()},
            "coordinator": {"designation": "registry"},
        }))
        .expect("declaration");
        assert_eq!(
            sender_standing(&declaration, Some(&dir)),
            SenderStanding::Coordinator
        );
        // The pre-exec / stale image of the same PID would not pass: the
        // executable no longer matches, so liveness is not Alive.
        let mut stale = me.clone();
        stale.executable_inode += 1;
        assert!(!identity_alive(&stale));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_identity_parses_and_matches_ancestry() {
        let me = identity_of(u64::from(std::process::id())).expect("self identity");
        let partial = parse_identity(&serde_json::json!({
            "boot_id": me.boot_id, "pid": me.pid, "starttime_ticks": me.starttime_ticks,
        }))
        .expect("partial identity");
        assert!(!partial.valid());
        assert!(identity_alive(&partial));
        assert!(ancestry_contains(&partial));
    }
}

#[cfg(test)]
mod record_tests {
    use super::*;

    #[test]
    fn record_identity_falls_back_to_custom_process() {
        let dir =
            std::env::temp_dir().join(format!("agent-teams-record-test-{}", std::process::id()));
        let agent_dir = dir.join("coordinator");
        std::fs::create_dir_all(&agent_dir).expect("registry");
        let me = identity_of(u64::from(std::process::id())).expect("self identity");
        let record = serde_json::json!({
            "harness_identity": null,
            "custom_process_identity": me,
            "managed_by": {"agent": "root-1"},
        });
        std::fs::write(
            agent_dir.join("agent.json"),
            serde_json::to_string(&record).expect("record json"),
        )
        .expect("record file");
        std::fs::write(dir.join("coordinator.json"), "{\"name\": \"coordinator\"}")
            .expect("designation file");
        let (identity, managed_by) = agent_record(&dir, "coordinator").expect("record");
        assert_eq!(identity.pid, me.pid);
        assert_eq!(managed_by.as_deref(), Some("root-1"));
        let found =
            coordinator_identity(&Designation::Registry, Some(&dir)).expect("coordinator identity");
        assert_eq!(found.pid, me.pid);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_on_path_finds_executables() {
        let dir = std::env::temp_dir().join(format!("at-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let file = dir.join("agentctl");
        std::fs::write(&file, "#!/bin/sh\n").expect("file");
        let joined =
            std::env::join_paths([PathBuf::from("/nonexistent"), dir.clone()]).expect("join");
        assert_eq!(find_on_path("agentctl", &joined), Some(file));
        assert_eq!(find_on_path("nope", &joined), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn augmented_path_prepends_user_bins() {
        let home = PathBuf::from("/home/someone");
        let current = std::ffi::OsString::from("/usr/bin:/bin");
        let joined = augmented_path(Some(&current), Some(&home)).expect("path");
        let dirs: Vec<_> = std::env::split_paths(&joined).collect();
        assert_eq!(dirs[0], PathBuf::from("/home/someone/.local/bin"));
        assert_eq!(dirs[1], PathBuf::from("/home/someone/bin"));
        assert_eq!(dirs[2], PathBuf::from("/usr/bin"));
        assert!(augmented_path(None, None).is_none());
    }

    const CLOUD_SESSION: &str = "2bed1f68-4b34-4880-b933-4913caecf0e6";

    fn cloud_registry(session: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent-teams-cloud-test-{}-{}",
            std::process::id(),
            session.len()
        ));
        let agent_dir = dir.join("agents").join("coord7");
        std::fs::create_dir_all(&agent_dir).expect("agent dir");
        let record = serde_json::json!({
            "name": "coord7", "harness": "agentcloud", "adapter": "agentcloud",
            "harness_identity": null, "session_value": session,
            "agentcloud": {"endpoint": "wss://orchestrator.example/ws"},
            "managed_by": {"agent": "coord6"},
        });
        std::fs::write(
            agent_dir.join("agent.json"),
            serde_json::to_string(&record).expect("record json"),
        )
        .expect("record file");
        std::fs::write(dir.join("coordinator.json"), "{\"name\": \"coord7\"}")
            .expect("designation file");
        dir
    }

    #[test]
    fn cloud_info_reads_session_without_a_process_identity() {
        let dir = cloud_registry(CLOUD_SESSION);
        let info = cloud_info(&dir, "coord7").expect("cloud info");
        assert_eq!(info.session_id, CLOUD_SESSION);
        assert_eq!(
            info.endpoint.as_deref(),
            Some("wss://orchestrator.example/ws")
        );
        // The same record yields no pinned process identity: that absence
        // is exactly why liveness must come from the orchestrator.
        assert!(agent_record(&dir, "coord7").is_none());
        assert!(coordinator_identity(&Designation::Registry, Some(&dir)).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cloud_liveness_judges_orchestrator_rows() {
        let live_running = serde_json::json!([
            {"session_id": CLOUD_SESSION, "running": true, "activity": "working", "attached_nodes": []}
        ]);
        assert_eq!(
            parse_cloud_liveness(&live_running, CLOUD_SESSION),
            CloudLiveness::Live
        );
        let live_attached = serde_json::json!([
            {"session_id": CLOUD_SESSION, "running": false, "activity": "idle", "attached_nodes": ["node-a"]}
        ]);
        assert_eq!(
            parse_cloud_liveness(&live_attached, CLOUD_SESSION),
            CloudLiveness::Live
        );
        let live_waiting = serde_json::json!([
            {"session_id": CLOUD_SESSION, "running": false, "activity": "waiting", "attached_nodes": []}
        ]);
        assert_eq!(
            parse_cloud_liveness(&live_waiting, CLOUD_SESSION),
            CloudLiveness::Live
        );
        let on_disk = serde_json::json!([
            {"session_id": CLOUD_SESSION, "running": false, "activity": "idle", "attached_nodes": []}
        ]);
        assert_eq!(
            parse_cloud_liveness(&on_disk, CLOUD_SESSION),
            CloudLiveness::NotLive
        );
        let absent = serde_json::json!([{"session_id": "someone-else", "running": true}]);
        assert_eq!(
            parse_cloud_liveness(&absent, CLOUD_SESSION),
            CloudLiveness::NotLive
        );
        assert!(matches!(
            parse_cloud_liveness(&serde_json::json!({"rows": []}), CLOUD_SESSION),
            CloudLiveness::Unreachable(_)
        ));
    }

    #[test]
    fn cloud_probe_distinguishes_down_orchestrator_from_dead_session() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("agent-teams-cloud-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let info = CloudInfo {
            session_id: CLOUD_SESSION.to_string(),
            endpoint: None,
        };
        let write_ctl = |name: &str, body: &str| {
            let script = dir.join(name);
            let mut file = std::fs::File::create(&script).expect("script");
            file.write_all(body.as_bytes()).expect("script body");
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("script mode");
            script
        };
        let live = write_ctl(
            "ctl-live",
            &format!(
                "#!/bin/sh\necho '[{{\"session_id\": \"{CLOUD_SESSION}\", \"running\": false, \"activity\": \"idle\", \"attached_nodes\": [\"node-a\"]}}]'\n"
            ),
        );
        assert_eq!(
            probe_cloud_liveness_with(&live, &info, std::time::Duration::from_secs(10)),
            CloudLiveness::Live
        );
        let down = write_ctl("ctl-down", "#!/bin/sh\nexit 1\n");
        assert!(matches!(
            probe_cloud_liveness_with(&down, &info, std::time::Duration::from_secs(10)),
            CloudLiveness::Unreachable(_)
        ));
        let garbage = write_ctl("ctl-garbage", "#!/bin/sh\necho 'not json'\n");
        assert!(matches!(
            probe_cloud_liveness_with(&garbage, &info, std::time::Duration::from_secs(10)),
            CloudLiveness::Unreachable(_)
        ));
        let slow = write_ctl("ctl-slow", "#!/bin/sh\nsleep 5\n");
        assert!(matches!(
            probe_cloud_liveness_with(&slow, &info, std::time::Duration::from_millis(200)),
            CloudLiveness::Unreachable(_)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lanes_supported_reads_the_queue_lanes() {
        let with = serde_json::json!({"queue": {"lanes": ["inbox.v2", "cancel"]}});
        let without = serde_json::json!({"queue": {"lanes": []}});
        let older = serde_json::json!({"interactive": {}});
        assert!(lanes_supported(&with));
        assert!(!lanes_supported(&without));
        assert!(!lanes_supported(&older));
    }
}

/// #3135 org-move-team-speaker: who a caller proves themselves to be,
/// against a fake agentctl that answers `coordinator show` and
/// `org speaker list` from fixture files. No live registry is read.
#[cfg(test)]
mod speaker_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    const GRANT: &str = "0123456789abcdef0123456789abcdef";

    struct Fixture {
        registry: PathBuf,
        agentctl: PathBuf,
    }

    impl Fixture {
        fn new(coordinator: &str) -> Fixture {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let registry = std::env::temp_dir().join(format!(
                "agent-teams-speaker-proof-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&registry);
            std::fs::create_dir_all(registry.join("agents")).expect("registry");
            std::fs::write(
                registry.join("coordinator.json"),
                serde_json::json!({"name": coordinator}).to_string(),
            )
            .expect("designation");
            let agentctl = registry.join("agentctl");
            std::fs::write(
                &agentctl,
                "#!/bin/sh\n\
                 reg=$2\n\
                 case \"$3 $4 $5\" in\n\
                 'coordinator show ') name=$(sed -n 's/.*\"name\":\"\\([^\"]*\\)\".*/\\1/p' \"$reg/coordinator.json\"); printf '{\"designated\":true,\"name\":\"%s\"}\\n' \"$name\" ;;\n\
                 'org speaker list') cat \"$reg/speakers.json\" ;;\n\
                 *) exit 1 ;;\n\
                 esac\n",
            )
            .expect("fake agentctl");
            std::fs::set_permissions(&agentctl, std::fs::Permissions::from_mode(0o755))
                .expect("fake mode");
            let fixture = Fixture { registry, agentctl };
            fixture.speakers(coordinator, &[]);
            fixture
        }

        fn agent(
            &self,
            name: &str,
            identity: Option<&ProcessIdentity>,
            parent: Option<&str>,
            cloud: Option<&str>,
        ) {
            let dir = self.registry.join("agents").join(name);
            std::fs::create_dir_all(&dir).expect("agent dir");
            let mut record = serde_json::json!({
                "name": name,
                "harness_identity": identity,
                "managed_by": parent.map(|agent| serde_json::json!({"agent": agent})),
            });
            if let Some(session) = cloud {
                record["harness"] = serde_json::json!("agentcloud");
                record["adapter"] = serde_json::json!("agentcloud");
                record["session_value"] = serde_json::json!(session);
                record["agentcloud"] = serde_json::json!({"endpoint": "wss://example.invalid/ws"});
            }
            std::fs::write(dir.join("agent.json"), record.to_string()).expect("record");
        }

        fn speakers(&self, coordinator: &str, rows: &[Value]) {
            std::fs::write(
                self.registry.join("speakers.json"),
                serde_json::json!({
                    "schema": "agentctl-team-speakers/v1",
                    "registry": self.registry.to_string_lossy(),
                    "coordinator": {"name": coordinator},
                    "speakers": rows,
                })
                .to_string(),
            )
            .expect("speakers");
        }

        fn grant(&self, coordinator: &str, name: &str, current: bool, reason: Option<&str>) {
            self.speakers(
                coordinator,
                &[serde_json::json!({
                    "name": name, "grant_id": GRANT, "granted_by": coordinator,
                    "granted_at": 1_700_000_000, "current": current, "reason": reason,
                })],
            );
        }

        fn declaration(&self, kind: &str, pinned: Option<&ProcessIdentity>) -> Declaration {
            let coordinator = match pinned {
                Some(identity) => serde_json::json!({
                    "designation": "pinned", "harness_identity": identity,
                }),
                None => serde_json::json!({"designation": "registry"}),
            };
            crate::model::parse_declaration(serde_json::json!({
                "team": "tools",
                "deliverer": {"kind": kind, "registry": self.registry.to_string_lossy()},
                "coordinator": coordinator,
            }))
            .expect("declaration")
        }

        fn standing(&self, declaration: &Declaration) -> SenderStanding {
            sender_standing_with(declaration, Some(&self.registry), &self.agentctl, None)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.registry);
        }
    }

    fn me() -> ProcessIdentity {
        identity_of(u64::from(std::process::id())).expect("self identity")
    }

    fn dead() -> ProcessIdentity {
        let mut identity = me();
        identity.starttime_ticks += 999_999;
        identity
    }

    fn reason(standing: &SenderStanding) -> String {
        match standing {
            SenderStanding::NotCoordinator { reason, .. }
            | SenderStanding::Ambiguous { reason } => reason.clone(),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn a_nested_lieutenant_is_proved_as_themselves() {
        // The coordinator really is an ancestor of this process, so
        // the old coordinator-first scan would have called the
        // lieutenant the coordinator.
        let fixture = Fixture::new("coord");
        let parent = Ancestry::of_self().expect("ancestry").links[1].pid;
        fixture.agent("coord", identity_of(parent).as_ref(), None, None);
        fixture.agent("lt", Some(&me()), Some("coord"), None);
        fixture.agent("w1", Some(&dead()), Some("lt"), None);
        let declaration = fixture.declaration("agentctl-queue", None);

        let refused = fixture.standing(&declaration);
        assert!(
            reason(&refused)
                .contains("you are lt, a lieutenant, with no current team-speaker grant"),
            "{refused:?}"
        );
        fixture.grant("coord", "lt", true, None);
        assert_eq!(
            fixture.standing(&declaration),
            SenderStanding::Speaker {
                agent: "lt".to_string(),
                grant_id: GRANT.to_string(),
            }
        );
        // A revoked or superseded grant is not current, and the
        // refusal carries agentctl's own reason.
        fixture.grant("coord", "lt", false, Some("the root generation changed"));
        let refused = fixture.standing(&declaration);
        assert!(
            reason(&refused).contains("not current (the root generation changed)"),
            "{refused:?}"
        );
    }

    #[test]
    fn cloud_coordinators_and_cloud_lieutenants_both_prove_speakers() {
        // A local lieutenant beside an agentcloud coordinator: the
        // coordinator has no local identity, which used to end the
        // scan before any agent was looked at.
        let fixture = Fixture::new("coord");
        fixture.agent("coord", None, None, Some("session-coord"));
        fixture.agent("lt", Some(&me()), Some("coord"), None);
        fixture.grant("coord", "lt", true, None);
        let declaration = fixture.declaration("agentctl-queue", None);
        assert!(matches!(
            fixture.standing(&declaration),
            SenderStanding::Speaker { .. }
        ));
        // The lieutenant manages nobody here, and that is not
        // re-tested: agentctl's current grant is the whole judgement.

        // A cloud lieutenant proves itself through its session, the
        // way a cloud coordinator does.
        let fixture = Fixture::new("coord");
        fixture.agent("coord", Some(&dead()), None, None);
        fixture.agent("lt", None, Some("coord"), Some("session-lt"));
        fixture.agent("w1", None, Some("lt"), Some("session-w1"));
        fixture.grant("coord", "lt", true, None);
        let declaration = fixture.declaration("agentctl-queue", None);
        assert_eq!(
            sender_standing_with(
                &declaration,
                Some(&fixture.registry),
                &fixture.agentctl,
                Some("session-lt"),
            ),
            SenderStanding::Speaker {
                agent: "lt".to_string(),
                grant_id: GRANT.to_string(),
            }
        );
        // A local agent cannot become that session by setting the
        // variable: the ancestry names the worker first.
        fixture.agent("w1", Some(&me()), Some("lt"), None);
        let standing = sender_standing_with(
            &declaration,
            Some(&fixture.registry),
            &fixture.agentctl,
            Some("session-lt"),
        );
        assert!(reason(&standing).contains("you are w1"), "{standing:?}");
    }

    #[test]
    fn ties_workers_and_teams_without_speaker_queues_are_refused() {
        // Two records naming this same process prove nobody.
        let fixture = Fixture::new("coord");
        fixture.agent("coord", Some(&dead()), None, None);
        fixture.agent("lt", Some(&me()), Some("coord"), None);
        fixture.agent("lt2", Some(&me()), Some("coord"), None);
        fixture.grant("coord", "lt", true, None);
        let declaration = fixture.declaration("agentctl-queue", None);
        let standing = fixture.standing(&declaration);
        assert!(
            matches!(standing, SenderStanding::Ambiguous { .. })
                && reason(&standing).contains("names lt and lt2 equally well"),
            "{standing:?}"
        );

        // A worker, and every shape of team the grant cannot apply
        // to. Each refusal names the team-speaker rule.
        let fixture = Fixture::new("coord");
        fixture.agent("coord", Some(&dead()), None, None);
        fixture.agent("w1", Some(&me()), Some("coord"), None);
        let queue = fixture.declaration("agentctl-queue", None);
        let standing = fixture.standing(&queue);
        assert!(
            reason(&standing).contains(
                "only the designated coordinator or a lieutenant the root granted a team-speaker right"
            ),
            "{standing:?}"
        );
        fixture.grant("coord", "w1", true, None);
        for kind in ["hook-inbox", "command"] {
            let standing = fixture.standing(&fixture.declaration(kind, None));
            assert!(
                reason(&standing).contains(&format!("delivers through a {kind}"))
                    && reason(&standing).contains("agentctl-queue deliverer"),
                "{kind}: {standing:?}"
            );
        }
        let pinned = fixture.declaration("agentctl-queue", Some(&dead()));
        let standing = fixture.standing(&pinned);
        assert!(
            reason(&standing).contains("pins its coordinator's process")
                && reason(&standing).contains("only the pinned coordinator may send"),
            "{standing:?}"
        );
        // The pinned coordinator themselves still send.
        let mine = fixture.declaration("agentctl-queue", Some(&me()));
        assert_eq!(fixture.standing(&mine), SenderStanding::Coordinator);
    }

    #[test]
    fn an_agentctl_too_old_to_answer_blames_itself() {
        let fixture = Fixture::new("coord");
        fixture.agent("coord", Some(&dead()), None, None);
        fixture.agent("lt", Some(&me()), Some("coord"), None);
        fixture.agent("w1", Some(&dead()), Some("lt"), None);
        let declaration = fixture.declaration("agentctl-queue", None);
        let standing = sender_standing_with(
            &declaration,
            Some(&fixture.registry),
            Path::new("/bin/false"),
            None,
        );
        assert!(
            reason(&standing).contains("does not answer `org speaker list`")
                && reason(&standing).contains("probably too old"),
            "{standing:?}"
        );
        // A malformed answer, and one for another registry, prove
        // nobody either.
        std::fs::write(fixture.registry.join("speakers.json"), "{\"schema\": 1}")
            .expect("malformed");
        assert!(team_speakers_with(&fixture.registry, &fixture.agentctl).is_err());
        fixture.grant("coord", "lt", true, None);
        let mut document: Value = serde_json::from_str(
            &std::fs::read_to_string(fixture.registry.join("speakers.json")).expect("speakers"),
        )
        .expect("json");
        document["registry"] = serde_json::json!("/nonexistent-registry");
        std::fs::write(fixture.registry.join("speakers.json"), document.to_string())
            .expect("other registry");
        assert!(team_speakers_with(&fixture.registry, &fixture.agentctl)
            .is_err_and(|reason| reason.contains("another registry")));
    }
}
