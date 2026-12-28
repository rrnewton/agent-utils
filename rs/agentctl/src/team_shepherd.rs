//! The always-on one-shot recovery shepherd (`#1559`, Phase 2): after a
//! boot, it judges recovery from `team manifest` facts with stateless
//! one-shot agent calls (`run-agent-prompt`: muse, then claude, then
//! codex) and effects only through `team act`.
//!
//! One incident per restore epoch (kernel boot plus user-manager
//! identity, the epoch the restore replay guard uses). Inside the
//! incident it loops bounded rounds until every judged team is a
//! deterministic YES (lead running, bridge healthy, handoff acked —
//! each an explicit pass; held/skipped never count) or bounded give-up
//! escalates and stamps. A mid-session death is not its job: watch,
//! `team kick` and the driver own that; the shepherd re-enters only on
//! a new epoch or an explicit manual run, which resumes or no-ops
//! against the existing stamp.
//!
//! Two restorers, mechanised from the team-restore skill's step 0: a
//! team whose lead is live is judged read-only and never acted on, and
//! only the invocation's own registry (the `--registry` team) is ever
//! acted on — every team in `--config` is judged read-only. The
//! shepherd state flock is held only for the constant-time load/save
//! of its small state and stamp files, never across a manifest build,
//! a restore, a one-shot call, or a `team act` wait.
//!
//! Persisted files live only under the shepherd state directory
//! (`<state root>/shepherd/<team-key>/<boot-id>@<manager-start-ticks>/`): `state.json` (resumable round
//! bookkeeping) and `stamp.json` (the terminal verdict). No older
//! reader opens either path, and no driver record field changes.
//! The claim, state, stamp and alarm are read through one bounded
//! private regular-file reader (#3043): only an absent file is
//! absent, and a present one that cannot be proved this incident's
//! refuses by path, left alone, instead of repeating or inventing
//! recovery.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::agent::AgentError;
use crate::restore::{Host, RestoreConfig, RestoreEpoch};
use crate::subagents::ManagedApi;
use crate::team_manifest::manifest_team_with_verify;
use crate::team_verify::{explicit_yes, VerifyOptions};

/// Schema of the terminal stamp document.
pub const SHEPHERD_STAMP_SCHEMA: &str = "agentctl-team-shepherd-stamp/v1";
/// Schema of the resumable per-incident state document.
pub const SHEPHERD_STATE_SCHEMA: &str = "agentctl-team-shepherd-state/v1";
/// Schema of the `team shepherd` run report printed on stdout.
pub const SHEPHERD_REPORT_SCHEMA: &str = "agentctl-team-shepherd/v1";
/// Largest incident claim read or written (#3043): one bound, so a
/// write can never leave a claim the reader refuses. A written claim
/// is well under a kilobyte beside its registry path, so this is
/// headroom for a long path and unknown v1 fields, not a new policy.
const MAX_CLAIM_BYTES: u64 = 64 * 1024;
/// Largest shepherd state read or written (#3043), on the same terms:
/// fixed bookkeeping, at most one delivered kind per page kind, and a
/// judge the wrapper bound below already keeps short.
const MAX_STATE_BYTES: u64 = 64 * 1024;
/// Largest shepherd stamp read or written (#3043). The stamp is the
/// one incident file that grows with use: a summary row keyed by
/// registry path per judged team. This holds thousands of such rows
/// at real path lengths, and the writer refuses past it by name
/// instead of leaving a stamp no reader will take.
const MAX_STAMP_BYTES: u64 = 16 << 20;
/// Longest judge identity kept from a wrapper attempt line (#3043).
/// The token comes from subprocess output, so without a bound a
/// profile name could grow state and stamp past their caps; a
/// longer token is no identity, and the attempt's harness answers.
const MAX_JUDGE_BYTES: usize = 256;
/// Bytes left for a timestamp in a recordability candidate whose
/// timestamp is `0.0`: past the longest finite `f64` serde_json
/// writes, so the time a restore or heartbeat actually records can
/// never be the field that crosses a cap (#3043).
const TIMESTAMP_JSON_RESERVE: usize = 32;
/// The page kinds one shepherd run can deliver, named once so the
/// state recordability candidate can hold every one of them.
const PAGE_SUPERVISOR_FAILED: &str = "supervisor-failed";
const PAGE_WEDGED: &str = "wedged";
const PAGE_CLAIM_LOSS: &str = "claim-loss";
const PAGE_GIVE_UP: &str = "give-up";
const SHEPHERD_PAGE_KINDS: [&str; 4] = [
    PAGE_SUPERVISOR_FAILED,
    PAGE_WEDGED,
    PAGE_CLAIM_LOSS,
    PAGE_GIVE_UP,
];

type Result<T> = std::result::Result<T, AgentError>;

fn fail(message: impl Into<String>) -> AgentError {
    AgentError::Delivery(message.into())
}

/// Bounds and wiring for one shepherd run, from the CLI flags of the
/// same names (defaults are the approved phase-plan bounds).
#[derive(Clone, Debug)]
pub struct ShepherdOptions {
    /// Agentctl state root (default: `$XDG_STATE_HOME/agentctl`, else
    /// `~/.local/state/agentctl`).
    pub state_dir: Option<PathBuf>,
    /// Maximum judgement rounds in one incident.
    pub max_rounds: u32,
    /// Maximum wall minutes in one incident.
    pub max_minutes: u64,
    /// Hard seconds budget for one `run-agent-prompt` chain.
    pub call_timeout_seconds: u64,
    /// Seconds between rounds.
    pub round_delay_seconds: u64,
    /// Consecutive identical-manifest rounds that escalate early.
    pub no_progress_rounds: u32,
    /// The `run-agent-prompt` executable.
    pub run_agent_prompt: PathBuf,
    /// Ordered recovery profiles file, when the team configured one.
    pub profile_file: Option<PathBuf>,
    /// Incident claim file to heartbeat while running, when launched
    /// through `start-recovery`.
    pub claim_file: Option<PathBuf>,
    /// Seconds before a dead claim with no heartbeat counts as stale.
    pub stale_seconds: f64,
    /// Minutes a restore may run before the wedged escalation is
    /// enqueued (the loop keeps watching past it).
    pub restore_bound_minutes: u64,
    /// Escalation route file for pages (default: the synced
    /// escalation.toml; never the default under a test harness).
    pub escalation_config: Option<PathBuf>,
    /// Seconds a `team act` execution may wait for its receipt.
    pub act_wait_seconds: u64,
}

impl Default for ShepherdOptions {
    fn default() -> Self {
        Self {
            state_dir: None,
            max_rounds: 20,
            max_minutes: 120,
            call_timeout_seconds: 300,
            round_delay_seconds: 30,
            no_progress_rounds: 2,
            run_agent_prompt: PathBuf::from("run-agent-prompt"),
            profile_file: None,
            claim_file: None,
            stale_seconds: 180.0,
            restore_bound_minutes: 60,
            escalation_config: None,
            act_wait_seconds: 60,
        }
    }
}

/// Resumable bookkeeping for one incident, persisted between rounds so
/// a restarted shepherd resumes instead of repeating effects.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct ShepherdState {
    /// Always [`SHEPHERD_STATE_SCHEMA`].
    pub schema: String,
    /// Kernel boot this incident belongs to.
    pub boot_id: String,
    /// Owning team's incident id (12 hex), once known.
    pub incident: String,
    /// Rounds completed so far.
    pub round: u32,
    /// SHA-256 of the owning team's last manifest, for no-progress.
    pub last_manifest_hash: String,
    /// Consecutive rounds with an identical owning-team manifest.
    pub no_progress: u32,
    /// The deterministic restore arm already ran for this incident.
    pub restore_done: bool,
    /// The owned restore child's pid (0 = none), recorded so a
    /// restarted supervisor re-adopts the running restore instead of
    /// starting a second one.
    #[serde(default)]
    pub restore_pid: u32,
    /// `/proc` start ticks of `restore_pid`, verifying the record.
    #[serde(default)]
    pub restore_pid_start: String,
    /// Unix seconds the restore child started (wedged bound).
    #[serde(default)]
    pub restore_started_at: f64,
    /// The wedged-restore escalation was already enqueued.
    #[serde(default)]
    pub wedged_escalated: bool,
    /// Verdict kinds already paged this incident (at most one
    /// delivered page per kind).
    #[serde(default)]
    pub page_delivered: Vec<String>,
    /// Page delivery attempts this incident (retries only follow
    /// failures).
    #[serde(default)]
    pub page_attempts: u32,
    /// One grace round after restore finishes before no-progress
    /// counting resumes.
    #[serde(default)]
    pub restore_settle: bool,
    /// Harness that answered the latest one-shot (`none` until one does).
    pub judge: String,
}

/// Facts the loop gathered for one team in one round.
struct TeamRound {
    registry: PathBuf,
    manifest: Value,
    yes: bool,
    lead_live: bool,
    facts_unknown: bool,
}

/// The shepherd state directory for one team's one incident:
/// `<state root>/shepherd/<team-key>/<boot-id>@<manager-start-ticks>/` (B1: a
/// host's teams never share a stamp or state file, and a user-manager
/// restart begins a new epoch in the same boot).
pub fn shepherd_dir(state_dir: Option<&Path>, registry: &Path, epoch_key: &str) -> Option<PathBuf> {
    Some(
        state_root(state_dir)?
            .join("shepherd")
            .join(crate::restore::team_key(registry))
            .join(epoch_key.replace('/', "-")),
    )
}

fn state_root(state_dir: Option<&Path>) -> Option<PathBuf> {
    match state_dir {
        Some(dir) => Some(dir.to_path_buf()),
        None => {
            crate::restore::default_report_dir().and_then(|dir| dir.parent().map(Path::to_path_buf))
        }
    }
}

/// One incident file as one bounded private regular file, or `None`
/// when the file or its directory is missing (#3043). This is the one
/// reader for the claim, state, stamp and alarm: only a truly absent
/// file is absent. A dangling link is not missing, because
/// `O_NOFOLLOW` refuses it, as it refuses a link to a valid file.
/// `O_NONBLOCK` means a pipe where an incident file belongs is
/// rejected by the type check instead of blocking its reader for
/// ever, under the claim flock included. Private mode is the
/// writers' own contract, because the atomic temporary has always
/// been created `0o600`. No links left means a writer renamed a
/// replacement over the file after it was opened, so what was opened
/// is a complete earlier copy; more than one link is a hard link to
/// the file, and is refused. The cap is refused from the opened
/// length, naming the size and the cap, before any byte is read, and
/// a file that changes length while it is read is refused rather
/// than returned in part. Duplicate JSON keys are refused instead of
/// last-wins, the document must be an object, and its bytes are left
/// alone whatever is wrong.
fn read_incident_object(path: &Path, cap: u64, kind: &str) -> Result<Option<Value>> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let mut file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(fail(format!("cannot read {}: {error}", path.display()))),
    };
    let metadata = file
        .metadata()
        .map_err(|error| fail(format!("cannot read {}: {error}", path.display())))?;
    // SAFETY: geteuid takes no arguments and cannot fail.
    if !metadata.file_type().is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.nlink() > 1
        || metadata.permissions().mode() & 0o077 != 0
    {
        return Err(fail(format!(
            "{} is not a private owner-only regular file",
            path.display()
        )));
    }
    if metadata.len() > cap {
        return Err(fail(format!(
            "{} is {} bytes, over the {cap}-byte {kind} limit",
            path.display(),
            metadata.len()
        )));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| fail(format!("cannot read {}: {error}", path.display())))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) != metadata.len() {
        return Err(fail(format!(
            "{} changed while it was read",
            path.display()
        )));
    }
    let value: Value = chat_subscription_plugin::decode_strict_json(&bytes)
        .map_err(|error| fail(format!("{} is not a {kind}: {error}", path.display())))?;
    if !value.is_object() {
        return Err(fail(format!("{} is not a JSON object", path.display())));
    }
    Ok(Some(value))
}

/// What `atomic_json` writes for `value`: the pretty document and
/// its newline, counted before any file is touched.
fn incident_encoded_len(value: &Value) -> Result<usize> {
    Ok(serde_json::to_vec_pretty(value)
        .map_err(|error| fail(error.to_string()))?
        .len()
        + 1)
}

/// Write one incident file atomically, refusing the exact document
/// past its reader's cap, naming the size and the cap and leaving
/// the file alone (#3043), so no writer leaves what no reader takes.
fn write_incident_object(path: &Path, value: &Value, cap: u64, kind: &str) -> Result<()> {
    let encoded = incident_encoded_len(value)?;
    if u64::try_from(encoded).unwrap_or(u64::MAX) > cap {
        return Err(fail(format!(
            "{} would be {encoded} bytes, over the {cap}-byte {kind} limit",
            path.display()
        )));
    }
    crate::agent::atomic_json(path, value).map_err(|error| fail(error.to_string()))
}

/// Whether `value` is an incident id as `incident_id` writes one:
/// twelve lowercase hex characters.
fn valid_incident(value: &str) -> bool {
    value.len() == 12
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Whether `value` is `/proc` start ticks as a writer records them:
/// the kernel's unsigned long long, so twenty digits at most.
fn valid_ticks(value: &str) -> bool {
    !value.is_empty() && value.len() <= 20 && value.bytes().all(|byte| byte.is_ascii_digit())
}

/// The incident claim at `path`, or `None` when absent (#3043). A
/// present claim must carry the claim schema and the fields the
/// claiming and status decisions use: a real incident and boot, a
/// pid that could own it, and a finite, non-negative heartbeat. The
/// fields a later build added stay optional, because a live claim
/// from before `epoch_key`, `pid_start` or `supervisor_pending`
/// must still block; when one is present it must be what its writer
/// writes, an epoch key a directory could be named for included.
/// The recorded registry is not judged: callers spell one registry
/// differently, and the claim's directory already names the team.
/// Unknown v1 fields ride along, so a heartbeat keeps them. No
/// loader error echoes an unproved value (#3043): a value inside
/// its file's cap can still be far past the alarm a failure page
/// leaves, so the error names the path and the term alone.
pub(crate) fn load_claim(path: &Path) -> Result<Option<Value>> {
    let Some(claim) = read_incident_object(path, MAX_CLAIM_BYTES, "recovery claim")? else {
        return Ok(None);
    };
    let bad = |detail: &str| fail(format!("{} {detail}", path.display()));
    if claim["schema"] != CLAIM_SCHEMA {
        return Err(bad(&format!("does not carry the {CLAIM_SCHEMA} schema")));
    }
    if !claim["incident"].as_str().is_some_and(valid_incident) {
        return Err(bad("records no valid incident"));
    }
    if !claim["boot_id"]
        .as_str()
        .is_some_and(|boot| !boot.is_empty())
    {
        return Err(bad("records no boot"));
    }
    if !claim["pid"]
        .as_u64()
        .is_some_and(|pid| (1..=u64::from(u32::MAX)).contains(&pid))
    {
        return Err(bad("records no pid that could own the incident"));
    }
    if !claim["heartbeat_at"]
        .as_f64()
        .is_some_and(|at| at.is_finite() && at >= 0.0)
    {
        return Err(bad("records no finite, non-negative heartbeat"));
    }
    if let Some(epoch_key) = claim.get("epoch_key") {
        if !epoch_key
            .as_str()
            .is_some_and(|key| !key.is_empty() && key != "." && key != "..")
        {
            return Err(bad("records no usable epoch key"));
        }
    }
    if let Some(start) = claim.get("pid_start").filter(|value| !value.is_null()) {
        if !start.as_str().is_some_and(valid_ticks) {
            return Err(bad("records pid start ticks no process could have"));
        }
    }
    if let Some(pending) = claim.get("supervisor_pending") {
        if !pending.is_boolean() {
            return Err(bad("records a supervisor_pending that is no boolean"));
        }
    }
    Ok(Some(claim))
}

/// Bytes `claim` can need once a heartbeat rewrites it (#3043): the
/// exact pretty document, unknown fields kept, with the pending
/// flag a heartbeat always records and room for its timestamp. A
/// claim the reader takes can still sit close enough to the cap
/// that this resave crosses it, in a compact spelling above all.
fn claim_heartbeat_len(claim: &Value) -> Result<usize> {
    let mut candidate = claim.clone();
    candidate["heartbeat_at"] = json!(0.0);
    candidate["supervisor_pending"] = json!(false);
    Ok(incident_encoded_len(&candidate)? + TIMESTAMP_JSON_RESERVE)
}

/// Refuse a claim this process would own but could never heartbeat
/// (#3043), by path and before it is owned or written, instead of
/// a heartbeat answering transient for ever. A live foreign claim
/// is never held to this: it blocks as it stands, and a claim
/// rewritten past this headroom under its owner keeps the
/// heartbeat's transient retry rule.
fn ensure_claim_heartbeatable(path: &Path, claim: &Value) -> Result<()> {
    let needed = claim_heartbeat_len(claim)?;
    if u64::try_from(needed).unwrap_or(u64::MAX) > MAX_CLAIM_BYTES {
        return Err(fail(format!(
            "{} would need {needed} bytes, over the {MAX_CLAIM_BYTES}-byte recovery claim \
             limit, to heartbeat",
            path.display()
        )));
    }
    Ok(())
}

/// The escalation alarm at `path`, or `None` when absent (#3043): the
/// alarm schema, the string fields status shows, an incident that
/// is empty only as a start failure paged before an epoch could be
/// derived writes it, and a finite, non-negative time.
pub(crate) fn load_alarm(path: &Path) -> Result<Option<Value>> {
    let Some(alarm) = read_incident_object(
        path,
        crate::team_escalate::MAX_ALARM_BYTES,
        "recovery alarm",
    )?
    else {
        return Ok(None);
    };
    let bad = |detail: &str| fail(format!("{} {detail}", path.display()));
    if alarm["schema"] != crate::team_escalate::ALARM_SCHEMA {
        return Err(bad(&format!(
            "does not carry the {} schema",
            crate::team_escalate::ALARM_SCHEMA
        )));
    }
    for field in ["host", "team", "text", "detail"] {
        if !alarm[field].is_string() {
            return Err(bad(&format!("records no {field} string")));
        }
    }
    if !alarm["incident"]
        .as_str()
        .is_some_and(|incident| incident.is_empty() || valid_incident(incident))
    {
        return Err(bad("records no valid incident"));
    }
    if !alarm["at"]
        .as_f64()
        .is_some_and(|at| at.is_finite() && at >= 0.0)
    {
        return Err(bad("records no finite, non-negative time"));
    }
    Ok(Some(alarm))
}

/// Whether start-recovery's restore child is still running, from
/// the claim's recorded restore pid plus start ticks, as a build
/// that recorded the child in the claim wrote them. An absent claim,
/// or one recording no restore, is not running; a present claim
/// that cannot be proved is the reader's error by path, never a
/// quiet `false` (#3043).
pub fn restore_running(claim_path: &Path) -> Result<bool> {
    let Some(claim) = load_claim(claim_path)? else {
        return Ok(false);
    };
    let Some(recorded) = claim.get("restore_pid") else {
        return Ok(false);
    };
    let Some(pid) = recorded
        .as_u64()
        .filter(|pid| (1..=u64::from(u32::MAX)).contains(pid))
    else {
        return Err(fail(format!(
            "{} records no pid that could be the restore",
            claim_path.display()
        )));
    };
    let start = match claim.get("restore_pid_start") {
        None => None,
        Some(value) if value.is_null() => None,
        Some(value) => match value.as_str().filter(|ticks| valid_ticks(ticks)) {
            Some(ticks) => Some(ticks),
            None => {
                return Err(fail(format!(
                    "{} records restore start ticks no process could have",
                    claim_path.display()
                )))
            }
        },
    };
    Ok(match (start, pid_start_ticks(pid)) {
        (Some(recorded), Some(current)) => recorded == current,
        _ => Path::new(&format!("/proc/{pid}")).exists(),
    })
}

/// The epoch key for one boot plus manager start: `boot@ticks`,
/// or `boot@nomgr` when no manager start ticks can be read. This
/// pure mapping is the whole derivation; [`epoch_identity`] only
/// supplies the ticks.
pub fn epoch_key(boot_id: &str, manager_ticks: Option<&str>) -> String {
    match manager_ticks {
        Some(ticks) if !ticks.is_empty() => format!("{boot_id}@{ticks}"),
        _ => format!("{boot_id}@nomgr"),
    }
}

/// The canonical epoch identity for claims and state directories:
/// the boot id plus the user manager's `/proc` start ticks ONLY
/// (S3). One derivation, never systemctl-dependent, never btime:
/// whether systemctl answers, and how, cannot change the key, so
/// one manager epoch always maps to one incident directory. When
/// no manager process can be found the identity is the boot alone
/// (`@nomgr`), for every caller alike. This never fails, so a
/// transient manager read can never block recovery (S9).
pub fn epoch_identity(host: &dyn Host, epoch: &RestoreEpoch) -> Result<String> {
    Ok(epoch_key(
        &epoch.boot_id,
        host.manager_start_ticks().as_deref(),
    ))
}

/// SHA-256 of a manifest's canonical JSON text.
pub fn manifest_hash(manifest: &Value) -> String {
    let text = serde_json::to_string(manifest).unwrap_or_default();
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

/// The progress hash: the manifest with volatile fields (`checked_at`
/// timestamps and other per-build clock readings) removed, so two
/// rounds over unchanged facts hash identically (S2).
pub fn progress_hash(manifest: &Value) -> String {
    fn strip(value: &mut Value) {
        match value {
            Value::Object(map) => {
                // checked_at clocks and evidence prose (which
                // embeds ages) are volatile; check identities,
                // statuses and agent facts are the progress signal.
                map.retain(|key, _| key != "checked_at" && key != "evidence");
                for inner in map.values_mut() {
                    strip(inner);
                }
            }
            Value::Array(items) => {
                for inner in items {
                    strip(inner);
                }
            }
            _ => {}
        }
    }
    let mut projected = manifest.clone();
    strip(&mut projected);
    manifest_hash(&projected)
}

/// The proposal a one-shot answer carries: its last JSON line with an
/// `action` field. Anything else is judgement prose, not a proposal.
pub fn parse_proposal(answer: &str) -> Option<Value> {
    answer.lines().rev().find_map(|line| {
        let line = line.trim();
        if !line.starts_with('{') {
            return None;
        }
        let value: Value = serde_json::from_str(line).ok()?;
        value.get("action")?.is_string().then_some(value)
    })
}

/// The `team act` argv (after `team act`) for a validated proposal, or
/// the refusal reason. Only allowlisted actions with their required
/// fields survive; a session gap's candidates stay report-only, so no
/// proposal can bind a session or rewrite a record.
pub fn proposal_argv(proposal: &Value) -> std::result::Result<Vec<String>, String> {
    let action = proposal["action"].as_str().unwrap_or_default();
    let field = |name: &str| -> std::result::Result<String, String> {
        proposal[name]
            .as_str()
            .filter(|value| !value.is_empty() && !value.starts_with('-'))
            .map(str::to_owned)
            .ok_or_else(|| format!("proposal {action} missing or invalid {name}"))
    };
    let argv = match action {
        "facts" => vec!["facts".to_owned()],
        "revive" => vec!["revive".to_owned(), field("agent")?],
        "start-unit" => vec!["start-unit".to_owned(), field("unit")?],
        "reset-unit" => vec!["reset-unit".to_owned(), field("unit")?],
        "drain" => vec!["drain".to_owned(), field("agent")?],
        "declare-done" => vec!["declare-done".to_owned()],
        "escalate" => {
            let text = proposal["text"]
                .as_str()
                .filter(|text| !text.is_empty() && !text.starts_with('-'))
                .unwrap_or("recovery needs a human decision");
            vec!["escalate".to_owned(), text.to_owned()]
        }
        "kill-pid" => vec![
            "kill-pid".to_owned(),
            field("pid")?,
            "--expect-cmdline".to_owned(),
            field("expect_cmdline")?,
            "--expect-start".to_owned(),
            field("expect_start")?,
            "--boot-id".to_owned(),
            field("boot_id")?,
        ],
        other => return Err(format!("proposal action {other:?} not allowlisted")),
    };
    Ok(argv)
}

/// Run one bounded subprocess, killing it past `timeout`. Stdout and
/// stderr are returned on success or failure alike; the exit code
/// rides along.
pub(crate) fn run_bounded(
    program: &Path,
    args: &[String],
    timeout: Duration,
) -> Result<(i32, String, String)> {
    use std::io::Read;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| fail(format!("cannot run {}: {error}", program.display())))?;
    // Drain both pipes while the child runs, so a large report can
    // never block it on a full pipe.
    let mut out_pipe = child.stdout.take().expect("piped stdout");
    let out_thread = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = out_pipe.read_to_string(&mut text);
        text
    });
    let mut err_pipe = child.stderr.take().expect("piped stderr");
    let err_thread = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = err_pipe.read_to_string(&mut text);
        text
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) => {
                // SIGTERM first (the wrapper cleans up its own
                // process group on TERM), grace, then SIGKILL.
                let _ = Command::new("kill").arg(child.id().to_string()).status();
                let grace = Instant::now();
                let mut waited: Option<std::process::ExitStatus> = None;
                while waited.is_none() {
                    match child.try_wait() {
                        Ok(Some(status)) => waited = Some(status),
                        Ok(None) if grace.elapsed() < Duration::from_secs(2) => {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        Ok(None) => {
                            let _ = child.kill();
                            waited = child.wait().ok();
                        }
                        Err(error) => {
                            return Err(fail(format!("cannot wait on a subprocess: {error}")))
                        }
                    }
                }
                break waited.expect("timeout arm produced a status");
            }
            Err(error) => return Err(fail(format!("cannot wait on a subprocess: {error}"))),
        }
    };
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    Ok((status.code().unwrap_or(1), stdout, stderr))
}

/// Which profile answered, from the wrapper's stderr attempt lines
/// (`run-agent-prompt: profile=NAME harness=muse status=answered ...`).
/// Without profiles, the harness name is the judge identity. The
/// token is subprocess output, so an empty one, or one past
/// `MAX_JUDGE_BYTES`, is no identity and the next word answers
/// (#3043): what state and stamp record stays inside their caps.
pub fn judge_of(stderr: &str) -> Option<String> {
    stderr.lines().find_map(|line| {
        if !line.contains("status=answered") {
            return None;
        }
        let word = |prefix: &str| {
            line.split_whitespace()
                .find_map(|word| word.strip_prefix(prefix))
                .filter(|word| !word.is_empty() && word.len() <= MAX_JUDGE_BYTES)
                .map(str::to_owned)
        };
        word("profile=").or_else(|| word("harness="))
    })
}

/// Hold the incident flock only for one load or save of the small
/// state/stamp files: constant-time under the lock, never across a
/// manifest build, restore, one-shot call, or `team act` wait.
fn lock_state(dir: &Path) -> Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("shepherd.lock"))
        .map_err(|error| fail(format!("cannot open the shepherd lock: {error}")))?;
    file.lock_exclusive()
        .map_err(|error| fail(format!("cannot take the shepherd lock: {error}")))?;
    Ok(file)
}

/// This incident's shepherd state, or `None` when absent (#3043).
/// A present state must carry the state schema, this boot and this
/// incident exactly, and the typed fields the loop decides from: a
/// manifest hash that is empty or a SHA-256, restore ticks a process
/// could have, a finite, non-negative restore start, and delivered
/// page kinds named once each. The fields a later build added keep
/// their serde defaults, so a state from before them resumes. There
/// is deliberately no bound on the round or the counts and no rule
/// between fields: a high round is an operator's bound, the counts
/// saturate in the loop, a restore recorded done beside its pid is
/// left to the loop's own polls, and the judge is the wrapper's word
/// as recorded, bounded only by the whole file. Whether a proved
/// state still has room for what a run records is the run's own
/// preflight, so status can show a state no run may act on. Bad
/// present state is the reader's error by path and is never
/// overwritten with defaults.
pub(crate) fn load_state(
    dir: &Path,
    boot_id: &str,
    incident: &str,
) -> Result<Option<ShepherdState>> {
    let path = dir.join("state.json");
    let Some(value) = read_incident_object(&path, MAX_STATE_BYTES, "shepherd state")? else {
        return Ok(None);
    };
    // The serde error is not echoed either: it can quote the very
    // value that failed its field's type (#3043).
    let state: ShepherdState = serde_json::from_value(value).map_err(|_| {
        fail(format!(
            "{} is not a shepherd state document",
            path.display()
        ))
    })?;
    let bad = |detail: String| fail(format!("{} {detail}", path.display()));
    if state.schema != SHEPHERD_STATE_SCHEMA {
        return Err(bad(format!(
            "does not carry the {SHEPHERD_STATE_SCHEMA} schema"
        )));
    }
    if state.boot_id != boot_id || state.incident != incident {
        return Err(bad("does not belong to this boot and incident".to_owned()));
    }
    if !state.last_manifest_hash.is_empty()
        && !(state.last_manifest_hash.len() == 64
            && state
                .last_manifest_hash
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
    {
        return Err(bad("records no manifest hash a round could have".to_owned()));
    }
    if !state.restore_pid_start.is_empty() && !valid_ticks(&state.restore_pid_start) {
        return Err(bad(
            "records restore start ticks no process could have".to_owned()
        ));
    }
    if !state.restore_started_at.is_finite() || state.restore_started_at < 0.0 {
        return Err(bad(
            "records no finite, non-negative restore start".to_owned()
        ));
    }
    let mut kinds = std::collections::BTreeSet::new();
    for kind in &state.page_delivered {
        if kind.is_empty() || !kinds.insert(kind.as_str()) {
            return Err(bad(
                "records a delivered page kind empty or twice".to_owned()
            ));
        }
    }
    Ok(Some(state))
}

fn save_state(dir: &Path, state: &ShepherdState) -> Result<()> {
    let _lock = lock_state(dir)?;
    let value = serde_json::to_value(state).map_err(|error| fail(error.to_string()))?;
    write_incident_object(
        &dir.join("state.json"),
        &value,
        MAX_STATE_BYTES,
        "shepherd state",
    )
}

/// Bytes `state` can need at any save in one run (#3043): every
/// field the loop can change at its longest, over the state as
/// proved. The round, counts and restore pid are `u32::MAX`, the
/// hash a SHA-256, the ticks the kernel's twenty digits or the
/// ticks already recorded, every flag `false`, every page kind the
/// run can deliver beside the kinds already recorded, and the
/// judge the word already recorded or a whole wrapper token in
/// its longest JSON escaping, whichever encodes longer. The
/// restore time is `0.0` with its reserve beside it.
fn state_recordable_len(state: &ShepherdState) -> Result<usize> {
    let mut worst = state.clone();
    worst.round = u32::MAX;
    worst.last_manifest_hash = "a".repeat(64);
    worst.no_progress = u32::MAX;
    worst.restore_done = false;
    worst.restore_pid = u32::MAX;
    if worst.restore_pid_start.len() < 20 {
        worst.restore_pid_start = "9".repeat(20);
    }
    worst.restore_started_at = 0.0;
    worst.wedged_escalated = false;
    for kind in SHEPHERD_PAGE_KINDS {
        if !worst.page_delivered.iter().any(|known| known == kind) {
            worst.page_delivered.push(kind.to_owned());
        }
    }
    worst.page_attempts = u32::MAX;
    worst.restore_settle = false;
    let longest_judge = "\u{1}".repeat(MAX_JUDGE_BYTES);
    let encoded = |word: &str| serde_json::to_vec(word).map_or(0, |bytes| bytes.len());
    if encoded(&worst.judge) < encoded(&longest_judge) {
        worst.judge = longest_judge;
    }
    let value = serde_json::to_value(&worst).map_err(|error| fail(error.to_string()))?;
    Ok(incident_encoded_len(&value)? + TIMESTAMP_JSON_RESERVE)
}

/// Refuse a state a run could not keep recording (#3043), by path
/// and before the first save, page, act or restore spawn. A proved
/// state can sit close enough to the cap, on its recorded judge or
/// page kinds, that recording a spawned restore crosses it: the
/// child would keep running unrecorded, the failure page would
/// rule it out from the standing state, and a rerun could spawn a
/// second. Proving the whole run's headroom first leaves no save
/// in the loop to refuse for size.
fn ensure_state_recordable(dir: &Path, state: &ShepherdState) -> Result<()> {
    let needed = state_recordable_len(state)?;
    if u64::try_from(needed).unwrap_or(u64::MAX) > MAX_STATE_BYTES {
        return Err(fail(format!(
            "{} would need {needed} bytes, over the {MAX_STATE_BYTES}-byte shepherd state \
             limit, to record this incident's restore, judgement and pages",
            dir.join("state.json").display()
        )));
    }
    Ok(())
}

/// This incident's terminal stamp, or `None` when absent (#3043).
/// A present stamp must carry the stamp schema, this boot and this
/// incident exactly, a verdict the loop stamps, and the fields the
/// resume and status decisions use: the judge and rounds they
/// report, the judged teams and epoch as objects, and a registry
/// string, never judged for its spelling. `reason` and `escalation`
/// stay optional, because a stamp from before them is still
/// terminal; when present each must be a string, and neither is
/// held to today's words. Any other JSON, a schema-less `YES`
/// included, is the reader's error by path, never a verdict and
/// never absent.
pub(crate) fn load_stamp(dir: &Path, boot_id: &str, incident: &str) -> Result<Option<Value>> {
    let path = dir.join("stamp.json");
    let Some(stamp) = read_incident_object(&path, MAX_STAMP_BYTES, "shepherd stamp")? else {
        return Ok(None);
    };
    let bad = |detail: &str| fail(format!("{} {detail}", path.display()));
    if stamp["schema"] != SHEPHERD_STAMP_SCHEMA {
        return Err(bad(&format!(
            "does not carry the {SHEPHERD_STAMP_SCHEMA} schema"
        )));
    }
    if stamp["boot_id"].as_str() != Some(boot_id) || stamp["incident"].as_str() != Some(incident) {
        return Err(bad("does not belong to this boot and incident"));
    }
    if !matches!(stamp["verdict"].as_str(), Some("YES" | "GAVE-UP")) {
        return Err(bad("records no verdict the shepherd stamps"));
    }
    if !stamp["judge"].is_string() {
        return Err(bad("records no judge string"));
    }
    if !stamp["rounds"]
        .as_u64()
        .is_some_and(|rounds| rounds <= u64::from(u32::MAX))
    {
        return Err(bad("records rounds no incident could have run"));
    }
    if !stamp["teams"].is_object() || !stamp["epoch"].is_object() {
        return Err(bad("records its teams and epoch as no objects"));
    }
    if !stamp["registry"]
        .as_str()
        .is_some_and(|registry| !registry.is_empty())
    {
        return Err(bad("records no registry"));
    }
    for field in ["reason", "escalation"] {
        if let Some(value) = stamp.get(field) {
            if !value.is_string() {
                return Err(bad(&format!("records no {field} string")));
            }
        }
    }
    Ok(Some(stamp))
}

fn save_stamp(dir: &Path, stamp: &Value) -> Result<()> {
    let _lock = lock_state(dir)?;
    write_incident_object(
        &dir.join("stamp.json"),
        stamp,
        MAX_STAMP_BYTES,
        "shepherd stamp",
    )
}

fn append_log(dir: &Path, line: &str) {
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("shepherd.log"))
    {
        let _ = writeln!(file, "{line}");
    }
}

/// Whether bounded give-up may enqueue an escalation: never when
/// the team is verified, its lead is live (B4), or the claim was
/// lost. Unknown facts DO page (NS4 remainder) — through the
/// enqueue-only path, so paging never kicks a driver.
pub fn should_escalate(yes: bool, lead_live: bool, _facts_unknown: bool, claim_lost: bool) -> bool {
    !yes && !lead_live && !claim_lost
}

/// Whether the team's verified lead is live this round: the
/// desired-live row for the coordinator explicitly passes. A live lead
/// owns recovery (skill step 0), so the shepherd only judges it.
fn lead_live(verify: &Value, coordinator: &str) -> bool {
    verify["checks"].as_array().is_some_and(|checks| {
        checks.iter().any(|row| {
            row["name"] == "desired-live"
                && row["subject"] == coordinator
                && row["status"] == "pass"
        })
    })
}

/// The brief for one one-shot call: instructions, the owning team's
/// manifest (allowlist facts only, never raw records), and one-line
/// read-only verdicts for every judged team.
fn brief(own: &TeamRound, judged: &[TeamRound], round: u32) -> String {
    let mut lines = vec![
        "You are a stateless recovery shepherd in emergency recovery mode. You have no tools."
            .to_owned(),
        "Judge the facts below. Effects happen only through the shepherd, never by you.".to_owned(),
        format!("Round {round}. Owning team manifest:"),
        serde_json::to_string(&own.manifest).unwrap_or_default(),
        "Other teams (read-only, never act on them):".to_owned(),
    ];
    for team in judged {
        lines.push(format!(
            "- {}: YES={} lead_live={}",
            team.registry.display(),
            team.yes,
            team.lead_live
        ));
    }
    lines.push(
        "Reply with a short judgement, then a FINAL line that is one JSON object: \
         {\"action\": \"facts\"} or {\"action\": \"revive\", \"agent\": NAME} or \
         {\"action\": \"start-unit\", \"unit\": UNIT} or {\"action\": \"reset-unit\", \"unit\": UNIT} or \
         {\"action\": \"drain\", \"agent\": NAME} or {\"action\": \"declare-done\"} or \
         {\"action\": \"escalate\", \"text\": WHY}. Propose at most one action, for the owning team only."
            .to_owned(),
    );
    lines.join("\n")
}

/// Inputs the CLI resolved once per run.
pub struct ShepherdInputs {
    /// This run's own executable, for `restore` and `team act`.
    pub agentctl: PathBuf,
    /// The Herdr binary every subprocess and client uses.
    pub herdr_bin: PathBuf,
}

/// Whether a recorded restore (pid plus start ticks) is still the
/// live process. A zombie of our own child is reaped by `try_wait`
/// before this is consulted for adopted records; for an adopted pid
/// the state field reads Z from /proc.
pub fn recorded_restore_alive(pid: u32, start: &str) -> bool {
    if pid == 0 {
        return false;
    }
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    if stat
        .rsplit_once(')')
        .map(|(_, rest)| rest.split_whitespace().next() == Some("Z"))
        .unwrap_or(false)
    {
        return false;
    }
    pid_start_ticks(u64::from(pid)).is_some_and(|current| current == start)
}

/// Spawn the restore child in its own process group (its own
/// session scope), so a supervisor stop cannot take it down, with
/// output appended to the incident's restore log.
pub fn spawn_restore(agentctl: &Path, args: &[String], dir: &Path) -> Result<std::process::Child> {
    use std::os::unix::process::CommandExt;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("restore.log"))
        .map_err(|error| fail(format!("cannot open the restore log: {error}")))?;
    let err = log
        .try_clone()
        .map_err(|error| fail(format!("cannot clone the restore log: {error}")))?;
    Command::new(agentctl)
        .args(args)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(err))
        .spawn()
        .map_err(|error| fail(format!("cannot launch restore: {error}")))
}

#[allow(clippy::too_many_arguments)]
/// Enqueue one shepherd act (never kick, never run a driver): the
/// shepherd's only effect path. Returns the child exit code.
pub fn enqueue_shepherd_act(
    inputs: &ShepherdInputs,
    own: &Path,
    options: &ShepherdOptions,
    incident: &str,
    request_id: &str,
    action_argv: &[String],
    dir: &Path,
    round: u32,
) -> i32 {
    let mut args = vec![
        "--registry".to_owned(),
        own.display().to_string(),
        "--herdr-bin".to_owned(),
        inputs.herdr_bin.display().to_string(),
        "team".to_owned(),
        "act".to_owned(),
        "--enqueue-only".to_owned(),
        "--wait-seconds".to_owned(),
        "0".to_owned(),
    ];
    if let Some(state) = &options.state_dir {
        args.extend(["--state-dir".to_owned(), state.display().to_string()]);
    }
    args.extend([
        "--incident".to_owned(),
        incident.to_owned(),
        "--request-id".to_owned(),
        request_id.to_owned(),
    ]);
    args.extend(action_argv.iter().cloned());
    match run_bounded(
        &inputs.agentctl,
        &args,
        Duration::from_secs(options.max_minutes.max(1) * 60),
    ) {
        Ok((code, _, _)) => code,
        Err(error) => {
            append_log(
                dir,
                &format!("round {round}: team act could not run: {error}"),
            );
            1
        }
    }
}

/// The routes one page delivers through: the named file, else
/// the default one, else no routes. No existence guard stands in
/// front of the loader (#3437 review), because `exists()` answers
/// false for a dangling symlink and the loader already treats
/// true absence as an empty configuration — the guard only ever
/// disarmed paging in silence.
fn escalation_config_for_page(
    explicit: Option<&Path>,
    default: Option<PathBuf>,
) -> Result<crate::team_escalate::EscalationConfig> {
    match explicit {
        Some(path) => crate::team_escalate::load_escalation_config(path),
        None => match default {
            Some(path) => crate::team_escalate::load_escalation_config(&path),
            None => Ok(crate::team_escalate::EscalationConfig::default()),
        },
    }
}

/// Page the humans through the escalation routes, delivered by the
/// shepherd itself (never through the team driver or lead). At most
/// one delivered page per verdict kind per incident; retries only
/// follow failures. Returns the stamp status string.
#[allow(clippy::too_many_arguments)]
pub fn page(
    host: &dyn Host,
    options: &ShepherdOptions,
    state: &mut ShepherdState,
    kind: &str,
    text: &str,
    registry: &Path,
    incident: &str,
    dir: &Path,
) -> String {
    if state.page_delivered.iter().any(|known| known == kind) {
        return "already-delivered".to_owned();
    }
    // Tests must never reach a real route: under a test harness the
    // default config path is refused loudly, not loaded.
    if options.escalation_config.is_none() && std::env::var_os("AGENTCTL_TEST_HARNESS").is_some() {
        append_log(
            dir,
            "page refused: default escalation config under a test harness",
        );
        return "unconfigured-refused-default".to_owned();
    }
    let config = escalation_config_for_page(
        options.escalation_config.as_deref(),
        crate::team_escalate::default_escalation_config_path(),
    );
    let config = match config {
        Ok(config) => config,
        Err(error) => return format!("failed:config {error}"),
    };
    if config.routes.is_empty() {
        append_log(dir, "page unconfigured: no escalation routes");
        return "unconfigured".to_owned();
    }
    // A proved count can already stand at `u32::MAX` (#3043): it
    // saturates, never panics past the failure page or wraps to a
    // fresh incident's attempts.
    state.page_attempts = state.page_attempts.saturating_add(1);
    let incident_record = crate::team_escalate::Incident {
        host: std::fs::read_to_string("/etc/hostname")
            .map(|text| text.trim().to_owned())
            .ok()
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| "unknown".to_owned()),
        team: registry.display().to_string(),
        incident: incident.to_owned(),
        text: text.to_owned(),
    };
    // Bounded retries with backoff, following failures only; a
    // final failure writes the alarm beside the claim (the driver's
    // own escalation bookkeeping shape).
    let mut attempt = 0;
    loop {
        attempt += 1;
        match crate::team_escalate::deliver(host, &config, &incident_record) {
            crate::team_escalate::Delivery::Delivered { route_index } => {
                state.page_delivered.push(kind.to_owned());
                return format!("delivered:{route_index}");
            }
            crate::team_escalate::Delivery::Unconfigured => return "unconfigured".to_owned(),
            crate::team_escalate::Delivery::Failed { detail } => {
                if attempt >= 3 {
                    let _ = crate::team_escalate::write_alarm(
                        dir,
                        &incident_record,
                        &detail,
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d: Duration| d.as_secs_f64())
                            .unwrap_or(0.0),
                    );
                    return format!("failed:{}", detail.chars().take(120).collect::<String>());
                }
                std::thread::sleep(Duration::from_secs(if attempt == 1 { 5 } else { 20 }));
            }
        }
    }
}

/// No-progress bookkeeping on the owning team's manifest. Never
/// count while the own restore is still running, in the first round
/// after it finishes, or while a live lead is mid-handoff (pending
/// ack is progress, NB1): a normal slow boot must not read as no
/// progress. A proved count at `u32::MAX` saturates (#3043), never
/// panicking past the failure page or wrapping its evidence away.
fn record_no_progress(
    state: &mut ShepherdState,
    restore_live: bool,
    lead_live: bool,
    hash: String,
) {
    if restore_live || lead_live {
        state.no_progress = 0;
        state.last_manifest_hash = hash;
        state.restore_settle = true;
    } else if state.restore_settle {
        state.restore_settle = false;
        state.no_progress = 0;
        state.last_manifest_hash = hash;
    } else if hash == state.last_manifest_hash {
        state.no_progress = state.no_progress.saturating_add(1);
    } else {
        state.no_progress = 0;
        state.last_manifest_hash = hash;
    }
}

/// Run one shepherd incident to its stamp. `own` is the only registry
/// ever acted on; `judged` registries are read-only. Exit semantics
/// ride in the report's `exit_code`: 0 every team YES, 75 gave up with
/// the stamp written, 1 the run itself was refused.
/// Run one shepherd incident; ANY error after the claim pages
/// `supervisor-failed` (naming a still-running restore) before the
/// error returns, so no abnormal exit is silent (B1).
#[allow(clippy::too_many_arguments)]
pub fn run_shepherd<A: ManagedApi + ?Sized>(
    client: &A,
    own: &Path,
    judged: &[PathBuf],
    host: &dyn Host,
    inputs: &ShepherdInputs,
    options: &ShepherdOptions,
) -> Result<Value> {
    let result = run_shepherd_inner(client, own, judged, host, inputs, options);
    if let Err(error) = &result {
        // Best-effort page: it needs no writable state dir. The
        // state is reread through the one proved reader (#3043), so
        // a damaged state pages as unknown by path instead of
        // defaults claiming no restore is running; only a proved
        // state can name, or rule out, the recorded restore. A
        // damaged state still pages, from the default bookkeeping
        // this page alone mutates and never saves.
        let mut state = ShepherdState::default();
        let mut dir = PathBuf::from("/nonexistent");
        let mut incident = String::new();
        let mut restore_note =
            "the shepherd state could not be located, so whether a restore is running is unknown"
                .to_owned();
        if let Ok(epoch) = host.epoch() {
            incident = crate::team_driver::incident_id(own, &epoch);
            if let Ok(key) = epoch_identity(host, &epoch) {
                if let Some(found) = shepherd_dir(options.state_dir.as_deref(), own, &key) {
                    dir = found;
                    match load_state(&dir, &epoch.boot_id, &incident) {
                        Ok(Some(saved)) => {
                            restore_note = if saved.restore_pid != 0
                                && recorded_restore_alive(
                                    saved.restore_pid,
                                    &saved.restore_pid_start,
                                ) {
                                format!("restore pid {} is still running", saved.restore_pid)
                            } else {
                                "no restore is running".to_owned()
                            };
                            state = saved;
                        }
                        Ok(None) => restore_note = "no restore is recorded".to_owned(),
                        Err(problem) => {
                            restore_note = format!(
                                "the shepherd state cannot be proved ({problem}), so whether a \
                                 restore is running is unknown"
                            );
                        }
                    }
                }
            }
        }
        let _ = page(
            host,
            options,
            &mut state,
            PAGE_SUPERVISOR_FAILED,
            &format!("shepherd failed: {error}; {restore_note}"),
            own,
            &incident,
            &dir,
        );
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn run_shepherd_inner<A: ManagedApi + ?Sized>(
    client: &A,
    own: &Path,
    judged: &[PathBuf],
    host: &dyn Host,
    inputs: &ShepherdInputs,
    options: &ShepherdOptions,
) -> Result<Value> {
    crate::team_driver::require_host_namespace(host)?;
    let boot_id = host.boot_id()?;
    let epoch = RestoreEpoch {
        boot_id: boot_id.clone(),
        user_manager: host.user_manager_id(),
    };
    let epoch_key = epoch_identity(host, &epoch)?;
    let dir = shepherd_dir(options.state_dir.as_deref(), own, &epoch_key)
        .ok_or_else(|| fail("cannot determine the agentctl state directory"))?;
    agent_queue::fsio::create_private_directory(&dir, "shepherd state directory", true, true)
        .map_err(|error| fail(error.to_string()))?;
    let incident = crate::team_driver::incident_id(own, &epoch);
    if let Some(stamp) = load_stamp(&dir, &boot_id, &incident)? {
        // A proved terminal stamp for this boot and incident:
        // resume means report, never repeat effects. A damaged or
        // foreign stamp was the reader's error above (#3043).
        return Ok(json!({
            "schema": SHEPHERD_REPORT_SCHEMA,
            "boot_id": boot_id,
            "verdict": stamp["verdict"],
            "judge": stamp["judge"],
            "rounds": stamp["rounds"],
            "stamp": dir.join("stamp.json"),
            "resumed": true,
            "exit_code": if stamp["verdict"] == "YES" { 0 } else { 75 },
        }));
    }
    // Own the incident before touching state (B2 nit): a manual
    // `team shepherd` takes the claim itself; a start-recovery
    // supervisor adopts its starter's pending claim. A live foreign
    // claim means report, never act. An env-named claim is trusted
    // only when it is this team's own claim path.
    let default_claim =
        recovery_dir(options.state_dir.as_deref(), own).map(|dir| dir.join("claim.json"));
    let claim_path = match (&options.claim_file, &default_claim) {
        (Some(named), Some(expected))
            if std::fs::canonicalize(named).unwrap_or_else(|_| named.clone())
                == std::fs::canonicalize(expected).unwrap_or_else(|_| expected.clone()) =>
        {
            named.clone()
        }
        _ => match default_claim {
            Some(path) => path,
            None => return Err(fail("cannot determine the recovery claim path")),
        },
    };
    // Children (restore, team act, the wrapper) never inherit the
    // claim pointers.
    std::env::remove_var("AGENTCTL_RECOVERY_CLAIM_FILE");
    std::env::remove_var("AGENTCTL_RECOVERY_RESTORE_LAUNCHED");
    match acquire_claim(
        &claim_path,
        own,
        &incident,
        &epoch,
        &epoch_key,
        options.stale_seconds,
        false,
        ClaimRole::Supervisor,
    )? {
        ClaimOutcome::Owned(_) => {}
        ClaimOutcome::AlreadyRunning => {
            return Ok(json!({
                "schema": SHEPHERD_REPORT_SCHEMA,
                "boot_id": boot_id,
                "verdict": "already-running",
                "incident": incident,
                "claim": claim_path,
                "exit_code": 75,
            }));
        }
    }
    // Only absent state starts fresh (#3043): present state was
    // proved this boot's and incident's above, and a damaged one
    // errors by path, left byte for byte instead of defaults
    // resetting the rounds, the restore record and the pages.
    let mut state = match load_state(&dir, &boot_id, &incident)? {
        Some(saved) => saved,
        None => ShepherdState {
            schema: SHEPHERD_STATE_SCHEMA.to_owned(),
            boot_id: boot_id.clone(),
            incident: incident.clone(),
            judge: "none".to_owned(),
            ..ShepherdState::default()
        },
    };
    // The whole run's recording headroom, before the first save and
    // long before a restore child could spawn unrecorded (#3043).
    ensure_state_recordable(&dir, &state)?;
    save_state(&dir, &state)?;
    // Heartbeat independently of rounds: rounds can legitimately
    // outrun the stale interval, so a thread refreshes the claim and
    // flags loss of ownership for the loop to stop on.
    let claim_lost = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let heartbeat_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let heartbeat_thread = {
        let claim_path = claim_path.clone();
        let incident = incident.clone();
        let lost = claim_lost.clone();
        let stop = heartbeat_stop.clone();
        let interval = Duration::from_secs_f64((options.stale_seconds / 4.0).clamp(5.0, 60.0));
        std::thread::spawn(move || {
            let mut failures = 0;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(interval);
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                match heartbeat_claim_result(&claim_path, &incident) {
                    Heartbeat::Owned => failures = 0,
                    // Another owner took the claim: stop at once,
                    // not after retries.
                    Heartbeat::Lost => {
                        lost.store(true, std::sync::atomic::Ordering::Relaxed);
                        break;
                    }
                    Heartbeat::Transient => {
                        failures += 1;
                        if failures >= 3 {
                            lost.store(true, std::sync::atomic::Ordering::Relaxed);
                            break;
                        }
                    }
                }
            }
        })
    };
    let started = Instant::now();
    let mut verdict = "NO";
    let mut summaries: BTreeMap<String, Value> = BTreeMap::new();
    let mut round = state.round;
    let mut restore_child: Option<std::process::Child> = None;
    while round < options.max_rounds {
        round += 1;
        let mut rounds_teams: Vec<TeamRound> = Vec::new();
        for registry in std::iter::once(own).chain(judged.iter().map(PathBuf::as_path)) {
            // A team's facts error is a fact, never a supervisor
            // abort (S3): a broken peer must not disable own-team
            // recovery, and an own-team error counts toward give-up.
            let gathered = RestoreConfig::load(registry).and_then(|config| {
                let coordinator = config.coordinator.clone().unwrap_or_default();
                manifest_team_with_verify(
                    client,
                    registry,
                    host,
                    &config,
                    &VerifyOptions {
                        state_dir: options.state_dir.clone(),
                        ack_timeout_seconds: 1800,
                        dismiss_allowlisted: false,
                        tab_socket: crate::tab_order::socket_for(&inputs.herdr_bin),
                    },
                )
                .map(|(manifest, verify)| (manifest, verify, coordinator))
            });
            match gathered {
                Ok((manifest, verify, coordinator)) => {
                    rounds_teams.push(TeamRound {
                        registry: registry.to_path_buf(),
                        yes: explicit_yes(&verify, &coordinator),
                        lead_live: lead_live(&verify, &coordinator),
                        facts_unknown: false,
                        manifest,
                    });
                }
                Err(error) => {
                    append_log(
                        &dir,
                        &format!(
                            "round {round}: facts error for {}: {error}",
                            registry.display()
                        ),
                    );
                    rounds_teams.push(TeamRound {
                        registry: registry.to_path_buf(),
                        yes: false,
                        lead_live: false,
                        // Unknown is not "lead down" (NS4): no
                        // restore arm, no act, no escalation act.
                        facts_unknown: true,
                        manifest: json!({"schema": crate::team_manifest::MANIFEST_SCHEMA, "error": error.to_string()}),
                    });
                }
            }
        }
        let (own_round, judged_rounds) = rounds_teams.split_first().unwrap();
        for team in &rounds_teams {
            summaries.insert(
                team.registry.display().to_string(),
                json!({"yes": team.yes, "lead_live": team.lead_live, "facts_unknown": team.facts_unknown,
                       "record_gaps": team.manifest["record_gaps"].as_array().map_or(0, Vec::len)}),
            );
        }
        append_log(
            &dir,
            &format!(
                "round {round}: own YES={} lead_live={}",
                own_round.yes, own_round.lead_live
            ),
        );
        // The YES exit is computed here but only taken once the
        // restore child has exited (below, after the poll): a
        // wedged restore after YES still needs its page.
        // Step 0 + the deterministic arm, own team only, and only
        // while its lead is down. The supervisor owns the restore:
        // it spawns the child in its own session (so a supervisor
        // stop cannot take the restore down), records it, and a
        // restarted supervisor re-adopts the running child by that
        // record instead of starting a second one. While the child
        // runs, the loop only watches: no acts, no no-progress
        // counting, and no exit (NB1).
        let own_actionable = !own_round.lead_live && !own_round.facts_unknown;
        // Poll the owned or adopted restore child.
        let mut restore_alive = false;
        if let Some(child) = &mut restore_child {
            match child.try_wait() {
                Ok(Some(status)) => {
                    append_log(&dir, &format!("round {round}: restore exit={status}"));
                    state.restore_done = true;
                    state.restore_settle = true;
                    state.restore_pid = 0;
                    restore_child = None;
                }
                Ok(None) => restore_alive = true,
                Err(_) => restore_child = None,
            }
        } else if state.restore_pid != 0 && !state.restore_done {
            if recorded_restore_alive(state.restore_pid, &state.restore_pid_start) {
                restore_alive = true;
            } else {
                state.restore_done = true;
                state.restore_settle = true;
                state.restore_pid = 0;
            }
        }
        if own_actionable
            && !state.restore_done
            && restore_child.is_none()
            && state.restore_pid == 0
            && heartbeat_claim_result(&claim_path, &incident) == Heartbeat::Owned
        {
            let base = vec![
                "--registry".to_owned(),
                own.display().to_string(),
                "--herdr-bin".to_owned(),
                inputs.herdr_bin.display().to_string(),
            ];
            let mut dry_args = base.clone();
            dry_args.extend(["restore".to_owned(), "--dry-run".to_owned()]);
            let _ = run_bounded(
                &inputs.agentctl,
                &dry_args,
                Duration::from_secs(options.call_timeout_seconds.max(60)),
            );
            let mut real_args = base;
            real_args.push("restore".to_owned());
            match spawn_restore(&inputs.agentctl, &real_args, &dir) {
                Ok(child) => {
                    state.restore_pid = child.id();
                    state.restore_pid_start =
                        pid_start_ticks(u64::from(child.id())).unwrap_or_default();
                    state.restore_started_at = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d: Duration| d.as_secs_f64())
                        .unwrap_or(0.0);
                    save_state(&dir, &state)?;
                    restore_child = Some(child);
                    restore_alive = true;
                }
                Err(error) => {
                    append_log(
                        &dir,
                        &format!("round {round}: restore could not run: {error}"),
                    );
                    state.restore_done = true;
                }
            }
        }
        // A restore wedged past the bound pages the humans once,
        // through an enqueued escalation only, and keeps watching.
        if restore_alive
            && !state.wedged_escalated
            && state.restore_started_at > 0.0
            && std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d: Duration| d.as_secs_f64())
                .unwrap_or(0.0)
                - state.restore_started_at
                > (options.restore_bound_minutes.max(1) * 60) as f64
        {
            let wedged_status = page(
                host,
                options,
                &mut state,
                PAGE_WEDGED,
                "restore is still running past its bound",
                own,
                &incident,
                &dir,
            );
            append_log(&dir, &format!("round {round}: wedged page {wedged_status}"));
            state.wedged_escalated = true;
            save_state(&dir, &state)?;
        }
        if rounds_teams.iter().all(|team| team.yes) && !restore_alive {
            verdict = "YES";
            state.round = round;
            save_state(&dir, &state)?;
            break;
        }
        // One judgement call per round; at most one own-team act.
        // Fail closed (S1): no profile file, or no current all-pass
        // smoke record for it, means no model is consulted at all;
        // deterministic recovery never waits on judgement.
        let judgement = if own_round.facts_unknown {
            append_log(
                &dir,
                &format!("round {round}: own facts unknown; not judging"),
            );
            None
        } else {
            match &options.profile_file {
                Some(file)
                    if judgement_allowed(
                        options.state_dir.as_deref(),
                        own,
                        file,
                        &options.run_agent_prompt,
                    ) =>
                {
                    Some(file.clone())
                }
                _ => {
                    append_log(
                        &dir,
                        &format!("round {round}: judgement unavailable (smoke)"),
                    );
                    None
                }
            }
        };
        let prompt = brief(own_round, judged_rounds, round);
        let prompt_path = dir.join(format!("prompt-{round}.txt"));
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&prompt_path)
                .map_err(|error| fail(format!("cannot write the round brief: {error}")))?;
            use std::io::Write;
            file.write_all(prompt.as_bytes())
                .map_err(|error| fail(format!("cannot write the round brief: {error}")))?;
        }
        let mut wrapper_args = vec![
            "--prompt-file".to_owned(),
            prompt_path.display().to_string(),
            "--timeout".to_owned(),
            options.call_timeout_seconds.to_string(),
        ];
        if let Some(file) = &judgement {
            wrapper_args.extend(["--profile-file".to_owned(), file.display().to_string()]);
        }
        wrapper_args.extend([
            "--total-timeout".to_owned(),
            (options.call_timeout_seconds * 3).to_string(),
        ]);
        let answer = if judgement.is_none() {
            Err(fail("judgement unavailable"))
        } else {
            run_bounded(
                &options.run_agent_prompt,
                &wrapper_args,
                Duration::from_secs(options.call_timeout_seconds * 3 + 60),
            )
        };
        let mut proposal: Option<Value> = None;
        if let Ok((0, text, log)) = &answer {
            if !text.trim().is_empty() {
                if let Some(judge) = judge_of(log) {
                    state.judge = judge;
                }
                proposal = parse_proposal(text);
            }
        }
        if claim_lost.load(std::sync::atomic::Ordering::Relaxed) {
            append_log(
                &dir,
                &format!("round {round}: claim lost before acting; stopping"),
            );
            break;
        }
        if own_actionable && !restore_alive {
            if let Some(proposal) = &proposal {
                match proposal_argv(proposal) {
                    Ok(action_argv) => {
                        // Enqueue only: the shepherd never kicks or
                        // runs a driver (structural B2/NS3 fix).
                        let code = enqueue_shepherd_act(
                            inputs,
                            own,
                            options,
                            &incident,
                            &format!("shepherd-{incident}-r{round}"),
                            &action_argv,
                            &dir,
                            round,
                        );
                        append_log(
                            &dir,
                            &format!("round {round}: team act {} exit={code}", proposal["action"]),
                        );
                    }
                    Err(reason) => {
                        append_log(&dir, &format!("round {round}: proposal refused: {reason}"));
                    }
                }
            }
        }
        record_no_progress(
            &mut state,
            restore_alive,
            own_round.lead_live,
            progress_hash(&own_round.manifest),
        );
        state.round = round;
        save_state(&dir, &state)?;
        if claim_lost.load(std::sync::atomic::Ordering::Relaxed) {
            append_log(&dir, &format!("round {round}: claim lost; stopping"));
            break;
        }
        let elapsed = started.elapsed() >= Duration::from_secs(options.max_minutes * 60);
        // Every exit is gated on the restore child (NB1): while it
        // runs, bounds do not fire and no stamp is written.
        if !restore_alive && (elapsed || state.no_progress >= options.no_progress_rounds) {
            break;
        }
        if restore_alive && round >= options.max_rounds {
            // Keep watching past the round bound until the child
            // exits; rounds stop counting against the bound.
            round = options.max_rounds - 1;
            state.round = round;
        }
        if round < options.max_rounds && options.round_delay_seconds > 0 {
            std::thread::sleep(Duration::from_secs(options.round_delay_seconds));
        }
    }
    let claim_lost_now = claim_lost.load(std::sync::atomic::Ordering::Relaxed);
    heartbeat_stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = heartbeat_thread.join();
    if claim_lost_now {
        // Page first (paging needs no state dir), naming a restore
        // still running; then exit without stamping: the new owner
        // owns this incident.
        let restore_note = if state.restore_pid != 0
            && recorded_restore_alive(state.restore_pid, &state.restore_pid_start)
        {
            format!("restore pid {} is still running", state.restore_pid)
        } else {
            "no restore is running".to_owned()
        };
        let _ = page(
            host,
            options,
            &mut state,
            PAGE_CLAIM_LOSS,
            &format!("shepherd lost its claim; {restore_note}"),
            own,
            &incident,
            &dir,
        );
        append_log(&dir, "claim lost; exiting without a stamp");
        return Ok(json!({
            "schema": SHEPHERD_REPORT_SCHEMA,
            "boot_id": boot_id,
            "verdict": "claim-lost",
            "judge": state.judge,
            "rounds": state.round,
            "resumed": false,
            "exit_code": 75,
        }));
    }
    let mut escalation = "none".to_owned();
    let giveup_row = summaries.get(&own.display().to_string());
    let giveup_lead_live = giveup_row.is_some_and(|row| row["lead_live"] == json!(true));
    if verdict != "YES" && !giveup_lead_live {
        escalation = page(
            host,
            options,
            &mut state,
            PAGE_GIVE_UP,
            "shepherd gave up without a deterministic YES",
            own,
            &incident,
            &dir,
        );
        let _ = save_state(&dir, &state);
    } else if verdict != "YES" {
        escalation = "lead-owns".to_owned();
    }
    if verdict != "YES" {
        // Bounded give-up: escalate through the landed path only
        // while the own lead is down (B4). A live lead owns recovery
        // under step 0: the stamp records the outcome and no `team
        // act` — which could kick the driver — is ever sent to it.
        let own_row = summaries.get(&own.display().to_string());
        let own_yes = own_row.is_some_and(|row| row["yes"] == json!(true));
        let own_lead_live = own_row.is_some_and(|row| row["lead_live"] == json!(true));
        let own_unknown = own_row.is_some_and(|row| row["facts_unknown"] == json!(true));
        let _ = should_escalate(own_yes, own_lead_live, own_unknown, claim_lost_now);
        verdict = "GAVE-UP";
    }
    let stamp = json!({
        "schema": SHEPHERD_STAMP_SCHEMA,
        "reason": if verdict == "YES" { "verified" } else { "bounded-give-up" },
        "escalation": escalation,
        "boot_id": boot_id,
        "epoch": epoch.as_json(),
        "incident": incident,
        "registry": own,
        "verdict": verdict,
        "judge": state.judge,
        "rounds": state.round,
        "teams": summaries,
    });
    save_stamp(&dir, &stamp)?;
    append_log(&dir, &format!("stamp: {verdict} judge={}", state.judge));
    Ok(json!({
        "schema": SHEPHERD_REPORT_SCHEMA,
        "boot_id": stamp["boot_id"],
        "verdict": verdict,
        "judge": state.judge,
        "rounds": state.round,
        "stamp": dir.join("stamp.json"),
        "resumed": false,
        "exit_code": if verdict == "YES" { 0 } else { 75 },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proposal_parsing_takes_the_last_json_line() {
        let answer = "judging\n{\"action\": \"facts\"}\n{\"action\": \"revive\", \"agent\": \"lane\"}\ntrail";
        let proposal = parse_proposal(answer).expect("proposal");
        assert_eq!(proposal["action"], "revive");
        assert_eq!(proposal_argv(&proposal).unwrap(), ["revive", "lane"]);
        assert!(parse_proposal("no json here").is_none());
        assert!(proposal_argv(&json!({"action": "bind-session"})).is_err());
        assert!(proposal_argv(&json!({"action": "revive"})).is_err());
    }

    #[test]
    fn judge_comes_from_the_answered_attempt_line() {
        let log = "run-agent-prompt: harness=muse status=timeout exit=- duration_s=1.0 model=unknown effort=low\n\
                   run-agent-prompt: harness=claude status=answered exit=0 duration_s=0.5 model=unknown effort=low\n";
        assert_eq!(judge_of(log).as_deref(), Some("claude"));
        assert_eq!(judge_of("run-agent-prompt: every harness failed"), None);
    }

    #[test]
    fn manifest_hash_is_stable_and_sensitive() {
        let one = json!({"a": 1});
        let two = json!({"a": 2});
        assert_eq!(manifest_hash(&one), manifest_hash(&one));
        assert_ne!(manifest_hash(&one), manifest_hash(&two));
    }

    /// Epoch test host: the manager identity string and
    /// the systemctl answer vary; the `/proc` ticks stay fixed.
    /// `run` records every call so a systemctl-dependent derivation
    /// is visible, and answers a monotonic-micros read.
    struct EpochHost {
        user_manager: Option<String>,
        ticks: Option<String>,
        runs: std::cell::RefCell<Vec<Vec<String>>>,
    }

    impl Host for EpochHost {
        fn boot_id(&self) -> Result<String> {
            Ok("boot-epoch".to_owned())
        }
        fn user_manager_id(&self) -> Option<String> {
            self.user_manager.clone()
        }
        fn manager_start_ticks(&self) -> Option<String> {
            self.ticks.clone()
        }
        fn boot_time(&self) -> Option<u64> {
            None
        }
        fn now(&self) -> f64 {
            1_000.0
        }
        fn sleep(&self, _duration: Duration) {}
        fn run(
            &self,
            argv: &[String],
            _cwd: Option<&Path>,
            _timeout: Duration,
        ) -> crate::restore::CommandOutcome {
            self.runs.borrow_mut().push(argv.to_vec());
            crate::restore::CommandOutcome {
                status: Some(0),
                stdout: "123456789".to_owned(),
                stderr: String::new(),
            }
        }
    }

    #[test]
    fn epoch_key_is_the_boot_plus_proc_ticks_only() {
        assert_eq!(epoch_key("boot-a", Some("3773")), "boot-a@3773");
        assert_eq!(epoch_key("boot-a", None), "boot-a@nomgr");
        assert_eq!(epoch_key("boot-a", Some("")), "boot-a@nomgr");
    }

    #[test]
    fn epoch_identity_never_splits_on_the_manager_identity_string() {
        // S3 regression: one manager epoch (same boot, same /proc
        // ticks) must key identically whether the manager identity
        // reads as invocation form, pid form, or unreadable, and
        // the derivation must never consult systemctl. On the old
        // code the invocation host keyed `@123456789` (micros from
        // a second systemctl read) while the pid host keyed
        // `@3773`, splitting one incident into two directories.
        let pid_host = EpochHost {
            user_manager: Some("pid:4242:3773".to_owned()),
            ticks: Some("3773".to_owned()),
            runs: std::cell::RefCell::new(Vec::new()),
        };
        let invocation_host = EpochHost {
            user_manager: Some("invocation:0123456789abcdef0123456789abcdef".to_owned()),
            ticks: Some("3773".to_owned()),
            runs: std::cell::RefCell::new(Vec::new()),
        };
        let nomgr_host = EpochHost {
            user_manager: None,
            ticks: Some("3773".to_owned()),
            runs: std::cell::RefCell::new(Vec::new()),
        };
        let epoch_for = |host: &EpochHost| RestoreEpoch {
            boot_id: "boot-epoch".to_owned(),
            user_manager: host.user_manager_id(),
        };
        let pid_key = epoch_identity(&pid_host, &epoch_for(&pid_host)).expect("pid key");
        let invocation_key =
            epoch_identity(&invocation_host, &epoch_for(&invocation_host)).expect("invocation key");
        let nomgr_key = epoch_identity(&nomgr_host, &epoch_for(&nomgr_host)).expect("nomgr key");
        assert_eq!(pid_key, "boot-epoch@3773");
        assert_eq!(invocation_key, pid_key, "systemctl answer split the epoch");
        assert_eq!(nomgr_key, pid_key);
        assert!(
            pid_host.runs.borrow().is_empty()
                && invocation_host.runs.borrow().is_empty()
                && nomgr_host.runs.borrow().is_empty(),
            "epoch derivation consulted a command: {:?} {:?} {:?}",
            pid_host.runs.borrow(),
            invocation_host.runs.borrow(),
            nomgr_host.runs.borrow()
        );
        // A restarted manager (new ticks) is a new epoch; no
        // manager at all keys on the boot alone.
        let restarted = EpochHost {
            user_manager: Some("pid:5555:9999".to_owned()),
            ticks: Some("9999".to_owned()),
            runs: std::cell::RefCell::new(Vec::new()),
        };
        assert_eq!(
            epoch_identity(&restarted, &epoch_for(&restarted)).expect("restarted key"),
            "boot-epoch@9999"
        );
        let absent = EpochHost {
            user_manager: None,
            ticks: None,
            runs: std::cell::RefCell::new(Vec::new()),
        };
        assert_eq!(
            epoch_identity(&absent, &epoch_for(&absent)).expect("absent key"),
            "boot-epoch@nomgr"
        );
    }
}

/// Schema of a recovery profile file.
pub const PROFILES_SCHEMA: &str = "agentctl-recovery-profiles/v1";
/// Schema of the recorded install-smoke results.
pub const SMOKE_SCHEMA: &str = "agentctl-recovery-smoke/v1";
/// Schema of a recovery incident claim.
pub const CLAIM_SCHEMA: &str = "agentctl-recovery-claim/v1";

/// One ordered harness/model profile (`[[profile]]` in the file).
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct RecoveryProfile {
    /// Unique profile name; stamps and smoke records use it.
    pub name: String,
    /// `muse`, `claude`, or `codex`.
    pub harness: String,
    /// Requested model, when pinned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Requested effort, when pinned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Per-attempt seconds budget for this profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<f64>,
    /// Absolute harness executable, when not resolved by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Explicitly out of the chain (install records the reason in prose).
    #[serde(default)]
    pub disabled: bool,
}

/// Parse the strict v1 profile-file subset: a top-level `schema`
/// string plus ordered `[[profile]]` tables whose only keys are the
/// [`RecoveryProfile`] fields with string, number, or boolean values.
/// This is the whole v1 schema, so the subset loses nothing; anything
/// outside it is refused rather than guessed at.
pub fn parse_profiles(text: &str) -> Result<Vec<RecoveryProfile>> {
    let mut schema: Option<String> = None;
    let mut profiles: Vec<RecoveryProfile> = Vec::new();
    let mut current: Option<RecoveryProfile> = None;
    let mut in_profile = false;
    let unquote = |value: &str| -> Result<String> {
        let value = value.trim();
        value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .map(str::to_owned)
            .ok_or_else(|| fail(format!("profile value must be a quoted string: {value}")))
    };
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "[[profile]]" {
            if let Some(done) = current.take() {
                profiles.push(done);
            }
            current = Some(RecoveryProfile::default());
            in_profile = true;
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(fail(format!("invalid profile line: {line}")));
        };
        let (key, value) = (key.trim(), value.trim());
        if !in_profile {
            if key != "schema" {
                return Err(fail(format!("unknown top-level profile key {key}")));
            }
            schema = Some(unquote(value)?);
            continue;
        }
        let profile = current.as_mut().expect("profile table open");
        match key {
            "name" => profile.name = unquote(value)?,
            "harness" => profile.harness = unquote(value)?,
            "model" => profile.model = Some(unquote(value)?),
            "effort" => profile.effort = Some(unquote(value)?),
            "command" => profile.command = Some(unquote(value)?),
            "timeout_seconds" => {
                let parsed: f64 = value
                    .parse()
                    .map_err(|_| fail("profile timeout_seconds must be a number"))?;
                if !parsed.is_finite() {
                    return Err(fail("profile timeout_seconds must be finite"));
                }
                profile.timeout_seconds = Some(parsed);
            }
            "disabled" => {
                profile.disabled = match value {
                    "true" => true,
                    "false" => false,
                    _ => return Err(fail("profile disabled must be true or false")),
                };
            }
            other => return Err(fail(format!("unknown profile key {other}"))),
        }
    }
    if let Some(done) = current.take() {
        profiles.push(done);
    }
    if schema.as_deref() != Some(PROFILES_SCHEMA) {
        return Err(fail(format!("profile schema must be {PROFILES_SCHEMA}")));
    }
    if profiles.is_empty() {
        return Err(fail("at least one [[profile]] is required"));
    }
    let mut names = std::collections::BTreeSet::new();
    for profile in &profiles {
        if profile.name.is_empty() || profile.harness.is_empty() {
            return Err(fail("each profile needs name and harness"));
        }
        if !names.insert(profile.name.clone()) {
            return Err(fail(format!("duplicate profile name {}", profile.name)));
        }
        if !matches!(profile.harness.as_str(), "muse" | "claude" | "codex") {
            return Err(fail(format!("unknown harness {}", profile.harness)));
        }
        if let Some(command) = &profile.command {
            if !Path::new(command).is_absolute() {
                return Err(fail(format!(
                    "profile {} command must be absolute",
                    profile.name
                )));
            }
        }
        if profile
            .timeout_seconds
            .is_some_and(|timeout| timeout <= 0.0)
        {
            return Err(fail(format!(
                "profile {} timeout_seconds must be positive",
                profile.name
            )));
        }
    }
    Ok(profiles)
}

/// Resolve a wrapper name to the absolute canonical executable the
/// smoke record binds: an absolute path canonicalizes, a bare name
/// resolves through PATH exactly once. Unresolvable means judgement
/// is unavailable, never a cwd-relative guess (NS2).
pub fn resolve_wrapper(wrapper: &Path) -> Option<PathBuf> {
    let candidate = if wrapper.is_absolute() {
        wrapper.to_path_buf()
    } else if wrapper.components().count() == 1 {
        std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join(wrapper))
                .find(|candidate| candidate.is_file())
        })?
    } else {
        std::path::absolute(wrapper).ok()?
    };
    std::fs::canonicalize(&candidate).ok()
}

/// Load and validate the profile file at `path`.
pub fn load_profiles(path: &Path) -> Result<Vec<RecoveryProfile>> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| fail(format!("cannot read {}: {error}", path.display())))?;
    parse_profiles(&text)
}

/// SHA-256 of a profile file's bytes; smoke records bind to it.
pub fn profiles_hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// The team recovery state directory: `<state root>/recovery/<key>/`.
pub fn recovery_dir(state_dir: Option<&Path>, registry: &Path) -> Option<PathBuf> {
    Some(
        state_root(state_dir)?
            .join("recovery")
            .join(crate::restore::team_key(registry)),
    )
}

/// Whether judgement is currently trusted for this profile file: a
/// smoke record exists, binds to the file's current hash, and every
/// enabled profile passed. Anything else leaves judgement unavailable.
pub fn judgement_allowed(
    state_dir: Option<&Path>,
    registry: &Path,
    profile_file: &Path,
    wrapper: &Path,
) -> bool {
    let Ok(bytes) = std::fs::read(profile_file) else {
        return false;
    };
    let Ok(profiles) = parse_profiles(&String::from_utf8_lossy(&bytes)) else {
        return false;
    };
    let Some(dir) = recovery_dir(state_dir, registry) else {
        return false;
    };
    // The smoke record is state, not the profile file outside the
    // pipe claim: unreadable leaves judgement unavailable (#3437
    // review), where a plain read of a pipe would hang the round.
    let Some(text) = crate::subagents::read_regular_file(&dir.join("install-smoke.json"))
        .ok()
        .flatten()
        .and_then(|bytes| String::from_utf8(bytes).ok())
    else {
        return false;
    };
    let Ok(record) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    if record["schema"] != SMOKE_SCHEMA || record["config_hash"] != profiles_hash(&bytes) {
        return false;
    }
    if record["chain"]["status"] != "pass" {
        return false;
    }
    // The record binds the wrapper it smoked; a different wrapper at
    // runtime is a different, unsmoked judgement path.
    let smoked_wrapper = record["wrapper"].as_str().unwrap_or_default();
    let Some(runtime) = resolve_wrapper(wrapper) else {
        return false;
    };
    if smoked_wrapper != runtime.display().to_string() {
        return false;
    }
    let enabled: Vec<&RecoveryProfile> = profiles
        .iter()
        .filter(|profile| !profile.disabled)
        .collect();
    if enabled.is_empty() {
        return false;
    }
    enabled.iter().all(|profile| {
        record["profiles"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["name"] == profile.name && row["status"] == "pass")
        })
    })
}

/// The `/proc` start ticks (field 22) of a live pid, for verifying
/// that a recorded pid is still the same process, not a recycled one.
pub fn pid_start_ticks(pid: u64) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = stat.rsplit_once(')')?.1;
    after.split_whitespace().nth(19).map(str::to_owned)
}

/// Whether a claim's recorded owner is verifiably still that process:
/// same pid, same start ticks.
pub fn claim_owner_alive(claim: &Value, current_boot: &str) -> bool {
    // A same-pid, same-start-tick process from a previous boot is
    // not this boot's owner (S4).
    if claim["boot_id"].as_str() != Some(current_boot) {
        return false;
    }
    let Some(pid) = claim["pid"].as_u64() else {
        return false;
    };
    // A zombie is dead: its parent simply has not reaped it yet.
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        if stat
            .rsplit_once(')')
            .map(|(_, rest)| rest.split_whitespace().next() == Some("Z"))
            .unwrap_or(false)
        {
            return false;
        }
    }
    match (claim["pid_start"].as_str(), pid_start_ticks(pid)) {
        (Some(recorded), Some(current)) => recorded == current,
        _ => Path::new(&format!("/proc/{pid}")).exists(),
    }
}

/// What claiming an incident should do, decided purely.
#[derive(Clone, Debug, PartialEq)]
pub enum ClaimDecision {
    /// No live claimant: take the incident.
    Take,
    /// A previous-boot (or previous-epoch) claim: it never blocks.
    TakeOverPreviousBoot,
    /// A dead or stale claimant in this boot: take over, recorded.
    TakeOverStale,
    /// A live claimant in this boot owns the incident.
    AlreadyRunning,
}

/// Decide from a claim record. A claim from a different boot is stale
/// by definition, whatever its heartbeat says (the reboot rule). A
/// verifiably live owner is never taken over, however old its
/// heartbeat is; a dead owner is superseded only once its heartbeat
/// is also past the stale interval.
pub fn claim_decision(
    claim: Option<&Value>,
    epoch_key: &str,
    now: f64,
    stale_seconds: f64,
    owner_alive: bool,
) -> ClaimDecision {
    let Some(claim) = claim else {
        return ClaimDecision::Take;
    };
    // Liveness is checked before any epoch comparison: a live
    // owner is never taken over, whatever epoch it recorded.
    if owner_alive {
        return ClaimDecision::AlreadyRunning;
    }
    if claim["epoch_key"].as_str() != Some(epoch_key) {
        return ClaimDecision::TakeOverPreviousBoot;
    }
    let heartbeat = claim["heartbeat_at"].as_f64().unwrap_or(0.0);
    if now - heartbeat >= stale_seconds {
        ClaimDecision::TakeOverStale
    } else {
        ClaimDecision::AlreadyRunning
    }
}

/// The outcome of trying to own an incident.
#[derive(Clone, Debug, PartialEq)]
pub enum ClaimOutcome {
    /// This process owns the incident (fresh, adopted, or taken over).
    Owned(ClaimDecision),
    /// A live supervisor already owns it; start nothing.
    AlreadyRunning,
}

/// Claim (or adopt a starter's pending claim) under the short flock.
/// The starter marks its claim `supervisor_pending`; the supervisor it
/// launched adopts it by incident. Any other live claim refuses.
/// Who is claiming: the starter (which only creates a pending
/// claim for its supervisor) or the supervisor itself (which may
/// adopt a starter's pending claim). A second starter must never
/// adopt the first starter's pending claim.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClaimRole {
    /// Creating a pending claim for a supervisor about to launch.
    Starter,
    /// The supervisor: may adopt a starter's pending claim.
    Supervisor,
}

#[allow(clippy::too_many_arguments)]
/// Claim (or adopt) the incident under its short flock.
pub fn acquire_claim(
    claim_path: &Path,
    registry: &Path,
    incident: &str,
    epoch: &RestoreEpoch,
    epoch_key: &str,
    stale_seconds: f64,
    supervisor_pending: bool,
    role: ClaimRole,
) -> Result<ClaimOutcome> {
    let lock_path = claim_path.with_extension("lock");
    if let Some(parent) = claim_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| fail(format!("cannot create {}: {error}", parent.display())))?;
    }
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|error| fail(format!("cannot open the claim lock: {error}")))?;
    lock.lock_exclusive()
        .map_err(|error| fail(format!("cannot take the claim lock: {error}")))?;
    // The proved reader under the flock (#3043): a damaged,
    // unreadable, linked or piped claim errors by path here, left
    // alone, instead of reading as no claimant and being taken and
    // overwritten through the atomic rename its mode cannot stop.
    let existing = load_claim(claim_path)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d: Duration| d.as_secs_f64())
        .unwrap_or(0.0);
    let me = std::process::id();
    if let Some(claim) = &existing {
        let same_incident = claim["incident"].as_str() == Some(incident);
        if same_incident && claim["pid"].as_u64() == Some(u64::from(me)) {
            // Ours as it stands, unknown fields included, so it must
            // still have room for its heartbeat (#3043).
            ensure_claim_heartbeatable(claim_path, claim)?;
            return Ok(ClaimOutcome::Owned(ClaimDecision::Take));
        }
        // Adoption (supervisors only): the starter that claimed for
        // us is our parent, or has exited leaving its pending claim.
        if role == ClaimRole::Supervisor
            && same_incident
            && claim["supervisor_pending"] == json!(true)
        {
            let owner = claim["pid"].as_u64().unwrap_or(0);
            let parent = std::fs::read_to_string("/proc/self/stat")
                .ok()
                .and_then(|stat| {
                    stat.rsplit_once(')')?
                        .1
                        .split_whitespace()
                        .nth(1)?
                        .parse::<u64>()
                        .ok()
                })
                .unwrap_or(0);
            if owner == parent || !claim_owner_alive(claim, &epoch.boot_id) {
                write_claim(
                    claim_path,
                    registry,
                    incident,
                    epoch,
                    epoch_key,
                    now,
                    supervisor_pending,
                    "adopted",
                )?;
                return Ok(ClaimOutcome::Owned(ClaimDecision::Take));
            }
        }
    }
    let owner_alive = existing
        .as_ref()
        .is_some_and(|claim| claim_owner_alive(claim, &epoch.boot_id));
    let decision = claim_decision(
        existing.as_ref(),
        epoch_key,
        now,
        stale_seconds,
        owner_alive,
    );
    if decision == ClaimDecision::AlreadyRunning {
        return Ok(ClaimOutcome::AlreadyRunning);
    }
    write_claim(
        claim_path,
        registry,
        incident,
        epoch,
        epoch_key,
        now,
        supervisor_pending,
        &format!("{decision:?}"),
    )?;
    Ok(ClaimOutcome::Owned(decision))
}

#[allow(clippy::too_many_arguments)]
fn write_claim(
    claim_path: &Path,
    registry: &Path,
    incident: &str,
    epoch: &RestoreEpoch,
    epoch_key: &str,
    now: f64,
    supervisor_pending: bool,
    takeover: &str,
) -> Result<()> {
    let me = std::process::id();
    let claim = json!({
        "schema": CLAIM_SCHEMA,
        "registry": registry,
        "incident": incident,
        "boot_id": epoch.boot_id,
        "epoch": epoch.as_json(),
        "epoch_key": epoch_key,
        "pid": me,
        "pid_start": pid_start_ticks(u64::from(me)),
        "heartbeat_at": now,
        "started_at": now,
        "supervisor_pending": supervisor_pending,
        "takeover": takeover,
    });
    ensure_claim_heartbeatable(claim_path, &claim)?;
    write_incident_object(claim_path, &claim, MAX_CLAIM_BYTES, "recovery claim")
}

/// Refresh a claim's heartbeat under its short flock: constant-time
/// file work only, never across a round's long operations. Returns
/// false when this process no longer owns the claim (another owner
/// took it, or it vanished): the caller must stop acting.
/// Lost = another owner holds the claim (stop at once); Transient =
/// an io/parse error (retry); Owned = heartbeat refreshed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Heartbeat {
    /// This process still owns the claim; heartbeat refreshed.
    Owned,
    /// Another owner holds the claim; stop at once.
    Lost,
    /// An io or parse error; retry before declaring loss.
    Transient,
}

/// Refresh the claim heartbeat and report ownership precisely.
pub fn heartbeat_claim_result(path: &Path, incident: &str) -> Heartbeat {
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))
    else {
        return Heartbeat::Transient;
    };
    if file.lock_exclusive().is_err() {
        return Heartbeat::Transient;
    }
    // The bounded proved reader (#3043): a pipe refuses by type
    // instead of holding the claim flock for ever, and every read
    // failure, an absent claim included, keeps `Transient`, so the
    // retry rule stands and only a proved foreign owner is `Lost`.
    let Ok(Some(mut record)) = load_claim(path) else {
        return Heartbeat::Transient;
    };
    if record["incident"].as_str() != Some(incident)
        || record["pid"].as_u64() != Some(u64::from(std::process::id()))
    {
        return Heartbeat::Lost;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d: Duration| d.as_secs_f64())
        .unwrap_or(0.0);
    record["heartbeat_at"] = json!(now);
    record["supervisor_pending"] = json!(false);
    if write_incident_object(path, &record, MAX_CLAIM_BYTES, "recovery claim").is_ok() {
        Heartbeat::Owned
    } else {
        Heartbeat::Transient
    }
}

/// Whether this process still owns the claim (heartbeat refreshed).
pub fn heartbeat_claim(path: &Path, incident: &str) -> bool {
    heartbeat_claim_result(path, incident) == Heartbeat::Owned
}

/// The fixed harmless smoke prompt: an exact final JSON marker, so a
/// pass proves executable resolution, credentials, model/effort
/// selection, timeout handling, and the structured reply shape.
pub const SMOKE_PROMPT: &str = "You are smoke-testing a recovery profile. \
Reply with exactly one final line and nothing after it:\n\
{\"marker\": \"agentctl-recovery-smoke\"}";

/// Whether an answer passes smoke: its last JSON line is the marker.
pub fn smoke_passed(answer: &str) -> bool {
    answer.lines().rev().find_map(|line| {
        let value: Value = serde_json::from_str(line.trim()).ok()?;
        Some(value["marker"] == "agentctl-recovery-smoke")
    }) == Some(true)
}

/// Run `recovery smoke`: every enabled profile (or one named profile)
/// plus one whole-chain run, recording `install-smoke.json`.
pub fn smoke_profiles(
    registry: &Path,
    profile_file: &Path,
    wrapper: &Path,
    only: Option<&str>,
    state_dir: Option<&Path>,
) -> Result<(Value, i32)> {
    // Resolve the wrapper once, to the absolute canonical path the
    // record binds and every attempt uses (NS2).
    let resolved = resolve_wrapper(wrapper)
        .ok_or_else(|| fail("run-agent-prompt is not resolvable to an absolute executable"))?;
    let wrapper = &resolved;
    let profiles = load_profiles(profile_file)?;
    let bytes = std::fs::read(profile_file)
        .map_err(|error| fail(format!("cannot read {}: {error}", profile_file.display())))?;
    let dir = recovery_dir(state_dir, registry)
        .ok_or_else(|| fail("cannot determine the agentctl state directory"))?;
    agent_queue::fsio::create_private_directory(&dir, "recovery state directory", true, true)
        .map_err(|error| fail(error.to_string()))?;
    let prompt_path = dir.join("smoke-prompt.txt");
    std::fs::write(&prompt_path, SMOKE_PROMPT)
        .map_err(|error| fail(format!("cannot write the smoke prompt: {error}")))?;
    let mut rows: Vec<Value> = Vec::new();
    let mut all_pass = true;
    for profile in profiles.iter().filter(|profile| !profile.disabled) {
        if let Some(name) = only {
            if profile.name != name {
                continue;
            }
        }
        let started = Instant::now();
        let timeout = profile.timeout_seconds.unwrap_or(120.0);
        let result = run_bounded(
            wrapper,
            &[
                "--profile-file".to_owned(),
                profile_file.display().to_string(),
                "--profile".to_owned(),
                profile.name.clone(),
                "--prompt-file".to_owned(),
                prompt_path.display().to_string(),
                "--timeout".to_owned(),
                timeout.to_string(),
            ],
            Duration::from_secs_f64(timeout * 3.0 + 30.0),
        );
        let (status, detail) = match result {
            Ok((0, answer, _)) if smoke_passed(&answer) => {
                ("pass", "answered with the smoke marker")
            }
            Ok((0, _, _)) => ("fail", "answered without the smoke marker"),
            Ok((69, _, _)) => ("fail", "every harness failed"),
            Ok((code, _, _)) => {
                all_pass = false;
                rows.push(json!({"name": profile.name, "harness": profile.harness,
                    "model": profile.model, "effort": profile.effort,
                    "status": "fail", "detail": format!("wrapper exit {code}"),
                    "duration_s": started.elapsed().as_secs_f64()}));
                continue;
            }
            Err(_error) => ("fail", "wrapper could not run"),
        };
        if status != "pass" {
            all_pass = false;
        }
        rows.push(json!({"name": profile.name, "harness": profile.harness,
            "model": profile.model, "effort": profile.effort,
            "status": status, "detail": detail,
            "duration_s": started.elapsed().as_secs_f64()}));
    }
    // One whole-chain run proves fall-through order end to end.
    let chain_started = Instant::now();
    let chain = run_bounded(
        wrapper,
        &[
            "--profile-file".to_owned(),
            profile_file.display().to_string(),
            "--prompt-file".to_owned(),
            prompt_path.display().to_string(),
            "--timeout".to_owned(),
            "120".to_owned(),
        ],
        Duration::from_secs(390),
    );
    let (chain_status, judge) = match &chain {
        Ok((0, answer, log)) if smoke_passed(answer) => {
            ("pass", judge_of(log).unwrap_or_else(|| "none".to_owned()))
        }
        _ => ("fail", "none".to_owned()),
    };
    if chain_status != "pass" {
        all_pass = false;
    }
    let mut record = json!({
        "schema": SMOKE_SCHEMA,
        "wrapper": std::fs::canonicalize(wrapper)
            .unwrap_or_else(|_| wrapper.to_path_buf())
            .display()
            .to_string(),
        "at": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d: Duration| d.as_secs_f64())
            .unwrap_or(0.0),
        "config_hash": profiles_hash(&bytes),
        "profiles": rows,
        "chain": {"status": chain_status, "judge": judge,
                  "duration_s": chain_started.elapsed().as_secs_f64()},
    });
    // A single-profile smoke refreshes that profile's row in the
    // existing record instead of discarding the others (N8).
    if only.is_some() {
        if let Some(text) = crate::subagents::read_regular_file(&dir.join("install-smoke.json"))
            .ok()
            .flatten()
            .and_then(|bytes| String::from_utf8(bytes).ok())
        {
            if let Ok(mut existing) = serde_json::from_str::<Value>(&text) {
                if existing["config_hash"] == record["config_hash"] {
                    let mut merged: Vec<Value> = existing["profiles"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|row| !rows.iter().any(|new| new["name"] == row["name"]))
                        .collect();
                    merged.extend(rows.iter().cloned());
                    existing["profiles"] = json!(merged);
                    existing["at"] = record["at"].clone();
                    record = existing;
                }
            }
        }
    }
    crate::agent::atomic_json(&dir.join("install-smoke.json"), &record)
        .map_err(|error| fail(error.to_string()))?;
    Ok((record, if all_pass { 0 } else { 75 }))
}

/// Options for the one `start-recovery` entry point.
#[derive(Clone, Debug)]
pub struct StartOptions {
    /// Keep the supervisor in the foreground (container/manual use).
    pub foreground: bool,
    /// Supervisor round bounds, passed through to its flags.
    pub max_rounds: u32,
    /// Supervisor round delay seconds.
    pub round_delay_seconds: u64,
    /// Supervisor no-progress bound.
    pub no_progress_rounds: u32,
    /// Seconds before a same-boot claim with no heartbeat is stale.
    pub stale_seconds: f64,
    /// The `run-agent-prompt` executable for the supervisor child.
    pub run_agent_prompt: PathBuf,
    /// Escalation route file for pages (default: the synced
    /// escalation.toml; never the default under a test harness).
    /// Forwarded to the supervisor child and used for the
    /// best-effort page when starting itself fails (S9).
    pub escalation_config: Option<PathBuf>,
}

/// Claim or join the incident, then launch the recovery
/// supervisor, which spawns and owns the restore child. This is
/// the single trigger-neutral entry point: a service unit, a
/// script, a remote shell, and a human all call it, and a second
/// live call joins instead of starting a second restorer. The
/// claim flock is held only for the claim read/write itself.
/// ANY error pages `supervisor-failed` best-effort through the
/// same escalation route before returning (S9), so a transient
/// failure at boot is never silent; the epoch key itself never
/// fails (S3), so this covers the remaining start failures.
pub fn start_recovery(
    registry: &Path,
    host: &dyn Host,
    inputs: &ShepherdInputs,
    state_dir: Option<&Path>,
    options: &StartOptions,
) -> Result<Value> {
    let result = start_recovery_inner(registry, host, inputs, state_dir, options);
    if let Err(error) = &result {
        // Best-effort page: it needs no writable state dir. The
        // alarm, when the route also fails, lands where `recovery
        // status` looks: the shepherd incident dir when the epoch
        // is derivable, else beside the claim.
        let page_options = ShepherdOptions {
            state_dir: state_dir.map(Path::to_path_buf),
            escalation_config: options.escalation_config.clone(),
            ..Default::default()
        };
        let mut state = ShepherdState::default();
        let mut incident = String::new();
        let mut dir =
            recovery_dir(state_dir, registry).unwrap_or_else(|| PathBuf::from("/nonexistent"));
        if let Ok(epoch) = host.epoch() {
            incident = crate::team_driver::incident_id(registry, &epoch);
            if let Ok(key) = epoch_identity(host, &epoch) {
                if let Some(found) = shepherd_dir(state_dir, registry, &key) {
                    dir = found;
                }
            }
        }
        let _ = page(
            host,
            &page_options,
            &mut state,
            PAGE_SUPERVISOR_FAILED,
            &format!("start-recovery failed: {error}"),
            registry,
            &incident,
            &dir,
        );
    }
    result
}

fn start_recovery_inner(
    registry: &Path,
    host: &dyn Host,
    inputs: &ShepherdInputs,
    state_dir: Option<&Path>,
    options: &StartOptions,
) -> Result<Value> {
    crate::team_driver::require_host_namespace(host)?;
    if !registry.is_dir() {
        return Ok(json!({"schema": "agentctl-start-recovery/v1",
            "status": "BLOCKED_PREREQUISITE",
            "detail": format!("registry {} is not a directory", registry.display()),
            "exit_code": 1}));
    }
    let boot_id = host.boot_id()?;
    let epoch = RestoreEpoch {
        boot_id: boot_id.clone(),
        user_manager: host.user_manager_id(),
    };
    let incident = crate::team_driver::incident_id(registry, &epoch);
    let dir = recovery_dir(state_dir, registry)
        .ok_or_else(|| fail("cannot determine the agentctl state directory"))?;
    agent_queue::fsio::create_private_directory(&dir, "recovery state directory", true, true)
        .map_err(|error| fail(error.to_string()))?;
    let claim_path = dir.join("claim.json");
    // Claim for the supervisor we are about to launch (pending until
    // it adopts by incident): short flock, constant-time work only.
    match acquire_claim(
        &claim_path,
        registry,
        &incident,
        &epoch,
        &epoch_identity(host, &epoch)?,
        options.stale_seconds,
        true,
        ClaimRole::Starter,
    )? {
        ClaimOutcome::Owned(_) => {}
        ClaimOutcome::AlreadyRunning => {
            return Ok(json!({"schema": "agentctl-start-recovery/v1",
                "status": "already-running", "incident": incident,
                "claim": claim_path, "exit_code": 75}));
        }
    }
    // Launch the supervisor; it spawns and owns the restore child
    // itself (in the child's own session), so the starter never
    // holds a restore pid and a supervisor restart re-adopts the
    // running restore by the supervisor's own state record.
    let base = vec![
        "--registry".to_owned(),
        registry.display().to_string(),
        "--herdr-bin".to_owned(),
        inputs.herdr_bin.display().to_string(),
    ];
    let spawn_logged =
        |args: &[String], log_name: &str, claim_env: bool| -> Result<std::process::Child> {
            let log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join(log_name))
                .map_err(|error| fail(format!("cannot open the recovery log: {error}")))?;
            let err = log
                .try_clone()
                .map_err(|error| fail(format!("cannot clone the recovery log: {error}")))?;
            let mut command = Command::new(&inputs.agentctl);
            command
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::from(log))
                .stderr(Stdio::from(err));
            if claim_env {
                command
                    .env("AGENTCTL_RECOVERY_CLAIM_FILE", &claim_path)
                    .env("AGENTCTL_RECOVERY_RESTORE_LAUNCHED", "1");
            }
            command
                .spawn()
                .map_err(|error| fail(format!("cannot launch a recovery child: {error}")))
        };
    let mut shepherd_args = base;
    shepherd_args.extend([
        "team".to_owned(),
        "shepherd".to_owned(),
        "--run-agent-prompt".to_owned(),
        options.run_agent_prompt.display().to_string(),
        "--max-rounds".to_owned(),
        options.max_rounds.to_string(),
        "--round-delay-seconds".to_owned(),
        options.round_delay_seconds.to_string(),
        "--no-progress-rounds".to_owned(),
        options.no_progress_rounds.to_string(),
    ]);
    if let Some(state) = state_dir {
        shepherd_args.extend(["--state-dir".to_owned(), state.display().to_string()]);
    }
    if let Some(config) = &options.escalation_config {
        shepherd_args.extend([
            "--escalation-config".to_owned(),
            config.display().to_string(),
        ]);
    }
    let mut supervisor = spawn_logged(&shepherd_args, "supervisor.log", true)?;
    if options.foreground {
        let status = supervisor
            .wait()
            .map_err(|error| fail(format!("cannot wait on the supervisor: {error}")))?;
        return Ok(json!({"schema": "agentctl-start-recovery/v1",
            "status": "finished", "incident": incident, "claim": claim_path,
            "exit_code": status.code().unwrap_or(1)}));
    }
    Ok(json!({"schema": "agentctl-start-recovery/v1",
        "status": "started", "incident": incident, "claim": claim_path,
        "supervisor_pid": supervisor.id(),
        "exit_code": 0}))
}

#[cfg(test)]
mod profile_tests {
    use super::*;

    #[test]
    fn profiles_parse_in_file_order_and_refuse_guesses() {
        let text = "schema = \"agentctl-recovery-profiles/v1\"\n\
                    [[profile]]\nname = \"local-claude\"\nharness = \"claude\"\n\
                    [[profile]]\nname = \"local-codex\"\nharness = \"codex\"\nmodel = \"m\"\n";
        let profiles = parse_profiles(text).expect("profiles");
        assert_eq!(profiles.len(), 2);
        assert_eq!(profiles[0].name, "local-claude");
        assert_eq!(profiles[1].model.as_deref(), Some("m"));
        assert!(parse_profiles(
            "schema = \"nope\"\n[[profile]]\nname = \"a\"\nharness = \"claude\"\n"
        )
        .is_err());
        assert!(parse_profiles(
            "schema = \"agentctl-recovery-profiles/v1\"\n[[profile]]\nname = \"a\"\nharness = \"claude\"\ncommand = \"relative\"\n"
        )
        .is_err());
    }

    #[test]
    fn previous_boot_claim_never_blocks() {
        let claim = json!({"boot_id": "old", "epoch_key": "old@nomgr", "pid": 999999, "heartbeat_at": 10.0});
        assert_eq!(
            claim_decision(Some(&claim), "new@nomgr", 20.0, 180.0, false),
            ClaimDecision::TakeOverPreviousBoot
        );
        let live =
            json!({"boot_id": "new", "epoch_key": "new@nomgr", "pid": 1, "heartbeat_at": 19.0});
        // A verifiably live owner is never taken over, however old
        // its heartbeat; a dead owner with a fresh heartbeat is not
        // stale yet either; only dead + past the interval is.
        assert_eq!(
            claim_decision(Some(&live), "new@nomgr", 20.0, 180.0, true),
            ClaimDecision::AlreadyRunning
        );
        assert_eq!(
            claim_decision(Some(&live), "new@nomgr", 20.0, 180.0, false),
            ClaimDecision::AlreadyRunning
        );
        assert_eq!(
            claim_decision(Some(&live), "new@nomgr", 500.0, 180.0, false),
            ClaimDecision::TakeOverStale
        );
        assert_eq!(
            claim_decision(None, "new@nomgr", 20.0, 180.0, false),
            ClaimDecision::Take
        );
    }

    #[test]
    fn progress_hash_ignores_checked_at() {
        let one = json!({"checked_at": 1.0, "checks": [{"checked_at": 2.0, "status": "fail"}]});
        let two = json!({"checked_at": 9.0, "checks": [{"checked_at": 8.0, "status": "fail"}]});
        assert_eq!(progress_hash(&one), progress_hash(&two));
        let three = json!({"checked_at": 1.0, "checks": [{"checked_at": 2.0, "status": "pass"}]});
        assert_ne!(progress_hash(&one), progress_hash(&three));
    }

    #[test]
    fn escalate_only_when_down_unknown_free_and_owned() {
        assert!(should_escalate(false, false, false, false));
        assert!(!should_escalate(true, false, false, false));
        assert!(!should_escalate(false, true, false, false));
        // Unknown facts page through the enqueue-only path.
        assert!(should_escalate(false, false, true, false));
        assert!(!should_escalate(false, false, false, true));
    }

    #[test]
    fn smoke_needs_the_exact_final_marker() {
        assert!(smoke_passed(
            "ok\n{\"marker\": \"agentctl-recovery-smoke\"}"
        ));
        assert!(!smoke_passed("{\"marker\": \"other\"}"));
        assert!(!smoke_passed("no marker"));
    }
}

#[cfg(test)]
mod incident_state_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const BOOT: &str = "boot-a";
    const INCIDENT: &str = "abc123abc123";

    fn scratch(label: &str) -> PathBuf {
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "agentctl-shepherd-incident-{label}-{}-{sequence}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    fn put(path: &Path, bytes: &[u8]) {
        std::fs::write(path, bytes).expect("fixture");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("mode");
    }

    fn put_json(path: &Path, value: &Value) {
        put(path, &serde_json::to_vec(value).expect("fixture JSON"));
    }

    fn claim() -> Value {
        json!({
            "schema": CLAIM_SCHEMA, "registry": "/teams/own", "incident": INCIDENT,
            "boot_id": BOOT, "epoch": {"boot_id": BOOT, "user_manager": null},
            "epoch_key": "boot-a@nomgr", "pid": std::process::id(),
            "pid_start": pid_start_ticks(u64::from(std::process::id())),
            "heartbeat_at": 10.0, "started_at": 10.0,
            "supervisor_pending": false, "takeover": "Take",
        })
    }

    fn state() -> Value {
        json!({
            "schema": SHEPHERD_STATE_SCHEMA, "boot_id": BOOT, "incident": INCIDENT,
            "round": 3, "last_manifest_hash": "a".repeat(64), "no_progress": 1,
            "restore_done": false, "restore_pid": 4242, "restore_pid_start": "12345",
            "restore_started_at": 10.0, "wedged_escalated": false,
            "page_delivered": ["wedged"], "page_attempts": 1,
            "restore_settle": false, "judge": "local-claude",
        })
    }

    fn stamp() -> Value {
        json!({
            "schema": SHEPHERD_STAMP_SCHEMA, "reason": "verified",
            "escalation": "none", "boot_id": BOOT,
            "epoch": {"boot_id": BOOT, "user_manager": null},
            "incident": INCIDENT, "registry": "/teams/own", "verdict": "YES",
            "judge": "local-claude", "rounds": 3,
            "teams": {"/teams/own": {"yes": true, "lead_live": true,
                       "facts_unknown": false, "record_gaps": 0}},
        })
    }

    fn alarm() -> Value {
        json!({
            "schema": crate::team_escalate::ALARM_SCHEMA, "host": "host-a",
            "team": "/teams/own", "incident": INCIDENT,
            "text": "shepherd gave up", "detail": "route 0 exited 1", "at": 10.0,
        })
    }

    fn changed(mut value: Value, key: &str, field: Value) -> Value {
        value[key] = field;
        value
    }

    fn missing(mut value: Value, key: &str) -> Value {
        value.as_object_mut().expect("fixture object").remove(key);
        value
    }

    fn refused<T: std::fmt::Debug>(path: &Path, result: Result<T>) -> String {
        let error = result.expect_err("a damaged incident file must refuse");
        let error = error.to_string();
        assert!(
            error.contains(&path.display().to_string()),
            "the error names its path: {error}"
        );
        error
    }

    /// One reader on a timed thread, so a pipe regression fails by
    /// name instead of holding the suite.
    fn promptly<T: Send + 'static>(read: impl FnOnce() -> T + Send + 'static) -> T {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(read());
        });
        receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("an incident pipe must refuse, never hang")
    }

    fn fifo(path: &Path) {
        assert!(Command::new("mkfifo")
            .arg(path)
            .status()
            .expect("mkfifo")
            .success());
    }

    #[test]
    fn absent_is_absent_and_every_writer_shape_resumes() {
        let dir = scratch("valid");
        let claim_path = dir.join("claim.json");
        assert_eq!(load_claim(&claim_path).expect("absent claim"), None);
        assert_eq!(
            load_state(&dir, BOOT, INCIDENT).expect("absent state"),
            None
        );
        assert_eq!(
            load_stamp(&dir, BOOT, INCIDENT).expect("absent stamp"),
            None
        );
        assert_eq!(
            load_alarm(&dir.join("alarm.json")).expect("absent alarm"),
            None
        );
        // A missing directory is absent too, never an error.
        assert_eq!(
            load_state(&dir.join("gone"), BOOT, INCIDENT).expect("absent directory"),
            None
        );

        put_json(&claim_path, &claim());
        assert_eq!(load_claim(&claim_path).expect("claim"), Some(claim()));
        // The first claim shape: no epoch key, pid ticks or pending
        // flag, and a registry spelled however its caller spelled it.
        let legacy = missing(
            missing(
                missing(
                    changed(claim(), "registry", json!("own/../own")),
                    "epoch_key",
                ),
                "pid_start",
            ),
            "supervisor_pending",
        );
        put_json(&claim_path, &legacy);
        assert_eq!(load_claim(&claim_path).expect("legacy claim"), Some(legacy));
        put_json(&claim_path, &changed(claim(), "pid_start", Value::Null));
        assert!(load_claim(&claim_path).expect("null ticks").is_some());
        // Exactly the cap is a claim; the next test refuses one past it.
        let mut padded = changed(claim(), "pad", json!(""));
        let room = usize::try_from(MAX_CLAIM_BYTES).expect("cap")
            - serde_json::to_vec(&padded).expect("padded").len();
        padded["pad"] = json!("x".repeat(room));
        put_json(&claim_path, &padded);
        assert_eq!(
            std::fs::metadata(&claim_path).expect("claim").len(),
            MAX_CLAIM_BYTES
        );
        assert!(load_claim(&claim_path).expect("exact cap").is_some());

        put_json(&dir.join("state.json"), &state());
        let loaded = load_state(&dir, BOOT, INCIDENT)
            .expect("state")
            .expect("present");
        assert_eq!((loaded.round, loaded.restore_pid), (3, 4242));
        assert_eq!(loaded.page_delivered, ["wedged"]);
        // The first state shape resumes on its serde defaults, and a
        // high round is an operator's bound, not damage.
        let legacy = json!({
            "schema": SHEPHERD_STATE_SCHEMA, "boot_id": BOOT, "incident": INCIDENT,
            "round": 999, "last_manifest_hash": "", "no_progress": 0,
            "restore_done": true, "judge": "none",
        });
        put_json(&dir.join("state.json"), &legacy);
        let loaded = load_state(&dir, BOOT, INCIDENT)
            .expect("legacy state")
            .expect("present");
        assert_eq!((loaded.round, loaded.restore_pid), (999, 0));

        put_json(&dir.join("stamp.json"), &stamp());
        assert_eq!(
            load_stamp(&dir, BOOT, INCIDENT).expect("stamp"),
            Some(stamp())
        );
        // A stamp from before its reason and escalation is terminal.
        let legacy = missing(missing(stamp(), "reason"), "escalation");
        put_json(&dir.join("stamp.json"), &legacy);
        assert_eq!(
            load_stamp(&dir, BOOT, INCIDENT).expect("legacy stamp"),
            Some(legacy)
        );

        put_json(&dir.join("alarm.json"), &alarm());
        assert_eq!(
            load_alarm(&dir.join("alarm.json")).expect("alarm"),
            Some(alarm())
        );
        // A start failure paged before an epoch could be derived.
        put_json(
            &dir.join("alarm.json"),
            &changed(alarm(), "incident", json!("")),
        );
        assert!(load_alarm(&dir.join("alarm.json"))
            .expect("incident-less alarm")
            .is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn damaged_incident_files_refuse_by_path_and_stay_byte_for_byte() {
        let dir = scratch("damaged");
        let claim_path = dir.join("claim.json");
        let mut claims: Vec<(&str, Vec<u8>)> = vec![
            ("corrupt", b"{not json".to_vec()),
            ("empty object", b"{}".to_vec()),
            ("array", b"[]".to_vec()),
            (
                "duplicate keys",
                format!("{{\"schema\": \"{CLAIM_SCHEMA}\", \"schema\": \"{CLAIM_SCHEMA}\"}}")
                    .into_bytes(),
            ),
        ];
        for (label, value) in [
            (
                "wrong schema",
                changed(claim(), "schema", json!("bogus/v99")),
            ),
            ("no incident", missing(claim(), "incident")),
            ("short incident", changed(claim(), "incident", json!("abc"))),
            (
                "upper incident",
                changed(claim(), "incident", json!("ABC123ABC123")),
            ),
            ("empty boot", changed(claim(), "boot_id", json!(""))),
            ("boot number", changed(claim(), "boot_id", json!(1))),
            ("pid zero", changed(claim(), "pid", json!(0))),
            ("pid string", changed(claim(), "pid", json!("1"))),
            (
                "pid past a pid",
                changed(claim(), "pid", json!(u64::from(u32::MAX) + 1)),
            ),
            (
                "heartbeat string",
                changed(claim(), "heartbeat_at", json!("10")),
            ),
            (
                "heartbeat negative",
                changed(claim(), "heartbeat_at", json!(-1.0)),
            ),
            ("epoch number", changed(claim(), "epoch_key", json!(1))),
            ("epoch empty", changed(claim(), "epoch_key", json!(""))),
            ("epoch parent", changed(claim(), "epoch_key", json!(".."))),
            ("epoch null", changed(claim(), "epoch_key", Value::Null)),
            ("ticks word", changed(claim(), "pid_start", json!("soon"))),
            (
                "pending word",
                changed(claim(), "supervisor_pending", json!("true")),
            ),
        ] {
            claims.push((label, serde_json::to_vec(&value).expect("fixture")));
        }
        for (label, bytes) in claims {
            put(&claim_path, &bytes);
            refused(&claim_path, load_claim(&claim_path));
            assert_eq!(
                std::fs::read(&claim_path).expect("left alone"),
                bytes,
                "{label}"
            );
        }

        let state_path = dir.join("state.json");
        let mut states: Vec<(&str, Vec<u8>)> = vec![
            ("corrupt", b"{not json".to_vec()),
            ("array", b"[]".to_vec()),
        ];
        for (label, value) in [
            (
                "wrong schema",
                changed(state(), "schema", json!("bogus/v99")),
            ),
            (
                "other boot",
                changed(state(), "boot_id", json!("other-boot")),
            ),
            (
                "other incident",
                changed(state(), "incident", json!("def456def456")),
            ),
            ("no incident", missing(state(), "incident")),
            ("round string", changed(state(), "round", json!("3"))),
            (
                "restore word",
                changed(state(), "restore_done", json!("true")),
            ),
            (
                "hash word",
                changed(state(), "last_manifest_hash", json!("soon")),
            ),
            (
                "ticks word",
                changed(state(), "restore_pid_start", json!("soon")),
            ),
            (
                "ticks past the kernel's",
                changed(state(), "restore_pid_start", json!("9".repeat(21))),
            ),
            (
                "start negative",
                changed(state(), "restore_started_at", json!(-1.0)),
            ),
            (
                "page twice",
                changed(state(), "page_delivered", json!(["wedged", "wedged"])),
            ),
            (
                "page empty",
                changed(state(), "page_delivered", json!([""])),
            ),
        ] {
            states.push((label, serde_json::to_vec(&value).expect("fixture")));
        }
        for (label, bytes) in states {
            put(&state_path, &bytes);
            refused(&state_path, load_state(&dir, BOOT, INCIDENT));
            assert_eq!(
                std::fs::read(&state_path).expect("left alone"),
                bytes,
                "{label}"
            );
        }

        let stamp_path = dir.join("stamp.json");
        let mut stamps: Vec<(&str, Vec<u8>)> = vec![
            ("corrupt", b"{not json".to_vec()),
            ("schema-less YES", br#"{"verdict": "YES"}"#.to_vec()),
            ("array", b"[]".to_vec()),
        ];
        for (label, value) in [
            (
                "wrong schema",
                changed(stamp(), "schema", json!("bogus/v99")),
            ),
            (
                "other boot",
                changed(stamp(), "boot_id", json!("other-boot")),
            ),
            (
                "other incident",
                changed(stamp(), "incident", json!("def456def456")),
            ),
            ("verdict word", changed(stamp(), "verdict", json!("MAYBE"))),
            ("verdict number", changed(stamp(), "verdict", json!(1))),
            ("judge number", changed(stamp(), "judge", json!(1))),
            ("rounds negative", changed(stamp(), "rounds", json!(-1))),
            (
                "rounds past a round",
                changed(stamp(), "rounds", json!(u64::from(u32::MAX) + 1)),
            ),
            ("teams array", changed(stamp(), "teams", json!([]))),
            ("epoch array", changed(stamp(), "epoch", json!([]))),
            ("registry empty", changed(stamp(), "registry", json!(""))),
            ("reason number", changed(stamp(), "reason", json!(1))),
            (
                "escalation number",
                changed(stamp(), "escalation", json!(1)),
            ),
        ] {
            stamps.push((label, serde_json::to_vec(&value).expect("fixture")));
        }
        for (label, bytes) in stamps {
            put(&stamp_path, &bytes);
            refused(&stamp_path, load_stamp(&dir, BOOT, INCIDENT));
            assert_eq!(
                std::fs::read(&stamp_path).expect("left alone"),
                bytes,
                "{label}"
            );
        }

        let alarm_path = dir.join("alarm.json");
        for (label, value) in [
            (
                "wrong schema",
                changed(alarm(), "schema", json!("bogus/v99")),
            ),
            ("host number", changed(alarm(), "host", json!(1))),
            ("team number", changed(alarm(), "team", json!(1))),
            ("text number", changed(alarm(), "text", json!(1))),
            ("detail number", changed(alarm(), "detail", json!(1))),
            ("incident word", changed(alarm(), "incident", json!("soon"))),
            ("time string", changed(alarm(), "at", json!("10"))),
            ("time negative", changed(alarm(), "at", json!(-1.0))),
        ] {
            let bytes = serde_json::to_vec(&value).expect("fixture");
            put(&alarm_path, &bytes);
            refused(&alarm_path, load_alarm(&alarm_path));
            assert_eq!(
                std::fs::read(&alarm_path).expect("left alone"),
                bytes,
                "{label}"
            );
        }
        put(&alarm_path, b"{not json");
        refused(&alarm_path, load_alarm(&alarm_path));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pipes_links_public_files_and_caps_refuse() {
        let dir = scratch("shapes");
        // A pipe at every incident path refuses promptly by type.
        for name in ["claim.json", "state.json", "stamp.json", "alarm.json"] {
            fifo(&dir.join(name));
        }
        let claim_dir = dir.clone();
        let error = promptly(move || {
            load_claim(&claim_dir.join("claim.json"))
                .expect_err("pipe claim")
                .to_string()
        });
        assert!(error.contains("claim.json"), "{error}");
        let state_dir = dir.clone();
        let error = promptly(move || {
            load_state(&state_dir, BOOT, INCIDENT)
                .expect_err("pipe state")
                .to_string()
        });
        assert!(error.contains("state.json"), "{error}");
        let stamp_dir = dir.clone();
        let error = promptly(move || {
            load_stamp(&stamp_dir, BOOT, INCIDENT)
                .expect_err("pipe stamp")
                .to_string()
        });
        assert!(error.contains("stamp.json"), "{error}");
        let alarm_dir = dir.clone();
        let error = promptly(move || {
            load_alarm(&alarm_dir.join("alarm.json"))
                .expect_err("pipe alarm")
                .to_string()
        });
        assert!(error.contains("alarm.json"), "{error}");
        for name in ["claim.json", "state.json", "stamp.json", "alarm.json"] {
            std::fs::remove_file(dir.join(name)).expect("pipe gone");
        }

        // No link is followed, a dangling one included, and a hard
        // link, a public mode and a directory are no incident file.
        let claim_path = dir.join("claim.json");
        let target = dir.join("target.json");
        put_json(&target, &claim());
        std::os::unix::fs::symlink(&target, &claim_path).expect("link");
        refused(&claim_path, load_claim(&claim_path));
        std::fs::remove_file(&claim_path).expect("link gone");
        std::os::unix::fs::symlink(dir.join("gone.json"), &claim_path).expect("dangling");
        refused(&claim_path, load_claim(&claim_path));
        std::fs::remove_file(&claim_path).expect("dangling gone");
        put_json(&claim_path, &claim());
        std::fs::hard_link(&claim_path, dir.join("copy.json")).expect("hard link");
        refused(&claim_path, load_claim(&claim_path));
        std::fs::remove_file(dir.join("copy.json")).expect("copy gone");
        std::fs::set_permissions(&claim_path, std::fs::Permissions::from_mode(0o644))
            .expect("public");
        refused(&claim_path, load_claim(&claim_path));
        std::fs::remove_file(&claim_path).expect("public gone");
        std::fs::create_dir(&claim_path).expect("directory");
        refused(&claim_path, load_claim(&claim_path));
        std::fs::remove_dir(&claim_path).expect("directory gone");

        // Each cap is refused from the opened length, naming it,
        // before a byte is read: a sparse file past it is enough.
        let sized = |path: &Path, len: u64| {
            let file = std::fs::File::create(path).expect("sized");
            file.set_len(len).expect("length");
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("mode");
        };
        sized(&claim_path, MAX_CLAIM_BYTES + 1);
        let error = refused(&claim_path, load_claim(&claim_path));
        assert!(
            error.contains(&format!("{MAX_CLAIM_BYTES}-byte")),
            "{error}"
        );
        sized(&dir.join("state.json"), MAX_STATE_BYTES + 1);
        let error = refused(&dir.join("state.json"), load_state(&dir, BOOT, INCIDENT));
        assert!(
            error.contains(&format!("{MAX_STATE_BYTES}-byte")),
            "{error}"
        );
        sized(&dir.join("stamp.json"), MAX_STAMP_BYTES + 1);
        let error = refused(&dir.join("stamp.json"), load_stamp(&dir, BOOT, INCIDENT));
        assert!(
            error.contains(&format!("{MAX_STAMP_BYTES}-byte")),
            "{error}"
        );
        sized(
            &dir.join("alarm.json"),
            crate::team_escalate::MAX_ALARM_BYTES + 1,
        );
        let error = refused(&dir.join("alarm.json"), load_alarm(&dir.join("alarm.json")));
        assert!(
            error.contains(&format!("{}-byte", crate::team_escalate::MAX_ALARM_BYTES)),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_live_claim_blocks_and_a_damaged_one_is_never_taken() {
        let dir = scratch("ownership");
        let claim_path = dir.join("claim.json");
        let epoch = RestoreEpoch {
            boot_id: BOOT.to_owned(),
            user_manager: None,
        };
        let acquire = |path: &Path| {
            acquire_claim(
                path,
                Path::new("/teams/own"),
                INCIDENT,
                &epoch,
                "boot-a@nomgr",
                180.0,
                false,
                ClaimRole::Supervisor,
            )
        };
        // This process is the live owner, under the first claim
        // shape and another spelling of the registry: it still
        // blocks, whatever the epoch words say.
        let live = missing(
            missing(
                missing(
                    changed(
                        changed(claim(), "incident", json!("def456def456")),
                        "registry",
                        json!("own/../own"),
                    ),
                    "epoch_key",
                ),
                "pid_start",
            ),
            "supervisor_pending",
        );
        put_json(&claim_path, &live);
        assert_eq!(
            acquire(&claim_path).expect("live legacy claim"),
            ClaimOutcome::AlreadyRunning
        );
        assert_eq!(
            load_claim(&claim_path).expect("left alone"),
            Some(live.clone())
        );

        // The same live claim unreadable errors by path instead of
        // being taken and overwritten, and stays byte for byte.
        // SAFETY: geteuid takes no arguments and cannot fail.
        if unsafe { libc::geteuid() } != 0 {
            let bytes = std::fs::read(&claim_path).expect("claim bytes");
            std::fs::set_permissions(&claim_path, std::fs::Permissions::from_mode(0o000))
                .expect("sealed");
            refused(&claim_path, acquire(&claim_path));
            std::fs::set_permissions(&claim_path, std::fs::Permissions::from_mode(0o600))
                .expect("restored");
            assert_eq!(std::fs::read(&claim_path).expect("left alone"), bytes);
        }
        put(&claim_path, b"{}");
        refused(&claim_path, acquire(&claim_path));
        assert_eq!(std::fs::read(&claim_path).expect("left alone"), b"{}");
        std::fs::remove_file(&claim_path).expect("gone");
        fifo(&claim_path);
        let piped = claim_path.clone();
        let piped_epoch = epoch.clone();
        let error = promptly(move || {
            acquire_claim(
                &piped,
                Path::new("/teams/own"),
                INCIDENT,
                &piped_epoch,
                "boot-a@nomgr",
                180.0,
                false,
                ClaimRole::Supervisor,
            )
            .expect_err("pipe claim")
            .to_string()
        });
        assert!(error.contains("claim.json"), "{error}");
        std::fs::remove_file(&claim_path).expect("pipe gone");

        // A proved previous-boot claim never blocks, as before.
        put_json(
            &claim_path,
            &changed(
                changed(
                    changed(claim(), "incident", json!("def456def456")),
                    "boot_id",
                    json!("previous-boot"),
                ),
                "epoch_key",
                json!("previous-boot@nomgr"),
            ),
        );
        assert_eq!(
            acquire(&claim_path).expect("previous boot"),
            ClaimOutcome::Owned(ClaimDecision::TakeOverPreviousBoot)
        );

        // Heartbeat: a proved foreign owner alone is lost. Ours is
        // refreshed with its unknown fields, and absent, damaged
        // and piped claims keep the transient retry rule.
        let ours = changed(
            changed(claim(), "supervisor_pending", json!(true)),
            "later_field",
            json!("kept"),
        );
        put_json(&claim_path, &ours);
        assert_eq!(
            heartbeat_claim_result(&claim_path, INCIDENT),
            Heartbeat::Owned
        );
        let after = load_claim(&claim_path)
            .expect("heartbeated")
            .expect("present");
        assert_eq!(after["supervisor_pending"], false);
        assert_eq!(after["later_field"], "kept");
        put_json(
            &claim_path,
            &changed(claim(), "pid", json!(u64::from(std::process::id()) + 1)),
        );
        assert_eq!(
            heartbeat_claim_result(&claim_path, INCIDENT),
            Heartbeat::Lost
        );
        put(&claim_path, b"{not json");
        assert_eq!(
            heartbeat_claim_result(&claim_path, INCIDENT),
            Heartbeat::Transient
        );
        std::fs::remove_file(&claim_path).expect("gone");
        assert_eq!(
            heartbeat_claim_result(&claim_path, INCIDENT),
            Heartbeat::Transient
        );
        fifo(&claim_path);
        let piped = claim_path.clone();
        assert_eq!(
            promptly(move || heartbeat_claim_result(&piped, INCIDENT)),
            Heartbeat::Transient
        );
        std::fs::remove_file(&claim_path).expect("pipe gone");

        // The recorded restore child: absent is not running, this
        // process with its ticks is, and damage errors by path.
        assert!(!restore_running(&claim_path).expect("absent"));
        put_json(&claim_path, &claim());
        assert!(!restore_running(&claim_path).expect("no restore"));
        put_json(
            &claim_path,
            &changed(
                changed(claim(), "restore_pid", json!(std::process::id())),
                "restore_pid_start",
                json!(pid_start_ticks(u64::from(std::process::id()))),
            ),
        );
        assert!(restore_running(&claim_path).expect("recorded restore"));
        put_json(&claim_path, &changed(claim(), "restore_pid", json!("soon")));
        refused(&claim_path, restore_running(&claim_path));
        put(&claim_path, b"{}");
        refused(&claim_path, restore_running(&claim_path));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn writers_agree_with_the_caps_and_the_judge_is_bounded() {
        let dir = scratch("writers");
        let epoch = RestoreEpoch {
            boot_id: BOOT.to_owned(),
            user_manager: None,
        };
        // Every writer's ordinary document reads back proved, a
        // stamp judging thousands of teams included.
        let claim_path = dir.join("claim.json");
        write_claim(
            &claim_path,
            Path::new("/teams/own"),
            INCIDENT,
            &epoch,
            "boot-a@nomgr",
            10.0,
            false,
            "Take",
        )
        .expect("claim written");
        assert!(load_claim(&claim_path).expect("claim").is_some());
        let saved: ShepherdState = serde_json::from_value(state()).expect("fixture state");
        save_state(&dir, &saved).expect("state written");
        assert_eq!(
            load_state(&dir, BOOT, INCIDENT).expect("state"),
            Some(saved.clone())
        );
        let mut teams = serde_json::Map::new();
        for team in 0..2_000 {
            teams.insert(
                format!("/teams/team-{team:04}/.agentctl"),
                json!({"yes": true, "lead_live": true,
                       "facts_unknown": false, "record_gaps": 0}),
            );
        }
        let many = changed(stamp(), "teams", Value::Object(teams));
        save_stamp(&dir, &many).expect("stamp written");
        assert_eq!(load_stamp(&dir, BOOT, INCIDENT).expect("stamp"), Some(many));
        crate::team_escalate::write_alarm(
            &dir,
            &crate::team_escalate::Incident {
                host: "host-a".to_owned(),
                team: "/teams/own".to_owned(),
                incident: INCIDENT.to_owned(),
                text: "shepherd gave up".to_owned(),
            },
            "route 0 exited 1",
            10.0,
        )
        .expect("alarm written");
        assert!(load_alarm(&dir.join("alarm.json"))
            .expect("alarm")
            .is_some());

        // Past each cap the writer refuses by name and leaves the
        // proved file standing.
        let before = std::fs::read(&claim_path).expect("claim");
        let long = PathBuf::from("x".repeat(usize::try_from(MAX_CLAIM_BYTES).expect("cap")));
        let error = refused(
            &claim_path,
            write_claim(
                &claim_path,
                &long,
                INCIDENT,
                &epoch,
                "boot-a@nomgr",
                10.0,
                false,
                "Take",
            ),
        );
        assert!(
            error.contains(&format!("{MAX_CLAIM_BYTES}-byte")),
            "{error}"
        );
        assert_eq!(std::fs::read(&claim_path).expect("left alone"), before);

        let mut huge = saved;
        huge.judge = "x".repeat(usize::try_from(MAX_STATE_BYTES).expect("cap"));
        let error = refused(&dir.join("state.json"), save_state(&dir, &huge));
        assert!(
            error.contains(&format!("{MAX_STATE_BYTES}-byte")),
            "{error}"
        );
        assert!(load_state(&dir, BOOT, INCIDENT)
            .expect("state stands")
            .is_some());

        let huge = changed(
            stamp(),
            "judge",
            json!("x".repeat(usize::try_from(MAX_STAMP_BYTES).expect("cap"))),
        );
        let error = refused(&dir.join("stamp.json"), save_stamp(&dir, &huge));
        assert!(
            error.contains(&format!("{MAX_STAMP_BYTES}-byte")),
            "{error}"
        );
        assert!(load_stamp(&dir, BOOT, INCIDENT)
            .expect("stamp stands")
            .is_some());

        let error = refused(
            &dir.join("alarm.json"),
            crate::team_escalate::write_alarm(
                &dir,
                &crate::team_escalate::Incident {
                    host: "host-a".to_owned(),
                    team: "/teams/own".to_owned(),
                    incident: INCIDENT.to_owned(),
                    text: "shepherd gave up".to_owned(),
                },
                &"x".repeat(usize::try_from(crate::team_escalate::MAX_ALARM_BYTES).expect("cap")),
                10.0,
            ),
        );
        assert!(
            error.contains(&format!("{}-byte", crate::team_escalate::MAX_ALARM_BYTES)),
            "{error}"
        );
        assert!(load_alarm(&dir.join("alarm.json"))
            .expect("alarm stands")
            .is_some());

        // The judge token itself: exactly the bound answers, and an
        // empty or longer profile word falls to the harness.
        let exact = "p".repeat(MAX_JUDGE_BYTES);
        assert_eq!(
            judge_of(&format!(
                "run-agent-prompt: profile={exact} harness=muse status=answered"
            ))
            .as_deref(),
            Some(exact.as_str())
        );
        assert_eq!(
            judge_of(&format!(
                "run-agent-prompt: profile={} harness=muse status=answered",
                "p".repeat(MAX_JUDGE_BYTES + 1)
            ))
            .as_deref(),
            Some("muse")
        );
        assert_eq!(
            judge_of("run-agent-prompt: profile= harness=claude status=answered").as_deref(),
            Some("claude")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn loader_errors_echo_no_unproved_value() {
        let dir = scratch("unproved");
        // Every value sits inside its own file's cap, and the stamp's
        // cross the alarm's: echoed whole, one would leave a failure
        // page no alarm writer takes. The path and the term are all
        // an error may say.
        let small = |label: &str, error: String| {
            assert!(
                error.len() < 1024 && !error.contains(&"x".repeat(100)),
                "{label}: {} bytes",
                error.len()
            );
        };
        let claim_path = dir.join("claim.json");
        put_json(
            &claim_path,
            &changed(claim(), "schema", json!("x".repeat(60_000))),
        );
        small(
            "claim schema",
            refused(&claim_path, load_claim(&claim_path)),
        );
        let alarm_path = dir.join("alarm.json");
        put_json(
            &alarm_path,
            &changed(alarm(), "schema", json!("x".repeat(1_000_000))),
        );
        small(
            "alarm schema",
            refused(&alarm_path, load_alarm(&alarm_path)),
        );
        let state_path = dir.join("state.json");
        for (label, field) in [
            ("state schema", "schema"),
            ("state boot", "boot_id"),
            ("state incident", "incident"),
            ("state round word", "round"),
        ] {
            put_json(
                &state_path,
                &changed(state(), field, json!("x".repeat(60_000))),
            );
            small(
                label,
                refused(&state_path, load_state(&dir, BOOT, INCIDENT)),
            );
        }
        let stamp_path = dir.join("stamp.json");
        for (label, field) in [
            ("stamp schema", "schema"),
            ("stamp boot", "boot_id"),
            ("stamp incident", "incident"),
        ] {
            let huge = changed(stamp(), field, json!("x".repeat(2 << 20)));
            put_json(&stamp_path, &huge);
            assert!(
                std::fs::metadata(&stamp_path).expect("stamp").len() < MAX_STAMP_BYTES,
                "{label} is reader-sized"
            );
            small(
                label,
                refused(&stamp_path, load_stamp(&dir, BOOT, INCIDENT)),
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_run_proves_its_recording_headroom_first() {
        let dir = scratch("headroom");
        let cap = usize::try_from(MAX_STATE_BYTES).expect("cap");
        // A proved state at the exact headroom boundary, on a page
        // kind already recorded: one byte past it is reader-valid
        // and still no run may act on it, and at it the longest save
        // the loop can make still lands inside the cap.
        let mut proved: ShepherdState = serde_json::from_value(state()).expect("fixture state");
        proved.restore_pid = 0;
        proved.restore_pid_start.clear();
        proved.restore_started_at = 0.0;
        proved.judge = "none".to_owned();
        proved.page_delivered = vec!["x".repeat(4_000)];
        let room = cap - state_recordable_len(&proved).expect("candidate");
        proved.page_delivered[0].push_str(&"x".repeat(room));
        assert_eq!(state_recordable_len(&proved).expect("candidate"), cap);
        ensure_state_recordable(&dir, &proved).expect("the boundary records");
        let mut past = proved.clone();
        past.page_delivered[0].push('x');
        put_json(
            &dir.join("state.json"),
            &serde_json::to_value(&past).expect("past"),
        );
        assert!(
            load_state(&dir, BOOT, INCIDENT).expect("proved").is_some(),
            "the reader alone takes it"
        );
        let error = refused(
            &dir.join("state.json"),
            ensure_state_recordable(&dir, &past),
        );
        assert!(
            error.contains(&format!("{MAX_STATE_BYTES}-byte")),
            "{error}"
        );
        let mut worst = proved;
        worst.round = u32::MAX;
        worst.no_progress = u32::MAX;
        worst.restore_pid = u32::MAX;
        worst.restore_pid_start = "9".repeat(20);
        worst.restore_started_at = 1_799_999_999.123_456_7;
        worst
            .page_delivered
            .extend(SHEPHERD_PAGE_KINDS.iter().map(|kind| (*kind).to_owned()));
        worst.page_attempts = u32::MAX;
        worst.judge = "\u{1}".repeat(MAX_JUDGE_BYTES);
        save_state(&dir, &worst).expect("the longest save records");
        assert!(
            std::fs::metadata(dir.join("state.json"))
                .expect("state")
                .len()
                <= MAX_STATE_BYTES
        );

        // The claim beside it, on the same terms: at the boundary a
        // heartbeat keeps its unknown field inside the cap, and a
        // compact claim at the reader's exact cap is refused before
        // this process owns it, byte for byte, instead of transient
        // for ever.
        let claim_path = dir.join("claim.json");
        let cap = usize::try_from(MAX_CLAIM_BYTES).expect("cap");
        let mut ours = changed(claim(), "pad", json!("x".repeat(4_000)));
        let room = cap - claim_heartbeat_len(&ours).expect("candidate");
        let pad = ours["pad"].as_str().expect("pad").to_owned() + &"x".repeat(room);
        ours["pad"] = json!(pad);
        assert_eq!(claim_heartbeat_len(&ours).expect("candidate"), cap);
        ensure_claim_heartbeatable(&claim_path, &ours).expect("the boundary heartbeats");
        let mut past = ours.clone();
        past["pad"] = json!(format!("{}x", past["pad"].as_str().expect("pad")));
        refused(&claim_path, ensure_claim_heartbeatable(&claim_path, &past));
        put_json(&claim_path, &ours);
        assert_eq!(
            heartbeat_claim_result(&claim_path, INCIDENT),
            Heartbeat::Owned
        );
        assert!(std::fs::metadata(&claim_path).expect("claim").len() <= MAX_CLAIM_BYTES);
        assert_eq!(
            load_claim(&claim_path).expect("claim").expect("present")["pad"],
            ours["pad"]
        );
        let mut padded = changed(claim(), "pad", json!(""));
        let room = cap - serde_json::to_vec(&padded).expect("padded").len();
        padded["pad"] = json!("x".repeat(room));
        put_json(&claim_path, &padded);
        let bytes = std::fs::read(&claim_path).expect("exact cap");
        assert!(load_claim(&claim_path).expect("proved").is_some());
        let epoch = RestoreEpoch {
            boot_id: BOOT.to_owned(),
            user_manager: None,
        };
        refused(
            &claim_path,
            acquire_claim(
                &claim_path,
                Path::new("/teams/own"),
                INCIDENT,
                &epoch,
                "boot-a@nomgr",
                180.0,
                false,
                ClaimRole::Supervisor,
            ),
        );
        assert_eq!(std::fs::read(&claim_path).expect("left alone"), bytes);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn proved_counts_saturate_instead_of_wrapping() {
        /// A host whose one route always delivers, in process.
        struct DeliveredHost;
        impl Host for DeliveredHost {
            fn boot_id(&self) -> Result<String> {
                Ok(BOOT.to_owned())
            }
            fn boot_time(&self) -> Option<u64> {
                None
            }
            fn now(&self) -> f64 {
                1_000.0
            }
            fn sleep(&self, _duration: Duration) {}
            fn run(
                &self,
                _argv: &[String],
                _cwd: Option<&Path>,
                _timeout: Duration,
            ) -> crate::restore::CommandOutcome {
                crate::restore::CommandOutcome {
                    status: Some(0),
                    ..crate::restore::CommandOutcome::default()
                }
            }
            fn run_stdin(
                &self,
                _argv: &[String],
                _cwd: Option<&Path>,
                _timeout: Duration,
                _stdin: &str,
            ) -> crate::restore::CommandOutcome {
                crate::restore::CommandOutcome {
                    status: Some(0),
                    ..crate::restore::CommandOutcome::default()
                }
            }
        }
        let dir = scratch("counts");
        // Both counts at the top of their type, beside the high
        // round the reader already takes: a delivered page and an
        // identical manifest keep them there, in a debug build too.
        let counted = changed(
            changed(
                changed(state(), "round", json!(999)),
                "no_progress",
                json!(u32::MAX),
            ),
            "page_attempts",
            json!(u32::MAX),
        );
        put_json(&dir.join("state.json"), &counted);
        let mut proved = load_state(&dir, BOOT, INCIDENT)
            .expect("proved")
            .expect("present");
        assert_eq!(proved.round, 999);
        let config = dir.join("escalation.toml");
        put(
            &config,
            b"[[route]]\nargv = [\"/fixture/notify\"]\ntimeout_seconds = 30\n",
        );
        let options = ShepherdOptions {
            escalation_config: Some(config),
            ..ShepherdOptions::default()
        };
        proved.page_delivered.clear();
        assert_eq!(
            page(
                &DeliveredHost,
                &options,
                &mut proved,
                PAGE_GIVE_UP,
                "shepherd gave up",
                Path::new("/teams/own"),
                INCIDENT,
                &dir,
            ),
            "delivered:0"
        );
        assert_eq!(proved.page_attempts, u32::MAX);
        let hash = proved.last_manifest_hash.clone();
        proved.restore_settle = false;
        record_no_progress(&mut proved, false, false, hash);
        assert_eq!(proved.no_progress, u32::MAX);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_dangling_default_escalation_link_refuses_instead_of_disarming_paging() {
        // #3437 review: `exists()` answers false for a dangling
        // symlink, so the guard in front of the strict loader
        // turned a broken default route file into no routes at
        // all. The loader already treats true absence as empty,
        // which is the only case that stays quiet. The default
        // path is named here rather than derived, so no test
        // touches the host's own configuration.
        let dir = scratch("escalation-default");
        let default = dir.join("escalation.toml");
        assert!(
            escalation_config_for_page(None, Some(default.clone()))
                .unwrap()
                .routes
                .is_empty(),
            "true absence stopped being an empty configuration"
        );
        std::os::unix::fs::symlink(dir.join("gone"), &default).unwrap();
        let error = escalation_config_for_page(None, Some(default.clone()))
            .unwrap_err()
            .to_string();
        assert!(error.contains("escalation.toml"), "{error}");
        std::fs::remove_file(&default).unwrap();
        crate::restore::pipe_at(&default);
        let piped = default.clone();
        let error = crate::restore::without_hanging(
            "shepherd escalation config",
            std::slice::from_ref(&default),
            move || {
                escalation_config_for_page(None, Some(piped))
                    .unwrap_err()
                    .to_string()
            },
        );
        assert!(error.contains("not a regular file"), "{error}");
        assert!(escalation_config_for_page(None, None)
            .unwrap()
            .routes
            .is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
